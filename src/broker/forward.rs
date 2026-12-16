//! The broker's model path (design 4.1-4.3). A request that carries a run token is served here and nowhere else: the
//! token says what it may reach, the project's policy and the provider's limits admit it, the broker puts the
//! provider's key on it (the sandbox never has one), and its tokens and cost are recorded. `/v1/responses` for the
//! hub's own callers is here too.
//!
//! A provider that speaks the client's protocol gets the request as it came; otherwise it goes through `ir`. Nothing
//! that would make the provider fetch, run or keep something on the task's behalf is sent.
//!
//! Two files in the hub's home: `provider-prices.json` (the owner's prices, `{provider: {model prefix: price}}`, US
//! dollars per million tokens) and `provider-calls.jsonl` (one line per call sent). Neither holds text or a key.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Extension, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::{FutureExt, Stream, StreamExt};
use mm_agent_core::record::Usage;
use mm_agent_core::task::DataClass;
use mm_agent_core::traits::{Admission, AdmitRequest, Denial, Permit};
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::ir::{self, Decoding, Event, Lines, Refusal, Tokens};
use super::limits::Gate;
use super::policy::{locality, HostKind, Locality, Protocol};
use super::token::{Refused, RunUse};
use super::{chat, messages, responses};
use crate::anthropic_api;
use crate::cloud::Provider;
use crate::hub::{Caller, Hub};
use crate::savings::Price;

const TOKEN_PREFIX: &str = "mmr_";
const MAX_REQUEST: usize = 64 << 20;
const MAX_ANSWER: usize = 64 << 20;
/// What an image or a file inside a request counts for when its tokens are estimated, in characters.
const INLINE_CHARS: u64 = 6400;

static GATES: Mutex<Option<HashMap<PathBuf, Arc<Gate>>>> = Mutex::new(None);
static RECORD: Mutex<()> = Mutex::new(());

/// The one gate of a hub's home: its minute windows and open calls live in memory.
pub fn gate(home: &Path) -> Arc<Gate> {
    GATES
        .lock()
        .get_or_insert_with(HashMap::new)
        .entry(home.to_path_buf())
        .or_insert_with(|| Arc::new(Gate::open(home)))
        .clone()
}

/// Why a request was not served. The message holds no key and no token.
#[derive(Debug)]
struct Reject {
    status: u16,
    code: &'static str,
    message: String,
    retry_after: Option<u64>,
}

impl Reject {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    /// In the shape the client's protocol gives errors.
    fn render(self, protocol: Protocol) -> Response {
        let body = match protocol {
            Protocol::AnthropicMessages => {
                anthropic_api::error_body(self.status, &format!("{}: {}", self.code, self.message))
            }
            _ => json!({"error": {"message": self.message, "type": self.code, "code": self.code}}),
        };
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut r = (status, Json(body)).into_response();
        if let Some(wait) = self.retry_after {
            r.headers_mut().insert("retry-after", HeaderValue::from(wait));
        }
        r
    }
}

impl From<Refusal> for Reject {
    fn from(e: Refusal) -> Self {
        Self::new(400, e.code(), e.to_string())
    }
}

impl From<Refused> for Reject {
    fn from(e: Refused) -> Self {
        let status = match e {
            Refused::Unknown | Refused::Expired => 401,
            Refused::NotLoopback | Refused::OutOfScope => 403,
            Refused::BudgetSpent => 429,
        };
        Self::new(status, e.class().as_str(), e.to_string())
    }
}

impl From<Denial> for Reject {
    fn from(d: Denial) -> Self {
        let status = if d.retry_after_secs.is_some() { 429 } else { 403 };
        Self {
            status,
            code: d.class.as_str(),
            message: d.reason,
            retry_after: d.retry_after_secs,
        }
    }
}

fn credential(h: &HeaderMap) -> Option<&str> {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .or_else(|| h.get("x-api-key").and_then(|v| v.to_str().ok()))
}

/// Serve every request that carries a run token; let the others pass on to the hub's own authentication.
pub async fn run_tokens(State(hub): State<Hub>, req: Request, next: Next) -> Response {
    let Some(secret) = credential(req.headers())
        .filter(|c| c.starts_with(TOKEN_PREFIX))
        .map(str::to_string)
    else {
        return next.run(req).await;
    };
    let inbound = match req.uri().path() {
        "/v1/chat/completions" => Protocol::OpenaiChat,
        "/v1/responses" => Protocol::OpenaiResponses,
        "/v1/messages" => Protocol::AnthropicMessages,
        _ => {
            return Reject::new(403, "policy_denied", "a run token reaches the model routes only")
                .render(Protocol::OpenaiChat)
        }
    };
    // no address known: not this machine
    let from = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0.ip());
    let Some(from) = from.filter(|ip| ip.to_canonical().is_loopback()) else {
        return Reject::from(Refused::NotLoopback).render(inbound);
    };
    let headers = req.headers().clone();
    let body = match axum::body::to_bytes(req.into_body(), MAX_REQUEST).await {
        Ok(b) => b,
        Err(_) => return Reject::new(413, "rejected", "the request is too large").render(inbound),
    };
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return Reject::new(400, "invalid_request", "the request is not JSON").render(inbound);
    };
    serve(hub, inbound, from, &secret, &headers, body)
        .await
        .unwrap_or_else(|e| e.render(inbound))
}

/// What would make the provider reach somewhere, or use something it keeps, for a sandbox that may not. `web` is
/// whether the project's internet setting lets the provider's own web search run (it never lets anything else).
fn egress(protocol: Protocol, body: &Value, web: bool) -> Result<(), Reject> {
    fn no(what: impl std::fmt::Display) -> Reject {
        Reject::new(
            403,
            "policy_denied",
            format!("a task may not use {what}: the provider would fetch, run or keep it"),
        )
    }
    fn blocks(v: &Value) -> Result<(), Reject> {
        for b in v.as_array().into_iter().flatten() {
            let source = &b["source"];
            if source["type"]
                .as_str()
                .is_some_and(|t| !matches!(t, "base64" | "text" | "content"))
            {
                return Err(no("a remote or stored source"));
            }
            for url in [&b["image_url"], &b["image_url"]["url"]] {
                if url.as_str().is_some_and(|u| !u.starts_with("data:")) {
                    return Err(no("a remote image"));
                }
            }
            if !b["file_id"].is_null() || !b["file_url"].is_null() || !b["file"]["file_id"].is_null() {
                return Err(no("a stored or remote file"));
            }
            blocks(&b["content"])?;
            blocks(&source["content"])?;
        }
        Ok(())
    }
    let (fields, tools): (&[&str], &[&str]) = match protocol {
        Protocol::OpenaiChat => (&["web_search_options"], &["function", "custom"]),
        Protocol::OpenaiResponses => (
            &["previous_response_id", "conversation", "prompt"],
            &["function", "custom", "local_shell", "apply_patch"],
        ),
        Protocol::AnthropicMessages => (&["mcp_servers", "container"], &["custom"]),
    };
    if let Some(f) = fields
        .iter()
        .find(|f| !body[**f].is_null() && !(web && **f == "web_search_options"))
    {
        return Err(no(format!("\"{f}\"")));
    }
    if body["background"] == true {
        return Err(no("a background run"));
    }
    for t in body["tools"].as_array().into_iter().flatten() {
        let ran_here = match t["type"].as_str() {
            None => protocol == Protocol::AnthropicMessages,
            // Anthropic's own tool shapes that the client runs
            Some(k) if protocol == Protocol::AnthropicMessages => {
                tools.contains(&k)
                    || ["bash_", "text_editor_", "computer_", "memory_"]
                        .iter()
                        .any(|p| k.starts_with(p))
            }
            Some(k) => tools.contains(&k),
        };
        let hosted_search = web && t["type"].as_str().is_some_and(|k| k.starts_with("web_search"));
        if !ran_here && !hosted_search {
            return Err(no(format!("tool type {}", t["type"])));
        }
    }
    blocks(&body["system"])?;
    for m in body["messages"].as_array().into_iter().flatten() {
        blocks(&m["content"])?;
    }
    for item in body["input"].as_array().into_iter().flatten() {
        if item["type"] == "item_reference" {
            return Err(no("a stored item"));
        }
        blocks(&item["content"])?;
        blocks(&item["output"])?;
    }
    Ok(())
}

