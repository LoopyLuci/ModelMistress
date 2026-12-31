//! MCP client for ModelMistress.
//!
//! Two layers:
//! * [StreamableHttpClient]: a real Model Context Protocol client speaking
//!   Streamable HTTP (JSON-RPC 2.0 over HTTP POST), e.g. the Universal Game
//!   Harness MCP endpoint http://127.0.0.1:7780/mcp. It supports
//!   initialize (protocol version 2025-06-18, Mcp-Session-Id tracking),
//!   notifications/initialized, tools/list, tools/call, resources/list,
//!   resources/read and ping, and decodes both application/json and
//!   text/event-stream (SSE) responses.
//! * [McpClient] / [McpClientHandle]: the agent registry. connect performs the
//!   MCP handshake against the agent's endpoint and call_agent_tool forwards a
//!   real tools/call.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

/// MCP protocol version this client speaks.
pub const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// A Streamable HTTP MCP client bound to one server endpoint.
#[derive(Clone)]
pub struct StreamableHttpClient {
    endpoint: String,
    http: reqwest::Client,
    session_id: Arc<RwLock<Option<String>>>,
    protocol_version: Arc<RwLock<String>>,
    next_id: Arc<AtomicI64>,
    initialized: Arc<RwLock<bool>>,
}

impl std::fmt::Debug for StreamableHttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamableHttpClient")
            .field("endpoint", &self.endpoint)
            .finish()
    }
}

