//! The Agent2Agent protocol (A2A 1.0, JSON-RPC binding) for the hub.
//!
//! The agent card is served at `/.well-known/agent-card.json` (no token: it names the endpoint and the scheme, nothing
//! secret). The operations are at `POST /a2a`, with the hub's token. A task is one chat turn with a loaded local model;
//! the messages that share a `contextId` are the conversation so far. Tasks are kept in memory, the most recent 200: a
//! restart forgets them, which the protocol allows. Answers arrive whole: the chat is not streamed inside a task, so
//! `SendStreamingMessage` sends its events once the answer is ready.

use crate::engine::Fail;
use crate::hub::{call_boxed, Hub, VERSION};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::stream::{self, Stream};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Duration;

/// The A2A version this agent speaks. A request that names another version in `A2A-Version` is refused.
pub const PROTOCOL_VERSION: &str = "1.0";
pub const CARD_PATH: &str = "/.well-known/agent-card.json";
pub const ENDPOINT_PATH: &str = "/a2a";
/// The tasks kept in memory; the oldest go first.
const KEEP: usize = 200;

const TASK_NOT_FOUND: i64 = -32001;
const TASK_NOT_CANCELABLE: i64 = -32002;
const PUSH_NOT_SUPPORTED: i64 = -32003;
const UNSUPPORTED_OPERATION: i64 = -32004;
const CONTENT_TYPE_NOT_SUPPORTED: i64 = -32005;
const EXTENDED_CARD_NOT_CONFIGURED: i64 = -32007;
const VERSION_NOT_SUPPORTED: i64 = -32009;
const PARSE_ERROR: i64 = -32700;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// A JSON-RPC error: its code, the A2A reason (the `ErrorInfo` detail) and the message.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcErr {
    pub code: i64,
    pub reason: &'static str,
    pub message: String,
}

fn err(code: i64, reason: &'static str, message: impl Into<String>) -> RpcErr {
    RpcErr {
        code,
        reason,
        message: message.into(),
    }
}

fn invalid(message: impl Into<String>) -> RpcErr {
    err(INVALID_PARAMS, "INVALID_PARAMS", message)
}

fn task_not_found(id: &str) -> RpcErr {
    err(TASK_NOT_FOUND, "TASK_NOT_FOUND", format!("no task {id}"))
}

/// The JSON-RPC error object: the code and message, and the A2A reason in `data` as the spec's `ErrorInfo`.
fn rpc_error(id: &Value, e: &RpcErr) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {
        "code": e.code,
        "message": e.message,
        "data": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": e.reason, "domain": "a2a-protocol.org"}],
    }})
}

// ---------------------------------------------------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    order: VecDeque<String>,
    tasks: HashMap<String, Value>,
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

fn put(task: Value) {
    let id = task["id"].as_str().unwrap_or_default().to_string();
    let mut s = store().lock();
    if s.tasks.insert(id.clone(), task).is_none() {
        s.order.push_back(id);
    }
    while s.order.len() > KEEP {
        if let Some(old) = s.order.pop_front() {
            s.tasks.remove(&old);
        }
    }
}

fn get(id: &str) -> Option<Value> {
    store().lock().tasks.get(id).cloned()
}

/// Change a stored task and return it as it now is.
fn update(id: &str, change: impl FnOnce(&mut Value)) -> Option<Value> {
    let mut s = store().lock();
    let task = s.tasks.get_mut(id)?;
    change(task);
    Some(task.clone())
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn is_terminal(task: &Value) -> bool {
    matches!(
        task["status"]["state"].as_str(),
        Some("TASK_STATE_COMPLETED" | "TASK_STATE_FAILED" | "TASK_STATE_CANCELED" | "TASK_STATE_REJECTED")
    )
}

/// Set the task's state. A message, when given, is the agent's words about the state (a failure's reason, for one).
fn set_state(task: &mut Value, state: &str, message: Option<&str>) {
    let mut status = json!({"state": state, "timestamp": now()});
    if let Some(text) = message {
        status["message"] = json!({
            "messageId": uuid::Uuid::new_v4().to_string(),
            "role": "ROLE_AGENT",
            "parts": [{"text": text}],
            "taskId": task["id"],
            "contextId": task["contextId"],
        });
    }
    task["status"] = status;
}

/// The text of a message's parts. Text and data parts are read; a file (raw or url) is refused, since this agent
/// reads text only.
fn message_text(message: &Value) -> Result<String, RpcErr> {
    let parts = message["parts"]
        .as_array()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("message.parts must list at least one part"))?;
    let mut texts = Vec::with_capacity(parts.len());
    for part in parts {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            texts.push(text.to_string());
        } else if let Some(data) = part.get("data") {
            texts.push(data.to_string());
        } else if part.get("raw").is_some() || part.get("url").is_some() {
            return Err(err(
                CONTENT_TYPE_NOT_SUPPORTED,
                "CONTENT_TYPE_NOT_SUPPORTED",
                "this agent reads text and data parts, not files",
            ));
        } else {
            return Err(invalid("a part needs one of text, data, raw or url"));
        }
    }
    Ok(texts.join("\n"))
}

