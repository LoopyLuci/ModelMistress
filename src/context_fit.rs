//! Fitting a conversation into a model's context window, and keeping it valid.
//!
//! A hub chat that is longer than the model's window used to end in the server's overflow error (`context_overflow`),
//! and an agent run (Misty) grows its own history with every tool result. This makes a thread fit *before* it is sent,
//! cheapest loss first, and says what it did:
//!
//! 1. **Shrink old tool output**: head and tail with an explicit marker, newest two tool rounds untouched. This is
//!    where the bulk is, and the model has already reacted to it in prose.
//! 2. **Drop whole old groups**: a tool round (the assistant's calls and their results) goes together, never half of
//!    it; so do plain turns, oldest first. System messages stay.
//! 3. **Shrink the newest message**, only if at least half of it survives. A confident answer to a sixth of a
//!    question is worse than a clear refusal, so below that [`Fit::fits`] is false with an `error` saying what to do.
//!
//! [`sanitize`] first repairs what a trimmed or interrupted thread leaves behind: a tool result whose call is gone, a
//! tool call nobody answered (kept as prose, never given an invented result), an empty message.
//!
//! The behaviour is octopus-router's (`server/context.js`, see `docs/octopus-router-mapping.md`), written here for
//! OpenAI-shaped messages. Token counts are arithmetic (3.5 characters to a token, images a flat 1,000), deliberately
//! high: a count that is too low sends a request the server then rejects.

use serde_json::{json, Value};

/// The share of the window input may use; the rest is the reply and the slack of an estimate.
pub const INPUT_BUDGET: f64 = 0.6;
/// A tool round this recent keeps its full output.
const PROTECT_ROUNDS: usize = 2;
/// Tool output over this many tokens is shrunk when it is old.
const SQUEEZE_OVER: usize = 200;
/// What an old tool result is shrunk to.
const SQUEEZED_TO: usize = 150;
/// The newest message is shrunk only if at least this share of it survives.
const KEEP_FRACTION: f64 = 0.5;
const IMAGE_TOKENS: usize = 1000;

/// Estimated tokens of a text: characters over 3.5, rounded up.
pub fn estimate_tokens(text: &str) -> usize {
    (text.chars().count() as f64 / 3.5).ceil() as usize
}

fn content_tokens(c: &Value) -> usize {
    match c {
        Value::String(s) => estimate_tokens(s),
        Value::Array(parts) => parts
            .iter()
            .map(|p| match p["type"].as_str() {
                Some("image_url") | Some("image") => IMAGE_TOKENS,
                _ => match p.get("text").and_then(Value::as_str) {
                    Some(t) => estimate_tokens(t),
                    None => estimate_tokens(&p.to_string()),
                },
            })
            .sum(),
        Value::Null => 0,
        other => estimate_tokens(&other.to_string()),
    }
}

/// Estimated tokens of one message, tool calls and wrapper included.
pub fn message_tokens(m: &Value) -> usize {
    let mut n = content_tokens(&m["content"]);
    if let Some(calls) = m["tool_calls"].as_array() {
        for c in calls {
            n += estimate_tokens(c["function"]["name"].as_str().unwrap_or(""))
                + estimate_tokens(c["function"]["arguments"].as_str().unwrap_or(""))
                + 8;
        }
    }
    n + 4
}

pub fn total_tokens(messages: &[Value]) -> usize {
    messages.iter().map(message_tokens).sum()
}

