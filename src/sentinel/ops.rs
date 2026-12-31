//! The `sentinel.*` operations (so also MCP tools) and `/v1/sentinel/...` routes. Owner only: none of it is in the peer
//! allowlist. `sentinel.a.b` is `/v1/sentinel/a/b`: GET with the arguments in the query string for a read-only
//! operation, POST with a JSON body for any.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};

use axum::extract::{Query as AxQuery, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use super::guard::{self, Shell};
use super::{activity, bridge, quarantine};
use crate::engine::Fail;
use crate::hub::{ApiError, Hub};
use crate::misty::Misty;

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "sentinel", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let t = |d: &str| json!({"type": "string", "description": d});
    let n = |d: &str| json!({"type": "integer", "minimum": 0, "description": d});
    vec![
        op(
            "sentinel.check",
            "Judge a shell command before it runs: ok, warn or block, with the rules that matched (deletes of home or a drive root, credential folders, deletes outside the workspace, git and disk destruction, registry, services, WSL, Docker volumes, ACLs)",
            false,
            false,
            json!({"command": t("the command line"),
                   "workspace": t("the folder the command may change (default: Misty's first folder)"),
                   "allowed": {"type": "array", "items": {"type": "string"}, "description": "more folders it may change (default: Misty's other folders)"},
                   "shell": {"type": "string", "enum": ["auto", "powershell", "cmd", "sh"], "description": "which shell's rules (default: all)"}}),
            &["command"],
        ),
        op(
            "sentinel.activity",
            "The activity log, newest first: tool calls and their outcome, approval requests and answers, guard refusals, round-table events, quarantine keeps, bridge pushes",
            false,
            false,
            json!({"kind": t("tool, approval (request and answer), quarantine, bridge, table, guard, ..."), "actor": t("misty, owner, table, bridge"),
                   "status": t("ok, denied, error, waiting, allowed, refused, ..."), "run": t("a Misty run id"),
                   "q": t("text in the subject or the details"), "since_ms": n("from this time (unix ms)"), "until_ms": n("until this time"),
                   "limit": {"type": "integer", "minimum": 1, "maximum": 500}, "offset": n("skip this many")}),
            &[],
        ),
        op(
            "sentinel.activity.prune",
            "Delete activity records older than a number of days",
            true,
            true,
            json!({"days": {"type": "integer", "minimum": 1}}),
            &["days"],
        ),
        op(
            "sentinel.quarantine.list",
            "Files kept before fs_write replaced them (id, original path, size, checksum, when)",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "sentinel.quarantine.restore",
            "Put a kept file back (where it was, or `to`); a file that is there now is kept first when overwrite is true",
            true,
            false,
            json!({"id": t("an id from sentinel.quarantine.list"), "to": t("another full path"), "overwrite": {"type": "boolean"}}),
            &["id"],
        ),
        op(
            "sentinel.quarantine.purge",
            "Delete one kept file for good, or all kept longer than a number of days",
            true,
            true,
            json!({"id": t("an id from sentinel.quarantine.list"), "older_than_days": n("every copy older than this")}),
            &[],
        ),
        op(
            "sentinel.config.get",
            "The AgentSentinel bridge's settings (the token is never shown, only whether one is set)",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "sentinel.config.set",
            "Set up the bridge to an AgentSentinel daemon: its address and token, what to call this hub, whether to push by itself",
            true,
            false,
            json!({"url": t("the daemon, for example http://127.0.0.1:8080"), "token": t("the daemon's bearer token (or set AGENT_SENTINEL_TOKEN)"),
                   "agent_id": t("what the records call this hub (default modelmistress)"), "scope": t("a scope for records with none of their own"),
                   "auto": {"type": "boolean", "description": "push finished traces by itself, every few seconds"},
                   "send_text": {"type": "boolean", "description": "send prompts, answers and reasoning (off: only timings, sizes and status)"},
                   "batch": {"type": "integer", "minimum": 1, "maximum": 200}, "timeout_s": {"type": "integer", "minimum": 1, "maximum": 300}}),
            &[],
        ),
        op(
            "sentinel.bridge.status",
            "What the bridge has sent, what it last said, and its settings",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "sentinel.bridge.test",
            "Send an empty batch to the daemon to check the address and the token",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "sentinel.bridge.push",
            "Send traces (and concluded round tables as decisions) the daemon has not had yet to its insight ingest",
            true,
            false,
            json!({"ids": {"type": "array", "items": {"type": "string"}, "description": "only these traces"},
                   "since_ms": n("traces that began after this time"), "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "newest traces looked at (default 100)"},
                   "tables": {"type": "boolean", "description": "also concluded round tables (default true)"}, "resend": {"type": "boolean", "description": "send them again even if sent before"}}),
            &[],
        ),
    ]
    .into_iter()
    .chain(super::telemetry::telemetry_ops())
    .collect()
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str, Fail> {
    a.get(k)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Fail::invalid(format!("{k} is required")))
}

