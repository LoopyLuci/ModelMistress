//! The bridge to an AgentSentinel daemon: ModelMistress traces (and the verdicts of round tables) pushed to the
//! daemon's insight ingest, `POST /api/v1/telemetry`.
//!
//! This is the ModelMistress side of the contract in AgentSentinel's `VEIL-OF-AI-ARCHITECTURE.md`: layer A is the model's
//! own thoughts (a trace per request, with the prompt, answer, reasoning, timings and resources), layer B is a decision
//! record (here: a round table's verdict). The daemon is the owner's own and runs elsewhere; nothing here starts it.
//!
//! The wire shape is the daemon's `TelemetryIngestSchema` (`agent-daemon/src/store/insight.ts`): every record has
//! `kind`, `agent_id`, `status` and `started_ms`; optional fields are left out rather than sent as null; string fields
//! have length limits (counted in UTF-16 units, as zod counts them). The tests below hold the mapping to that schema.
//!
//! Config is `<home>/sentinel/bridge.json` (a secret: it holds the daemon's token), state is `bridge-state.json`
//! (which ids were sent, the last error). `AGENT_SENTINEL_TOKEN` is used when no token is stored.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::engine::Fail;
use crate::hub::Hub;
use crate::trace::{store::Filter, tracer};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The daemon's address, such as `http://127.0.0.1:8080`. Empty: the bridge is not set up.
    pub url: String,
    /// The daemon's bearer token (its operator token). Never returned by any operation.
    pub token: String,
    /// What the records call this hub.
    pub agent_id: String,
    /// A scope for records that have none of their own (a job or task id is used first).
    pub scope: String,
    /// Push finished traces by itself (a check every few seconds).
    pub auto: bool,
    /// When `auto` was switched on: traces that started before are left for a manual push.
    pub auto_since_ms: i64,
    /// Send the text (prompt, answer, reasoning, request). Off: only timings, sizes, status and metadata go.
    pub send_text: bool,
    /// Records per request.
    pub batch: usize,
    pub timeout_s: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            url: String::new(),
            token: String::new(),
            agent_id: "modelmistress".into(),
            scope: String::new(),
            auto: false,
            auto_since_ms: 0,
            send_text: true,
            batch: 25,
            timeout_s: 15,
        }
    }
}

impl Config {
    fn path(home: &Path) -> std::path::PathBuf {
        super::dir(home).join("bridge.json")
    }

    pub fn load(home: &Path) -> Config {
        std::fs::read(Self::path(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        let dir = super::dir(home);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let p = Self::path(home);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, p).map_err(|e| e.to_string())
    }

    /// The token to send: the stored one, else `AGENT_SENTINEL_TOKEN`.
    fn bearer(&self) -> Option<String> {
        Some(self.token.clone())
            .filter(|t| !t.is_empty())
            .or_else(|| std::env::var("AGENT_SENTINEL_TOKEN").ok().filter(|t| !t.is_empty()))
    }

    /// What `sentinel.config.get` shows: everything but the token.
    pub fn shown(&self) -> Value {
        let source = if !self.token.is_empty() {
            "stored"
        } else if std::env::var("AGENT_SENTINEL_TOKEN").is_ok_and(|t| !t.is_empty()) {
            "environment (AGENT_SENTINEL_TOKEN)"
        } else {
            "none"
        };
        json!({"url": self.url, "agent_id": self.agent_id, "scope": self.scope, "auto": self.auto,
               "auto_since_ms": self.auto_since_ms, "send_text": self.send_text, "batch": self.batch,
               "timeout_s": self.timeout_s, "token_set": source != "none", "token_source": source})
    }

    fn endpoint(&self) -> String {
        format!("{}/api/v1/telemetry", self.url.trim_end_matches('/'))
    }
}

/// Change the config from an operation's arguments (a field left out stays). Checked before it is saved.
pub fn set_config(home: &Path, a: &Value) -> Result<Config, Fail> {
    let mut c = Config::load(home);
    let was_auto = c.auto;
    let text = |k: &str| {
        a.get(k).map(|v| {
            v.as_str()
                .map(str::to_string)
                .ok_or_else(|| Fail::invalid(format!("{k} must be text")))
        })
    };
    if let Some(u) = text("url") {
        let u = u?.trim().to_string();
        if !u.is_empty() && !(u.starts_with("http://") || u.starts_with("https://")) {
            return Err(Fail::invalid("url must start with http:// or https://"));
        }
        c.url = u;
    }
    if let Some(t) = text("token") {
        c.token = t?;
    }
    if let Some(v) = text("agent_id") {
        let v = v?.trim().to_string();
        if v.is_empty() || v.chars().count() > 200 {
            return Err(Fail::invalid("agent_id must be 1 to 200 characters"));
        }
        c.agent_id = v;
    }
    if let Some(v) = text("scope") {
        c.scope = v?;
    }
    for (k, slot) in [("auto", &mut c.auto), ("send_text", &mut c.send_text)] {
        if let Some(v) = a.get(k) {
            *slot = v
                .as_bool()
                .ok_or_else(|| Fail::invalid(format!("{k} must be true or false")))?;
        }
    }
    if let Some(v) = a.get("batch") {
        c.batch = v
            .as_u64()
            .filter(|n| (1..=200).contains(n))
            .ok_or_else(|| Fail::invalid("batch must be 1 to 200"))? as usize;
    }
    if let Some(v) = a.get("timeout_s") {
        c.timeout_s = v
            .as_u64()
            .filter(|n| (1..=300).contains(n))
            .ok_or_else(|| Fail::invalid("timeout_s must be 1 to 300"))?;
    }
    if c.auto && c.url.is_empty() {
        return Err(Fail::invalid("auto needs the daemon's url first"));
    }
    if c.auto && !was_auto {
        c.auto_since_ms = super::activity::now_ms();
    }
    c.save(home).map_err(|e| Fail::new(500, "io", e))?;
    Ok(c)
}

// ---- state -----------------------------------------------------------------------------------------------------

const KEEP_SENT: usize = 5000;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct State {
    /// Ids already accepted, oldest first (traces by id, tables as `table:<id>`).
    sent: Vec<String>,
    last_error: Option<String>,
    last_ok_ms: i64,
    last_push_ms: i64,
    total_sent: u64,
    total_failed: u64,
}

impl State {
    fn path(home: &Path) -> std::path::PathBuf {
        super::dir(home).join("bridge-state.json")
    }

