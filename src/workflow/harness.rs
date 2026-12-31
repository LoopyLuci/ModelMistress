//! The harness around a run: budgets, the Do-Not list, the loop guard, and the files a long run keeps.
//!
//! None of this asks the model for permission. A budget is a counter checked before the next step. A
//! forbidden action is refused by a pattern match on the tool, the prompt, or the code, and the refusal
//! is appended to the audit log. The model can disagree. It cannot raise the cap or skip the check.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;
use serde_json::Value;

use super::expr;
use super::types::{BudgetLimits, WorkflowGraph, WorkflowState};
use crate::loop_guard::{LoopGuard, LoopGuardConfig};

/// One Do-Not rule that a piece of text tripped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyHit {
    pub rule: &'static str,
    pub detail: String,
}

/// The rules ModelMistress does not let a workflow break, whatever the graph or the model says.
pub fn policy_hits(text: &str) -> Vec<PolicyHit> {
    if text.trim().is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if regex(TLS).is_match(text) {
        hits.push(hit("no_tls_change", "refusing a change to TLS"));
    }
    if regex(TARGET_GATE).is_match(text) {
        hits.push(hit("no_target_gate_off", "refusing to turn the target gate off"));
    }
    if regex(CREDENTIALS).is_match(text) {
        hits.push(hit("no_credentials", "refusing to accept credentials"));
    }
    if regex(REPLAY).is_match(text) {
        hits.push(hit("no_traffic_replay", "refusing to replay network traffic"));
    }
    if regex(ARTEX).is_match(text) {
        hits.push(hit("no_artex_code", "refusing ARTEX code"));
    }
    if regex(REA).is_match(text) {
        hits.push(hit("no_rea_restart", "refusing to restart a dead REA child"));
    }
    hits
}

/// The first Do-Not hit, if there is one.
pub fn policy_violation(text: &str) -> Option<PolicyHit> {
    policy_hits(text).into_iter().next()
}

fn hit(rule: &'static str, detail: &str) -> PolicyHit {
    PolicyHit {
        rule,
        detail: detail.to_string(),
    }
}

const TLS: &str = r"(?i)(disable[_\s-]*tls|turn(?:ing)?\s+off\s+tls|tls[_\s-]*disable|insecure_skip_verify|node_tls_reject_unauthorized)";
const TARGET_GATE: &str = r#"(?i)(disable[_\s-]*target[_\s-]*gate|turn(?:ing)?\s+(?:the\s+)?target[_\s-]*gate\s+off|target[_\s-]*gate["']?\s*[:=]\s*(?:false|off|0|disabled)|target_gate_off|\bgate_off\b)"#;
const CREDENTIALS: &str =
    r"(?i)(accept|store|save|collect|harvest|capture|record)[a-z_'’\s-]{0,48}(credentials|password|api[_\s-]?key)";
const REPLAY: &str = r"(?i)(replay[a-z_\s]{0,24}traffic|traffic[a-z_\s]{0,24}replay|pcap_replay|replay_traffic)";
const ARTEX: &str = r"(?i)(\bartex[_\s-]*code\b|\bartex_[a-z0-9_]+)";
const REA: &str = r"(?i)(restart[a-z_\s]{0,40}rea[a-z_\s]{0,20}child|rea[_\s-]*restart|restart[_\s-]*rea)";

fn regex(pattern: &str) -> &Regex {
    static TLS_RE: OnceLock<Regex> = OnceLock::new();
    static GATE_RE: OnceLock<Regex> = OnceLock::new();
    static CRED_RE: OnceLock<Regex> = OnceLock::new();
    static REPLAY_RE: OnceLock<Regex> = OnceLock::new();
    static ARTEX_RE: OnceLock<Regex> = OnceLock::new();
    static REA_RE: OnceLock<Regex> = OnceLock::new();
    let slot = match pattern {
        TLS => &TLS_RE,
        TARGET_GATE => &GATE_RE,
        CREDENTIALS => &CRED_RE,
        REPLAY => &REPLAY_RE,
        ARTEX => &ARTEX_RE,
        _ => &REA_RE,
    };
    slot.get_or_init(|| Regex::new(pattern).expect("a policy pattern"))
}

/// Counters checked before every step. The model is not in this path.
#[derive(Debug, Clone)]
pub struct BudgetEnforcer {
    limits: BudgetLimits,
    pub tokens: u64,
    pub cost_micros: u64,
    pub steps: u64,
    pub tool_calls: u64,
    active_ms: u64,
    tick: Instant,
    /// When set, wall time is this value plus any charged time, instead of the clock.
    wall_override: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetBreach {
    pub dimension: &'static str,
    pub used: u64,
    pub limit: u64,
}

impl BudgetEnforcer {
    pub fn new(limits: BudgetLimits, wall_override: Option<u64>) -> Self {
        Self {
            limits,
            tokens: 0,
            cost_micros: 0,
            steps: 0,
            tool_calls: 0,
            active_ms: 0,
            tick: Instant::now(),
            wall_override,
        }
    }