/// Shrink a long text to about `budget_tokens`, keeping both ends and saying what was cut. A text that already fits
/// comes back unchanged.
pub fn squeeze(text: &str, budget_tokens: usize) -> String {
    let budget_chars = ((budget_tokens as f64 * 3.5) as usize).max(200);
    let n = text.chars().count();
    if n <= budget_chars {
        return text.to_string();
    }
    let head = (budget_chars as f64 * 0.6) as usize;
    let tail = (budget_chars as f64 * 0.25) as usize;
    let cut = n - head - tail;
    let head_end = text.char_indices().nth(head).map(|(i, _)| i).unwrap_or(text.len());
    let tail_start = text.char_indices().nth(n - tail).map(|(i, _)| i).unwrap_or(text.len());
    format!(
        "{}\n\n… [{cut} characters were trimmed to fit the context window; read it again if you need the middle] …\n\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

fn has_calls(m: &Value) -> bool {
    m["tool_calls"].as_array().is_some_and(|c| !c.is_empty())
}

fn is_empty_message(m: &Value) -> bool {
    if has_calls(m) {
        return false;
    }
    match &m["content"] {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// Make a thread valid for any server: no tool result without its call, no tool call without its result, no empty
/// message. Returns the repaired messages and what was done, in words.
pub fn sanitize(messages: &[Value]) -> (Vec<Value>, Vec<String>) {
    let mut out: Vec<Value> = vec![];
    let mut fixes = vec![];
    for (i, m) in messages.iter().enumerate() {
        let role = m["role"].as_str().unwrap_or("");
        if role == "assistant" && has_calls(m) {
            // which of this turn's calls were answered by the tool messages right after it
            let answered: Vec<&str> = messages[i + 1..]
                .iter()
                .take_while(|n| n["role"] == "tool")
                .filter_map(|n| n["tool_call_id"].as_str())
                .collect();
            let calls = m["tool_calls"].as_array().cloned().unwrap_or_default();
            let kept: Vec<Value> = calls
                .iter()
                .filter(|c| c["id"].as_str().is_some_and(|id| answered.contains(&id)))
                .cloned()
                .collect();
            if kept.len() == calls.len() {
                out.push(m.clone());
            } else if kept.is_empty() {
                // keep the reasoning, drop the request; never make up a result
                let names: Vec<&str> = calls.iter().filter_map(|c| c["function"]["name"].as_str()).collect();
                let note = match m["content"].as_str().filter(|s| !s.trim().is_empty()) {
                    Some(s) => s.to_string(),
                    None => format!(
                        "(a tool call was made here but its result was not recorded: {})",
                        names.join(", ")
                    ),
                };
                out.push(json!({"role": "assistant", "content": note}));
                fixes.push(format!("kept {} unanswered tool call(s) as prose", calls.len()));
            } else {
                let mut m2 = m.clone();
                m2["tool_calls"] = json!(kept);
                out.push(m2);
                fixes.push(format!("dropped {} unanswered tool call(s)", calls.len() - kept.len()));
            }
            continue;
        }
        if role == "tool" {
            let id = m["tool_call_id"].as_str().unwrap_or("");
            let owner = out.iter().rev().find(|p| p["role"] != "tool");
            let matched = owner
                .and_then(|p| p["tool_calls"].as_array())
                .is_some_and(|calls| calls.iter().any(|c| c["id"].as_str() == Some(id)));
            if matched {
                out.push(m.clone());
            } else {
                fixes.push(format!("dropped an orphaned tool result ({id})"));
            }
            continue;
        }
        if is_empty_message(m) {
            fixes.push("dropped an empty message".to_string());
            continue;
        }
        out.push(m.clone());
    }
    (out, fixes)
}

/// What to fit to.
#[derive(Debug, Clone)]
pub struct Limits {
    /// The model's context, in tokens, for one request (a slot's share of it).
    pub window: u64,
    /// The share of the window input may use ([`INPUT_BUDGET`]).
    pub input_ratio: f64,
    /// Tokens the messages do not carry but the request does: the tool definitions, mostly.
    pub extra_tokens: usize,
}

impl Limits {
    pub fn new(window: u64) -> Limits {
        Limits {
            window,
            input_ratio: INPUT_BUDGET,
            extra_tokens: 0,
        }
    }
}

/// The result of [`fit`].
#[derive(Debug, Clone)]
pub struct Fit {
    pub messages: Vec<Value>,
    /// Messages removed.
    pub dropped: usize,
    /// Messages shortened.
    pub squeezed: usize,
    pub tokens_before: usize,
    pub tokens_after: usize,
    pub window: u64,
    /// The tokens input could use.
    pub budget: usize,
    /// False when even the system prompt and the newest message do not fit: do not send it.
    pub fits: bool,
    pub error: Option<String>,
}

impl Fit {
    pub fn trimmed(&self) -> bool {
        self.dropped > 0 || self.squeezed > 0
    }
    /// For an event or a response header: what was done.
    pub fn describe(&self) -> Value {
        json!({"window": self.window, "budget": self.budget, "tokens_before": self.tokens_before,
               "tokens_after": self.tokens_after, "dropped": self.dropped, "squeezed": self.squeezed, "fits": self.fits})
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// A system message: never dropped, never shrunk.
    Fixed,
    Plain,
    /// An assistant turn with tool calls and the results that answer it.
    Round,
}

struct Group {
    kind: Kind,
    msgs: Vec<Value>,
}

fn groups_of(messages: &[Value]) -> Vec<Group> {
    let mut groups: Vec<Group> = vec![];
    for m in messages {
        let role = m["role"].as_str().unwrap_or("");
        if role == "tool" {
            if let Some(g) = groups.last_mut().filter(|g| g.kind == Kind::Round) {
                g.msgs.push(m.clone());
                continue;
            }
        }
        let kind = match role {
            "system" => Kind::Fixed,
            "assistant" if has_calls(m) => Kind::Round,
            _ => Kind::Plain,
        };
        groups.push(Group {
            kind,
            msgs: vec![m.clone()],
        });
    }
    groups
}

fn flat(groups: &[Group]) -> Vec<Value> {
    groups.iter().flat_map(|g| g.msgs.iter().cloned()).collect()
}

fn group_tokens(groups: &[Group]) -> usize {
    groups.iter().flat_map(|g| g.msgs.iter()).map(message_tokens).sum()
}

/// Fit `messages` (OpenAI shaped, system messages included) to the limits. See the module comment for the order.
pub fn fit(messages: &[Value], lim: &Limits) -> Fit {
    let budget = ((lim.window as f64 * lim.input_ratio) as usize).saturating_sub(lim.extra_tokens);
    let before = total_tokens(messages);
    let done = |messages: Vec<Value>, dropped, squeezed, fits, error| {
        let tokens_after = total_tokens(&messages);
        Fit {
            messages,
            dropped,
            squeezed,
            tokens_before: before,
            tokens_after,
            window: lim.window,
            budget,
            fits,
            error,
        }
    };
    if before <= budget {
        return done(messages.to_vec(), 0, 0, true, None);
    }
    let mut groups = groups_of(messages);
    let mut squeezed = 0;

    // 1. old tool output, newest rounds first so the recent ones keep their detail
    let mut seen = 0;
    for i in (0..groups.len()).rev() {
        if groups[i].kind != Kind::Round {
            continue;
        }
        seen += 1;
        if seen <= PROTECT_ROUNDS {
            continue;
        }
        for m in groups[i].msgs.iter_mut().filter(|m| m["role"] == "tool") {
            if message_tokens(m) < SQUEEZE_OVER {
                continue;
            }
            if let Some(text) = m["content"].as_str() {
                let short = squeeze(text, SQUEEZED_TO);
                if short.len() < text.len() {
                    m["content"] = json!(short);
                    squeezed += 1;
                }
            }
        }
        if group_tokens(&groups) <= budget {
            break;
        }
    }

    // 2. whole groups from the front; the last group holds the current question, system messages stay
    let mut dropped = 0;
    while group_tokens(&groups) > budget {
        let last = groups.len() - 1;
        let Some(i) = groups[..last].iter().position(|g| g.kind != Kind::Fixed) else {
            break;
        };
        dropped += groups.remove(i).msgs.len();
    }
    let mut out = flat(&groups);

    // 3. the newest message, if enough of it survives
    if total_tokens(&out) > budget && !out.is_empty() {
        let at = out.len() - 1;
        let last_tokens = message_tokens(&out[at]);
        let room = budget.saturating_sub(total_tokens(&out) - last_tokens);
        let shrunk = (room as f64 >= last_tokens as f64 * KEEP_FRACTION && room > 100)
            .then(|| out[at]["content"].as_str().map(|t| squeeze(t, room)))
            .flatten()
            .filter(|s| s.len() < out[at]["content"].as_str().map_or(0, str::len));
        match shrunk {
            Some(s) => {
                out[at]["content"] = json!(s);
                squeezed += 1;
            }
            None => {
                let error = format!(
                    "this message needs about {last_tokens} tokens but the model leaves about {room} for it (a {}-token \
                     window). Keeping less than half of it would answer a different question: use a model with a larger \
                     context, raise ctx_size, or shorten the message.",
                    lim.window
                );
                return done(out, dropped, squeezed, false, Some(error));
            }
        }
    }
    done(out, dropped, squeezed, true, None)
}

/// [`sanitize`], then [`fit`]: what a caller sends. Returns the fit and the repairs.
pub fn prepare(messages: &[Value], lim: &Limits) -> (Fit, Vec<String>) {
    let (clean, fixes) = sanitize(messages);
    (fit(&clean, lim), fixes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(t: &str) -> Value {
        json!({"role": "user", "content": t})
    }
    fn system(t: &str) -> Value {
        json!({"role": "system", "content": t})
    }
    fn call(id: &str, name: &str) -> Value {
        json!({"id": id, "type": "function", "function": {"name": name, "arguments": "{\"path\":\"a\"}"}})
    }
    fn assistant_calls(calls: Vec<Value>) -> Value {
        json!({"role": "assistant", "content": null, "tool_calls": calls})
    }
    fn tool(id: &str, t: &str) -> Value {
        json!({"role": "tool", "tool_call_id": id, "content": t})
    }
    fn round(id: &str, output: &str) -> Vec<Value> {
        vec![assistant_calls(vec![call(id, "fs_read")]), tool(id, output)]
    }

    #[test]
    fn the_estimate_rounds_up_and_counts_characters() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("abcd"), 2);
        assert_eq!(estimate_tokens(&"é".repeat(7)), 2);
        let image = json!({"role": "user", "content": [{"type": "text", "text": "hi"}, {"type": "image_url", "image_url": {"url": "data:x"}}]});
        assert_eq!(message_tokens(&image), 1 + IMAGE_TOKENS + 4);
    }

    #[test]
    fn squeeze_keeps_both_ends_and_says_so() {
        let text = format!("HEAD{}TAIL", "x".repeat(5000));
        let s = squeeze(&text, 100);
        assert!(s.starts_with("HEAD") && s.ends_with("TAIL"));
        assert!(s.contains("characters were trimmed"));
        assert!(s.len() < text.len() / 5);
        // short text, and the floor of 200 characters
        assert_eq!(squeeze("short", 1), "short");
        // multi-byte text is cut on character boundaries
        let wide = "é".repeat(3000);
        let s = squeeze(&wide, 100);
        assert!(s.contains("trimmed") && s.is_char_boundary(s.len()));
    }

    #[test]
    fn sanitize_drops_an_orphaned_result_and_keeps_an_unanswered_call_as_prose() {
        let msgs = vec![
            user("go"),
            tool("gone", "result with no call"),
            assistant_calls(vec![call("c1", "fs_read"), call("c2", "fs_list")]),
            tool("c1", "answered"),
            json!({"role": "assistant", "content": "thinking", "tool_calls": [call("c9", "shell_run")]}),
            user("next"),
            json!({"role": "assistant", "content": ""}),
        ];
        let (out, fixes) = sanitize(&msgs);
        // the orphan went; c2 (unanswered) was dropped from its turn; c9's turn became its own prose; the empty one went
        let roles: Vec<&str> = out.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, vec!["user", "assistant", "tool", "assistant", "user"]);
        assert_eq!(out[1]["tool_calls"].as_array().unwrap().len(), 1);
        assert_eq!(out[3]["content"], "thinking");
        assert!(out[3].get("tool_calls").is_none());
        assert_eq!(fixes.len(), 4, "{fixes:?}");
        // every tool message now has its call, every call its result
        for (i, m) in out.iter().enumerate() {
            if m["role"] == "tool" {
                assert!(out[i - 1]["tool_calls"].as_array().is_some());
            }
        }
    }

    #[test]
    fn an_unanswered_call_with_no_prose_gets_a_note_not_an_invented_result() {
        let (out, _) = sanitize(&[user("x"), assistant_calls(vec![call("c1", "shell_run")])]);
        assert_eq!(out.len(), 2);
        let note = out[1]["content"].as_str().unwrap();
        assert!(note.contains("shell_run") && note.contains("not recorded"));
        assert!(out.iter().all(|m| m["role"] != "tool"));
    }

    #[test]
    fn a_thread_that_fits_comes_back_unchanged() {
        let msgs = vec![system("s"), user("hi")];
        let f = fit(&msgs, &Limits::new(8192));
        assert!(f.fits && !f.trimmed());
        assert_eq!(f.messages, msgs);
    }

    #[test]
    fn old_tool_output_is_shrunk_first_and_the_newest_rounds_keep_theirs() {
        let big = "line of file\n".repeat(900); // about 3,300 tokens
        let mut msgs = vec![system("be brief"), user("start")];
        for i in 0..4 {
            msgs.extend(round(&format!("c{i}"), &big));
        }
        msgs.push(user("what now?"));
        // the window leaves room for two full rounds and the shrunk older ones, so nothing needs to go
        let f = fit(&msgs, &Limits::new(13_000));
        assert!(f.fits && f.dropped == 0, "{:?}", f.describe());
        assert_eq!(f.squeezed, 2);
        let outs: Vec<usize> = f
            .messages
            .iter()
            .filter(|m| m["role"] == "tool")
            .map(|m| m["content"].as_str().unwrap().len())
            .collect();
        assert!(outs[0] < big.len() / 4 && outs[1] < big.len() / 4);
        assert_eq!(outs[2], big.len());
        assert_eq!(outs[3], big.len());
    }

    #[test]
    fn old_groups_go_whole_oldest_first_and_system_and_the_question_stay() {
        let mut msgs = vec![system("rules")];
        for i in 0..6 {
            msgs.extend(round(&format!("c{i}"), &"data ".repeat(300)));
            msgs.push(user(&format!("turn {i}")));
        }
        msgs.push(user("the real question"));
        let f = fit(&msgs, &Limits::new(2_000));
        assert!(f.fits, "{:?}", f.error);
        assert!(f.dropped > 0);
        assert_eq!(f.messages[0]["content"], "rules");
        assert_eq!(f.messages.last().unwrap()["content"], "the real question");
        // never half a round: every tool message follows an assistant message holding its call
        for (i, m) in f.messages.iter().enumerate() {
            if m["role"] == "tool" {
                let id = m["tool_call_id"].as_str().unwrap();
                assert!(
                    f.messages[..i].iter().rev().find(|p| p["role"] != "tool").unwrap()["tool_calls"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|c| c["id"] == id)
                );
            }
        }
        assert!(f.tokens_after <= f.budget);
    }

    #[test]
    fn the_newest_message_is_shrunk_only_when_half_of_it_survives() {
        // 12,000 characters (about 3,430 tokens) into a budget of 4,000 tokens that the system prompt leaves 3,200 of
        let msgs = vec![system(&"s".repeat(2800)), user(&"q".repeat(12_000))];
        let f = fit(
            &msgs,
            &Limits {
                window: 6_700,
                input_ratio: 0.6,
                extra_tokens: 0,
            },
        );
        assert!(f.fits, "{:?}", f.error);
        assert_eq!(f.squeezed, 1);
        assert!(f.messages[1]["content"].as_str().unwrap().contains("trimmed"));
        assert!(f.tokens_after <= f.budget + 10);

        // 60,000 characters aimed at a small window: refused, not cut to a sliver
        let huge = vec![system("s"), user(&"q".repeat(60_000))];
        let f = fit(&huge, &Limits::new(2_000));
        assert!(!f.fits);
        let why = f.error.unwrap();
        assert!(why.contains("larger context") && why.contains("2000-token"), "{why}");
        // and what came back was not cut
        assert_eq!(f.messages[1]["content"].as_str().unwrap().len(), 60_000);
    }

    #[test]
    fn tool_definitions_count_against_the_budget() {
        let msgs = vec![system("s"), user(&"w ".repeat(1000))];
        let plain = fit(&msgs, &Limits::new(2_500));
        assert!(plain.fits && !plain.trimmed());
        let with_tools = Limits {
            window: 2_500,
            input_ratio: 0.6,
            extra_tokens: 1_000,
        };
        let f = fit(&msgs, &with_tools);
        assert!(
            f.trimmed() || !f.fits,
            "the tools' tokens must reduce what the messages may use"
        );
        assert_eq!(f.budget, 500);
    }

    #[test]
    fn prepare_repairs_before_it_fits() {
        let msgs = vec![user("a"), tool("nope", "x"), user("b")];
        let (f, fixes) = prepare(&msgs, &Limits::new(8192));
        assert_eq!(f.messages.len(), 2);
        assert_eq!(fixes.len(), 1);
    }
}
