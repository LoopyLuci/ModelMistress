//! ReferenceEngine integration for ModelMistress (Apache-2.0).
//!
//! Connects ModelMistress (and the Misty / Brainy agents) to a local or remote
//! ReferenceEngine service (https://github.com/LoopyLuci/reference-engine) over its
//! REST API (/api/health, /api/stats, /api/search, /api/context, /api/sources, /api/index).
//!
//! Retrieval is optimized for token efficiency:
//! - In-memory TTL cache (120s, bounded to 128 entries) avoids duplicate network/token cost.
//! - URL/path deduplication retains the highest-scoring hit per source.
//! - Query-aware snippet compression strips boilerplate and enforces a strict token budget.
//! - Compact numbered citations ([1], [2], ...) and a ready-to-inject context block.
//! - Graceful degradation when ReferenceEngine is offline (typed status, never panics).

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::engine::Fail;
use crate::hub::Hub;
use crate::misty::toolbox::{Class, ToolSpec};

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:3000";
const CACHE_TTL: Duration = Duration::from_secs(120);
const CACHE_MAX_ENTRIES: usize = 128;
const HTTP_TIMEOUT: Duration = Duration::from_secs(12);
const DEFAULT_MAX_TOKENS: usize = 1200;
const CHARS_PER_TOKEN: usize = 4;

const MISTY_TOOLS: &[&str] = &["ref_search", "ref_context", "ref_sources"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RefHit {
    pub index: usize,
    pub title: String,
    pub source: String,
    pub source_type: String,
    pub url_or_path: String,
    pub score: f64,
    pub snippet: String,
    pub citation: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompressionStats {
    pub raw_tokens: usize,
    pub compressed_tokens: usize,
    pub tokens_saved: usize,
    pub savings_pct: f64,
    pub budget_tokens: usize,
    pub deduped_count: usize,
}

struct CacheEntry {
    stored_at: Instant,
    value: Value,
}

fn cache() -> &'static Mutex<HashMap<String, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(key: &str) -> Option<Value> {
    let mut guard = cache().lock().ok()?;
    let now = Instant::now();
    if let Some(entry) = guard.get(key) {
        if now.duration_since(entry.stored_at) <= CACHE_TTL {
            return Some(entry.value.clone());
        }
    }
    guard.remove(key);
    None
}

fn cache_put(key: String, value: Value) {
    let Ok(mut guard) = cache().lock() else {
        return;
    };
    let now = Instant::now();
    guard.retain(|_, v| now.duration_since(v.stored_at) <= CACHE_TTL);
    if guard.len() >= CACHE_MAX_ENTRIES {
        if let Some(oldest_key) = guard.iter().min_by_key(|(_, v)| v.stored_at).map(|(k, _)| k.clone()) {
            guard.remove(&oldest_key);
        }
    }
    guard.insert(key, CacheEntry { stored_at: now, value });
}

pub fn base_url(override_url: Option<&str>) -> String {
    if let Some(u) = override_url.map(str::trim).filter(|u| !u.is_empty()) {
        return u.trim_end_matches('/').to_string();
    }
    for var in ["MM_REFERENCE_ENGINE_URL", "REFERENCE_ENGINE_URL"] {
        if let Ok(v) = std::env::var(var) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return trimmed.trim_end_matches('/').to_string();
            }
        }
    }
    DEFAULT_BASE_URL.to_string()
}