fn parse(p: Protocol, body: &Value) -> Result<ir::Request, Refusal> {
    match p {
        Protocol::OpenaiChat => chat::parse_request(body),
        Protocol::OpenaiResponses => responses::parse_request(body),
        Protocol::AnthropicMessages => messages::parse_request(body),
    }
}

fn build(p: Protocol, r: &ir::Request) -> Result<Value, Refusal> {
    match p {
        Protocol::OpenaiChat => chat::build_request(r),
        Protocol::OpenaiResponses => responses::build_request(r),
        Protocol::AnthropicMessages => messages::build_request(r),
    }
}

fn usage_of(p: Protocol, answer: &Value) -> Tokens {
    let u = &answer["usage"];
    match p {
        Protocol::OpenaiChat => chat::usage(u),
        Protocol::OpenaiResponses => responses::usage(u),
        Protocol::AnthropicMessages => messages::usage(u),
    }
}

/// The request for a provider that speaks the client's protocol: as it came, but for the model, nothing kept at the
/// provider, and usage asked for.
fn same_protocol(p: Protocol, mut body: Value, model: &str) -> Value {
    body["model"] = json!(model);
    match p {
        Protocol::OpenaiChat => {
            if !body["store"].is_null() {
                body["store"] = json!(false);
            }
            if body["stream"] == true {
                body["stream_options"] = json!({"include_usage": true});
            }
        }
        Protocol::OpenaiResponses => body["store"] = json!(false),
        Protocol::AnthropicMessages => {}
    }
    body
}

/// Roughly the tokens a request will take: its text by the four characters, and the answer it asks room for.
fn estimate(body: &Value) -> (u64, u64) {
    fn chars(v: &Value) -> u64 {
        match v {
            Value::String(s) if s.starts_with("data:") => INLINE_CHARS,
            Value::String(s) => s.len() as u64,
            Value::Array(a) => a.iter().map(chars).sum(),
            Value::Object(o) if o.get("type").is_some_and(|t| t == "base64") => INLINE_CHARS,
            Value::Object(o) => o.iter().map(|(k, v)| k.len() as u64 + chars(v)).sum(),
            _ => 4,
        }
    }
    let answer = ["max_tokens", "max_completion_tokens", "max_output_tokens"]
        .iter()
        .find_map(|k| body[*k].as_u64())
        .unwrap_or(0);
    (chars(body) / 4, answer)
}

/// The addresses of an endpoint that was verified to be on this machine or on a host of the owner's.
struct Local {
    host: String,
    addrs: Vec<SocketAddr>,
}

async fn addresses(url: &str) -> Option<(String, Vec<SocketAddr>)> {
    let url = reqwest::Url::parse(url).ok()?;
    let host = url.host_str()?.to_string();
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let found = tokio::net::lookup_host((bare, url.port_or_known_default()?))
        .await
        .ok()?
        .collect::<Vec<_>>();
    (!found.is_empty()).then_some((host, found))
}

/// The hosts the owner configured: the devices, Ollama, and the fabric.
async fn owner_hosts(hub: &Hub) -> Vec<IpAddr> {
    let settings = hub.engine.settings();
    let mut urls: Vec<String> = settings.devices.iter().map(|d| d.url.clone()).collect();
    urls.push(settings.ollama_url.clone());
    if let Some(f) = crate::fabric::load(&hub.engine.home) {
        urls.extend([f.api, f.endpoint]);
    }
    let mut ips = vec![];
    for url in urls {
        if let Some((_, found)) = addresses(&url).await {
            ips.extend(found.iter().map(|a| a.ip().to_canonical()));
        }
    }
    ips
}

/// A provider that is said to be local has to be: every address its name resolves to is this machine or a configured
/// host, and the call goes to exactly those, through no proxy. `None` for a provider that claims nothing.
async fn local_endpoint(hub: &Hub, p: &Provider, model: &str) -> Result<Option<Local>, Reject> {
    let record = &p.broker;
    let said = record.model_locality.get(model).copied().unwrap_or(record.locality);
    if record.host_kind == HostKind::Cloud && record.locality == Locality::ThirdParty && said == Locality::ThirdParty {
        return Ok(None);
    }
    let not_local = || {
        Reject::new(
            403,
            "policy_denied",
            format!(
                "{}: said to be local, but its address is neither this machine nor a configured host",
                p.name
            ),
        )
    };
    let (host, addrs) = addresses(&p.base_url).await.ok_or_else(not_local)?;
    let away: Vec<IpAddr> = addrs
        .iter()
        .map(|a| a.ip().to_canonical())
        .filter(|ip| !ip.is_loopback())
        .collect();
    if !away.is_empty() {
        let mine = owner_hosts(hub).await;
        if !away.iter().all(|ip| mine.contains(ip)) {
            return Err(not_local());
        }
    }
    Ok(Some(Local { host, addrs }))
}

/// The owner's price for a model: the longest prefix that matches. A price that is not a finite number of zero or more
/// counts as none.
fn price(home: &Path, provider: &str, model: &str) -> Option<Price> {
    let all: BTreeMap<String, BTreeMap<String, Price>> =
        crate::cloud::read_json(&home.join("provider-prices.json")).ok()?;
    let model = model.to_lowercase();
    let ok = |v: f64| v.is_finite() && v >= 0.0;
    all.get(provider)?
        .iter()
        .filter(|(k, _)| model.starts_with(&k.to_lowercase()))
        .max_by_key(|(k, _)| k.len())
        .map(|(_, p)| *p)
        .filter(|p| ok(p.input) && ok(p.output) && p.cached_input.is_none_or(ok))
}