    fn load(home: &Path) -> State {
        std::fs::read(Self::path(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&mut self, home: &Path) {
        if self.sent.len() > KEEP_SENT {
            let drop = self.sent.len() - KEEP_SENT;
            self.sent.drain(..drop);
        }
        let _ = std::fs::create_dir_all(super::dir(home));
        let p = Self::path(home);
        let tmp = p.with_extension("json.tmp");
        if std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
}

// ---- the mapping -----------------------------------------------------------------------------------------------

/// `s` cut to `max` UTF-16 units (what zod's `.max()` counts), on a character boundary.
fn cut(s: &str, max: usize) -> String {
    let (mut n, mut out) = (0usize, String::new());
    for ch in s.chars() {
        n += ch.len_utf16();
        if n > max {
            break;
        }
        out.push(ch);
    }
    out
}

fn text_of(v: &Value) -> Option<&str> {
    v.as_str()
}

/// A JSON value as the text of a `*_json` field, or `{}` when it would not fit.
fn json_text(v: &Value, max: usize) -> String {
    let s = if v.is_null() { "{}".to_string() } else { v.to_string() };
    if s.encode_utf16().count() > max {
        json!({"truncated": true, "chars": s.chars().count()}).to_string()
    } else {
        s
    }
}

/// One trace (as `trace.get` returns it) as a record of the daemon's `traces` feed. `None` for a trace still running.
pub fn trace_record(cfg: &Config, t: &Value) -> Option<Value> {
    let id = t["id"].as_str()?;
    let status = match t["status"].as_str()? {
        "running" => return None,
        "ok" => "OK".to_string(),
        "error" => "ERROR".to_string(),
        "aborted" => "ABORTED".to_string(),
        other => cut(&other.to_uppercase(), 16),
    };
    let scope = [t["job_id"].as_str(), t["task_id"].as_str(), Some(cfg.scope.as_str())]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let mut meta = match &t["meta"] {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    meta.insert("source".into(), json!("modelmistress"));
    let mut r = Map::new();
    let mut put = |k: &str, v: Value| {
        r.insert(k.to_string(), v);
    };
    put("trace_id", json!(cut(id, 64)));
    put("kind", json!(cut(t["kind"].as_str().unwrap_or("chat"), 64)));
    put("agent_id", json!(cut(&cfg.agent_id, 200)));
    // The daemon binds every column of its insert with `node:sqlite`, which throws on a value that is `undefined`
    // (a field left out of the record) and the schema refuses `null`: so each field is always sent, empty when absent.
    for (k, max) in [("parent_id", 64), ("job_id", 200), ("task_id", 200)] {
        put(k, json!(cut(t[k].as_str().unwrap_or(""), max)));
    }
    put("scope", json!(cut(scope, 4096)));
    put("model", json!(cut(t["model"].as_str().unwrap_or(""), 200)));
    put("status", json!(status));
    put("error", json!(cut(t["error"].as_str().unwrap_or(""), 5000)));
    let started = t["started_ms"].as_i64().unwrap_or(0);
    put("started_ms", json!(started));
    put("ended_ms", json!(t["ended_ms"].as_i64().unwrap_or(started)));
    // The words stay home unless `send_text` is on; the columns are still sent, empty.
    put(
        "request_json",
        json!(if cfg.send_text {
            json_text(&t["request"], 1_000_000)
        } else {
            "{}".to_string()
        }),
    );
    for (k, max) in [
        ("prompt", 500_000),
        ("rendered_prompt", 1_000_000),
        ("answer", 1_000_000),
        ("reasoning", 1_000_000),
    ] {
        let v = text_of(&t[k]).filter(|_| cfg.send_text).unwrap_or("");
        put(k, json!(cut(v, max)));
    }
    for (k, from) in [
        ("params_json", "params"),
        ("timings_json", "timings"),
        ("resources_json", "resources"),
    ] {
        put(k, json!(json_text(&t[from], 1_000_000)));
    }
    let adapters = if t["adapters"].is_array() {
        t["adapters"].clone()
    } else {
        json!([])
    };
    put("adapters_json", json!(json_text(&adapters, 1_000_000)));
    put("meta_json", json!(json_text(&Value::Object(meta), 1_000_000)));
    put("token_count", json!(t["token_count"].as_u64().unwrap_or(0)));
    put("bytes", json!(t["bytes"].as_u64().unwrap_or(0)));
    Some(Value::Object(r))
}

/// A concluded round table as a record of the daemon's `decisions` feed (layer B: one decision, how it was reached).
pub fn decision_record(cfg: &Config, table: &Value) -> Option<Value> {
    let id = table["id"].as_str()?;
    let verdict = &table["verdict"];
    let outcome = verdict["outcome"].as_str()?;
    let steps: Vec<Value> = table["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| {
                    let text = e["text"].as_str().filter(|_| cfg.send_text).unwrap_or("");
                    json!({"agent": e["agent"], "kind": e["kind"], "trace": e["trace"], "text": cut(text, 300)})
                })
                .collect()
        })
        .unwrap_or_default();
    let mut r = Map::new();
    r.insert("step_id".into(), json!(cut(&format!("table:{id}"), 64)));
    r.insert("session_id".into(), json!(cut(id, 200)));
    r.insert("agent_id".into(), json!(cut(&cfg.agent_id, 200)));
    r.insert("kind".into(), json!("table_verdict"));
    r.insert("status".into(), json!("decided"));
    r.insert("started_ms".into(), json!(table["created_ms"].as_i64().unwrap_or(0)));
    r.insert("scope".into(), json!(cut(&cfg.scope, 4096)));
    // every bound column is sent (see `trace_record`): the goal only with `send_text`, else empty
    let goal = table["goal"].as_str().filter(|_| cfg.send_text).unwrap_or("");
    r.insert("input".into(), json!(cut(goal, 500_000)));
    r.insert("decision".into(), json!(cut(outcome, 16)));
    r.insert("tier".into(), json!(cut(table["strategy"].as_str().unwrap_or(""), 16)));
    r.insert(
        "confidence".into(),
        json!(verdict["approve_share"].as_f64().unwrap_or(0.0)),
    );
    // the summary is the proposal the table settled on: words the models wrote
    let reason = verdict["summary"].as_str().filter(|_| cfg.send_text).unwrap_or("");
    r.insert("reason".into(), json!(cut(reason, 5000)));
    r.insert("steps_json".into(), json!(json_text(&json!(steps), 1_000_000)));
    Some(Value::Object(r))
}

// ---- talking to the daemon -------------------------------------------------------------------------------------

/// What the daemon said to one request: how many records it accepted and which it refused (`<id>: why`).
struct Answer {
    accepted: u64,
    errors: Vec<String>,
}

async fn post(cfg: &Config, feed: &str, records: &[Value]) -> Result<Answer, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.timeout_s.max(1)))
        .user_agent("ModelMistress-bridge/1")
        .build()
        .map_err(|e| e.to_string())?;
    let mut req = client
        .post(cfg.endpoint())
        .json(&json!({"version": 1, "feed": feed, "records": records}));
    if let Some(t) = cfg.bearer() {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.map_err(|e| format!("{}: {e}", cfg.endpoint()))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let what = body["error"]["message"]
            .as_str()
            .or_else(|| body["message"].as_str())
            .or_else(|| body["error"].as_str())
            .unwrap_or("");
        return Err(match status.as_u16() {
            401 | 403 => format!("the daemon refused the token (HTTP {status}): {what}; sentinel.config.set {{token}} or AGENT_SENTINEL_TOKEN"),
            _ => format!("the daemon answered HTTP {status}: {what}"),
        });
    }
    Ok(Answer {
        accepted: body["accepted"].as_u64().unwrap_or(0),
        errors: body["errors"]
            .as_array()
            .map(|a| a.iter().filter_map(|e| e.as_str().map(str::to_string)).collect())
            .unwrap_or_default(),
    })
}