fn api_key() -> Option<String> {
    for var in ["MM_REFERENCE_ENGINE_API_KEY", "REFERENCE_ENGINE_API_KEY"] {
        if let Ok(v) = std::env::var(var) {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn http_client() -> Result<reqwest::Client, Fail> {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent("ModelMistress-RefEngine/0.5")
        .build()
        .map_err(|e| Fail::new(500, "http_client", e.to_string()))
}

fn apply_auth(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    if let Some(key) = api_key() {
        req.header("x-api-key", &key)
            .header("Authorization", format!("Bearer {key}"))
    } else {
        req
    }
}

pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    if chars == 0 {
        0
    } else {
        chars.div_ceil(CHARS_PER_TOKEN)
    }
}

/// Normalize whitespace and pick the most query-relevant sentences within a character budget.
pub fn compress_snippet(raw: &str, query: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let normalized: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.chars().count() <= max_chars {
        return normalized;
    }

    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|t| t.len() >= 3)
        .collect();

    let sentences: Vec<&str> = normalized
        .split_inclusive(['.', '!', '?', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    if sentences.len() <= 1 || terms.is_empty() {
        return truncate_chars(&normalized, max_chars);
    }

    let mut scored: Vec<(usize, usize, &str)> = sentences
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let lower = s.to_ascii_lowercase();
            let hits = terms.iter().filter(|t| lower.contains(t.as_str())).count();
            (idx, hits, *s)
        })
        .collect();

    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let mut chosen: Vec<(usize, &str)> = Vec::new();
    let mut used = 0usize;
    for (idx, _hits, s) in scored {
        let len = s.chars().count();
        let sep = usize::from(!chosen.is_empty());
        if used + sep + len <= max_chars {
            chosen.push((idx, s));
            used += sep + len;
        }
    }

    if chosen.is_empty() {
        return truncate_chars(&normalized, max_chars);
    }

    chosen.sort_by_key(|(idx, _)| *idx);
    chosen.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars - 3).collect();
    if let Some(pos) = out.rfind(' ') {
        if pos > max_chars / 2 {
            out.truncate(pos);
        }
    }
    out.push_str("...");
    out
}

