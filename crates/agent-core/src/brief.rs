//! The task brief an agent is handed, and the templates of a project's context file and decision log.

use serde::{Deserialize, Serialize};

use crate::task::ModelClass;

/// When the agent has to stop, done or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExitLimits {
    pub max_attempts: u32,
    pub timeout_secs: u64,
    pub max_turns: Option<u32>,
}

impl Default for ExitLimits {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            timeout_secs: 3600,
            max_turns: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Brief {
    pub ask: String,
    /// Paths the agent may write.
    pub scope: Vec<String>,
    pub non_goals: Vec<String>,
    pub class: Option<ModelClass>,
    /// What the agent may use.
    pub capabilities: Vec<String>,
    /// What it may not.
    pub denied: Vec<String>,
    /// Acceptance checks, in words.
    pub checks: Vec<String>,
    /// Commands run after it ends.
    pub verify: Vec<String>,
    /// What the report has to say.
    pub report: String,
    pub limits: ExitLimits,
}

impl Brief {
    /// Every problem at once.
    pub fn validate(&self) -> Result<(), Vec<String>> {
        let mut problems = Vec::new();
        if self.ask.trim().is_empty() {
            problems.push("ask is empty".to_string());
        }
        if self.report.trim().is_empty() {
            problems.push("report is empty".to_string());
        }
        for both in self.capabilities.iter().filter(|c| self.denied.contains(c)) {
            problems.push(format!("{both:?} is both allowed and denied"));
        }
        if self.limits.max_attempts == 0 || self.limits.timeout_secs == 0 {
            problems.push("max_attempts and timeout_secs must be above 0".to_string());
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }

    /// The text the lane gets, by file or stdin. Empty lists are left out.
    pub fn render(&self) -> String {
        let mut out = format!("# Task\n\n{}\n", self.ask.trim());
        let mut list = |title: &str, items: &[String]| {
            if !items.is_empty() {
                out.push_str(&format!("\n## {title}\n\n"));
                for item in items {
                    out.push_str(&format!("- {item}\n"));
                }
            }
        };
        list("Scope (write only here)", &self.scope);
        list("Non-goals", &self.non_goals);
        list("Capabilities", &self.capabilities);
        list("Denied", &self.denied);
        list("Acceptance checks", &self.checks);
        list("Verify commands", &self.verify);
        if let Some(class) = self.class {
            let class = match class {
                ModelClass::Frontier => "frontier",
                ModelClass::Fast => "fast",
                ModelClass::Swarm => "swarm",
            };
            out.push_str(&format!("\n## Class\n\n{class}\n"));
        }
        out.push_str(&format!("\n## Report\n\n{}\n", self.report.trim()));
        let turns = self
            .limits
            .max_turns
            .map(|n| format!(", {n} turns"))
            .unwrap_or_default();
        out.push_str(&format!(
            "\n## Exit limits\n\nStop at {} seconds{turns}; at most {} attempts. If the task is wrong or \
             impossible, stop and say so in the report.\n",
            self.limits.timeout_secs, self.limits.max_attempts
        ));
        out
    }
}

/// A new project context file.
pub fn context_template(project: &str) -> String {
    format!(
        "# Context: {project}\n\n## What this is\n\n## Build and test\n\n## Rules\n\n\
         ## Where things live\n\n## Open questions\n"
    )
}

/// The head of a new decision log.
pub const DECISION_LOG_HEADER: &str =
    "# Decisions\n\nNewest last. A changed decision gets a new entry that names the old one.\n";

/// One entry to append to the decision log.
pub fn decision_entry(date: chrono::NaiveDate, title: &str, decision: &str, why: &str) -> String {
    format!(
        "\n## {date} {}\n\nDecision: {}\n\nWhy: {}\n",
        title.trim(),
        decision.trim(),
        why.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief() -> Brief {
        serde_json::from_str(
            r#"{"ask":"Fix the parser","scope":["src/parse.rs"],"non_goals":["no refactor"],"class":"fast",
                "capabilities":["shell"],"denied":["network"],"checks":["empty input is refused"],
                "verify":["cargo test"],"report":"what changed","limits":{"max_turns":20}}"#,
        )
        .unwrap()
    }

    #[test]
    fn brief_renders_every_field() {
        let brief = brief();
        assert_eq!(brief.validate(), Ok(()));
        let text = brief.render();
        for part in [
            "Fix the parser",
            "src/parse.rs",
            "no refactor",
            "fast",
            "shell",
            "network",
            "empty input is refused",
            "cargo test",
            "what changed",
            "3600 seconds, 20 turns; at most 3 attempts",
        ] {
            assert!(text.contains(part), "{part}");
        }
        let bare = Brief {
            ask: "a".into(),
            ..Brief::default()
        }
        .render();
        assert!(!bare.contains("Non-goals") && !bare.contains("## Class"));
    }

    #[test]
    fn brief_problems_are_all_named() {
        let mut bad = brief();
        bad.ask = " ".into();
        bad.report.clear();
        bad.denied.push("shell".into());
        bad.limits.timeout_secs = 0;
        assert_eq!(bad.validate().unwrap_err().len(), 4);
        assert!(serde_json::from_str::<Brief>(r#"{"ask":"a","nongoals":[]}"#).is_err());
    }

    #[test]
    fn brief_templates() {
        assert!(context_template("demo").starts_with("# Context: demo\n"));
        let date = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).unwrap();
        let entry = decision_entry(date, " Queue ", "SQLite", "one file");
        assert_eq!(entry, "\n## 2026-01-02 Queue\n\nDecision: SQLite\n\nWhy: one file\n");
    }
}
