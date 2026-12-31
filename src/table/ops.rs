//! The `table.*` operations (so also MCP tools) and the `/v1/table/...` routes, with a live stream of one table. Owner
//! only: none of it is in the peer allowlist. `table.a` is `/v1/table/a`: GET with the arguments in the query string
//! for a read-only operation, POST with a JSON body for any.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Query as AxQuery, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use super::engine::{self, Speaker};
use super::model::{Agent, Stance, State as TableState, Strategy, Table, VoteRule};
use super::presets;
use super::speaker::HubSpeaker;
use super::store;
use crate::engine::Fail;
use crate::hub::{ApiError, Hub};
use crate::sentinel::activity;

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "table", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let t = |d: &str| json!({"type": "string", "description": d});
    let id = || json!({"id": {"type": "string", "description": "a table id (table.list shows them)"}});
    let with_id = |extra: Value| {
        let mut p = id();
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            p[k] = v;
        }
        p
    };
    let agent = json!({"type": "object", "properties": {
        "name": t("what the others call it (letters, digits, - and _; default: its role)"),
        "role": t("a preset (moderator, researcher, critic, engineer, scribe, analyst) or your own label"),
        "persona": t("its standing instructions (default: the preset's; required for your own role)"),
        "model": t("the model to ask (default: the table's); with tools: a Misty role, fast, main or deep"),
        "weight": {"type": "number", "exclusiveMinimum": 0, "description": "its weight in a weighted vote"},
        "tools": {"type": "boolean", "description": "let it use Misty's read-only tools (files, index, calculator, date)"},
        "stance": {"type": "string", "enum": ["for", "against"], "description": "its side in a debate"},
        "temperature": {"type": "number", "minimum": 0, "maximum": 2}}, "required": ["role"]});
    let mut all = vec![
        op(
            "table.presets",
            "The agent presets, the playbooks (security review, design review, incident response, research spike), the strategies and the vote rules",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "table.create",
            "Set up a round table: agents with roles talk about a goal under a strategy, a judge writes the proposal, they vote. Every turn is a hub request with its own trace (job = the table's id). Start it with run:true or table.run",
            true,
            false,
            json!({"goal": t("what the table should settle"), "title": t("a short name (default: the start of the goal)"),
                   "playbook": {"type": "string", "enum": ["security_review", "design_review", "incident_response", "research_spike"], "description": "a ready-made table: its agents, strategy and vote rule (each can be overridden)"},
                   "agents": {"type": "array", "items": {"anyOf": [{"type": "string"}, agent]}, "description": "2 to 12: a preset's role, or an agent object"},
                   "strategy": {"type": "string", "enum": ["moderator", "round_robin", "debate", "pipeline", "free_for_all"]},
                   "vote_rule": {"type": "string", "enum": ["majority", "unanimous", "weighted", "human_final"]},
                   "model": t("the model of every agent that names none (default: the one model that is loaded)"),
                   "max_rounds": {"type": "integer", "minimum": 1, "maximum": 20},
                   "token_budget": {"type": "integer", "minimum": 0, "description": "generated tokens after which the talk ends and the judge writes up what there is (0: no limit)"},
                   "max_tokens": {"type": "integer", "minimum": 16, "maximum": 8192, "description": "the most one turn may generate (default 500)"},
                   "run": {"type": "boolean", "description": "start it at once"}}),
            &["goal"],
        ),
        op(
            "table.list",
            "The tables, newest first, with their state and outcome",
            false,
            false,
            json!({"state": {"type": "string", "enum": ["created", "running", "voting", "concluded", "paused", "aborted", "failed", "interrupted"]},
                   "limit": {"type": "integer", "minimum": 1, "maximum": 500}}),
            &[],
        ),
        op(
            "table.get",
            "One table: its agents, state, tokens, entries (from the entry number `from`), proposal and verdict",
            false,
            false,
            with_id(json!({"from": {"type": "integer", "minimum": 0, "description": "only the entries from this number on"}})),
            &["id"],
        ),
        op(
            "table.run",
            "Start a table, or go on with one that was paused, interrupted or failed. Returns at once; table.get shows progress",
            true,
            false,
            id(),
            &["id"],
        ),
        op(
            "table.say",
            "Speak at the table: the next speaker reads it (not a turn, not a vote)",
            true,
            false,
            with_id(json!({"text": t("what to say"), "name": t("who is speaking (default owner)")})),
            &["id", "text"],
        ),
        op(
            "table.decide",
            "Decide a human_final table whose agents have voted",
            true,
            false,
            with_id(json!({"approve": {"type": "boolean"}, "note": t("why")})),
            &["id", "approve"],
        ),
        op(
            "table.stop",
            "Stop a running table: it pauses (table.run goes on), or with abort it ends for good",
            true,
            false,
            with_id(json!({"abort": {"type": "boolean"}})),
            &["id"],
        ),
        op(
            "table.delete",
            "Delete a table that is not running (its traces stay in the trace store)",
            true,
            true,
            id(),
            &["id"],
        ),
        op(
            "table.transcript",
            "A table's transcript and verdict as Markdown",
            false,
            false,
            id(),
            &["id"],
        ),
    ];
    all.extend(super::board::ops::operations());
    all
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str, Fail> {
    a.get(k)
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .ok_or_else(|| Fail::invalid(format!("{k} is required")))
}