fn io(e: String) -> Fail {
    Fail::new(500, "io", e)
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    let home = &hub.engine.home;
    Ok(match id {
        "sentinel.check" => {
            let command = text(a, "command")?;
            let shell = Shell::parse(a["shell"].as_str().unwrap_or(""))
                .ok_or_else(|| Fail::invalid("shell is auto, powershell, cmd or sh"))?;
            let (workspace, allowed): (Option<String>, Vec<String>) =
                match a["workspace"].as_str().filter(|w| !w.is_empty()) {
                    Some(w) => (
                        Some(w.to_string()),
                        a["allowed"]
                            .as_array()
                            .map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                            .unwrap_or_default(),
                    ),
                    None => {
                        let misty = Misty::get(hub)?;
                        let roots = misty.cfg.read().roots_or_default(&misty.dir);
                        let mut s: Vec<String> = roots.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                        let first = if s.is_empty() { None } else { Some(s.remove(0)) };
                        (first, s)
                    }
                };
            let allowed_refs: Vec<&str> = allowed.iter().map(String::as_str).collect();
            let v = guard::check(command, workspace.as_deref(), &allowed_refs, shell);
            json!({"level": v.level, "risks": v.risks, "explain": v.explain(), "workspace": workspace})
        }
        "sentinel.activity" => {
            let (total, items) = activity::query(home, &activity::Query::from_json(a)).map_err(io)?;
            json!({"total": total, "items": items, "summary": activity::summary(home).map_err(io)?})
        }
        "sentinel.activity.prune" => {
            let days = a["days"]
                .as_u64()
                .filter(|d| *d > 0)
                .ok_or_else(|| Fail::invalid("days is required (1 or more)"))?;
            json!({"deleted": activity::prune(home, days).map_err(io)?})
        }
        "sentinel.quarantine.list" => json!({"items": quarantine::list(home)}),
        "sentinel.quarantine.restore" => {
            let to = a["to"].as_str().filter(|p| !p.is_empty()).map(Path::new);
            quarantine::restore(home, text(a, "id")?, to, a["overwrite"].as_bool().unwrap_or(false))
                .map_err(Fail::invalid)?
        }
        "sentinel.quarantine.purge" => {
            let id = a["id"].as_str().filter(|i| !i.is_empty());
            json!({"purged": quarantine::purge(home, id, a["older_than_days"].as_u64()).map_err(Fail::invalid)?})
        }
        "sentinel.config.get" => bridge::Config::load(home).shown(),
        "sentinel.config.set" => bridge::set_config(home, a)?.shown(),
        "sentinel.bridge.status" => bridge::status(home),
        "sentinel.bridge.test" => bridge::test(home).await?,
        "sentinel.bridge.push" => bridge::push(hub, a).await?,
        other => match super::telemetry::dispatch(home, other, a).await? {
            Some(v) => v,
            None => return Err(Fail::not_found(format!("no operation {other}"))),
        },
    })
}

