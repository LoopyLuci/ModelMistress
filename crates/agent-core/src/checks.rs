//! The acceptance checks file and its runner: named commands, run in the sandbox, each PASS or FAIL.
//!
//! ```toml
//! [[check]]
//! name = "tests"
//! run = "cargo test"
//! timeout_secs = 600   # optional
//! ```

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::contract::{run_command, Redact, VerifyOptions};
use crate::traits::{Sandbox, SandboxError, SandboxSpec};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecksFile {
    #[serde(default)]
    check: Vec<Check>,
}

/// A file that names no check, or one that cannot be told apart or run, is refused: nothing passes by default.
pub fn parse(text: &str) -> anyhow::Result<Vec<Check>> {
    let file: ChecksFile = toml::from_str(text)?;
    anyhow::ensure!(!file.check.is_empty(), "the checks file has no [[check]]");
    let mut names = BTreeSet::new();
    for check in &file.check {
        anyhow::ensure!(
            !check.name.trim().is_empty() && !check.run.trim().is_empty(),
            "a check needs a name and a command"
        );
        anyhow::ensure!(names.insert(&check.name), "two checks are named {:?}", check.name);
    }
    Ok(file.check)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub name: String,
    pub passed: bool,
    pub timed_out: bool,
    pub log: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    pub results: Vec<CheckResult>,
}

impl CheckReport {
    pub fn passed(&self) -> bool {
        !self.results.is_empty() && self.results.iter().all(|r| r.passed)
    }

    pub fn exit_code(&self) -> i32 {
        i32::from(!self.passed())
    }

    /// One `PASS name` or `FAIL name` line per check.
    pub fn summary(&self) -> String {
        self.results
            .iter()
            .map(|r| {
                let word = if r.passed { "PASS" } else { "FAIL" };
                let late = if r.timed_out { " (timed out)" } else { "" };
                format!("{word} {}{late}\n", r.name)
            })
            .collect()
    }
}

/// Runs every check, also after one has failed.
pub async fn run(
    sandbox: &dyn Sandbox,
    base: &SandboxSpec,
    checks: &[Check],
    options: VerifyOptions<'_>,
    redact: Redact<'_>,
) -> Result<CheckReport, SandboxError> {
    let mut report = CheckReport::default();
    for check in checks {
        let options = VerifyOptions {
            timeout_secs: check.timeout_secs.unwrap_or(options.timeout_secs),
            ..options
        };
        let outcome = run_command(sandbox, base, &check.run, options, redact).await?;
        report.results.push(CheckResult {
            name: check.name.clone(),
            passed: outcome.passed,
            timed_out: outcome.timed_out,
            log: outcome.log,
        });
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::tests::{spec, Scripted};

    #[tokio::test]
    async fn checks_all_run_and_one_failure_gives_exit_1() {
        let checks = parse(
            "[[check]]\nname='build'\nrun='make'\n[[check]]\nname='bad'\nrun='fail'\n\
             [[check]]\nname='slow'\nrun='hang'\ntimeout_secs=5\n[[check]]\nname='lint'\nrun='lint'\n",
        )
        .unwrap();
        let sandbox = Scripted::default();
        let redact = |text: &str| text.to_string();
        let options = VerifyOptions::default();
        let report = run(&sandbox, &spec(), &checks, options, &redact).await.unwrap();
        assert_eq!(
            report.summary(),
            "PASS build\nFAIL bad\nFAIL slow (timed out)\nPASS lint\n"
        );
        assert_eq!(report.exit_code(), 1);
        assert_eq!(sandbox.0.lock().unwrap()[2].limits.wall_secs, 5);

        let good = run(&sandbox, &spec(), &checks[..1], options, &redact).await.unwrap();
        assert_eq!((good.passed(), good.exit_code()), (true, 0));
        assert_eq!(CheckReport::default().exit_code(), 1);
    }

    #[test]
    fn checks_file_refuses_nothing_to_run_duplicates_and_unknown_keys() {
        for bad in [
            "",
            "[[check]]\nname='a'\nrun=' '\n",
            "[[check]]\nname='a'\nrun='x'\n[[check]]\nname='a'\nrun='y'\n",
            "[[check]]\nname='a'\nrun='x'\ntimeout=5\n",
            "[[checks]]\nname='a'\nrun='x'\n",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