fn opt<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(Value::as_str).filter(|v| !v.trim().is_empty())
}

fn one_agent(v: &Value) -> Result<Agent, Fail> {
    if let Some(role) = v.as_str() {
        return presets::preset(role, None).ok_or_else(|| {
            Fail::invalid(format!(
                "{role:?} is not a preset ({}): give an agent object with a role and a persona",
                presets::roles().join(", ")
            ))
        });
    }
    if !v.is_object() {
        return Err(Fail::invalid("an agent is a preset's role or an object"));
    }
    let role = text(v, "role").map_err(|_| Fail::invalid("every agent needs a role"))?;
    let mut a = match presets::preset(role, opt(v, "name")) {
        Some(p) => p,
        None => {
            let persona = opt(v, "persona").ok_or_else(|| {
                Fail::invalid(format!(
                    "{role:?} is not a preset ({}): give it a persona",
                    presets::roles().join(", ")
                ))
            })?;
            Agent {
                name: opt(v, "name").unwrap_or(role).to_string(),
                role: role.to_string(),
                persona: persona.to_string(),
                model: None,
                weight: 1.0,
                tools: false,
                stance: None,
                temperature: None,
            }
        }
    };
    if let Some(p) = opt(v, "persona") {
        a.persona = p.to_string();
    }
    a.model = opt(v, "model").map(str::to_string);
    if let Some(w) = v.get("weight") {
        a.weight = w.as_f64().ok_or_else(|| Fail::invalid("weight is a number"))?;
    }
    a.tools = v["tools"].as_bool().unwrap_or(false);
    a.stance = match opt(v, "stance") {
        None => None,
        Some("for") => Some(Stance::For),
        Some("against") => Some(Stance::Against),
        Some(o) => return Err(Fail::invalid(format!("stance {o:?}: use for or against"))),
    };
    a.temperature = v["temperature"].as_f64();
    Ok(a)
}

