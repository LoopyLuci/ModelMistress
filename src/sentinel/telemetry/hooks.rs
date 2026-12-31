//! One-line capture points. Each function returns nothing and never panics: a failure is counted
//! on the queue and the agent continues.
//!
//! Branches that are not in this tree call these the same way. The exact lines are in
//! `docs/sentinel/agent-telemetry.md`.

use std::path::Path;

use serde_json::{json, Value};

use super::pipe::{self, Event};

fn safe(f: impl FnOnce()) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
}

fn fire(home: &Path, ev: Event) {
    pipe::emit(home, ev);
}

fn cut(s: &str, n: usize) -> String {
    super::redact::cut(s, n)
}

/// A model call. `kind` is `gen_ai.chat` (a full turn) or `gen_ai.invoke` (the engine counter).
/// Token rollups add only those two kinds, so a traced chat must not emit both.
pub struct ModelObs<'a> {
    pub kind: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub latency_ms: i64,
    pub ttft_ms: Option<i64>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
    pub tokens_per_second: Option<f64>,
    pub cost_usd: Option<f64>,
    pub finish: Option<&'a str>,
    pub ok: bool,
    pub error: Option<&'a str>,
    pub params: &'a Value,
    pub prompt_preview: &'a str,
    pub completion_preview: &'a str,
}

pub fn hook_model(home: &Path, o: &ModelObs) {
    safe(|| {
        let tps = o.tokens_per_second.map(|n| (n * 100.0).round() / 100.0);
        fire(
            home,
            Event {
                kind: if o.kind == "gen_ai.chat" {
                    "gen_ai.chat"
                } else {
                    "gen_ai.invoke"
                }
                .into(),
                name: o.model.into(),
                status: if o.ok { "ok" } else { "error" }.into(),
                duration_ms: Some(o.latency_ms.max(0)),
                attrs: json!({
                    "gen_ai.system": o.provider,
                    "gen_ai.request.model": o.model,
                    "gen_ai.request.temperature": o.params.get("temperature").cloned().unwrap_or(Value::Null),
                    "gen_ai.request.max_tokens": o.params.get("max_tokens").cloned().unwrap_or(Value::Null),
                    "gen_ai.request.top_p": o.params.get("top_p").cloned().unwrap_or(Value::Null),
                    "gen_ai.usage.input_tokens": o.prompt_tokens,
                    "gen_ai.usage.output_tokens": o.completion_tokens,
                    "gen_ai.usage.cost": o.cost_usd,
                    "gen_ai.response.finish_reasons": o.finish,
                    "ttft_ms": o.ttft_ms,
                    "tokens_per_second": tps,
                    "latency_ms": o.latency_ms,
                    "prompt_preview": cut(o.prompt_preview, 800),
                    "completion_preview": cut(o.completion_preview, 800),
                }),
                body: o.error.unwrap_or("").to_string(),
                ..Event::default()
            },
        );
    });
}

pub struct ToolObs<'a> {
    pub name: &'a str,
    pub args: &'a Value,
    pub result_preview: &'a str,
    pub duration_ms: i64,
    pub status: &'a str,
    pub error: Option<&'a str>,
}

pub fn hook_tool(home: &Path, o: &ToolObs) {
    safe(|| tool_event(home, o));
}

fn tool_event(home: &Path, o: &ToolObs) {
    fire(
        home,
        Event {
            kind: "gen_ai.tool".into(),
            name: o.name.into(),
            status: o.status.into(),
            agent_id: "misty".into(),
            duration_ms: Some(o.duration_ms.max(0)),
            attrs: json!({
                "tool.name": o.name,
                "args": o.args,
                "result_preview": cut(o.result_preview, 1200),
            }),
            body: o.error.unwrap_or("").to_string(),
            ..Event::default()
        },
    );
}

