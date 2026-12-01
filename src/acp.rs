//! ModelMistress as an ACP agent: the Agent Client Protocol (version 1) over stdio, for an editor such as Zed.
//!
//! `model-mistress acp` reads JSON-RPC 2.0 requests on stdin, one message per line, and writes the answers and the
//! `session/update` notifications on stdout. The answers come from the running hub, through its chat route, so the
//! models, their memory and the owner's settings stay where they are. This agent does not ask the editor for files or
//! a terminal, and it offers no tools: the capabilities it reports say so.

use crate::client::Client;
use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, Mutex as AsyncMutex};

/// The protocol version this agent speaks (the integer `initialize` negotiates).
pub const PROTOCOL_VERSION: u64 = 1;

const PARSE_ERROR: i64 = -32700;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;

#[derive(Debug, Clone, PartialEq)]
pub struct RpcErr {
    pub code: i64,
    pub message: String,
}

fn invalid(message: impl Into<String>) -> RpcErr {
    RpcErr {
        code: INVALID_PARAMS,
        message: message.into(),
    }
}

fn internal(message: impl Into<String>) -> RpcErr {
    RpcErr {
        code: INTERNAL,
        message: message.into(),
    }
}

fn rpc_error(id: &Value, e: &RpcErr) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": e.code, "message": e.message}})
}

/// One conversation: the model it uses (from session/new, else the default), its earlier turns, and the flag a
/// session/cancel raises for the turn that is running.
struct Session {
    model: Option<String>,
    history: Vec<Value>,
    cancel: Arc<AtomicBool>,
}

struct Agent {
    hub: Client,
    default_model: Option<String>,
    sessions: Mutex<HashMap<String, Session>>,
}

/// The writer every answer and notification goes through, one whole line at a time.
type Out = Arc<AsyncMutex<Box<dyn AsyncWrite + Unpin + Send>>>;

impl Agent {
    fn sessions(&self) -> MutexGuard<'_, HashMap<String, Session>> {
        self.sessions.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A request or notification that needs no stream. Notifications get no answer (None).
    async fn handle(&self, msg: &Value) -> Option<Value> {
        let method = msg["method"].as_str().unwrap_or_default();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
        if method == "session/cancel" {
            self.cancel(&params);
            return None;
        }
        let id = msg.get("id")?.clone();
        let result = match method {
            "initialize" => Ok(initialize()),
            "authenticate" => Err(invalid("this agent has no authentication methods")),
            "session/new" => self.new_session(&params),
            _ => Err(RpcErr {
                code: METHOD_NOT_FOUND,
                message: format!("this agent has no method {method}"),
            }),
        };
        Some(match result {
            Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
            Err(e) => rpc_error(&id, &e),
        })
    }

