//! OpenAI Responses to and from the internal form (`ir`).

use serde_json::{json, Map, Value};

use super::ir::{
    effort_for, invalid, joined_text, only, text_of, unsupported, Decoding, Event, Format, Image, Part, Refusal,
    Request, Response, Role, Stop, Tokens, Tool, ToolChoice,
};
use super::policy::Protocol;

/// Read fields, then hints that change no answer (identity, storage, routing tiers).
const REQUEST: &[&str] = &[
    "model",
    "input",
    "instructions",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "max_output_tokens",
    "temperature",
    "top_p",
    "reasoning",
    "text",
    "stream",
    "store",
    "include",
    "prompt_cache_key",
    "safety_identifier",
    "user",
    "metadata",
    "client_metadata",
    "service_tier",
];

fn part(p: &Value) -> Result<Part, Refusal> {
    match p["type"].as_str() {
        Some("input_text" | "output_text" | "text") => Ok(Part::Text(text_of(p, "text")?.into())),
        Some("input_image") => Ok(Part::Image(Image::from_url(text_of(p, "image_url")?))),
        other => Err(unsupported(format!("content part \"{}\"", other.unwrap_or("?")))),
    }
}

fn content(v: &Value) -> Result<Vec<Part>, Refusal> {
    match v {
        Value::Null => Ok(vec![]),
        Value::String(s) if s.is_empty() => Ok(vec![]),
        Value::String(s) => Ok(vec![Part::Text(s.clone())]),
        Value::Array(parts) => parts.iter().map(part).collect(),
        _ => Err(invalid("content must be text or a list of parts")),
    }
}

fn item(v: &Value, r: &mut Request) -> Result<(), Refusal> {
    match v["type"].as_str() {
        None | Some("message") => {
            let role = match v["role"].as_str() {
                Some("system" | "developer") => Role::System,
                Some("user") => Role::User,
                Some("assistant") => Role::Assistant,
                other => return Err(unsupported(format!("message role \"{}\"", other.unwrap_or("")))),
            };
            r.push(role, content(&v["content"])?);
        }
        Some("function_call") => {
            let call = Part::ToolCall {
                id: text_of(v, "call_id")?.into(),
                name: text_of(v, "name")?.into(),
                arguments: v["arguments"].as_str().unwrap_or("{}").into(),
            };
            // the calls of one turn are one assistant message
            match r.messages.last_mut() {
                Some(m) if m.role == Role::Assistant => m.parts.push(call),
                _ => r.push(Role::Assistant, vec![call]),
            }
        }
        Some("function_call_output") => {
            let result = Part::ToolResult {
                id: text_of(v, "call_id")?.into(),
                parts: content(&v["output"])?,
                is_error: false,
            };
            r.push(Role::User, vec![result]);
        }
        Some(other) => return Err(unsupported(format!("input item \"{other}\""))),
    }
    Ok(())
}

pub fn parse_request(body: &Value) -> Result<Request, Refusal> {
    let mut known = REQUEST.to_vec();
    if body["truncation"] == "disabled" {
        known.push("truncation");
    }
    if body["background"] == false {
        known.push("background");
    }
    only(body, &known, "")?;
    let mut r = Request {
        model: body["model"].as_str().unwrap_or("").into(),
        max_tokens: body["max_output_tokens"].as_u64(),
        temperature: body["temperature"].as_f64(),
        top_p: body["top_p"].as_f64(),
        parallel_tools: body["parallel_tool_calls"].as_bool(),
        stream: body["stream"] == true,
        ..Request::default()
    };
    if let Some(i) = body["instructions"].as_str().filter(|i| !i.is_empty()) {
        r.push(Role::System, vec![Part::Text(i.into())]);
    }
    match &body["input"] {
        Value::String(s) => r.push(Role::User, vec![Part::Text(s.clone())]),
        Value::Array(items) => {
            for i in items {
                item(i, &mut r)?;
            }
        }
        _ => return Err(invalid("input must be text or a list of items")),
    }
    for t in body["tools"].as_array().into_iter().flatten() {
        if t["type"] != "function" {
            return Err(unsupported(format!("tool type {}", t["type"])));
        }
        only(t, &["type", "name", "description", "parameters", "strict"], "tools.")?;
        r.tools.push(Tool {
            name: text_of(t, "name")?.into(),
            description: t["description"].as_str().map(str::to_string),
            schema: t["parameters"].clone(),
            strict: t["strict"] == true,
        });
    }
    r.tool_choice = match &body["tool_choice"] {
        Value::Null => None,
        Value::String(s) if s == "auto" => Some(ToolChoice::Auto),
        Value::String(s) if s == "required" => Some(ToolChoice::Required),
        Value::String(s) if s == "none" => Some(ToolChoice::None),
        c if c["type"] == "function" => Some(ToolChoice::Named(text_of(c, "name")?.into())),
        c => return Err(unsupported(format!("tool_choice {c}"))),
    };
    only(&body["reasoning"], &["effort", "summary"], "reasoning.")?;
    r.effort = body["reasoning"]["effort"].as_str().map(str::to_string);
    only(&body["text"], &["format"], "text.")?;
    let format = &body["text"]["format"];
    r.format = match format["type"].as_str() {
        None | Some("text") => None,
        Some("json_object") => Some(Format::JsonObject),
        Some("json_schema") => Some(Format::Schema {
            name: format["name"].as_str().unwrap_or("response").into(),
            schema: format["schema"].clone(),
            strict: format["strict"] == true,
        }),
        Some(other) => return Err(unsupported(format!("text.format \"{other}\""))),
    };
    Ok(r)
}

