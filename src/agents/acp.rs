//! The client side of the Agent Client Protocol (version 1) over a child process's stdio: JSON-RPC 2.0, one message per
//! line. `Conn` sends requests and notifications, and answers the requests the agent makes of us. The protocol is the
//! one `src/acp.rs` serves to editors; here ModelMistress is the editor.
//!
//! The reader loop lives in `run.rs`, which knows what to do with `session/update` and `session/request_permission`.
//! This file only moves messages and matches answers to questions.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::{oneshot, Mutex as AsyncMutex};

pub const PROTOCOL_VERSION: u64 = 1;
/// JSON-RPC's "method not found".
pub const METHOD_NOT_FOUND: i64 = -32601;

/// The answer to one request: the result, or the error's message.
pub type Reply = Result<Value, String>;

/// One line read from the agent, parsed. Notifications carry no id, requests carry a method and an id, responses carry
/// an id and a result or an error.
#[derive(Debug, PartialEq)]
pub enum Incoming {
    Response {
        id: u64,
        reply: Reply,
    },
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// Not a JSON-RPC message (a log line on stdout, say). Kept as text.
    Text(String),
}

pub fn parse_line(line: &str) -> Incoming {
    let Ok(msg) = serde_json::from_str::<Value>(line) else {
        return Incoming::Text(line.to_string());
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match (msg.get("method").and_then(Value::as_str), msg.get("id")) {
        (Some(method), Some(id)) => Incoming::Request {
            id: id.clone(),
            method: method.to_string(),
            params,
        },
        (Some(method), None) => Incoming::Notification {
            method: method.to_string(),
            params,
        },
        (None, Some(id)) => match id.as_u64() {
            Some(id) => {
                let reply = match msg.get("error") {
                    Some(e) => Err(e["message"].as_str().unwrap_or("error").to_string()),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                Incoming::Response { id, reply }
            }
            None => Incoming::Text(line.to_string()),
        },
        (None, None) => Incoming::Text(line.to_string()),
    }
}

/// The outcome of a permission request: one of the offered options, or cancelled.
pub fn outcome(option: Option<&str>) -> Value {
    match option {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

/// Which way a permission request should go, when the owner's policy answers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    Allow,
    Deny,
}

/// The option that gives `want`. Allowing prefers "once" over "always", and refusing prefers "reject once" over
/// "reject always", so the choice made for a single call is never a standing one when a one-off option exists.
pub fn choose(options: &[Value], want: Want) -> Option<String> {
    let kinds: &[&str] = match want {
        Want::Allow => &["allow_once", "allow_always"],
        Want::Deny => &["reject_once", "reject_always"],
    };
    let prefix = match want {
        Want::Allow => "allow",
        Want::Deny => "reject",
    };
    for k in kinds {
        if let Some(o) = options.iter().find(|o| o["kind"].as_str() == Some(k)) {
            return o["optionId"].as_str().map(str::to_string);
        }
    }
    options
        .iter()
        .find(|o| o["kind"].as_str().is_some_and(|k| k.starts_with(prefix)))
        .and_then(|o| o["optionId"].as_str())
        .map(str::to_string)
}

/// The requests waiting for an answer, and the way to send.
pub struct Conn {
    stdin: AsyncMutex<Option<tokio::process::ChildStdin>>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Reply>>>,
    next: AtomicU64,
}

impl Conn {
    pub fn new(stdin: tokio::process::ChildStdin) -> Self {
        Self {
            stdin: AsyncMutex::new(Some(stdin)),
            pending: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
        }
    }

    async fn write(&self, msg: &Value) -> Result<(), String> {
        let mut line = serde_json::to_string(msg).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut guard = self.stdin.lock().await;
        let w = guard.as_mut().ok_or("the agent's input is closed")?;
        w.write_all(line.as_bytes()).await.map_err(|e| e.to_string())?;
        w.flush().await.map_err(|e| e.to_string())
    }

    /// Sends a request and returns the receiver for its answer. The request is written before this returns.
    pub async fn start(&self, method: &str, params: Value) -> Result<oneshot::Receiver<Reply>, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().insert(id, tx);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(e) = self.write(&msg).await {
            self.pending.lock().remove(&id);
            return Err(format!("{method}: {e}"));
        }
        Ok(rx)
    }

    /// Sends a request and waits for its answer, at most `limit` when one is given.
    pub async fn request(&self, method: &str, params: Value, limit: Option<Duration>) -> Reply {
        let rx = self.start(method, params).await?;
        let answer = match limit {
            Some(t) => match tokio::time::timeout(t, rx).await {
                Ok(r) => r,
                Err(_) => return Err(format!("{method} did not answer within {} s", t.as_secs())),
            },
            None => rx.await,
        };
        answer.unwrap_or_else(|_| Err(format!("{method}: the agent went away before it answered")))
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await
    }

    /// Answers a request the agent made of us.
    pub async fn reply(&self, id: &Value, result: Value) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "result": result})).await
    }

    pub async fn reply_error(&self, id: &Value, code: i64, message: &str) -> Result<(), String> {
        self.write(&json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
            .await
    }

    /// Hands an answer to the request waiting for it. An id nobody waits for is ignored.
    pub fn resolve(&self, id: u64, reply: Reply) {
        if let Some(tx) = self.pending.lock().remove(&id) {
            let _ = tx.send(reply);
        }
    }

    /// The agent's output has ended: every request still waiting fails with `why`.
    pub fn fail_all(&self, why: &str) {
        let waiting: Vec<_> = self.pending.lock().drain().collect();
        for (_, tx) in waiting {
            let _ = tx.send(Err(why.to_string()));
        }
    }

    /// Closes the agent's input, so an agent that reads to the end of it exits.
    pub async fn close(&self) {
        self.stdin.lock().await.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_kind_of_line_is_recognised() {
        assert_eq!(
            parse_line(r#"{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}"#),
            Incoming::Response {
                id: 3,
                reply: Ok(json!({"stopReason": "end_turn"}))
            }
        );
        assert_eq!(
            parse_line(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-1,"message":"no"}}"#),
            Incoming::Response {
                id: 4,
                reply: Err("no".into())
            }
        );
        match parse_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s"}}"#) {
            Incoming::Notification { method, params } => {
                assert_eq!(method, "session/update");
                assert_eq!(params["sessionId"], "s");
            }
            other => panic!("{other:?}"),
        }
        match parse_line(r#"{"jsonrpc":"2.0","id":"x9","method":"session/request_permission","params":{}}"#) {
            Incoming::Request { id, method, .. } => {
                assert_eq!(id, json!("x9"));
                assert_eq!(method, "session/request_permission");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_line("loading model..."),
            Incoming::Text("loading model...".into())
        );
    }

    #[test]
    fn outcomes_have_the_wire_shape() {
        assert_eq!(
            outcome(Some("allow")),
            json!({"outcome": {"outcome": "selected", "optionId": "allow"}})
        );
        assert_eq!(outcome(None), json!({"outcome": {"outcome": "cancelled"}}));
    }

    #[test]
    fn a_once_option_is_preferred_and_a_refusal_never_allows() {
        let options = vec![
            json!({"optionId": "always", "name": "Always", "kind": "allow_always"}),
            json!({"optionId": "once", "name": "Once", "kind": "allow_once"}),
            json!({"optionId": "no", "name": "No", "kind": "reject_once"}),
        ];
        assert_eq!(choose(&options, Want::Allow).as_deref(), Some("once"));
        assert_eq!(choose(&options, Want::Deny).as_deref(), Some("no"));
        let only_always = vec![json!({"optionId": "always", "kind": "allow_always"})];
        assert_eq!(choose(&only_always, Want::Allow).as_deref(), Some("always"));
        assert_eq!(choose(&only_always, Want::Deny), None);
        assert_eq!(choose(&[], Want::Allow), None);
    }
}
