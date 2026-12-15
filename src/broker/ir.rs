//! The one internal form every translation goes through (design 4.1): text, images, tool calls and results, reasoning
//! effort, usage and stop reason. What a protocol cannot express is a [`Refusal`] that names it; nothing is dropped
//! without saying so, except caching and identity hints. `chat`, `messages` and `responses` each read and write it.

use std::collections::BTreeMap;

use serde_json::Value;

use super::policy::Protocol;

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum Refusal {
    #[error("\"{0}\" cannot be expressed for this provider's protocol")]
    Unsupported(String),
    #[error("{0}")]
    Invalid(String),
}

impl Refusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported(_) => "unsupported_by_target",
            Self::Invalid(_) => "invalid_request",
        }
    }
}

pub fn unsupported(what: impl Into<String>) -> Refusal {
    Refusal::Unsupported(what.into())
}

pub fn invalid(why: impl Into<String>) -> Refusal {
    Refusal::Invalid(why.into())
}

/// Refuse every field of `v` that is set and not in `known`.
pub fn only(v: &Value, known: &[&str], at: &str) -> Result<(), Refusal> {
    match v
        .as_object()
        .and_then(|o| o.iter().find(|(k, v)| !v.is_null() && !known.contains(&k.as_str())))
    {
        Some((k, _)) => Err(unsupported(format!("{at}{k}"))),
        None => Ok(()),
    }
}

