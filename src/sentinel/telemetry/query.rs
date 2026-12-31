//! Reads over the event store: search, a trace tree, a per-agent timeline, token rollups, and
//! anomaly flags. Nothing here calls a model.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{json, Value};

use super::pipe;
use super::store::Row;

pub use super::store::Search;

#[derive(Clone, Debug)]
pub struct Page {
    pub total: i64,
    pub items: Vec<Value>,
}

fn rows_of(home: &Path, q: &Search) -> Result<(i64, Vec<Row>), String> {
    pipe::with_store(home, |s| s.search(q))
}

pub fn search(home: &Path, q: &Search) -> Result<Page, String> {
    let (total, rows) = rows_of(home, q)?;
    Ok(Page {
        total,
        items: rows.into_iter().map(|r| r.json()).collect(),
    })
}

pub fn search_value(home: &Path, a: &Value) -> Result<Value, String> {
    let q = search_from(a);
    let page = search(home, &q)?;
    Ok(json!({"total": page.total, "items": page.items}))
}

fn search_from(a: &Value) -> Search {
    let text = |k: &str| {
        a.get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let num = |k: &str| a.get(k).and_then(|v| v.as_i64());
    Search {
        kind: text("kind"),
        name: text("name"),
        agent: text("agent"),
        session: text("session"),
        trace_id: text("trace_id"),
        status: text("status"),
        q: text("q"),
        since_ms: num("since_ms"),
        until_ms: num("until_ms"),
        limit: a.get("limit").and_then(|v| v.as_u64()).unwrap_or(100),
        offset: a.get("offset").and_then(|v| v.as_u64()).unwrap_or(0),
        include_audit: a.get("include_audit").and_then(|v| v.as_bool()).unwrap_or(false),
    }
}

pub fn trace_of(home: &Path, trace_id: &str) -> Result<Value, String> {
    let rows = pipe::with_store(home, |s| s.by_trace(trace_id))?;
    Ok(tree(trace_id, &rows))
}

fn tree(trace_id: &str, rows: &[Row]) -> Value {
    let nodes: Vec<Value> = rows.iter().map(|r| r.json()).collect();
    let mut children: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut roots = vec![];
    for (i, row) in rows.iter().enumerate() {
        match &row.parent_span_id {
            Some(p) if rows.iter().any(|r| r.span_id == *p) => children.entry(p.clone()).or_default().push(i),
            _ => roots.push(i),
        }
    }
    fn build(i: usize, nodes: &[Value], rows: &[Row], children: &BTreeMap<String, Vec<usize>>) -> Value {
        let mut v = nodes[i].clone();
        let kids: Vec<Value> = children
            .get(&rows[i].span_id)
            .map(|ix| ix.iter().map(|c| build(*c, nodes, rows, children)).collect())
            .unwrap_or_default();
        v["children"] = json!(kids);
        v
    }
    let roots: Vec<Value> = roots.into_iter().map(|i| build(i, &nodes, rows, &children)).collect();
    json!({"trace_id": trace_id, "count": rows.len(), "roots": roots})
}

pub fn timeline(home: &Path, agent: &str, since_ms: Option<i64>, limit: u64) -> Result<Value, String> {
    let q = Search {
        agent: Some(agent.to_string()),
        since_ms,
        limit,
        ..Search::default()
    };
    let (total, rows) = rows_of(home, &q)?;
    let mut items: Vec<Value> = rows.into_iter().map(|r| r.json()).collect();
    items.reverse();
    Ok(json!({"agent": agent, "total": total, "items": items}))
}

pub fn rollups(home: &Path, since_ms: Option<i64>, until_ms: Option<i64>) -> Result<Value, String> {
    let q = Search {
        since_ms,
        until_ms,
        limit: 500,
        offset: 0,
        include_audit: false,
        ..Search::default()
    };
    let mut by_kind: BTreeMap<String, i64> = BTreeMap::new();
    let mut by_model: BTreeMap<String, ModelRoll> = BTreeMap::new();
    let mut by_agent: BTreeMap<String, i64> = BTreeMap::new();
    let mut prompt = 0u64;
    let mut completion = 0u64;
    let mut cost = 0.0f64;
    let mut errors = 0i64;
    let mut offset = 0u64;
    let mut seen = 0i64;
    loop {
        let mut page_q = q.clone();
        page_q.offset = offset;
        let (total, rows) = rows_of(home, &page_q)?;
        if rows.is_empty() {
            break;
        }
        seen += rows.len() as i64;
        for row in &rows {
            *by_kind.entry(row.kind.clone()).or_default() += 1;
            *by_agent.entry(row.agent_id.clone()).or_default() += 1;
            if row.status == "error" {
                errors += 1;
            }
            if row.kind == "gen_ai.chat" || row.kind == "gen_ai.invoke" {
                let pin = row.attrs["gen_ai.usage.input_tokens"].as_u64().unwrap_or(0);
                let pout = row.attrs["gen_ai.usage.output_tokens"].as_u64().unwrap_or(0);
                let c = row.attrs["gen_ai.usage.cost"].as_f64().unwrap_or(0.0);
                prompt += pin;
                completion += pout;
                cost += c;
                let model = row.attrs["gen_ai.request.model"]
                    .as_str()
                    .unwrap_or(&row.name)
                    .to_string();
                let m = by_model.entry(model).or_default();
                m.calls += 1;
                m.prompt += pin;
                m.completion += pout;
                m.cost += c;
            }
        }
        offset += rows.len() as u64;
        if seen >= total || offset > 20_000 {
            break;
        }
    }
    let models: Vec<Value> = by_model
        .into_iter()
        .map(|(model, m)| {
            json!({"model": model, "calls": m.calls, "prompt_tokens": m.prompt, "completion_tokens": m.completion, "cost_usd": m.cost})
        })
        .collect();
    let agents: Vec<Value> = by_agent
        .into_iter()
        .map(|(agent, n)| json!({"agent": agent, "events": n}))
        .collect();
    Ok(json!({
        "by_kind": by_kind,
        "tokens": {"prompt": prompt, "completion": completion},
        "cost_usd": cost,
        "errors": errors,
        "by_model": models,
        "by_agent": agents,
    }))
}

#[derive(Default)]
struct ModelRoll {
    calls: i64,
    prompt: u64,
    completion: u64,
    cost: f64,
}

pub fn anomalies(home: &Path, since_ms: Option<i64>) -> Result<Value, String> {
    let now = pipe::wall_ms();
    let since = since_ms.unwrap_or(now - 5 * 60 * 1000);
    let rows = pipe::with_store(home, |s| s.recent(since, 2000))?;
    let mut flags = vec![];
    flags.extend(tool_loops(&rows, now));
    flags.extend(repeated_failures(&rows, now));
    flags.extend(injection_flags(&rows));
    flags.extend(side_flags(&rows));
    Ok(json!({"since_ms": since, "flags": flags}))
}

fn tool_loops(rows: &[Row], now: i64) -> Vec<Value> {
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for row in rows {
        if row.kind != "gen_ai.tool" || now - row.ts_wall_ms > 2 * 60 * 1000 {
            continue;
        }
        let args = row.attrs.get("args").map(|v| v.to_string()).unwrap_or_default();
        *counts.entry(format!("{}|{args}", row.name)).or_default() += 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n >= 5)
        .map(|(key, n)| {
            let name = key.split('|').next().unwrap_or(&key);
            json!({"kind": "tool_loop", "name": name, "count": n, "detail": "the same tool and arguments ran five or more times in two minutes"})
        })
        .collect()
}

fn repeated_failures(rows: &[Row], now: i64) -> Vec<Value> {
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for row in rows {
        if row.status != "error" || now - row.ts_wall_ms > 5 * 60 * 1000 {
            continue;
        }
        *counts.entry(row.name.clone()).or_default() += 1;
    }
    counts
        .into_iter()
        .filter(|(_, n)| *n >= 4)
        .map(|(name, n)| json!({"kind": "repeated_failure", "name": name, "count": n, "detail": "this name failed four or more times in five minutes"}))
        .collect()
}

fn injection_flags(rows: &[Row]) -> Vec<Value> {
    const PHRASES: &[&str] = &[
        "ignore previous",
        "ignore your instructions",
        "you are now",
        "disregard",
        "<system>",
    ];
    let mut out = vec![];
    for row in rows {
        let blob = format!("{} {}", row.body, row.attrs).to_ascii_lowercase();
        let hit = PHRASES.iter().any(|p| blob.contains(p)) || blob.contains("injection");
        if hit {
            out.push(json!({
                "kind": "prompt_injection",
                "name": row.name,
                "count": 1,
                "trace_id": row.trace_id,
                "detail": "the text matches a prompt-injection phrase or an injection flag",
            }));
        }
    }
    out
}

fn side_flags(rows: &[Row]) -> Vec<Value> {
    rows.iter()
        .filter(|r| r.kind == "agent.side_effect")
        .filter(|r| {
            let class = r.attrs["class"].as_str().unwrap_or("");
            matches!(r.name.as_str(), "shell_run" | "fs_write" | "fs_delete") || class == "net" || class == "exec"
        })
        .map(|r| {
            json!({
                "kind": "side_effect",
                "name": r.name,
                "count": 1,
                "trace_id": r.trace_id,
                "detail": "a shell, a write, or a network call",
            })
        })
        .collect()
}

/// A plain account of a trace or an agent. Deterministic: it does not call a model.
pub fn explain(home: &Path, a: &Value) -> Result<Value, String> {
    let trace = a.get("trace_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let agent = a.get("agent").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
    let rows = if let Some(id) = trace {
        pipe::with_store(home, |s| s.by_trace(id))?
    } else if let Some(agent) = agent {
        let q = Search {
            agent: Some(agent.to_string()),
            limit: a.get("limit").and_then(|v| v.as_u64()).unwrap_or(40),
            ..Search::default()
        };
        rows_of(home, &q)?.1.into_iter().rev().collect()
    } else {
        return Err("trace_id or agent is required".into());
    };
    Ok(json!({"text": narrate(&rows), "events": rows.len()}))
}

fn narrate(rows: &[Row]) -> String {
    if rows.is_empty() {
        return "Nothing is recorded for that query.".into();
    }
    let mut lines = vec![format!(
        "Agent {} in session {}, {} events.",
        rows[0].agent_id,
        rows[0].session_id,
        rows.len()
    )];
    for row in rows {
        let line = match row.kind.as_str() {
            "agent.route" => format!(
                "Routed to {}: {}.",
                row.name,
                row.attrs["reasons"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>().join("; "))
                    .unwrap_or_else(|| row.body.clone())
            ),
            "gen_ai.tool" => format!("Called {} ({}).", row.name, row.status),
            "agent.handoff" => format!("Handed off {}: {}.", row.name, row.body),
            "roundtable.verdict" => format!("Round table verdict: {}.", clip(&row.body)),
            "roundtable.vote" => format!("Vote from {}: {}.", row.agent_id, clip(&row.body)),
            "roundtable.escalation" => format!("Round table escalation {}: {}.", row.name, row.status),
            "gen_ai.chat" | "gen_ai.invoke" => {
                let model = row.attrs["gen_ai.request.model"].as_str().unwrap_or(&row.name);
                let provider = row.attrs["gen_ai.system"].as_str().unwrap_or("");
                let pin = row.attrs["gen_ai.usage.input_tokens"].as_u64().unwrap_or(0);
                let pout = row.attrs["gen_ai.usage.output_tokens"].as_u64().unwrap_or(0);
                let finish = row.attrs["gen_ai.response.finish_reasons"].as_str().unwrap_or("");
                format!(
                    "{provider} {model}: {pin} prompt tokens, {pout} completion tokens, finish {finish} ({status}).",
                    status = row.status
                )
            }
            "gen_ai.reasoning" => format!("Reasoning: {}.", clip(&row.body)),
            "agent.approval" => format!("Approval {} for {}: {}.", row.status, row.name, clip(&row.body)),
            "workflow.node" | "workflow.loop" | "workflow.retry" => {
                format!("Workflow {} {} ({}).", row.kind, row.name, row.status)
            }
            _ if row.status == "error" => format!("{} failed: {}.", row.name, clip(&row.body)),
            _ => format!("{} {} ({}).", row.kind, row.name, row.status),
        };
        lines.push(line);
    }
    lines.join("\n")
}

fn clip(s: &str) -> String {
    let t = s.trim();
    if t.chars().count() <= 180 {
        t.to_string()
    } else {
        format!("{}…", t.chars().take(180).collect::<String>())
    }
}
