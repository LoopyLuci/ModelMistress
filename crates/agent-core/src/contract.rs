//! What a run has to leave behind (design 4.6): the expectations, the output cap and the verify commands. Timeouts
//! of the agent itself, the tree kill and signals belong to the sandbox.

use std::path::{Component, Path};

use serde_json::Value;

use crate::class::RunClass;
use crate::task::Expect;
use crate::traits::{Judgement, Network, Sandbox, SandboxError, SandboxSpec};

/// Takes keys and tokens out of a text before it is stored or shown. The hub passes its own redactor.
pub type Redact<'a> = &'a (dyn Fn(&str) -> String + Send + Sync);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Unmet {
    /// The expectation itself is wrong: a usage error, not a failed run.
    #[error("bad expectation: {0}")]
    Invalid(String),
    #[error("expectation not met: {0}")]
    Missing(String),
}

/// `--expect-file` and `--expect-json`, and the schema form of the latter.
pub fn check_expect(expect: &Expect, answer: &str, workspace: &Path) -> Result<(), Unmet> {
    match expect {
        Expect::File { path } => check_file(path, workspace),
        Expect::Json => parse_json(answer).map(drop),
        Expect::Schema { schema } => {
            let validator = jsonschema::validator_for(schema).map_err(|e| Unmet::Invalid(format!("schema: {e}")))?;
            let value = parse_json(answer)?;
            validator
                .validate(&value)
                .map_err(|e| Unmet::Missing(format!("the answer does not fit the schema: {e}")))
        }
    }
}

fn parse_json(answer: &str) -> Result<Value, Unmet> {
    serde_json::from_str(answer.trim()).map_err(|e| Unmet::Missing(format!("the answer is not JSON: {e}")))
}

fn check_file(path: &str, workspace: &Path) -> Result<(), Unmet> {
    let relative = Path::new(path);
    let inside = |c: Component| matches!(c, Component::Normal(_) | Component::CurDir);
    if path.is_empty() || !relative.components().all(inside) {
        return Err(Unmet::Invalid(format!("{path:?} is not a path inside the workspace")));
    }
    let missing = || Unmet::Missing(format!("no file {path:?}"));
    // Resolved, so that a link the agent made cannot stand for a file outside.
    let found = workspace.join(relative).canonicalize().map_err(|_| missing())?;
    let root = workspace.canonicalize().map_err(|_| missing())?;
    if found.starts_with(root) && found.is_file() {
        Ok(())
    } else {
        Err(missing())
    }
}

/// An `ok` run that leaves the expectation unmet is `empty`; an invalid expectation is a usage error.
pub fn apply_expect(judgement: &mut Judgement, expect: Option<&Expect>, workspace: &Path) {
    let Some(expect) = expect else { return };
    if judgement.class != RunClass::Ok {
        return;
    }
    if let Err(unmet) = check_expect(expect, &judgement.report, workspace) {
        judgement.class = match unmet {
            Unmet::Invalid(_) => RunClass::Usage,
            Unmet::Missing(_) => RunClass::Empty,
        };
        judgement.warnings.push(unmet.to_string());
    }
}

/// Keeps the end of a text, where a command says what went wrong. The flag says whether anything was cut.
pub fn cap_output(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (&text[start..], true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyOptions<'a> {
    /// What a command line is handed to, inside the sandbox: `["/bin/sh", "-c"]`.
    pub shell: &'a [&'a str],
    pub timeout_secs: u64,
    pub max_log_bytes: usize,
}