/// Rank, deduplicate, compress snippets to `max_tokens`, and build compact citations.
pub fn pack_results(raw_items: &[Value], query: &str, max_tokens: usize) -> (Vec<RefHit>, CompressionStats, String) {
    let budget_tokens = max_tokens.clamp(120, 8000);
    let mut raw_tokens_total = 0usize;

    struct Candidate {
        title: String,
        source: String,
        source_type: String,
        url_or_path: String,
        score: f64,
        raw_snippet: String,
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for item in raw_items {
        let title = item
            .get("title")
            .or_else(|| item.get("name"))
            .or_else(|| item.get("fileName"))
            .and_then(Value::as_str)
            .unwrap_or("Untitled")
            .trim()
            .to_string();
        let url_or_path = item
            .get("url")
            .or_else(|| item.get("path"))
            .or_else(|| item.get("filePath"))
            .or_else(|| item.get("uri"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let source_type = item
            .get("sourceType")
            .or_else(|| item.get("source_type"))
            .or_else(|| item.get("provider"))
            .or_else(|| item.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("local")
            .to_string();
        let source = item
            .get("sourceName")
            .or_else(|| item.get("source"))
            .or_else(|| item.get("provider"))
            .and_then(Value::as_str)
            .unwrap_or(source_type.as_str())
            .to_string();
        let score = item
            .get("score")
            .or_else(|| item.get("normalizedScore"))
            .or_else(|| item.get("relevance"))
            .and_then(Value::as_f64)
            .unwrap_or(0.5);
        let raw_snippet = item
            .get("snippet")
            .or_else(|| item.get("content"))
            .or_else(|| item.get("text"))
            .or_else(|| item.get("excerpt"))
            .or_else(|| item.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        raw_tokens_total += estimate_tokens(&title) + estimate_tokens(&raw_snippet);
        candidates.push(Candidate {
            title,
            source,
            source_type,
            url_or_path,
            score,
            raw_snippet,
        });
    }

    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));

    let mut seen: HashSet<String> = HashSet::new();
    let mut deduped: Vec<Candidate> = Vec::new();
    let mut deduped_count = 0usize;
    for c in candidates {
        let key = if !c.url_or_path.is_empty() {
            c.url_or_path.to_ascii_lowercase()
        } else {
            format!("{}::{}", c.title.to_ascii_lowercase(), c.source_type)
        };
        if seen.insert(key) {
            deduped.push(c);
        } else {
            deduped_count += 1;
        }
    }

    let n = deduped.len().max(1);
    let per_item_chars = ((budget_tokens * CHARS_PER_TOKEN) / n).clamp(160, 1200);

    let mut hits: Vec<RefHit> = Vec::new();
    let mut context_lines: Vec<String> = Vec::new();
    let mut used_tokens = 0usize;

    for c in deduped {
        let remaining_tokens = budget_tokens.saturating_sub(used_tokens);
        if remaining_tokens < 24 && !hits.is_empty() {
            break;
        }
        let allowed_chars = (remaining_tokens * CHARS_PER_TOKEN).min(per_item_chars);
        let snippet = compress_snippet(&c.raw_snippet, query, allowed_chars);
        let idx = hits.len() + 1;
        let loc = if c.url_or_path.is_empty() {
            c.source.clone()
        } else {
            c.url_or_path.clone()
        };
        let citation = format!("[{idx}] {} ({} · {:.2}) — {}", c.title, c.source_type, c.score, loc);
        let block_line = if snippet.is_empty() {
            citation.clone()
        } else {
            format!("{citation}\n{snippet}")
        };
        used_tokens += estimate_tokens(&block_line);
        context_lines.push(block_line);
        hits.push(RefHit {
            index: idx,
            title: c.title,
            source: c.source,
            source_type: c.source_type,
            url_or_path: c.url_or_path,
            score: (c.score * 1000.0).round() / 1000.0,
            snippet,
            citation,
        });
    }

    let tokens_saved = raw_tokens_total.saturating_sub(used_tokens);
    let savings_pct = if raw_tokens_total > 0 {
        ((tokens_saved as f64 / raw_tokens_total as f64) * 1000.0).round() / 10.0
    } else {
        0.0
    };

    let stats = CompressionStats {
        raw_tokens: raw_tokens_total,
        compressed_tokens: used_tokens,
        tokens_saved,
        savings_pct,
        budget_tokens,
        deduped_count,
    };
    let context_block = context_lines.join("\n\n");
    (hits, stats, context_block)
}

fn extract_items(payload: &Value) -> Vec<Value> {
    for key in ["results", "chunks", "items", "hits", "documents", "data"] {
        if let Some(arr) = payload.get(key).and_then(Value::as_array) {
            return arr.clone();
        }
    }
    if let Some(arr) = payload.as_array() {
        return arr.clone();
    }
    Vec::new()
}

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({
        "id": id,
        "group": "refengine",
        "summary": summary,
        "mutating": mutating,
        "destructive": false,
        "input_schema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false
        }
    })
}

pub fn operations() -> Vec<Value> {
    vec![
        op(
            "refengine.health",
            "Check ReferenceEngine service availability, index stats, and configured URL",
            false,
            json!({
                "base_url": {"type": "string", "description": "Optional ReferenceEngine URL override (default http://127.0.0.1:3000)"}
            }),
            &[],
        ),
        op(
            "refengine.search",
            "Token-efficient hybrid search across local files, GitHub, web, academic, and reference sources via ReferenceEngine",
            false,
            json!({
                "query": {"type": "string", "description": "Search query (1..500 chars)"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 30, "description": "Maximum results to request (default 10)"},
                "mode": {"type": "string", "enum": ["hybrid", "fulltext"], "description": "Retrieval mode (default hybrid)"},
                "source_type": {"type": "string", "description": "Optional source filter (all, local, web, github, academic, federal, places)"},
                "max_tokens": {"type": "integer", "minimum": 120, "maximum": 8000, "description": "Token budget for compressed snippets (default 1200)"},
                "use_cache": {"type": "boolean", "description": "Use 120s in-memory result cache (default true)"},
                "base_url": {"type": "string"}
            }),
            &["query"],
        ),
        op(
            "refengine.context",
            "Fetch token-budgeted multi-chunk context from ReferenceEngine for RAG or agent grounding",
            false,
            json!({
                "query": {"type": "string", "description": "Topic or question to ground"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 10, "description": "Max chunks (default 5)"},
                "mode": {"type": "string", "enum": ["hybrid", "fulltext"], "description": "Retrieval mode (default hybrid)"},
                "max_tokens": {"type": "integer", "minimum": 120, "maximum": 8000, "description": "Token budget (default 1600)"},
                "base_url": {"type": "string"}
            }),
            &["query"],
        ),
        op(
            "refengine.sources",
            "List local directories, Git repos, and websites indexed in ReferenceEngine",
            false,
            json!({
                "base_url": {"type": "string"}
            }),
            &[],
        ),
        op(
            "refengine.index_trigger",
            "Trigger a ReferenceEngine indexing job for a configured source",
            true,
            json!({
                "source_id": {"type": "string", "description": "Source ID or path to index"},
                "base_url": {"type": "string"}
            }),
            &[],
        ),
    ]
}

pub async fn call(_hub: &Hub, id: &str, args: &Value) -> Result<Value, Fail> {
    let url = base_url(args.get("base_url").and_then(Value::as_str));
    match id {
        "refengine.health" => Ok(check_health(&url).await),
        "refengine.search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .ok_or_else(|| Fail::invalid("query is required"))?;
            if query.len() > 500 {
                return Err(Fail::invalid("query exceeds 500 characters"));
            }
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10).clamp(1, 30);
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("hybrid");
            let source_type = args
                .get("source_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "all");
            let max_tokens = args
                .get("max_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MAX_TOKENS as u64) as usize;
            let use_cache = args.get("use_cache").and_then(Value::as_bool).unwrap_or(true);
            run_search(&url, query, limit, mode, source_type, max_tokens, use_cache).await
        }
        "refengine.context" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .ok_or_else(|| Fail::invalid("query is required"))?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(5).clamp(1, 10);
            let mode = args.get("mode").and_then(Value::as_str).unwrap_or("hybrid");
            let max_tokens = args.get("max_tokens").and_then(Value::as_u64).unwrap_or(1600) as usize;
            run_context(&url, query, limit, mode, max_tokens).await
        }
        "refengine.sources" => run_sources(&url).await,
        "refengine.index_trigger" => {
            let source_id = args.get("source_id").and_then(Value::as_str);
            run_index_trigger(&url, source_id).await
        }
        _ => Err(Fail::not_found(format!("no refengine operation {id}"))),
    }
}

