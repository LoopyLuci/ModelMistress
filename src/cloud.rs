//! Cloud API providers, and which models the pickers show.
//!
//! A provider is an OpenAI-compatible endpoint (OpenAI, Anthropic's compatibility endpoint, OpenRouter, Gemini, Groq,
//! Mistral, xAI, DeepSeek, or any other). Its models are served by this hub under `cloud/<provider>/<model>`.
//!
//! Visibility is one list for everything a picker offers: a whole provider (a cloud one, or the local groups
//! `router`, `misty`, `mm`, `local`, `ollama`) or a single model can be hidden. Hidden models are left out of
//! `GET /v1/models` and of the pickers; a request that names one still works.
//!
//! `<home>/providers.json` holds the providers and what is hidden. API keys are in `<home>/provider-keys.json`, sealed with a key from the OS credential
//! store (src/secretbox.rs); no operation returns one. Changing a provider's address forgets its key, so a key is only ever sent to the
//! address it was typed for.
//!
//! A provider also carries the broker's record (src/broker/policy.rs): data policy and limits for agent tasks. It
//! starts allowing nothing, and a changed address resets it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::broker::policy::Record;
use crate::engine::{Fail, Result};
use crate::hub::Hub;

pub const PREFIX: &str = "cloud/";

/// The groups of models on this machine, which can be hidden like a provider.
pub const LOCAL_GROUPS: &[(&str, &str)] = &[
    ("router", "Auto router"),
    ("misty", "Misty"),
    ("mm", "MM models"),
    ("local", "Local models"),
    ("ollama", "Ollama"),
];

/// Providers with a known address: (id, name, base URL, kind).
pub const PRESETS: &[(&str, &str, &str, &str)] = &[
    ("openai", "OpenAI", "https://api.openai.com/v1", "openai"),
    ("anthropic", "Anthropic", "https://api.anthropic.com/v1", "anthropic"),
    ("openrouter", "OpenRouter", "https://openrouter.ai/api/v1", "openai"),
    (
        "google",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "openai",
    ),
    ("groq", "Groq", "https://api.groq.com/openai/v1", "openai"),
    ("mistral", "Mistral", "https://api.mistral.ai/v1", "openai"),
    ("xai", "xAI", "https://api.x.ai/v1", "openai"),
    ("deepseek", "DeepSeek", "https://api.deepseek.com/v1", "openai"),
];

/// A first fetch that returns more models than this starts with all of them hidden, so the pickers are not flooded.
const SHOW_ALL_UP_TO: usize = 40;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    /// `openai` or `anthropic` (how the model list is asked for).
    pub kind: String,
    #[serde(default)]
    pub models: Vec<String>,
    /// What agent tasks may do with it. The hub's own chat does not read this.
    #[serde(default)]
    pub broker: Record,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// Group or cloud provider ids that are switched off.
    #[serde(default)]
    pub hidden_providers: BTreeSet<String>,
    /// Model ids (as the hub lists them) that are switched off.
    #[serde(default)]
    pub hidden_models: BTreeSet<String>,
}

impl State {
    /// Whether the pickers offer this model: neither it nor its provider is switched off.
    pub fn shows(&self, provider: &str, model: &str) -> bool {
        !self.hidden_providers.contains(provider) && !self.hidden_models.contains(model)
    }

    pub fn provider(&self, id: &str) -> Option<&Provider> {
        self.providers.iter().find(|p| p.id == id)
    }
}

// One writer at a time: two toggles clicked together must not lose each other.
static WRITE: Mutex<()> = Mutex::new(());

fn state_path(home: &Path) -> PathBuf {
    home.join("providers.json")
}

const KEYS_NAME: &str = "provider-keys";

fn keys_path(home: &Path) -> PathBuf {
    home.join("provider-keys.json")
}

fn io(what: &str, e: impl std::fmt::Display) -> Fail {
    Fail::new(500, "io", format!("{what}: {e}"))
}

