//! Loop guard: steers an agent off a tool call it keeps repeating.
//!
//! An agent loop sometimes calls the same tool with the same arguments and gets the same result, again and again, because
//! the model does not see that nothing changed. The guard watches the calls of one conversation. A call is identified by
//! its tool name, its arguments (JSON, key order ignored) and its result. When the same identity shows up
//! `steer_after` times inside the last `window` calls, the guard returns a message to put in front of the model
//! ("this call already returned this; try something else"), once per identity. When it shows up `stop_after` times, the
//! guard says stop, and the caller ends the loop. A call whose result differs is a different identity, so a poll that
//! makes progress is never touched.
//!
//! The guard holds no clock and does no I/O: the caller feeds it each finished tool call and obeys the verdict.

use std::collections::{HashSet, VecDeque};

use serde_json::Value;

/// What the caller should do after a tool call finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Carry on.
    Continue,
    /// Add this text to the conversation before the next model turn (once per repeated identity).
    Steer(String),
    /// End the loop: the repeats went on after the steer.
    Stop(String),
}

/// How strict the guard is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoopGuardConfig {
    /// How many of the latest calls are looked at.
    pub window: usize,
    /// The count of one identity in the window that triggers the steer. At least 2.
    pub steer_after: usize,
    /// The count that triggers the stop. Greater than `steer_after`.
    pub stop_after: usize,
}

impl Default for LoopGuardConfig {
    fn default() -> Self {
        LoopGuardConfig {
            window: 12,
            steer_after: 3,
            stop_after: 6,
        }
    }
}

impl LoopGuardConfig {
    /// The same values with the invariants restored: window of at least `stop_after`, steer at least 2, stop above steer.
    pub fn sanitized(self) -> Self {
        let steer_after = self.steer_after.max(2);
        let stop_after = self.stop_after.max(steer_after + 1);
        LoopGuardConfig {
            window: self.window.max(stop_after),
            steer_after,
            stop_after,
        }
    }
}

/// Watches the tool calls of one conversation.
#[derive(Debug, Clone)]
pub struct LoopGuard {
    cfg: LoopGuardConfig,
    recent: VecDeque<[u8; 8]>,
    steered: HashSet<[u8; 8]>,
}

impl LoopGuard {
    pub fn new(cfg: LoopGuardConfig) -> Self {
        LoopGuard {
            cfg: cfg.sanitized(),
            recent: VecDeque::new(),
            steered: HashSet::new(),
        }
    }

    /// Forget everything (a new user message starts a new task).
    pub fn reset(&mut self) {
        self.recent.clear();
        self.steered.clear();
    }

    /// Record a finished tool call and say what to do next.
    pub fn observe(&mut self, tool: &str, arguments: &Value, result: &str) -> Verdict {
        let id = identity(tool, arguments, result);
        self.recent.push_back(id);
        while self.recent.len() > self.cfg.window {
            self.recent.pop_front();
        }
        // An identity that left the window may be steered again if it comes back later.
        self.steered.retain(|s| self.recent.contains(s));
        let count = self.recent.iter().filter(|r| **r == id).count();
        if count >= self.cfg.stop_after {
            return Verdict::Stop(format!(
                "stopped: the tool `{tool}` was called {count} times with the same arguments and the same result"
            ));
        }
        if count >= self.cfg.steer_after && self.steered.insert(id) {
            return Verdict::Steer(format!(
                "The tool `{tool}` was already called {count} times with these arguments and returned the same result each \
                 time. Repeating it will not change anything. Use the result you have, change the arguments, or try a \
                 different approach."
            ));
        }
        Verdict::Continue
    }
}

/// A stable identity of one call: tool, canonical arguments, result.
fn identity(tool: &str, arguments: &Value, result: &str) -> [u8; 8] {
    let mut canon = String::new();
    write_canonical(arguments, &mut canon);
    let mut h = blake3::Hasher::new();
    h.update(tool.as_bytes());
    h.update(&[0]);
    h.update(canon.as_bytes());
    h.update(&[0]);
    h.update(result.as_bytes());
    let mut out = [0u8; 8];
    out.copy_from_slice(&h.finalize().as_bytes()[..8]);
    out
}