pub async fn check_health(base: &str) -> Value {
    let Ok(client) = http_client() else {
        return json!({ "ok": false, "reachable": false, "base_url": base, "error": "http client unavailable" });
    };
    let health_url = format!("{base}/api/health");
    match apply_auth(client.get(&health_url)).send().await {
        Ok(resp) if resp.status().is_success() => {
            let health_json: Value = resp.json().await.unwrap_or_else(|_| json!({"status": "ok"}));
            let stats_json = match apply_auth(client.get(format!("{base}/api/stats"))).send().await {
                Ok(sr) if sr.status().is_success() => sr.json::<Value>().await.ok(),
                _ => None,
            };
            json!({
                "ok": true,
                "reachable": true,
                "base_url": base,
                "health": health_json,
                "stats": stats_json
            })
        }
        Ok(resp) => json!({
            "ok": false,
            "reachable": true,
            "base_url": base,
            "status": resp.status().as_u16(),
            "error": format!("ReferenceEngine returned HTTP {}", resp.status().as_u16())
        }),
        Err(e) => json!({
            "ok": false,
            "reachable": false,
            "base_url": base,
            "error": format!("ReferenceEngine not reachable at {base}: {e}"),
            "hint": "Start ReferenceEngine (npm run dev / portable app) or set MM_REFERENCE_ENGINE_URL"
        }),
    }
}