pub fn build_request(r: &Request) -> Result<Value, Refusal> {
    if r.top_k.is_some() {
        return Err(unsupported("top_k"));
    }
    if !r.stop.is_empty() {
        return Err(unsupported("stop sequences"));
    }
    let mut input: Vec<Value> = vec![];
    for m in &r.messages {
        let (role, text_type) = match m.role {
            Role::System => ("system", "input_text"),
            Role::User => ("user", "input_text"),
            Role::Assistant => ("assistant", "output_text"),
        };
        let mut content = vec![];
        let mut calls = vec![];
        for p in &m.parts {
            match p {
                Part::Text(t) => content.push(json!({"type": text_type, "text": t})),
                Part::Image(i) => content.push(json!({"type": "input_image", "image_url": i.url()})),
                Part::ToolCall { id, name, arguments } => {
                    calls.push(json!({"type": "function_call", "call_id": id, "name": name, "arguments": arguments}))
                }
                Part::ToolResult { id, parts, is_error } => {
                    let text = joined_text(parts, "a tool result")?;
                    let text = if *is_error { format!("error: {text}") } else { text };
                    input.push(json!({"type": "function_call_output", "call_id": id, "output": text}));
                }
            }
        }
        if !content.is_empty() {
            input.push(json!({"type": "message", "role": role, "content": content}));
        }
        input.extend(calls);
    }
    let mut out = Map::new();
    out.insert("model".into(), json!(r.model));
    out.insert("input".into(), json!(input));
    // the provider keeps no copy of the conversation
    out.insert("store".into(), json!(false));
    if !r.tools.is_empty() {
        let tools: Vec<Value> = r
            .tools
            .iter()
            .map(|t| {
                // this API is strict unless told otherwise
                let mut tool = json!({"type": "function", "name": t.name, "strict": t.strict,
                    "parameters": if t.schema.is_object() { t.schema.clone() } else { json!({"type": "object", "properties": {}}) }});
                if let Some(d) = &t.description {
                    tool["description"] = json!(d);
                }
                tool
            })
            .collect();
        out.insert("tools".into(), json!(tools));
    }
    let choice = r.tool_choice.as_ref().map(|c| match c {
        ToolChoice::Auto => json!("auto"),
        ToolChoice::Required => json!("required"),
        ToolChoice::None => json!("none"),
        ToolChoice::Named(n) => json!({"type": "function", "name": n}),
    });
    let effort = r
        .effort
        .as_deref()
        .map(|e| effort_for(e, Protocol::OpenaiResponses))
        .transpose()?;
    let format = r.format.as_ref().map(|f| match f {
        Format::JsonObject => json!({"format": {"type": "json_object"}}),
        Format::Schema { name, schema, strict } => {
            json!({"format": {"type": "json_schema", "name": name, "schema": schema, "strict": strict}})
        }
    });
    for (key, value) in [
        ("tool_choice", choice),
        ("parallel_tool_calls", r.parallel_tools.map(Value::from)),
        ("max_output_tokens", r.max_tokens.map(Value::from)),
        ("temperature", r.temperature.map(Value::from)),
        ("top_p", r.top_p.map(Value::from)),
        ("reasoning", effort.map(|e| json!({"effort": e}))),
        ("text", format),
    ] {
        if let Some(v) = value {
            out.insert(key.into(), v);
        }
    }
    if r.stream {
        out.insert("stream".into(), json!(true));
    }
    Ok(Value::Object(out))
}