fn cost(p: &Price, t: &Tokens, input: u64, output: u64) -> f64 {
    let cached = t.cached.min(input);
    let write = t.cache_write.min(input - cached);
    let micro = (input - cached - write) as f64 * p.input
        + cached as f64 * p.cached_input.unwrap_or(p.input)
        // a cache write costs a quarter more than plain input where it is billed apart
        + write as f64 * p.input * 1.25
        + output as f64 * p.output;
    micro / 1_000_000.0
}

/// One admitted call. However it ends (answer, refusal, a client that hangs up), dropping it releases the permit,
/// counts the tokens against the run token and writes the usage record.
struct Bill {
    hub: Hub,
    gate: Arc<Gate>,
    permit: Option<Permit>,
    run: RunUse,
    provider: String,
    model: String,
    price: Option<Price>,
    estimated_input: u64,
    tokens: Tokens,
    /// Characters of the answer seen, for a provider that says nothing or a call that is cut.
    chars: u64,
    /// Whether the provider is taken to bill the call.
    charged: bool,
    complete: bool,
    outcome: &'static str,
}

impl Bill {
    fn see(&mut self, e: &Event) {
        match e {
            Event::Usage(u) => self.tokens.merge(u),
            Event::Text(t) => self.chars += t.len() as u64,
            Event::ToolArgs { delta, .. } => self.chars += delta.len() as u64,
            _ => {}
        }
    }

    fn count(&mut self, parsed: &ir::Response) {
        for p in &parsed.parts {
            self.chars += match p {
                ir::Part::Text(t) => t.len() as u64,
                ir::Part::ToolCall { arguments, .. } => arguments.len() as u64,
                _ => 0,
            };
        }
    }
}

impl Drop for Bill {
    fn drop(&mut self) {
        let Some(permit) = self.permit.take() else {
            return;
        };
        let (input, output, cost_usd) = if self.charged {
            let input = self.tokens.input.unwrap_or(self.estimated_input);
            let output = match self.tokens.output {
                Some(o) if self.complete => o,
                reported => reported.unwrap_or(0).max(self.chars / 4),
            };
            let priced = self.price.map(|p| cost(&p, &self.tokens, input, output));
            let said = self.tokens.cost_usd.filter(|c| c.is_finite() && *c >= 0.0);
            (input, output, [priced, said].into_iter().flatten().reduce(f64::max))
        } else {
            (0, 0, Some(0.0))
        };
        let usage = Usage {
            input_tokens: Some(input),
            output_tokens: Some(output),
            reasoning_tokens: self.tokens.reasoning,
            cost_usd,
        };
        // the gate's release never waits
        self.gate.release(permit, &usage).now_or_never();
        self.hub.keys.runs.spend(&self.run.id, input.saturating_add(output));
        let estimated = self.charged && !(self.complete && self.tokens.input.is_some() && self.tokens.output.is_some());
        record(
            &self.hub.engine.home,
            &json!({
                "at": chrono::Utc::now().to_rfc3339(),
                "task_id": self.run.task_id,
                "project": self.run.project,
                "provider": self.provider,
                "model": self.model,
                "input_tokens": input,
                "output_tokens": output,
                "cached_tokens": self.tokens.cached,
                "reasoning_tokens": self.tokens.reasoning,
                "cost_usd": cost_usd,
                "estimated": estimated,
                "outcome": self.outcome,
            }),
        );
    }
}

fn record(home: &Path, line: &Value) {
    use std::io::Write;
    let _one = RECORD.lock();
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("provider-calls.jsonl"))
        .and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
    if let Err(e) = written {
        tracing::warn!("provider calls: {e}");
    }
}

/// Take the exact secrets out of a text.
fn scrub(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|s| s.len() >= 8)
        .fold(text.to_string(), |t, s| t.replace(s.as_str(), "[redacted]"))
}

/// An error text that may be shown: through the redactor, the exact key and token included.
fn redacted(text: &str, secrets: &[String]) -> String {
    let exact: Vec<&str> = secrets.iter().map(String::as_str).collect();
    scrub(&crate::redact::text_with(text, &exact).0, secrets)
}