/// A table from what `table.create` was given.
pub fn build(a: &Value) -> Result<Table, Fail> {
    let goal = text(a, "goal")?.trim().to_string();
    let book = match opt(a, "playbook") {
        None => None,
        Some(p) => Some(presets::playbook(p).ok_or_else(|| {
            Fail::invalid(format!(
                "playbook {p:?}: use {}",
                presets::PLAYBOOKS.iter().map(|b| b.id).collect::<Vec<_>>().join(", ")
            ))
        })?),
    };
    let agents: Vec<Agent> = match a.get("agents").and_then(Value::as_array) {
        Some(list) => list.iter().map(one_agent).collect::<Result<_, _>>()?,
        None => book
            .map(|b| b.agents())
            .ok_or_else(|| Fail::invalid("name a playbook or the agents (2 to 12)"))?,
    };
    let strategy = match opt(a, "strategy") {
        Some(s) => Strategy::parse(s).ok_or_else(|| {
            Fail::invalid(format!(
                "strategy {s:?}: use {}",
                Strategy::ALL.iter().map(|s| s.name()).collect::<Vec<_>>().join(", ")
            ))
        })?,
        None => match book {
            Some(b) => b.strategy,
            None if agents.iter().any(|x| x.role == "moderator") => Strategy::Moderator,
            None => Strategy::RoundRobin,
        },
    };
    let vote_rule = match opt(a, "vote_rule") {
        Some(r) => VoteRule::parse(r).ok_or_else(|| {
            Fail::invalid(format!(
                "vote_rule {r:?}: use majority, unanimous, weighted or human_final"
            ))
        })?,
        None => book.map(|b| b.vote_rule).unwrap_or_default(),
    };
    let num = |k: &str, default: u64| -> Result<u64, Fail> {
        match a.get(k) {
            None | Some(Value::Null) => Ok(default),
            Some(v) => v
                .as_u64()
                .ok_or_else(|| Fail::invalid(format!("{k} is a whole number"))),
        }
    };
    let rounds = book
        .filter(|b| b.strategy == strategy)
        .map(|b| b.max_rounds)
        .unwrap_or(strategy.default_rounds());
    let now = activity::now_ms();
    let t = Table {
        id: store::new_id(),
        title: opt(a, "title")
            .map(str::to_string)
            .unwrap_or_else(|| goal.chars().take(60).collect()),
        goal,
        strategy,
        vote_rule,
        max_rounds: num("max_rounds", rounds as u64)?.min(u32::MAX as u64) as u32,
        token_budget: num("token_budget", 0)?,
        max_tokens: num("max_tokens", 500)?.min(u32::MAX as u64) as u32,
        model: opt(a, "model").map(str::to_string),
        agents,
        judge: presets::judge(),
        state: TableState::Created,
        round: 0,
        tokens: 0,
        prompt_tokens: 0,
        created_ms: now,
        updated_ms: now,
        concluded_ms: 0,
        entries: vec![],
        verdict: None,
        error: None,
        awaiting: None,
        ended_by: None,
        playbook: book.map(|b| b.id.to_string()),
    };
    t.validate()?;
    Ok(t)
}

fn live_of(hub: &Hub, a: &Value) -> Result<Arc<engine::Live>, Fail> {
    engine::live(&hub.engine.home, text(a, "id")?)
}

fn speaker(hub: &Hub) -> Arc<dyn Speaker> {
    Arc::new(HubSpeaker { hub: hub.clone() })
}