pub fn usage(u: &Value) -> Tokens {
    Tokens {
        input: u["input_tokens"].as_u64(),
        output: u["output_tokens"].as_u64(),
        cached: u["input_tokens_details"]["cached_tokens"].as_u64().unwrap_or(0),
        cache_write: 0,
        reasoning: u["output_tokens_details"]["reasoning_tokens"].as_u64(),
        cost_usd: u["cost"].as_f64(),
    }
}

fn usage_json(t: &Tokens) -> Value {
    let (i, o) = (t.input.unwrap_or(0), t.output.unwrap_or(0));
    json!({"input_tokens": i, "output_tokens": o, "total_tokens": i + o,
           "input_tokens_details": {"cached_tokens": t.cached},
           "output_tokens_details": {"reasoning_tokens": t.reasoning.unwrap_or(0)}})
}

fn stop_of(response: &Value, has_calls: bool) -> Stop {
    if response["status"] == "incomplete" {
        if response["incomplete_details"]["reason"] == "content_filter" {
            return Stop::Refusal;
        }
        return Stop::MaxTokens;
    }
    if has_calls {
        Stop::ToolUse
    } else {
        Stop::End
    }
}

pub fn parse_response(v: &Value) -> Result<Response, Refusal> {
    let items = v["output"]
        .as_array()
        .ok_or_else(|| invalid("the answer holds no output"))?;
    let mut parts = vec![];
    let mut calls = false;
    let mut refused = false;
    for i in items {
        match i["type"].as_str() {
            Some("message") => {
                for c in i["content"].as_array().into_iter().flatten() {
                    refused |= c["type"] == "refusal";
                    if let Some(t) = c["text"].as_str().or(c["refusal"].as_str()) {
                        parts.push(Part::Text(t.into()));
                    }
                }
            }
            Some("function_call") => {
                calls = true;
                parts.push(Part::ToolCall {
                    id: i["call_id"].as_str().unwrap_or("").into(),
                    name: i["name"].as_str().unwrap_or("").into(),
                    arguments: i["arguments"].as_str().unwrap_or("").into(),
                });
            }
            // reasoning could not be replayed by a client of another protocol
            _ => {}
        }
    }
    Ok(Response {
        model: v["model"].as_str().unwrap_or("").into(),
        parts,
        stop: if refused { Stop::Refusal } else { stop_of(v, calls) },
        usage: usage(&v["usage"]),
    })
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", uuid::Uuid::new_v4().simple())
}

fn call_item(item_id: &str, call_id: &str, name: &str, arguments: &str, status: &str) -> Value {
    json!({"type": "function_call", "id": item_id, "call_id": call_id, "name": name, "arguments": arguments,
           "status": status})
}

fn text_part(text: &str) -> Value {
    json!({"type": "output_text", "text": text, "annotations": []})
}

fn message_item(id: &str, content: Vec<Value>) -> Value {
    json!({"type": "message", "id": id, "role": "assistant", "content": content, "status": "completed"})
}

fn response_json(id: &str, model: &str, output: Vec<Value>, stop: Stop, usage: &Tokens) -> Value {
    let (status, details) = match stop {
        Stop::MaxTokens => ("incomplete", json!({"reason": "max_output_tokens"})),
        Stop::Refusal => ("incomplete", json!({"reason": "content_filter"})),
        Stop::End | Stop::ToolUse => ("completed", Value::Null),
    };
    json!({"id": id, "object": "response", "created_at": chrono::Utc::now().timestamp(), "status": status,
           "incomplete_details": details, "model": model, "output": output, "usage": usage_json(usage)})
}