pub(crate) fn read_json<T: Default + for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| io(&path.display().to_string(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(io(&path.display().to_string(), e)),
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize, secret: bool) -> Result<()> {
    let name = path.display().to_string();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| io(&name, e))?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| io(&name, e))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    std::io::Write::write_all(&mut opts.open(&tmp).map_err(|e| io(&name, e))?, &bytes).map_err(|e| io(&name, e))?;
    std::fs::rename(&tmp, path).map_err(|e| io(&name, e))
}

/// The saved state. A file that cannot be read counts as empty here, so a model list never fails over it.
pub fn load(home: &Path) -> State {
    read_json(&state_path(home)).unwrap_or_else(|e: Fail| {
        tracing::warn!("providers: {}", e.message);
        State::default()
    })
}

/// Change the state. An unreadable file is an error here, so it is never overwritten.
fn update<T>(home: &Path, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    let _one = WRITE.lock();
    let mut st: State = read_json(&state_path(home))?;
    let out = f(&mut st)?;
    write_json(&state_path(home), &st, false)?;
    Ok(out)
}

/// The saved keys. The file is sealed (src/secretbox.rs); one written by an earlier version, in plain text, is read
/// as it is and sealed on the next change.
fn read_keys(home: &Path) -> Result<BTreeMap<String, String>> {
    let bytes = match std::fs::read(keys_path(home)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(io("provider-keys", e)),
    };
    let plain = if crate::secretbox::is_sealed(&bytes) {
        crate::secretbox::open(home, KEYS_NAME, &bytes)?
    } else {
        bytes
    };
    serde_json::from_slice(&plain).map_err(|e| io("provider-keys", e))
}

fn write_keys(home: &Path, all: &BTreeMap<String, String>) -> Result<()> {
    let plain = serde_json::to_vec(all).map_err(|e| io("provider-keys", e))?;
    let sealed = crate::secretbox::seal(home, KEYS_NAME, &plain)?;
    std::fs::create_dir_all(home).map_err(|e| io("provider-keys", e))?;
    let tmp = keys_path(home).with_extension("json.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    std::io::Write::write_all(&mut opts.open(&tmp).map_err(|e| io("provider-keys", e))?, &sealed)
        .map_err(|e| io("provider-keys", e))?;
    std::fs::rename(&tmp, keys_path(home)).map_err(|e| io("provider-keys", e))
}

fn keys(home: &Path) -> BTreeMap<String, String> {
    read_keys(home).unwrap_or_else(|e| {
        tracing::warn!("providers: {}", e.message);
        BTreeMap::new()
    })
}

fn set_key(home: &Path, id: &str, key: Option<&str>) -> Result<()> {
    let _one = WRITE.lock();
    let mut all = read_keys(home)?;
    match key {
        Some(k) => all.insert(id.to_string(), k.to_string()),
        None => all.remove(id),
    };
    write_keys(home, &all)
}

/// The one reader of a provider's saved key: for putting it on an outbound request, never for returning it.
pub(crate) fn vault_key(home: &Path, id: &str) -> Option<String> {
    keys(home).remove(id)
}

/// Replace a provider's broker record.
pub fn set_record(home: &Path, id: &str, record: Record) -> Result<()> {
    update(home, |st| {
        let p = st
            .providers
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or_else(|| Fail::not_found(format!("no provider \"{id}\"")))?;
        p.broker = record;
        Ok(())
    })
}

pub fn model_id(provider: &str, model: &str) -> String {
    format!("{PREFIX}{provider}/{model}")
}

pub fn is_cloud(model: &str) -> bool {
    model.starts_with(PREFIX)
}

/// The group of a model that is on this machine, by what the model list says about it.
pub fn local_group(source: &str, native: bool) -> &'static str {
    match source {
        "router" => "router",
        "misty" => "misty",
        s if s.starts_with("ollama-daemon") => "ollama",
        _ if native => "mm",
        _ => "local",
    }
}