/// The shell rules for a command Misty is about to run: the first folder she may reach is the workspace, the rest are
/// folders it may also change.
pub fn judge_shell(roots: &[PathBuf], command: &str) -> guard::Verdict {
    let strs: Vec<String> = roots.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let allowed: Vec<&str> = strs.iter().skip(1).map(String::as_str).collect();
    guard::check(command, strs.first().map(String::as_str), &allowed, Shell::Auto)
}

// ---- REST --------------------------------------------------------------------------------------------------------------

/// A query string's values as JSON: whole numbers and `true`/`false` become numbers and booleans (every operation here
/// takes its numbers and flags that way), the rest stays text.
pub fn query_args(q: HashMap<String, String>) -> Value {
    Value::Object(
        q.into_iter()
            .map(|(k, v)| {
                let val = if let Ok(n) = v.parse::<i64>() {
                    json!(n)
                } else if v == "true" || v == "false" {
                    json!(v == "true")
                } else {
                    json!(v)
                };
                (k, val)
            })
            .collect(),
    )
}

async fn run_op(hub: Hub, op: String, args: Value) -> Result<Json<Value>, ApiError> {
    if !args.is_object() {
        return Err(Fail::invalid("the body must be a JSON object").into());
    }
    let r = crate::hub::call(&hub, &op, &args).await?;
    Ok(Json(json!({"result": r})))
}

/// `group.a.b` is `/v1/group/a/b`.
pub fn route_of(op: &str) -> String {
    format!("/v1/{}", op.replace('.', "/"))
}

/// One route per operation: POST for all, GET too for the read-only ones.
pub fn rest_routes(ops: Vec<Value>) -> Router<Hub> {
    let mut r = Router::new();
    for o in ops {
        let id = o["id"].as_str().unwrap_or("").to_string();
        let (idp, idg) = (id.clone(), id.clone());
        let posting = post(move |State(hub): State<Hub>, body: Option<Json<Value>>| {
            let (op, args) = (idp.clone(), body.map(|Json(v)| v).unwrap_or(json!({})));
            async move { run_op(hub, op, args).await }
        });
        let method = if o["mutating"].as_bool().unwrap_or(true) {
            posting
        } else {
            posting.merge(get(
                move |State(hub): State<Hub>, AxQuery(q): AxQuery<HashMap<String, String>>| {
                    let op = idg.clone();
                    async move { run_op(hub, op, query_args(q)).await }
                },
            ))
        };
        r = r.route(&route_of(&id), method);
    }
    r
}