/// JSON with object keys sorted, so `{"a":1,"b":2}` and `{"b":2,"a":1}` agree.
fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for k in keys {
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                write_canonical(&map[k], out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for item in items {
                write_canonical(item, out);
                out.push(',');
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn guard() -> LoopGuard {
        LoopGuard::new(LoopGuardConfig::default())
    }

    #[test]
    fn a_call_that_changes_is_never_touched() {
        let mut g = guard();
        for i in 0..30 {
            assert_eq!(
                g.observe("poll", &json!({"id": 1}), &format!("progress {i}")),
                Verdict::Continue
            );
        }
    }

    #[test]
    fn the_third_identical_call_steers_once() {
        let mut g = guard();
        let args = json!({"path": "a.txt"});
        assert_eq!(g.observe("read", &args, "same"), Verdict::Continue);
        assert_eq!(g.observe("read", &args, "same"), Verdict::Continue);
        match g.observe("read", &args, "same") {
            Verdict::Steer(text) => assert!(text.contains("`read`") && text.contains("3 times"), "{text}"),
            other => panic!("expected a steer, got {other:?}"),
        }
        // the fourth and fifth do not steer again
        assert_eq!(g.observe("read", &args, "same"), Verdict::Continue);
        assert_eq!(g.observe("read", &args, "same"), Verdict::Continue);
    }

    #[test]
    fn the_sixth_identical_call_stops() {
        let mut g = guard();
        let mut last = Verdict::Continue;
        for _ in 0..6 {
            last = g.observe("ls", &json!({}), "x");
        }
        assert!(
            matches!(last, Verdict::Stop(ref t) if t.contains("6 times")),
            "{last:?}"
        );
    }

    #[test]
    fn key_order_does_not_change_the_identity() {
        let mut g = guard();
        g.observe("t", &json!({"a": 1, "b": {"x": 1, "y": 2}}), "r");
        g.observe("t", &json!({"b": {"y": 2, "x": 1}, "a": 1}), "r");
        assert!(matches!(
            g.observe("t", &json!({"a": 1, "b": {"x": 1, "y": 2}}), "r"),
            Verdict::Steer(_)
        ));
    }

    #[test]
    fn different_arguments_or_results_are_different_calls() {
        let mut g = guard();
        for i in 0..5 {
            assert_eq!(g.observe("t", &json!({"n": i}), "r"), Verdict::Continue);
            assert_eq!(g.observe("t", &json!({"n": 0}), &format!("r{i}")), Verdict::Continue);
        }
    }

    #[test]
    fn an_alternating_loop_is_caught() {
        let mut g = guard();
        let mut steered = false;
        for _ in 0..4 {
            steered |= matches!(g.observe("a", &json!({}), "1"), Verdict::Steer(_));
            steered |= matches!(g.observe("b", &json!({}), "2"), Verdict::Steer(_));
        }
        assert!(steered);
    }

    #[test]
    fn calls_that_left_the_window_do_not_count() {
        let mut g = LoopGuard::new(LoopGuardConfig {
            window: 6,
            steer_after: 3,
            stop_after: 5,
        });
        g.observe("t", &json!({}), "r");
        g.observe("t", &json!({}), "r");
        for i in 0..6 {
            g.observe("other", &json!({}), &i.to_string());
        }
        // the two old calls fell out; one more is only the first again
        assert_eq!(g.observe("t", &json!({}), "r"), Verdict::Continue);
    }

    #[test]
    fn reset_forgets_and_allows_a_new_steer() {
        let mut g = guard();
        for _ in 0..3 {
            g.observe("t", &json!({}), "r");
        }
        g.reset();
        assert_eq!(g.observe("t", &json!({}), "r"), Verdict::Continue);
        assert_eq!(g.observe("t", &json!({}), "r"), Verdict::Continue);
        assert!(matches!(g.observe("t", &json!({}), "r"), Verdict::Steer(_)));
    }

    #[test]
    fn a_nonsense_config_is_repaired() {
        let c = LoopGuardConfig {
            window: 1,
            steer_after: 0,
            stop_after: 0,
        }
        .sanitized();
        assert_eq!((c.steer_after, c.stop_after), (2, 3));
        assert!(c.window >= c.stop_after);
    }
}