/// An address a key may be sent to: HTTPS anywhere, plain HTTP only on this machine.
fn check_base_url(url: &str) -> Result<String> {
    let url = url.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(url).map_err(|e| Fail::invalid(format!("base_url is not an address: {e}")))?;
    if !parsed.username().is_empty() || parsed.password().is_some() || parsed.query().is_some() {
        return Err(Fail::invalid("base_url must not carry a user name, password or query"));
    }
    let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    match parsed.scheme() {
        "https" => Ok(url.to_string()),
        "http" if loopback => Ok(url.to_string()),
        _ => Err(Fail::invalid(
            "base_url must start with https:// (http:// only for this machine)",
        )),
    }
}

fn check_provider_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 32
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !ok {
        return Err(Fail::invalid(
            "a provider id is 1 to 32 lower-case letters, digits, '-' or '_'",
        ));
    }
    if LOCAL_GROUPS.iter().any(|(g, _)| *g == id) {
        return Err(Fail::invalid(format!("\"{id}\" is the name of a local group")));
    }
    Ok(())
}

/// The cloud models the pickers offer, as entries of `GET /v1/models`. A provider with no key offers nothing.
pub fn openai_entries(home: &Path) -> Vec<Value> {
    let st = load(home);
    let keys = keys(home);
    let mut out = Vec::new();
    for p in st.providers.iter().filter(|p| keys.contains_key(&p.id)) {
        for m in &p.models {
            let id = model_id(&p.id, m);
            if st.shows(&p.id, &id) {
                out.push(json!({"id": id, "object": "model", "created": 0, "owned_by": p.id}));
            }
        }
    }
    out
}

/// The cloud models as entries of `model.list`, each saying whether it is switched on.
pub fn list_entries(home: &Path) -> Vec<Value> {
    let st = load(home);
    let keys = keys(home);
    let mut out = Vec::new();
    for p in st.providers.iter().filter(|p| keys.contains_key(&p.id)) {
        for m in &p.models {
            let id = model_id(&p.id, m);
            let shown = st.shows(&p.id, &id);
            out.push(
                json!({"id": id, "source": "cloud", "provider": p.id, "provider_name": p.name,
                            "label": m, "loaded": Value::Null, "shown": shown}),
            );
        }
    }
    out
}

/// Add `provider` and `shown` to the entries of `model.list` that are on this machine.
pub fn annotate_local(home: &Path, entries: &mut [Value]) {
    let st = load(home);
    for v in entries {
        let group = local_group(
            v["source"].as_str().unwrap_or(""),
            v["native"].as_bool().unwrap_or(false),
        );
        let shown = st.shows(group, v["id"].as_str().unwrap_or(""));
        v["provider"] = json!(group);
        v["shown"] = json!(shown);
    }
}

/// llama.cpp's own request fields, which a cloud API refuses.
const LOCAL_ONLY: &[&str] = &[
    "cache_prompt",
    "return_progress",
    "timings_per_token",
    "return_tokens",
    "min_p",
    "repeat_penalty",
    "top_k",
    "mirostat",
    "mirostat_tau",
    "mirostat_eta",
    "n_probs",
    "id_slot",
    "chat_template_kwargs",
    "reasoning_format",
    "n_predict",
    "samplers",
    "grammar",
    "typical_p",
    "dry_multiplier",
];

/// The request as the provider should get it.
fn upstream_body(p: &Provider, upstream_model: &str, mut body: Value) -> Value {
    if let Some(o) = body.as_object_mut() {
        for k in LOCAL_ONLY {
            o.remove(*k);
        }
        o.insert("model".into(), json!(upstream_model));
        // OpenAI's newer models refuse `max_tokens`
        if p.id == "openai" {
            if let Some(n) = o.remove("max_tokens") {
                o.entry("max_completion_tokens").or_insert(n);
            }
        }
    }
    body
}

fn client() -> Result<reqwest::Client> {
    // no redirects: a key must not follow one to another host
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| Fail::new(500, "io", e.to_string()))
}