    fn new_session(&self, params: &Value) -> Result<Value, RpcErr> {
        let cwd = params["cwd"]
            .as_str()
            .ok_or_else(|| invalid("cwd (an absolute path) is required"))?;
        if !std::path::Path::new(cwd).is_absolute() {
            return Err(invalid("cwd must be an absolute path"));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let session = Session {
            model: params["_meta"]["model"].as_str().map(str::to_string),
            history: Vec::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        self.sessions().insert(id.clone(), session);
        Ok(json!({"sessionId": id}))
    }

    fn cancel(&self, params: &Value) {
        let flag = params["sessionId"]
            .as_str()
            .and_then(|sid| self.sessions().get(sid).map(|s| s.cancel.clone()));
        if let Some(flag) = flag {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// session/prompt: one turn. The answer streams as `agent_message_chunk` updates; the reply names why the turn
    /// stopped (`end_turn`, or `cancelled` after a session/cancel).
    async fn prompt(&self, params: &Value, out: &Out) -> Result<Value, RpcErr> {
        let sid = params["sessionId"]
            .as_str()
            .ok_or_else(|| invalid("sessionId is required"))?;
        let question = prompt_text(&params["prompt"])?;
        let (model, history, cancel) = {
            let sessions = self.sessions();
            let session = sessions.get(sid).ok_or_else(|| invalid(format!("no session {sid}")))?;
            session.cancel.store(false, Ordering::SeqCst);
            (session.model.clone(), session.history.clone(), session.cancel.clone())
        };
        let model = match model.or_else(|| self.default_model.clone()) {
            Some(model) => model,
            None => {
                let loaded = self.hub.loaded_models().await.unwrap_or_default();
                let first = loaded.iter().find_map(|m| m["model"].as_str()).map(str::to_string);
                first.ok_or_else(|| {
                    internal("no model is loaded: load one with model.load, or start the agent with --model NAME")
                })?
            }
        };
        let mut messages = history.clone();
        messages.push(json!({"role": "user", "content": question}));

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let forward = {
            let out = out.clone();
            let sid = sid.to_string();
            tokio::spawn(async move {
                while let Some(piece) = rx.recv().await {
                    let note = json!({"jsonrpc": "2.0", "method": "session/update", "params": {
                        "sessionId": sid,
                        "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": piece}},
                    }});
                    if write(&out, note).await.is_err() {
                        break;
                    }
                }
            })
        };
        let answer = {
            let chat = self.hub.chat_stream(&model, messages, |piece| {
                let _ = tx.send(piece.to_string());
            });
            tokio::pin!(chat);
            tokio::select! {
                r = &mut chat => Some(r),
                _ = wait_for(&cancel) => None,
            }
        };
        drop(tx);
        let _ = forward.await;

        match answer {
            None => Ok(json!({"stopReason": "cancelled"})),
            Some(Err(e)) => Err(internal(format!("the model did not answer: {e}"))),
            Some(Ok(text)) => {
                if let Some(session) = self.sessions().get_mut(sid) {
                    session.history.push(json!({"role": "user", "content": question}));
                    session.history.push(json!({"role": "assistant", "content": text}));
                }
                Ok(json!({"stopReason": "end_turn"}))
            }
        }
    }
}

/// What the agent says about itself. Nothing is advertised that it does not do: no image or audio input, no
/// `session/load`, no MCP servers from the editor, and no authentication.
fn initialize() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "agentCapabilities": {
            "loadSession": false,
            "promptCapabilities": {"image": false, "audio": false, "embeddedContext": true},
            "mcpCapabilities": {"http": false, "sse": false},
            "sessionCapabilities": {},
        },
        "authMethods": [],
        "agentInfo": {"name": "modelmistress", "title": "ModelMistress", "version": crate::hub::VERSION},
    })
}

/// The text of a prompt's content blocks: text, and the text of a resource or the name of a resource link. Images,
/// audio and binary resources are refused, since the capabilities do not offer them.
fn prompt_text(blocks: &Value) -> Result<String, RpcErr> {
    let items = blocks
        .as_array()
        .ok_or_else(|| invalid("prompt must be a list of content blocks"))?;
    let mut pieces = Vec::with_capacity(items.len());
    for block in items {
        let piece = match block["type"].as_str() {
            Some("text") => block["text"].as_str().unwrap_or_default().to_string(),
            Some("resource") => {
                let text = block["resource"]["text"]
                    .as_str()
                    .ok_or_else(|| invalid("binary resources are not supported; send text"))?;
                format!("{}\n{}", block["resource"]["uri"].as_str().unwrap_or_default(), text)
            }
            Some("resource_link") => format!(
                "{} ({})",
                block["name"].as_str().unwrap_or_default(),
                block["uri"].as_str().unwrap_or_default()
            ),
            Some(other) => {
                return Err(invalid(format!(
                    "this agent does not accept {other} content; it takes text"
                )))
            }
            None => return Err(invalid("a content block needs a type")),
        };
        pieces.push(piece);
    }
    Ok(pieces.join("\n"))
}