impl StreamableHttpClient {
    /// Create a client for an endpoint such as http://127.0.0.1:7780/mcp.
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self::with_timeout(endpoint, Duration::from_secs(60))
    }

    pub fn with_timeout(endpoint: impl Into<String>, timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            endpoint: endpoint.into(),
            http,
            session_id: Arc::new(RwLock::new(None)),
            protocol_version: Arc::new(RwLock::new(MCP_PROTOCOL_VERSION.to_string())),
            next_id: Arc::new(AtomicI64::new(1)),
            initialized: Arc::new(RwLock::new(false)),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The Mcp-Session-Id assigned by the server during initialize, if any.
    pub async fn session_id(&self) -> Option<String> {
        self.session_id.read().await.clone()
    }

    /// The protocol version negotiated with the server.
    pub async fn protocol_version(&self) -> String {
        self.protocol_version.read().await.clone()
    }

    fn next_request_id(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    async fn post(&self, body: &serde_json::Value) -> Result<reqwest::Response, McpClientError> {
        let mut req = self
            .http
            .post(&self.endpoint)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
            .json(body);
        if let Some(sid) = self.session_id.read().await.as_ref() {
            req = req.header("Mcp-Session-Id", sid);
        }
        if *self.initialized.read().await {
            let v = self.protocol_version.read().await.clone();
            req = req.header("MCP-Protocol-Version", v);
        }
        req.send().await.map_err(|e| {
            if e.is_timeout() {
                McpClientError::Timeout
            } else {
                McpClientError::ConnectionFailed(format!("{}: {}", self.endpoint, e))
            }
        })
    }

    /// Send a JSON-RPC request and return its result (or an error for a JSON-RPC error).
    pub async fn request(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, McpClientError> {
        let id = self.next_request_id();
        let body = jsonrpc_request(id, method, params);
        let resp = self.post(&body).await?;
        let status = resp.status();
        if method == "initialize" {
            if let Some(sid) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
                *self.session_id.write().await = Some(sid.to_string());
            }
        }
        let ctype = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = resp
            .text()
            .await
            .map_err(|e| McpClientError::ConnectionFailed(format!("reading response: {}", e)))?;
        if !status.is_success() {
            return Err(McpClientError::HttpStatus(
                status.as_u16(),
                text.chars().take(300).collect(),
            ));
        }
        let msg = if ctype.contains("text/event-stream") || looks_like_sse(&text) {
            find_sse_response(&text, id).ok_or(McpClientError::InvalidResponse)?
        } else {
            serde_json::from_str::<serde_json::Value>(text.trim()).map_err(|_| McpClientError::InvalidResponse)?
        };
        extract_result(&msg, id)
    }

    /// Send a JSON-RPC notification (no id); the server answers 202 with no body.
    pub async fn notify(&self, method: &str, params: serde_json::Value) -> Result<(), McpClientError> {
        let mut body = serde_json::json!({ "jsonrpc": "2.0", "method": method });
        if !params.is_null() {
            body["params"] = params;
        }
        let resp = self.post(&body).await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(McpClientError::HttpStatus(
                status.as_u16(),
                text.chars().take(300).collect(),
            ));
        }
        Ok(())
    }

    /// MCP handshake: initialize followed by notifications/initialized.
    pub async fn initialize(&self) -> Result<serde_json::Value, McpClientError> {
        let result = self
            .request(
                "initialize",
                serde_json::json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {},
                    "clientInfo": { "name": "model-mistress", "version": env!("CARGO_PKG_VERSION") }
                }),
            )
            .await?;
        if let Some(v) = result.get("protocolVersion").and_then(|v| v.as_str()) {
            *self.protocol_version.write().await = v.to_string();
        }
        *self.initialized.write().await = true;
        self.notify("notifications/initialized", serde_json::Value::Null)
            .await?;
        Ok(result)
    }

    /// Initialize once (idempotent).
    pub async fn ensure_initialized(&self) -> Result<(), McpClientError> {
        if !*self.initialized.read().await {
            self.initialize().await?;
        }
        Ok(())
    }

    pub async fn ping(&self) -> Result<serde_json::Value, McpClientError> {
        self.request("ping", serde_json::Value::Null).await
    }

    /// tools/list -> the tools array.
    pub async fn list_tools(&self) -> Result<Vec<serde_json::Value>, McpClientError> {
        let r = self.request("tools/list", serde_json::json!({})).await?;
        Ok(r.get("tools").and_then(|t| t.as_array()).cloned().unwrap_or_default())
    }

    /// tools/call -> the full result (content, isError, ...).
    pub async fn call_tool(
        &self,
        name: &str,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, McpClientError> {
        let args = if arguments.is_null() {
            serde_json::json!({})
        } else {
            arguments
        };
        self.request("tools/call", serde_json::json!({ "name": name, "arguments": args }))
            .await
    }

    /// resources/list -> the resources array.
    pub async fn list_resources(&self) -> Result<Vec<serde_json::Value>, McpClientError> {
        let r = self.request("resources/list", serde_json::json!({})).await?;
        Ok(r.get("resources")
            .and_then(|t| t.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// resources/read.
    pub async fn read_resource(&self, uri: &str) -> Result<serde_json::Value, McpClientError> {
        self.request("resources/read", serde_json::json!({ "uri": uri })).await
    }
}

/// True when a body looks like an SSE stream rather than a JSON document.
pub fn looks_like_sse(body: &str) -> bool {
    let t = body.trim_start();
    t.starts_with("data:")
        || t.starts_with("event:")
        || t.starts_with("id:")
        || t.starts_with("retry:")
        || t.starts_with(':')
}

/// Parse an SSE body into the decoded JSON payload of each event (events whose
/// data is not JSON are skipped). Multi-line data fields are joined with newline.
pub fn parse_sse_events(body: &str) -> Vec<serde_json::Value> {
    let mut events = Vec::new();
    let mut data: Vec<String> = Vec::new();
    let flush = |data: &mut Vec<String>, events: &mut Vec<serde_json::Value>| {
        if !data.is_empty() {
            let joined = data.join("\n");
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(joined.trim()) {
                events.push(v);
            }
            data.clear();
        }
    };
    for raw in body.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if line.is_empty() {
            flush(&mut data, &mut events);
            continue;
        }
        if line.starts_with(':') {
            continue; // comment / keep-alive
        }
        let (field, value) = match line.find(':') {
            Some(i) => (&line[..i], {
                let v = &line[i + 1..];
                v.strip_prefix(' ').unwrap_or(v)
            }),
            None => (line, ""),
        };
        if field == "data" {
            data.push(value.to_string());
        }
    }
    flush(&mut data, &mut events);
    events
}

/// Find the JSON-RPC response for id inside an SSE body (skipping notifications
/// and server requests). Falls back to the first response-shaped message.
pub fn find_sse_response(body: &str, id: i64) -> Option<serde_json::Value> {
    let events = parse_sse_events(body);
    let matches_id = |m: &serde_json::Value| match m.get("id") {
        Some(serde_json::Value::Number(n)) => n.as_i64() == Some(id),
        Some(serde_json::Value::String(s)) => s.parse::<i64>().ok() == Some(id),
        _ => false,
    };
    if let Some(m) = events
        .iter()
        .find(|m| matches_id(m) && (m.get("result").is_some() || m.get("error").is_some()))
    {
        return Some(m.clone());
    }
    events
        .into_iter()
        .find(|m| m.get("result").is_some() || m.get("error").is_some())
}

/// Turn a JSON-RPC response message into its result.
pub fn extract_result(msg: &serde_json::Value, id: i64) -> Result<serde_json::Value, McpClientError> {
    if let Some(arr) = msg.as_array() {
        let m = arr
            .iter()
            .find(|m| m.get("id").and_then(|v| v.as_i64()) == Some(id))
            .ok_or(McpClientError::InvalidResponse)?;
        return extract_result(m, id);
    }
    if !msg.is_object() {
        return Err(McpClientError::InvalidResponse);
    }
    if let Some(err) = msg.get("error") {
        let code = err.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
        let message = err.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
        return Err(McpClientError::Rpc { code, message });
    }
    match msg.get("result") {
        Some(r) => Ok(r.clone()),
        None => Err(McpClientError::InvalidResponse),
    }
}

/// Build a JSON-RPC 2.0 request object.
pub fn jsonrpc_request(id: i64, method: &str, params: serde_json::Value) -> serde_json::Value {
    let mut body = serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method });
    if !params.is_null() {
        body["params"] = params;
    }
    body
}

