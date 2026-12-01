//! The protocols this hub speaks, in one place: what each one is, where it is, and checks that run each one against this
//! hub. The desktop app's Protocols panel reads them:
//!
//! - `GET /v1/protocols` names each protocol and its address, command or config snippet;
//! - `POST /v1/protocols/check` runs each one once (the owner's token);
//! - `POST /v1/protocols/try` sends one message through one protocol and returns the answer.
//!
//! The checks go through the hub's own address (the same HTTP routes another program would use), and through the same
//! MCP and ACP code the `mcp` and `acp` commands run, over in-memory pipes.

use crate::a2a;
use crate::acp;
use crate::client::{serve_mcp_io, Client, McpAccess, ToolSet};
use crate::engine::Fail;
use crate::hub::{ApiError, Hub};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::Json;
use serde_json::{json, Value};
use std::sync::OnceLock;
use std::time::Duration;

/// The address the hub answers on, as its control file has it (set once the listener is bound).
pub static SELF_URL: OnceLock<String> = OnceLock::new();

fn base(headers: Option<&HeaderMap>) -> String {
    if let Some(url) = SELF_URL.get() {
        return url.clone();
    }
    headers
        .map(a2a::base_url)
        .unwrap_or_else(|| "http://127.0.0.1".to_string())
}

/// What each protocol is, and the address, command or config a user needs to reach it.
pub fn descriptors(base: &str) -> Value {
    json!([
        {
            "id": "mcp",
            "name": "MCP",
            "summary": "Model Context Protocol over stdio. The core tools: list and load models, chat, status, the \
                        approval queue. --all-tools offers every operation.",
            "command": "model-mistress mcp",
            "all_tools_command": "model-mistress mcp --all-tools",
            "config": {"mcpServers": {"modelmistress": {"command": "model-mistress", "args": ["mcp"]}}},
        },
        {
            "id": "api",
            "name": "HTTP API",
            "summary": "OpenAI-compatible (/v1) and Ollama-compatible (/api) routes, plus the control API: every \
                        operation is POST /v1/call/{op}, listed at /v1/operations.",
            "endpoint": format!("{base}/v1"),
            "ollama_endpoint": format!("{base}/api"),
            "control_endpoint": format!("{base}/v1/call/{{op}}"),
        },
        {
            "id": "cli",
            "name": "CLI",
            "summary": "The same operations from a terminal. Starts the hub, or talks to the one that runs.",
            "command": "model-mistress",
            "examples": ["model-mistress status", "model-mistress mcp --help"],
        },
        {
            "id": "a2a",
            "name": "A2A",
            "summary": "Agent2Agent 1.0 (JSON-RPC). Other agents read this hub's card, send it messages and follow \
                        their tasks.",
            "endpoint": format!("{base}{}", a2a::ENDPOINT_PATH),
            "card": format!("{base}{}", a2a::CARD_PATH),
            "protocol_version": a2a::PROTOCOL_VERSION,
        },
        {
            "id": "acp",
            "name": "ACP",
            "summary": "Agent Client Protocol 1 over stdio. An editor such as Zed uses the hub's models as its agent.",
            "command": "model-mistress acp",
            "config": {"agent_servers": {"ModelMistress": {"command": "model-mistress", "args": ["acp"]}}},
            "protocol_version": acp::PROTOCOL_VERSION,
        },
    ])
}

/// GET /v1/protocols (the owner's token).
pub async fn status_route(State(_hub): State<Hub>, headers: HeaderMap) -> Json<Value> {
    let base = base(Some(&headers));
    Json(json!({"base": base, "protocols": descriptors(&base)}))
}

fn row(protocol: &str, result: Result<String, String>) -> Value {
    match result {
        Ok(detail) => json!({"protocol": protocol, "ok": true, "detail": detail}),
        Err(detail) => json!({"protocol": protocol, "ok": false, "detail": detail}),
    }
}

/// A client for this hub's own address, with the owner's token.
fn own(hub: &Hub) -> Result<Client, String> {
    let url = SELF_URL
        .get()
        .cloned()
        .ok_or_else(|| "the hub does not know its address yet".to_string())?;
    Ok(Client::new(&url, hub.token.as_str()))
}