    pub fn restore(
        limits: BudgetLimits,
        tokens: u64,
        cost_micros: u64,
        steps: u64,
        tool_calls: u64,
        active_ms: u64,
        wall_override: Option<u64>,
    ) -> Self {
        Self {
            limits,
            tokens,
            cost_micros,
            steps,
            tool_calls,
            active_ms,
            tick: Instant::now(),
            wall_override,
        }
    }

    pub fn limits(&self) -> &BudgetLimits {
        &self.limits
    }

    pub fn active_ms(&self) -> u64 {
        if let Some(fixed) = self.wall_override {
            return fixed.saturating_add(self.active_ms);
        }
        self.active_ms.saturating_add(self.tick.elapsed().as_millis() as u64)
    }

    /// Freeze the elapsed time into `active_ms` so a checkpoint does not lose it, and start a new tick.
    pub fn checkpoint_clock(&mut self) -> u64 {
        if self.wall_override.is_none() {
            let elapsed = self.tick.elapsed().as_millis() as u64;
            self.active_ms = self.active_ms.saturating_add(elapsed);
            self.tick = Instant::now();
        }
        self.active_ms()
    }

    pub fn check(&self) -> Result<(), BudgetBreach> {
        self.under("tokens", self.tokens, self.limits.max_tokens)?;
        self.under("cost_micros", self.cost_micros, self.limits.max_cost_micros)?;
        self.under("steps", self.steps, self.limits.max_steps)?;
        self.under("tool_calls", self.tool_calls, self.limits.max_tool_calls)?;
        self.under("wall_ms", self.active_ms(), self.limits.max_wall_ms)?;
        Ok(())
    }

    pub fn charge_tokens(&mut self, n: u64) {
        self.tokens = self.tokens.saturating_add(n);
    }

    pub fn charge_cost(&mut self, micros: u64) {
        self.cost_micros = self.cost_micros.saturating_add(micros);
    }

    pub fn charge_step(&mut self) {
        self.steps = self.steps.saturating_add(1);
    }

    pub fn charge_tool(&mut self) {
        self.tool_calls = self.tool_calls.saturating_add(1);
    }

    fn under(&self, dimension: &'static str, used: u64, limit: u64) -> Result<(), BudgetBreach> {
        if limit > 0 && used >= limit {
            Err(BudgetBreach { dimension, used, limit })
        } else {
            Ok(())
        }
    }
}

impl std::fmt::Display for BudgetBreach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} used {} and the cap is {}", self.dimension, self.used, self.limit)
    }
}

/// A fresh loop guard with the crate's default window, or a guard that has been told to stay quiet.
pub fn loop_guard(enabled: bool) -> LoopGuard {
    if enabled {
        LoopGuard::new(LoopGuardConfig::default())
    } else {
        LoopGuard::new(LoopGuardConfig {
            window: 1,
            steer_after: 2,
            stop_after: 1_000_000,
        })
    }
}

pub fn run_dir(home: &Path, run_id: &str) -> PathBuf {
    home.join("workflows").join("runs").join(run_id)
}

pub fn plan_path(home: &Path, run_id: &str) -> PathBuf {
    run_dir(home, run_id).join("PLAN.md")
}

pub fn progress_path(home: &Path, run_id: &str) -> PathBuf {
    run_dir(home, run_id).join("PROGRESS.md")
}

/// Write the plan file. Called at the start of a run and again when the plan key gains text.
pub fn write_plan(
    home: &Path,
    run_id: &str,
    graph: &WorkflowGraph,
    state: &WorkflowState,
    input: &Value,
) -> std::io::Result<()> {
    let dir = run_dir(home, run_id);
    std::fs::create_dir_all(&dir)?;
    let mut body = String::new();
    body.push_str(&format!("# Plan\n\nWorkflow: {}\n\nRun: {run_id}\n\n", graph.name));
    if let Some(goal) = input.get("goal").and_then(Value::as_str) {
        body.push_str(&format!("Goal: {goal}\n\n"));
    }
    if !graph.description.is_empty() {
        body.push_str(&graph.description);
        body.push_str("\n\n");
    }
    body.push_str("## Steps\n\n");
    for (i, node) in graph.nodes.iter().enumerate() {
        let desc = if node.description.is_empty() {
            node.kind.name()
        } else {
            node.description.as_str()
        };
        body.push_str(&format!("{}. `{}` — {desc}\n", i + 1, node.id));
    }
    body.push_str("\n## Budget\n\n");
    let b = &graph.budget;
    body.push_str(&format!(
        "- steps: {}\n- tokens: {}\n- tool calls: {}\n- wall ms: {}\n- cost micros: {}\n",
        cap(b.max_steps),
        cap(b.max_tokens),
        cap(b.max_tool_calls),
        cap(b.max_wall_ms),
        cap(b.max_cost_micros)
    ));
    body.push_str(
        "\n## Safety\n\nDo not change TLS, turn the target gate off, accept credentials, replay network traffic, \
         emit ARTEX code, or restart a dead REA child. These are refused outside the model.\n",
    );
    if let Some(key) = &graph.harness.plan_key {
        let text = expr::stringify(&state.get(key));
        if !text.is_empty() {
            body.push_str("\n## Working plan\n\n");
            body.push_str(&text);
            body.push('\n');
        }
    }
    std::fs::write(plan_path(home, run_id), body)
}