pub fn text_of<'a>(v: &'a Value, key: &str) -> Result<&'a str, Refusal> {
    v[key]
        .as_str()
        .ok_or_else(|| invalid(format!("\"{key}\" must be text")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Image {
    Data { media_type: String, data: String },
    Url(String),
}

impl Image {
    /// A `data:` URI or an address.
    pub fn from_url(url: &str) -> Self {
        match url.strip_prefix("data:").and_then(|r| r.split_once(";base64,")) {
            Some((media_type, data)) => Self::Data {
                media_type: media_type.into(),
                data: data.into(),
            },
            None => Self::Url(url.into()),
        }
    }

    pub fn url(&self) -> String {
        match self {
            Self::Data { media_type, data } => format!("data:{media_type};base64,{data}"),
            Self::Url(u) => u.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    Image(Image),
    /// `arguments` is the JSON text of the input.
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    ToolResult {
        id: String,
        parts: Vec<Part>,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub description: Option<String>,
    pub schema: Value,
    pub strict: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolChoice {
    Auto,
    Required,
    None,
    Named(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Format {
    JsonObject,
    Schema { name: String, schema: Value, strict: bool },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Request {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub tool_choice: Option<ToolChoice>,
    pub parallel_tools: Option<bool>,
    pub max_tokens: Option<u64>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub top_k: Option<u64>,
    pub stop: Vec<String>,
    /// An effort word as the client said it; [`effort_for`] maps it.
    pub effort: Option<String>,
    pub format: Option<Format>,
    pub stream: bool,
}

impl Request {
    pub fn push(&mut self, role: Role, parts: Vec<Part>) {
        if !parts.is_empty() {
            self.messages.push(Message { role, parts });
        }
    }
}

/// The text of parts that must be text only.
pub fn joined_text(parts: &[Part], at: &str) -> Result<String, Refusal> {
    parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => Ok(t.as_str()),
            _ => Err(unsupported(format!("{at} with anything but text"))),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|t| t.join("\n\n"))
}

/// Effort words per provider protocol: the word asked for, what OpenAI's APIs call it, what Anthropic's calls it.
const EFFORTS: &[(&str, Option<&str>, Option<&str>)] = &[
    ("none", Some("none"), None),
    ("minimal", Some("minimal"), Some("low")),
    ("low", Some("low"), Some("low")),
    ("medium", Some("medium"), Some("medium")),
    ("high", Some("high"), Some("high")),
    ("xhigh", Some("xhigh"), Some("xhigh")),
    ("max", Some("xhigh"), Some("max")),
];

pub fn effort_for(word: &str, to: Protocol) -> Result<&'static str, Refusal> {
    EFFORTS
        .iter()
        .find(|e| e.0 == word)
        .and_then(|e| match to {
            Protocol::AnthropicMessages => e.2,
            Protocol::OpenaiChat | Protocol::OpenaiResponses => e.1,
        })
        .ok_or_else(|| unsupported(format!("effort \"{word}\"")))
}

/// A thinking budget as an effort word, for targets that take no budget.
pub fn budget_effort(tokens: u64) -> &'static str {
    match tokens {
        0..=4095 => "low",
        4096..=15999 => "medium",
        _ => "high",
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stop {
    #[default]
    End,
    MaxTokens,
    ToolUse,
    Refusal,
}

/// Token counts as a provider reports them. `input` is the whole prompt, cached tokens included.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached: u64,
    pub cache_write: u64,
    pub reasoning: Option<u64>,
    /// Only where the provider says what the call cost.
    pub cost_usd: Option<f64>,
}

impl Tokens {
    /// A later report of the same call: what it says wins.
    pub fn merge(&mut self, later: &Tokens) {
        self.input = later.input.or(self.input);
        self.output = later.output.or(self.output);
        self.cached = later.cached.max(self.cached);
        self.cache_write = later.cache_write.max(self.cache_write);
        self.reasoning = later.reasoning.or(self.reasoning);
        self.cost_usd = later.cost_usd.or(self.cost_usd);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Response {
    pub model: String,
    /// Text and tool calls.
    pub parts: Vec<Part>,
    pub stop: Stop,
    pub usage: Tokens,
}

/// One step of a streamed answer. `key` tells parallel tool calls apart.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Start(String),
    Text(String),
    ToolStart { key: u64, id: String, name: String },
    ToolArgs { key: u64, delta: String },
    Stop(Stop),
    Usage(Tokens),
    Error(String),
    Done,
}

/// What a protocol's stream reader has to remember between events.
#[derive(Debug, Default)]
pub struct Decoding {
    pub started: bool,
    /// Tool calls seen, and whether any of their arguments arrived.
    pub tools: BTreeMap<u64, bool>,
}

impl Decoding {
    pub fn start(&mut self, model: &str, out: &mut Vec<Event>) {
        if !self.started {
            self.started = true;
            out.push(Event::Start(model.to_string()));
        }
    }

    pub fn args(&mut self, key: u64, delta: &str, out: &mut Vec<Event>) {
        if delta.is_empty() {
            return;
        }
        if let Some(seen) = self.tools.get_mut(&key) {
            *seen = true;
            out.push(Event::ToolArgs {
                key,
                delta: delta.to_string(),
            });
        }
    }
}

const MAX_LINE: usize = 16 << 20;

/// Cuts a byte stream into lines, so that no character (and no secret) is split over two pieces.
#[derive(Debug, Default)]
pub struct Lines {
    buf: Vec<u8>,
}

impl Lines {
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = vec![];
        while let Some(n) = self.buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=n).collect();
            out.push(String::from_utf8_lossy(&line).into_owned());
        }
        if self.buf.len() > MAX_LINE {
            self.buf.clear();
        }
        out
    }

    pub fn rest(&mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.buf);
        (!rest.is_empty()).then(|| String::from_utf8_lossy(&rest).into_owned())
    }
}

/// The payload of an SSE `data:` line.
pub fn sse_data(line: &str) -> Option<&str> {
    line.trim_end().strip_prefix("data:").map(str::trim_start)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_effort_words_map_per_protocol() {
        use Protocol::*;
        assert_eq!(effort_for("minimal", AnthropicMessages), Ok("low"));
        assert_eq!(effort_for("max", OpenaiResponses), Ok("xhigh"));
        assert_eq!(effort_for("high", OpenaiChat), Ok("high"));
        assert!(effort_for("none", AnthropicMessages).is_err());
        assert!(effort_for("extreme", OpenaiChat).is_err());
        assert_eq!([1024, 8000, 32000].map(budget_effort), ["low", "medium", "high"]);
    }

    #[test]
    fn broker_lines_keep_a_split_character_together() {
        let mut lines = Lines::default();
        let text = "data: é\ntail".as_bytes();
        assert!(lines.feed(&text[..7]).is_empty());
        assert_eq!(lines.feed(&text[7..]), ["data: é\n"]);
        assert_eq!(lines.rest().as_deref(), Some("tail"));
    }
}