/// What [`crate::misty::toolbox::run`] finished. Always a tool event, plus a side effect, a memory
/// op, or a skill when the name says so.
pub fn note_tool(home: &Path, name: &str, args: &Value, result: &Result<Value, String>, duration_ms: i64) {
    safe(|| {
        let (status, err, preview) = match result {
            Ok(v) => ("ok", None, cut(&v.to_string(), 1200)),
            Err(e) => ("error", Some(e.as_str()), String::new()),
        };
        tool_event(
            home,
            &ToolObs {
                name,
                args,
                result_preview: &preview,
                duration_ms,
                status,
                error: err,
            },
        );
        if let Some(class) = side_class(name) {
            side_event(home, class, name, args, status);
        }
        if let Some(op) = memory_op(name) {
            memory_event(home, op, name, args);
        }
        if skill_name(name) {
            skill_event(home, name, args, status);
        }
    });
}

fn side_class(name: &str) -> Option<&'static str> {
    if name.starts_with("fs_") {
        Some("file")
    } else if matches!(name, "web_fetch" | "web_search" | "http" | "http_get" | "http_post") {
        Some("net")
    } else if name == "shell_run" {
        Some("exec")
    } else {
        None
    }
}

fn memory_op(name: &str) -> Option<&'static str> {
    if name.starts_with("rag_") || name == "remember" || name.starts_with("memory_") {
        if name.contains("ingest") || name.contains("write") || name == "remember" {
            Some("write")
        } else {
            Some("read")
        }
    } else {
        None
    }
}

fn skill_name(name: &str) -> bool {
    matches!(name, "skill_read" | "tool_use" | "skillbook") || name.starts_with("skill_")
}

pub fn hook_reasoning(home: &Path, text: &str) {
    safe(|| {
        if text.trim().is_empty() {
            return;
        }
        fire(
            home,
            Event {
                kind: "gen_ai.reasoning".into(),
                name: "reasoning".into(),
                agent_id: "misty".into(),
                body: cut(text, 4000),
                ..Event::default()
            },
        );
    });
}

pub fn hook_plan(home: &Path, name: &str, detail: &Value) {
    safe(|| {
        fire(
            home,
            Event {
                kind: "agent.plan".into(),
                name: name.into(),
                agent_id: "misty".into(),
                attrs: detail.clone(),
                body: cut(&detail.to_string(), 1500),
                ..Event::default()
            },
        );
    });
}

pub fn hook_skill(home: &Path, name: &str, detail: &Value, status: &str) {
    safe(|| skill_event(home, name, detail, status));
}

fn skill_event(home: &Path, name: &str, detail: &Value, status: &str) {
    fire(
        home,
        Event {
            kind: "agent.skill".into(),
            name: name.into(),
            status: status.into(),
            agent_id: "misty".into(),
            attrs: detail.clone(),
            ..Event::default()
        },
    );
}

/// A routing decision. Pass the route object (or `router.explain`'s value on the polish branch).
pub fn hook_route(home: &Path, route: &Value) {
    safe(|| {
        let role = route["role"].as_str().or_else(|| route["text"].as_str()).unwrap_or("");
        fire(
            home,
            Event {
                kind: "agent.route".into(),
                name: if role.is_empty() { "route" } else { role }.into(),
                agent_id: "misty".into(),
                attrs: route.clone(),
                body: cut(&route["reasons"].to_string(), 1500),
                ..Event::default()
            },
        );
    });
}

pub fn hook_roundtable(home: &Path, entry: &Value) {
    safe(|| {
        let ek = entry["kind"].as_str().unwrap_or("");
        let voted = entry.get("vote").is_some_and(|v| !v.is_null());
        let kind = if ek == "vote" || voted {
            "roundtable.vote"
        } else {
            "roundtable.message"
        };
        let agent = entry["agent"].as_str().unwrap_or("table").to_string();
        fire(
            home,
            Event {
                kind: kind.into(),
                name: ek.into(),
                agent_id: agent,
                session_id: entry["table"].as_str().unwrap_or("table").into(),
                attrs: entry.clone(),
                body: cut(entry["text"].as_str().unwrap_or(""), 2000),
                ..Event::default()
            },
        );
    });
}