/// Split `cloud/<provider>/<model>` and find the provider and its key.
fn target(home: &Path, id: &str) -> Result<(Provider, String, String)> {
    let rest = id.strip_prefix(PREFIX).unwrap_or(id);
    let (pid, model) = rest
        .split_once('/')
        .filter(|(_, m)| !m.is_empty())
        .ok_or_else(|| Fail::not_found(format!("\"{id}\" is not a cloud model (cloud/<provider>/<model>)")))?;
    let st = load(home);
    let p = st
        .provider(pid)
        .ok_or_else(|| Fail::not_found(format!("no provider \"{pid}\"; add it on the Providers page")))?;
    let key = vault_key(home, pid)
        .ok_or_else(|| Fail::new(401, "no_provider_key", format!("{}: no API key is saved", p.name)))?;
    Ok((p.clone(), model.to_string(), key))
}

/// Send a chat to the provider that has the model, and hand back its answer as it comes.
pub async fn send(home: &Path, id: &str, body: Value) -> Result<reqwest::Response> {
    let (p, model, key) = target(home, id)?;
    client()?
        .post(format!("{}/chat/completions", p.base_url))
        .bearer_auth(key)
        .json(&upstream_body(&p, &model, body))
        .send()
        .await
        .map_err(|e| Fail::new(502, "provider_unreachable", format!("{}: {}", p.name, e.without_url())))
}

/// A provider's refusal in the hub's error shape. Its message is kept; the key is never in it.
pub fn refusal(status: u16, text: &str) -> Fail {
    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let message = body["error"]["message"]
        .as_str()
        .or_else(|| body[0]["error"]["message"].as_str()) // Gemini answers with a list
        .or_else(|| body["message"].as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("the provider answered {status}"));
    let message: String = message.chars().take(500).collect();
    let (status, code) = match status {
        401 | 403 => (401, "provider_refused_key"),
        404 => (404, "provider_not_found"),
        429 => (429, "provider_rate_limited"),
        400..=499 => (400, "provider_refused"),
        _ => (502, "provider_error"),
    };
    Fail::new(status, code, message)
}

/// Ask a provider which models it has.
async fn fetch_models(p: &Provider, key: &str) -> Result<Vec<String>> {
    let mut req = client()?
        .get(format!("{}/models", p.base_url))
        .timeout(Duration::from_secs(30));
    req = if p.kind == "anthropic" {
        req.header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
            .query(&[("limit", "1000")])
    } else {
        req.bearer_auth(key)
    };
    let resp = req
        .send()
        .await
        .map_err(|e| Fail::new(502, "provider_unreachable", format!("{}: {}", p.name, e.without_url())))?;
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| Fail::new(502, "provider_error", e.without_url().to_string()))?;
    if !(200..300).contains(&status) {
        return Err(refusal(status, &text));
    }
    let body: Value =
        serde_json::from_str(&text).map_err(|_| Fail::new(502, "provider_error", "the model list was not JSON"))?;
    let list = body["data"]
        .as_array()
        .ok_or_else(|| Fail::new(502, "provider_error", "the model list had no \"data\""))?;
    let ids: BTreeSet<String> = list
        .iter()
        .filter_map(|m| m["id"].as_str())
        // Gemini names them models/<id>
        .map(|id| id.strip_prefix("models/").unwrap_or(id).to_string())
        .collect();
    Ok(ids.into_iter().collect())
}

