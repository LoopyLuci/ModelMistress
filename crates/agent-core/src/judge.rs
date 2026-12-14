//! How a lane's run ended (design 4.6): one judge per lane, reading the harness's structured end event and error
//! fields. The model's prose is never read for a verdict. `Lane::judge` implementations call [`judge`].

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use crate::class::RunClass;
use crate::record::Usage;
use crate::traits::{Judgement, SandboxExit};

/// The lanes with a judge. The pasted chat apps run nothing, so they have none.
pub const LANES: &[&str] = &[
    "claude", "codex", "opencode", "openclaw", "grok", "agy", "hermes", "qwen", "abp", "text",
];

/// What a lane's output says, before the rules every lane shares.
#[derive(Default)]
struct Parsed {
    /// The structured end event was there.
    ended: bool,
    failure: Option<Failure>,
    report: String,
    usage: Usage,
    denied: u32,
    warnings: Vec<String>,
}

/// An error the harness reported in a structured field.
struct Failure {
    /// `None` when the message and status have to be classified.
    class: Option<RunClass>,
    status: Option<u64>,
    message: String,
}

impl Failure {
    fn new(message: impl Into<String>) -> Self {
        Self {
            class: None,
            status: None,
            message: message.into(),
        }
    }

    fn of(class: RunClass, message: impl Into<String>) -> Self {
        Self {
            class: Some(class),
            ..Self::new(message)
        }
    }
}

pub fn judge(lane: &str, exit: &SandboxExit) -> Judgement {
    let out = exit.stdout.trim();
    let parsed = match lane {
        // `mm-agent`'s own lane ends with the same result event as Claude Code.
        "claude" | "qwen" | "abp" => result_event(out),
        "codex" => codex(out),
        "opencode" => opencode(out),
        "openclaw" => openclaw(out),
        "grok" => grok(out),
        "agy" | "hermes" => plain(exit),
        "text" => chat_completion(out),
        _ => Parsed {
            ended: true,
            failure: Some(Failure::of(RunClass::Usage, format!("no judge for lane {lane:?}"))),
            ..Parsed::default()
        },
    };
    verdict(exit, parsed)
}

fn verdict(exit: &SandboxExit, mut parsed: Parsed) -> Judgement {
    let mut retry_after = None;
    let stderr = exit.stderr.trim();
    let silent = exit.stdout.trim().is_empty();
    let class = if exit.timed_out {
        RunClass::Timeout
    } else if matches!(exit.exit_code, None | Some(130 | 143)) {
        RunClass::Interrupted
    } else if let Some(failure) = &parsed.failure {
        retry_after = retry_after_secs(&failure.message);
        if parsed.report.is_empty() {
            parsed.report = failure.message.clone();
        }
        failure
            .class
            .or_else(|| classify(failure.status, &failure.message))
            .unwrap_or(RunClass::CutShort)
    } else if !parsed.ended || exit.exit_code != Some(0) {
        retry_after = retry_after_secs(stderr);
        let cut = if silent { RunClass::NoOutput } else { RunClass::CutShort };
        match exit.exit_code {
            // The shell's "not executable" and "not found".
            Some(126 | 127) => RunClass::Unavailable,
            Some(0) => cut,
            _ => classify(None, stderr).unwrap_or(cut),
        }
    } else if parsed.report.trim().is_empty() {
        if parsed.denied > 0 {
            RunClass::Refused
        } else {
            RunClass::Empty
        }
    } else {
        RunClass::Ok
    };
    if parsed.denied > 0 {
        parsed.warnings.push(format!("{} tool call(s) denied", parsed.denied));
    }
    Judgement {
        class,
        report: parsed.report,
        usage: parsed.usage,
        denied_tool_calls: parsed.denied,
        warnings: parsed.warnings,
        retry_after_secs: retry_after,
    }
}