impl Default for VerifyOptions<'_> {
    fn default() -> Self {
        Self {
            shell: &["/bin/sh", "-c"],
            timeout_secs: 900,
            max_log_bytes: 64 * 1024,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    pub passed: bool,
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    /// Stdout then stderr, redacted and capped.
    pub log: String,
}

/// One command, confined like `base` but with no network, no stdin and its own timeout.
pub async fn run_command(
    sandbox: &dyn Sandbox,
    base: &SandboxSpec,
    command: &str,
    options: VerifyOptions<'_>,
    redact: Redact<'_>,
) -> Result<CommandOutcome, SandboxError> {
    let mut spec = base.clone();
    spec.argv = options.shell.iter().map(|s| s.to_string()).collect();
    spec.argv.push(command.to_string());
    spec.stdin = None;
    spec.network = Network::None;
    spec.limits.wall_secs = options.timeout_secs;
    let exit = sandbox.run(&spec).await?;
    // Redacted before it is cut, so that a cut key is not left half readable.
    let all = redact(&format!("{}{}", exit.stdout, exit.stderr));
    let (kept, cut) = cap_output(&all, options.max_log_bytes);
    let log = if cut {
        format!("[earlier output cut]\n{kept}")
    } else {
        kept.to_string()
    };
    Ok(CommandOutcome {
        passed: !exit.timed_out && exit.exit_code == Some(0),
        timed_out: exit.timed_out,
        exit_code: exit.exit_code,
        log,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyOutcome {
    pub passed: bool,
    /// The command that failed, redacted.
    pub failed: Option<String>,
    pub log: String,
}

/// The task's verify commands in order, stopping at the first that fails.
pub async fn run_verify(
    sandbox: &dyn Sandbox,
    base: &SandboxSpec,
    commands: &[String],
    options: VerifyOptions<'_>,
    redact: Redact<'_>,
) -> Result<VerifyOutcome, SandboxError> {
    let mut log = String::new();
    for command in commands {
        let outcome = run_command(sandbox, base, command, options, redact).await?;
        let shown = redact(command);
        log.push_str(&format!("$ {shown}\n{}", outcome.log));
        if !log.ends_with('\n') {
            log.push('\n');
        }
        if !outcome.passed {
            return Ok(VerifyOutcome {
                passed: false,
                failed: Some(shown),
                log,
            });
        }
    }
    Ok(VerifyOutcome {
        passed: true,
        failed: None,
        log,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use serde_json::json;

    use super::*;
    use crate::record::Usage;
    use crate::traits::{Limits, ProbeReport, SandboxExit};

    /// Stands in for a backend: `fail` commands exit 1, `hang` commands time out, and it records what it was given.
    #[derive(Default)]
    pub(crate) struct Scripted(pub Mutex<Vec<SandboxSpec>>);

    #[async_trait]
    impl Sandbox for Scripted {
        fn backend(&self) -> &str {
            "scripted"
        }

        async fn probe(&self) -> ProbeReport {
            ProbeReport::default()
        }

        async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
            self.0.lock().unwrap().push(spec.clone());
            let command = spec.argv.last().cloned().unwrap_or_default();
            Ok(SandboxExit {
                exit_code: (!command.contains("hang")).then_some(command.contains("fail") as i32),
                timed_out: command.contains("hang"),
                stdout: format!("ran {command}\n"),
                stderr: "token=hunter2\n".into(),
            })
        }
    }

    pub(crate) fn spec() -> SandboxSpec {
        SandboxSpec {
            argv: vec!["agent".into()],
            env: Default::default(),
            workspace: "/ws".into(),
            scratch: "/scratch".into(),
            output: "/out".into(),
            stdin: Some("/scratch/brief".into()),
            network: Network::Broker {
                addr: "127.0.0.1:1".into(),
            },
            limits: Limits {
                memory_bytes: 1 << 30,
                max_processes: 64,
                cpu_percent: 100,
                wall_secs: 3600,
            },
        }
    }

    fn redact(text: &str) -> String {
        text.replace("hunter2", "<redacted>")
    }

    #[tokio::test]
    async fn contract_verify_runs_offline_redacted_and_stops_at_a_failure() {
        let sandbox = Scripted::default();
        let commands = ["build".to_string(), "fail hunter2".into(), "never".into()];
        let options = VerifyOptions {
            timeout_secs: 7,
            ..VerifyOptions::default()
        };
        let outcome = run_verify(&sandbox, &spec(), &commands, options, &redact)
            .await
            .unwrap();
        assert!(!outcome.passed);
        assert_eq!(outcome.failed.as_deref(), Some("fail <redacted>"));
        assert!(outcome.log.contains("$ build") && !outcome.log.contains("hunter2"));
        let ran = sandbox.0.lock().unwrap();
        assert_eq!(ran.len(), 2);
        assert_eq!(ran[0].argv, ["/bin/sh", "-c", "build"]);
        assert_eq!(ran[0].network, Network::None);
        assert_eq!((ran[0].stdin.clone(), ran[0].limits.wall_secs), (None, 7));
    }

    #[tokio::test]
    async fn contract_verify_fails_on_a_timeout_and_passes_when_all_do() {
        let sandbox = Scripted::default();
        let options = VerifyOptions::default();
        let hang = run_command(&sandbox, &spec(), "hang", options, &redact).await.unwrap();
        assert!(!hang.passed && hang.timed_out);
        let ok = run_verify(&sandbox, &spec(), &["a".into()], options, &redact)
            .await
            .unwrap();
        assert!(ok.passed && ok.failed.is_none());
    }

    #[test]
    fn contract_output_is_capped_at_the_end_on_a_character_boundary() {
        assert_eq!(cap_output("abc", 3), ("abc", false));
        assert_eq!(cap_output("abcdef", 2), ("ef", true));
        assert_eq!(cap_output("aé€", 4), ("€", true));
        assert_eq!(cap_output("abc", 0), ("", true));
    }

    #[test]
    fn contract_expected_file_must_be_a_file_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/out.md"), "x").unwrap();
        let file = |path: &str| check_expect(&Expect::File { path: path.into() }, "", dir.path());
        assert_eq!(file("sub/out.md"), Ok(()));
        assert!(matches!(file("sub"), Err(Unmet::Missing(_))));
        assert!(matches!(file("nope"), Err(Unmet::Missing(_))));
        for outside in ["", "../x", "/etc/passwd", "sub/../../x"] {
            assert!(matches!(file(outside), Err(Unmet::Invalid(_))), "{outside}");
        }
    }

    #[test]
    fn contract_expected_json_and_schema() {
        let here = Path::new(".");
        assert_eq!(check_expect(&Expect::Json, " [1] \n", here), Ok(()));
        assert!(check_expect(&Expect::Json, "sure: [1]", here).is_err());
        let schema = Expect::Schema {
            schema: json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}),
        };
        assert_eq!(check_expect(&schema, r#"{"ok":true}"#, here), Ok(()));
        assert!(matches!(
            check_expect(&schema, r#"{"ok":1}"#, here),
            Err(Unmet::Missing(_))
        ));
        let broken = Expect::Schema {
            schema: json!({"type": 5}),
        };
        assert!(matches!(check_expect(&broken, "{}", here), Err(Unmet::Invalid(_))));
    }

    #[test]
    fn contract_an_unmet_expectation_turns_ok_into_empty() {
        let mut judgement = Judgement {
            class: RunClass::Ok,
            report: "not json".into(),
            usage: Usage::default(),
            denied_tool_calls: 0,
            warnings: vec![],
            retry_after_secs: None,
        };
        apply_expect(&mut judgement, None, Path::new("."));
        assert_eq!(judgement.class, RunClass::Ok);
        apply_expect(&mut judgement, Some(&Expect::Json), Path::new("."));
        assert_eq!(judgement.class, RunClass::Empty);
        assert!(judgement.warnings[0].starts_with("expectation not met"));
    }
}
