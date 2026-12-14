//! Anthropic Messages to and from the internal form (`ir`). The stream to a Messages client is written by
//! `anthropic_api::StreamConv` from the chat encoder's chunks, so there is one writer of those events.

use serde_json::{json, Map, Value};

use super::ir::{
    budget_effort, effort_for, invalid, only, text_of, unsupported, Decoding, Event, Format, Image, Part, Refusal,
    Request, Response, Role, Stop, Tokens, Tool, ToolChoice,
};
use super::policy::Protocol;

/// Read fields, then hints that change no answer (identity, routing tiers, cache and context upkeep).
const REQUEST: &[&str] = &[
    "model",
    "messages",
    "system",
    "max_tokens",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
    "tools",
    "tool_choice",
    "stream",
    "thinking",
    "output_config",
    "metadata",
    "service_tier",
    "cache_control",
    "context_management",
];

/// Messages needs a limit; a request from another protocol may name none.
const DEFAULT_MAX_TOKENS: u64 = 8192;

fn block(b: &Value) -> Result<Part, Refusal> {
    match b["type"].as_str() {
        Some("text") => {
            if b["citations"].as_array().is_some_and(|c| !c.is_empty()) {
                return Err(unsupported("citations"));
            }
            only(b, &["type", "text", "cache_control", "citations"], "text.")?;
            Ok(Part::Text(text_of(b, "text")?.into()))
        }
        Some("image") => {
            only(b, &["type", "source", "cache_control"], "image.")?;
            let s = &b["source"];
            Ok(Part::Image(match s["type"].as_str() {
                Some("base64") => Image::Data {
                    media_type: text_of(s, "media_type")?.into(),
                    data: text_of(s, "data")?.into(),
                },
                Some("url") => Image::Url(text_of(s, "url")?.into()),
                _ => return Err(unsupported("an image source other than base64 or url")),
            }))
        }
        Some("tool_use") => {
            only(
                b,
                &["type", "id", "name", "input", "cache_control", "caller"],
                "tool_use.",
            )?;
            Ok(Part::ToolCall {
                id: text_of(b, "id")?.into(),
                name: text_of(b, "name")?.into(),
                arguments: b["input"].to_string(),
            })
        }
        Some("tool_result") => {
            only(
                b,
                &["type", "tool_use_id", "content", "is_error", "cache_control"],
                "tool_result.",
            )?;
            Ok(Part::ToolResult {
                id: text_of(b, "tool_use_id")?.into(),
                parts: content(&b["content"])?,
                is_error: b["is_error"] == true,
            })
        }
        other => Err(unsupported(format!("content block \"{}\"", other.unwrap_or("?")))),
    }
}

fn content(v: &Value) -> Result<Vec<Part>, Refusal> {
    match v {
        Value::Null => Ok(vec![]),
        Value::String(s) if s.is_empty() => Ok(vec![]),
        Value::String(s) => Ok(vec![Part::Text(s.clone())]),
        Value::Array(blocks) => blocks.iter().map(block).collect(),
        _ => Err(invalid("content must be text or a list of blocks")),
    }
}