/// Client handle for communicating with other agents via MCP
#[derive(Clone)]
pub struct McpClient {
    agent_id: String,
    connected_agents: Arc<RwLock<Vec<AgentEndpoint>>>,
    sessions: Arc<RwLock<Vec<(String, StreamableHttpClient)>>>,
}

impl Default for McpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl McpClient {
    pub fn new() -> Self {
        Self {
            agent_id: format!(
                "model-mistress-{}",
                uuid::Uuid::new_v4().to_string().chars().take(8).collect::<String>()
            ),
            connected_agents: Arc::new(RwLock::new(Vec::new())),
            sessions: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Connect to an agent by endpoint: performs the MCP initialize handshake
    /// over Streamable HTTP and records the agent.
    pub async fn connect(&mut self, agent: AgentEndpoint) -> Result<(), McpClientError> {
        let client = StreamableHttpClient::new(agent.endpoint.clone());
        client.initialize().await?;
        self.sessions.write().await.retain(|(id, _)| id != &agent.id);
        self.sessions.write().await.push((agent.id.clone(), client));
        let mut agents = self.connected_agents.write().await;
        agents.retain(|a| a.id != agent.id);
        agents.push(agent);
        Ok(())
    }

    /// The Streamable HTTP session for a connected agent.
    pub async fn session(&self, agent_id: &str) -> Option<StreamableHttpClient> {
        self.sessions
            .read()
            .await
            .iter()
            .find(|(id, _)| id == agent_id)
            .map(|(_, c)| c.clone())
    }

    /// Call a tool on a connected agent (tools/call).
    pub async fn call_agent_tool(
        &self,
        agent_id: &str,
        tool_name: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, McpClientError> {
        let client = self
            .session(agent_id)
            .await
            .ok_or_else(|| McpClientError::AgentNotFound(agent_id.to_string()))?;
        client.call_tool(tool_name, params).await
    }

    /// List the tools of a connected agent (tools/list).
    pub async fn list_agent_tools(&self, agent_id: &str) -> Result<Vec<serde_json::Value>, McpClientError> {
        let client = self
            .session(agent_id)
            .await
            .ok_or_else(|| McpClientError::AgentNotFound(agent_id.to_string()))?;
        client.list_tools().await
    }

    /// Send a message to an agent. Messages whose type is an MCP method name
    /// (contains '/') are forwarded as that JSON-RPC request; others are
    /// delivered as a tools/call of that name with content as arguments.
    pub async fn send_message(&self, agent_id: &str, message: McpMessage) -> Result<serde_json::Value, McpClientError> {
        let client = self
            .session(agent_id)
            .await
            .ok_or_else(|| McpClientError::AgentNotFound(agent_id.to_string()))?;
        if message.message_type.contains('/') {
            client.request(&message.message_type, message.content).await
        } else {
            client.call_tool(&message.message_type, message.content).await
        }
    }

    /// Get all connected agent IDs
    pub async fn list_connected_agents(&self) -> Vec<String> {
        self.connected_agents
            .read()
            .await
            .iter()
            .map(|a| a.id.clone())
            .collect()
    }
}

/// Handle wrapper for McpClient to be shared across the application
pub struct McpClientHandle {
    pub client: Arc<RwLock<McpClient>>,
    pub hermes_endpoint: Option<String>,
    pub other_agents: Vec<String>,
}

impl Default for McpClientHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl McpClientHandle {
    pub fn new() -> Self {
        Self {
            client: Arc::new(RwLock::new(McpClient::new())),
            hermes_endpoint: None,
            other_agents: Vec::new(),
        }
    }

    /// Connect to Hermes Agent
    pub async fn connect_hermes(&mut self, endpoint: String) {
        self.hermes_endpoint = Some(endpoint);
    }

    /// Add another agent to control
    pub fn add_agent(&mut self, agent_id: String) {
        if !self.other_agents.contains(&agent_id) {
            self.other_agents.push(agent_id);
        }
    }
}

/// An agent endpoint
#[derive(Debug, Clone)]
pub struct AgentEndpoint {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub capabilities: Vec<String>,
}

/// Message format for agent communication
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpMessage {
    pub id: String,
    pub from: String,
    pub to: String,
    pub message_type: String,
    pub content: serde_json::Value,
    pub response_required: bool,
}

impl McpMessage {
    pub fn new(to: String, message_type: impl Into<String>, content: serde_json::Value) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            from: String::new(),
            to,
            message_type: message_type.into(),
            content,
            response_required: false,
        }
    }
}

/// MCP client errors
#[derive(Debug)]
pub enum McpClientError {
    ConnectionFailed(String),
    Timeout,
    InvalidResponse,
    AgentNotFound(String),
    HttpStatus(u16, String),
    Rpc { code: i64, message: String },
}

impl std::fmt::Display for McpClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            McpClientError::ConnectionFailed(endpoint) => write!(f, "Connection failed to: {}", endpoint),
            McpClientError::Timeout => write!(f, "Request timeout"),
            McpClientError::InvalidResponse => write!(f, "Invalid response from agent"),
            McpClientError::AgentNotFound(id) => write!(f, "Agent not found: {}", id),
            McpClientError::HttpStatus(code, body) => write!(f, "HTTP {} from MCP server: {}", code, body),
            McpClientError::Rpc { code, message } => write!(f, "MCP error {}: {}", code, message),
        }
    }
}