pub fn build_response(r: &Response) -> Value {
    let mut text = vec![];
    let mut calls = vec![];
    for p in &r.parts {
        match p {
            Part::Text(t) => text.push(text_part(t)),
            Part::ToolCall { id, name, arguments } => {
                let args = if arguments.is_empty() { "{}" } else { arguments };
                calls.push(call_item(&new_id("fc"), id, name, args, "completed"));
            }
            _ => {}
        }
    }
    let mut output = vec![];
    if !text.is_empty() {
        output.push(message_item(&new_id("msg"), text));
    }
    output.extend(calls);
    response_json(&new_id("resp"), &r.model, output, r.stop, &r.usage)
}

/// The events one `data:` payload of a Responses stream completes.
pub fn decode(data: &str, d: &mut Decoding, out: &mut Vec<Event>) {
    let Ok(v) = serde_json::from_str::<Value>(data) else {
        return;
    };
    let index = v["output_index"].as_u64().unwrap_or(0);
    let response = &v["response"];
    match v["type"].as_str() {
        Some("response.created") => d.start(response["model"].as_str().unwrap_or(""), out),
        Some("response.output_item.added") if v["item"]["type"] == "function_call" => {
            d.tools.insert(index, false);
            out.push(Event::ToolStart {
                key: index,
                id: v["item"]["call_id"].as_str().unwrap_or("").into(),
                name: v["item"]["name"].as_str().unwrap_or("").into(),
            });
        }
        Some("response.output_text.delta" | "response.refusal.delta") => {
            if let Some(t) = v["delta"].as_str().filter(|t| !t.is_empty()) {
                out.push(Event::Text(t.into()));
            }
        }
        Some("response.function_call_arguments.delta") => d.args(index, v["delta"].as_str().unwrap_or(""), out),
        // a provider that sends the arguments only whole
        Some("response.output_item.done") if d.tools.get(&index) == Some(&false) => {
            d.args(index, v["item"]["arguments"].as_str().unwrap_or(""), out)
        }
        Some("response.completed" | "response.incomplete") => {
            out.push(Event::Usage(usage(&response["usage"])));
            out.push(Event::Stop(stop_of(response, !d.tools.is_empty())));
            out.push(Event::Done);
        }
        Some("response.failed" | "error") => out.push(Event::Error(
            response["error"]["message"]
                .as_str()
                .or(v["message"].as_str())
                .or(v["error"]["message"].as_str())
                .unwrap_or("the model failed")
                .into(),
        )),
        _ => {}
    }
}

/// An output item being streamed.
enum Item {
    Text {
        id: String,
        text: String,
    },
    Call {
        key: u64,
        id: String,
        call_id: String,
        name: String,
        args: String,
    },
}

/// Writes the internal events as a Responses stream.
pub struct Encoder {
    id: String,
    model: String,
    started: bool,
    finished: bool,
    seq: u64,
    items: Vec<Item>,
    /// The items that have their `done` events.
    closed: Vec<bool>,
    stop: Stop,
    usage: Tokens,
}

impl Encoder {
    pub fn new(model: &str) -> Self {
        Self {
            id: new_id("resp"),
            model: model.into(),
            started: false,
            finished: false,
            seq: 0,
            items: vec![],
            closed: vec![],
            stop: Stop::End,
            usage: Tokens::default(),
        }
    }

    fn send(&mut self, kind: &str, mut data: Value, out: &mut String) {
        data["type"] = json!(kind);
        data["sequence_number"] = json!(self.seq);
        self.seq += 1;
        out.push_str(&format!("event: {kind}\ndata: {data}\n\n"));
    }

    fn start(&mut self, out: &mut String) {
        if self.started {
            return;
        }
        self.started = true;
        let r =
            json!({"id": self.id, "object": "response", "status": "in_progress", "model": self.model, "output": []});
        self.send("response.created", json!({"response": r.clone()}), out);
        self.send("response.in_progress", json!({"response": r}), out);
    }

    fn done_item(&self, n: usize) -> Value {
        match &self.items[n] {
            Item::Text { id, text } => message_item(id, vec![text_part(text)]),
            Item::Call {
                id,
                call_id,
                name,
                args,
                ..
            } => {
                let args = if args.is_empty() { "{}" } else { args };
                call_item(id, call_id, name, args, "completed")
            }
        }
    }

