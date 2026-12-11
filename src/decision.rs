//! System One: typed decisions with a probability per option, answered by any chat model.
//!
//! The request and the reply follow the public shape of the `/v1/systemone` API (a state, up to 64 typed questions, and per
//! question the probability of every allowed option), so clients written for it work against this hub by changing the base
//! address. Nothing is generated: each question is put to the model as a lettered multiple choice, the model is asked for one
//! token, and the probabilities of the option letters among that token's candidates are read. The answer can therefore never fall
//! outside the list, and "the model is not sure" is a number.
//!
//! Question types:
//! - `noul`: yes or no; the answer is the probability of yes;
//! - `choice`: one of up to 26 labels (an object `label -> description or null`);
//! - `score`: levels `0..n-1` (an array of descriptions, up to 26); the answer is the expected level.
//!
//! This module is pure: it parses and validates a request, builds the chat request for one question, reads the candidate
//! probabilities out of a reply, and does the maths. The caller supplies the function that sends a chat request to a loaded
//! model (`run`), so the same code serves llama.cpp and Rigel and is tested without a model. Decision models that carry their own
//! head (Rigel's `server-decision.cpp`) are a different path and are not touched.
//!
//! Limits, stated because they are real: scoring needs a model that can return the top candidate probabilities of its first
//! token; a model that wants to think first must have thinking switched off (the request sets `enable_thinking: false`); the
//! order of the options in the prompt is alphabetical by label for `choice` (JSON objects carry no order here), which can move a
//! probability by a few points, so ask the same question with different labels if it matters.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

pub const MAX_QUESTIONS: usize = 64;
/// Letters A to Z: the most options a chat model is asked to choose between.
pub const MAX_OPTIONS: usize = 26;
const TOP_LOGPROBS: u32 = 20;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Noul { yes: Option<String>, no: Option<String> },
    Choice { options: Vec<(String, Option<String>)> },
    Score { levels: Vec<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub id: String,
    pub instructions: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub state: String,
    pub questions: Vec<Question>,
}

fn text_of(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

fn describe(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(text_of(other)).filter(|s| !s.trim().is_empty()),
    }
}

/// Validate a request body.
pub fn parse_request(body: &Value) -> Result<Request, String> {
    let state = match body.get("state") {
        None | Some(Value::Null) => return Err("`state` is required".into()),
        Some(v) => text_of(v),
    };
    let qs = body
        .get("questions")
        .and_then(Value::as_object)
        .ok_or("`questions` must be an object of id to question")?;
    if qs.is_empty() || qs.len() > MAX_QUESTIONS {
        return Err(format!(
            "`questions` must hold 1 to {MAX_QUESTIONS} questions, it holds {}",
            qs.len()
        ));
    }
    let mut questions = Vec::new();
    for (id, q) in qs {
        let ty = q
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("question `{id}`: `type` is required"))?;
        let instructions = q.get("instructions").map(text_of).unwrap_or_default();
        let criteria = q.get("criteria");
        let kind = match ty {
            "noul" => {
                let g = |k: &str| criteria.and_then(|c| c.get(k)).and_then(describe);
                Kind::Noul {
                    yes: g("true"),
                    no: g("false"),
                }
            }
            "choice" => {
                let obj = criteria.and_then(Value::as_object).ok_or_else(|| {
                    format!("question `{id}`: a choice needs `criteria` as an object of label to description")
                })?;
                if obj.is_empty() || obj.len() > MAX_OPTIONS {
                    return Err(format!(
                        "question `{id}`: a choice needs 1 to {MAX_OPTIONS} labels for a chat model, it has {}",
                        obj.len()
                    ));
                }
                Kind::Choice {
                    options: obj.iter().map(|(k, v)| (k.clone(), describe(v))).collect(),
                }
            }
            "score" => {
                let arr = criteria.and_then(Value::as_array).ok_or_else(|| {
                    format!("question `{id}`: a score needs `criteria` as an array of level descriptions")
                })?;
                if arr.is_empty() || arr.len() > MAX_OPTIONS {
                    return Err(format!(
                        "question `{id}`: a score needs 1 to {MAX_OPTIONS} levels for a chat model, it has {}",
                        arr.len()
                    ));
                }
                Kind::Score {
                    levels: arr.iter().map(text_of).collect(),
                }
            }
            other => {
                return Err(format!(
                    "question `{id}`: unknown type `{other}` (noul, choice or score)"
                ))
            }
        };
        questions.push(Question {
            id: id.clone(),
            instructions,
            kind,
        });
    }
    Ok(Request { state, questions })
}

