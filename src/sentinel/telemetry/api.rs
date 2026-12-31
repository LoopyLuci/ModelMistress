//! Hub operations for the telemetry store. The live tail is a route, not an operation: it does not
//! pass through `hub::call`, so reading it does not record another event.

use std::path::Path;

use serde_json::{json, Value};

use crate::engine::Fail;

use super::export;
use super::query;
use super::store::Search;
use super::{pipe, GENESIS};

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "sentinel", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let t = |d: &str| json!({"type": "string", "description": d});
    let n = |d: &str| json!({"type": "integer", "minimum": 0, "description": d});
    let b = |d: &str| json!({"type": "boolean", "description": d});
    vec![
        op("sentinel.events", "Agent telemetry events, newest first. Audit reads are hidden unless include_audit is true", false, false,
           json!({"kind": t("gen_ai.chat, gen_ai.tool, hub.op, roundtable.vote, ..."), "name": t("event name"), "agent": t("agent id"),
                  "session": t("session id"), "trace_id": t("32 hex trace id"), "status": t("ok or error"), "q": t("full-text search"),
                  "since_ms": n("unix ms"), "until_ms": n("unix ms"), "limit": n("1 to 500, default 100"), "offset": n("skip this many"),
                  "include_audit": b("include sentinel read ops")}), &[]),
        op("sentinel.trace", "One trace as a tree: each event and the events whose parent span is it", false, false,
           json!({"trace_id": t("32 hex trace id")}), &["trace_id"]),
        op("sentinel.timeline", "One agent's events in time order", false, false,
           json!({"agent": t("agent id"), "since_ms": n("unix ms"), "limit": n("default 100")}), &["agent"]),
        op("sentinel.rollups", "Token, cost and error totals. Tokens are summed from gen_ai.chat and gen_ai.invoke only", false, false,
           json!({"since_ms": n("unix ms"), "until_ms": n("unix ms")}), &[]),
        op("sentinel.anomalies", "Tool-call loops, repeated failures, prompt-injection phrases, and unusual side effects in a recent window", false, false,
           json!({"since_ms": n("unix ms, default five minutes ago")}), &[]),
        op("sentinel.explain", "A plain account of a trace or an agent: routes, tools, errors, verdicts and handoffs. Does not call a model", false, false,
           json!({"trace_id": t("a trace"), "agent": t("an agent id, used when trace_id is empty"), "limit": n("events when explaining an agent")}), &[]),
        op("sentinel.export.jsonl", "Write events as JSONL under the home folder. The path cannot leave that folder", true, false,
           json!({"path": t("a path under the home folder"), "kind": t("optional filter"), "since_ms": n("unix ms"), "until_ms": n("unix ms"), "limit": n("page size")}), &["path"]),
        op("sentinel.export.otlp", "An OTLP/HTTP JSON document of recent events. With url, POST it once (no redirects, 15s). Without url, return the document", true, false,
           json!({"url": t("optional collector URL"), "since_ms": n("unix ms"), "until_ms": n("unix ms"), "limit": n("how many events")}), &[]),
        op("sentinel.telemetry.status", "Queue depth, drop count, write errors, chain tip, and retention settings. The HMAC key is never returned", false, false, json!({}), &[]),
        op("sentinel.telemetry.retain", "Delete a prefix of events older than a number of days and move the chain anchor forward", true, true,
           json!({"days": {"type": "integer", "minimum": 1, "description": "keep this many days"}}), &["days"]),
        op("sentinel.telemetry.verify", "Recompute the hash chain. Fails when a stored row was changed", false, false, json!({}), &[]),
        op("sentinel.telemetry.rotate", "Close the database, archive it, and start a new chain anchored at the previous tip", true, false, json!({}), &[]),
        op("sentinel.telemetry.config", "Retention days, rotation size, and host-sample interval", false, false, json!({}), &[]),
        op("sentinel.telemetry.config.set", "Change retention days, rotation megabytes (0 keeps one file), and the host sample interval in seconds (0 disables it)", true, false,
           json!({"retain_days": n("1 to 3650"), "rotate_mb": n("0 to 4096"), "sample_s": n("0 to 3600")}), &[]),
    ]
}