fn shown(t: &Table, from: usize, running: bool) -> Value {
    let mut v = serde_json::to_value(t).unwrap_or(Value::Null);
    let total = t.entries.len();
    v["entries"] = json!(t.entries.iter().skip(from).collect::<Vec<_>>());
    v["entries_total"] = json!(total);
    v["running"] = json!(running);
    v
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    if id.starts_with("table.board_") {
        return super::board::ops::call(hub, id, a).await;
    }
    let home = &hub.engine.home;
    Ok(match id {
        "table.presets" => presets::catalog(),
        "table.create" => {
            let t = build(a)?;
            let live = engine::adopt(home, t)?;
            let t = live.snapshot();
            engine::note(
                home,
                &t.id,
                "table.created",
                "created",
                json!({"goal": t.goal.chars().take(200).collect::<String>(), "strategy": t.strategy, "vote_rule": t.vote_rule,
                       "agents": t.agents.iter().map(|x| x.name.as_str()).collect::<Vec<_>>()}),
            );
            if a["run"].as_bool().unwrap_or(false) {
                engine::start(&live, speaker(hub))?;
            }
            shown(&live.snapshot(), 0, live.is_running())
        }
        "table.list" => {
            let want = match opt(a, "state") {
                None => None,
                Some(s) => Some(
                    TableState::parse(s).ok_or_else(|| Fail::invalid(format!("state {s:?} is not a table state")))?,
                ),
            };
            let limit = a["limit"].as_u64().unwrap_or(50).clamp(1, 500) as usize;
            let all = engine::all(home);
            let total = all.iter().filter(|t| want.is_none_or(|w| t.state == w)).count();
            let items: Vec<Value> = all
                .iter()
                .filter(|t| want.is_none_or(|w| t.state == w))
                .take(limit)
                .map(Table::summary)
                .collect();
            json!({"total": total, "items": items})
        }
        "table.get" => {
            let live = live_of(hub, a)?;
            shown(
                &live.snapshot(),
                a["from"].as_u64().unwrap_or(0) as usize,
                live.is_running(),
            )
        }
        "table.run" => {
            let live = live_of(hub, a)?;
            engine::start(&live, speaker(hub))?;
            let t = live.snapshot();
            json!({"id": t.id, "state": t.state, "entries": t.entries.len()})
        }
        "table.say" => {
            let live = live_of(hub, a)?;
            let e = engine::say(&live, opt(a, "name").unwrap_or("owner"), text(a, "text")?)?;
            json!({"entry": e})
        }
        "table.decide" => {
            let live = live_of(hub, a)?;
            let approve = a["approve"]
                .as_bool()
                .ok_or_else(|| Fail::invalid("approve is true or false"))?;
            let t = engine::decide(&live, approve, opt(a, "note").map(str::to_string))?;
            json!({"id": t.id, "state": t.state, "verdict": t.verdict})
        }
        "table.stop" => {
            let live = live_of(hub, a)?;
            let t = engine::stop(&live, a["abort"].as_bool().unwrap_or(false))?;
            json!({"id": t.id, "state": t.state, "stopping": live.is_running()})
        }
        "table.delete" => {
            let t = text(a, "id")?;
            if !engine::remove(home, t)? {
                return Err(Fail::not_found(format!("no table {t}")));
            }
            engine::note(home, t, "table.deleted", "deleted", json!({}));
            json!({"deleted": t})
        }
        "table.transcript" => {
            let live = live_of(hub, a)?;
            json!({"markdown": engine::markdown(&live.snapshot())})
        }
        _ => return Err(Fail::not_found(format!("no operation {id}"))),
    })
}

// ---- REST and the stream ----------------------------------------------------------------------------------------------