async fn serve(
    hub: Hub,
    inbound: Protocol,
    from: IpAddr,
    secret: &str,
    headers: &HeaderMap,
    body: Value,
) -> Result<Response, Reject> {
    let asked = body["model"]
        .as_str()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| Reject::new(400, "invalid_request", "name a model"))?
        .to_string();
    let (named, model) = match asked.strip_prefix(crate::cloud::PREFIX).and_then(|r| r.split_once('/')) {
        Some((p, m)) => (Some(p), m),
        None => (None, asked.as_str()),
    };
    let home = hub.engine.home.clone();
    let state = crate::cloud::load(&home);
    // the token is bound to one provider: ask which of them it is (a wrong one counts nothing)
    let mut found = None;
    for p in state.providers.iter().filter(|p| named.is_none_or(|n| n == p.id)) {
        match hub.keys.runs.check(secret, from, &p.id, model) {
            Ok(run) => {
                found = Some((p, run));
                break;
            }
            Err(Refused::OutOfScope) => {}
            Err(e) => return Err(e.into()),
        }
    }
    let Some((provider, run)) = found else {
        let why = hub.keys.runs.check(secret, from, "", model).err();
        return Err(why.unwrap_or(Refused::OutOfScope).into());
    };

    let protocols = provider.broker.protocols();
    let outbound = if protocols.contains(&inbound) {
        inbound
    } else {
        protocols[0]
    };
    let web = super::policy::lane_tools(&home, &run.project, &provider.id, model).hosted_web_search;
    egress(inbound, &body, web)?;
    let stream = body["stream"] == true;
    let include_usage = body["stream_options"]["include_usage"] == true;
    let (estimated_input, estimated_answer) = estimate(&body);
    let mut out_body = if outbound == inbound {
        same_protocol(inbound, body, model)
    } else {
        let mut request = parse(inbound, &body)?;
        request.model = model.into();
        build(outbound, &request)?
    };
    // OpenAI's newer models refuse `max_tokens`
    if provider.id == "openai" && outbound == Protocol::OpenaiChat {
        if let Some(n) = out_body.as_object_mut().and_then(|o| o.remove("max_tokens")) {
            out_body["max_completion_tokens"] = n;
        }
    }

    let local = local_endpoint(&hub, provider, model).await?;
    let key = crate::cloud::vault_key(&home, &provider.id);
    if key.is_none() && local.is_none() {
        let message = format!("{}: no API key is saved", provider.name);
        return Err(Reject::new(401, "auth", message));
    }
    // an engine of the owner's costs nothing per token unless they say it does
    let free = local.is_some() && locality(provider, model) != Locality::ThirdParty;
    let price = price(&home, &provider.id, model).or(free.then_some(Price {
        input: 0.0,
        cached_input: None,
        output: 0.0,
    }));
    if price.is_none() && provider.broker.limits.spend_per_day.is_some() {
        let message = format!(
            "{}: it has a spend cap and \"{model}\" has no price, so the cap could not hold",
            provider.name
        );
        return Err(Reject::new(403, "policy_denied", message));
    }
    let gate = gate(&home);
    let permit = gate
        .admit(&AdmitRequest {
            task_id: run.task_id.clone(),
            project: run.project.clone(),
            provider: provider.id.clone(),
            model: model.to_string(),
            // the project's own class counts
            data_class: DataClass::Public,
            estimated_tokens: estimated_input.saturating_add(estimated_answer),
        })
        .await?;
    let mut bill = Bill {
        hub: hub.clone(),
        gate,
        permit: Some(permit),
        run,
        provider: provider.id.clone(),
        model: model.to_string(),
        price,
        estimated_input,
        tokens: Tokens::default(),
        chars: 0,
        charged: false,
        complete: false,
        outcome: "cut_short",
    };

    let mut secrets = vec![secret.to_string()];
    secrets.extend(key.clone());
    // no redirects: a key must not follow one to another host
    let mut client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(300));
    if let Some(l) = &local {
        client = client.no_proxy().resolve_to_addrs(&l.host, &l.addrs);
    }
    let client = client
        .build()
        .map_err(|_| Reject::new(500, "unavailable", "no HTTP client"))?;
    let path = match outbound {
        Protocol::OpenaiChat => "/chat/completions",
        Protocol::OpenaiResponses => "/responses",
        Protocol::AnthropicMessages => "/messages",
    };
    let mut call = client
        .post(format!("{}{path}", provider.base_url.trim_end_matches('/')))
        .json(&out_body);
    if outbound == Protocol::AnthropicMessages {
        let version = headers.get("anthropic-version").and_then(|v| v.to_str().ok());
        call = call.header("anthropic-version", version.unwrap_or("2023-06-01"));
        if inbound == outbound {
            for beta in headers.get_all("anthropic-beta") {
                call = call.header("anthropic-beta", beta.clone());
            }
        }
        if let Some(k) = &key {
            call = call.header("x-api-key", k);
        }
    } else if let Some(k) = &key {
        call = call.bearer_auth(k);
    }
    // from here the provider may bill, even if the client hangs up before it answers
    bill.charged = true;
    let answer = match call.send().await {
        Ok(a) => a,
        Err(e) => {
            bill.charged = !e.is_connect();
            bill.outcome = "unreachable";
            let message = format!("{}: the provider could not be reached", provider.name);
            return Err(Reject::new(502, "unavailable", message));
        }
    };

    if !answer.status().is_success() {
        bill.charged = false;
        bill.outcome = "provider_refused";
        let status = answer.status().as_u16();
        let wait = answer
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok()?.parse().ok());
        let text = read_capped(answer, 1 << 16).await.unwrap_or_default();
        let fail = crate::cloud::refusal(status, &String::from_utf8_lossy(&text));
        return Err(Reject {
            status: fail.status,
            code: match fail.status {
                401 => "auth",
                429 => "quota",
                502 => "unavailable",
                _ => "rejected",
            },
            message: redacted(&fail.message, &secrets),
            retry_after: wait,
        });
    }

    let event_stream = answer
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|c| c.contains("event-stream"));
    if stream && event_stream {
        let out = (inbound != outbound).then(|| Out::new(inbound, model, include_usage));
        let relay = Relay::new(outbound, out, secrets, Some(bill));
        return Ok(sse_response(relay.over(answer.bytes_stream())));
    }

    let bytes = read_capped(answer, MAX_ANSWER)
        .await
        .ok_or_else(|| Reject::new(502, "unavailable", "the provider's answer was cut or too large"))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| Reject::new(502, "unavailable", "the provider's answer was not JSON"))?;
    let parsed = match outbound {
        Protocol::OpenaiChat => chat::parse_response(&value),
        Protocol::OpenaiResponses => responses::parse_response(&value),
        Protocol::AnthropicMessages => messages::parse_response(&value),
    };
    bill.complete = true;
    bill.outcome = "ok";
    bill.tokens = usage_of(outbound, &value);
    if let Ok(p) = &parsed {
        bill.count(p);
    }
    let text = if inbound == outbound {
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        let mut parsed = parsed.map_err(|e| {
            bill.outcome = "bad_answer";
            Reject::new(502, "unavailable", e.to_string())
        })?;
        if parsed.model.is_empty() {
            parsed.model = model.to_string();
        }
        translated(inbound, &parsed).to_string()
    };
    Ok(([("content-type", "application/json")], scrub(&text, &secrets)).into_response())
}

/// A whole answer in the client's protocol.
fn translated(to: Protocol, r: &ir::Response) -> Value {
    match to {
        Protocol::OpenaiChat => chat::build_response(r),
        Protocol::OpenaiResponses => responses::build_response(r),
        Protocol::AnthropicMessages => {
            let mut out = anthropic_api::from_openai(&chat::build_response(r), &r.model);
            out["usage"] = messages::usage_json(&r.usage);
            if r.stop == ir::Stop::Refusal {
                out["stop_reason"] = json!("refusal");
            }
            out
        }
    }
}

async fn read_capped(answer: reqwest::Response, cap: usize) -> Option<Vec<u8>> {
    let mut all = vec![];
    let mut chunks = answer.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        all.extend_from_slice(&chunk.ok()?);
        if all.len() > cap {
            return None;
        }
    }
    Some(all)
}

/// The writer of the client's stream when the provider speaks another protocol.
enum Out {
    Chat(chat::Encoder),
    Messages(chat::Encoder, Box<anthropic_api::StreamConv>),
    Responses(responses::Encoder),
}

impl Out {
    fn new(to: Protocol, model: &str, include_usage: bool) -> Self {
        match to {
            Protocol::OpenaiChat => Self::Chat(chat::Encoder::new(model, include_usage)),
            Protocol::OpenaiResponses => Self::Responses(responses::Encoder::new(model)),
            Protocol::AnthropicMessages => Self::Messages(
                chat::Encoder::new(model, true),
                Box::new(anthropic_api::StreamConv::new(model)),
            ),
        }
    }

    fn event(&mut self, e: &Event) -> String {
        match self {
            Self::Chat(c) => c.event(e),
            Self::Messages(c, m) => m.feed(&c.event(e)).concat(),
            Self::Responses(r) => r.event(e),
        }
    }

    fn finish(&mut self) -> String {
        match self {
            Self::Chat(c) => c.finish(),
            Self::Messages(c, m) => {
                let mut out = m.feed(&c.finish()).concat();
                out.push_str(&m.finish().concat());
                out
            }
            Self::Responses(r) => r.finish(),
        }
    }
}