fn io(e: String) -> Fail {
    Fail::new(500, "io", e)
}

fn search_of(a: &Value) -> Search {
    Search {
        kind: a.get("kind").and_then(|v| v.as_str()).map(str::to_string),
        since_ms: a.get("since_ms").and_then(|v| v.as_i64()),
        until_ms: a.get("until_ms").and_then(|v| v.as_i64()),
        limit: a.get("limit").and_then(|v| v.as_u64()).unwrap_or(200),
        include_audit: true,
        ..Search::default()
    }
}

pub async fn dispatch(home: &Path, id: &str, a: &Value) -> Result<Option<Value>, Fail> {
    let out = match id {
        "sentinel.events" => query::search_value(home, a).map_err(io)?,
        "sentinel.trace" => {
            let id = a
                .get("trace_id")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fail::invalid("trace_id is required"))?;
            query::trace_of(home, id).map_err(io)?
        }
        "sentinel.timeline" => {
            let agent = a
                .get("agent")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fail::invalid("agent is required"))?;
            query::timeline(
                home,
                agent,
                a.get("since_ms").and_then(|v| v.as_i64()),
                a.get("limit").and_then(|v| v.as_u64()).unwrap_or(100),
            )
            .map_err(io)?
        }
        "sentinel.rollups" => query::rollups(
            home,
            a.get("since_ms").and_then(|v| v.as_i64()),
            a.get("until_ms").and_then(|v| v.as_i64()),
        )
        .map_err(io)?,
        "sentinel.anomalies" => query::anomalies(home, a.get("since_ms").and_then(|v| v.as_i64())).map_err(io)?,
        "sentinel.explain" => query::explain(home, a).map_err(Fail::invalid)?,
        "sentinel.export.jsonl" => {
            let path = a
                .get("path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Fail::invalid("path is required"))?;
            export::write_jsonl(home, path, &search_of(a)).map_err(Fail::invalid)?
        }
        "sentinel.export.otlp" => {
            let doc = export::otlp_document(home, &search_of(a)).map_err(io)?;
            if let Some(url) = a.get("url").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                let status = export::post_otlp(url, &doc)
                    .await
                    .map_err(|e| Fail::new(502, "otlp", e))?;
                json!({"status": status, "spans": doc["resourceSpans"][0]["scopeSpans"][0]["spans"].as_array().map(|s| s.len()).unwrap_or(0)})
            } else {
                doc
            }
        }
        "sentinel.telemetry.status" => {
            let mut v = pipe::status(home).map_err(io)?;
            v["genesis"] = json!(GENESIS);
            v
        }
        "sentinel.telemetry.retain" => {
            let days = a
                .get("days")
                .and_then(|v| v.as_u64())
                .filter(|d| *d >= 1)
                .ok_or_else(|| Fail::invalid("days is required (1 or more)"))?;
            json!({"deleted": pipe::retain(home, days).map_err(io)?})
        }
        "sentinel.telemetry.verify" => json!({"events": pipe::verify(home).map_err(|e| Fail::new(409, "chain", e))?}),
        "sentinel.telemetry.rotate" => json!({"archive": pipe::rotate_now(home).map_err(io)?}),
        "sentinel.telemetry.config" => pipe::status(home).map_err(io)?,
        "sentinel.telemetry.config.set" => {
            if let Some(days) = a.get("retain_days").and_then(|v| v.as_u64()) {
                if !(1..=3650).contains(&days) {
                    return Err(Fail::invalid("retain_days is 1 to 3650"));
                }
                pipe::set_setting(home, "retain_days", &days.to_string()).map_err(io)?;
            }
            if let Some(mb) = a.get("rotate_mb").and_then(|v| v.as_u64()) {
                if mb > 4096 {
                    return Err(Fail::invalid("rotate_mb is 0 to 4096"));
                }
                pipe::set_setting(home, "rotate_mb", &mb.to_string()).map_err(io)?;
            }
            if let Some(s) = a.get("sample_s").and_then(|v| v.as_u64()) {
                if s > 3600 {
                    return Err(Fail::invalid("sample_s is 0 to 3600"));
                }
                pipe::set_setting(home, "sample_s", &s.to_string()).map_err(io)?;
            }
            pipe::status(home).map_err(io)?
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}