/// Check the address and the token with an empty batch.
pub async fn test(home: &Path) -> Result<Value, Fail> {
    let cfg = Config::load(home);
    if cfg.url.is_empty() {
        return Err(not_set());
    }
    let t0 = std::time::Instant::now();
    post(&cfg, "traces", &[])
        .await
        .map_err(|e| Fail::new(502, "upstream", e))?;
    Ok(json!({"ok": true, "endpoint": cfg.endpoint(), "ms": t0.elapsed().as_millis() as u64}))
}

fn not_set() -> Fail {
    Fail::invalid(
        "the AgentSentinel daemon's address is not set: sentinel.config.set {\"url\": \"http://127.0.0.1:8080\", \"token\": \"...\"}",
    )
}

static PUSHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Send traces (and concluded tables) the daemon has not had yet. Arguments: `ids` (these traces), `since_ms`, `limit`
/// (newest traces looked at, default 100), `tables` (also concluded round tables, default true), `resend`.
pub async fn push(hub: &Hub, a: &Value) -> Result<Value, Fail> {
    let home = hub.engine.home.clone();
    let cfg = Config::load(&home);
    if cfg.url.is_empty() {
        return Err(not_set());
    }
    let _one_at_a_time = PUSHING.lock().await;
    let mut state = State::load(&home);
    let have: HashSet<&str> = state.sent.iter().map(String::as_str).collect();
    let resend = a["resend"].as_bool().unwrap_or(false);

    let io = |e: String| Fail::new(500, "io", e);
    let tr = tracer(&home);
    let store = tr.store().map_err(Fail::unavailable)?;
    let ids: Vec<String> = match a["ids"].as_array() {
        Some(list) => list.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        None => {
            let f = Filter::from_json(&json!({"since_ms": a["since_ms"], "order": "desc",
                                              "limit": a["limit"].as_u64().unwrap_or(100).clamp(1, 500)}));
            let (_, rows) = store.list(&f).map_err(io)?;
            rows.iter()
                .filter(|r| r["status"] != "running")
                .filter_map(|r| r["id"].as_str().map(str::to_string))
                .collect()
        }
    };
    let (mut skipped, mut records, mut keys): (usize, Vec<Value>, Vec<String>) = (0, vec![], vec![]);
    for id in ids.iter().rev() {
        if !resend && have.contains(id.as_str()) {
            skipped += 1;
            continue;
        }
        let Some(full) = store.get(id, 0).map_err(io)? else {
            continue;
        };
        if let Some(rec) = trace_record(&cfg, &full) {
            records.push(rec);
            keys.push(id.clone());
        }
    }
    let traces = records.len();
    if a["tables"].as_bool().unwrap_or(true) && a["ids"].is_null() {
        let since = a["since_ms"].as_i64().unwrap_or(0);
        for t in crate::table::store::concluded(&home) {
            // `auto` only sends what finished after it was switched on, as it does for traces
            let ended = t["concluded_ms"]
                .as_i64()
                .unwrap_or(0)
                .max(t["created_ms"].as_i64().unwrap_or(0));
            if ended < since {
                continue;
            }
            let key = format!("table:{}", t["id"].as_str().unwrap_or(""));
            if !resend && have.contains(key.as_str()) {
                skipped += 1;
                continue;
            }
            if let Some(rec) = decision_record(&cfg, &t) {
                records.push(rec);
                keys.push(key);
            }
        }
    }
    let tables = records.len() - traces;

    let (mut accepted, mut failed) = (0u64, vec![]);
    let mut error = None;
    let mut done: Vec<String> = vec![];
    for (chunk, ks) in records.chunks(cfg.batch.max(1)).zip(keys.chunks(cfg.batch.max(1))) {
        let feed = if chunk.iter().all(|r| r.get("trace_id").is_some()) {
            "traces"
        } else {
            "sync"
        };
        match post(&cfg, feed, chunk).await {
            Ok(ans) => {
                accepted += ans.accepted;
                let bad: HashSet<String> = ans
                    .errors
                    .iter()
                    .map(|e| e.split(": ").next().unwrap_or("").to_string())
                    .collect();
                done.extend(ks.iter().filter(|k| !bad.contains(*k)).cloned());
                failed.extend(ans.errors);
            }
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    state.last_push_ms = super::activity::now_ms();
    state.total_sent += done.len() as u64;
    state.total_failed += failed.len() as u64;
    match &error {
        Some(e) => state.last_error = Some(e.clone()),
        None if failed.is_empty() => {
            state.last_error = None;
            state.last_ok_ms = state.last_push_ms;
        }
        None => state.last_error = Some(format!("the daemon refused {} record(s): {}", failed.len(), failed[0])),
    }
    state.sent.extend(done.iter().cloned());
    state.save(&home);
    super::activity::log(
        &home,
        "bridge",
        "bridge.push",
        &cfg.url,
        if error.is_some() { "failed" } else { "ok" },
        None,
        json!({"traces": traces, "tables": tables, "sent": done.len(), "refused": failed.len(), "error": error}),
    );
    if let Some(e) = error {
        if done.is_empty() {
            return Err(Fail::new(502, "upstream", e));
        }
    }
    Ok(
        json!({"candidates": records.len(), "traces": traces, "tables": tables, "sent": done.len(),
              "accepted_by_daemon": accepted, "refused": failed, "skipped_already_sent": skipped,
              "error": state.last_error, "daemon": cfg.endpoint()}),
    )
}

/// What `sentinel.bridge.status` shows.
pub fn status(home: &Path) -> Value {
    let (cfg, st) = (Config::load(home), State::load(home));
    json!({"config": cfg.shown(), "sent_remembered": st.sent.len(), "total_sent": st.total_sent,
           "total_refused": st.total_failed, "last_push_ms": st.last_push_ms, "last_ok_ms": st.last_ok_ms,
           "last_error": st.last_error})
}

/// The background check for `auto`: every few seconds, push what finished since `auto` was switched on. Started by
/// the server; it does nothing while `auto` is off (one small file read per tick).
pub fn spawn_forwarder(hub: Hub) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            let cfg = Config::load(&hub.engine.home);
            if !cfg.auto || cfg.url.is_empty() {
                continue;
            }
            let _ = push(&hub, &json!({"since_ms": cfg.auto_since_ms, "limit": 100})).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, TestDir};
    use axum::extract::State;
    use axum::routing::post as axum_post;
    use axum::{Json, Router};
    use parking_lot::Mutex;
    use std::sync::Arc;

    /// The daemon's `TelemetryIngestSchema`, as read from `agent-daemon/src/store/insight.ts`: the checks zod makes.
    fn conforms(rec: &Value) -> Result<(), String> {
        let o = rec.as_object().ok_or("a record is an object")?;
        let u16len = |s: &str| s.encode_utf16().count();
        let max: &[(&str, usize)] = &[
            ("trace_id", 64),
            ("kind", 64),
            ("agent_id", 200),
            ("parent_id", 64),
            ("scope", 4096),
            ("model", 200),
            ("status", 16),
            ("error", 5000),
            ("job_id", 200),
            ("task_id", 200),
            ("request_json", 1_000_000),
            ("prompt", 500_000),
            ("rendered_prompt", 1_000_000),
            ("answer", 1_000_000),
            ("reasoning", 1_000_000),
            ("params_json", 1_000_000),
            ("timings_json", 1_000_000),
            ("resources_json", 1_000_000),
            ("adapters_json", 1_000_000),
            ("meta_json", 1_000_000),
            ("step_id", 64),
            ("session_id", 200),
            ("input", 500_000),
            ("decision", 16),
            ("tier", 16),
            ("reason", 5000),
            ("steps_json", 1_000_000),
            ("event_id", 64),
            ("body_json", 10_000_000),
        ];
        for (k, v) in o {
            if v.is_null() {
                return Err(format!("{k} is null: zod's optional() does not take null"));
            }
            match max.iter().find(|(n, _)| n == k) {
                Some((_, m)) => {
                    let s = v.as_str().ok_or(format!("{k} must be a string"))?;
                    if u16len(s) > *m {
                        return Err(format!("{k} is longer than {m}"));
                    }
                }
                None => match k.as_str() {
                    "started_ms" | "ended_ms" | "confidence" => {
                        v.as_f64().ok_or(format!("{k} must be a number"))?;
                    }
                    "token_count" | "bytes" => {
                        v.as_u64().ok_or(format!("{k} must be a non-negative integer"))?;
                    }
                    other => return Err(format!("{other}: the schema has no such field (zod would strip it)")),
                },
            }
        }
        for k in ["kind", "agent_id", "status", "started_ms"] {
            if !o.contains_key(k) {
                return Err(format!("{k} is required"));
            }
        }
        // The daemon binds each column of its insert (`sqlite-store.ts`) with `node:sqlite`, which throws on a value
        // that is `undefined`: a field the schema calls optional still has to be there. (`answer` is in the schema but
        // the daemon's insert does not bind it, so it is not in these lists.)
        let bound: &[&str] = if o.contains_key("trace_id") {
            &[
                "trace_id",
                "kind",
                "agent_id",
                "parent_id",
                "scope",
                "model",
                "status",
                "error",
                "job_id",
                "task_id",
                "started_ms",
                "ended_ms",
                "request_json",
                "prompt",
                "rendered_prompt",
                "reasoning",
                "params_json",
                "timings_json",
                "resources_json",
                "adapters_json",
                "meta_json",
                "token_count",
                "bytes",
            ]
        } else if o.contains_key("step_id") {
            &[
                "step_id",
                "session_id",
                "agent_id",
                "scope",
                "input",
                "decision",
                "tier",
                "confidence",
                "reason",
                "steps_json",
            ]
        } else {
            &[]
        };
        for k in bound {
            if !o.contains_key(*k) {
                return Err(format!(
                    "{k} is not sent: node:sqlite refuses to bind undefined (ERR_INVALID_ARG_TYPE)"
                ));
            }
        }
        Ok(())
    }

    fn sample_trace() -> Value {
        json!({"id": "t-1", "kind": "chat", "model": "qwen", "status": "ok", "error": null, "started_ms": 1_000, "ended_ms": 1_900,
               "parent_id": null, "job_id": "tab1c2d3e4", "task_id": null, "token_count": 12, "bytes": 90,
               "request": {"messages": [{"role": "user", "content": "hi"}]}, "params": {"temperature": 0.7},
               "timings": {"predicted_per_second": 40.0}, "resources": {"vram_mib": 100}, "adapters": [], "meta": {"source": "table"},
               "prompt": "hi", "rendered_prompt": "<|im_start|>user\nhi", "answer": "hello", "reasoning": "greet"})
    }

    #[test]
    fn a_trace_becomes_a_record_the_daemons_schema_accepts() {
        let cfg = Config::default();
        let rec = trace_record(&cfg, &sample_trace()).unwrap();
        conforms(&rec).unwrap();
        assert_eq!(rec["status"], "OK");
        assert_eq!(rec["agent_id"], "modelmistress");
        assert_eq!(rec["scope"], "tab1c2d3e4", "a job id is the scope when there is one");
        assert_eq!(rec["answer"], "hello");
        assert_eq!(
            (
                rec["parent_id"].as_str(),
                rec["task_id"].as_str(),
                rec["ended_ms"].as_i64()
            ),
            (Some(""), Some(""), Some(1_900)),
            "an absent parent or task is sent empty, not left out and not null"
        );
        // metadata keeps the origin and the table's own meta
        let meta: Value = serde_json::from_str(rec["meta_json"].as_str().unwrap()).unwrap();
        assert_eq!(
            (meta["source"].as_str(), meta["token"].is_null()),
            (Some("modelmistress"), true)
        );

        // a running trace is not sent; an error and an aborted one are, with their own status
        let mut t = sample_trace();
        t["status"] = json!("running");
        assert!(trace_record(&cfg, &t).is_none());
        t["status"] = json!("error");
        t["error"] = json!("upstream refused");
        let rec = trace_record(&cfg, &t).unwrap();
        assert_eq!(
            (rec["status"].as_str(), rec["error"].as_str()),
            (Some("ERROR"), Some("upstream refused"))
        );
        conforms(&rec).unwrap();

        // long and wide text is cut to the schema's limits (in UTF-16 units: an emoji counts twice)
        let mut t = sample_trace();
        t["prompt"] = json!("😀".repeat(300_000));
        t["error"] = json!("e".repeat(9000));
        let rec = trace_record(&cfg, &t).unwrap();
        conforms(&rec).unwrap();
        assert_eq!(rec["prompt"].as_str().unwrap().encode_utf16().count(), 500_000);

        // without text, the words stay home: the columns are still sent, but empty
        let quiet = Config {
            send_text: false,
            ..Config::default()
        };
        let rec = trace_record(&quiet, &sample_trace()).unwrap();
        conforms(&rec).unwrap();
        for k in ["prompt", "answer", "reasoning", "rendered_prompt"] {
            assert_eq!(rec[k], "", "{k} was sent with send_text off");
        }
        assert_eq!(rec["request_json"], "{}");
        assert_eq!(rec["token_count"], 12);

        // a trace with almost nothing in it still fills every column the daemon binds
        let bare = trace_record(&Config::default(), &json!({"id": "t-2", "status": "ok"})).unwrap();
        conforms(&bare).unwrap();
        assert_eq!(
            (
                bare["started_ms"].as_i64(),
                bare["ended_ms"].as_i64(),
                bare["meta_json"].as_str().is_some()
            ),
            (Some(0), Some(0), true)
        );

        // with no end time, the start stands in for it (the daemon's column is nullable but its schema refuses null)
        let mut t = sample_trace();
        t["ended_ms"] = Value::Null;
        assert_eq!(trace_record(&Config::default(), &t).unwrap()["ended_ms"], 1_000);
    }

    #[test]
    fn a_verdict_becomes_a_decision_record() {
        let table = json!({"id": "ab12cd34ef", "goal": "Ship it?", "strategy": "debate", "created_ms": 5,
            "verdict": {"outcome": "approved", "approve_share": 0.75, "summary": "Three of four approved."},
            "entries": [{"agent": "Critic", "kind": "message", "text": "x".repeat(900), "trace": "t-9"}]});
        let rec = decision_record(&Config::default(), &table).unwrap();
        conforms(&rec).unwrap();
        assert_eq!(
            (rec["decision"].as_str(), rec["tier"].as_str()),
            (Some("approved"), Some("debate"))
        );
        assert_eq!(rec["confidence"], 0.75);
        assert_eq!(rec["step_id"], "table:ab12cd34ef");
        let steps: Value = serde_json::from_str(rec["steps_json"].as_str().unwrap()).unwrap();
        assert_eq!(steps[0]["text"].as_str().unwrap().chars().count(), 300);
        assert_eq!(rec["input"], "Ship it?");
        // a verdict with no share still sends a number, and without text the goal and the lines stay home
        let quiet = Config {
            send_text: false,
            ..Config::default()
        };
        let mut t = table.clone();
        t["verdict"]["approve_share"] = Value::Null;
        let rec = decision_record(&quiet, &t).unwrap();
        conforms(&rec).unwrap();
        assert_eq!(
            (rec["input"].as_str(), rec["confidence"].as_f64()),
            (Some(""), Some(0.0))
        );
        assert_eq!(rec["reason"], "", "the proposal text is words too");
        assert_eq!(rec["decision"], "approved", "the outcome itself is not text");
        let steps: Value = serde_json::from_str(rec["steps_json"].as_str().unwrap()).unwrap();
        assert_eq!(steps[0]["text"], "");
        assert_eq!(steps[0]["agent"], "Critic");
        // a table with no verdict yet is not a decision
        assert!(decision_record(&Config::default(), &json!({"id": "x", "verdict": null})).is_none());
    }

    #[test]
    fn the_config_is_checked_the_token_is_never_shown_and_auto_remembers_when_it_began() {
        let d = TestDir::new("sent-cfg");
        assert!(set_config(&d, &json!({"url": "ftp://x"})).is_err());
        assert!(set_config(&d, &json!({"auto": true}))
            .unwrap_err()
            .message
            .contains("url"));
        assert!(set_config(&d, &json!({"batch": 0})).is_err());
        let c = set_config(
            &d,
            &json!({"url": "http://127.0.0.1:8080/", "token": "s3cret", "auto": true}),
        )
        .unwrap();
        assert!(c.auto && c.auto_since_ms > 0);
        let shown = c.shown().to_string();
        assert!(
            !shown.contains("s3cret") && shown.contains("\"token_set\":true"),
            "{shown}"
        );
        assert_eq!(c.endpoint(), "http://127.0.0.1:8080/api/v1/telemetry");
        // a second set does not move the start time while auto stays on
        let again = set_config(&d, &json!({"scope": "desk"})).unwrap();
        assert_eq!((again.auto_since_ms, again.token.as_str()), (c.auto_since_ms, "s3cret"));
        assert!(status(&d)["config"].to_string().contains("desk"));
    }

    /// A stand-in daemon: validates every record against the schema, answers like the real one.
    #[derive(Clone, Default)]
    struct Daemon {
        got: Arc<Mutex<Vec<(String, Value)>>>,
        reject: Arc<Mutex<Option<String>>>,
    }

    async fn ingest(
        State(d): State<Daemon>,
        headers: axum::http::HeaderMap,
        Json(body): Json<Value>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if auth != "Bearer daemon-token" {
            return (
                axum::http::StatusCode::UNAUTHORIZED,
                Json(json!({"error": {"message": "Missing bearer token"}})),
            )
                .into_response();
        }
        d.got
            .lock()
            .push((body["feed"].as_str().unwrap_or("").to_string(), body.clone()));
        let (mut accepted, mut errors) = (0, vec![]);
        for r in body["records"].as_array().cloned().unwrap_or_default() {
            let id = r["trace_id"]
                .as_str()
                .or(r["step_id"].as_str())
                .unwrap_or("?")
                .to_string();
            match conforms(&r) {
                Ok(()) if d.reject.lock().as_deref() == Some(id.as_str()) => {
                    errors.push(format!("{id}: store refused it"))
                }
                Ok(()) => accepted += 1,
                Err(e) => errors.push(format!("{id}: {e}")),
            }
        }
        Json(json!({"version": 1, "accepted": accepted, "errors": errors})).into_response()
    }

    async fn daemon() -> (Daemon, String, tokio::task::JoinHandle<()>) {
        let d = Daemon::default();
        let app = Router::new()
            .route("/api/v1/telemetry", axum_post(ingest))
            .with_state(d.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let h = tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        (d, url, h)
    }

    async fn chat_model(home: &Path) -> (Hub, tokio::task::JoinHandle<()>) {
        let hub = testing::hub(home, &["qwen"]);
        let app = Router::new().route(
            "/v1/chat/completions",
            axum_post(|Json(req): Json<Value>| async move {
                Json(
                    json!({"model": req["model"], "choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "four"}}],
                    "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}}),
                )
            }),
        );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        let abort = task.abort_handle();
        hub.engine
            .adopt("qwen", port, "k", Some(Box::new(move || abort.abort())));
        (hub, task)
    }

    #[tokio::test]
    async fn real_traces_reach_the_daemon_once_and_a_refusal_is_reported_and_retried() {
        let home = TestDir::new("sent-push");
        let (hub, model) = chat_model(&home).await;
        let (d, url, srv) = daemon().await;
        let mut ids = vec![];
        for i in 0..3 {
            let (id, _) = crate::trace::capture::run_traced(
                &hub,
                json!({"model": "qwen", "messages": [{"role": "user", "content": format!("2+2? ({i})")}]}),
                None,
                json!({"source": "test"}),
                &crate::trace::Scope::new(Some("job-1"), None),
            )
            .await
            .unwrap();
            ids.push(id);
        }

        // not set up: a clear instruction, not a silent nothing
        let e = push(&hub, &json!({})).await.unwrap_err();
        assert!(e.message.contains("sentinel.config.set"), "{}", e.message);
        // a wrong token is named as such
        set_config(&home, &json!({"url": &url, "token": "wrong"})).unwrap();
        let e = push(&hub, &json!({"tables": false})).await.unwrap_err();
        assert!(e.message.contains("refused the token"), "{}", e.message);
        assert!(status(&home)["last_error"].as_str().unwrap().contains("token"));
        assert!(test(&home).await.is_err());

        set_config(&home, &json!({"token": "daemon-token", "batch": 2})).unwrap();
        assert_eq!(test(&home).await.unwrap()["ok"], true);
        d.got.lock().clear();
        d.reject.lock().replace(ids[0].clone());
        let r = push(&hub, &json!({"tables": false})).await.unwrap();
        assert_eq!((r["traces"].as_u64(), r["sent"].as_u64()), (Some(3), Some(2)), "{r}");
        assert_eq!(r["refused"].as_array().unwrap().len(), 1, "{r}");
        assert!(r["refused"][0].as_str().unwrap().starts_with(&ids[0]));
        // two requests, of two and one records
        let got = d.got.lock().clone();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "traces");
        let first = got[0].1["records"].as_array().unwrap();
        assert_eq!(first.len(), 2);
        for rec in first {
            assert!(ids.iter().any(|i| rec["trace_id"] == i.as_str()));
            assert_eq!(
                (rec["scope"].as_str(), rec["answer"].as_str()),
                (Some("job-1"), Some("four"))
            );
        }

        // a second push sends only what is left: the refused one, now accepted
        d.reject.lock().take();
        d.got.lock().clear();
        let r = push(&hub, &json!({"tables": false})).await.unwrap();
        assert_eq!(
            (r["sent"].as_u64(), r["skipped_already_sent"].as_u64()),
            (Some(1), Some(2)),
            "{r}"
        );
        assert!(r["error"].is_null());
        let r = push(&hub, &json!({"tables": false})).await.unwrap();
        assert_eq!(
            (r["sent"].as_u64(), r["skipped_already_sent"].as_u64()),
            (Some(0), Some(3)),
            "{r}"
        );
        // resend sends them all again
        let r = push(&hub, &json!({"tables": false, "resend": true})).await.unwrap();
        assert_eq!(r["sent"], 3);
        let st = status(&home);
        assert_eq!(
            (st["total_sent"].as_u64(), st["last_error"].is_null()),
            (Some(6), true),
            "{st}"
        );
        // the pushes are in the activity log
        let (n, _) = super::super::activity::query(
            &home,
            &super::super::activity::Query::from_json(&json!({"kind": "bridge.push"})),
        )
        .unwrap();
        assert!(n >= 4);

        srv.abort();
        model.abort();
        hub.engine.unload_all();
        super::super::forget(&home);
    }
}