    fn close(&mut self, n: usize, out: &mut String) {
        if std::mem::replace(&mut self.closed[n], true) {
            return;
        }
        match &self.items[n] {
            Item::Text { id, text } => {
                let (id, text) = (id.clone(), text.clone());
                let done = json!({"item_id": id, "output_index": n, "content_index": 0, "text": text});
                self.send("response.output_text.done", done, out);
                let part = json!({"item_id": id, "output_index": n, "content_index": 0, "part": text_part(&text)});
                self.send("response.content_part.done", part, out);
            }
            Item::Call { id, args, .. } => {
                let args = if args.is_empty() { "{}" } else { args };
                let done = json!({"item_id": id, "output_index": n, "arguments": args});
                self.send("response.function_call_arguments.done", done, out);
            }
        }
        let data = json!({"output_index": n, "item": self.done_item(n)});
        self.send("response.output_item.done", data, out);
    }

    fn open(&mut self, item: Item, added: Value, out: &mut String) -> usize {
        let n = self.items.len();
        self.items.push(item);
        self.closed.push(false);
        let data = json!({"output_index": n, "item": added});
        self.send("response.output_item.added", data, out);
        n
    }

    fn text(&mut self, t: &str, out: &mut String) {
        let open = self
            .items
            .len()
            .checked_sub(1)
            .filter(|n| matches!(self.items[*n], Item::Text { .. }) && !self.closed[*n]);
        let n = match open {
            Some(n) => n,
            None => {
                let id = new_id("msg");
                let added = json!({"type": "message", "id": id, "role": "assistant", "content": [],
                                   "status": "in_progress"});
                let item = Item::Text {
                    id: id.clone(),
                    text: String::new(),
                };
                let n = self.open(item, added, out);
                let part = json!({"item_id": id, "output_index": n, "content_index": 0, "part": text_part("")});
                self.send("response.content_part.added", part, out);
                n
            }
        };
        let Item::Text { id, text } = &mut self.items[n] else {
            return;
        };
        text.push_str(t);
        let delta = json!({"item_id": id, "output_index": n, "content_index": 0, "delta": t});
        self.send("response.output_text.delta", delta, out);
    }

    pub fn event(&mut self, e: &Event) -> String {
        let mut out = String::new();
        if self.finished {
            return out;
        }
        match e {
            Event::Start(model) => {
                if !model.is_empty() {
                    self.model = model.clone();
                }
                self.start(&mut out);
            }
            Event::Text(t) => {
                self.start(&mut out);
                self.text(t, &mut out);
            }
            Event::ToolStart { key, id, name } => {
                self.start(&mut out);
                for n in 0..self.items.len() {
                    if matches!(self.items[n], Item::Text { .. }) {
                        self.close(n, &mut out);
                    }
                }
                let item_id = new_id("fc");
                let added = call_item(&item_id, id, name, "", "in_progress");
                let call = Item::Call {
                    key: *key,
                    id: item_id,
                    call_id: id.clone(),
                    name: name.clone(),
                    args: String::new(),
                };
                self.open(call, added, &mut out);
            }
            Event::ToolArgs { key, delta } => {
                let found = self.items.iter_mut().enumerate().find_map(|(n, i)| match i {
                    Item::Call { key: k, id, args, .. } if k == key => {
                        args.push_str(delta);
                        Some((n, id.clone()))
                    }
                    _ => None,
                });
                if let Some((n, id)) = found {
                    let data = json!({"item_id": id, "output_index": n, "delta": delta});
                    self.send("response.function_call_arguments.delta", data, &mut out);
                }
            }
            Event::Stop(s) => self.stop = *s,
            Event::Usage(u) => self.usage.merge(u),
            Event::Error(message) => {
                self.start(&mut out);
                self.finished = true;
                let r = json!({"id": self.id, "object": "response", "status": "failed", "model": self.model,
                               "output": [], "error": {"code": "server_error", "message": message}});
                self.send("response.failed", json!({"response": r}), &mut out);
            }
            Event::Done => return self.finish(),
        }
        out
    }

    pub fn finish(&mut self) -> String {
        let mut out = String::new();
        if self.finished {
            return out;
        }
        self.start(&mut out);
        self.finished = true;
        for n in 0..self.items.len() {
            self.close(n, &mut out);
        }
        let output = (0..self.items.len()).map(|n| self.done_item(n)).collect();
        let r = response_json(&self.id, &self.model, output, self.stop, &self.usage);
        let kind = match r["status"].as_str() {
            Some("incomplete") => "response.incomplete",
            _ => "response.completed",
        };
        self.send(kind, json!({"response": r}), &mut out);
        out
    }
}
