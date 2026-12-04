//! The Anthropic Messages dialect: `POST /v1/messages`, so a client that speaks Anthropic's API (the Claude Code CLI
//! through `ANTHROPIC_BASE_URL`, the Anthropic SDKs) can use the hub's models. The hub's token goes in `x-api-key` (or
//! `Authorization: Bearer`), as for every other route.
//!
//! Only the shape is translated. The request becomes an OpenAI chat request and goes through the hub's own
//! `/v1/chat/completions` handler, so the model names (`auto`, the `misty*` agent models, the catalog), a peer key's
//! allow-list and quotas, tracing and usage all apply as they do there; the reply is translated back. This module is
//! the pure part (the shapes, and the stream's state machine); the route is in `hub.rs`.
//!
//! The idea and the dialect handling come from octopus-router's `server/anthropic_shim.js` (see
//! `docs/octopus-router-mapping.md`), which handled text only. This also maps tools (`tools`, `tool_use`,
//! `tool_result`, in a stream too), `stop_sequences` and base64 images, because the models behind the hub can use them.
//! Not mapped: `thinking` blocks (dropped from a request, never produced), prompt-caching markers and the batch API.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

/// A text from Anthropic content: a string, or blocks of which the text ones count.
fn block_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b {
                Value::String(s) => Some(s.as_str()),
                _ if b["type"] == "text" => b["text"].as_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

fn data_uri(source: &Value) -> Option<String> {
    match source["type"].as_str()? {
        "base64" => Some(format!(
            "data:{};base64,{}",
            source["media_type"].as_str()?,
            source["data"].as_str()?
        )),
        "url" => source["url"].as_str().map(str::to_string),
        _ => None,
    }
}

/// An Anthropic `tool_result` body as the text a tool message carries.
fn result_text(b: &Value) -> String {
    let t = block_text(&b["content"]);
    if b["is_error"] == true {
        format!("error: {t}")
    } else {
        t
    }
}

/// Turns one Anthropic message into OpenAI messages (a user turn with `tool_result` blocks becomes `tool` messages
/// first, then the rest of the turn; an assistant turn's `tool_use` blocks become `tool_calls`).
fn convert_message(m: &Value, out: &mut Vec<Value>) -> Result<(), String> {
    let role = m["role"].as_str().unwrap_or("");
    if role != "user" && role != "assistant" {
        return Err(format!(
            "messages: role must be \"user\" or \"assistant\", not \"{role}\""
        ));
    }
    let Some(blocks) = m["content"].as_array() else {
        out.push(json!({"role": role, "content": block_text(&m["content"])}));
        return Ok(());
    };
    let mut parts: Vec<Value> = vec![];
    let mut calls: Vec<Value> = vec![];
    let mut results: Vec<Value> = vec![];
    for b in blocks {
        match b["type"].as_str().unwrap_or("text") {
            "text" => {
                if let Some(t) = b["text"].as_str().or_else(|| b.as_str()) {
                    parts.push(json!({"type": "text", "text": t}));
                }
            }
            "image" => {
                let uri = data_uri(&b["source"]).ok_or("messages: an image block needs a base64 or url source")?;
                parts.push(json!({"type": "image_url", "image_url": {"url": uri}}));
            }
            "tool_use" if role == "assistant" => {
                let id = b["id"].as_str().ok_or("messages: a tool_use block needs an id")?;
                let name = b["name"].as_str().ok_or("messages: a tool_use block needs a name")?;
                calls.push(json!({"id": id, "type": "function",
                                  "function": {"name": name, "arguments": b["input"].to_string()}}));
            }
            "tool_result" if role == "user" => {
                let id = b["tool_use_id"]
                    .as_str()
                    .ok_or("messages: a tool_result block needs a tool_use_id")?;
                results.push(json!({"role": "tool", "tool_call_id": id, "content": result_text(b)}));
            }
            // thinking, redacted_thinking and anything else a model of ours cannot use
            _ => {}
        }
    }
    out.extend(results);
    let only_text = parts.iter().all(|p| p["type"] == "text");
    let content = if only_text {
        json!(parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n\n"))
    } else {
        json!(parts)
    };
    if role == "assistant" {
        if parts.is_empty() && calls.is_empty() {
            return Ok(());
        }
        let mut msg = json!({"role": "assistant", "content": if parts.is_empty() { Value::Null } else { content }});
        if !calls.is_empty() {
            msg["tool_calls"] = json!(calls);
        }
        out.push(msg);
    } else if !parts.is_empty() {
        out.push(json!({"role": "user", "content": content}));
    }
    Ok(())
}

fn convert_tool_choice(c: &Value) -> Option<Value> {
    match c["type"].as_str()? {
        "auto" => Some(json!("auto")),
        "any" => Some(json!("required")),
        "none" => Some(json!("none")),
        "tool" => Some(json!({"type": "function", "function": {"name": c["name"].as_str()?}})),
        _ => None,
    }
}

/// An Anthropic Messages request as an OpenAI chat request. The error is the message of a 400.
/// A missing `model` is `auto`: the hub's router picks.
pub fn to_openai(body: &Value) -> Result<Value, String> {
    let messages = body["messages"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or("messages: at least one message is required")?;
    let mut out: Vec<Value> = vec![];
    let system = block_text(&body["system"]);
    if !system.trim().is_empty() {
        out.push(json!({"role": "system", "content": system}));
    }
    for m in messages {
        convert_message(m, &mut out)?;
    }
    if !out.iter().any(|m| m["role"] == "user" || m["role"] == "tool") {
        return Err("messages: at least one user message is required".into());
    }
    let mut req = Map::new();
    req.insert(
        "model".into(),
        body["model"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("auto")
            .into(),
    );
    req.insert("messages".into(), json!(out));
    for k in ["max_tokens", "temperature", "top_p", "top_k"] {
        if !body[k].is_null() {
            req.insert(k.into(), body[k].clone());
        }
    }
    if let Some(stops) = body["stop_sequences"].as_array().filter(|s| !s.is_empty()) {
        req.insert("stop".into(), json!(stops));
    }
    if let Some(tools) = body["tools"].as_array().filter(|t| !t.is_empty()) {
        let defs: Vec<Value> = tools
            .iter()
            .filter(|t| t["name"].is_string())
            .map(|t| {
                json!({"type": "function", "function": {"name": t["name"], "description": t["description"].as_str().unwrap_or(""),
                       "parameters": if t["input_schema"].is_object() { t["input_schema"].clone() } else { json!({"type": "object", "properties": {}}) }}})
            })
            .collect();
        if !defs.is_empty() {
            req.insert("tools".into(), json!(defs));
            if let Some(c) = convert_tool_choice(&body["tool_choice"]) {
                req.insert("tool_choice".into(), c);
            }
        }
    }
    if body["stream"] == true {
        req.insert("stream".into(), json!(true));
        req.insert("stream_options".into(), json!({"include_usage": true}));
    }
    Ok(Value::Object(req))
}

/// OpenAI's `finish_reason` as Anthropic's `stop_reason`.
pub fn stop_reason(finish: &str) -> &'static str {
    match finish {
        "length" => "max_tokens",
        "tool_calls" | "function_call" => "tool_use",
        _ => "end_turn",
    }
}

pub fn message_id() -> String {
    format!("msg_{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
}

fn usage_of(u: &Value) -> (u64, u64) {
    (
        u["prompt_tokens"].as_u64().unwrap_or(0),
        u["completion_tokens"].as_u64().unwrap_or(0),
    )
}

/// An OpenAI chat reply as an Anthropic `message`. `asked` is the model name the caller used.
pub fn from_openai(resp: &Value, asked: &str) -> Value {
    let choice = &resp["choices"][0];
    let msg = &choice["message"];
    let mut content: Vec<Value> = vec![];
    match &msg["content"] {
        Value::String(s) if !s.is_empty() => content.push(json!({"type": "text", "text": s})),
        Value::Array(_) => {
            let t = block_text(&msg["content"]);
            if !t.is_empty() {
                content.push(json!({"type": "text", "text": t}));
            }
        }
        _ => {}
    }
    if let Some(calls) = msg["tool_calls"].as_array() {
        for c in calls {
            let args = c["function"]["arguments"].as_str().unwrap_or("");
            let input = serde_json::from_str::<Value>(args)
                .ok()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            let id = c["id"]
                .as_str()
                .filter(|i| !i.is_empty())
                .map(str::to_string)
                .unwrap_or_else(tool_id);
            content.push(json!({"type": "tool_use", "id": id, "name": c["function"]["name"], "input": input}));
        }
    }
    if content.is_empty() {
        content.push(json!({"type": "text", "text": ""}));
    }
    let (i, o) = usage_of(&resp["usage"]);
    json!({"id": message_id(), "type": "message", "role": "assistant",
           "model": resp["model"].as_str().filter(|m| !m.is_empty()).unwrap_or(asked),
           "content": content,
           "stop_reason": stop_reason(choice["finish_reason"].as_str().unwrap_or("stop")),
           "stop_sequence": null, "usage": {"input_tokens": i, "output_tokens": o}})
}

fn tool_id() -> String {
    format!("toolu_{}", &uuid::Uuid::new_v4().simple().to_string()[..24])
}

/// Anthropic's error type for an HTTP status.
pub fn error_type(status: u16) -> &'static str {
    match status {
        400 | 422 => "invalid_request_error",
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        503 | 529 => "overloaded_error",
        _ => "api_error",
    }
}

/// An error body: `{"type": "error", "error": {"type", "message"}}`.
pub fn error_body(status: u16, message: &str) -> Value {
    json!({"type": "error", "error": {"type": error_type(status), "message": message}})
}

/// The message of an OpenAI-shaped error body (`{"error": {"message"}}`, or a plain string), else the text itself.
pub fn error_message(body: &[u8]) -> String {
    match serde_json::from_slice::<Value>(body) {
        Ok(v) => v["error"]["message"]
            .as_str()
            .or_else(|| v["error"].as_str())
            .or_else(|| v["message"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned()),
        Err(_) => String::from_utf8_lossy(body).into_owned(),
    }
}

fn sse(event: &str, data: Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

/// OpenAI's chat stream as Anthropic's: feed it the bytes as they come, it returns the events to send.
/// Text goes out as `text_delta`s of one block; each tool call is its own `tool_use` block with `input_json_delta`s.
/// The usage arrives with the last chunk (the request asks for it), so `message_start` carries zeros.
pub struct StreamConv {
    asked: String,
    id: String,
    /// Bytes of a character that a chunk ended in the middle of.
    raw: Vec<u8>,
    buf: String,
    started: bool,
    finished: bool,
    next_block: usize,
    /// The block now open: its index, and whether it is text.
    open: Option<(usize, bool)>,
    /// OpenAI's tool-call index to the block that carries it.
    tools: HashMap<u64, usize>,
    stop: Option<&'static str>,
    input_tokens: u64,
    output_tokens: u64,
}

impl StreamConv {
    pub fn new(asked: &str) -> StreamConv {
        StreamConv {
            asked: asked.to_string(),
            id: message_id(),
            raw: vec![],
            buf: String::new(),
            started: false,
            finished: false,
            next_block: 0,
            open: None,
            tools: HashMap::new(),
            stop: None,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    fn start(&mut self, model: Option<&str>, out: &mut Vec<String>) {
        if self.started {
            return;
        }
        self.started = true;
        out.push(sse(
            "message_start",
            json!({"type": "message_start", "message": {"id": self.id, "type": "message", "role": "assistant",
                   "model": model.filter(|m| !m.is_empty()).unwrap_or(&self.asked), "content": [],
                   "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 0, "output_tokens": 0}}}),
        ));
    }

    fn close_open(&mut self, out: &mut Vec<String>) {
        if let Some((i, _)) = self.open.take() {
            out.push(sse(
                "content_block_stop",
                json!({"type": "content_block_stop", "index": i}),
            ));
        }
    }

    fn text(&mut self, t: &str, out: &mut Vec<String>) {
        if t.is_empty() {
            return;
        }
        let index = match self.open {
            Some((i, true)) => i,
            _ => {
                self.close_open(out);
                let i = self.next_block;
                self.next_block += 1;
                self.open = Some((i, true));
                out.push(sse(
                    "content_block_start",
                    json!({"type": "content_block_start", "index": i, "content_block": {"type": "text", "text": ""}}),
                ));
                i
            }
        };
        out.push(sse(
            "content_block_delta",
            json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": t}}),
        ));
    }

    fn tool_call(&mut self, c: &Value, out: &mut Vec<String>) {
        let n = c["index"].as_u64().unwrap_or(0);
        let index = match self.tools.get(&n) {
            Some(i) => *i,
            None => {
                self.close_open(out);
                let i = self.next_block;
                self.next_block += 1;
                self.tools.insert(n, i);
                self.open = Some((i, false));
                let id = c["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(tool_id);
                out.push(sse(
                    "content_block_start",
                    json!({"type": "content_block_start", "index": i,
                           "content_block": {"type": "tool_use", "id": id, "name": c["function"]["name"].as_str().unwrap_or(""), "input": {}}}),
                ));
                i
            }
        };
        if let Some(args) = c["function"]["arguments"].as_str().filter(|a| !a.is_empty()) {
            out.push(sse(
                "content_block_delta",
                json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": args}}),
            ));
        }
    }

    fn data(&mut self, data: &str, out: &mut Vec<String>) {
        if data == "[DONE]" {
            self.finish_into(out);
            return;
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else {
            return;
        };
        if v.get("error").is_some() && v.get("choices").is_none() {
            self.start(None, out);
            self.close_open(out);
            let status = v["error"]["code"].as_u64().unwrap_or(500) as u16;
            let msg = v["error"]["message"].as_str().unwrap_or("the model failed");
            out.push(sse("error", error_body(status, msg)));
            self.finished = true;
            return;
        }
        self.start(v["model"].as_str(), out);
        let choice = &v["choices"][0];
        let delta = &choice["delta"];
        if let Some(t) = delta["content"].as_str() {
            self.text(t, out);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for c in calls {
                self.tool_call(c, out);
            }
        }
        if let Some(f) = choice["finish_reason"].as_str() {
            self.stop = Some(stop_reason(f));
        }
        if v["usage"].is_object() {
            let (i, o) = usage_of(&v["usage"]);
            self.input_tokens = i;
            self.output_tokens = o;
        }
    }

    /// Feed bytes from the upstream stream; returns the Anthropic events they complete.
    pub fn feed(&mut self, chunk: &str) -> Vec<String> {
        let mut out = vec![];
        if self.finished {
            return out;
        }
        self.buf.push_str(chunk);
        while let Some(nl) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=nl).collect();
            if let Some(data) = line.trim_end().strip_prefix("data:") {
                self.data(data.trim_start(), &mut out);
                if self.finished {
                    break;
                }
            }
        }
        out
    }

    /// [`feed`](Self::feed) for bytes off the wire: a multi-byte character cut by a chunk boundary is held back until
    /// its rest arrives.
    pub fn feed_bytes(&mut self, chunk: &[u8]) -> Vec<String> {
        self.raw.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.raw) {
            Ok(_) => self.raw.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            // not UTF-8 at all: take it as it is, rather than stall the stream
            Err(_) => self.raw.len(),
        };
        let bytes: Vec<u8> = self.raw.drain(..valid).collect();
        self.feed(&String::from_utf8_lossy(&bytes))
    }

    fn finish_into(&mut self, out: &mut Vec<String>) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.start(None, out);
        self.close_open(out);
        out.push(sse(
            "message_delta",
            json!({"type": "message_delta", "delta": {"stop_reason": self.stop.unwrap_or("end_turn"), "stop_sequence": null},
                   "usage": {"input_tokens": self.input_tokens, "output_tokens": self.output_tokens}}),
        ));
        out.push(sse("message_stop", json!({"type": "message_stop"})));
    }

    /// The upstream stream ended: close what is open (a stream that ends without `[DONE]` still ends properly).
    pub fn finish(&mut self) -> Vec<String> {
        let mut out = vec![];
        if let Some(rest) = std::mem::take(&mut self.buf).trim().strip_prefix("data:") {
            self.data(rest.trim_start(), &mut out);
        }
        self.finish_into(&mut out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_request_becomes_a_chat_request() {
        let req = to_openai(&json!({
            "model": "qwen", "max_tokens": 300, "temperature": 0.2, "stop_sequences": ["END"],
            "system": [{"type": "text", "text": "Be brief."}, {"type": "text", "text": "No lists."}],
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
                {"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}
            ]
        }))
        .unwrap();
        assert_eq!(req["model"], "qwen");
        assert_eq!(req["max_tokens"], 300);
        assert_eq!(req["stop"], json!(["END"]));
        let m = req["messages"].as_array().unwrap();
        assert_eq!(m[0], json!({"role": "system", "content": "Be brief.\n\nNo lists."}));
        assert_eq!(m[1], json!({"role": "user", "content": "hi"}));
        assert_eq!(m[2], json!({"role": "assistant", "content": "hello"}));
        assert_eq!(m[3], json!({"role": "user", "content": "a\n\nb"}));
        assert!(req.get("stream").is_none());
    }

    #[test]
    fn no_model_means_auto_and_a_stream_asks_for_usage() {
        let req = to_openai(&json!({"messages": [{"role": "user", "content": "x"}], "stream": true})).unwrap();
        assert_eq!(req["model"], "auto");
        assert_eq!(req["stream"], true);
        assert_eq!(req["stream_options"]["include_usage"], true);
    }

    #[test]
    fn a_bad_request_is_refused_with_a_reason() {
        for (body, why) in [
            (json!({}), "at least one message"),
            (json!({"messages": []}), "at least one message"),
            (
                json!({"messages": [{"role": "system", "content": "x"}]}),
                "role must be",
            ),
            (
                json!({"messages": [{"role": "assistant", "content": "x"}]}),
                "at least one user message",
            ),
            (
                json!({"messages": [{"role": "user", "content": [{"type": "image", "source": {"type": "x"}}]}]}),
                "image block",
            ),
        ] {
            let e = to_openai(&body).unwrap_err();
            assert!(e.contains(why), "{body}: {e}");
        }
    }

    #[test]
    fn tools_and_their_results_map_both_ways() {
        let req = to_openai(&json!({
            "model": "m", "max_tokens": 64,
            "tools": [{"name": "fs_read", "description": "read a file", "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}}],
            "tool_choice": {"type": "any"},
            "messages": [
                {"role": "user", "content": "read a.txt"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "hm", "signature": "s"},
                    {"type": "text", "text": "reading"},
                    {"type": "tool_use", "id": "toolu_1", "name": "fs_read", "input": {"path": "a.txt"}}]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": "hello"}]},
                    {"type": "text", "text": "and now?"}]}
            ]
        }))
        .unwrap();
        assert_eq!(req["tools"][0]["function"]["name"], "fs_read");
        assert_eq!(req["tools"][0]["function"]["parameters"]["type"], "object");
        assert_eq!(req["tool_choice"], "required");
        let m = req["messages"].as_array().unwrap();
        assert_eq!(m.len(), 4);
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(m[1]["content"], "reading");
        assert_eq!(m[1]["tool_calls"][0]["id"], "toolu_1");
        // the arguments are a JSON string, as OpenAI has them
        let args: Value =
            serde_json::from_str(m[1]["tool_calls"][0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args, json!({"path": "a.txt"}));
        // the result comes before the rest of its turn
        assert_eq!(
            m[2],
            json!({"role": "tool", "tool_call_id": "toolu_1", "content": "hello"})
        );
        assert_eq!(m[3], json!({"role": "user", "content": "and now?"}));
        // the thinking block is gone
        assert!(!req.to_string().contains("signature"));
    }

    #[test]
    fn a_tool_error_and_the_other_tool_choices() {
        let req = to_openai(&json!({
            "tools": [{"name": "t", "input_schema": {"type": "object"}}],
            "tool_choice": {"type": "tool", "name": "t"},
            "messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "a", "name": "t", "input": {}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": "boom", "is_error": true}]}
            ]
        }))
        .unwrap();
        assert_eq!(
            req["tool_choice"],
            json!({"type": "function", "function": {"name": "t"}})
        );
        let m = req["messages"].as_array().unwrap();
        assert_eq!(m[1]["content"], Value::Null);
        assert_eq!(m[2]["content"], "error: boom");
        assert_eq!(convert_tool_choice(&json!({"type": "auto"})), Some(json!("auto")));
        assert_eq!(convert_tool_choice(&json!({"type": "none"})), Some(json!("none")));
        assert_eq!(convert_tool_choice(&Value::Null), None);
    }

    #[test]
    fn an_image_goes_on_as_a_data_uri() {
        let req = to_openai(&json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "what is this?"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}}]}]}))
        .unwrap();
        let parts = req["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts[0], json!({"type": "text", "text": "what is this?"}));
        assert_eq!(
            parts[1],
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}})
        );
    }

    #[test]
    fn a_reply_is_translated_with_its_stop_reason_and_usage() {
        let r = from_openai(
            &json!({"model": "qwen", "choices": [{"message": {"role": "assistant", "content": "hi there"}, "finish_reason": "length"}],
                    "usage": {"prompt_tokens": 12, "completion_tokens": 3}}),
            "auto",
        );
        assert_eq!(r["type"], "message");
        assert_eq!(r["role"], "assistant");
        assert_eq!(r["model"], "qwen");
        assert_eq!(r["content"], json!([{"type": "text", "text": "hi there"}]));
        assert_eq!(r["stop_reason"], "max_tokens");
        assert_eq!(r["usage"], json!({"input_tokens": 12, "output_tokens": 3}));
        assert!(r["id"].as_str().unwrap().starts_with("msg_"));

        let t = from_openai(
            &json!({"choices": [{"message": {"content": null, "tool_calls": [
                {"id": "call_9", "type": "function", "function": {"name": "fs_read", "arguments": "{\"path\":\"x\"}"}},
                {"type": "function", "function": {"name": "fs_list", "arguments": "not json"}}]}, "finish_reason": "tool_calls"}]}),
            "asked-model",
        );
        assert_eq!(t["model"], "asked-model");
        assert_eq!(t["stop_reason"], "tool_use");
        assert_eq!(
            t["content"][0],
            json!({"type": "tool_use", "id": "call_9", "name": "fs_read", "input": {"path": "x"}})
        );
        assert_eq!(t["content"][1]["input"], json!({}));
        assert!(t["content"][1]["id"].as_str().unwrap().starts_with("toolu_"));
        // nothing said at all: one empty text block, as Anthropic's own empty reply
        let e = from_openai(
            &json!({"choices": [{"message": {"content": ""}, "finish_reason": "stop"}]}),
            "m",
        );
        assert_eq!(e["content"], json!([{"type": "text", "text": ""}]));
    }

    #[test]
    fn errors_have_anthropics_shape() {
        assert_eq!(
            error_body(404, "no such model"),
            json!({"type": "error", "error": {"type": "not_found_error", "message": "no such model"}})
        );
        for (s, t) in [
            (400, "invalid_request_error"),
            (401, "authentication_error"),
            (403, "permission_error"),
            (429, "rate_limit_error"),
            (503, "overloaded_error"),
            (500, "api_error"),
            (502, "api_error"),
        ] {
            assert_eq!(error_type(s), t);
        }
        assert_eq!(
            error_message(br#"{"error": {"code": "x", "message": "the model is busy"}}"#),
            "the model is busy"
        );
        assert_eq!(error_message(br#"{"error": "plain"}"#), "plain");
        assert_eq!(error_message(b"not json"), "not json");
    }

    fn events(out: &[String]) -> Vec<String> {
        out.iter()
            .map(|e| e.lines().next().unwrap().trim_start_matches("event: ").to_string())
            .collect()
    }
    fn data(e: &str) -> Value {
        serde_json::from_str(e.lines().nth(1).unwrap().trim_start_matches("data: ")).unwrap()
    }

    #[test]
    fn a_text_stream_becomes_the_anthropic_event_sequence() {
        let mut c = StreamConv::new("auto");
        let mut all = vec![];
        // the second line is split across two chunks, as a network does
        all.extend(c.feed(
            "data: {\"model\":\"qwen\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"}}]}\n\n",
        ));
        all.extend(c.feed("data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\ndata: {\"choices\":[{\"del"));
        all.extend(c.feed("ta\":{},\"finish_reason\":\"stop\"}]}\n\n"));
        all.extend(c.feed(
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n",
        ));
        assert_eq!(
            events(&all),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
        );
        assert_eq!(data(&all[0])["message"]["model"], "qwen");
        assert_eq!(data(&all[2])["delta"], json!({"type": "text_delta", "text": "Hel"}));
        assert_eq!(data(&all[3])["delta"]["text"], "lo");
        let md = data(&all[5]);
        assert_eq!(md["delta"]["stop_reason"], "end_turn");
        assert_eq!(md["usage"], json!({"input_tokens": 7, "output_tokens": 2}));
        // after the end, nothing more comes, and finish() adds nothing
        assert!(c
            .feed("data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n")
            .is_empty());
        assert!(c.finish().is_empty());
    }

    #[test]
    fn a_tool_call_stream_opens_a_tool_block_after_the_text() {
        let mut c = StreamConv::new("m");
        let mut all = vec![];
        for line in [
            r#"{"choices":[{"delta":{"content":"Let me look."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"fs_read","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        ] {
            all.extend(c.feed(&format!("data: {line}\n\n")));
        }
        all.extend(c.finish());
        assert_eq!(
            events(&all),
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "content_block_start",
                "content_block_delta",
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
        );
        let start = data(&all[4]);
        assert_eq!(start["index"], 1);
        assert_eq!(
            start["content_block"],
            json!({"type": "tool_use", "id": "call_1", "name": "fs_read", "input": {}})
        );
        let json_parts: String = [5, 6]
            .iter()
            .map(|i| data(&all[*i])["delta"]["partial_json"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            serde_json::from_str::<Value>(&json_parts).unwrap(),
            json!({"path": "a"})
        );
        assert_eq!(data(&all[8])["delta"]["stop_reason"], "tool_use");
    }

    #[test]
    fn a_stream_that_just_ends_or_fails_still_ends_properly() {
        // no [DONE]: finish() closes it
        let mut c = StreamConv::new("m");
        let mut all = c.feed("data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n");
        all.extend(c.finish());
        assert_eq!(events(&all).last().unwrap(), "message_stop");
        assert_eq!(events(&all).iter().filter(|e| *e == "message_stop").count(), 1);
        // nothing at all: still a whole, empty message
        let mut c = StreamConv::new("m");
        assert_eq!(events(&c.finish()), ["message_start", "message_delta", "message_stop"]);
        // an error in the stream becomes an error event
        let mut c = StreamConv::new("m");
        let out = c.feed("data: {\"error\":{\"code\":503,\"message\":\"model is loading\"}}\n\n");
        assert_eq!(events(&out), ["message_start", "error"]);
        assert_eq!(
            data(&out[1])["error"],
            json!({"type": "overloaded_error", "message": "model is loading"})
        );
        assert!(c.finish().is_empty());
    }

    #[test]
    fn a_character_cut_by_a_chunk_boundary_is_kept_whole() {
        let line = "data: {\"choices\":[{\"delta\":{\"content\":\"héllo\"}}]}\n\n".as_bytes();
        let cut = line.iter().position(|b| *b == 0xC3).unwrap() + 1; // between the two bytes of "é"
        let mut c = StreamConv::new("m");
        let mut all = c.feed_bytes(&line[..cut]);
        all.extend(c.feed_bytes(&line[cut..]));
        let delta = all
            .iter()
            .find(|e| e.starts_with("event: content_block_delta"))
            .unwrap();
        assert_eq!(data(delta)["delta"]["text"], "héllo");
    }

    #[test]
    fn two_tool_calls_get_two_blocks() {
        let mut c = StreamConv::new("m");
        let mut all = vec![];
        for line in [
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"one","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"b","function":{"name":"two","arguments":"{}"}}]}}]}"#,
        ] {
            all.extend(c.feed(&format!("data: {line}\n\n")));
        }
        all.extend(c.finish());
        let starts: Vec<Value> = all
            .iter()
            .filter(|e| e.starts_with("event: content_block_start"))
            .map(|e| data(e))
            .collect();
        assert_eq!(starts.len(), 2);
        assert_eq!(
            (starts[0]["index"].as_u64(), starts[1]["index"].as_u64()),
            (Some(0), Some(1))
        );
        assert_eq!(starts[1]["content_block"]["name"], "two");
    }
}