/// The `model-mistress` CLI, run as this hub's own executable (the same binary) against this hub's home.
async fn run_self(hub: &Hub, args: &[&str]) -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.arg("--home").arg(&hub.engine.home).args(args).kill_on_drop(true);
    #[cfg(windows)]
    {
        // A console window is not wanted: the desktop app starts this hub without one.
        cmd.creation_flags(0x0800_0000);
    }
    let output = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| "the command did not finish within 60 s".to_string())?
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(format!(
            "exit {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

async fn check_api(hub: &Hub) -> Value {
    let result: Result<String, String> = async {
        let client = own(hub)?;
        let health = client.health().await.map_err(|e| e.to_string())?;
        let models = client.list_models(false).await.map_err(|e| e.to_string())?;
        Ok(format!(
            "health answers (version {}); {} model(s) listed",
            health["version"],
            models.len()
        ))
    }
    .await;
    row("api", result)
}

async fn check_cli(hub: &Hub) -> Value {
    let result = run_self(hub, &["status"])
        .await
        .map(|out| format!("`model-mistress status` answered {} bytes", out.len()));
    row("cli", result)
}

async fn check_mcp(hub: &Hub) -> Value {
    let result: Result<String, String> = async {
        let client = own(hub)?;
        let input = format!(
            "{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2024-11-05", "capabilities": {},
                "clientInfo": {"name": "modelmistress-check", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );
        let mut out = Vec::new();
        serve_mcp_io(McpAccess::Owner(&client, ToolSet::Core), input.as_bytes(), &mut out)
            .await
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out).to_string();
        let answer = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v["id"] == 2)
            .ok_or_else(|| "the server gave no answer to tools/list".to_string())?;
        let names: Vec<String> = answer["result"]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|t| t["name"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if names.iter().any(|n| n == "model_list") && names.iter().any(|n| n == "chat_complete") {
            Ok(format!(
                "{} core tools, including model_list and chat_complete",
                names.len()
            ))
        } else {
            Err(format!("the core tools are missing; the server offered {names:?}"))
        }
    }
    .await;
    row("mcp", result)
}

async fn check_a2a(hub: &Hub) -> Value {
    let base = base(None);
    let result: Result<String, String> = async {
        let card: Value = reqwest::Client::new()
            .get(format!("{base}{}", a2a::CARD_PATH))
            .send()
            .await
            .map_err(|e| e.to_string())?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        let endpoint = card["supportedInterfaces"][0]["url"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let answer = a2a::respond(
            hub,
            &json!({"jsonrpc": "2.0", "id": 1, "method": "GetTask", "params": {"id": "check-no-such-task"}}),
        )
        .await;
        if answer["error"]["code"] == -32001 {
            Ok(format!(
                "card served at {base}{}; endpoint {endpoint}; GetTask answers TASK_NOT_FOUND",
                a2a::CARD_PATH
            ))
        } else {
            Err(format!("GetTask answered {answer}"))
        }
    }
    .await;
    row("a2a", result)
}

async fn check_acp(hub: &Hub) -> Value {
    let result: Result<String, String> = async {
        let client = own(hub)?;
        let cwd = std::env::temp_dir().to_string_lossy().to_string();
        let answers = acp::exchange(
            client,
            None,
            &[
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}}),
            ],
        )
        .await
        .map_err(|e| e.to_string())?;
        let version = answers.iter().find(|a| a["id"] == 1).and_then(|a| a["result"]["protocolVersion"].as_u64());
        let session = answers.iter().find(|a| a["id"] == 2).and_then(|a| a["result"]["sessionId"].as_str());
        match (version, session) {
            (Some(1), Some(_)) => Ok("initialize answers protocol 1 and session/new returns a session".to_string()),
            _ => Err(format!("unexpected answers: {answers:?}")),
        }
    }
    .await;
    row("acp", result)
}

/// POST /v1/protocols/check (the owner's token): each protocol, once, against this hub.
pub async fn check_route(State(hub): State<Hub>) -> Json<Value> {
    let rows = vec![
        check_api(&hub).await,
        check_cli(&hub).await,
        check_mcp(&hub).await,
        check_a2a(&hub).await,
        check_acp(&hub).await,
    ];
    let ok = rows.iter().all(|r| r["ok"] == true);
    Json(json!({"ok": ok, "protocols": rows}))
}

/// The first loaded model, which a message that names none is answered with.
async fn first_loaded(client: &Client) -> Result<String, String> {
    let loaded = client.loaded_models().await.map_err(|e| e.to_string())?;
    loaded
        .iter()
        .find_map(|m| m["model"].as_str().map(str::to_string))
        .ok_or_else(|| "no model is loaded: load one first (model.load, or the Models page)".to_string())
}

/// One message through MCP: a tool call, by its tool name (service_status by default).
async fn try_mcp(hub: &Hub, tool: &str) -> Result<Value, String> {
    let client = own(hub)?;
    let input = format!(
        "{}\n{}\n",
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "modelmistress-try", "version": "1"}}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": {}}}),
    );
    let mut out = Vec::new();
    serve_mcp_io(McpAccess::Owner(&client, ToolSet::Core), input.as_bytes(), &mut out)
        .await
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out).to_string();
    let answer = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["id"] == 2)
        .ok_or_else(|| "the server gave no answer to tools/call".to_string())?;
    if let Some(message) = answer["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let content = answer["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    Ok(json!({"tool": tool, "answer": content}))
}

/// One message through the HTTP API: a chat completion with the first loaded model.
async fn try_api(hub: &Hub, text: &str) -> Result<Value, String> {
    let client = own(hub)?;
    let model = first_loaded(&client).await?;
    let answer = client
        .chat_stream(&model, vec![json!({"role": "user", "content": text})], |_| {})
        .await
        .map_err(|e| e.to_string())?;
    Ok(json!({"model": model, "answer": answer}))
}

