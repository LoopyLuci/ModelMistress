//! Hermes Agent and OpenCode, driven from the hub. The owner starts a run with a prompt and a folder; the hub starts the
//! agent as an ACP server (`hermes acp`, `opencode acp`), follows what it sends, answers its permission requests when
//! the owner says so, and stops it on request. The owner reaches all of it through the `agent.*` operations (MCP tools
//! with `mcp --all-tools`) and through `model-mistress agent` (see `cli.rs`).
//!
//! A run can use a model this hub serves: the hub makes a peer key that allows only that model, hands it to the agent
//! through the environment, and revokes it when the run ends. Without `served_model` the agent keeps its own setup.
//! Owner only: a peer key never reaches these operations.
//!
//! Layout: `kinds.rs` (the two programs and their settings), `acp.rs` (the protocol over stdio), `run.rs` (the run
//! store and its driver), `cli.rs` (the terminal commands). The protocol and the settings are checked against the
//! installed programs in `tests.rs` and in the live runs described in docs/agents.md.

pub mod acp;
pub mod cli;
pub mod kinds;
pub mod run;

#[cfg(test)]
mod tests;

pub use run::{Agents, MAX_ACTIVE};

use crate::engine::Fail;
use crate::hub::{Hub, VERSION};
use serde_json::{json, Value};

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "agent", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let id = json!({"type": "string", "description": "a run's id, from agent.start or agent.list"});
    let agent = json!({"type": "string", "enum": ["hermes", "opencode"], "description": "which agent program"});
    let approval = json!({"type": "string", "enum": ["ask", "deny", "allow"],
                          "description": "a permission request the agent makes: wait for agent.respond (default), refuse it, or allow it once"});
    vec![
        op(
            "agent.status",
            "Hermes Agent and OpenCode: whether each is installed where the hub can find it, its version, and how many runs are going",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "agent.start",
            "Start an agent (hermes or opencode) on a prompt in a folder. Returns the run at once; follow it with agent.output. The agent's permission requests wait for agent.respond unless approval says otherwise. served_model makes the agent use a model this hub serves (loaded first, if needed); model picks the agent's own model",
            true,
            false,
            json!({"agent": agent, "prompt": {"type": "string", "description": "what the agent should do"},
                   "cwd": {"type": "string", "description": "an existing folder, absolute: the agent works in it"},
                   "approval": approval,
                   "max_minutes": {"type": "integer", "minimum": 1, "maximum": 480, "description": "the run is stopped after this long (default 30)"},
                   "served_model": {"type": "string", "description": "a model this hub serves; the agent is given a peer key that allows only it"},
                   "model": {"type": "string", "description": "the agent's own model id, when served_model is not given"},
                   "config": {"type": "object", "additionalProperties": {"type": "string"},
                              "description": "the agent's own options, by id and value, set before the prompt (for Hermes: reasoning_effort, such as none or low). The agent must offer each value, or the run fails"}}),
            &["agent", "prompt", "cwd"],
        ),
        op(
            "agent.list",
            "The agent runs, newest first: active (going), finished, or all",
            false,
            false,
            json!({"state": {"type": "string", "enum": ["active", "finished", "all"]}}),
            &[],
        ),
        op(
            "agent.get",
            "A run's state and its answer so far (the agent's messages, the end of them when long), its stop reason or error, and any permission request waiting for an answer",
            false,
            false,
            json!({"id": id}),
            &["id"],
        ),
        op(
            "agent.output",
            "A run's events from a sequence number on (messages, thoughts, tool calls, permission requests and answers, stderr-free log lines), a page at a time. Pass next back as from to continue",
            false,
            false,
            json!({"id": id, "from": {"type": "integer", "minimum": 0}, "limit": {"type": "integer", "minimum": 1, "maximum": 1000}}),
            &["id"],
        ),
        op(
            "agent.respond",
            "Answer the permission request a run is waiting on: decision allow or deny, or option_id to pick one of the options it offered",
            true,
            false,
            json!({"id": id, "decision": {"type": "string", "enum": ["allow", "deny"]}, "option_id": {"type": "string"}}),
            &["id"],
        ),
        op(
            "agent.stop",
            "Stop a running agent: it is asked to cancel, and its process is ended if it does not stop within 15 seconds",
            true,
            false,
            json!({"id": id}),
            &["id"],
        ),
        op(
            "agent.delete",
            "Delete a finished run's folder: its events, record and settings",
            true,
            true,
            json!({"id": id}),
            &["id"],
        ),
    ]
}

/// Dispatches an `agent.*` operation.
pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    match id {
        "agent.status" => status(hub).await,
        "agent.start" => run::start(hub, a),
        "agent.list" => list(hub, a["state"].as_str().unwrap_or("all")),
        "agent.get" => get(hub, arg(a, "id")?),
        "agent.output" => {
            let from = a.get("from").and_then(Value::as_u64).unwrap_or(0);
            let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(200).clamp(1, 1000) as usize;
            run::output(hub, arg(a, "id")?, from, limit)
        }
        "agent.respond" => {
            let option = a.get("option_id").and_then(Value::as_str).map(str::to_string);
            run::respond(hub, arg(a, "id")?, option, a.get("decision").and_then(Value::as_str))
        }
        "agent.stop" => run::stop(hub, arg(a, "id")?),
        "agent.delete" => run::delete(hub, arg(a, "id")?),
        other => Err(Fail::not_found(format!("no operation {other}"))),
    }
}

fn arg<'a>(a: &'a Value, key: &str) -> Result<&'a str, Fail> {
    a.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Fail::invalid(format!("needs \"{key}\": a string")))
}

/// `agent.status`: each program, found or not, with its version, and the runs going.
async fn status(hub: &Hub) -> Result<Value, Fail> {
    let mut agents = Vec::new();
    for kind in kinds::Kind::ALL {
        let path = kinds::find_program(kind);
        let version = match &path {
            Some(p) => kinds::version(p).await,
            None => None,
        };
        agents.push(
            json!({"agent": kind, "installed": path.is_some(), "path": path, "version": version,
                           "set_with": kind.override_var(), "acp_args": kind.acp_args()}),
        );
    }
    Ok(
        json!({"agents": agents, "hub_version": VERSION, "active_runs": hub.agents.active_count(),
              "max_active_runs": MAX_ACTIVE,
              "served_at": crate::protocols::SELF_URL.get()}),
    )
}

/// `agent.list`: every run on disk, filtered by state group.
fn list(hub: &Hub, state: &str) -> Result<Value, Fail> {
    let want = match state {
        "active" => Some(true),
        "finished" => Some(false),
        "all" => None,
        other => return Err(Fail::invalid(format!("state is active, finished or all, not {other}"))),
    };
    let rows: Vec<Value> = hub
        .agents
        .all_records()
        .into_iter()
        .filter(|r| want.is_none_or(|active| r.state.active() == active))
        .map(|r| {
            let live = hub.agents.live.lock().get(&r.id).cloned();
            run::view(&r, live.as_ref())
        })
        .collect();
    Ok(json!({"runs": rows}))
}

/// `agent.get`: a run's summary and its answer so far.
fn get(hub: &Hub, id: &str) -> Result<Value, Fail> {
    let (rec, live) = hub.agents.record_of(id)?;
    let (answer, truncated) = run::answer(hub, id)?;
    let mut shown = run::view(&rec, live.as_ref());
    shown["answer"] = json!(answer);
    shown["answer_truncated"] = json!(truncated);
    Ok(shown)
}

/// On startup: runs that were going are marked lost (see `run::resume`).
pub fn resume(hub: &Hub) {
    run::resume(hub);
}