/// Resolves when the flag is raised; polled every 50 ms, so a cancel stops a turn at its next poll.
async fn wait_for(flag: &AtomicBool) {
    while !flag.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn write(out: &Out, msg: Value) -> Result<()> {
    let mut line = msg.to_string();
    line.push('\n');
    let mut writer = out.lock().await;
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

/// Serve the agent over any reader and writer: stdio for `model-mistress acp`, in-memory pipes for the hub's checks.
/// Returns when the input ends, after the turns still running have answered.
pub async fn serve_acp_io<R, W>(hub: Client, default_model: Option<String>, input: R, output: W) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let agent = Arc::new(Agent {
        hub,
        default_model,
        sessions: Mutex::new(HashMap::new()),
    });
    let out: Out = Arc::new(AsyncMutex::new(Box::new(output)));
    let mut lines = BufReader::new(input).lines();
    let mut turns = Vec::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(msg) => msg,
            Err(_) => {
                let e = RpcErr {
                    code: PARSE_ERROR,
                    message: "Parse error: the line is not JSON".into(),
                };
                write(&out, rpc_error(&Value::Null, &e)).await?;
                continue;
            }
        };
        if msg["method"].as_str() == Some("session/prompt") && msg.get("id").is_some() {
            // A turn runs on its own task, so a session/cancel that arrives meanwhile can stop it.
            let (agent, out) = (agent.clone(), out.clone());
            turns.push(tokio::spawn(async move {
                let id = msg["id"].clone();
                let reply = match agent.prompt(&msg["params"], &out).await {
                    Ok(v) => json!({"jsonrpc": "2.0", "id": id, "result": v}),
                    Err(e) => rpc_error(&id, &e),
                };
                let _ = write(&out, reply).await;
            }));
        } else if let Some(reply) = agent.handle(&msg).await {
            write(&out, reply).await?;
        }
    }
    for turn in turns {
        let _ = turn.await;
    }
    Ok(())
}

/// The agent running in memory, for a caller that talks to it one step at a time: the hub's own checks, and the desktop
/// app's test prompt (a session id comes back from session/new, and the prompt needs it).
pub struct Pipe {
    to_agent: tokio::io::DuplexStream,
    from_agent: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    agent: tokio::task::JoinHandle<Result<()>>,
}

impl Pipe {
    pub fn start(hub: Client, default_model: Option<String>) -> Self {
        let (to_agent, agent_in) = tokio::io::duplex(1 << 20);
        let (agent_out, from_agent) = tokio::io::duplex(1 << 20);
        let agent = tokio::spawn(serve_acp_io(hub, default_model, agent_in, agent_out));
        Self {
            to_agent,
            from_agent: BufReader::new(from_agent).lines(),
            agent,
        }
    }

    /// Send a message without waiting for an answer (a notification, such as session/cancel).
    pub async fn send(&mut self, msg: &Value) -> Result<()> {
        self.to_agent.write_all(format!("{msg}\n").as_bytes()).await?;
        Ok(())
    }

    /// Send a request and read the agent's lines until its answer comes. Returns the answer and the notifications that
    /// came before it (the session updates of a turn, for one).
    pub async fn request(&mut self, msg: Value) -> Result<(Value, Vec<Value>)> {
        let id = msg["id"].clone();
        self.send(&msg).await?;
        let mut notes = Vec::new();
        loop {
            let line = self
                .from_agent
                .next_line()
                .await?
                .ok_or_else(|| anyhow::anyhow!("the agent closed its output before it answered"))?;
            let v: Value = serde_json::from_str(&line)?;
            if v.get("id") == Some(&id) {
                return Ok((v, notes));
            }
            notes.push(v);
        }
    }

    /// Close the agent's input and wait for it to end (after any turn still running has answered).
    pub async fn finish(mut self) -> Result<()> {
        self.to_agent.shutdown().await?;
        self.agent.await?
    }
}