/// One message through A2A: a SendMessage, and the task's answer.
async fn try_a2a(hub: &Hub, text: &str) -> Result<Value, String> {
    let request = json!({"jsonrpc": "2.0", "id": 1, "method": "SendMessage", "params": {"message": {
        "messageId": uuid::Uuid::new_v4().to_string(), "role": "ROLE_USER", "parts": [{"text": text}]}}});
    let reply = a2a::respond(hub, &request).await;
    if let Some(message) = reply["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let task = &reply["result"]["task"];
    let state = task["status"]["state"].as_str().unwrap_or_default().to_string();
    let answer = task["artifacts"][0]["parts"][0]["text"].as_str().map(str::to_string);
    match (state.as_str(), answer) {
        ("TASK_STATE_COMPLETED", Some(answer)) => Ok(json!({"task": task["id"], "state": state, "answer": answer})),
        _ => Err(format!(
            "the task is {state}: {}",
            task["status"]["message"]["parts"][0]["text"]
                .as_str()
                .unwrap_or("no reason given")
        )),
    }
}

/// One message through ACP: a session, then one prompt. The answer is the text of the session's updates.
async fn try_acp(hub: &Hub, text: &str) -> Result<Value, String> {
    let client = own(hub)?;
    let cwd = std::env::temp_dir().to_string_lossy().to_string();
    let mut pipe = acp::Pipe::start(client, None);
    let init = pipe
        .request(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientCapabilities": {}}}))
        .await
        .map_err(|e| e.to_string())?
        .0;
    if init["error"].is_object() {
        return Err(init["error"]["message"]
            .as_str()
            .unwrap_or("initialize failed")
            .to_string());
    }
    let (session, _) = pipe
        .request(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"cwd": cwd, "mcpServers": []}}))
        .await
        .map_err(|e| e.to_string())?;
    let sid = session["result"]["sessionId"]
        .as_str()
        .ok_or("session/new gave no session")?
        .to_string();
    let (reply, updates) = pipe
        .request(
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {
            "sessionId": sid, "prompt": [{"type": "text", "text": text}]}}),
        )
        .await
        .map_err(|e| e.to_string())?;
    pipe.finish().await.map_err(|e| e.to_string())?;
    if let Some(message) = reply["error"]["message"].as_str() {
        return Err(message.to_string());
    }
    let answer: String = updates
        .iter()
        .filter(|u| u["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|u| u["params"]["update"]["content"]["text"].as_str())
        .collect();
    Ok(json!({"session": sid, "stopReason": reply["result"]["stopReason"], "answer": answer}))
}

/// POST /v1/protocols/try (the owner's token): `{"protocol": "mcp" | "api" | "cli" | "a2a" | "acp", "text": ...}`. For
/// mcp, `tool` names the tool (service_status by default). A failed protocol answers `ok: false` with the reason.
pub async fn try_route(State(hub): State<Hub>, Json(body): Json<Value>) -> Result<Json<Value>, ApiError> {
    let protocol = body["protocol"]
        .as_str()
        .ok_or_else(|| {
            ApiError::from(Fail::invalid(
                "protocol is required: mcp, api, cli, a2a or acp".to_string(),
            ))
        })?
        .to_string();
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    let result = match protocol.as_str() {
        "mcp" => try_mcp(&hub, body["tool"].as_str().unwrap_or("service_status")).await,
        "api" => try_api(&hub, &text).await,
        "cli" => run_self(&hub, &["status"])
            .await
            .map(|out| json!({"command": "model-mistress status", "answer": out})),
        "a2a" => try_a2a(&hub, &text).await,
        "acp" => try_acp(&hub, &text).await,
        other => return Err(ApiError::from(Fail::invalid(format!("no protocol named {other}")))),
    };
    Ok(Json(match result {
        Ok(detail) => json!({"protocol": protocol, "ok": true, "result": detail}),
        Err(reason) => json!({"protocol": protocol, "ok": false, "error": reason}),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_protocol_is_described_with_its_address_or_command() {
        let d = descriptors("http://127.0.0.1:8000");
        let ids: Vec<&str> = d.as_array().unwrap().iter().filter_map(|p| p["id"].as_str()).collect();
        assert_eq!(ids, vec!["mcp", "api", "cli", "a2a", "acp"]);
        let by_id = |id: &str| d.as_array().unwrap().iter().find(|p| p["id"] == id).unwrap().clone();
        assert_eq!(by_id("api")["endpoint"], "http://127.0.0.1:8000/v1");
        assert_eq!(by_id("a2a")["endpoint"], "http://127.0.0.1:8000/a2a");
        assert_eq!(
            by_id("a2a")["card"],
            "http://127.0.0.1:8000/.well-known/agent-card.json"
        );
        assert_eq!(by_id("acp")["command"], "model-mistress acp");
        assert_eq!(by_id("mcp")["config"]["mcpServers"]["modelmistress"]["args"][0], "mcp");
    }
}