/// The class of an error, from its HTTP status or the words of an error field (never of an answer).
fn classify(status: Option<u64>, message: &str) -> Option<RunClass> {
    match status {
        Some(401 | 403) => return Some(RunClass::Auth),
        Some(402 | 429) => return Some(RunClass::Quota),
        Some(400 | 404 | 413 | 422) => return Some(RunClass::Rejected),
        Some(500..=599) => return Some(RunClass::Unavailable),
        _ => {}
    }
    const WORDS: &[(RunClass, &[&str])] = &[
        (RunClass::PolicyDenied, &["policy_denied"]),
        (
            RunClass::Quota,
            &[
                "rate limit",
                "rate_limit",
                "quota",
                "usage limit",
                "usage balance",
                "insufficient credit",
                "too many requests",
            ],
        ),
        (
            RunClass::Auth,
            &[
                "unauthorized",
                "authentication",
                "invalid api key",
                "invalid_api_key",
                "invalid x-api-key",
                "not logged in",
                "/login",
                "no api key",
            ],
        ),
        (
            RunClass::Rejected,
            &[
                "model not found",
                "model_not_found",
                "unknown model",
                "prompt is too long",
                "context length",
                "context_length_exceeded",
                "unknown option",
                "unexpected argument",
                "invalid_request",
            ],
        ),
        (
            RunClass::Unavailable,
            &[
                "overloaded",
                "connection refused",
                "econnrefused",
                "service unavailable",
                "could not connect",
                "network error",
                "command not found",
            ],
        ),
    ];
    let message = message.to_lowercase();
    WORDS
        .iter()
        .find(|(_, words)| words.iter().any(|word| message.contains(word)))
        .map(|&(class, _)| class)
}

/// "retry after 30s", "Retry-After: 30", "try again in 2 minutes".
fn retry_after_secs(message: &str) -> Option<u64> {
    static AFTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(?:retry[- _]after|try again in)\D{0,3}(\d+)\s*(h|m|s)?").unwrap());
    let found = AFTER.captures(message)?;
    let number: u64 = found[1].parse().ok()?;
    let unit = match found.get(2).map(|u| u.as_str()) {
        Some("h" | "H") => 3600,
        Some("m" | "M") => 60,
        _ => 1,
    };
    number.checked_mul(unit)
}

/// A whole JSON document (an array counts as its elements), or else every line that is a JSON object.
fn events(out: &str) -> Vec<Value> {
    match serde_json::from_str(out) {
        Ok(Value::Array(items)) => items,
        Ok(value @ Value::Object(_)) => vec![value],
        _ => out
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
            .filter(Value::is_object)
            .collect(),
    }
}

fn text_of<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

fn number(value: &Value, pointer: &str) -> Option<u64> {
    value.pointer(pointer).and_then(Value::as_u64)
}

fn add(total: &mut Option<u64>, value: &Value, pointer: &str) {
    if let Some(more) = number(value, pointer) {
        *total = Some(total.unwrap_or(0) + more);
    }
}

