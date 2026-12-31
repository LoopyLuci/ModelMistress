//! JSONL files under the home folder, and an OTLP/HTTP JSON document. The document is returned when
//! no URL is given. A URL is posted once, with no redirects, and the body is the already-redacted store.

use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

use super::pipe;
use super::store::Search;

pub fn write_jsonl(home: &Path, rel: &str, q: &Search) -> Result<Value, String> {
    let dest = under_home(home, rel)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut q = q.clone();
    q.include_audit = true;
    q.limit = q.limit.clamp(1, 500);
    let mut offset = 0u64;
    let mut lines = String::new();
    let mut n = 0i64;
    loop {
        q.offset = offset;
        let (total, rows) = pipe::with_store(home, |s| s.search(&q))?;
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            lines.push_str(&row.json().to_string());
            lines.push('\n');
            n += 1;
        }
        offset += rows.len() as u64;
        if n >= total || offset > 50_000 {
            break;
        }
    }
    std::fs::write(&dest, lines).map_err(|e| e.to_string())?;
    Ok(json!({"path": dest.display().to_string(), "rows": n}))
}

pub fn otlp_document(home: &Path, q: &Search) -> Result<Value, String> {
    let mut q = q.clone();
    q.include_audit = false;
    q.limit = q.limit.clamp(1, 500);
    let (_, rows) = pipe::with_store(home, |s| s.search(&q))?;
    let spans: Vec<Value> = rows.iter().map(span_of).collect();
    Ok(json!({
        "resourceSpans": [{
            "resource": {"attributes": [kv("service.name", "modelmistress")]},
            "scopeSpans": [{
                "scope": {"name": "agentic-sentinel", "version": "1"},
                "spans": spans,
            }]
        }]
    }))
}

pub async fn post_otlp(url: &str, doc: &Value) -> Result<u16, String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("url must be http or https".into());
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .post(url)
        .header("content-type", "application/json")
        .json(doc)
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    Ok(resp.status().as_u16())
}

fn under_home(home: &Path, rel: &str) -> Result<PathBuf, String> {
    if rel.trim().is_empty() {
        return Err("path is required".into());
    }
    let rel_path = Path::new(rel);
    if rel_path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("path must stay under the home folder".into());
    }
    if rel_path.is_absolute() {
        if rel_path.starts_with(home) {
            Ok(rel_path.to_path_buf())
        } else {
            Err("path must stay under the home folder".into())
        }
    } else {
        Ok(home.join(rel_path))
    }
}

fn span_of(row: &super::store::Row) -> Value {
    let start = (row.ts_wall_ms.max(0) as u128) * 1_000_000;
    let end = start + (row.duration_ms.unwrap_or(0).max(0) as u128) * 1_000_000;
    let mut attrs = vec![
        kv("event.kind", &row.kind),
        kv("event.name", &row.name),
        kv("agent.id", &row.agent_id),
        kv("session.id", &row.session_id),
    ];
    if let Some(obj) = row.attrs.as_object() {
        for (k, v) in obj.iter().take(40) {
            attrs.push(kv(k, &brief(v)));
        }
    }
    let mut span = json!({
        "traceId": row.trace_id,
        "spanId": row.span_id,
        "name": row.name,
        "kind": 1,
        "startTimeUnixNano": start.to_string(),
        "endTimeUnixNano": end.to_string(),
        "attributes": attrs,
        "status": {"code": if row.status == "error" { 2 } else { 1 }, "message": row.body},
    });
    if let Some(p) = &row.parent_span_id {
        span["parentSpanId"] = json!(p);
    }
    span
}

fn brief(v: &Value) -> String {
    match v {
        Value::String(s) => super::redact::cut(s, 240),
        other => super::redact::cut(&other.to_string(), 240),
    }
}

fn kv(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}