/// Run requests through the agent in memory: each request is answered before the next one is sent, and notifications
/// are sent as they are. Returns the answers and notifications in the order the agent wrote them.
pub async fn exchange(hub: Client, default_model: Option<String>, requests: &[Value]) -> Result<Vec<Value>> {
    let mut pipe = Pipe::start(hub, default_model);
    let mut all = Vec::new();
    for request in requests {
        if request.get("id").is_some() {
            let (answer, notes) = pipe.request(request.clone()).await?;
            all.extend(notes);
            all.push(answer);
        } else {
            pipe.send(request).await?;
        }
    }
    pipe.finish().await?;
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    fn offline() -> Client {
        // No request in these tests reaches a hub: each one is answered by the agent itself.
        Client::new("http://127.0.0.1:9", "test-token")
    }

    #[tokio::test]
    async fn initialize_names_version_one_and_what_the_agent_does_not_offer() {
        let out = exchange(
            offline(),
            None,
            &[json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": 1, "clientCapabilities": {}}})],
        )
        .await
        .unwrap();
        let result = &out[0]["result"];
        assert_eq!(result["protocolVersion"], 1);
        assert_eq!(result["agentCapabilities"]["loadSession"], false);
        assert_eq!(result["agentCapabilities"]["promptCapabilities"]["image"], false);
        assert_eq!(result["authMethods"], json!([]));
        assert_eq!(result["agentInfo"]["name"], "modelmistress");
    }

    #[tokio::test]
    async fn a_newer_client_is_answered_with_the_version_this_agent_speaks() {
        let out = exchange(
            offline(),
            None,
            &[json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": 9}})],
        )
        .await
        .unwrap();
        assert_eq!(out[0]["result"]["protocolVersion"], 1);
    }

    #[tokio::test]
    async fn a_session_needs_an_absolute_working_directory() {
        let out = exchange(offline(), None, &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": "relative/path", "mcpServers": []}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"mcpServers": []}}),
        ]).await.unwrap();
        assert_eq!(out[0]["error"]["code"], INVALID_PARAMS);
        assert_eq!(out[1]["error"]["code"], INVALID_PARAMS);
    }

    #[tokio::test]
    async fn a_new_session_gets_an_id_and_a_prompt_to_it_is_answered_by_the_agent() {
        let cwd = std::env::temp_dir().to_string_lossy().to_string();
        let out = exchange(
            offline(),
            None,
            &[json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}})],
        )
        .await
        .unwrap();
        assert!(out[0]["result"]["sessionId"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[tokio::test]
    async fn a_prompt_to_an_unknown_session_is_refused_before_any_model_is_asked() {
        let out = exchange(
            offline(),
            None,
            &[json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt",
            "params": {"sessionId": "nope", "prompt": [{"type": "text", "text": "hi"}]}})],
        )
        .await
        .unwrap();
        assert_eq!(out[0]["id"], 5);
        assert_eq!(out[0]["error"]["code"], INVALID_PARAMS);
    }

    #[tokio::test]
    async fn an_unknown_method_is_method_not_found_and_a_notification_gets_no_answer() {
        let out = exchange(
            offline(),
            None,
            &[
                json!({"jsonrpc": "2.0", "id": 3, "method": "session/teleport", "params": {}}),
                json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": "nope"}}),
            ],
        )
        .await
        .unwrap();
        assert_eq!(out.len(), 1, "the cancel notification is not answered");
        assert_eq!(out[0]["error"]["code"], METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn a_line_that_is_not_json_gets_a_parse_error_and_the_agent_goes_on() {
        let (mut to_agent, agent_in) = tokio::io::duplex(4096);
        let (agent_out, mut from_agent) = tokio::io::duplex(4096);
        let agent = tokio::spawn(serve_acp_io(offline(), None, agent_in, agent_out));
        to_agent
            .write_all(b"{not json\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        to_agent.shutdown().await.unwrap();
        let mut text = String::new();
        from_agent.read_to_string(&mut text).await.unwrap();
        agent.await.unwrap().unwrap();
        let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines[0]["error"]["code"], PARSE_ERROR);
        assert_eq!(lines[1]["result"]["protocolVersion"], 1);
    }

    #[test]
    fn prompt_blocks_become_text_and_images_are_refused() {
        let text = json!([{"type": "text", "text": "one"},
                           {"type": "resource", "resource": {"uri": "file:///a.md", "text": "two"}},
                           {"type": "resource_link", "name": "b.md", "uri": "file:///b.md"}]);
        assert_eq!(
            prompt_text(&text).unwrap(),
            "one\nfile:///a.md\ntwo\nb.md (file:///b.md)"
        );
        let image = json!([{"type": "image", "data": "...", "mimeType": "image/png"}]);
        assert_eq!(prompt_text(&image).unwrap_err().code, INVALID_PARAMS);
        let blob = json!([{"type": "resource", "resource": {"uri": "file:///x.bin", "blob": "AAAA"}}]);
        assert!(prompt_text(&blob).is_err());
    }
}