/// `GET /v1/sentinel/stream`: each new telemetry event as it is stored. History comes from
/// `sentinel.events`. This route is not a hub operation, so opening it does not record another event.
async fn stream(State(hub): State<Hub>) -> Result<impl IntoResponse, ApiError> {
    let mut rx = super::telemetry::subscribe(&hub.engine.home).map_err(|e| Fail::new(500, "io", e))?;
    let events = async_stream::stream! {
        loop {
            match rx.recv().await {
                Ok(v) => {
                    yield Ok::<_, Infallible>(Event::default().event("event").data(v.to_string()));
                }
                Err(RecvError::Lagged(n)) => {
                    yield Ok(Event::default().event("lagged").data(json!({"missed": n}).to_string()));
                }
                Err(RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

pub fn routes() -> Router<Hub> {
    rest_routes(operations()).route("/v1/sentinel/stream", get(stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, TestDir};

    #[test]
    fn the_operations_are_well_formed_and_their_routes_do_not_collide() {
        let ops = operations();
        let mut ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
        for o in &ops {
            assert!(o["id"].as_str().unwrap().starts_with("sentinel."));
            let s = &o["input_schema"];
            for r in s["required"].as_array().unwrap() {
                assert!(s["properties"].get(r.as_str().unwrap()).is_some(), "{o}");
            }
        }
        assert_eq!(route_of("sentinel.activity.prune"), "/v1/sentinel/activity/prune");
        let q: HashMap<String, String> = [("limit", "5"), ("auto", "true"), ("q", "7up")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let v = query_args(q);
        assert_eq!(
            (&v["limit"], &v["auto"], &v["q"]),
            (&json!(5), &json!(true), &json!("7up"))
        );
    }

    #[test]
    fn misty_judges_a_command_against_her_own_folders() {
        let d = TestDir::new("sent-judge");
        const SEP: char = std::path::MAIN_SEPARATOR;
        let roots = vec![d.join("ws"), d.join("other")];
        let inside = format!("Remove-Item -Recurse -Force {}{SEP}build", d.join("ws").display());
        assert_eq!(judge_shell(&roots, &inside).level, "ok");
        let outside = format!("Remove-Item -Recurse -Force {}{SEP}data", d.join("elsewhere").display());
        assert_eq!(judge_shell(&roots, &outside).level, "block");
        let second = format!("Remove-Item -Recurse -Force {}{SEP}x", d.join("other").display());
        assert_eq!(judge_shell(&roots, &second).level, "ok");
    }

    #[tokio::test]
    async fn the_operations_work_through_the_hub() {
        let home = TestDir::new("sent-ops");
        let hub = testing::hub(&home, &[]);
        // the guard, with an explicit workspace
        let r = crate::hub::call(
            &hub,
            "sentinel.check",
            &json!({"command": "rm -rf ~", "workspace": "X:\\work"}),
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(r["level"], "block");
        assert!(r["explain"].as_str().unwrap().contains("home folder"));
        assert!(
            crate::hub::call(&hub, "sentinel.check", &json!({"command": "ls", "shell": "fish"}))
                .await
                .is_err()
        );
        // the bridge says what is missing, the token never shows
        assert!(crate::hub::call(&hub, "sentinel.bridge.test", &json!({}))
            .await
            .is_err());
        let c = crate::hub::call(
            &hub,
            "sentinel.config.set",
            &json!({"url": "http://127.0.0.1:1", "token": "zzz"}),
        )
        .await
        .ok()
        .unwrap();
        assert!(!c.to_string().contains("zzz") && c["token_set"] == true);
        let c2 = crate::hub::call(&hub, "sentinel.config.get", &json!({}))
            .await
            .ok()
            .unwrap();
        assert_eq!(c2["url"], "http://127.0.0.1:1");
        // the log and the quarantine
        activity::log(&home, "misty", "tool", "calc", "ok", None, json!({}));
        let a = crate::hub::call(&hub, "sentinel.activity", &json!({"kind": "tool"}))
            .await
            .ok()
            .unwrap();
        assert_eq!(a["total"], 1);
        let f = home.join("f.txt");
        std::fs::write(&f, "v1").unwrap();
        let id = quarantine::keep(&home, &f, "t").unwrap().unwrap();
        let l = crate::hub::call(&hub, "sentinel.quarantine.list", &json!({}))
            .await
            .ok()
            .unwrap();
        assert_eq!(l["items"].as_array().unwrap().len(), 1);
        std::fs::write(&f, "v2").unwrap();
        let e = crate::hub::call(&hub, "sentinel.quarantine.restore", &json!({"id": id})).await;
        assert!(e.is_err(), "the file is there: refused without overwrite");
        let r = crate::hub::call(
            &hub,
            "sentinel.quarantine.restore",
            &json!({"id": id, "overwrite": true}),
        )
        .await
        .ok()
        .unwrap();
        assert_eq!(r["id"], id.as_str());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v1");
        let p = crate::hub::call(&hub, "sentinel.activity.prune", &json!({"days": 30}))
            .await
            .ok()
            .unwrap();
        assert_eq!(p["deleted"], 0);
        crate::sentinel::forget(&home);
    }
}