fn letter(i: usize) -> String {
    ((b'A' + i as u8) as char).to_string()
}

/// The option lines of a question: `(letter, text)` in answer order.
fn options(q: &Question) -> Vec<(String, String)> {
    match &q.kind {
        Kind::Noul { yes, no } => vec![
            (
                "A".into(),
                format!("yes{}", yes.as_ref().map(|d| format!(": {d}")).unwrap_or_default()),
            ),
            (
                "B".into(),
                format!("no{}", no.as_ref().map(|d| format!(": {d}")).unwrap_or_default()),
            ),
        ],
        Kind::Choice { options } => options
            .iter()
            .enumerate()
            .map(|(i, (label, d))| {
                (
                    letter(i),
                    format!("{label}{}", d.as_ref().map(|d| format!(": {d}")).unwrap_or_default()),
                )
            })
            .collect(),
        Kind::Score { levels } => levels
            .iter()
            .enumerate()
            .map(|(i, d)| (letter(i), format!("level {i}: {d}")))
            .collect(),
    }
}

/// The chat request that puts one question to the model. The state comes first so that every question about one state shares the
/// same prompt start, which the engine's prompt cache reads once. Returns the request and the option letters.
pub fn chat_request(model: &str, state: &str, q: &Question) -> (Value, Vec<String>) {
    let opts = options(q);
    let mut question = String::new();
    if !q.instructions.trim().is_empty() {
        question.push_str(q.instructions.trim());
    } else {
        question.push_str("Choose the option that fits the state best.");
    }
    question.push_str("\n\nOPTIONS:\n");
    for (l, text) in &opts {
        question.push_str(&format!("{l}. {text}\n"));
    }
    question.push_str("\nAnswer with the letter of one option and nothing else.");
    let body = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": "You judge a STATE. You get one QUESTION with lettered OPTIONS. Reply with exactly one capital letter, the letter of the best option. Do not explain."},
            {"role": "user", "content": format!("STATE:\n{state}\n\nQUESTION: {question}")},
        ],
        "max_tokens": 1,
        "temperature": 0,
        "logprobs": true,
        "top_logprobs": TOP_LOGPROBS,
        "cache_prompt": true,
        "stream": false,
        "chat_template_kwargs": {"enable_thinking": false},
    });
    (body, opts.into_iter().map(|(l, _)| l).collect())
}

/// The candidates `(token, logprob)` of the first generated token, from a chat reply (OpenAI shape) or a completion reply.
pub fn top_candidates(reply: &Value) -> Result<Vec<(String, f64)>, String> {
    let choice = reply
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or("the reply has no choices")?;
    let lp = choice
        .get("logprobs")
        .filter(|v| !v.is_null())
        .ok_or("the model returned no logprobs; it cannot score options")?;
    // chat shape: logprobs.content[0].top_logprobs = [{token, logprob}]
    if let Some(first) = lp.get("content").and_then(|c| c.get(0)) {
        if let Some(list) = first.get("top_logprobs").and_then(Value::as_array) {
            let mut out: Vec<(String, f64)> = list
                .iter()
                .filter_map(|e| Some((e.get("token")?.as_str()?.to_string(), e.get("logprob")?.as_f64()?)))
                .collect();
            if out.is_empty() {
                if let (Some(t), Some(p)) = (
                    first.get("token").and_then(Value::as_str),
                    first.get("logprob").and_then(Value::as_f64),
                ) {
                    out.push((t.to_string(), p));
                }
            }
            return Ok(out);
        }
    }
    // completion shape: logprobs.top_logprobs[0] = {token: logprob}
    if let Some(map) = lp.get("top_logprobs").and_then(|t| t.get(0)).and_then(Value::as_object) {
        return Ok(map.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect());
    }
    Err("the reply's logprobs have no candidates for the first token".into())
}

