//! Talking to a running model-mistress hub: find its control file, call its operations, and bridge them to MCP over stdio.

use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

pub struct Client {
    pub url: String,
    token: String,
    http: reqwest::Client,
}

/// The home folder: `MM_HOME` when it is set to something other than blanks (trimmed, taken as given), else the
/// platform's standard folder.
pub fn default_home() -> PathBuf {
    home_for(std::env::var_os("MM_HOME"))
}

fn home_for(mm_home: Option<OsString>) -> PathBuf {
    let set = mm_home.and_then(|v| match v.to_str() {
        Some(s) => Some(s.trim()).filter(|t| !t.is_empty()).map(PathBuf::from),
        None => Some(PathBuf::from(v)),
    });
    set.unwrap_or_else(platform_home)
}

/// The standard folder for this platform, without `MM_HOME`.
fn platform_home() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("ModelMistress")
}

impl Client {
    /// The hub a client should talk to: the one `MODELMISTRESS_URL` names (with `MODELMISTRESS_TOKEN`), else the one
    /// in <home>/control.json. For a process that cannot see the home folder, such as a packaged app whose
    /// %LOCALAPPDATA% is redirected. Every error names the URL and the file that were checked.
    pub async fn find(home: Option<PathBuf>) -> Result<Self> {
        let home = home.unwrap_or_else(default_home);
        let path = home.join("control.json");
        let env_url = std::env::var("MODELMISTRESS_URL").ok();
        let env_token = std::env::var("MODELMISTRESS_TOKEN").ok();
        let control = match env_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
            Some(_) => None,
            None => read_control_file(&path)?,
        };
        let (url, token, source) = hub_address(env_url.as_deref(), env_token.as_deref(), control.as_ref(), &path)?;
        let hub = Self::new(&url, &token);
        hub.health().await.with_context(|| unanswered(&url, &source))?;
        Ok(hub)
    }

    /// A client for the hub at `url` with its token (what `find` reads from the control file).
    pub fn new(url: &str, token: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::new(),
        }
    }

    /// The token this client sends. A program that keeps a client for a long time compares it with the control file's,
    /// because a hub that restarts picks a new one.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The hub's open health answer: {ok, pid, version, uptime_s}.
    pub async fn health(&self) -> Result<Value> {
        Ok(self
            .http
            .get(format!("{}/v1/health", self.url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    // ---- what a program with a window needs: one call each, all through the hub's operations -------------------

    pub async fn status(&self) -> Result<Value> {
        self.call("service.status", json!({})).await
    }

    pub async fn list_models(&self, refresh: bool) -> Result<Vec<Value>> {
        let v = self.call("model.list", json!({"refresh": refresh})).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn loaded_models(&self) -> Result<Vec<Value>> {
        let v = self.call("model.loaded", json!({})).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn load_model(&self, model: &str, opts: Value) -> Result<Value> {
        let mut a = if opts.is_object() { opts } else { json!({}) };
        a["model"] = json!(model);
        self.call("model.load", a).await
    }

    pub async fn unload_model(&self, model: &str) -> Result<Value> {
        self.call("model.unload", json!({"model": model})).await
    }

    /// Start a download; returns the job id (`job` shows progress).
    pub async fn pull_model(&self, model: &str, source: Option<&str>) -> Result<String> {
        let mut a = json!({"model": model});
        if let Some(s) = source {
            a["source"] = json!(s);
        }
        let v = self.call("model.pull", a).await?;
        v["job"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("the hub started no download job"))
    }

    pub async fn job(&self, id: &str) -> Result<Value> {
        self.call("job.get", json!({"job": id})).await
    }

    pub async fn delete_model(&self, model: &str) -> Result<Value> {
        self.call("model.delete", json!({"model": model})).await
    }

    pub async fn search_models(&self, query: &str) -> Result<Vec<Value>> {
        let v = self.call("model.search", json!({"query": query})).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// One chat answer. `messages` is the OpenAI list ([{"role": "user", "content": "..."}]).
    pub async fn chat(&self, model: &str, messages: Vec<Value>) -> Result<Value> {
        self.call("chat.complete", json!({"model": model, "messages": messages}))
            .await
    }

    /// A streamed chat answer through `POST /v1/chat/completions`: `on_text` gets each piece as it arrives; the whole
    /// text is returned.
    pub async fn chat_stream(
        &self,
        model: &str,
        messages: Vec<Value>,
        mut on_text: impl FnMut(&str),
    ) -> Result<String> {
        use futures::StreamExt;
        let r = self
            .http
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(&self.token)
            .json(&json!({"model": model, "messages": messages, "stream": true}))
            .send()
            .await?;
        if !r.status().is_success() {
            let status = r.status();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            bail!(
                "{}",
                v["error"]["message"].as_str().unwrap_or(&format!("HTTP {status}"))
            );
        }
        let (mut all, mut buf) = (String::new(), String::new());
        let mut body = r.bytes_stream();
        while let Some(chunk) = body.next().await {
            buf.push_str(&String::from_utf8_lossy(&chunk?));
            while let Some(end) = buf.find("\n\n") {
                let event: String = buf.drain(..end + 2).collect();
                for line in event.lines() {
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    if let Some(t) = serde_json::from_str::<Value>(data.trim())
                        .ok()
                        .and_then(|v| v["choices"][0]["delta"]["content"].as_str().map(str::to_string))
                    {
                        on_text(&t);
                        all.push_str(&t);
                    }
                }
            }
        }
        Ok(all)
    }

    /// Speech to text of a file on the hub's machine (`speech.transcribe`); `model` and `language` may be empty.
    pub async fn transcribe(&self, file: &str, model: Option<&str>, language: Option<&str>) -> Result<Value> {
        let mut a = json!({"file": file});
        for (k, v) in [("model", model), ("language", language)] {
            if let Some(v) = v {
                a[k] = json!(v);
            }
        }
        self.call("speech.transcribe", a).await
    }

    /// Text to speech into a file on the hub's machine (`speech.synthesize`).
    pub async fn speak(&self, text: &str, output: &str, model: Option<&str>, voice: Option<&str>) -> Result<Value> {
        let mut a = json!({"input": text, "output": output});
        for (k, v) in [("model", model), ("voice", voice)] {
            if let Some(v) = v {
                a[k] = json!(v);
            }
        }
        self.call("speech.synthesize", a).await
    }

    pub async fn create_key(&self, peer: &str, limits: Value) -> Result<Value> {
        let mut a = if limits.is_object() { limits } else { json!({}) };
        a["peer"] = json!(peer);
        self.call("key.create", a).await
    }

    pub async fn keys(&self) -> Result<Vec<Value>> {
        let v = self.call("key.list", json!({})).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn revoke_key(&self, key: &str) -> Result<Value> {
        self.call("key.revoke", json!({"key": key})).await
    }

    pub async fn usage(&self, key: Option<&str>) -> Result<Vec<Value>> {
        let a = key.map(|k| json!({"key": k})).unwrap_or(json!({}));
        let v = self.call("usage.get", a).await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    pub async fn operations(&self) -> Result<Vec<Value>> {
        let v: Value = self
            .http
            .get(format!("{}/v1/operations", self.url))
            .bearer_auth(&self.token)
            .send()
            .await?
            .json()
            .await?;
        Ok(v["operations"].as_array().cloned().unwrap_or_default())
    }

    pub async fn call(&self, op: &str, args: Value) -> Result<Value> {
        let r = self
            .http
            .post(format!("{}/v1/call/{op}", self.url))
            .bearer_auth(&self.token)
            .json(&args)
            .send()
            .await?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(hub_failure(status, &v));
        }
        Ok(v.get("result").cloned().unwrap_or(v))
    }

    /// The models a peer key may use (`GET /v1/models`, the OpenAI list).
    pub async fn peer_models(&self) -> Result<Value> {
        let r = self
            .http
            .get(format!("{}/v1/models", self.url))
            .bearer_auth(&self.token)
            .send()
            .await?;
        answer(r).await
    }

    /// One answer from a model a peer key may use (`POST /v1/chat/completions`, not streamed).
    pub async fn peer_chat(&self, model: &str, prompt: &str, max_tokens: Option<u64>) -> Result<Value> {
        let mut body = json!({"model": model, "stream": false, "messages": [{"role": "user", "content": prompt}]});
        if let Some(n) = max_tokens {
            body["max_tokens"] = json!(n);
        }
        let r = self
            .http
            .post(format!("{}/v1/chat/completions", self.url))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await?;
        answer(r).await
    }

    /// Ask the owner to load a model this key may use (`POST /v1/requests`). Nothing loads until the owner approves.
    pub async fn peer_request(&self, model: &str, reason: &str) -> Result<Value> {
        let r = self
            .http
            .post(format!("{}/v1/requests", self.url))
            .bearer_auth(&self.token)
            .json(&json!({"model": model, "reason": reason}))
            .send()
            .await?;
        answer(r).await
    }

    /// The answer to a request this key made (`GET /v1/requests/{id}`).
    pub async fn peer_request_status(&self, id: u64) -> Result<Value> {
        let r = self
            .http
            .get(format!("{}/v1/requests/{id}", self.url))
            .bearer_auth(&self.token)
            .send()
            .await?;
        answer(r).await
    }

    pub async fn stop(&self) -> Result<()> {
        self.http
            .post(format!("{}/v1/service/stop", self.url))
            .bearer_auth(&self.token)
            .send()
            .await?;
        Ok(())
    }
}

/// MCP tool names allow letters, digits, '_' and '-': "model.list" is served as "model_list".
fn tool_name(op_id: &str) -> String {
    op_id.replace('.', "_")
}

/// The hub's answer: its body on success, else the error a caller can act on.
async fn answer(r: reqwest::Response) -> Result<Value> {
    let status = r.status();
    let v: Value = r.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        Ok(v)
    } else {
        Err(hub_failure(status, &v))
    }
}

/// The error a caller sees: the hub's stable code and its message (`code: message`), else the HTTP status.
fn hub_failure(status: reqwest::StatusCode, body: &Value) -> anyhow::Error {
    let message = body["error"]["message"].as_str().unwrap_or("");
    match body["error"]["code"].as_str() {
        Some(code) if !message.is_empty() => anyhow!("{code}: {message}"),
        _ if !message.is_empty() => anyhow!("{message}"),
        _ => anyhow!("HTTP {status}"),
    }
}

/// The control file as JSON; None when there is no hub's file at `path`.
fn read_control_file(path: &Path) -> Result<Option<Value>> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("{} is not a control file", path.display())),
        Err(_) => Ok(None),
    }
}

/// Where to find the hub: the URL, the token and the source that gave them. `MODELMISTRESS_URL` needs its token from
/// `MODELMISTRESS_TOKEN`; otherwise the control file decides. Pure, so the rules are tested without the environment.
fn hub_address(
    env_url: Option<&str>,
    env_token: Option<&str>,
    control: Option<&Value>,
    control_path: &Path,
) -> Result<(String, String, String)> {
    if let Some(url) = env_url.map(str::trim).filter(|u| !u.is_empty()) {
        let token = env_token.map(str::trim).filter(|t| !t.is_empty()).ok_or_else(|| {
            anyhow!("MODELMISTRESS_URL is {url}, but MODELMISTRESS_TOKEN is not set (the hub's token)")
        })?;
        return Ok((url.to_string(), token.to_string(), "MODELMISTRESS_URL".to_string()));
    }
    let Some(doc) = control else {
        bail!(
            "no hub found: {} does not exist and no MODELMISTRESS_URL applies. Start one with `model-mistress serve`, \
             or set MODELMISTRESS_URL and MODELMISTRESS_TOKEN to a running hub (a command given --home ignores \
             MODELMISTRESS_URL).",
            control_path.display()
        );
    };
    let url = doc["url"]
        .as_str()
        .ok_or_else(|| anyhow!("{} has no url", control_path.display()))?;
    let token = doc["token"]
        .as_str()
        .ok_or_else(|| anyhow!("{} has no token", control_path.display()))?;
    Ok((url.to_string(), token.to_string(), control_path.display().to_string()))
}

/// Why the hub at `url` did not answer. An address from the control file can be left by an earlier run, or by the copy a
/// packaged app keeps in a redirected %LOCALAPPDATA%, so that case names the variables that point at the hub meant.
fn unanswered(url: &str, source: &str) -> String {
    if source == "MODELMISTRESS_URL" {
        return format!("model-mistress at {url} is not answering (its address came from MODELMISTRESS_URL)");
    }
    format!(
        "model-mistress at {url} is not answering (its address came from {source}). That file may be left by an earlier \
         run or by a packaged copy of the app: set MODELMISTRESS_URL and MODELMISTRESS_TOKEN, or MM_HOME, to the hub you mean"
    )
}

/// What an MCP client (Claude, for one) is told about this server: what its tools are for and when to use them.
const MCP_INSTRUCTIONS: &str = "ModelMistress serves local models behind one API. `model_list` shows the models on this \
machine and which are loaded. `model_load` loads one into memory and `model_unload` frees it: a load can take minutes and \
a lot of RAM or GPU memory, so unload what you no longer need. `chat_complete` answers one prompt with a model. \
`service_status` shows the hub's version, memory and loaded models. Tools marked destructive delete or change files.";

/// What an MCP session on this server may do: the owner's operations with the owner's token, or only the model routes with
/// a peer key (for an agent that should list models and chat, and nothing that changes the hub).
#[derive(Clone, Copy)]
pub enum McpAccess<'a> {
    Owner(&'a Client, ToolSet),
    Peer(&'a Client),
}

/// Which of the hub's operations the owner's session offers as tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolSet {
    /// The operations an agent needs to see, load, unload and ask the local models, the log of a failed load, and the
    /// owner's approval queue for the loads peer keys ask for.
    Core,
    /// Every operation the hub lists: downloads, deletes, settings, Misty, the fabric and the rest.
    All,
}

/// The core tools. Each tool costs an agent context on every turn, so the rest are behind `mcp --all-tools`.
pub const CORE_OPS: &[&str] = &[
    "service.status",
    "system.status",
    "model.list",
    "model.loaded",
    "model.info",
    "model.plan",
    "model.load",
    "model.unload",
    "chat.complete",
    "logs.tail",
    "request.list",
    "request.approve",
    "request.deny",
];

impl ToolSet {
    fn includes(self, op_id: &str) -> bool {
        match self {
            ToolSet::Core => CORE_OPS.contains(&op_id),
            ToolSet::All => true,
        }
    }
}

/// What a peer key's session is told: its four tools, and that the owner does the rest.
const PEER_MCP_INSTRUCTIONS: &str = "This ModelMistress server uses a scoped key. `models_list` shows the models the key \
may use, and `chat_complete` answers one prompt with one of them. A key cannot load a model: `model_request` asks the \
owner to load one it may use, and nothing loads until the owner approves; `request_status` shows the answer. Unloading, \
downloads and settings are the owner's.";

/// The tools of a peer key: the models it may use, one answer from one of them, and a request for a model to be loaded.
fn peer_tools() -> Vec<Value> {
    vec![
        json!({"name": "models_list", "description": "List the models this key may use (the OpenAI model list).",
               "inputSchema": {"type": "object", "properties": {}},
               "annotations": {"readOnlyHint": true, "destructiveHint": false}}),
        json!({"name": "chat_complete",
               "description": "Answer one prompt with a model this key may use. The answer is not streamed.",
               "inputSchema": {"type": "object",
                               "properties": {"model": {"type": "string"}, "prompt": {"type": "string"},
                                              "max_tokens": {"type": "integer", "minimum": 1}},
                               "required": ["model", "prompt"]},
               "annotations": {"readOnlyHint": true, "destructiveHint": false}}),
        json!({"name": "model_request",
               "description": "Ask the owner to load a model this key may use. Nothing loads until the owner approves. \
                               Returns the request, with its id for request_status.",
               "inputSchema": {"type": "object",
                               "properties": {"model": {"type": "string"}, "reason": {"type": "string"}},
                               "required": ["model"]},
               "annotations": {"readOnlyHint": false, "destructiveHint": false}}),
        json!({"name": "request_status",
               "description": "The answer to a request this key made: pending, approved or denied, and the owner's note.",
               "inputSchema": {"type": "object",
                               "properties": {"id": {"type": "integer", "minimum": 1}},
                               "required": ["id"]},
               "annotations": {"readOnlyHint": true, "destructiveHint": false}}),
    ]
}

/// Serve the hub's operations in `set` as MCP tools over stdio (JSON-RPC 2.0, one message per line), with the owner's token.
/// When `MM_REA_PROXY=1` (or `mcp --with-rea`), REA's tools are appended as `rea_*` from one child process.
/// When `MM_ARTEX=1` (or `mcp --with-artex`), ARTEX's control plane is appended as `artex_*`.
/// The folds are not hub operations, so they are listed on the core set as well as on `--all-tools`.
/// A peer session never receives either fold.
pub async fn serve_mcp(hub: Client, set: ToolSet) -> Result<()> {
    let rea = crate::mcp::rea_proxy::ReaProxy::attach_from_env();
    let artex = crate::artex::ArtexLink::attach_from_env();
    serve_mcp_session(
        McpAccess::Owner(&hub, set),
        std::io::stdin().lock(),
        std::io::stdout(),
        rea.as_ref(),
        artex.as_ref(),
    )
    .await
}

/// What the owner's session is told: the core tools, and where the other operations are.
fn owner_instructions(set: ToolSet) -> String {
    match set {
        ToolSet::Core => format!(
            "{MCP_INSTRUCTIONS} Only the core tools are listed. Downloads, deletes, settings, Misty and the other operations \
             need the server started with `model-mistress mcp --all-tools`."
        ),
        ToolSet::All => MCP_INSTRUCTIONS.to_string(),
    }
}

/// The MCP loop over any line reader and writer: stdio for the CLI, buffers in the tests.
pub async fn serve_mcp_io(access: McpAccess<'_>, input: impl BufRead, out: impl Write) -> Result<()> {
    serve_mcp_session(access, input, out, None, None).await
}

fn mcp_tool_error(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

fn forward_rea(proxy: &crate::mcp::rea_proxy::ReaProxy, name: &str, args: Value) -> Value {
    use crate::mcp::rea_proxy::{admit, bound_result, ReaProxy};
    if let Err(message) = admit(name, proxy.runtime()) {
        return mcp_tool_error(&message);
    }
    let raw = match proxy.call_tool(ReaProxy::strip_prefix(name), args) {
        Ok(value) => value,
        Err(err) => return mcp_tool_error(&format!("REA: {err:#}")),
    };
    match bound_result(&raw) {
        Ok(value) => value,
        Err(message) => mcp_tool_error(&message),
    }
}

/// The MCP loop, with an optional REA child and an optional ARTEX engine already configured.
/// A peer session never receives either fold. `serve_mcp_io` passes `None` for both.
async fn serve_mcp_session(
    access: McpAccess<'_>,
    input: impl BufRead,
    mut out: impl Write,
    rea: Option<&crate::mcp::rea_proxy::ReaProxy>,
    artex: Option<&crate::artex::ArtexLink>,
) -> Result<()> {
    let rea_tools = match (access, rea) {
        (McpAccess::Owner(_, _), Some(proxy)) => proxy.visible_tools(),
        _ => Vec::new(),
    };
    let artex_tools = match (access, artex) {
        (McpAccess::Owner(_, _), Some(_)) => crate::artex::tools(),
        _ => Vec::new(),
    };
    // The owner's tools are the hub operations in the tool set. The folds, when attached, are added after that filter.
    // A peer key's tools are its four (see `peer_tools`).
    let (mut instructions, mut tools, names) = match access {
        McpAccess::Owner(hub, set) => {
            let ops: Vec<Value> = hub
                .operations()
                .await?
                .into_iter()
                .filter(|o| o["id"].as_str().is_some_and(|id| set.includes(id)))
                .collect();
            let tools: Vec<Value> = ops
                .iter()
                .map(|o| {
                    json!({
                        "name": tool_name(o["id"].as_str().unwrap_or("")),
                        "description": o["summary"],
                        "inputSchema": o["input_schema"],
                        "annotations": {"readOnlyHint": !o["mutating"].as_bool().unwrap_or(true),
                                        "destructiveHint": o["destructive"].as_bool().unwrap_or(false)}
                    })
                })
                .collect();
            let names: Vec<(String, String)> = ops
                .iter()
                .filter_map(|o| o["id"].as_str().map(|id| (tool_name(id), id.to_string())))
                .collect();
            (owner_instructions(set), tools, names)
        }
        McpAccess::Peer(_) => (PEER_MCP_INSTRUCTIONS.to_string(), peer_tools(), Vec::new()),
    };
    if !rea_tools.is_empty() {
        instructions.push_str(
            " Tools named rea_ are REA, forwarded to one child for this session. Cite evidence_id. \
             A result over the size budget is refused whole, not truncated. Runtime, capture, and \
             extract tools are omitted unless MM_REA_RUNTIME=1.",
        );
        tools.extend(rea_tools);
    }
    if !artex_tools.is_empty() {
        instructions.push_str(
            " Tools named artex_ are ARTEX, folded into this hub. A task goal must name a target \
             the operator is allowed to test. target_gate is forced on. Credentials are refused. \
             Cite recorded finding ids; do not invent findings. A result over the size budget is \
             refused whole, not truncated.",
        );
        tools.extend(artex_tools);
    }
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                writeln!(
                    out,
                    "{}",
                    json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": e.to_string()}})
                )?;
                out.flush()?;
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else {
            continue;
        }; // a notification: no reply
        let method = msg["method"].as_str().unwrap_or("");
        let reply = match method {
            "initialize" => Ok(
                json!({"protocolVersion": msg["params"]["protocolVersion"].as_str().unwrap_or("2024-11-05"),
                                      "capabilities": {"tools": {}},
                                      "serverInfo": {"name": "model-mistress", "version": env!("CARGO_PKG_VERSION")},
                                      "instructions": instructions}),
            ),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools})),
            "tools/call" => {
                let name = msg["params"]["name"].as_str().unwrap_or("").to_string();
                let args = if msg["params"]["arguments"].is_null() {
                    json!({})
                } else {
                    msg["params"]["arguments"].clone()
                };
                if crate::artex::is_artex_tool(&name) {
                    match (access, artex) {
                        (McpAccess::Owner(_, _), Some(link)) => {
                            let link = link.clone();
                            let called = name;
                            match tokio::task::spawn_blocking(move || link.dispatch(&called, &args)).await {
                                Ok(Ok(value)) => Ok(json!({
                                    "content": [{"type": "text", "text": serde_json::to_string_pretty(&value)?}],
                                    "isError": false
                                })),
                                Ok(Err(message)) => Ok(mcp_tool_error(&message)),
                                Err(err) => Ok(mcp_tool_error(&err.to_string())),
                            }
                        }
                        _ => Err((-32602, format!("no tool {name}"))),
                    }
                } else if crate::mcp::rea_proxy::ReaProxy::is_rea_tool(&name) {
                    match (access, rea) {
                        (McpAccess::Owner(_, _), Some(proxy)) => Ok(forward_rea(proxy, &name, args)),
                        _ => Err((-32602, format!("no tool {name}"))),
                    }
                } else {
                    let outcome = match access {
                        McpAccess::Owner(hub, _) => match names.iter().find(|(n, _)| *n == name) {
                            Some((_, op)) => Some(hub.call(op, args).await),
                            None => None,
                        },
                        McpAccess::Peer(peer) => match name.as_str() {
                            "models_list" => Some(peer.peer_models().await),
                            "model_request" => Some(
                                peer.peer_request(
                                    args["model"].as_str().unwrap_or(""),
                                    args["reason"].as_str().unwrap_or(""),
                                )
                                .await,
                            ),
                            "request_status" => Some(peer.peer_request_status(args["id"].as_u64().unwrap_or(0)).await),
                            "chat_complete" => Some(
                                peer.peer_chat(
                                    args["model"].as_str().unwrap_or(""),
                                    args["prompt"].as_str().unwrap_or(""),
                                    args["max_tokens"].as_u64(),
                                )
                                .await,
                            ),
                            _ => None,
                        },
                    };
                    match outcome {
                        None => Err((-32602, format!("no tool {name}"))),
                        Some(Ok(v)) => Ok(
                            json!({"content": [{"type": "text", "text": serde_json::to_string_pretty(&v)?}],
                                             "isError": false}),
                        ),
                        Some(Err(e)) => {
                            Ok(json!({"content": [{"type": "text", "text": e.to_string()}], "isError": true}))
                        }
                    }
                }
            }
            _ => Err((-32601, format!("no method {method}"))),
        };
        let msg = match reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
            }
        };
        writeln!(out, "{msg}")?;
        out.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_url_needs_a_token_and_wins_over_the_control_file() {
        let control = json!({"url": "http://127.0.0.1:1", "token": "file"});
        let path = Path::new("/home/mm/control.json");
        let (url, token, source) =
            hub_address(Some("http://10.0.0.5:7474/"), Some(" env-token "), Some(&control), path).unwrap();
        assert_eq!(
            (url.as_str(), token.as_str(), source.as_str()),
            ("http://10.0.0.5:7474/", "env-token", "MODELMISTRESS_URL")
        );
        let err = hub_address(Some("http://10.0.0.5:7474"), None, Some(&control), path).unwrap_err();
        assert!(err.to_string().contains("MODELMISTRESS_TOKEN"), "{err}");
    }

    #[test]
    fn without_the_environment_the_control_file_is_used_and_a_missing_one_is_named() {
        let control = json!({"url": "http://127.0.0.1:9", "token": "t"});
        let path = Path::new("/home/mm/control.json");
        let (url, token, source) = hub_address(None, None, Some(&control), path).unwrap();
        assert_eq!(
            (url.as_str(), token.as_str(), source.as_str()),
            ("http://127.0.0.1:9", "t", "/home/mm/control.json")
        );
        let err = hub_address(None, None, None, path).unwrap_err().to_string();
        assert!(
            err.contains("/home/mm/control.json") && err.contains("MODELMISTRESS_URL"),
            "{err}"
        );
    }

    #[test]
    fn a_control_file_address_that_refuses_says_the_file_may_be_stale() {
        let msg = unanswered("http://127.0.0.1:36209", "C:/home/control.json");
        assert!(
            msg.contains("C:/home/control.json")
                && msg.contains("may be left by an earlier run")
                && msg.contains("MODELMISTRESS_URL")
                && msg.contains("MM_HOME"),
            "{msg}"
        );
        let msg = unanswered("http://127.0.0.1:1", "MODELMISTRESS_URL");
        assert!(
            msg.contains("came from MODELMISTRESS_URL") && !msg.contains("may be left"),
            "{msg}"
        );
    }

    #[tokio::test]
    async fn mcp_answers_initialize_list_and_call_over_a_stream() {
        let home = crate::testing::temp_home();
        let hub = crate::testing::hub(&home, &["alpha"]);
        let (addr, _task) = crate::testing::serve(hub).await;
        let client = Client::new(&format!("http://{addr}"), crate::testing::TOKEN);
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"service_status\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"no_such_tool\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
        );
        let mut out = Vec::new();
        serve_mcp_io(McpAccess::Owner(&client, ToolSet::All), input.as_bytes(), &mut out)
            .await
            .unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 4, "a notification gets no reply");
        assert!(replies[0]["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("model_load"));
        let names: Vec<&str> = replies[1]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(
            names.contains(&"model_list") && names.contains(&"chat_complete"),
            "{names:?}"
        );
        assert!(replies[2]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"version\""));
        assert_eq!(replies[3]["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn a_peer_key_lists_its_models_and_is_refused_the_owner_operations() {
        let home = crate::testing::temp_home();
        let hub = crate::testing::hub(&home, &["alpha", "beta"]);
        let (_info, secret) = hub
            .keys
            .create("agent", Default::default(), vec!["alpha".into()], "hub")
            .unwrap();
        let (addr, _task) = crate::testing::serve(hub).await;
        let peer = Client::new(&format!("http://{addr}"), &secret);

        let models = peer.peer_models().await.unwrap();
        let ids: Vec<&str> = models["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["id"].as_str())
            .collect();
        assert!(ids.contains(&"alpha") && !ids.contains(&"beta"), "{ids:?}");
        let refused = peer
            .call("model.load", json!({"model": "alpha"}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.starts_with("forbidden:") && refused.contains("model routes"),
            "{refused}"
        );

        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"models_list\"}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"model_load\",",
            "\"arguments\":{\"model\":\"alpha\"}}}\n",
        );
        let mut out = Vec::new();
        serve_mcp_io(McpAccess::Peer(&peer), input.as_bytes(), &mut out)
            .await
            .unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let names: Vec<&str> = replies[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["models_list", "chat_complete", "model_request", "request_status"]
        );
        assert!(replies[1]["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("alpha"));
        assert_eq!(
            replies[2]["error"]["code"], -32602,
            "owner tools are not on a peer key's server"
        );
    }

    #[tokio::test]
    async fn folded_tools_reach_the_owner_session_and_never_a_peer() {
        std::env::remove_var("MM_ARTEX");
        assert!(crate::artex::ArtexLink::attach_from_env().is_none());
        std::env::set_var("MM_ARTEX", "1");
        std::env::set_var("MM_ARTEX_URL", "http://127.0.0.1:1");
        std::env::set_var("MM_ARTEX_TOKEN", "test-token");
        let attached = crate::artex::ArtexLink::attach_from_env();
        std::env::remove_var("MM_ARTEX");
        std::env::remove_var("MM_ARTEX_URL");
        std::env::remove_var("MM_ARTEX_TOKEN");
        let link = attached.expect("MM_ARTEX=1 with a url and token attaches");

        let home = crate::testing::temp_home();
        let hub = crate::testing::hub(&home, &["alpha"]);
        let (addr, _task) = crate::testing::serve(hub).await;
        let client = Client::new(&format!("http://{addr}"), crate::testing::TOKEN);
        let owner_input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"artex_status\",\"arguments\":{}}}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"rea_analyze_javascript_application\"}}\n",
        );
        let mut out = Vec::new();
        serve_mcp_session(
            McpAccess::Owner(&client, ToolSet::Core),
            owner_input.as_bytes(),
            &mut out,
            None,
            None,
        )
        .await
        .unwrap();
        let off: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let off_names = tool_names(&off[0]);
        assert!(
            off_names
                .iter()
                .all(|n| !n.starts_with("artex_") && !n.starts_with("rea_")),
            "{off_names:?}"
        );
        assert!(off_names.contains(&"service_status"), "{off_names:?}");
        assert!(!off_names.contains(&"model_pull"), "{off_names:?}");
        assert_eq!(off[1]["error"]["code"], -32602);
        assert_eq!(off[2]["error"]["code"], -32602);

        let mut out = Vec::new();
        serve_mcp_session(
            McpAccess::Owner(&client, ToolSet::Core),
            owner_input.as_bytes(),
            &mut out,
            None,
            Some(&link),
        )
        .await
        .unwrap();
        let on: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let on_names = tool_names(&on[0]);
        assert!(
            on_names.contains(&"artex_status") && on_names.contains(&"service_status"),
            "{on_names:?}"
        );
        assert!(
            !on_names.contains(&"model_pull") && !on_names.contains(&"model_delete"),
            "the fold is on the core set, not the full operation list: {on_names:?}"
        );
        assert!(on[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| { t["name"].as_str().map(|n| !n.starts_with("rea_")).unwrap_or(true) }));
        assert_eq!(
            on[1]["result"]["isError"], true,
            "the call reached dispatch and the engine refused"
        );
        assert!(on[1]["error"].is_null());
        assert_eq!(
            on[2]["error"]["code"], -32602,
            "REA is absent until a child is attached"
        );

        let mut cmd = std::process::Command::new("node");
        cmd.arg(concat!(env!("CARGO_MANIFEST_DIR"), "/mcp/testdata/rea_fixture.mjs"));
        let proxy = crate::mcp::rea_proxy::ReaProxy::from_command_stdio(cmd, false, std::process::Stdio::null())
            .expect("the REA fixture starts");
        let mut out = Vec::new();
        serve_mcp_session(
            McpAccess::Owner(&client, ToolSet::Core),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n".as_bytes(),
            &mut out,
            Some(&proxy),
            Some(&link),
        )
        .await
        .unwrap();
        let both: Value = serde_json::from_str(String::from_utf8(out).unwrap().lines().next().unwrap()).unwrap();
        let both_names = tool_names(&both);
        assert!(
            both_names.contains(&"rea_analyze_javascript_application") && both_names.contains(&"artex_task_create"),
            "{both_names:?}"
        );
        assert!(!both_names.contains(&"model_pull"), "{both_names:?}");

        let peer = Client::new(&format!("http://{addr}"), "not-a-peer-key");
        let mut out = Vec::new();
        serve_mcp_session(
            McpAccess::Peer(&peer),
            owner_input.as_bytes(),
            &mut out,
            Some(&proxy),
            Some(&link),
        )
        .await
        .unwrap();
        let peer_replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(
            tool_names(&peer_replies[0]),
            vec!["models_list", "chat_complete", "model_request", "request_status"]
        );
        assert_eq!(peer_replies[1]["error"]["code"], -32602);
        assert_eq!(peer_replies[2]["error"]["code"], -32602);
    }

    fn tool_names(reply: &Value) -> Vec<&str> {
        reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect()
    }

    #[tokio::test]
    async fn a_peer_key_asks_for_a_load_and_the_owner_decides() {
        let home = crate::testing::temp_home();
        let hub = crate::testing::hub(&home, &["alpha", "beta"]);
        let (_info, secret) = hub
            .keys
            .create("agent", Default::default(), vec!["alpha".into()], "hub")
            .unwrap();
        let (_info, other_secret) = hub
            .keys
            .create("other", Default::default(), vec!["alpha".into()], "hub")
            .unwrap();
        let (addr, _task) = crate::testing::serve(hub).await;
        let url = format!("http://{addr}");
        let peer = Client::new(&url, &secret);
        let other = Client::new(&url, &other_secret);
        let owner = Client::new(&url, crate::testing::TOKEN);

        let asked = peer.peer_request("alpha", "a summary pass").await.unwrap();
        let id = asked["request"]["id"].as_u64().unwrap();
        assert_eq!(
            (&asked["request"]["state"], &asked["request"]["peer"]),
            (&json!("pending"), &json!("agent")),
            "{asked}"
        );

        let refused = peer.peer_request("beta", "").await.unwrap_err().to_string();
        assert!(refused.starts_with("model_not_allowed:"), "{refused}");

        let status = peer.peer_request_status(id).await.unwrap();
        assert_eq!(status["request"]["state"], "pending", "{status}");
        let hidden = other.peer_request_status(id).await.unwrap_err().to_string();
        assert!(
            hidden.starts_with("not_found:"),
            "another key does not see this request: {hidden}"
        );

        let waiting = owner.call("request.list", json!({})).await.unwrap();
        assert_eq!(waiting["pending"], 1, "{waiting}");
        assert_eq!(waiting["requests"][0]["model"], "alpha", "{waiting}");

        let denied = owner
            .call("request.deny", json!({"id": id, "reason": "not today"}))
            .await
            .unwrap();
        assert_eq!(denied["request"]["state"], "denied", "{denied}");
        let answer = peer.peer_request_status(id).await.unwrap();
        assert_eq!(
            (&answer["request"]["state"], &answer["request"]["note"]),
            (&json!("denied"), &json!("not today")),
            "{answer}"
        );

        let again = owner
            .call("request.approve", json!({"id": id}))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            again.starts_with("not_pending:"),
            "a denied request must not load its model: {again}"
        );
    }

    #[tokio::test]
    async fn the_core_profile_offers_the_core_tools_and_all_offers_every_operation() {
        let home = crate::testing::temp_home();
        let hub = crate::testing::hub(&home, &["alpha"]);
        let (addr, _task) = crate::testing::serve(hub).await;
        let client = Client::new(&format!("http://{addr}"), crate::testing::TOKEN);
        let every: Vec<String> = client
            .operations()
            .await
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_str().map(str::to_string))
            .collect();
        let missing: Vec<&str> = CORE_OPS
            .iter()
            .copied()
            .filter(|id| !every.iter().any(|e| e.as_str() == *id))
            .collect();
        assert!(missing.is_empty(), "core operations the hub does not list: {missing:?}");

        // A call to a tool outside the core set must be refused before it reaches the hub, so the call here is harmless.
        let core_input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"model_delete\",\"arguments\":{}}}\n",
        );
        let mut out = Vec::new();
        serve_mcp_io(
            McpAccess::Owner(&client, ToolSet::Core),
            core_input.as_bytes(),
            &mut out,
        )
        .await
        .unwrap();
        let replies: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let mut core: Vec<&str> = replies[0]["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        core.sort();
        let mut expected: Vec<String> = CORE_OPS.iter().map(|id| tool_name(id)).collect();
        expected.sort();
        assert_eq!(core, expected, "the core profile lists exactly the core operations");
        assert_eq!(
            replies[1]["error"]["code"], -32602,
            "a tool outside the core set is not on this server"
        );

        let all_input = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n";
        let mut out = Vec::new();
        serve_mcp_io(McpAccess::Owner(&client, ToolSet::All), all_input.as_bytes(), &mut out)
            .await
            .unwrap();
        let all: Vec<Value> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let listed = all[0]["result"]["tools"].as_array().unwrap().len();
        assert_eq!(
            listed,
            every.len(),
            "the full profile offers every operation the hub lists"
        );
        assert!(listed > core.len());
    }

    #[test]
    fn mm_home_is_the_home_when_set() {
        assert_eq!(home_for(Some("/srv/mm".into())), PathBuf::from("/srv/mm"));
    }

    #[test]
    fn mm_home_is_trimmed_and_not_expanded() {
        assert_eq!(home_for(Some("  /srv/mm  ".into())), PathBuf::from("/srv/mm"));
        assert_eq!(home_for(Some("~/mm".into())), PathBuf::from("~/mm"));
    }

    #[test]
    fn empty_or_blank_mm_home_is_ignored() {
        assert_eq!(home_for(Some("".into())), platform_home());
        assert_eq!(home_for(Some("   ".into())), platform_home());
    }

    #[test]
    fn unset_mm_home_is_the_platform_folder() {
        assert_eq!(home_for(None), platform_home());
        assert!(platform_home().ends_with("ModelMistress"));
    }
}