/// Claude Code, Qwen Code and ABP's headless agent: the last `{"type":"result"}`.
fn result_event(out: &str) -> Parsed {
    let events = events(out);
    let Some(end) = events.iter().rev().find(|e| text_of(e, "/type") == "result") else {
        return Parsed::default();
    };
    let mut parsed = Parsed {
        ended: true,
        denied: end["permission_denials"].as_array().map_or(0, |d| d.len() as u32),
        ..Parsed::default()
    };
    // Claude's `input_tokens` leaves the cached ones out.
    for key in [
        "/usage/input_tokens",
        "/usage/cache_read_input_tokens",
        "/usage/cache_creation_input_tokens",
    ] {
        add(&mut parsed.usage.input_tokens, end, key);
    }
    parsed.usage.output_tokens = number(end, "/usage/output_tokens");
    parsed.usage.cost_usd = end["total_cost_usd"].as_f64();

    let subtype = text_of(end, "/subtype");
    let result = text_of(end, "/result");
    let stop = text_of(end, "/stop_reason");
    if end["is_error"].as_bool() == Some(true) || subtype.starts_with("error") {
        let mut message: Vec<&str> = end["errors"]
            .as_array()
            .map(|errors| errors.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        message.extend([text_of(end, "/error/message"), result, subtype]);
        message.retain(|part| !part.is_empty());
        let message = message.join("; ");
        parsed.failure = Some(match (stop, subtype) {
            ("refusal", _) => Failure::of(RunClass::Refused, message),
            (_, "error_max_turns" | "error_max_budget_usd") => Failure::of(RunClass::CutShort, message),
            (_, "error_max_structured_output_retries") => Failure::of(RunClass::Empty, message),
            _ => Failure {
                status: end["api_error_status"].as_u64(),
                ..Failure::new(message)
            },
        });
        return parsed;
    }
    if stop == "max_tokens" {
        parsed.failure = Some(Failure::of(RunClass::CutShort, "stopped at max_tokens"));
    }
    parsed.report = match end.get("structured_output") {
        Some(structured) if result.is_empty() && !structured.is_null() => structured.to_string(),
        _ => result.to_string(),
    };
    parsed
}

/// `codex exec --json`: `turn.completed` or `turn.failed` ends a turn; an `error` event before them may be a
/// reconnect notice.
fn codex(out: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut stream_error = None;
    for event in events(out) {
        match text_of(&event, "/type") {
            "turn.completed" => {
                parsed.ended = true;
                parsed.failure = None;
                let usage = &mut parsed.usage;
                add(&mut usage.input_tokens, &event, "/usage/input_tokens");
                add(&mut usage.output_tokens, &event, "/usage/output_tokens");
                add(&mut usage.reasoning_tokens, &event, "/usage/reasoning_output_tokens");
            }
            "turn.failed" => {
                parsed.ended = true;
                parsed.failure = Some(Failure::new(text_of(&event, "/error/message")));
            }
            "error" => stream_error = Some(text_of(&event, "/message").to_string()),
            "item.completed" => {
                if text_of(&event, "/item/type") == "agent_message" {
                    parsed.report = text_of(&event, "/item/text").to_string();
                }
                if text_of(&event, "/item/status") == "declined" {
                    parsed.denied += 1;
                }
            }
            _ => {}
        }
    }
    if !parsed.ended {
        parsed.failure = stream_error.map(Failure::new);
    }
    parsed
}

/// `opencode run --format json`: it exits 0 on a failed call and says so in an `error` event.
fn opencode(out: &str) -> Parsed {
    let mut parsed = Parsed::default();
    let mut message_id = String::new();
    for event in events(out) {
        match text_of(&event, "/type") {
            "error" => {
                let name = text_of(&event, "/error/name");
                let detail = text_of(&event, "/error/data/message");
                parsed.failure = Some(Failure {
                    status: number(&event, "/error/data/statusCode"),
                    ..Failure::new(format!("{name}: {detail}"))
                });
            }
            "text" => {
                // The report is the text of the last message.
                let id = text_of(&event, "/part/messageID");
                if id != message_id {
                    message_id = id.to_string();
                    parsed.report.clear();
                }
                parsed.report.push_str(text_of(&event, "/part/text"));
            }
            "tool_use" => {
                let error = text_of(&event, "/part/state/error").to_lowercase();
                if ["rejected", "permission", "denied"]
                    .iter()
                    .any(|word| error.contains(word))
                {
                    parsed.denied += 1;
                }
            }
            "step_finish" => {
                let reason = text_of(&event, "/part/reason");
                // "tool-calls" means another step has to follow.
                parsed.ended = matches!(reason, "stop" | "length");
                if reason == "length" {
                    parsed.failure = Some(Failure::of(RunClass::CutShort, "stopped at the length limit"));
                }
                let usage = &mut parsed.usage;
                add(&mut usage.input_tokens, &event, "/part/tokens/input");
                add(&mut usage.output_tokens, &event, "/part/tokens/output");
                add(&mut usage.reasoning_tokens, &event, "/part/tokens/reasoning");
                if let Some(cost) = event.pointer("/part/cost").and_then(Value::as_f64) {
                    usage.cost_usd = Some(usage.cost_usd.unwrap_or(0.0) + cost);
                }
            }
            _ => {}
        }
    }
    parsed
}

/// `openclaw agent --json`: an envelope with `status`, or the gateway's `payloads` (also under `result`).
fn openclaw(out: &str) -> Parsed {
    let events = events(out);
    let Some(end) = events
        .iter()
        .rev()
        .find(|e| ["status", "payloads", "result"].iter().any(|key| e.get(key).is_some()))
    else {
        return Parsed::default();
    };
    let body = end.get("result").unwrap_or(end);
    let mut parsed = Parsed {
        ended: true,
        usage: Usage {
            input_tokens: number(end, "/usage/input"),
            output_tokens: number(end, "/usage/output"),
            cost_usd: end["costUsd"].as_f64(),
            ..Usage::default()
        },
        ..Parsed::default()
    };
    let status = text_of(end, "/status");
    if matches!(status, "error" | "failed" | "timeout" | "cancelled") {
        let message = format!("{}: {}", text_of(end, "/error/kind"), text_of(end, "/error/message"));
        parsed.failure = Some(match status {
            "timeout" => Failure::of(RunClass::Timeout, message),
            "cancelled" => Failure::of(RunClass::Interrupted, message),
            _ => Failure::new(message),
        });
        return parsed;
    }
    parsed.report = match end["final"].as_str() {
        Some(text) => text.to_string(),
        None => body["payloads"]
            .as_array()
            .map(|payloads| {
                payloads
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
    };
    parsed
}

/// `grok -p --output-format json`: a document with `stopReason`, or `{"type":"error"}`.
fn grok(out: &str) -> Parsed {
    let mut parsed = Parsed::default();
    for event in events(out) {
        if text_of(&event, "/type") == "error" {
            parsed.failure = Some(Failure::new(text_of(&event, "/message")));
            continue;
        }
        let stop = text_of(&event, "/stopReason").to_lowercase();
        if stop.is_empty() {
            continue;
        }
        parsed.ended = true;
        parsed.report = text_of(&event, "/text").to_string();
        parsed.usage.input_tokens = number(&event, "/usage/input_tokens");
        parsed.usage.output_tokens = number(&event, "/usage/output_tokens");
        match stop.as_str() {
            // A headless run cancels at the first tool call that would have to ask.
            "cancelled" => {
                parsed.denied += 1;
                parsed.failure = Some(Failure::of(
                    RunClass::Refused,
                    "cancelled at a tool call that needs approval",
                ));
            }
            "maxtokens" | "max_tokens" | "maxturnrequests" | "max_turn_requests" => {
                parsed.failure = Some(Failure::of(RunClass::CutShort, stop.clone()));
            }
            "refusal" => parsed.failure = Some(Failure::of(RunClass::Refused, "refusal")),
            _ => {}
        }
    }
    parsed
}

/// Harnesses whose stdout is only the answer: the exit status is all the structure there is.
fn plain(exit: &SandboxExit) -> Parsed {
    let out = exit.stdout.trim();
    let answered = exit.exit_code == Some(0);
    Parsed {
        ended: answered && !out.is_empty(),
        report: if answered { out.to_string() } else { String::new() },
        warnings: vec!["no structured end event; judged from the exit status".into()],
        ..Parsed::default()
    }
}

/// The `text` lane: one OpenAI Chat completion, or its error body.
fn chat_completion(out: &str) -> Parsed {
    let Ok(body) = serde_json::from_str::<Value>(out) else {
        return Parsed::default();
    };
    let mut parsed = Parsed {
        usage: Usage {
            input_tokens: number(&body, "/usage/prompt_tokens"),
            output_tokens: number(&body, "/usage/completion_tokens"),
            reasoning_tokens: number(&body, "/usage/completion_tokens_details/reasoning_tokens"),
            cost_usd: None,
        },
        ..Parsed::default()
    };
    if let Some(error) = body.get("error").filter(|e| !e.is_null()) {
        parsed.ended = true;
        parsed.failure = Some(Failure {
            status: error["code"].as_u64(),
            ..Failure::new(format!(
                "{} {} {}",
                text_of(error, "/type"),
                text_of(error, "/code"),
                text_of(error, "/message")
            ))
        });
        return parsed;
    }
    let finish = text_of(&body, "/choices/0/finish_reason");
    parsed.ended = !finish.is_empty();
    parsed.report = text_of(&body, "/choices/0/message/content").to_string();
    let refusal = text_of(&body, "/choices/0/message/refusal");
    if finish == "content_filter" || !refusal.is_empty() {
        parsed.failure = Some(Failure::of(RunClass::Refused, "the model refused"));
    } else if finish == "length" {
        parsed.failure = Some(Failure::of(RunClass::CutShort, "stopped at max_tokens"));
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exit(code: i32, stdout: &str, stderr: &str) -> SandboxExit {
        SandboxExit {
            exit_code: Some(code),
            timed_out: false,
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    macro_rules! fixture {
        ($name:literal) => {
            include_str!(concat!("../tests/fixtures/lanes/", $name))
        };
    }

    /// Each lane's failing fixtures, then the successful one: (lane, exit code, stdout, stderr, class).
    #[test]
    fn every_lane_judges_its_fixtures() {
        use RunClass::*;
        let cases: &[(&str, i32, &str, &str, RunClass)] = &[
            ("claude", 1, fixture!("claude.auth.json"), "", Auth),
            ("claude", 1, fixture!("claude.max_turns.json"), "", CutShort),
            ("claude", 0, fixture!("claude.denied.json"), "", Refused),
            ("claude", 0, fixture!("claude.ok.json"), "", Ok),
            ("codex", 1, fixture!("codex.quota.jsonl"), "", Quota),
            ("codex", 0, fixture!("codex.ok.jsonl"), "", Ok),
            ("opencode", 0, fixture!("opencode.error.jsonl"), "", Auth),
            ("opencode", 0, fixture!("opencode.ok.jsonl"), "", Ok),
            ("openclaw", 1, fixture!("openclaw.error.json"), "", Unavailable),
            ("openclaw", 0, fixture!("openclaw.ok.json"), "", Ok),
            ("grok", 1, fixture!("grok.quota.json"), "", Quota),
            ("grok", 0, fixture!("grok.cancelled.json"), "", Refused),
            ("grok", 0, fixture!("grok.ok.json"), "", Ok),
            ("agy", 1, "", fixture!("agy.auth.stderr"), Auth),
            ("agy", 0, fixture!("agy.ok.txt"), "", Ok),
            ("hermes", 1, "", fixture!("hermes.rejected.stderr"), Rejected),
            ("hermes", 0, fixture!("hermes.ok.txt"), "", Ok),
            ("qwen", 1, fixture!("qwen.error.json"), "", Unavailable),
            ("qwen", 0, fixture!("qwen.ok.json"), "", Ok),
            ("abp", 1, fixture!("abp.policy.jsonl"), "", PolicyDenied),
            ("abp", 0, fixture!("abp.ok.jsonl"), "", Ok),
            ("text", 0, fixture!("text.length.json"), "", CutShort),
            ("text", 1, fixture!("text.error.json"), "", Quota),
            ("text", 0, fixture!("text.ok.json"), "", Ok),
        ];
        for &(lane, code, stdout, stderr, class) in cases {
            let got = judge(lane, &exit(code, stdout, stderr));
            assert_eq!(got.class, class, "{lane}: {stdout}{stderr} -> {got:?}");
            if class == Ok {
                assert!(got.report.contains("done"), "{lane}: {got:?}");
            }
        }
        for lane in LANES {
            let has = |ok: bool| cases.iter().any(|c| c.0 == *lane && (c.4 == Ok) == ok);
            assert!(has(false) && has(true), "{lane}");
        }
    }

    #[test]
    fn judge_reads_usage_cost_and_denials() {
        let claude = judge("claude", &exit(0, fixture!("claude.ok.json"), ""));
        assert_eq!(claude.usage.input_tokens, Some(120));
        assert_eq!(claude.usage.output_tokens, Some(12));
        assert_eq!(claude.usage.cost_usd, Some(0.5));
        assert_eq!(claude.denied_tool_calls, 1);
        assert_eq!(claude.warnings, ["1 tool call(s) denied"]);
        let codex = judge("codex", &exit(0, fixture!("codex.ok.jsonl"), ""));
        assert_eq!(codex.usage.reasoning_tokens, Some(3));
        assert_eq!(codex.denied_tool_calls, 1);
        let opencode = judge("opencode", &exit(0, fixture!("opencode.ok.jsonl"), ""));
        assert_eq!(opencode.usage.input_tokens, Some(30));
        assert_eq!(opencode.report, "All done.");
    }

    #[test]
    fn judge_timeouts_signals_and_missing_end_events() {
        let ok = fixture!("claude.ok.json");
        let mut late = exit(0, ok, "");
        late.timed_out = true;
        assert_eq!(judge("claude", &late).class, RunClass::Timeout);
        let mut killed = exit(0, ok, "");
        killed.exit_code = None;
        assert_eq!(judge("claude", &killed).class, RunClass::Interrupted);
        let terminated = judge("claude", &exit(143, "", ""));
        assert_eq!(terminated.class, RunClass::Interrupted);
        for lane in LANES {
            let class = |code| judge(lane, &exit(code, "  ", "")).class;
            assert_eq!(class(0), RunClass::NoOutput, "{lane}");
            assert_eq!(class(127), RunClass::Unavailable, "{lane}");
        }
        let half = r#"{"type":"turn.started"}"#;
        assert_eq!(judge("codex", &exit(0, half, "")).class, RunClass::CutShort);
        let empty = r#"{"type":"result","subtype":"success","result":""}"#;
        assert_eq!(judge("claude", &exit(0, empty, "")).class, RunClass::Empty);
        assert_eq!(judge("nope", &exit(0, ok, "")).class, RunClass::Usage);
    }

    /// An answer that talks about errors stays an answer.
    #[test]
    fn judge_never_reads_model_prose() {
        let out = r#"{"type":"result","subtype":"success","result":"Fixed the 401 unauthorized rate limit bug."}"#;
        let got = judge("claude", &exit(0, out, ""));
        assert_eq!(got.class, RunClass::Ok);
        assert_eq!(got.retry_after_secs, None);
    }

    #[test]
    fn judge_reads_retry_after_from_the_error() {
        let out = r#"{"type":"error","message":"429 rate limit, try again in 2 minutes"}"#;
        let got = judge("grok", &exit(1, out, ""));
        assert_eq!((got.class, got.retry_after_secs), (RunClass::Quota, Some(120)));
        let got = judge("hermes", &exit(1, "", "quota exceeded. Retry-After: 30"));
        assert_eq!(got.retry_after_secs, Some(30));
    }
}