/// A provider's stream on its way to the client, line by line: passed on as it is, or written again in the client's
/// protocol; either way its usage is read.
struct Relay {
    from: Protocol,
    /// `None`: the client speaks the provider's protocol.
    out: Option<Out>,
    lines: Lines,
    decoding: Decoding,
    secrets: Vec<String>,
    bill: Option<Bill>,
    stopped: bool,
    done: bool,
    failed: bool,
}

impl Relay {
    fn new(from: Protocol, out: Option<Out>, secrets: Vec<String>, bill: Option<Bill>) -> Self {
        Self {
            from,
            out,
            lines: Lines::default(),
            decoding: Decoding::default(),
            secrets,
            bill,
            stopped: false,
            done: false,
            failed: false,
        }
    }

    fn line(&mut self, line: &str, sink: &mut String) {
        if self.out.is_none() {
            sink.push_str(&scrub(line, &self.secrets));
        }
        let Some(data) = ir::sse_data(line) else {
            return;
        };
        let mut events = vec![];
        match self.from {
            Protocol::OpenaiChat => chat::decode(data, &mut self.decoding, &mut events),
            Protocol::OpenaiResponses => responses::decode(data, &mut self.decoding, &mut events),
            Protocol::AnthropicMessages => messages::decode(data, &mut self.decoding, &mut events),
        }
        for mut e in events {
            match &mut e {
                Event::Stop(_) => self.stopped = true,
                Event::Done => self.done = true,
                Event::Error(m) => {
                    self.failed = true;
                    *m = redacted(m, &self.secrets);
                }
                _ => {}
            }
            if let Some(bill) = &mut self.bill {
                bill.see(&e);
            }
            if let Some(out) = &mut self.out {
                sink.push_str(&scrub(&out.event(&e), &self.secrets));
            }
        }
    }

    /// The provider's stream ended. A translated one that stopped short says so rather than look finished.
    fn end(mut self, sink: &mut String) {
        if let Some(rest) = self.lines.rest() {
            self.line(&rest, sink);
        }
        let whole = self.done || self.stopped;
        if let Some(bill) = &mut self.bill {
            bill.complete = self.done || (self.stopped && bill.tokens.output.is_some());
            bill.outcome = match (self.failed, whole) {
                (true, _) => "provider_error",
                (false, true) => "ok",
                (false, false) => "cut_short",
            };
        }
        if let Some(out) = &mut self.out {
            if !whole && !self.failed {
                sink.push_str(&out.event(&Event::Error("the provider's stream ended early".into())));
            }
            sink.push_str(&out.finish());
        }
    }

    fn over<S, E>(self, upstream: S) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send
    where
        S: Stream<Item = Result<Bytes, E>> + Send + 'static,
        E: Send + 'static,
    {
        futures::stream::unfold(Some((self, upstream.boxed())), |state| async move {
            let (mut relay, mut upstream) = state?;
            let mut sink = String::new();
            match upstream.next().await {
                Some(Ok(chunk)) => {
                    for line in relay.lines.feed(&chunk) {
                        relay.line(&line, &mut sink);
                    }
                    Some((Ok(Bytes::from(sink)), Some((relay, upstream))))
                }
                // the bill is closed before the client sees the end
                _ => {
                    relay.end(&mut sink);
                    Some((Ok(Bytes::from(sink)), None))
                }
            }
        })
        .filter(|r| futures::future::ready(!matches!(r, Ok(b) if b.is_empty())))
    }
}

fn sse_response(stream: impl Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static) -> Response {
    (
        [("content-type", "text/event-stream"), ("cache-control", "no-cache")],
        Body::from_stream(stream),
    )
        .into_response()
}