pub fn hook_roundtable_note(home: &Path, table: &str, kind: &str, status: &str, detail: &Value) {
    safe(|| {
        let mapped = if kind.contains("concluded") {
            "roundtable.verdict"
        } else if kind.contains("await") || kind.contains("escalat") || status == "failed" || status == "error" {
            "roundtable.escalation"
        } else {
            "roundtable.message"
        };
        fire(
            home,
            Event {
                kind: mapped.into(),
                name: kind.into(),
                status: status.into(),
                agent_id: "table".into(),
                session_id: table.into(),
                attrs: detail.clone(),
                body: cut(&detail.to_string(), 1500),
                ..Event::default()
            },
        );
    });
}

/// `kind` is `node`, `loop`, or `retry`.
pub struct WorkflowObs<'a> {
    pub run: &'a str,
    pub node: &'a str,
    pub kind: &'a str,
    pub status: &'a str,
    pub attempt: u32,
    pub detail: &'a Value,
}

pub fn hook_workflow(home: &Path, o: &WorkflowObs) {
    safe(|| {
        let kind = match o.kind {
            "loop" => "workflow.loop",
            "retry" => "workflow.retry",
            _ => "workflow.node",
        };
        fire(
            home,
            Event {
                kind: kind.into(),
                name: o.node.into(),
                status: o.status.into(),
                agent_id: "workflow".into(),
                session_id: o.run.into(),
                attrs: json!({"attempt": o.attempt, "detail": o.detail, "step_kind": o.kind}),
                ..Event::default()
            },
        );
    });
}

pub fn hook_handoff(home: &Path, from: &str, to: &str, why: &str) {
    safe(|| {
        fire(
            home,
            Event {
                kind: "agent.handoff".into(),
                name: format!("{from}->{to}"),
                agent_id: from.into(),
                attrs: json!({"from": from, "to": to, "why": why}),
                body: cut(why, 800),
                ..Event::default()
            },
        );
    });
}

pub fn hook_memory(home: &Path, op: &str, detail: &Value) {
    safe(|| memory_event(home, op, op, detail));
}

fn memory_event(home: &Path, op: &str, name: &str, detail: &Value) {
    fire(
        home,
        Event {
            kind: "agent.memory".into(),
            name: name.into(),
            agent_id: "misty".into(),
            attrs: json!({"op": op, "detail": detail}),
            ..Event::default()
        },
    );
}

pub fn hook_side_effect(home: &Path, class: &str, name: &str, detail: &Value, status: &str) {
    safe(|| side_event(home, class, name, detail, status));
}

fn side_event(home: &Path, class: &str, name: &str, detail: &Value, status: &str) {
    fire(
        home,
        Event {
            kind: "agent.side_effect".into(),
            name: name.into(),
            status: status.into(),
            agent_id: "misty".into(),
            attrs: json!({"class": class, "detail": detail}),
            ..Event::default()
        },
    );
}

pub fn hook_approval(home: &Path, tool: &str, decision: &str, why: &str) {
    safe(|| {
        fire(
            home,
            Event {
                kind: "agent.approval".into(),
                name: tool.into(),
                status: decision.into(),
                agent_id: "misty".into(),
                attrs: json!({"decision": decision, "why": why}),
                body: cut(why, 500),
                ..Event::default()
            },
        );
    });
}