/// Probabilities of the options.
#[derive(Debug, Clone, PartialEq)]
pub struct Dist {
    /// In option order, summing to 1.
    pub probs: Vec<f64>,
    /// How much of the model's own probability was on the option letters before renormalising (0..1).
    pub coverage: f64,
}

/// Read the probability of each option letter from the candidates (a letter may arrive as `A`, ` A` or `a`; the probabilities of
/// the spellings are added), then renormalise over the options.
pub fn distribution(candidates: &[(String, f64)], letters: &[String]) -> Result<Dist, String> {
    let mut mass = vec![0.0f64; letters.len()];
    for (tok, logprob) in candidates {
        let t = tok.trim();
        if t.chars().count() != 1 {
            continue;
        }
        if let Some(i) = letters.iter().position(|l| l.eq_ignore_ascii_case(t)) {
            mass[i] += logprob.exp();
        }
    }
    let total: f64 = mass.iter().sum();
    if total.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) || !total.is_finite() {
        return Err(
            "none of the option letters is among the model's top candidates; the model did not answer with a letter"
                .into(),
        );
    }
    Ok(Dist {
        probs: mass.iter().map(|m| m / total).collect(),
        coverage: total.min(1.0),
    })
}

/// 1 when one option holds all the mass, 0 when the options are equally likely: `1 - H / ln(n)`.
pub fn confidence(probs: &[f64]) -> f64 {
    let n = probs.len();
    if n < 2 {
        return 1.0;
    }
    let h: f64 = probs.iter().filter(|p| **p > 0.0).map(|p| -p * p.ln()).sum();
    (1.0 - h / (n as f64).ln()).clamp(0.0, 1.0)
}

fn round6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// The reply entry of one question.
pub fn answer(q: &Question, dist: &Dist) -> Value {
    let conf = round6(confidence(&dist.probs));
    let cov = round6(dist.coverage);
    match &q.kind {
        Kind::Noul { .. } => {
            json!({"type": "noul", "noul": round6(dist.probs[0]), "confidence": conf, "coverage": cov})
        }
        Kind::Choice { options } => {
            let best = dist
                .probs
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .map(|(i, _)| i)
                .unwrap_or(0);
            let mut probs = Map::new();
            for (i, (label, _)) in options.iter().enumerate() {
                probs.insert(label.clone(), json!(round6(dist.probs[i])));
            }
            json!({"type": "choice", "choice": options[best].0, "probabilities": probs, "confidence": conf, "coverage": cov})
        }
        Kind::Score { levels } => {
            let expected: f64 = dist.probs.iter().enumerate().map(|(i, p)| i as f64 * p).sum();
            let mut legend = Map::new();
            let mut probs = Map::new();
            for (i, d) in levels.iter().enumerate() {
                legend.insert(i.to_string(), json!(d));
                probs.insert(i.to_string(), json!(round6(dist.probs[i])));
            }
            json!({"type": "score", "score": round6(expected), "legend": legend, "probabilities": probs, "confidence": conf, "coverage": cov})
        }
    }
}

fn kind_name(q: &Question) -> &'static str {
    match q.kind {
        Kind::Noul { .. } => "noul",
        Kind::Choice { .. } => "choice",
        Kind::Score { .. } => "score",
    }
}

/// The entry of one question from the model's reply (or its failure, which is reported in the question's place).
fn entry(q: &Question, letters: &[String], reply: Result<Value, String>) -> Value {
    match reply
        .and_then(|r| top_candidates(&r))
        .and_then(|c| distribution(&c, letters))
    {
        Ok(d) => answer(q, &d),
        Err(e) => json!({"type": kind_name(q), "error": e}),
    }
}

/// Answer every question. `send` takes a chat request and returns the model's reply. A question that fails is reported in
/// its place as `{"error": "..."}` and the others still answer.
pub fn run(model: &str, req: &Request, send: &mut dyn FnMut(&Value) -> Result<Value, String>) -> Value {
    let mut answers = BTreeMap::new();
    for q in &req.questions {
        let (body, letters) = chat_request(model, &req.state, q);
        let reply = send(&body);
        answers.insert(q.id.clone(), entry(q, &letters, reply));
    }
    json!({"model": model, "answers": answers})
}