async fn run_search(
    base: &str,
    query: &str,
    limit: u64,
    mode: &str,
    source_type: Option<&str>,
    max_tokens: usize,
    use_cache: bool,
) -> Result<Value, Fail> {
    let cache_key = format!(
        "search|{}|{}|{}|{}|{}|{}",
        base,
        query.to_ascii_lowercase(),
        limit,
        mode,
        source_type.unwrap_or("all"),
        max_tokens
    );
    if use_cache {
        if let Some(mut cached) = cache_get(&cache_key) {
            if let Some(obj) = cached.as_object_mut() {
                obj.insert("cached".into(), Value::Bool(true));
            }
            return Ok(cached);
        }
    }

    let client = http_client()?;
    let mut params: Vec<(&str, String)> = vec![
        ("q", query.to_string()),
        ("limit", limit.to_string()),
        ("mode", mode.to_string()),
    ];
    if let Some(st) = source_type {
        params.push(("sourceType", st.to_string()));
    }

    let endpoint = format!("{base}/api/search");
    let resp = match apply_auth(client.get(&endpoint).query(&params)).send().await {
        Ok(r) => r,
        Err(e) => {
            return Ok(json!({
                "ok": false,
                "reachable": false,
                "base_url": base,
                "query": query,
                "hits": [],
                "context_block": "",
                "error": format!("ReferenceEngine offline at {base}: {e}"),
                "hint": "Start ReferenceEngine locally on :3000 or set MM_REFERENCE_ENGINE_URL"
            }));
        }
    };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        return Ok(json!({
            "ok": false,
            "reachable": true,
            "base_url": base,
            "query": query,
            "status": code,
            "hits": [],
            "error": format!("ReferenceEngine HTTP {code}: {}", truncate_chars(&body, 240))
        }));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| Fail::new(502, "bad_json", e.to_string()))?;
    let raw_items = extract_items(&payload);
    let (hits, stats, context_block) = pack_results(&raw_items, query, max_tokens);

    let out = json!({
        "ok": true,
        "reachable": true,
        "cached": false,
        "base_url": base,
        "query": query,
        "mode": mode,
        "source_type": source_type.unwrap_or("all"),
        "total_raw": raw_items.len(),
        "hits": hits,
        "compression": stats,
        "context_block": context_block
    });

    if use_cache {
        cache_put(cache_key, out.clone());
    }
    Ok(out)
}

async fn run_context(base: &str, query: &str, limit: u64, mode: &str, max_tokens: usize) -> Result<Value, Fail> {
    let cache_key = format!(
        "ctx|{}|{}|{}|{}|{}",
        base,
        query.to_ascii_lowercase(),
        limit,
        mode,
        max_tokens
    );
    if let Some(mut cached) = cache_get(&cache_key) {
        if let Some(obj) = cached.as_object_mut() {
            obj.insert("cached".into(), Value::Bool(true));
        }
        return Ok(cached);
    }

    let client = http_client()?;
    let endpoint = format!("{base}/api/context");
    let resp =
        match apply_auth(
            client
                .get(&endpoint)
                .query(&[("q", query), ("limit", &limit.to_string()), ("mode", mode)]),
        )
        .send()
        .await
        {
            Ok(r) => r,
            Err(e) => {
                return Ok(json!({
                    "ok": false,
                    "reachable": false,
                    "base_url": base,
                    "query": query,
                    "hits": [],
                    "context_block": "",
                    "error": format!("ReferenceEngine offline at {base}: {e}")
                }));
            }
        };

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        return Ok(json!({
            "ok": false,
            "reachable": true,
            "status": code,
            "hits": [],
            "error": format!("ReferenceEngine /api/context returned HTTP {code}")
        }));
    }

    let payload: Value = resp
        .json()
        .await
        .map_err(|e| Fail::new(502, "bad_json", e.to_string()))?;
    let raw_items = extract_items(&payload);
    let (hits, stats, context_block) = pack_results(&raw_items, query, max_tokens);

    let out = json!({
        "ok": true,
        "reachable": true,
        "cached": false,
        "base_url": base,
        "query": query,
        "mode": mode,
        "hits": hits,
        "compression": stats,
        "context_block": context_block
    });
    cache_put(cache_key, out.clone());
    Ok(out)
}

async fn run_sources(base: &str) -> Result<Value, Fail> {
    let client = http_client()?;
    let endpoint = format!("{base}/api/sources");
    match apply_auth(client.get(&endpoint)).send().await {
        Ok(r) if r.status().is_success() => {
            let payload: Value = r.json().await.unwrap_or_else(|_| json!({"sources": []}));
            let sources = extract_items(&payload);
            Ok(json!({ "ok": true, "reachable": true, "base_url": base, "sources": sources }))
        }
        Ok(r) => Ok(json!({
            "ok": false,
            "reachable": true,
            "base_url": base,
            "sources": [],
            "error": format!("ReferenceEngine /api/sources returned HTTP {}", r.status().as_u16())
        })),
        Err(e) => Ok(json!({
            "ok": false,
            "reachable": false,
            "base_url": base,
            "sources": [],
            "error": format!("ReferenceEngine offline at {base}: {e}")
        })),
    }
}