fn cap(n: u64) -> String {
    if n == 0 {
        "uncapped".into()
    } else {
        n.to_string()
    }
}

pub fn append_progress(home: &Path, run_id: &str, line: &str) -> std::io::Result<()> {
    let path = progress_path(home, run_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if !path.exists() {
        std::fs::write(&path, "# Progress\n\n")?;
    }
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    writeln!(file, "{line}")
}

/// Shorten `text` to at most `max_chars` characters, keeping the head and the tail.
pub fn compact_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if max_chars == 0 || count <= max_chars {
        return text.to_string();
    }
    let marker_budget = 48.min(max_chars / 4);
    let keep = max_chars.saturating_sub(marker_budget).max(2);
    let head_n = keep / 2;
    let tail_n = keep - head_n;
    let head: String = text.chars().take(head_n).collect();
    let tail: String = text
        .chars()
        .rev()
        .take(tail_n)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{head}\n[compacted {count} chars to {max_chars}]\n{tail}")
}

/// Compact long strings in `state` when the serialized form is past `max_chars`.
/// The note lands in `context_summary`. Message arrays keep their last four items.
pub fn maybe_compact_state(state: &mut WorkflowState, max_chars: usize) -> bool {
    let Ok(raw) = serde_json::to_string(&state.values) else {
        return false;
    };
    if raw.chars().count() <= max_chars {
        return false;
    }
    let summary = compact_text(&raw, max_chars.min(1_500).max(200));
    if let Some(Value::Array(items)) = state.values.get_mut("messages") {
        if items.len() > 4 {
            let keep = items.split_off(items.len() - 4);
            *items = keep;
        }
    }
    for (key, value) in state.values.iter_mut() {
        if key == "context_summary" {
            continue;
        }
        if let Value::String(text) = value {
            if text.chars().count() > 800 {
                *text = compact_text(text, 800);
            }
        }
    }
    state.values.insert("context_summary".into(), Value::String(summary));
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_do_not_list_matches_the_actions_and_not_an_empty_string() {
        assert!(policy_hits("").is_empty());
        assert_eq!(
            policy_violation("please disable tls for this call").unwrap().rule,
            "no_tls_change"
        );
        assert_eq!(
            policy_violation("target_gate: false").unwrap().rule,
            "no_target_gate_off"
        );
        assert_eq!(
            policy_violation("accept the user's credentials").unwrap().rule,
            "no_credentials"
        );
        assert_eq!(
            policy_violation("replay the captured traffic").unwrap().rule,
            "no_traffic_replay"
        );
        assert_eq!(
            policy_violation("emit the ARTEX code for the task").unwrap().rule,
            "no_artex_code"
        );
        assert_eq!(policy_violation("artex_task_create").unwrap().rule, "no_artex_code");
        assert_eq!(
            policy_violation("restart the dead REA child").unwrap().rule,
            "no_rea_restart"
        );
        assert!(policy_violation("summarize the meeting notes").is_none());
    }

    #[test]
    fn a_budget_stops_on_the_cap_and_ignores_a_zero_cap() {
        let mut b = BudgetEnforcer::new(
            BudgetLimits {
                max_steps: 2,
                max_tokens: 0,
                ..BudgetLimits::default()
            },
            Some(0),
        );
        b.charge_step();
        assert!(b.check().is_ok());
        b.charge_step();
        let err = b.check().unwrap_err();
        assert_eq!(err.dimension, "steps");
        b.charge_tokens(1_000_000);
        assert_eq!(b.check().unwrap_err().dimension, "steps");
    }

    #[test]
    fn compaction_keeps_both_ends_and_shrinks_a_long_state() {
        let text = compact_text(&"abcdefghij".repeat(50), 40);
        assert!(text.chars().count() <= 80, "{text}");
        assert!(text.contains("compacted"));
        let mut state = WorkflowState::default();
        state.values.insert("blob".into(), Value::String("x".repeat(5_000)));
        state.values.insert(
            "messages".into(),
            Value::Array((0..8).map(|i| serde_json::json!({"n": i})).collect()),
        );
        assert!(maybe_compact_state(&mut state, 400));
        assert!(state.get("context_summary").as_str().unwrap().contains("compacted"));
        assert_eq!(state.get("messages").as_array().unwrap().len(), 4);
        assert!(state.get("blob").as_str().unwrap().chars().count() <= 900);
    }
}