/// The same for a sender that is asynchronous (the hub's own chat route).
pub async fn run_async<F, Fut>(model: &str, req: &Request, mut send: F) -> Value
where
    F: FnMut(Value) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let mut answers = BTreeMap::new();
    for q in &req.questions {
        let (body, letters) = chat_request(model, &req.state, q);
        let reply = send(body).await;
        answers.insert(q.id.clone(), entry(q, &letters, reply));
    }
    json!({"model": model, "answers": answers})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req() -> Request {
        parse_request(&json!({
            "state": {"lines": 340, "tests": false},
            "questions": {
                "risky": {"type": "noul", "instructions": "Is this change risky?"},
                "review": {"type": "choice", "instructions": "What should the reviewer do?",
                           "criteria": {"merge": null, "request changes": "needs work", "close": null}},
                "severity": {"type": "score", "criteria": ["none", "minor", "blocked"]}
            }
        }))
        .unwrap()
    }

    fn reply(pairs: &[(&str, f64)]) -> Value {
        let top: Vec<Value> = pairs
            .iter()
            .map(|(t, p)| json!({"token": t, "logprob": p.ln()}))
            .collect();
        json!({"choices": [{"logprobs": {"content": [{"token": pairs[0].0, "logprob": pairs[0].1.ln(), "top_logprobs": top}]}}]})
    }

    #[test]
    fn requests_are_validated_with_clear_errors() {
        assert!(parse_request(&json!({"questions": {}})).unwrap_err().contains("state"));
        assert!(parse_request(&json!({"state": "x", "questions": {}}))
            .unwrap_err()
            .contains("1 to 64"));
        assert!(
            parse_request(&json!({"state": "x", "questions": {"q": {"type": "pick"}}}))
                .unwrap_err()
                .contains("unknown type `pick`")
        );
        assert!(
            parse_request(&json!({"state": "x", "questions": {"q": {"type": "choice"}}}))
                .unwrap_err()
                .contains("criteria")
        );
        let many: Map<String, Value> = (0..27).map(|i| (format!("l{i}"), Value::Null)).collect();
        let e = parse_request(&json!({"state": "x", "questions": {"q": {"type": "choice", "criteria": many}}}))
            .unwrap_err();
        assert!(e.contains("1 to 26") && e.contains("27"), "{e}");
        let mut big = Map::new();
        for i in 0..65 {
            big.insert(format!("q{i}"), json!({"type": "noul"}));
        }
        assert!(parse_request(&json!({"state": "x", "questions": big})).is_err());
    }

    #[test]
    fn the_state_is_text_or_pretty_json() {
        assert_eq!(
            parse_request(&json!({"state": "hello", "questions": {"q": {"type": "noul"}}}))
                .unwrap()
                .state,
            "hello"
        );
        assert!(req().state.contains("\"lines\": 340"));
    }

    #[test]
    fn the_prompt_puts_the_state_first_and_lists_lettered_options() {
        let r = req();
        let q = r.questions.iter().find(|q| q.id == "review").unwrap();
        let (body, letters) = chat_request("m", &r.state, q);
        assert_eq!(letters, vec!["A", "B", "C"]);
        let user = body["messages"][1]["content"].as_str().unwrap();
        assert!(user.starts_with("STATE:\n"));
        assert!(user.find("STATE:").unwrap() < user.find("QUESTION:").unwrap());
        // choice labels come out in the object's (alphabetical) order
        assert!(
            user.contains("A. close") && user.contains("B. merge") && user.contains("C. request changes: needs work"),
            "{user}"
        );
        assert_eq!(
            (body["max_tokens"].clone(), body["logprobs"].clone()),
            (json!(1), json!(true))
        );
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], json!(false));
    }

    #[test]
    fn two_questions_about_one_state_share_a_prompt_start() {
        let r = req();
        let (a, _) = chat_request("m", &r.state, &r.questions[0]);
        let (b, _) = chat_request("m", &r.state, &r.questions[1]);
        let ua = a["messages"][1]["content"].as_str().unwrap();
        let ub = b["messages"][1]["content"].as_str().unwrap();
        let cut = ua.find("QUESTION:").unwrap();
        assert_eq!(&ua[..cut], &ub[..cut]);
        assert_eq!(a["messages"][0], b["messages"][0]);
    }

    #[test]
    fn letter_spellings_add_up_and_the_rest_is_ignored() {
        let cands = vec![
            ("A".to_string(), 0.5f64.ln()),
            (" A".to_string(), 0.1f64.ln()),
            ("B".to_string(), 0.2f64.ln()),
            ("The".to_string(), 0.15f64.ln()),
        ];
        let d = distribution(&cands, &["A".into(), "B".into()]).unwrap();
        assert!((d.probs[0] - 0.6 / 0.8).abs() < 1e-12 && (d.probs[1] - 0.2 / 0.8).abs() < 1e-12);
        assert!((d.coverage - 0.8).abs() < 1e-12);
        assert!((d.probs.iter().sum::<f64>() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn a_model_that_does_not_answer_with_a_letter_is_an_error() {
        let cands = vec![("The".to_string(), -0.1), ("I".to_string(), -2.0)];
        assert!(distribution(&cands, &["A".into(), "B".into()])
            .unwrap_err()
            .contains("letter"));
    }

    #[test]
    fn confidence_runs_from_flat_to_certain() {
        assert!((confidence(&[0.25; 4])).abs() < 1e-12);
        assert!((confidence(&[1.0, 0.0, 0.0]) - 1.0).abs() < 1e-12);
        assert_eq!(confidence(&[1.0]), 1.0);
        let mid = confidence(&[0.8, 0.1, 0.1]);
        assert!(mid > 0.2 && mid < 0.8, "{mid}");
    }

    #[test]
    fn both_reply_shapes_are_read() {
        let c = top_candidates(&reply(&[("A", 0.7), ("B", 0.3)])).unwrap();
        assert_eq!(c.len(), 2);
        let completion = json!({"choices": [{"logprobs": {"top_logprobs": [{"A": -0.1, "B": -2.5}]}}]});
        assert_eq!(top_candidates(&completion).unwrap().len(), 2);
        assert!(top_candidates(&json!({"choices": [{"logprobs": null}]}))
            .unwrap_err()
            .contains("no logprobs"));
        assert!(top_candidates(&json!({})).is_err());
    }

    #[test]
    fn answers_have_the_documented_shapes() {
        let r = req();
        let mut send = |body: &Value| -> Result<Value, String> {
            let user = body["messages"][1]["content"].as_str().unwrap();
            if user.contains("risky") {
                Ok(reply(&[("A", 0.8), ("B", 0.2)]))
            } else if user.contains("reviewer") {
                Ok(reply(&[("B", 0.6), ("A", 0.3), ("C", 0.1)]))
            } else {
                Ok(reply(&[("C", 0.5), ("B", 0.5)]))
            }
        };
        let out = run("m", &r, &mut send);
        let a = &out["answers"];
        assert_eq!(a["risky"]["type"], "noul");
        assert!((a["risky"]["noul"].as_f64().unwrap() - 0.8).abs() < 1e-9);
        assert_eq!(a["review"]["choice"], "merge");
        assert!((a["review"]["probabilities"]["merge"].as_f64().unwrap() - 0.6).abs() < 1e-9);
        assert!(
            (a["review"]["probabilities"]
                .as_object()
                .unwrap()
                .values()
                .map(|v| v.as_f64().unwrap())
                .sum::<f64>()
                - 1.0)
                .abs()
                < 1e-5
        );
        // score: P(level1)=P(level2)=0.5 -> expected 1.5
        assert!((a["severity"]["score"].as_f64().unwrap() - 1.5).abs() < 1e-9);
        assert_eq!(a["severity"]["legend"]["2"], "blocked");
        assert!(a["risky"]["coverage"].as_f64().unwrap() > 0.99);
    }

    #[test]
    fn one_failed_question_does_not_take_the_others_down() {
        let r = req();
        let mut n = 0;
        let mut send = |_: &Value| -> Result<Value, String> {
            n += 1;
            if n == 2 {
                Err("backend busy".into())
            } else {
                Ok(reply(&[("A", 0.9), ("B", 0.1)]))
            }
        };
        let out = run("m", &r, &mut send);
        let errors = out["answers"]
            .as_object()
            .unwrap()
            .values()
            .filter(|v| v.get("error").is_some())
            .count();
        assert_eq!(errors, 1);
        assert_eq!(out["answers"].as_object().unwrap().len(), 3);
    }
}
