//! OpenAI Chat Completions to and from the internal form (`ir`).

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::ir::{
    effort_for, invalid, joined_text, only, text_of, unsupported, Decoding, Event, Format, Image, Part, Refusal,
    Request, Response, Role, Stop, Tokens, Tool, ToolChoice,
};
use super::policy::Protocol;

/// Read fields, then hints that change no answer (identity, storage, routing tiers).
const REQUEST: &[&str] = &[
    "model",
    "messages",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "max_tokens",
    "max_completion_tokens",
    "temperature",
    "top_p",
    "top_k",
    "stop",
    "reasoning_effort",
    "response_format",
    "stream",
    "stream_options",
    "user",
    "metadata",
    "store",
    "prompt_cache_key",
    "safety_identifier",
    "service_tier",
];

fn content(v: &Value) -> Result<Vec<Part>, Refusal> {
    match v {
        Value::Null => Ok(vec![]),
        Value::String(s) if s.is_empty() => Ok(vec![]),
        Value::String(s) => Ok(vec![Part::Text(s.clone())]),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p["type"].as_str() {
                Some("text") => Ok(Part::Text(text_of(p, "text")?.into())),
                Some("image_url") => Ok(Part::Image(Image::from_url(text_of(&p["image_url"], "url")?))),
                other => Err(unsupported(format!("content part \"{}\"", other.unwrap_or("?")))),
            })
            .collect(),
        _ => Err(invalid("content must be text or a list of parts")),
    }
}

pub fn parse_request(body: &Value) -> Result<Request, Refusal> {
    let mut known = REQUEST.to_vec();
    // settings at the value that changes nothing
    for (key, idle) in [("n", 1.0), ("presence_penalty", 0.0), ("frequency_penalty", 0.0)] {
        if body[key].as_f64() == Some(idle) {
            known.push(key);
        }
    }
    if body["logprobs"] == false {
        known.push("logprobs");
    }
    only(body, &known, "")?;
    let mut r = Request {
        model: body["model"].as_str().unwrap_or("").into(),
        max_tokens: body["max_completion_tokens"].as_u64().or(body["max_tokens"].as_u64()),
        temperature: body["temperature"].as_f64(),
        top_p: body["top_p"].as_f64(),
        top_k: body["top_k"].as_u64(),
        effort: body["reasoning_effort"].as_str().map(str::to_string),
        parallel_tools: body["parallel_tool_calls"].as_bool(),
        stream: body["stream"] == true,
        ..Request::default()
    };
    r.stop = match &body["stop"] {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => vec![],
    };
    for m in body["messages"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid("messages: at least one message is required"))?
    {
        only(
            m,
            &["role", "content", "tool_calls", "tool_call_id", "name"],
            "messages.",
        )?;
        let mut parts = content(&m["content"])?;
        match m["role"].as_str() {
            Some("system" | "developer") => r.push(Role::System, parts),
            Some("user") => r.push(Role::User, parts),
            Some("assistant") => {
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    parts.push(Part::ToolCall {
                        id: text_of(c, "id")?.into(),
                        name: text_of(&c["function"], "name")?.into(),
                        arguments: c["function"]["arguments"].as_str().unwrap_or("{}").into(),
                    });
                }
                r.push(Role::Assistant, parts);
            }
            Some("tool") => {
                let id = text_of(m, "tool_call_id")?.into();
                let result = Part::ToolResult {
                    id,
                    parts,
                    is_error: false,
                };
                r.push(Role::User, vec![result]);
            }
            other => return Err(unsupported(format!("message role \"{}\"", other.unwrap_or("")))),
        }
    }
    for t in body["tools"].as_array().into_iter().flatten() {
        if t["type"] != "function" {
            return Err(unsupported(format!("tool type {}", t["type"])));
        }
        let f = &t["function"];
        r.tools.push(Tool {
            name: text_of(f, "name")?.into(),
            description: f["description"].as_str().map(str::to_string),
            schema: f["parameters"].clone(),
            strict: f["strict"] == true,
        });
    }
    r.tool_choice = match &body["tool_choice"] {
        Value::Null => None,
        Value::String(s) if s == "auto" => Some(ToolChoice::Auto),
        Value::String(s) if s == "required" => Some(ToolChoice::Required),
        Value::String(s) if s == "none" => Some(ToolChoice::None),
        c if c["type"] == "function" => Some(ToolChoice::Named(text_of(&c["function"], "name")?.into())),
        c => return Err(unsupported(format!("tool_choice {c}"))),
    };
    let format = &body["response_format"];
    r.format = match format["type"].as_str() {
        None | Some("text") => None,
        Some("json_object") => Some(Format::JsonObject),
        Some("json_schema") => {
            let s = &format["json_schema"];
            Some(Format::Schema {
                name: s["name"].as_str().unwrap_or("response").into(),
                schema: s["schema"].clone(),
                strict: s["strict"] == true,
            })
        }
        Some(other) => return Err(unsupported(format!("response_format \"{other}\""))),
    };
    Ok(r)
}