/// What the Providers page shows. No keys, only whether one is saved.
fn overview(home: &Path) -> Value {
    let st = load(home);
    let keys = keys(home);
    let providers: Vec<Value> = st
        .providers
        .iter()
        .map(|p| {
            let models: Vec<Value> = p
                .models
                .iter()
                .map(|m| {
                    let id = model_id(&p.id, m);
                    json!({"id": id, "name": m, "shown": !st.hidden_models.contains(&id)})
                })
                .collect();
            json!({"id": p.id, "name": p.name, "base_url": p.base_url, "kind": p.kind,
                   "has_key": keys.contains_key(&p.id), "shown": !st.hidden_providers.contains(&p.id),
                   "models": models})
        })
        .collect();
    let local: Vec<Value> = LOCAL_GROUPS
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name, "shown": !st.hidden_providers.contains(*id)}))
        .collect();
    let presets: Vec<Value> = PRESETS
        .iter()
        .map(|(id, name, url, kind)| json!({"id": id, "name": name, "base_url": url, "kind": kind}))
        .collect();
    json!({"providers": providers, "local": local, "presets": presets,
           "hidden_models": st.hidden_models})
}

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "provider", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let id = json!({"type": "string", "description": "the provider's id, such as openai"});
    vec![
        op("provider.list", "Cloud API providers and their models, the local model groups, and what is switched on for the model pickers. Never returns a key", false, false, json!({}), &[]),
        op(
            "provider.save",
            "Add a cloud provider or change one. A preset id (openai, anthropic, openrouter, google, groq, mistral, xai, deepseek) needs nothing else. Changing the address forgets the saved key",
            true,
            false,
            json!({"id": id, "name": {"type": "string"}, "base_url": {"type": "string", "description": "an OpenAI-compatible address, https"},
                   "kind": {"type": "string", "enum": ["openai", "anthropic"]},
                   "models": {"type": "array", "items": {"type": "string"}, "description": "model names to add by hand"}}),
            &["id"],
        ),
        op("provider.remove", "Remove a cloud provider and its saved key", true, true, json!({"id": id}), &["id"]),
        op(
            "provider.key.set",
            "Save a provider's API key on this machine (an empty key removes it)",
            true,
            false,
            json!({"id": id, "key": {"type": "string"}}),
            &["id", "key"],
        ),
        op("provider.refresh", "Ask a provider which models it has", true, false, json!({"id": id}), &["id"]),
        op(
            "provider.show",
            "Switch what the model pickers offer: a whole provider or local group (provider), or single models (models)",
            true,
            false,
            json!({"provider": {"type": "string"}, "models": {"type": "array", "items": {"type": "string"}}, "show": {"type": "boolean"}}),
            &["show"],
        ),
    ]
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str().ok_or_else(|| Fail::invalid(format!("{k} is needed")))
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value> {
    run(&hub.engine.home, id, a).await
}