impl std::error::Error for McpClientError {}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn jsonrpc_request_shape() {
        let r = jsonrpc_request(
            7,
            "tools/call",
            serde_json::json!({"name":"harness_status","arguments":{}}),
        );
        assert_eq!(r["jsonrpc"], "2.0");
        assert_eq!(r["id"], 7);
        assert_eq!(r["method"], "tools/call");
        assert_eq!(r["params"]["name"], "harness_status");
        let p = jsonrpc_request(1, "ping", serde_json::Value::Null);
        assert!(p.get("params").is_none());
    }

    #[test]
    fn jsonrpc_response_result_and_error() {
        let ok: serde_json::Value = serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#).unwrap();
        assert_eq!(extract_result(&ok, 1).unwrap()["tools"], serde_json::json!([]));
        let err: serde_json::Value =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"nope"}}"#).unwrap();
        match extract_result(&err, 1) {
            Err(McpClientError::Rpc { code, message }) => {
                assert_eq!(code, -32601);
                assert_eq!(message, "nope");
            }
            other => panic!("expected rpc error, got {:?}", other),
        }
        assert!(matches!(
            extract_result(&serde_json::json!("x"), 1),
            Err(McpClientError::InvalidResponse)
        ));
    }

    #[test]
    fn sse_parsing_single_multiline_and_notifications() {
        let body = ": keep-alive\r\n\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\": 3, \"result\": {\"ok\": true}}\r\n\r\n";
        let events = parse_sse_events(body);
        assert_eq!(events.len(), 2);
        assert!(looks_like_sse(body));
        assert!(!looks_like_sse("{\"jsonrpc\":\"2.0\"}"));
        let resp = find_sse_response(body, 3).unwrap();
        assert_eq!(extract_result(&resp, 3).unwrap()["ok"], true);
        // LF-only stream, data without a space after the colon
        let lf = "event: message\ndata:{\"jsonrpc\":\"2.0\",\"id\":5,\"result\":[1,2]}\n\n";
        assert_eq!(
            extract_result(&find_sse_response(lf, 5).unwrap(), 5).unwrap(),
            serde_json::json!([1, 2])
        );
        assert!(find_sse_response("data: not json\n\n", 1).is_none());
    }

    /// Minimal fake MCP server: replies JSON to initialize, and JSON or SSE to other calls.
    async fn fake_server(sse_for_calls: bool) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(_) => break,
                };
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let (head_end, len) = loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            if buf.len() >= pos + 4 + len {
                                break (pos + 4, len);
                            }
                        }
                    };
                    let body: serde_json::Value = serde_json::from_slice(&buf[head_end..head_end + len]).unwrap();
                    let method = body["method"].as_str().unwrap_or("").to_string();
                    let resp = if body.get("id").is_none() {
                        "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
                    } else {
                        let id = body["id"].clone();
                        let result = match method.as_str() {
                            "initialize" => {
                                serde_json::json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}})
                            }
                            "tools/list" => {
                                serde_json::json!({"tools":[{"name":"harness_status"},{"name":"harness_policy_status"}]})
                            }
                            "tools/call" => {
                                serde_json::json!({"content":[{"type":"text","text": body["params"]["name"]}],"isError":false})
                            }
                            "resources/list" => serde_json::json!({"resources":[{"uri":"harness://status"}]}),
                            "resources/read" => {
                                serde_json::json!({"contents":[{"uri": body["params"]["uri"], "text":"{}"}]})
                            }
                            _ => serde_json::json!({}),
                        };
                        let msg = serde_json::json!({"jsonrpc":"2.0","id":id,"result":result}).to_string();
                        if method == "initialize" {
                            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", msg.len(), msg)
                        } else if sse_for_calls {
                            let sse = format!("event: message\ndata: {}\n\n", msg);
                            format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", sse.len(), sse)
                        } else {
                            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", msg.len(), msg)
                        }
                    };
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{}/mcp", addr)
    }

    #[tokio::test]
    async fn streamable_http_round_trip_json_and_sse() {
        for sse in [false, true] {
            let url = fake_server(sse).await;
            let c = StreamableHttpClient::new(url);
            let init = c.initialize().await.unwrap();
            assert_eq!(init["serverInfo"]["name"], "fake");
            assert_eq!(c.session_id().await.as_deref(), Some("sess-42"));
            assert_eq!(c.protocol_version().await, "2025-06-18");
            let tools = c.list_tools().await.unwrap();
            assert_eq!(tools.len(), 2);
            let r = c.call_tool("harness_status", serde_json::json!({})).await.unwrap();
            assert_eq!(r["content"][0]["text"], "harness_status");
            assert_eq!(c.list_resources().await.unwrap().len(), 1);
            assert_eq!(
                c.read_resource("harness://status").await.unwrap()["contents"][0]["uri"],
                "harness://status"
            );
            c.ping().await.unwrap();
        }
    }

    #[tokio::test]
    async fn registry_connect_and_call_agent_tool() {
        let url = fake_server(true).await;
        let mut reg = McpClient::new();
        reg.connect(AgentEndpoint {
            id: "harness".into(),
            name: "Harness".into(),
            endpoint: url,
            capabilities: vec![],
        })
        .await
        .unwrap();
        assert_eq!(reg.list_connected_agents().await, vec!["harness".to_string()]);
        let r = reg
            .call_agent_tool("harness", "harness_policy_status", serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(r["content"][0]["text"], "harness_policy_status");
        assert!(matches!(
            reg.call_agent_tool("missing", "x", serde_json::json!({})).await,
            Err(McpClientError::AgentNotFound(_))
        ));
    }

    /// Live check against a real MCP server when MM_MCP_LIVE_URL is set.
    #[tokio::test]
    async fn live_mcp_server_when_configured() {
        let Ok(url) = std::env::var("MM_MCP_LIVE_URL") else {
            return;
        };
        let c = StreamableHttpClient::new(url);
        let init = c.initialize().await.expect("initialize");
        println!("initialize: {}", init);
        println!("session: {:?}", c.session_id().await);
        let tools = c.list_tools().await.expect("tools/list");
        let names: Vec<String> = tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(|s| s.to_string()))
            .collect();
        println!("tools/list: {} tools: {:?}", names.len(), names);
        for t in ["harness_status", "harness_policy_status"] {
            let r = c.call_tool(t, serde_json::json!({})).await.expect(t);
            let s = r.to_string();
            println!("tools/call {}: {}", t, s.chars().take(400).collect::<String>());
        }
        let res = c.list_resources().await.expect("resources/list");
        println!("resources/list: {} resources", res.len());
        c.ping().await.expect("ping");
        println!("ping: ok");
    }
}
