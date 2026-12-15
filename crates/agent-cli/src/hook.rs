//! mm-agent hook: the commands a coding host runs on its events. They fail open (any problem means no output and
//! exit 0), are bounded (input size and total time), and never change a project file: only the metrics hook
//! appends to its own log, and only where the project has set up `.mm-agent`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use mm_agent_core::effort::Stakes;
use mm_agent_core::metrics::{self, Event};
use mm_agent_core::project::{self, ROUTE_MARKER};
use mm_agent_core::route::{decide, signals_from_text, Classes};
use serde_json::{json, Value};

/// The most input a hook reads.
const MAX_INPUT: u64 = 256 * 1024;
/// The most a hook may take before it gives up.
const MAX_TIME: Duration = Duration::from_secs(3);
/// The most text a hook adds to the host's context.
const MAX_OUTPUT: usize = 4000;
/// The metrics log is moved aside at this size.
const MAX_LOG: u64 = 1024 * 1024;
const CONTEXT_PEEK: u64 = 1500;

pub const NAMES: [&str; 4] = ["route-gate", "session-start", "subagent-context", "metrics"];

fn clip(mut text: String) -> String {
    if text.len() > MAX_OUTPUT {
        let mut end = MAX_OUTPUT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

fn context_output(event: &str, text: String) -> Value {
    json!({ "hookSpecificOutput": { "hookEventName": event, "additionalContext": clip(text) } })
}

fn project_dir(input: &Value) -> PathBuf {
    input["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default()
}

fn short(v: &Value) -> Option<String> {
    v.as_str()
        .map(|s| s.chars().filter(|c| !c.is_control()).take(100).collect())
}

fn peek(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(CONTEXT_PEEK)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// What the named hook says for this input; `None` is silence.
pub fn handle(name: &str, input: &Value) -> Option<Value> {
    let dir = project_dir(input);
    match name {
        "route-gate" => {
            let prompt = input["prompt"].as_str()?;
            let role = decide(signals_from_text(prompt));
            let class = Classes::builtin().class_for(role, Stakes::Normal);
            let role = serde_json::to_value(role).ok()?;
            let class = serde_json::to_value(class).ok()?;
            Some(context_output(
                "UserPromptSubmit",
                format!(
                    "Route gate: this looks like `{}` work (model class `{}`). {} Start your answer with a line \
                     `{ROUTE_MARKER} <role> -> <subagent or self>`. See .mm-agent/delegation.md.",
                    role.as_str()?,
                    class.as_str()?,
                    project::route_table()
                ),
            ))
        }
        "session-start" => {
            let health = project::check(&dir)?;
            let bad: Vec<&str> = health
                .checks
                .iter()
                .filter(|c| !c.ok)
                .map(|c| c.name.as_str())
                .collect();
            let mut text =
                String::from("mm-agent protocols are installed here: read the one that fits in .mm-agent/protocols/.");
            if !bad.is_empty() {
                text.push_str(&format!(
                    " Not healthy: {}. Run `mm-agent project check`.",
                    bad.join(", ")
                ));
            }
            Some(context_output("SessionStart", text))
        }
        "subagent-context" => {
            if !dir.join(project::MANIFEST).is_file() {
                return None;
            }
            let mut text = String::from(
                "Follow .mm-agent/box.md. Change only the files in your brief. Label outside claims CONFIRMED, \
                 DISAGREEMENT, REPORTED or UNVERIFIED. End with PASS or FAIL for each check.",
            );
            if let Some(context) = peek(&dir.join(".mm-agent/context.md")) {
                text.push_str("\nProject context:\n");
                text.push_str(&context);
            }
            Some(context_output("SubagentStart", text))
        }
        "metrics" => {
            if !dir.join(project::DIR).is_dir() {
                return None;
            }
            let log = std::env::var_os("MM_AGENT_METRICS")
                .map(PathBuf::from)
                .unwrap_or_else(|| dir.join(project::DIR).join("metrics.jsonl"));
            let at = Utc::now();
            let session = short(&input["session_id"]).unwrap_or_default();
            let event = match input["hook_event_name"].as_str()? {
                "Stop" => Event::Turn {
                    at,
                    session,
                    model: short(&input["model"]),
                    route_marker: input["last_assistant_message"]
                        .as_str()
                        .is_some_and(|m| m.trim_start().starts_with(ROUTE_MARKER)),
                },
                "SubagentStart" => Event::DispatchStart {
                    at,
                    session,
                    id: short(&input["agent_id"])?,
                    agent: short(&input["agent_type"]).unwrap_or_default(),
                    model: short(&input["model"]),
                },
                "SubagentStop" => Event::DispatchEnd {
                    at,
                    session,
                    id: short(&input["agent_id"])?,
                    input_tokens: None,
                    output_tokens: None,
                },
                _ => return None,
            };
            let _ = metrics::append(&log, &event, MAX_LOG);
            None
        }
        _ => None,
    }
}

/// Reads at most `MAX_INPUT` bytes of standard input.
fn read_input() -> Option<Value> {
    let mut bytes = Vec::new();
    std::io::stdin().take(MAX_INPUT).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Runs a hook. Always returns 0: a hook that cannot do its job says nothing. `MM_AGENT_HOOKS=off` silences all.
pub fn run(name: &str) -> i32 {
    if std::env::var("MM_AGENT_HOOKS").is_ok_and(|v| v == "off") {
        return 0;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let name = name.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(read_input().and_then(|input| handle(&name, &input)));
    });
    if let Ok(Some(out)) = rx.recv_timeout(MAX_TIME) {
        println!("{out}");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use mm_agent_core::project::{install, Level, Options};

    fn text(v: &Value) -> &str {
        v["hookSpecificOutput"]["additionalContext"].as_str().unwrap()
    }

    #[test]
    fn route_gate_names_the_role_and_class_and_stays_short() {
        let out = handle("route-gate", &json!({ "prompt": "review this diff and attack it" })).unwrap();
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
        assert!(text(&out).contains("`attack_review`") && text(&out).contains("`frontier`"));
        assert!(text(&out).len() <= MAX_OUTPUT);
        assert!(handle("route-gate", &json!({})).is_none());
    }

    #[test]
    fn nonsense_and_unknown_hooks_are_silent() {
        let nowhere = json!({ "cwd": "/no/such/folder/here" });
        assert!(handle("nope", &json!({})).is_none());
        assert!(handle("subagent-context", &nowhere).is_none());
        assert!(handle("session-start", &nowhere).is_none());
        assert!(handle("metrics", &nowhere).is_none());
    }

    #[test]
    fn output_is_cut_to_the_bound() {
        assert_eq!(clip("e\u{301}".repeat(MAX_OUTPUT)).len(), MAX_OUTPUT);
    }

    #[test]
    fn project_hooks_read_the_install_and_metrics_append_only_to_their_log() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut o = Options::new(dir, Level::Full);
        o.home = Some(dir.join("elsewhere"));
        install(&o).unwrap();
        let cwd = dir.to_str().unwrap();
        assert!(text(&handle("session-start", &json!({ "cwd": cwd })).unwrap()).contains("protocols"));
        let sub = handle("subagent-context", &json!({ "cwd": cwd })).unwrap();
        assert!(text(&sub).contains("Project context"));

        let before = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
        for ev in [
            json!({ "cwd": cwd, "hook_event_name": "SubagentStart", "session_id": "s", "agent_id": "a1", "agent_type": "mm-builder" }),
            json!({ "cwd": cwd, "hook_event_name": "SubagentStop", "session_id": "s", "agent_id": "a1" }),
            json!({ "cwd": cwd, "hook_event_name": "Stop", "session_id": "s", "last_assistant_message": "Route: build -> self\nok" }),
            json!({ "cwd": cwd, "hook_event_name": "Stop", "session_id": "s" }),
        ] {
            assert!(handle("metrics", &ev).is_none());
        }
        let sum = metrics::summary(&dir.join(".mm-agent/metrics.jsonl"), None).unwrap();
        assert_eq!(
            (sum.turns, sum.turns_with_route_marker, sum.dispatches, sum.finished),
            (2, 1, 1, 1)
        );
        assert_eq!(std::fs::read_to_string(dir.join("AGENTS.md")).unwrap(), before);
    }
}