fn content_json(parts: &[Part]) -> Result<Value, Refusal> {
    if parts.iter().all(|p| matches!(p, Part::Text(_))) {
        return Ok(json!(joined_text(parts, "content")?));
    }
    parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => Ok(json!({"type": "text", "text": t})),
            Part::Image(i) => Ok(json!({"type": "image_url", "image_url": {"url": i.url()}})),
            _ => Err(unsupported("a tool call or result outside its turn")),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::from)
}

pub fn build_request(r: &Request) -> Result<Value, Refusal> {
    let mut messages: Vec<Value> = vec![];
    for m in &r.messages {
        let mut rest = vec![];
        let mut calls = vec![];
        for p in &m.parts {
            match p {
                // results go first: they answer the turn before
                Part::ToolResult { id, parts, is_error } => {
                    let text = joined_text(parts, "a tool result")?;
                    let text = if *is_error { format!("error: {text}") } else { text };
                    messages.push(json!({"role": "tool", "tool_call_id": id, "content": text}));
                }
                Part::ToolCall { id, name, arguments } => calls.push(json!({"id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments}})),
                p => rest.push(p.clone()),
            }
        }
        if rest.is_empty() && calls.is_empty() {
            continue;
        }
        let role = match m.role {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        let body = if rest.is_empty() {
            Value::Null
        } else {
            content_json(&rest)?
        };
        let mut msg = json!({"role": role, "content": body});
        if !calls.is_empty() {
            msg["tool_calls"] = json!(calls);
        }
        messages.push(msg);
    }
    let mut out = Map::new();
    out.insert("model".into(), json!(r.model));
    out.insert("messages".into(), json!(messages));
    if !r.tools.is_empty() {
        let tools: Vec<Value> = r
            .tools
            .iter()
            .map(|t| {
                let mut f = json!({"name": t.name,
                    "parameters": if t.schema.is_object() { t.schema.clone() } else { json!({"type": "object", "properties": {}}) }});
                if let Some(d) = &t.description {
                    f["description"] = json!(d);
                }
                if t.strict {
                    f["strict"] = json!(true);
                }
                json!({"type": "function", "function": f})
            })
            .collect();
        out.insert("tools".into(), json!(tools));
    }
    let choice = r.tool_choice.as_ref().map(|c| match c {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::Required => json!("required"),
        ToolChoice::None => json!("none"),
        ToolChoice::Named(n) => json!({"type": "function", "function": {"name": n}}),
    });
    let effort = r
        .effort
        .as_deref()
        .map(|e| effort_for(e, Protocol::OpenaiChat))
        .transpose()?;
    let format = r.format.as_ref().map(|f| match f {
        Format::JsonObject => json!({"type": "json_object"}),
        Format::Schema { name, schema, strict } => {
            json!({"type": "json_schema", "json_schema": {"name": name, "schema": schema, "strict": strict}})
        }
    });
    for (key, value) in [
        ("tool_choice", choice),
        ("parallel_tool_calls", r.parallel_tools.map(Value::from)),
        ("max_tokens", r.max_tokens.map(Value::from)),
        ("temperature", r.temperature.map(Value::from)),
        ("top_p", r.top_p.map(Value::from)),
        ("top_k", r.top_k.map(Value::from)),
        ("reasoning_effort", effort.map(Value::from)),
        ("response_format", format),
    ] {
        if let Some(v) = value {
            out.insert(key.into(), v);
        }
    }
    if !r.stop.is_empty() {
        out.insert("stop".into(), json!(r.stop));
    }
    if r.stream {
        out.insert("stream".into(), json!(true));
        out.insert("stream_options".into(), json!({"include_usage": true}));
    }
    Ok(Value::Object(out))
}

pub fn usage(u: &Value) -> Tokens {
    Tokens {
        input: u["prompt_tokens"].as_u64(),
        output: u["completion_tokens"].as_u64(),
        cached: u["prompt_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
        cache_write: 0,
        reasoning: u["completion_tokens_details"]["reasoning_tokens"].as_u64(),
        cost_usd: u["cost"].as_f64(),
    }
}

fn stop(finish: &str) -> Stop {
    match finish {
        "length" => Stop::MaxTokens,
        "tool_calls" | "function_call" => Stop::ToolUse,
        "content_filter" => Stop::Refusal,
        _ => Stop::End,
    }
}

fn finish_reason(stop: Stop) -> &'static str {
    match stop {
        Stop::End => "stop",
        Stop::MaxTokens => "length",
        Stop::ToolUse => "tool_calls",
        Stop::Refusal => "content_filter",
    }
}

pub fn parse_response(v: &Value) -> Result<Response, Refusal> {
    let choice = &v["choices"][0];
    let msg = &choice["message"];
    if !msg.is_object() {
        return Err(invalid("the answer holds no message"));
    }
    let mut parts = content(&msg["content"])?;
    for c in msg["tool_calls"].as_array().into_iter().flatten() {
        parts.push(Part::ToolCall {
            id: c["id"].as_str().unwrap_or("").into(),
            name: c["function"]["name"].as_str().unwrap_or("").into(),
            arguments: c["function"]["arguments"].as_str().unwrap_or("").into(),
        });
    }
    Ok(Response {
        model: v["model"].as_str().unwrap_or("").into(),
        parts,
        stop: stop(choice["finish_reason"].as_str().unwrap_or("stop")),
        usage: usage(&v["usage"]),
    })
}

fn usage_json(t: &Tokens) -> Value {
    let (i, o) = (t.input.unwrap_or(0), t.output.unwrap_or(0));
    let mut u = json!({"prompt_tokens": i, "completion_tokens": o, "total_tokens": i + o});
    if t.cached > 0 {
        u["prompt_tokens_details"] = json!({"cached_tokens": t.cached});
    }
    if let Some(r) = t.reasoning {
        u["completion_tokens_details"] = json!({"reasoning_tokens": r});
    }
    u
}

fn id() -> String {
    format!("chatcmpl-{}", uuid::Uuid::new_v4().simple())
}

pub fn build_response(r: &Response) -> Value {
    let mut text = String::new();
    let mut calls = vec![];
    for p in &r.parts {
        match p {
            Part::Text(t) => text.push_str(t),
            Part::ToolCall { id, name, arguments } => calls.push(json!({"id": id, "type": "function",
                "function": {"name": name, "arguments": if arguments.is_empty() { "{}" } else { arguments }}})),
            _ => {}
        }
    }
    let mut msg = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        msg["tool_calls"] = json!(calls);
    }
    json!({"id": id(), "object": "chat.completion", "created": chrono::Utc::now().timestamp(), "model": r.model,
           "choices": [{"index": 0, "message": msg, "finish_reason": finish_reason(r.stop)}], "usage": usage_json(&r.usage)})
}

/// The events one `data:` payload of a chat stream completes.
pub fn decode(data: &str, d: &mut Decoding, out: &mut Vec<Event>) {
    if data == "[DONE]" {
        out.push(Event::Done);
        return;
    }
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return;
    };
    if !v["error"].is_null() {
        out.push(Event::Error(
            v["error"]["message"].as_str().unwrap_or("the model failed").into(),
        ));
        return;
    }
    d.start(v["model"].as_str().unwrap_or(""), out);
    let choice = &v["choices"][0];
    let delta = &choice["delta"];
    if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
        out.push(Event::Text(t.into()));
    }
    for c in delta["tool_calls"].as_array().into_iter().flatten() {
        let key = c["index"].as_u64().unwrap_or(0);
        if let Entry::Vacant(e) = d.tools.entry(key) {
            e.insert(false);
            out.push(Event::ToolStart {
                key,
                id: c["id"].as_str().unwrap_or("").into(),
                name: c["function"]["name"].as_str().unwrap_or("").into(),
            });
        }
        d.args(key, c["function"]["arguments"].as_str().unwrap_or(""), out);
    }
    if let Some(f) = choice["finish_reason"].as_str() {
        out.push(Event::Stop(stop(f)));
    }
    if v["usage"].is_object() {
        out.push(Event::Usage(usage(&v["usage"])));
    }
}

/// Writes the internal events as a chat stream.
pub struct Encoder {
    id: String,
    model: String,
    include_usage: bool,
    started: bool,
    finished: bool,
    tools: BTreeMap<u64, usize>,
    stop: Stop,
    usage: Tokens,
}

impl Encoder {
    pub fn new(model: &str, include_usage: bool) -> Self {
        Self {
            id: id(),
            model: model.into(),
            include_usage,
            started: false,
            finished: false,
            tools: BTreeMap::new(),
            stop: Stop::End,
            usage: Tokens::default(),
        }
    }

    fn chunk(&self, delta: Value, finish: Value) -> String {
        let c = json!({"id": self.id, "object": "chat.completion.chunk", "model": self.model,
                       "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
        format!("data: {c}\n\n")
    }

    fn start(&mut self) -> String {
        if self.started {
            return String::new();
        }
        self.started = true;
        self.chunk(json!({"role": "assistant"}), Value::Null)
    }

    pub fn event(&mut self, e: &Event) -> String {
        if self.finished {
            return String::new();
        }
        match e {
            Event::Start(model) => {
                if !model.is_empty() {
                    self.model = model.clone();
                }
                self.start()
            }
            Event::Text(t) => self.start() + &self.chunk(json!({"content": t}), Value::Null),
            Event::ToolStart { key, id, name } => {
                let n = self.tools.len();
                self.tools.insert(*key, n);
                let call =
                    json!({"index": n, "id": id, "type": "function", "function": {"name": name, "arguments": ""}});
                self.start() + &self.chunk(json!({"tool_calls": [call]}), Value::Null)
            }
            Event::ToolArgs { key, delta } => match self.tools.get(key) {
                Some(n) => self.chunk(
                    json!({"tool_calls": [{"index": n, "function": {"arguments": delta}}]}),
                    Value::Null,
                ),
                None => String::new(),
            },
            Event::Stop(s) => {
                self.stop = *s;
                String::new()
            }
            Event::Usage(u) => {
                self.usage.merge(u);
                String::new()
            }
            Event::Error(message) => {
                self.finished = true;
                format!(
                    "data: {}\n\n",
                    json!({"error": {"message": message, "type": "provider_error", "code": 502}})
                )
            }
            Event::Done => self.finish(),
        }
    }

    pub fn finish(&mut self) -> String {
        if self.finished {
            return String::new();
        }
        let mut out = self.start();
        self.finished = true;
        out.push_str(&self.chunk(json!({}), json!(finish_reason(self.stop))));
        if self.include_usage {
            let u = json!({"id": self.id, "object": "chat.completion.chunk", "model": self.model, "choices": [],
                           "usage": usage_json(&self.usage)});
            out.push_str(&format!("data: {u}\n\n"));
        }
        out.push_str("data: [DONE]\n\n");
        out
    }
}