async fn run_index_trigger(base: &str, source_id: Option<&str>) -> Result<Value, Fail> {
    let client = http_client()?;
    let endpoint = format!("{base}/api/index");
    let body = match source_id {
        Some(id) if !id.trim().is_empty() => json!({ "sourceId": id.trim() }),
        _ => json!({}),
    };
    match apply_auth(client.post(&endpoint).json(&body)).send().await {
        Ok(r) => {
            let code = r.status().as_u16();
            let ok = r.status().is_success();
            let payload: Value = r.json().await.unwrap_or_else(|_| json!({}));
            Ok(json!({ "ok": ok, "reachable": true, "status": code, "result": payload }))
        }
        Err(e) => Ok(json!({
            "ok": false,
            "reachable": false,
            "base_url": base,
            "error": format!("ReferenceEngine offline at {base}: {e}")
        })),
    }
}

// ---------------------------------------------------------------------------
// Misty / Brainy native toolbox integration
// ---------------------------------------------------------------------------

pub fn is_misty_tool(name: &str) -> bool {
    MISTY_TOOLS.contains(&name)
}

pub fn misty_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "ref_search",
            description: "Search local files, GitHub, web, and academic sources through ReferenceEngine with token-budgeted snippet compression and citations.".to_string(),
            class: Class::Read,
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query"},
                    "source_type": {"type": "string", "description": "Optional filter: all, local, web, github, academic"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 15},
                    "max_tokens": {"type": "integer", "minimum": 200, "maximum": 3000}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "ref_context",
            description: "Fetch compact, cited multi-chunk context from ReferenceEngine for grounding answers.".to_string(),
            class: Class::Read,
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 1, "maximum": 10},
                    "max_tokens": {"type": "integer", "minimum": 200, "maximum": 3000}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
        },
        ToolSpec {
            name: "ref_sources",
            description: "List indexed local directories, Git repos, and websites available in ReferenceEngine.".to_string(),
            class: Class::Read,
            parameters: json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        },
    ]
}