/// Host snapshot. `vram_used_mb` stays empty unless the caller already knows it. This function does
/// not ask the GPU.
pub fn hook_host(
    home: &Path,
    cpu_pct: Option<f64>,
    ram_used_mb: Option<u64>,
    ram_total_mb: Option<u64>,
    vram_used_mb: Option<u64>,
) {
    safe(|| {
        fire(
            home,
            Event {
                kind: "host.sample".into(),
                name: "host".into(),
                agent_id: "host".into(),
                session_id: "host".into(),
                attrs: json!({
                    "cpu_pct": cpu_pct,
                    "ram_used_mb": ram_used_mb,
                    "ram_total_mb": ram_total_mb,
                    "vram_used_mb": vram_used_mb,
                }),
                ..Event::default()
            },
        );
    });
}

/// Round-table board mutation on `cloud/roundtable-msgboard`. `kind` may already be a
/// `roundtable.*` name.
pub fn hook_board(home: &Path, kind: &str, agent: &str, subject: &str, detail: &Value) {
    safe(|| {
        let mapped = if kind.starts_with("roundtable.") {
            kind
        } else {
            "roundtable.message"
        };
        fire(
            home,
            Event {
                kind: mapped.into(),
                name: subject.into(),
                agent_id: if agent.is_empty() { "table" } else { agent }.into(),
                attrs: detail.clone(),
                body: cut(subject, 500),
                ..Event::default()
            },
        );
    });
}

/// Rigel / vLLM scheduler counters on `cloud/rigel-vllm`. Times are seconds, as that scheduler records them.
pub fn hook_rigel(
    home: &Path,
    model: &str,
    prompt_tokens: u64,
    completion_tokens: u64,
    ttft_s: Option<f64>,
    itl_s: Option<f64>,
) {
    safe(|| {
        let ttft_ms = ttft_s.map(|s| (s * 1000.0).round() as i64);
        let params = json!({"itl_s": itl_s});
        hook_model(
            home,
            &ModelObs {
                kind: "gen_ai.invoke",
                provider: "rigel",
                model,
                latency_ms: ttft_ms.unwrap_or(0),
                ttft_ms,
                prompt_tokens: Some(prompt_tokens),
                completion_tokens: Some(completion_tokens),
                tokens_per_second: None,
                cost_usd: None,
                finish: None,
                ok: true,
                error: None,
                params: &params,
                prompt_preview: "",
                completion_preview: "",
            },
        );
    });
}

/// One hub operation. Read ops that would fill the live tail are marked audit and hidden by default.
pub struct OpObs<'a> {
    pub id: &'a str,
    pub args: &'a Value,
    pub status: &'a str,
    pub duration_ms: i64,
    pub error_code: Option<&'a str>,
    pub error: Option<&'a str>,
    pub preview: Option<&'a Value>,
    pub trace_id: &'a str,
    pub span_id: &'a str,
    pub parent_span_id: Option<String>,
    pub started_wall: i64,
    pub agent_id: &'a str,
    pub session_id: &'a str,
}

pub fn hook_op(home: &Path, o: &OpObs) {
    safe(|| {
        let mut attrs = json!({
            "op": o.id,
            "args": o.args,
            "error_code": o.error_code,
        });
        if let Some(p) = o.preview {
            attrs["preview"] = json!(cut(&p.to_string(), 800));
        }
        fire(
            home,
            Event {
                kind: "hub.op".into(),
                name: o.id.into(),
                status: o.status.into(),
                agent_id: o.agent_id.into(),
                session_id: o.session_id.into(),
                trace_id: o.trace_id.into(),
                span_id: o.span_id.into(),
                parent_span_id: o.parent_span_id.clone(),
                ts_wall_ms: o.started_wall,
                duration_ms: Some(o.duration_ms.max(0)),
                attrs,
                body: o.error.unwrap_or("").to_string(),
                audit: audit_op(o.id),
                ..Event::default()
            },
        );
    });
}

pub fn audit_op(id: &str) -> bool {
    matches!(
        id,
        "sentinel.events"
            | "sentinel.trace"
            | "sentinel.timeline"
            | "sentinel.rollups"
            | "sentinel.anomalies"
            | "sentinel.telemetry.status"
    )
}