pub(crate) async fn run(home: &Path, id: &str, a: &Value) -> Result<Value> {
    match id {
        "provider.list" => {}
        "provider.save" => {
            let pid = text(a, "id")?.trim().to_string();
            check_provider_id(&pid)?;
            let preset = PRESETS.iter().find(|p| p.0 == pid);
            let moved = update(home, |st| {
                let old = st.provider(&pid).cloned();
                let base = a["base_url"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| old.as_ref().map(|p| p.base_url.clone()))
                    .or_else(|| preset.map(|p| p.2.to_string()))
                    .ok_or_else(|| Fail::invalid("base_url is needed for a provider that is not a preset"))?;
                let base = check_base_url(&base)?;
                let pick = |k: &str, was: Option<&String>, preset: Option<&str>, last: &str| {
                    a[k].as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .or_else(|| was.cloned())
                        .or_else(|| preset.map(str::to_string))
                        .unwrap_or_else(|| last.to_string())
                };
                let name = pick("name", old.as_ref().map(|p| &p.name), preset.map(|p| p.1), &pid);
                let kind = pick("kind", old.as_ref().map(|p| &p.kind), preset.map(|p| p.3), "openai");
                let mut models = old.as_ref().map(|p| p.models.clone()).unwrap_or_default();
                for m in a["models"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                    let m = m.trim().to_string();
                    if !m.is_empty() && !models.contains(&m) {
                        models.push(m);
                    }
                }
                let moved = old.as_ref().is_some_and(|p| p.base_url != base);
                let new = Provider {
                    id: pid.clone(),
                    name,
                    base_url: base,
                    kind,
                    models,
                    // the owner's yes was for the old address
                    broker: old.filter(|_| !moved).map(|p| p.broker).unwrap_or_default(),
                };
                match st.providers.iter_mut().find(|p| p.id == pid) {
                    Some(p) => *p = new,
                    None => st.providers.push(new),
                }
                Ok(moved)
            })?;
            if moved {
                set_key(home, &pid, None)?;
                crate::broker::policy::forget_provider(home, &pid)?;
            }
        }
        "provider.remove" => {
            let pid = text(a, "id")?;
            update(home, |st| {
                if st.provider(pid).is_none() {
                    return Err(Fail::not_found(format!("no provider \"{pid}\"")));
                }
                st.providers.retain(|p| p.id != pid);
                st.hidden_providers.remove(pid);
                let prefix = model_id(pid, "");
                st.hidden_models.retain(|m| !m.starts_with(&prefix));
                Ok(())
            })?;
            set_key(home, pid, None)?;
            crate::broker::policy::forget_provider(home, pid)?;
        }
        "provider.key.set" => {
            let pid = text(a, "id")?;
            if load(home).provider(pid).is_none() {
                return Err(Fail::not_found(format!("no provider \"{pid}\"")));
            }
            let key = text(a, "key")?.trim();
            if key.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return Err(Fail::invalid("an API key has no spaces or line breaks"));
            }
            set_key(home, pid, Some(key).filter(|k| !k.is_empty()))?;
        }
        "provider.refresh" => {
            let pid = text(a, "id")?;
            let (p, _, key) = target(home, &model_id(pid, "-"))?;
            let found = fetch_models(&p, &key).await?;
            update(home, |st| {
                let Some(p) = st.providers.iter_mut().find(|p| p.id == pid) else {
                    return Ok(());
                };
                let first = p.models.is_empty();
                let new: Vec<String> = found.iter().filter(|m| !p.models.contains(m)).cloned().collect();
                p.models.extend(new.iter().cloned());
                p.models.sort();
                // a long list starts switched off, and so does anything that turns up later in a list that long
                if (first && new.len() > SHOW_ALL_UP_TO) || (!first && p.models.len() > SHOW_ALL_UP_TO) {
                    let hide: Vec<String> = new.iter().map(|m| model_id(pid, m)).collect();
                    st.hidden_models.extend(hide);
                }
                Ok(())
            })?;
        }
        "provider.show" => {
            let show = a["show"]
                .as_bool()
                .ok_or_else(|| Fail::invalid("show must be true or false"))?;
            let provider = a["provider"].as_str();
            let models: Vec<String> = a["models"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if provider.is_none() && models.is_empty() {
                return Err(Fail::invalid("name a provider or models"));
            }
            update(home, |st| {
                if let Some(p) = provider {
                    if st.provider(p).is_none() && !LOCAL_GROUPS.iter().any(|(g, _)| *g == p) {
                        return Err(Fail::not_found(format!("no provider \"{p}\"")));
                    }
                    if show {
                        st.hidden_providers.remove(p);
                    } else {
                        st.hidden_providers.insert(p.to_string());
                    }
                }
                for m in &models {
                    if show {
                        st.hidden_models.remove(m);
                    } else {
                        st.hidden_models.insert(m.clone());
                    }
                }
                Ok(())
            })?;
        }
        _ => return Err(Fail::not_found(format!("no operation {id}"))),
    }
    Ok(overview(home))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};

    fn home() -> crate::testing::TestDir {
        crate::testing::TestDir::lazy("mm-cloud")
    }

    /// A provider on this machine that records nothing and checks the key.
    async fn fake_provider() -> String {
        async fn models(h: axum::http::HeaderMap) -> (axum::http::StatusCode, axum::Json<Value>) {
            if h.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer sk-test") {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    axum::Json(json!({"error": {"message": "bad key"}})),
                );
            }
            (
                axum::http::StatusCode::OK,
                axum::Json(json!({"data": [{"id": "big"}, {"id": "models/small"}]})),
            )
        }
        async fn chat(axum::Json(b): axum::Json<Value>) -> axum::Json<Value> {
            axum::Json(json!({"model": b["model"], "got_top_k": b.get("top_k").is_some()}))
        }
        let app = axum::Router::new()
            .route("/v1/models", get(models))
            .route("/v1/chat/completions", post(chat));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        url
    }

    fn shown_ids(home: &Path) -> Vec<String> {
        openai_entries(home)
            .iter()
            .map(|m| m["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn add_refresh_toggle_and_chat() {
        let home = home();
        let url = fake_provider().await;
        run(&home, "provider.save", &json!({"id": "fake", "base_url": url}))
            .await
            .unwrap();
        assert!(shown_ids(&home).is_empty(), "no key, nothing offered");
        run(&home, "provider.key.set", &json!({"id": "fake", "key": "sk-test"}))
            .await
            .unwrap();
        let seen = run(&home, "provider.refresh", &json!({"id": "fake"})).await.unwrap();
        assert!(!seen.to_string().contains("sk-test"), "the key is never returned");
        assert_eq!(shown_ids(&home), ["cloud/fake/big", "cloud/fake/small"]);

        run(
            &home,
            "provider.show",
            &json!({"models": ["cloud/fake/big"], "show": false}),
        )
        .await
        .unwrap();
        assert_eq!(shown_ids(&home), ["cloud/fake/small"]);
        run(&home, "provider.show", &json!({"provider": "fake", "show": false}))
            .await
            .unwrap();
        assert!(shown_ids(&home).is_empty());
        run(&home, "provider.show", &json!({"provider": "fake", "show": true}))
            .await
            .unwrap();
        assert_eq!(shown_ids(&home), ["cloud/fake/small"], "the single model stays off");

        // hidden is not blocked
        let resp = send(&home, "cloud/fake/big", json!({"model": "cloud/fake/big", "top_k": 40}))
            .await
            .unwrap();
        let v: Value = resp.json().await.unwrap();
        assert_eq!(v, json!({"model": "big", "got_top_k": false}));
    }

    #[tokio::test]
    async fn a_wrong_key_says_so_and_moving_a_provider_forgets_the_key() {
        let home = home();
        let url = fake_provider().await;
        run(&home, "provider.save", &json!({"id": "fake", "base_url": url}))
            .await
            .unwrap();
        run(&home, "provider.key.set", &json!({"id": "fake", "key": "nope"}))
            .await
            .unwrap();
        let e = run(&home, "provider.refresh", &json!({"id": "fake"}))
            .await
            .unwrap_err();
        assert_eq!(
            (e.status, e.code, e.message.as_str()),
            (401, "provider_refused_key", "bad key")
        );

        let v = run(
            &home,
            "provider.save",
            &json!({"id": "fake", "base_url": "https://elsewhere.example/v1"}),
        )
        .await
        .unwrap();
        assert_eq!(v["providers"][0]["has_key"], false);
    }

    #[tokio::test]
    async fn local_groups_hide_like_providers() {
        let home = home();
        run(&home, "provider.show", &json!({"provider": "ollama", "show": false}))
            .await
            .unwrap();
        let mut list = vec![
            json!({"id": "ollama/x", "source": "ollama-daemon"}),
            json!({"id": "y", "source": "folder"}),
        ];
        annotate_local(&home, &mut list);
        assert_eq!(list[0]["shown"], false);
        assert_eq!(list[1]["shown"], true);
        assert_eq!(list[1]["provider"], "local");
    }

    #[test]
    fn saved_keys_are_sealed_and_an_old_plain_file_is_read_then_sealed() {
        let h = home();
        set_key(&h, "openai", Some("sk-first-secret")).unwrap();
        let raw = std::fs::read(keys_path(&h)).unwrap();
        assert!(crate::secretbox::is_sealed(&raw));
        assert!(!raw.windows(8).any(|w| w == b"sk-first"));
        assert_eq!(keys(&h).get("openai").map(String::as_str), Some("sk-first-secret"));
        // a file from the version that kept plain text
        std::fs::write(keys_path(&h), br#"{"groq": "gsk-old"}"#).unwrap();
        assert_eq!(keys(&h).get("groq").map(String::as_str), Some("gsk-old"));
        set_key(&h, "openai", Some("sk-second")).unwrap();
        let raw = std::fs::read(keys_path(&h)).unwrap();
        assert!(crate::secretbox::is_sealed(&raw));
        let all = keys(&h);
        assert_eq!(all.get("groq").map(String::as_str), Some("gsk-old"));
        assert_eq!(all.get("openai").map(String::as_str), Some("sk-second"));
        // a damaged sealed file is an error, never overwritten with an empty list
        let mut bad = raw.clone();
        *bad.last_mut().unwrap() ^= 1;
        std::fs::write(keys_path(&h), &bad).unwrap();
        assert!(set_key(&h, "x", Some("y")).is_err());
        assert_eq!(std::fs::read(keys_path(&h)).unwrap(), bad);
    }

    #[test]
    fn an_old_state_file_loads_and_its_providers_allow_nothing() {
        let h = home();
        std::fs::create_dir_all(&*h).unwrap();
        let old = r#"{"providers":[{"id":"openai","name":"OpenAI","base_url":"https://api.openai.com/v1",
            "kind":"openai","models":["m"]}],"hidden_models":["cloud/openai/m"]}"#;
        std::fs::write(state_path(&h), old).unwrap();
        let st = load(&h);
        assert_eq!(st.providers[0].models, ["m"]);
        assert_eq!(st.providers[0].broker, Record::default());
        assert!(!st.providers[0].broker.enabled);
    }

    #[test]
    fn keys_go_only_to_https_or_this_machine() {
        assert!(check_base_url("https://api.openai.com/v1/").unwrap().ends_with("/v1"));
        assert!(check_base_url("http://127.0.0.1:1234/v1").is_ok());
        assert!(check_base_url("http://example.com/v1").is_err());
        assert!(check_base_url("https://user:pw@example.com").is_err());
        assert!(check_provider_id("ollama").is_err());
        assert!(check_provider_id("My Provider").is_err());
    }

    #[tokio::test]
    async fn a_planted_key_and_run_token_appear_in_no_record_file_or_refusal() {
        use crate::broker::{limits, policy, testing, token};
        use mm_agent_core::task::DataClass;
        use mm_agent_core::traits::{Admission, AdmitRequest};
        let h = home();
        testing::provider(&h, "p", "https://api.example/v1", Record::default());
        set_key(&h, "p", Some("sk-canary-secret")).unwrap();
        testing::allow(&h, "repo", "p", DataClass::Working);
        let keys = crate::hosting::Keys::open(&h);
        let grant = token::Grant {
            task_id: "t".into(),
            project: "repo".into(),
            provider: "p".into(),
            models: vec!["m".into()],
            max_requests: 1,
            max_tokens: 10,
            ttl: Duration::from_secs(60),
        };
        let (_, run_token) = keys.runs.mint(grant).unwrap();
        let gate = limits::Gate::open(&h);
        let mut request = AdmitRequest {
            task_id: "t".into(),
            project: "repo".into(),
            provider: "p".into(),
            model: "m".into(),
            data_class: DataClass::Working,
            estimated_tokens: 1,
        };
        gate.admit(&request).await.unwrap();
        request.data_class = DataClass::Personal;
        let denial = gate.admit(&request).await.unwrap_err();
        let mut seen = format!("{denial} {denial:?} {:?} {:?}", load(&h), policy::projects(&h).unwrap());
        for entry in std::fs::read_dir(&*h).unwrap() {
            seen += &String::from_utf8_lossy(&std::fs::read(entry.unwrap().path()).unwrap());
        }
        assert!(!seen.contains("sk-canary") && !seen.contains(&run_token));
    }

    #[test]
    fn openai_gets_max_completion_tokens() {
        let p = Provider {
            id: "openai".into(),
            name: "OpenAI".into(),
            base_url: String::new(),
            kind: "openai".into(),
            models: vec![],
            broker: Record::default(),
        };
        let b = upstream_body(&p, "m", json!({"max_tokens": 5, "min_p": 0.1}));
        assert_eq!(b, json!({"model": "m", "max_completion_tokens": 5}));
    }
}