/// `POST /v1/responses` for the hub's owner and peers: the request becomes a chat and goes through the hub's own chat
/// handler, so model names, `auto`, peer keys and quotas apply as they do there; the answer is translated back.
pub async fn hub_responses(
    State(hub): State<Hub>,
    Extension(who): Extension<Caller>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let to = Protocol::OpenaiResponses;
    let request = responses::parse_request(&body).and_then(|r| Ok((chat::build_request(&r)?, r)));
    let (chat_body, request) = match request {
        Ok(x) => x,
        Err(e) => return Reject::from(e).render(to),
    };
    let answer = match crate::hub::chat(State(hub), Extension(who), headers, Json(chat_body)).await {
        Ok(a) => a,
        Err(e) => return e.into_response(),
    };
    if !answer.status().is_success() {
        return answer;
    }
    let routed: Vec<_> = answer
        .headers()
        .iter()
        .filter(|(k, _)| k.as_str().starts_with("x-mm-"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut out = if request.stream {
        let out = Out::new(to, &request.model, false);
        let relay = Relay::new(Protocol::OpenaiChat, Some(out), vec![], None);
        sse_response(relay.over(answer.into_body().into_data_stream()))
    } else {
        let bytes = axum::body::to_bytes(answer.into_body(), MAX_ANSWER)
            .await
            .unwrap_or_default();
        let parsed = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| chat::parse_response(&v).ok());
        match parsed {
            Some(mut p) => {
                if p.model.is_empty() {
                    p.model = request.model.clone();
                }
                Json(responses::build_response(&p)).into_response()
            }
            None => Reject::new(502, "unavailable", "the model's answer was not a chat").render(to),
        }
    };
    for (k, v) in routed {
        out.headers_mut().insert(k, v);
    }
    out
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::routing::any;
    use mm_agent_core::task::DataClass;

    use super::super::limits::Limits;
    use super::super::policy::Record;
    use super::super::testing::{allow, home, provider};
    use super::super::token::Grant;
    use super::*;
    use crate::engine::{Engine, Settings};

    const KEY: &str = "sk\x2dcanary-0123456789abcdef";

    #[derive(Clone)]
    struct Seen {
        path: String,
        headers: HeaderMap,
        body: Value,
    }

    #[derive(Clone)]
    struct Fake {
        url: String,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    /// A provider on this machine that keeps what it got and always answers the same.
    async fn fake(status: u16, content_type: &'static str, answer: String) -> Fake {
        let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
        let keep = seen.clone();
        let app = axum::Router::new().fallback(any(move |req: Request| {
            let (keep, answer) = (keep.clone(), answer.clone());
            async move {
                let path = req.uri().path().to_string();
                let headers = req.headers().clone();
                let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap();
                keep.lock().push(Seen {
                    path,
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                (
                    StatusCode::from_u16(status).unwrap(),
                    [("content-type", content_type)],
                    answer,
                )
            }
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        Fake { url, seen }
    }

    async fn json_fake(answer: Value) -> Fake {
        fake(200, "application/json", answer.to_string()).await
    }

    async fn sse_fake(events: &[Value], end: &str) -> Fake {
        let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        fake(200, "text/event-stream", body + end).await
    }

    struct Rig {
        home: crate::testing::TestDir,
        hub: Hub,
        url: String,
    }

    fn record_of(protocol: Protocol) -> Record {
        Record {
            protocols: vec![protocol],
            ..Record::default()
        }
    }

    /// A hub with one provider `p`, allowed to project `proj`, with a saved key.
    async fn rig(base_url: &str, record: Record, settings: Settings) -> Rig {
        let home = home();
        provider(&home, "p", base_url, record);
        allow(&home, "proj", "p", DataClass::Working);
        crate::cloud::run(&home, "provider.key.set", &json!({"id": "p", "key": KEY}))
            .await
            .unwrap();
        serve_hub(home, settings).await
    }

    async fn serve_hub(home: crate::testing::TestDir, settings: Settings) -> Rig {
        let hub = Hub::new(Engine::new(home.to_path_buf(), settings), crate::hub::new_token());
        let app = crate::hub::router(hub.clone());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(l, app.into_make_service_with_connect_info::<SocketAddr>())
                .await
                .unwrap()
        });
        Rig { home, hub, url }
    }

    impl Rig {
        fn token(&self, max_requests: u32) -> String {
            let grant = Grant {
                task_id: "t1".into(),
                project: "proj".into(),
                provider: "p".into(),
                models: vec!["m".into()],
                max_requests,
                max_tokens: 1_000_000,
                ttl: Duration::from_secs(60),
            };
            self.hub.keys.runs.mint(grant).unwrap().1
        }

        async fn post(&self, path: &str, token: &str, body: Value) -> (u16, String) {
            let r = reqwest::Client::new()
                .post(format!("{}{path}", self.url))
                .bearer_auth(token)
                .header("anthropic-beta", "some-beta")
                .json(&body)
                .send()
                .await
                .unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }

        fn calls(&self) -> Vec<Value> {
            std::fs::read_to_string(self.home.join("provider-calls.jsonl"))
                .unwrap_or_default()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        }

        fn prices(&self, input: f64, output: f64) {
            let prices = json!({"p": {"m": {"input": input, "output": output}}});
            std::fs::write(self.home.join("provider-prices.json"), prices.to_string()).unwrap();
        }

        /// Nothing the hub wrote holds a secret.
        fn assert_no_secret_on_disk(&self, token: &str) {
            for entry in std::fs::read_dir(&*self.home).unwrap().flatten() {
                let text = String::from_utf8_lossy(&std::fs::read(entry.path()).unwrap_or_default()).into_owned();
                assert!(!text.contains(KEY) && !text.contains(token), "{:?}", entry.path());
            }
        }
    }

    fn events(sse: &str) -> Vec<Value> {
        sse.lines()
            .filter_map(ir::sse_data)
            .filter_map(|d| serde_json::from_str(d).ok())
            .collect()
    }

    fn text_messages(body: Value) -> Value {
        let mut b = json!({"model": "m", "max_tokens": 50, "messages": [{"role": "user", "content": "hi"}]});
        for (k, v) in body.as_object().unwrap() {
            b[k] = v.clone();
        }
        b
    }

    #[tokio::test]
    async fn the_same_protocol_goes_as_it_came_with_the_vault_key_and_is_recorded() {
        let up = json_fake(
            json!({"id": "msg_1", "type": "message", "model": "m", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "hello"}],
            "usage": {"input_tokens": 1000, "output_tokens": 500}}),
        )
        .await;
        let rig = rig(&up.url, record_of(Protocol::AnthropicMessages), Settings::default()).await;
        rig.prices(2.0, 8.0);
        let token = rig.token(5);
        let body = text_messages(json!({"thinking": {"type": "adaptive"}}));
        let (status, text) = rig.post("/v1/messages", &token, body).await;
        assert_eq!(status, 200, "{text}");
        assert!(text.contains("hello"));

        let seen = up.seen.lock()[0].clone();
        assert_eq!(seen.path, "/v1/messages");
        assert_eq!(seen.headers["x-api-key"], KEY);
        assert!(seen.headers.get("authorization").is_none(), "the run token stays here");
        assert_eq!(seen.headers["anthropic-beta"], "some-beta");
        assert_eq!(seen.body["thinking"]["type"], "adaptive");

        let calls = rig.calls();
        let c = &calls[0];
        assert_eq!(
            [&c["task_id"], &c["project"], &c["provider"], &c["model"]],
            ["t1", "proj", "p", "m"]
        );
        assert_eq!([&c["input_tokens"], &c["output_tokens"]], [1000, 500]);
        assert!((c["cost_usd"].as_f64().unwrap() - 0.006).abs() < 1e-9, "{c}");
        assert_eq!([&c["outcome"], &c["estimated"]], [&json!("ok"), &json!(false)]);
        rig.assert_no_secret_on_disk(&token);
    }

    #[tokio::test]
    async fn responses_over_a_chat_provider_carries_tools_and_results() {
        let up = json_fake(
            json!({"model": "m", "choices": [{"index": 0, "finish_reason": "tool_calls",
            "message": {"role": "assistant", "content": null, "tool_calls": [{"id": "call_2", "type": "function",
                "function": {"name": "list_dir", "arguments": "{\"path\": \".\"}"}}]}}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 7}}),
        )
        .await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiChat), Settings::default()).await;
        let token = rig.token(5);
        let body = json!({"model": "m", "instructions": "be brief", "reasoning": {"effort": "high"},
            "include": ["reasoning.encrypted_content"], "store": false,
            "tools": [{"type": "function", "name": "list_dir", "parameters": {"type": "object"}}],
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "list files"}]},
                      {"type": "function_call", "call_id": "call_1", "name": "list_dir", "arguments": "{}"},
                      {"type": "function_call_output", "call_id": "call_1", "output": "a.txt"}]});
        let (status, text) = rig.post("/v1/responses", &token, body).await;
        assert_eq!(status, 200, "{text}");
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["output"][0]["type"], "function_call");
        assert_eq!(out["output"][0]["call_id"], "call_2");
        assert_eq!(out["usage"]["total_tokens"], 12);

        let seen = up.seen.lock()[0].clone();
        assert_eq!(seen.path, "/v1/chat/completions");
        assert_eq!(seen.headers["authorization"], format!("Bearer {KEY}").as_str());
        assert_eq!(seen.body["reasoning_effort"], "high");
        assert_eq!(
            seen.body["messages"][0],
            json!({"role": "system", "content": "be brief"})
        );
        assert_eq!(seen.body["messages"][2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(
            seen.body["messages"][3],
            json!({"role": "tool", "tool_call_id": "call_1", "content": "a.txt"})
        );
        assert_eq!(rig.calls()[0]["cost_usd"], Value::Null, "no price: not guessed");
    }

    #[tokio::test]
    async fn messages_streams_from_a_responses_provider() {
        let up = sse_fake(
            &[
                json!({"type": "response.created", "response": {"model": "m"}}),
                json!({"type": "response.output_text.delta", "output_index": 0, "delta": "hi there"}),
                json!({"type": "response.output_item.added", "output_index": 1,
                       "item": {"type": "function_call", "call_id": "call_1", "name": "ls"}}),
                json!({"type": "response.function_call_arguments.delta", "output_index": 1, "delta": "{\"a\":1}"}),
                json!({"type": "response.completed", "response": {"status": "completed",
                       "usage": {"input_tokens": 9, "output_tokens": 4}}}),
            ],
            "",
        )
        .await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiResponses), Settings::default()).await;
        let token = rig.token(5);
        let tools = json!([{"name": "ls", "input_schema": {"type": "object"}}]);
        let body = text_messages(json!({"stream": true, "tools": tools}));
        let (status, sse) = rig.post("/v1/messages", &token, body).await;
        assert_eq!(status, 200, "{sse}");
        let got = events(&sse);
        assert!(got.iter().any(|e| e["delta"]["text"] == "hi there"), "{sse}");
        assert!(got.iter().any(|e| e["content_block"]["name"] == "ls"), "{sse}");
        assert!(got.iter().any(|e| e["delta"]["partial_json"] == "{\"a\":1}"), "{sse}");
        assert!(got.iter().any(|e| e["delta"]["stop_reason"] == "tool_use"), "{sse}");
        assert_eq!(got.last().unwrap()["type"], "message_stop");
        let seen = up.seen.lock()[0].clone();
        assert_eq!(
            (seen.path.as_str(), &seen.body["store"]),
            ("/v1/responses", &json!(false))
        );
        assert_eq!(
            [&rig.calls()[0]["input_tokens"], &rig.calls()[0]["output_tokens"]],
            [9, 4]
        );
    }

    #[tokio::test]
    async fn chat_and_responses_stream_from_a_messages_provider() {
        let up = sse_fake(
            &[
                json!({"type": "message_start", "message": {"model": "m", "usage":
                       {"input_tokens": 3, "cache_read_input_tokens": 10, "output_tokens": 1}}}),
                json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
                json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "yes"}}),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 6}}),
                json!({"type": "message_stop"}),
            ],
            "",
        )
        .await;
        let rig = rig(&up.url, record_of(Protocol::AnthropicMessages), Settings::default()).await;
        let token = rig.token(5);
        let chat = json!({"model": "cloud/p/m", "stream": true, "stream_options": {"include_usage": true},
                          "messages": [{"role": "user", "content": "hi"}]});
        let (status, sse) = rig.post("/v1/chat/completions", &token, chat).await;
        assert_eq!(status, 200, "{sse}");
        let got = events(&sse);
        assert!(
            got.iter().any(|e| e["choices"][0]["delta"]["content"] == "yes"),
            "{sse}"
        );
        assert!(got.iter().any(|e| e["choices"][0]["finish_reason"] == "stop"), "{sse}");
        assert_eq!(got.last().unwrap()["usage"]["prompt_tokens"], 13);
        assert!(sse.ends_with("data: [DONE]\n\n"));

        let (status, sse) = rig
            .post(
                "/v1/responses",
                &token,
                json!({"model": "m", "stream": true, "input": "hi"}),
            )
            .await;
        assert_eq!(status, 200, "{sse}");
        let done = events(&sse).pop().unwrap();
        assert_eq!(done["type"], "response.completed");
        assert_eq!(done["response"]["output"][0]["content"][0]["text"], "yes");
        assert_eq!(done["response"]["usage"]["output_tokens"], 6);
        assert_eq!(up.seen.lock()[1].body["max_tokens"], 8192);
        assert_eq!(rig.calls().len(), 2);
        assert_eq!(rig.calls()[0]["cached_tokens"], 10);
    }

    #[tokio::test]
    async fn a_stream_that_stops_short_says_so_and_is_estimated() {
        let up = sse_fake(&[json!({"choices": [{"delta": {"content": "half an answ"}}]})], "").await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiChat), Settings::default()).await;
        let token = rig.token(5);
        let (_, sse) = rig
            .post("/v1/messages", &token, text_messages(json!({"stream": true})))
            .await;
        assert!(events(&sse).iter().any(|e| e["type"] == "error"), "{sse}");
        assert!(!sse.contains("message_stop"), "{sse}");
        let c = rig.calls()[0].clone();
        assert_eq!([&c["outcome"], &c["estimated"]], [&json!("cut_short"), &json!(true)]);
        assert_eq!(c["output_tokens"], 3);
    }

    #[tokio::test]
    async fn what_cannot_be_carried_or_would_reach_out_is_refused_by_name() {
        let up = json_fake(json!({})).await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiChat), Settings::default()).await;
        let token = rig.token(50);
        let cited = json!([{"role": "user", "content": [{"type": "text", "text": "a", "citations": [{}]}]}]);
        for (body, status, named) in [
            (text_messages(json!({"messages": cited})), 400, "citations"),
            (text_messages(json!({"surprise": 1})), 400, "surprise"),
            (
                text_messages(json!({"tools": [{"type": "web_search_20250305", "name": "web_search"}]})),
                403,
                "web_search",
            ),
            (
                text_messages(json!({"mcp_servers": [{"url": "https://example.com"}]})),
                403,
                "mcp_servers",
            ),
            (
                text_messages(json!({"messages": [{"role": "user", "content":
                    [{"type": "image", "source": {"type": "url", "url": "https://example.com/?data"}}]}]})),
                403,
                "remote",
            ),
        ] {
            let (got, text) = rig.post("/v1/messages", &token, body).await;
            assert_eq!(got, status, "{text}");
            assert!(text.contains(named), "{text}");
        }
        let (got, text) = rig
            .post(
                "/v1/responses",
                &token,
                json!({"model": "m", "input": "x", "previous_response_id": "resp_1"}),
            )
            .await;
        assert!(got == 403 && text.contains("previous_response_id"), "{text}");
        assert!(up.seen.lock().is_empty() && rig.calls().is_empty());
    }

    #[tokio::test]
    async fn hosted_web_search_runs_only_when_the_internet_setting_is_open_and_nothing_else_does() {
        use crate::broker::policy::{save_project, Internet, Profile, Project};
        let up = json_fake(
            json!({"id": "msg_1", "type": "message", "model": "m", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "ok"}], "usage": {"input_tokens": 1, "output_tokens": 1}}),
        )
        .await;
        let rig = rig(&up.url, record_of(Protocol::AnthropicMessages), Settings::default()).await;
        let token = rig.token(50);
        let search = || text_messages(json!({"tools": [{"type": "web_search_20250305", "name": "web_search"}]}));
        let set = |internet: Option<Internet>| {
            let mut p = Project::new("proj", DataClass::Public);
            p.profile = Some(Profile::Open);
            p.internet = internet;
            save_project(&rig.home, p).unwrap();
            let mut r = crate::cloud::load(&rig.home).provider("p").unwrap().broker.clone();
            r.policy.max_data_class = Some(DataClass::Public);
            crate::cloud::set_record(&rig.home, "p", r).unwrap();
        };
        for internet in [
            None,
            Some(Internet::None),
            Some(Internet::ReadOnlyFetch),
            Some(Internet::Allowlist),
        ] {
            set(internet);
            let (got, text) = rig.post("/v1/messages", &token, search()).await;
            assert!(got == 403 && text.contains("web_search"), "{internet:?}: {got} {text}");
        }
        assert!(up.seen.lock().is_empty());
        set(Some(Internet::Open));
        let (got, text) = rig.post("/v1/messages", &token, search()).await;
        assert_eq!(got, 200, "{text}");
        // the others stay refused, whatever the setting
        let (got, text) = rig
            .post(
                "/v1/messages",
                &token,
                text_messages(json!({"mcp_servers": [{"url": "https://example.com"}]})),
            )
            .await;
        assert!(got == 403 && text.contains("mcp_servers"), "{text}");
        let code = text_messages(json!({"tools": [{"type": "code_execution_20250522", "name": "code_execution"}]}));
        let (got, text) = rig.post("/v1/messages", &token, code).await;
        assert!(got == 403 && text.contains("code_execution"), "{text}");
        // private data cuts `open` back to nothing
        let mut p = Project::new("proj", DataClass::Working);
        p.profile = Some(Profile::Open);
        p.internet = Some(Internet::Open);
        save_project(&rig.home, p).unwrap();
        let (got, _) = rig.post("/v1/messages", &token, search()).await;
        assert_eq!(got, 403);
    }

    #[tokio::test]
    async fn the_token_and_the_policy_decide() {
        let up = json_fake(json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}]})).await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiChat), Settings::default()).await;
        let chat = |model: &str| json!({"model": model, "messages": [{"role": "user", "content": "hi"}]});
        let token = rig.token(1);
        let path = "/v1/chat/completions";
        assert_eq!(rig.post(path, "mmr_nonsense", chat("m")).await.0, 401);
        assert_eq!(rig.post(path, &token, chat("other")).await.0, 403);
        assert_eq!(rig.post("/v1/embeddings", &token, chat("m")).await.0, 403);
        assert_eq!(rig.post(path, &token, chat("m")).await.0, 200);
        assert_eq!(
            rig.post(path, &token, chat("m")).await.0,
            429,
            "the budget is one request"
        );

        super::super::policy::remove_project(&rig.home, "proj").unwrap();
        let (status, text) = rig.post(path, &rig.token(1), chat("m")).await;
        assert!(status == 403 && text.contains("policy_denied"), "{text}");
        assert_eq!(up.seen.lock().len(), 1);
    }

    #[tokio::test]
    async fn a_providers_error_is_shown_without_the_key() {
        let echo = json!({"error": {"message": format!("Incorrect API key provided: {KEY}")}});
        let up = fake(401, "application/json", echo.to_string()).await;
        let rig = rig(&up.url, record_of(Protocol::OpenaiChat), Settings::default()).await;
        let token = rig.token(5);
        let (status, text) = rig.post("/v1/messages", &token, text_messages(json!({}))).await;
        assert_eq!(status, 401, "{text}");
        assert!(text.contains("Incorrect API key") && !text.contains(KEY), "{text}");
        let c = rig.calls()[0].clone();
        assert_eq!([&c["input_tokens"], &c["output_tokens"]], [0, 0]);
        assert_eq!(c["outcome"], "provider_refused");
        rig.assert_no_secret_on_disk(&token);
    }

    #[tokio::test]
    async fn a_spend_cap_counts_what_the_calls_cost_and_needs_a_price() {
        let up = json_fake(json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 500_000, "completion_tokens": 0}}))
        .await;
        let mut record = record_of(Protocol::OpenaiChat);
        record.limits = Limits {
            spend_per_day: Some(1.0),
            ..Limits::default()
        };
        let rig = rig(&up.url, record, Settings::default()).await;
        let token = rig.token(5);
        let chat = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        let (status, text) = rig.post("/v1/chat/completions", &token, chat.clone()).await;
        assert!(status == 403 && text.contains("no price"), "{text}");
        rig.prices(4.0, 4.0);
        assert_eq!(rig.post("/v1/chat/completions", &token, chat.clone()).await.0, 200);
        let (status, text) = rig.post("/v1/chat/completions", &token, chat).await;
        assert!(status == 429 && text.contains("spend per day"), "{text}");
    }

    #[tokio::test]
    async fn a_local_engine_is_free_and_needs_no_key() {
        let up = json_fake(json!({"choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 2}}))
        .await;
        let record = Record {
            host_kind: HostKind::LocalServer,
            locality: Locality::ThisMachine,
            ..Record::default()
        };
        let home = home();
        provider(&home, "p", &up.url, record);
        allow(&home, "proj", "p", DataClass::Personal);
        let rig = serve_hub(home, Settings::default()).await;
        let chat = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(rig.post("/v1/chat/completions", &rig.token(1), chat).await.0, 200);
        assert!(up.seen.lock()[0].headers.get("authorization").is_none());
        assert_eq!(rig.calls()[0]["cost_usd"], json!(0.0));
    }

    #[tokio::test]
    async fn a_local_claim_must_resolve_to_this_machine_or_a_configured_host() {
        // an address kept for documentation: nothing is there, and nothing may be sent to it
        let away = "http://192.0.2.1:9/v1";
        let record = Record {
            locality: Locality::OwnDevices,
            ..Record::default()
        };
        let rig = rig(away, record, Settings::default()).await;
        let chat = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        let (status, text) = rig.post("/v1/chat/completions", &rig.token(1), chat).await;
        assert!(status == 403 && text.contains("said to be local"), "{text}");
        assert!(rig.calls().is_empty());

        let settings = Settings {
            devices: vec![crate::devices::DeviceConfig {
                name: "other".into(),
                url: "http://192.0.2.1:8080".into(),
                key: String::new(),
            }],
            ..Settings::default()
        };
        let known = serve_hub(home(), settings).await;
        let p = crate::cloud::load(&rig.home).provider("p").unwrap().clone();
        assert!(local_endpoint(&known.hub, &p, "m").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn the_hubs_own_callers_speak_responses_too() {
        let up = json_fake(
            json!({"model": "m", "choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 2}}),
        )
        .await;
        let rig = rig(&up.url, Record::default(), Settings::default()).await;
        let owner = rig.hub.token.to_string();
        let body = json!({"model": "cloud/p/m", "input": "hi"});
        let (status, text) = rig.post("/v1/responses", &owner, body).await;
        assert_eq!(status, 200, "{text}");
        let out: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(out["output"][0]["content"][0]["text"], "ok");
        let (status, text) = rig
            .post(
                "/v1/responses",
                &owner,
                json!({"model": "cloud/p/m", "input": "hi", "background": true}),
            )
            .await;
        assert!(status == 400 && text.contains("background"), "{text}");
    }
}