pub fn parse_request(body: &Value) -> Result<Request, Refusal> {
    only(body, REQUEST, "")?;
    let mut r = Request {
        model: body["model"].as_str().unwrap_or("").into(),
        max_tokens: body["max_tokens"].as_u64(),
        temperature: body["temperature"].as_f64(),
        top_p: body["top_p"].as_f64(),
        top_k: body["top_k"].as_u64(),
        stream: body["stream"] == true,
        ..Request::default()
    };
    r.stop = body["stop_sequences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    r.push(Role::System, content(&body["system"])?);
    for m in body["messages"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid("messages: at least one message is required"))?
    {
        let role = match m["role"].as_str() {
            Some("user") => Role::User,
            Some("assistant") => Role::Assistant,
            Some("system") => Role::System,
            other => return Err(unsupported(format!("message role \"{}\"", other.unwrap_or("")))),
        };
        r.push(role, content(&m["content"])?);
    }
    for t in body["tools"].as_array().into_iter().flatten() {
        if !(t["type"].is_null() || t["type"] == "custom") {
            return Err(unsupported(format!("tool type {}", t["type"])));
        }
        only(
            t,
            &[
                "type",
                "name",
                "description",
                "input_schema",
                "strict",
                "cache_control",
                "eager_input_streaming",
            ],
            "tools.",
        )?;
        r.tools.push(Tool {
            name: text_of(t, "name")?.into(),
            description: t["description"].as_str().map(str::to_string),
            schema: t["input_schema"].clone(),
            strict: t["strict"] == true,
        });
    }
    let choice = &body["tool_choice"];
    r.tool_choice = match choice["type"].as_str() {
        None => None,
        Some("auto") => Some(ToolChoice::Auto),
        Some("any") => Some(ToolChoice::Required),
        Some("none") => Some(ToolChoice::None),
        Some("tool") => Some(ToolChoice::Named(text_of(choice, "name")?.into())),
        Some(other) => return Err(unsupported(format!("tool_choice \"{other}\""))),
    };
    if choice["disable_parallel_tool_use"] == true {
        r.parallel_tools = Some(false);
    }
    let output = &body["output_config"];
    only(output, &["effort", "format"], "output_config.")?;
    let thinking = &body["thinking"];
    if !matches!(
        thinking["type"].as_str(),
        None | Some("enabled" | "adaptive" | "disabled")
    ) {
        return Err(unsupported("thinking.type"));
    }
    r.effort = match output["effort"].as_str() {
        Some(e) => Some(e.into()),
        // a budget is an effort elsewhere; "adaptive" leaves it to the model, which is every target's default
        None => thinking["budget_tokens"].as_u64().map(|n| budget_effort(n).into()),
    };
    let format = &output["format"];
    r.format = match format["type"].as_str() {
        None => None,
        Some("json_schema") => Some(Format::Schema {
            name: "response".into(),
            schema: format["schema"].clone(),
            strict: true,
        }),
        Some(other) => return Err(unsupported(format!("output_config.format \"{other}\""))),
    };
    Ok(r)
}

fn block_json(p: &Part) -> Result<Value, Refusal> {
    Ok(match p {
        Part::Text(t) => json!({"type": "text", "text": t}),
        Part::Image(Image::Data { media_type, data }) => {
            json!({"type": "image", "source": {"type": "base64", "media_type": media_type, "data": data}})
        }
        Part::Image(Image::Url(url)) => json!({"type": "image", "source": {"type": "url", "url": url}}),
        Part::ToolCall { id, name, arguments } => {
            let input = match arguments.trim() {
                "" => json!({}),
                a => serde_json::from_str(a).map_err(|_| invalid("a tool call's arguments are not JSON"))?,
            };
            json!({"type": "tool_use", "id": id, "name": name, "input": input})
        }
        Part::ToolResult { id, parts, is_error } => {
            let content = parts.iter().map(block_json).collect::<Result<Vec<_>, _>>()?;
            let mut b = json!({"type": "tool_result", "tool_use_id": id, "content": content});
            if *is_error {
                b["is_error"] = json!(true);
            }
            b
        }
    })
}

pub fn build_request(r: &Request) -> Result<Value, Refusal> {
    let mut system: Vec<Value> = vec![];
    // consecutive turns of one side are one message: tool results must sit together
    let mut messages: Vec<(&str, Vec<Value>)> = vec![];
    for m in &r.messages {
        let blocks = m.parts.iter().map(block_json).collect::<Result<Vec<_>, _>>()?;
        let role = match m.role {
            Role::System => {
                system.extend(blocks);
                continue;
            }
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        match messages.last_mut() {
            Some((last, content)) if *last == role => content.extend(blocks),
            _ => messages.push((role, blocks)),
        }
    }
    let messages: Vec<Value> = messages
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    let mut out = Map::new();
    out.insert("model".into(), json!(r.model));
    out.insert("max_tokens".into(), json!(r.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS)));
    out.insert("messages".into(), json!(messages));
    if !system.is_empty() {
        out.insert("system".into(), json!(system));
    }
    if !r.tools.is_empty() {
        let tools: Vec<Value> = r
            .tools
            .iter()
            .map(|t| {
                let mut tool = json!({"name": t.name,
                    "input_schema": if t.schema.is_object() { t.schema.clone() } else { json!({"type": "object", "properties": {}}) }});
                if let Some(d) = &t.description {
                    tool["description"] = json!(d);
                }
                if t.strict {
                    tool["strict"] = json!(true);
                }
                tool
            })
            .collect();
        out.insert("tools".into(), json!(tools));
    }
    let single = r.parallel_tools == Some(false) && !r.tools.is_empty();
    if let Some(c) = r.tool_choice.clone().or(single.then_some(ToolChoice::Auto)) {
        let mut choice = match c {
            ToolChoice::Auto => json!({"type": "auto"}),
            ToolChoice::Required => json!({"type": "any"}),
            ToolChoice::None => json!({"type": "none"}),
            ToolChoice::Named(n) => json!({"type": "tool", "name": n}),
        };
        if single && choice["type"] != "none" {
            choice["disable_parallel_tool_use"] = json!(true);
        }
        out.insert("tool_choice".into(), choice);
    }
    if let Some(t) = r.temperature {
        if t > 1.0 {
            return Err(unsupported("temperature above 1"));
        }
        out.insert("temperature".into(), json!(t));
    }
    if let Some(p) = r.top_p {
        out.insert("top_p".into(), json!(p));
    }
    if let Some(k) = r.top_k {
        out.insert("top_k".into(), json!(k));
    }
    if !r.stop.is_empty() {
        out.insert("stop_sequences".into(), json!(r.stop));
    }
    let mut output = Map::new();
    if let Some(e) = &r.effort {
        output.insert("effort".into(), json!(effort_for(e, Protocol::AnthropicMessages)?));
    }
    match &r.format {
        None => {}
        Some(Format::JsonObject) => return Err(unsupported("response_format \"json_object\"")),
        Some(Format::Schema { schema, .. }) => {
            output.insert("format".into(), json!({"type": "json_schema", "schema": schema}));
        }
    }
    if !output.is_empty() {
        out.insert("output_config".into(), Value::Object(output));
    }
    if r.stream {
        out.insert("stream".into(), json!(true));
    }
    Ok(Value::Object(out))
}

/// Anthropic counts the cached part of a prompt apart from `input_tokens`.
pub fn usage(u: &Value) -> Tokens {
    let cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
    let cache_write = u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    Tokens {
        input: u["input_tokens"].as_u64().map(|i| i + cached + cache_write),
        output: u["output_tokens"].as_u64(),
        cached,
        cache_write,
        reasoning: u["output_tokens_details"]["thinking_tokens"].as_u64(),
        cost_usd: None,
    }
}

/// The `usage` object a Messages client gets.
pub fn usage_json(t: &Tokens) -> Value {
    json!({"input_tokens": t.input.unwrap_or(0).saturating_sub(t.cached + t.cache_write),
           "output_tokens": t.output.unwrap_or(0),
           "cache_read_input_tokens": t.cached, "cache_creation_input_tokens": t.cache_write})
}

fn stop(reason: &str) -> Stop {
    match reason {
        "max_tokens" | "model_context_window_exceeded" => Stop::MaxTokens,
        "tool_use" => Stop::ToolUse,
        "refusal" => Stop::Refusal,
        _ => Stop::End,
    }
}

pub fn parse_response(v: &Value) -> Result<Response, Refusal> {
    let blocks = v["content"]
        .as_array()
        .ok_or_else(|| invalid("the answer holds no content"))?;
    let mut parts = vec![];
    for b in blocks {
        match b["type"].as_str() {
            Some("text") => parts.push(Part::Text(b["text"].as_str().unwrap_or("").into())),
            Some("tool_use") => parts.push(Part::ToolCall {
                id: b["id"].as_str().unwrap_or("").into(),
                name: b["name"].as_str().unwrap_or("").into(),
                arguments: b["input"].to_string(),
            }),
            // reasoning could not be replayed by a client of another protocol
            _ => {}
        }
    }
    Ok(Response {
        model: v["model"].as_str().unwrap_or("").into(),
        parts,
        stop: stop(v["stop_reason"].as_str().unwrap_or("end_turn")),
        usage: usage(&v["usage"]),
    })
}

/// The events one `data:` payload of a Messages stream completes.
pub fn decode(data: &str, d: &mut Decoding, out: &mut Vec<Event>) {
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return;
    };
    let index = v["index"].as_u64().unwrap_or(0);
    match v["type"].as_str() {
        Some("message_start") => {
            d.start(v["message"]["model"].as_str().unwrap_or(""), out);
            out.push(Event::Usage(usage(&v["message"]["usage"])));
        }
        Some("content_block_start") if v["content_block"]["type"] == "tool_use" => {
            let b = &v["content_block"];
            d.tools.insert(index, false);
            out.push(Event::ToolStart {
                key: index,
                id: b["id"].as_str().unwrap_or("").into(),
                name: b["name"].as_str().unwrap_or("").into(),
            });
        }
        Some("content_block_delta") => {
            let delta = &v["delta"];
            if let Some(t) = delta["text"].as_str().filter(|t| !t.is_empty()) {
                out.push(Event::Text(t.into()));
            }
            d.args(index, delta["partial_json"].as_str().unwrap_or(""), out);
        }
        Some("message_delta") => {
            if let Some(r) = v["delta"]["stop_reason"].as_str() {
                out.push(Event::Stop(stop(r)));
            }
            out.push(Event::Usage(usage(&v["usage"])));
        }
        Some("message_stop") => out.push(Event::Done),
        Some("error") => out.push(Event::Error(
            v["error"]["message"].as_str().unwrap_or("the model failed").into(),
        )),
        _ => {}
    }
}