/// The conversation so far in one context: each finished task's question and answer, the latest 20 turns.
fn context_messages(context: &str) -> Vec<Value> {
    let s = store().lock();
    let mut turns = Vec::new();
    for id in s.order.iter() {
        let Some(task) = s.tasks.get(id) else { continue };
        if task["contextId"].as_str() != Some(context)
            || task["status"]["state"].as_str() != Some("TASK_STATE_COMPLETED")
        {
            continue;
        }
        let question = task["history"][0]["parts"][0]["text"].as_str().unwrap_or_default();
        let answer = task["artifacts"][0]["parts"][0]["text"].as_str().unwrap_or_default();
        turns.push(json!({"role": "user", "content": question}));
        turns.push(json!({"role": "assistant", "content": answer}));
    }
    let skip = turns.len().saturating_sub(40);
    turns.split_off(skip)
}

/// The first loaded model, which answers a message that names none.
async fn loaded_model(hub: &Hub) -> Option<String> {
    let no_args = json!({});
    let loaded = call_boxed(hub, "model.loaded", &no_args).await.ok()?;
    loaded
        .as_array()?
        .iter()
        .find_map(|m| m["model"].as_str())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------------------------------------------------

/// One chat turn: the model's whole answer becomes the task's artifact. A cancelled task keeps its state.
async fn run_turn(hub: &Hub, id: &str, model: &str, messages: Vec<Value>) {
    let args = json!({"model": model, "messages": messages});
    let reply = call_boxed(hub, "chat.complete", &args).await;
    let artifact_id = uuid::Uuid::new_v4().to_string();
    match reply {
        Ok(v) => {
            let text = v["text"].as_str().unwrap_or_default().to_string();
            update(id, |t| {
                if t["status"]["state"].as_str() == Some("TASK_STATE_CANCELED") {
                    return;
                }
                t["artifacts"] = json!([{"artifactId": artifact_id, "name": "answer", "parts": [{"text": text}]}]);
                set_state(t, "TASK_STATE_COMPLETED", None);
            });
        }
        Err(e) => {
            let failure: Fail = e.into();
            let reason = format!("{}: {}", failure.code, failure.message);
            update(id, |t| {
                if t["status"]["state"].as_str() == Some("TASK_STATE_CANCELED") {
                    return;
                }
                set_state(t, "TASK_STATE_FAILED", Some(&reason));
            });
        }
    }
}

/// What a SendMessage asks for, read from its params.
struct Outgoing {
    message: Value,
    text: String,
    context: String,
    model: Option<String>,
    return_immediately: bool,
}

fn parse_send(params: &Value) -> Result<Outgoing, RpcErr> {
    let message = params
        .get("message")
        .filter(|m| m.is_object())
        .ok_or_else(|| invalid("params.message is required"))?;
    if message["role"].as_str() != Some("ROLE_USER") {
        return Err(invalid("message.role must be ROLE_USER"));
    }
    let text = message_text(message)?;
    let context = message["contextId"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    Ok(Outgoing {
        message: message.clone(),
        text,
        context,
        model: params["metadata"]["model"].as_str().map(str::to_string),
        return_immediately: params["configuration"]["returnImmediately"].as_bool().unwrap_or(false),
    })
}

/// SendMessage: a new task for the message, answered by the model. Returns the task (its state is final unless
/// `returnImmediately` was asked, then the answer arrives later, and GetTask shows it).
async fn send(hub: &Hub, params: &Value) -> Result<Value, RpcErr> {
    let o = parse_send(params)?;
    let id = uuid::Uuid::new_v4().to_string();
    let mut user = o.message.clone();
    user["taskId"] = json!(id);
    user["contextId"] = json!(o.context);
    let mut task = json!({
        "id": id, "contextId": o.context,
        "status": {"state": "TASK_STATE_SUBMITTED", "timestamp": now()},
        "artifacts": [], "history": [user],
    });
    let model = match o.model.clone() {
        Some(model) => Some(model),
        None => loaded_model(hub).await,
    };
    let Some(model) = model else {
        set_state(
            &mut task,
            "TASK_STATE_FAILED",
            Some("No model is loaded. Load one (model.load), then send the message again."),
        );
        put(task.clone());
        return Ok(task);
    };
    task["metadata"] = json!({"model": model});
    let mut messages = context_messages(&o.context);
    messages.push(json!({"role": "user", "content": o.text}));
    set_state(&mut task, "TASK_STATE_WORKING", None);
    put(task.clone());
    if o.return_immediately {
        let hub = hub.clone();
        let turn_id = id.clone();
        tokio::spawn(async move { run_turn(&hub, &turn_id, &model, messages).await });
        return Ok(task);
    }
    run_turn(hub, &id, &model, messages).await;
    Ok(get(&id).unwrap_or(task))
}

fn required_id(params: &Value) -> Result<&str, RpcErr> {
    params["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("params.id (the task id) is required"))
}

/// GetTask: the task, with its history cut to `historyLength` messages when asked.
fn get_task(params: &Value) -> Result<Value, RpcErr> {
    let id = required_id(params)?;
    let mut task = get(id).ok_or_else(|| task_not_found(id))?;
    if let Some(n) = params["historyLength"].as_u64() {
        let mut history = task["history"].as_array().cloned().unwrap_or_default();
        let skip = history.len().saturating_sub(n as usize);
        task["history"] = Value::Array(history.split_off(skip));
    }
    Ok(task)
}

/// ListTasks: the newest first, filtered by context and state, one page of `pageSize` (no paging tokens: the list is
/// capped by the store).
fn list_tasks(params: &Value) -> Value {
    let context = params["contextId"].as_str();
    let state = params["status"].as_str();
    let page = params["pageSize"].as_u64().unwrap_or(50).clamp(1, 100) as usize;
    let s = store().lock();
    let mut tasks: Vec<Value> = s
        .order
        .iter()
        .rev()
        .filter_map(|id| s.tasks.get(id))
        .filter(|t| context.is_none_or(|c| t["contextId"].as_str() == Some(c)))
        .filter(|t| state.is_none_or(|st| t["status"]["state"].as_str() == Some(st)))
        .cloned()
        .collect();
    let total = tasks.len();
    tasks.truncate(page);
    json!({"tasks": tasks, "nextPageToken": "", "pageSize": page, "totalSize": total})
}

/// CancelTask: a task that is still working becomes canceled; a finished one cannot be canceled.
fn cancel_task(params: &Value) -> Result<Value, RpcErr> {
    let id = required_id(params)?;
    let task = get(id).ok_or_else(|| task_not_found(id))?;
    if is_terminal(&task) {
        return Err(err(
            TASK_NOT_CANCELABLE,
            "TASK_NOT_CANCELABLE",
            format!("task {id} has already finished"),
        ));
    }
    Ok(update(id, |t| set_state(t, "TASK_STATE_CANCELED", None)).unwrap_or(task))
}

/// The operations that need no model. Anything else goes through `dispatch`.
fn local(method: &str, params: &Value) -> Option<Result<Value, RpcErr>> {
    Some(match method {
        "GetTask" => get_task(params),
        "ListTasks" => Ok(list_tasks(params)),
        "CancelTask" => cancel_task(params),
        "CreateTaskPushNotificationConfig"
        | "GetTaskPushNotificationConfig"
        | "ListTaskPushNotificationConfigs"
        | "DeleteTaskPushNotificationConfig" => Err(err(
            PUSH_NOT_SUPPORTED,
            "PUSH_NOTIFICATION_NOT_SUPPORTED",
            "this agent does not send push notifications; poll GetTask or subscribe",
        )),
        "GetExtendedAgentCard" => Err(err(
            EXTENDED_CARD_NOT_CONFIGURED,
            "EXTENDED_AGENT_CARD_NOT_CONFIGURED",
            "this agent has no extended card; the public card is at /.well-known/agent-card.json",
        )),
        _ => return None,
    })
}

/// What a request answers with: one JSON-RPC response, a list of stream events, or a subscription to a task.
pub enum Reply {
    Json(Value),
    Events(Vec<Value>),
    Subscribe { task: String, rpc_id: Value },
}

/// Run one JSON-RPC request. Errors are answers too (HTTP 200 with an `error` member, as the JSON-RPC binding has it).
pub async fn dispatch(hub: &Hub, req: &Value) -> Reply {
    let rid = req.get("id").cloned().unwrap_or(Value::Null);
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    let method = req["method"].as_str().unwrap_or_default();
    let result = match method {
        "SendMessage" => send(hub, &params).await.map(|task| json!({"task": task})),
        "SendStreamingMessage" => {
            return match send(hub, &params).await {
                Ok(task) => Reply::Events(stream_events(&task, &rid)),
                Err(e) => Reply::Json(rpc_error(&rid, &e)),
            }
        }
        "SubscribeToTask" => {
            return match required_id(&params).and_then(|id| get(id).ok_or_else(|| task_not_found(id))) {
                Ok(task) if is_terminal(&task) => Reply::Json(rpc_error(
                    &rid,
                    &err(
                        UNSUPPORTED_OPERATION,
                        "UNSUPPORTED_OPERATION",
                        "the task has finished; read it with GetTask",
                    ),
                )),
                Ok(task) => Reply::Subscribe {
                    task: task["id"].as_str().unwrap_or_default().to_string(),
                    rpc_id: rid,
                },
                Err(e) => Reply::Json(rpc_error(&rid, &e)),
            }
        }
        _ => match local(method, &params) {
            Some(result) => result,
            None => Err(err(METHOD_NOT_FOUND, "METHOD_NOT_FOUND", format!("no method {method}"))),
        },
    };
    Reply::Json(match result {
        Ok(v) => json!({"jsonrpc": "2.0", "id": rid, "result": v}),
        Err(e) => rpc_error(&rid, &e),
    })
}

/// The events of a finished (or submitted) task, as SendStreamingMessage sends them: the working status, the answer,
/// and the final status.
fn stream_events(task: &Value, rid: &Value) -> Vec<Value> {
    let (id, context) = (&task["id"], &task["contextId"]);
    let mut events = vec![json!({"statusUpdate": {"taskId": id, "contextId": context,
        "status": {"state": "TASK_STATE_WORKING", "timestamp": now()}}})];
    if let Some(artifact) = task["artifacts"].as_array().and_then(|a| a.first()) {
        events.push(
            json!({"artifactUpdate": {"taskId": id, "contextId": context, "artifact": artifact, "lastChunk": true}}),
        );
    }
    events.push(json!({"statusUpdate": {"taskId": id, "contextId": context, "status": task["status"]}}));
    events
        .into_iter()
        .map(|e| json!({"jsonrpc": "2.0", "id": rid, "result": e}))
        .collect()
}

/// The stream of a task's status changes, from now until it finishes (polled twice a second, at most 15 minutes).
fn subscription(task: String, rpc_id: Value) -> impl Stream<Item = Result<Event, Infallible>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(15 * 60);
    stream::unfold(
        (task, None::<String>, rpc_id, false),
        move |(task, last, rpc_id, done)| async move {
            if done || std::time::Instant::now() > deadline {
                return None;
            }
            let mut last = last;
            loop {
                let current = get(&task)?;
                let state = current["status"]["state"].as_str().unwrap_or_default().to_string();
                let finished = is_terminal(&current);
                if last.as_deref() != Some(state.as_str()) || finished {
                    let event = json!({"jsonrpc": "2.0", "id": rpc_id, "result": {"statusUpdate": {
                    "taskId": current["id"], "contextId": current["contextId"], "status": current["status"]}}});
                    let next = (task, Some(state), rpc_id, finished);
                    return Some((Ok(Event::default().data(event.to_string())), next));
                }
                last = Some(state);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        },
    )
}

/// The answer to one request as a plain JSON value, for the hub's own checks (a stream's first event, for one).
pub async fn respond(hub: &Hub, req: &Value) -> Value {
    match dispatch(hub, req).await {
        Reply::Json(v) => v,
        Reply::Events(mut events) => events.drain(..1).next().unwrap_or(Value::Null),
        Reply::Subscribe { rpc_id, .. } => json!({"jsonrpc": "2.0", "id": rpc_id, "result": null}),
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------------------------------------------------

/// The address a client used to reach the hub (its Host header), for the card's endpoint URL.
pub fn base_url(headers: &HeaderMap) -> String {
    match headers
        .get("host")
        .and_then(|h| h.to_str().ok())
        .filter(|h| !h.is_empty())
    {
        Some(host) => format!("http://{host}"),
        None => "http://127.0.0.1".to_string(),
    }
}

/// The agent card. Its endpoint is the one given base address plus `/a2a`.
pub fn card(base: &str) -> Value {
    json!({
        "name": "ModelMistress",
        "description": "Chats with the local models of a ModelMistress hub. Each message is one turn with a loaded model; \
                        messages in one context share their history.",
        "supportedInterfaces": [{
            "url": format!("{base}{ENDPOINT_PATH}"),
            "protocolBinding": "JSONRPC",
            "protocolVersion": PROTOCOL_VERSION,
        }],
        "version": VERSION,
        "capabilities": {"streaming": true, "pushNotifications": false, "extendedAgentCard": false},
        "defaultInputModes": ["text/plain", "application/json"],
        "defaultOutputModes": ["text/plain"],
        "skills": [{
            "id": "chat",
            "name": "Chat with a local model",
            "description": "Answers a question or follows an instruction with one of the models loaded on this machine.",
            "tags": ["chat", "llm", "local"],
            "examples": ["Summarise this paragraph in one sentence: ..."],
        }],
        "securitySchemes": {"bearer": {"httpAuthSecurityScheme": {
            "scheme": "Bearer",
            "description": "The hub's token (the token in control.json).",
        }}},
        "securityRequirements": [{"schemes": {"bearer": {"list": []}}}],
    })
}

/// GET /.well-known/agent-card.json (public).
pub async fn card_route(headers: HeaderMap) -> Json<Value> {
    Json(card(&base_url(&headers)))
}

/// POST /a2a (the hub's token). A request for another A2A version is refused; an absent header means this version.
pub async fn endpoint(State(hub): State<Hub>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(asked) = headers
        .get("a2a-version")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
    {
        if asked != PROTOCOL_VERSION {
            let e = err(
                VERSION_NOT_SUPPORTED,
                "VERSION_NOT_SUPPORTED",
                format!("this agent speaks A2A {PROTOCOL_VERSION}, not {asked}"),
            );
            return Json(rpc_error(&Value::Null, &e)).into_response();
        }
    }
    let req: Value = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(_) => {
            let e = err(PARSE_ERROR, "JSON_PARSE_ERROR", "the body is not JSON");
            return Json(rpc_error(&Value::Null, &e)).into_response();
        }
    };
    match dispatch(&hub, &req).await {
        Reply::Json(v) => Json(v).into_response(),
        Reply::Events(events) => {
            let items = events
                .into_iter()
                .map(|e| Ok::<_, Infallible>(Event::default().data(e.to_string())));
            Sse::new(stream::iter(items)).into_response()
        }
        Reply::Subscribe { task, rpc_id } => Sse::new(subscription(task, rpc_id)).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_names_the_endpoint_the_version_and_the_scheme() {
        let c = card("http://127.0.0.1:8000");
        assert_eq!(c["supportedInterfaces"][0]["url"], "http://127.0.0.1:8000/a2a");
        assert_eq!(c["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
        assert_eq!(c["supportedInterfaces"][0]["protocolVersion"], "1.0");
        assert_eq!(c["capabilities"]["streaming"], true);
        assert_eq!(c["capabilities"]["pushNotifications"], false);
        assert!(c["securitySchemes"]["bearer"]["httpAuthSecurityScheme"].is_object());
        for field in [
            "name",
            "description",
            "version",
            "defaultInputModes",
            "defaultOutputModes",
            "skills",
        ] {
            assert!(c.get(field).is_some(), "the card lacks {field}");
        }
    }

    #[test]
    fn text_and_data_parts_are_read_and_files_are_refused() {
        let text = json!({"parts": [{"text": "hello"}, {"data": {"n": 2}}]});
        assert_eq!(message_text(&text).unwrap(), "hello\n{\"n\":2}");
        let file = json!({"parts": [{"url": "https://example.test/a.png", "mediaType": "image/png"}]});
        assert_eq!(message_text(&file).unwrap_err().code, CONTENT_TYPE_NOT_SUPPORTED);
        let empty = json!({"parts": []});
        assert_eq!(message_text(&empty).unwrap_err().code, INVALID_PARAMS);
    }

    #[test]
    fn a_task_that_is_not_there_is_task_not_found() {
        let r = local("GetTask", &json!({"id": "no-such-task"})).unwrap();
        assert_eq!(r.unwrap_err().code, TASK_NOT_FOUND);
        let c = local("CancelTask", &json!({"id": "no-such-task"})).unwrap();
        assert_eq!(c.unwrap_err().code, TASK_NOT_FOUND);
    }

    #[test]
    fn push_notifications_and_the_extended_card_are_refused_by_name() {
        let push = local("CreateTaskPushNotificationConfig", &json!({}))
            .unwrap()
            .unwrap_err();
        assert_eq!(push.code, PUSH_NOT_SUPPORTED);
        let extended = local("GetExtendedAgentCard", &json!({})).unwrap().unwrap_err();
        assert_eq!(extended.code, EXTENDED_CARD_NOT_CONFIGURED);
    }

    #[test]
    fn a_task_lists_by_state_and_context_newest_first() {
        let mk = |id: &str, ctx: &str, state: &str| json!({"id": id, "contextId": ctx, "status": {"state": state}, "artifacts": [], "history": []});
        put(mk("list-a", "list-ctx", "TASK_STATE_COMPLETED"));
        put(mk("list-b", "list-ctx", "TASK_STATE_FAILED"));
        let done = list_tasks(&json!({"contextId": "list-ctx", "status": "TASK_STATE_COMPLETED"}));
        let ids: Vec<&str> = done["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["list-a"]);
        let all = list_tasks(&json!({"contextId": "list-ctx"}));
        assert_eq!(all["totalSize"], 2);
        assert_eq!(all["tasks"][0]["id"], "list-b", "the newest task comes first");
    }

    #[test]
    fn a_finished_task_cannot_be_canceled_and_a_working_one_can() {
        put(
            json!({"id": "cancel-done", "contextId": "c", "status": {"state": "TASK_STATE_COMPLETED"},
                   "artifacts": [], "history": []}),
        );
        assert_eq!(
            cancel_task(&json!({"id": "cancel-done"})).unwrap_err().code,
            TASK_NOT_CANCELABLE
        );
        put(
            json!({"id": "cancel-work", "contextId": "c", "status": {"state": "TASK_STATE_WORKING"},
                   "artifacts": [], "history": []}),
        );
        let canceled = cancel_task(&json!({"id": "cancel-work"})).unwrap();
        assert_eq!(canceled["status"]["state"], "TASK_STATE_CANCELED");
    }

    #[test]
    fn history_length_keeps_the_latest_messages() {
        put(
            json!({"id": "hist", "contextId": "h", "status": {"state": "TASK_STATE_COMPLETED"}, "artifacts": [],
                   "history": [{"messageId": "1"}, {"messageId": "2"}, {"messageId": "3"}]}),
        );
        let t = get_task(&json!({"id": "hist", "historyLength": 1})).unwrap();
        assert_eq!(t["history"].as_array().unwrap().len(), 1);
        assert_eq!(t["history"][0]["messageId"], "3");
    }

    #[test]
    fn the_stream_of_a_task_ends_with_its_final_status() {
        let task = json!({"id": "s", "contextId": "c", "status": {"state": "TASK_STATE_COMPLETED"},
                          "artifacts": [{"artifactId": "a", "parts": [{"text": "hi"}]}], "history": []});
        let events = stream_events(&task, &json!(7));
        assert_eq!(events.len(), 3);
        assert!(events[0]["result"]["statusUpdate"].is_object());
        assert_eq!(events[1]["result"]["artifactUpdate"]["lastChunk"], true);
        assert_eq!(
            events[2]["result"]["statusUpdate"]["status"]["state"],
            "TASK_STATE_COMPLETED"
        );
        assert_eq!(events[2]["id"], 7);
    }
}