pub async fn run_misty_tool(name: &str, args: &Value) -> Result<Value, String> {
    let url = base_url(None);
    let res = match name {
        "ref_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .ok_or_else(|| "query is required".to_string())?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(6).clamp(1, 15);
            let st = args
                .get("source_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && *s != "all");
            let max_tokens = args.get("max_tokens").and_then(Value::as_u64).unwrap_or(900) as usize;
            run_search(&url, query, limit, "hybrid", st, max_tokens, true)
                .await
                .map_err(|e| e.message)?
        }
        "ref_context" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|q| !q.is_empty())
                .ok_or_else(|| "query is required".to_string())?;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(5).clamp(1, 10);
            let max_tokens = args.get("max_tokens").and_then(Value::as_u64).unwrap_or(1200) as usize;
            run_context(&url, query, limit, "hybrid", max_tokens)
                .await
                .map_err(|e| e.message)?
        }
        "ref_sources" => run_sources(&url).await.map_err(|e| e.message)?,
        other => return Err(format!("unknown refengine tool {other}")),
    };
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_snippet_prefers_query_matching_sentences() {
        let raw = "Unrelated intro boilerplate text that talks about weather and clouds.                    ReferenceEngine performs hybrid BM25 and vector ranking for local files.                    Another filler paragraph about cooking pasta and boiling water.";
        let out = compress_snippet(raw, "hybrid vector ranking", 100);
        assert!(out.contains("hybrid BM25 and vector ranking"), "got: {out}");
        assert!(out.len() <= 105);
    }

    #[test]
    fn pack_results_deduplicates_ranks_and_enforces_token_budget() {
        let items = vec![
            json!({
                "title": "Low copy",
                "url": "https://example.com/a",
                "sourceType": "web",
                "score": 0.4,
                "snippet": "older low score snippet"
            }),
            json!({
                "title": "Best match",
                "url": "https://example.com/a",
                "sourceType": "web",
                "score": 0.95,
                "snippet": "Detailed explanation of distillation and token efficiency. ".repeat(30)
            }),
            json!({
                "title": "Local doc",
                "path": "docs/HANDOVER.md",
                "sourceType": "local",
                "score": 0.82,
                "snippet": "ModelMistress integrates Misty and Brainy agents cleanly. ".repeat(20)
            }),
        ];
        let (hits, stats, ctx) = pack_results(&items, "distillation token efficiency", 250);
        assert_eq!(hits.len(), 2);
        assert_eq!(stats.deduped_count, 1);
        assert_eq!(hits[0].title, "Best match");
        assert!(stats.compressed_tokens <= stats.budget_tokens + 40);
        assert!(stats.tokens_saved > 0);
        assert!(ctx.contains("[1] Best match"));
        assert!(ctx.contains("[2] Local doc"));
    }

    #[test]
    fn operations_and_misty_specs_are_complete() {
        let ops = operations();
        let ids: Vec<&str> = ops.iter().filter_map(|o| o["id"].as_str()).collect();
        assert!(ids.contains(&"refengine.health"));
        assert!(ids.contains(&"refengine.search"));
        assert!(ids.contains(&"refengine.context"));
        assert!(ids.contains(&"refengine.sources"));
        assert!(ids.contains(&"refengine.index_trigger"));

        let specs = misty_specs();
        assert_eq!(specs.len(), 3);
        assert!(is_misty_tool("ref_search"));
        assert!(!is_misty_tool("unknown"));
    }

    #[tokio::test]
    async fn search_and_context_hit_a_mock_reference_engine() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 2048];
                    loop {
                        let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(2), sock.read(&mut tmp)).await else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf);
                    let body = if req.contains("/api/search") {
                        r#"{"results":[{"title":"Omni distillation notes","url":"https://example.com/omni","sourceType":"web","score":0.91,"snippet":"Omni-v7 distillation keeps a strict token budget and cites each source."},{"title":"Duplicate","url":"https://example.com/omni","sourceType":"web","score":0.2,"snippet":"lower copy"}]}"#
                    } else if req.contains("/api/context") {
                        r#"{"chunks":[{"title":"Local handover","path":"docs/HANDOVER.md","sourceType":"local","score":0.88,"text":"ModelMistress wires ReferenceEngine into Misty for local and web grounding."}]}"#
                    } else {
                        r#"{"ok":false}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let dir = crate::testing::TestDir::new("refengine-mock");
        let hub = crate::testing::hub(&dir, &[]);
        let base = format!("http://{addr}");

        let search = call(
            &hub,
            "refengine.search",
            &json!({"query": "omni distillation token", "base_url": base, "use_cache": false, "max_tokens": 400, "limit": 5}),
        )
        .await
        .unwrap();
        assert_eq!(search["ok"], true);
        assert_eq!(search["reachable"], true);
        assert_eq!(search["hits"].as_array().unwrap().len(), 1, "duplicate url is dropped");
        assert_eq!(search["hits"][0]["title"], "Omni distillation notes");
        assert!(search["context_block"].as_str().unwrap().contains("[1]"));
        assert!(search["compression"]["compressed_tokens"].as_u64().unwrap() > 0);
        assert!(search["compression"]["tokens_saved"].as_u64().is_some());

        let ctx = call(
            &hub,
            "refengine.context",
            &json!({"query": "reference engine grounding", "base_url": base, "max_tokens": 400, "limit": 3}),
        )
        .await
        .unwrap();
        assert_eq!(ctx["ok"], true);
        assert_eq!(ctx["hits"][0]["title"], "Local handover");
        assert_eq!(ctx["hits"][0]["source_type"], "local");
        assert!(ctx["context_block"].as_str().unwrap().contains("ReferenceEngine"));
        server.abort();
    }

    #[tokio::test]
    async fn offline_health_degrades_gracefully() {
        // Unroutable loopback port that should refuse immediately
        let out = check_health("http://127.0.0.1:1").await;
        assert_eq!(out["ok"].as_bool(), Some(false));
        assert_eq!(out["reachable"].as_bool(), Some(false));
        assert!(out["error"].as_str().is_some());
    }
}