/// `GET /v1/table/stream?id=...&from=N`: a `hello` event with the table (entries from `from`), then an event for each
/// thing that happens to it (`entry`, `state`, `awaiting`, `concluded`). Closed by the client.
async fn stream(State(hub): State<Hub>, AxQuery(q): AxQuery<HashMap<String, String>>) -> Result<Response, ApiError> {
    let id = q.get("id").map(String::as_str).unwrap_or("");
    let live = engine::live(&hub.engine.home, id)?;
    let from = q.get("from").and_then(|f| f.parse::<usize>().ok()).unwrap_or(0);
    // subscribe first, so nothing falls between the snapshot and the first event
    let mut rx = live.subscribe();
    let hello = shown(&live.snapshot(), from, live.is_running());
    let events = async_stream::stream! {
        yield Ok::<_, Infallible>(Event::default().event("hello").data(json!({"type": "hello", "table": hello}).to_string()));
        loop {
            match rx.recv().await {
                Ok(v) => {
                    let kind = v["type"].as_str().unwrap_or("event").to_string();
                    yield Ok(Event::default().event(kind).data(v.to_string()));
                }
                Err(RecvError::Lagged(n)) => {
                    yield Ok(Event::default().event("lagged").data(json!({"type": "lagged", "missed": n}).to_string()));
                }
                Err(RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::default()).into_response())
}

pub fn routes() -> Router<Hub> {
    crate::sentinel::ops::rest_routes(operations())
        .route("/v1/table/stream", get(stream))
        .merge(super::board::ops::routes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, TestDir, TOKEN};

    #[test]
    fn the_operations_are_well_formed_and_the_stream_does_not_hide_behind_one() {
        let ops = operations();
        let mut ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
        assert_eq!(n, 10 + crate::table::board::ops::operations().len());
        for o in &ops {
            assert!(o["id"].as_str().unwrap().starts_with("table."));
            assert_eq!(o["group"], "table");
            let s = &o["input_schema"];
            for r in s["required"].as_array().unwrap() {
                assert!(s["properties"].get(r.as_str().unwrap()).is_some(), "{o}");
            }
            assert_ne!(
                crate::sentinel::ops::route_of(o["id"].as_str().unwrap()),
                "/v1/table/stream"
            );
        }
        assert_eq!(
            ops.iter().find(|o| o["id"] == "table.delete").unwrap()["destructive"],
            true
        );
        assert_eq!(ops.iter().find(|o| o["id"] == "table.get").unwrap()["mutating"], false);
    }

    #[test]
    fn a_playbook_makes_a_table_and_every_default_can_be_overridden() {
        let t = build(&json!({"goal": "Is the new login flow safe?", "playbook": "security_review"})).unwrap();
        assert_eq!(
            (t.strategy, t.vote_rule, t.max_rounds),
            (Strategy::Debate, VoteRule::Majority, 2)
        );
        assert_eq!(t.agents.len(), 4);
        assert_eq!(t.playbook.as_deref(), Some("security_review"));
        assert_eq!(
            (t.state, t.title.as_str()),
            (TableState::Created, "Is the new login flow safe?")
        );
        assert!(t
            .agents
            .iter()
            .any(|a| a.name == "attacker" && a.stance == Some(Stance::Against)));
        let t = build(&json!({"goal": "g", "playbook": "incident_response", "vote_rule": "majority", "max_rounds": 5, "token_budget": 900, "model": "m", "title": "T"})).unwrap();
        assert_eq!(
            (t.strategy, t.vote_rule, t.max_rounds, t.token_budget),
            (Strategy::Moderator, VoteRule::Majority, 5, 900)
        );
        assert_eq!((t.model.as_deref(), t.title.as_str()), (Some("m"), "T"));
        let t = build(&json!({"goal": "g", "playbook": "incident_response", "strategy": "pipeline"})).unwrap();
        assert_eq!(
            t.max_rounds, 1,
            "the rounds of a pipeline, not of the playbook's other strategy"
        );
    }

    #[test]
    fn agents_are_presets_or_agents_of_your_own_and_a_table_picks_a_sensible_strategy() {
        let t = build(&json!({"goal": "g", "agents": ["critic", {"role": "researcher", "name": "rita", "model": "big", "tools": true, "weight": 2}]})).unwrap();
        assert_eq!(t.strategy, Strategy::RoundRobin, "no moderator, no strategy named");
        assert_eq!(t.agents[0].name, "critic");
        assert!(t.agents[0].persona.contains("critic"));
        let r = &t.agents[1];
        assert_eq!(
            (r.name.as_str(), r.role.as_str(), r.model.as_deref(), r.tools, r.weight),
            ("rita", "researcher", Some("big"), true, 2.0)
        );
        let t = build(&json!({"goal": "g", "agents": ["moderator", "critic"]})).unwrap();
        assert_eq!(t.strategy, Strategy::Moderator);
        let t = build(
            &json!({"goal": "g", "agents": [{"role": "lawyer", "persona": "You check the contract."}, "critic"]}),
        )
        .unwrap();
        assert_eq!(t.agents[0].name, "lawyer");
        let t =
            build(&json!({"goal": "g", "agents": [{"role": "critic", "persona": "Be gentle."}, "scribe"]})).unwrap();
        assert_eq!(t.agents[0].persona, "Be gentle.", "a persona replaces the preset's");
    }

    #[test]
    fn bad_arguments_are_refused_with_what_to_use_instead() {
        let bad = |a: Value| build(&a).unwrap_err().message;
        assert!(bad(json!({})).contains("goal"));
        assert!(bad(json!({"goal": "g"})).contains("playbook"));
        assert!(bad(json!({"goal": "g", "playbook": "nope"})).contains("security_review"));
        assert!(bad(json!({"goal": "g", "agents": ["wizard", "critic"]})).contains("not a preset"));
        assert!(bad(json!({"goal": "g", "agents": [{"role": "lawyer"}, "critic"]})).contains("persona"));
        assert!(bad(json!({"goal": "g", "agents": ["critic"]})).contains("2 to 12"));
        assert!(bad(json!({"goal": "g", "agents": ["critic", "critic"]})).contains("two agents"));
        assert!(bad(json!({"goal": "g", "agents": ["critic", 7]})).contains("object"));
        assert!(bad(json!({"goal": "g", "agents": ["critic", "scribe"], "strategy": "chaos"})).contains("round_robin"));
        assert!(bad(json!({"goal": "g", "agents": ["critic", "scribe"], "vote_rule": "coin"})).contains("human_final"));
        assert!(bad(json!({"goal": "g", "agents": ["critic", "scribe"], "max_rounds": 0})).contains("max_rounds"));
        assert!(
            bad(json!({"goal": "g", "agents": ["critic", "scribe"], "max_rounds": "two"})).contains("whole number")
        );
        assert!(
            bad(json!({"goal": "g", "agents": ["critic", {"role": "scribe", "stance": "sideways"}]}))
                .contains("for or against")
        );
    }

    /// A hub with a stand-in model called `m1` that answers every request with `tag`.
    async fn rig(tag: &str) -> (TestDir, Hub, testing::StandIn) {
        let home = TestDir::new("table-ops");
        let hub = testing::hub(&home, &["m1"]);
        let model = testing::stand_in(tag, 0).await;
        hub.engine.adopt("m1", model.port, "k", Some(model.on_stop()));
        (home, hub, model)
    }

    async fn call_ok(hub: &Hub, id: &str, a: Value) -> Value {
        crate::hub::call(hub, id, &a)
            .await
            .unwrap_or_else(|e| panic!("{id}: {}", Fail::from(e).message))
    }

    async fn wait_state(hub: &Hub, id: &str, want: &str) -> Value {
        // A chat call through the hub takes about 3 s while the whole suite runs, and a table
        // makes several of them, so the wait is 60 s, not 12 s (the stream test below does the same).
        for _ in 0..3000 {
            let t = call_ok(hub, "table.get", json!({"id": id})).await;
            if t["state"] == want && t["running"] == false {
                return t;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!(
            "the table never became {want}: {}",
            call_ok(hub, "table.get", json!({"id": id})).await["state"]
        );
    }

    #[tokio::test]
    async fn a_table_runs_through_the_hub_on_a_model_and_every_turn_has_a_trace_under_the_tables_id() {
        let (home, hub, model) = rig("Fine by me.\nVOTE: approve - agreed").await;
        let made = call_ok(&hub, "table.create", json!({"goal": "Ship it on Friday?", "agents": ["critic", "engineer"], "strategy": "round_robin", "max_rounds": 1, "model": "m1"})).await;
        let id = made["id"].as_str().unwrap().to_string();
        assert_eq!(
            (made["state"].as_str(), made["entries_total"].as_u64()),
            (Some("created"), Some(0))
        );
        let run = call_ok(&hub, "table.run", json!({"id": id})).await;
        assert_eq!(run["state"], "running");
        let t = wait_state(&hub, &id, "concluded").await;
        // two turns, the judge, two votes: five requests to the model
        assert_eq!(model.seen.load(std::sync::atomic::Ordering::SeqCst), 5);
        assert_eq!(t["entries_total"], 5);
        let kinds: Vec<&str> = t["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["turn", "turn", "proposal", "vote", "vote"]);
        assert_eq!(t["verdict"]["outcome"], "approved");
        assert_eq!(t["verdict"]["decided_by"], "vote");
        assert_eq!(t["tokens"], 25, "five generated tokens a request");
        assert_eq!(t["prompt_tokens"], 15);
        // every entry names its trace, and the traces are filed under the table
        let tr = crate::trace::tracer(&home);
        let (total, rows) = tr
            .store()
            .unwrap()
            .list(&crate::trace::store::Filter::from_json(
                &json!({"job": id, "limit": 50}),
            ))
            .unwrap();
        assert_eq!(total, 5, "{rows:?}");
        let traced: std::collections::HashSet<&str> = rows.iter().map(|r| r["id"].as_str().unwrap()).collect();
        for e in t["entries"].as_array().unwrap() {
            assert!(traced.contains(e["trace"].as_str().unwrap()), "{e}");
        }
        let full = tr
            .store()
            .unwrap()
            .get(t["entries"][0]["trace"].as_str().unwrap(), 0)
            .unwrap()
            .unwrap();
        assert_eq!(full["meta"]["source"], "table");
        assert_eq!(
            (full["meta"]["agent"].as_str(), full["job_id"].as_str()),
            (Some("critic"), Some(id.as_str()))
        );
        assert!(full["rendered_prompt"].is_string() || full["prompt"].is_string());
        // the list, the transcript and the state filter
        let l = call_ok(&hub, "table.list", json!({"state": "concluded"})).await;
        assert_eq!(
            (l["total"].as_u64(), l["items"][0]["outcome"].as_str()),
            (Some(1), Some("approved"))
        );
        assert_eq!(
            call_ok(&hub, "table.list", json!({"state": "running"})).await["total"],
            0
        );
        let md = call_ok(&hub, "table.transcript", json!({"id": id})).await;
        assert!(md["markdown"].as_str().unwrap().contains("## Verdict: approved"));
        let later = call_ok(&hub, "table.get", json!({"id": id, "from": 3})).await;
        assert_eq!(
            (
                later["entries"].as_array().unwrap().len(),
                later["entries_total"].as_u64()
            ),
            (2, Some(5))
        );
        // a concluded table cannot be run again, and deleting it leaves the traces
        assert!(crate::hub::call(&hub, "table.run", &json!({"id": id})).await.is_err());
        call_ok(&hub, "table.delete", json!({"id": id})).await;
        assert!(crate::hub::call(&hub, "table.get", &json!({"id": id})).await.is_err());
        assert_eq!(
            tr.store()
                .unwrap()
                .list(&crate::trace::store::Filter::from_json(&json!({"job": id})))
                .unwrap()
                .0,
            5
        );
        crate::table::forget(&home);
    }

    #[tokio::test]
    async fn a_table_with_no_model_fails_with_a_message_that_says_what_to_do() {
        let home = TestDir::new("table-ops");
        let hub = testing::hub(&home, &["m1"]);
        let made = call_ok(
            &hub,
            "table.create",
            json!({"goal": "g", "agents": ["critic", "scribe"], "run": true}),
        )
        .await;
        let id = made["id"].as_str().unwrap().to_string();
        let t = wait_state(&hub, &id, "failed").await;
        assert!(t["error"].as_str().unwrap().contains("no model"), "{t}");
        assert_eq!(t["entries_total"], 0);
        crate::table::forget(&home);
    }

    #[tokio::test]
    async fn the_owner_decides_a_human_final_table_and_can_stop_and_say_things_through_the_operations() {
        let (home, hub, _model) = rig("No objection.\nVOTE: reject - not sure").await;
        let id = call_ok(&hub, "table.create", json!({"goal": "g", "agents": ["critic", "scribe"], "strategy": "pipeline", "vote_rule": "human_final", "model": "m1", "run": true})).await["id"]
            .as_str()
            .unwrap()
            .to_string();
        let t = wait_state(&hub, &id, "voting").await;
        assert_eq!(t["awaiting"], "decision");
        let said = call_ok(&hub, "table.say", json!({"id": id, "text": "I accept the risk."})).await;
        assert_eq!(said["entry"]["kind"], "human");
        let e = Fail::from(
            crate::hub::call(&hub, "table.decide", &json!({"id": id}))
                .await
                .unwrap_err(),
        );
        assert!(e.message.contains("approve"), "{}", e.message);
        let d = call_ok(
            &hub,
            "table.decide",
            json!({"id": id, "approve": true, "note": "owner's call"}),
        )
        .await;
        assert_eq!(
            (
                d["state"].as_str(),
                d["verdict"]["outcome"].as_str(),
                d["verdict"]["decided_by"].as_str()
            ),
            (Some("concluded"), Some("approved"), Some("human"))
        );
        let again = Fail::from(
            crate::hub::call(&hub, "table.decide", &json!({"id": id, "approve": false}))
                .await
                .unwrap_err(),
        );
        assert_eq!(again.status, 409);
        // the activity log tells the story
        let a = call_ok(&hub, "sentinel.activity", json!({"kind": "table"})).await;
        let kinds: Vec<&str> = a["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["kind"].as_str().unwrap())
            .collect();
        for k in ["table.created", "table.started", "table.awaiting", "table.concluded"] {
            assert!(kinds.contains(&k), "{k} in {kinds:?}");
        }
        crate::table::forget(&home);
    }

    #[tokio::test]
    async fn the_routes_and_the_stream_need_the_owners_token_and_work_with_it() {
        let (home, hub, _model) = rig("Agreed.\nVOTE: approve - ok").await;
        let (addr, _server) = testing::serve(hub.clone()).await;
        let url = format!("http://{addr}");
        let http = reqwest::Client::new();
        assert_eq!(
            http.get(format!("{url}/v1/table/list")).send().await.unwrap().status(),
            401,
            "no token, no table"
        );
        let made: Value = http
            .post(format!("{url}/v1/table/create"))
            .bearer_auth(TOKEN)
            .json(&json!({"goal": "g", "agents": ["critic", "scribe"], "strategy": "pipeline", "model": "m1"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = made["result"]["id"].as_str().unwrap().to_string();
        let list: Value = http
            .get(format!("{url}/v1/table/list?limit=5"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(list["result"]["items"][0]["id"], id.as_str());
        // the stream starts with the table, then carries what happens
        let mut resp = http
            .get(format!("{url}/v1/table/stream?id={id}"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert!(resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream"));
        let run = http
            .post(format!("{url}/v1/table/run"))
            .bearer_auth(TOKEN)
            .json(&json!({"id": id}))
            .send()
            .await
            .unwrap();
        assert_eq!(run.status(), 200);
        let mut seen = String::new();
        // six model calls through the hub take about 3 s each while the whole suite runs, so the table gets 60 s, not 10
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !seen.contains("event: concluded") && std::time::Instant::now() < deadline {
            if let Ok(Ok(Some(chunk))) = tokio::time::timeout(std::time::Duration::from_millis(500), resp.chunk()).await
            {
                seen.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        assert!(seen.starts_with("event: hello"), "{seen}");
        assert!(
            seen.matches("event: entry").count() >= 5 && seen.contains("event: concluded"),
            "{seen}"
        );
        let missing = http
            .get(format!("{url}/v1/table/stream?id=t0000000000"))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), 404);
        crate::table::forget(&home);
    }
}
