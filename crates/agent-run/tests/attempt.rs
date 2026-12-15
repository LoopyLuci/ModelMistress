//! One attempt with stub lanes, a stub sandbox and a stub broker: nothing real is started.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

use async_trait::async_trait;
use mm_agent_core::class::RunClass;
use mm_agent_core::record::Usage;
use mm_agent_core::task::{Effort, Expect, Task};
use mm_agent_core::traits::{
    Admission, AdmitRequest, Denial, Judgement, Lane, LaneRequest, LaunchPlan, ModelRoute, Network, Permit,
    ProbeReport, Sandbox, SandboxError, SandboxExit, SandboxSpec,
};
use mm_agent_run::{
    run_attempt, AttemptInput, Candidate, FixedTools, LaneAttempt, LaneContext, LaneTools, Mode, ModelPlan,
    RunSettings, RunToken, SandboxedLane, Selector, Services, TokenIssuer, TokenRequest, ToolsSource,
};

/// Passes its probe or not, and answers commands: `fail` exits 1, `bundle create` writes the file it names.
struct StubSandbox {
    pass: bool,
    runs: Mutex<Vec<SandboxSpec>>,
    stdout: String,
    error: Option<fn() -> SandboxError>,
}

impl StubSandbox {
    fn new(pass: bool) -> Self {
        Self {
            pass,
            runs: Mutex::new(Vec::new()),
            stdout: String::new(),
            error: None,
        }
    }
}

#[async_trait]
impl Sandbox for StubSandbox {
    fn backend(&self) -> &str {
        "stub"
    }

    async fn probe(&self) -> ProbeReport {
        ProbeReport {
            read_outside_blocked: self.pass,
            write_outside_blocked: self.pass,
            connect_elsewhere_blocked: self.pass,
            detail: if self.pass {
                String::new()
            } else {
                "the probe failed".into()
            },
        }
    }

    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        self.runs.lock().unwrap().push(spec.clone());
        if let Some(error) = self.error {
            return Err(error());
        }
        let command = spec.argv.last().cloned().unwrap_or_default();
        if let Some(rest) = command.split("bundle create '").nth(1) {
            let path = rest.split('\'').next().unwrap();
            fs::write(path, "bundle").unwrap();
        }
        Ok(SandboxExit {
            exit_code: Some(command.contains("fail") as i32),
            timed_out: false,
            stdout: format!("{}{command}\n", self.stdout),
            stderr: String::new(),
        })
    }
}

/// Lets a test keep a handle on the stub it gave the selector.
struct Shared(std::sync::Arc<StubSandbox>);

#[async_trait]
impl Sandbox for Shared {
    fn backend(&self) -> &str {
        "stub"
    }

    async fn probe(&self) -> ProbeReport {
        self.0.probe().await
    }

    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        self.0.run(spec).await
    }
}

fn shared(sb: StubSandbox) -> (Selector, std::sync::Arc<StubSandbox>) {
    let sb = std::sync::Arc::new(sb);
    let sel = Selector::new(vec![Candidate {
        sandbox: Box::new(Shared(sb.clone())),
        network: true,
    }]);
    (sel, sb)
}

type Act = Box<dyn Fn(&LaneContext<'_>) -> Judgement + Send + Sync>;

/// A lane that does what the test says to the workspace and answers with what it says.
struct StubLane {
    act: Act,
    seen: Mutex<Vec<(ModelRoute, LaneTools, Effort)>>,
}

fn stub(act: impl Fn(&LaneContext<'_>) -> Judgement + Send + Sync + 'static) -> StubLane {
    StubLane {
        act: Box::new(act),
        seen: Mutex::new(Vec::new()),
    }
}

#[async_trait]
impl LaneAttempt for StubLane {
    fn id(&self) -> &str {
        "text"
    }

    async fn run(&self, ctx: &LaneContext<'_>) -> Result<Judgement, SandboxError> {
        self.seen
            .lock()
            .unwrap()
            .push((ctx.route.clone(), ctx.tools, ctx.effort));
        Ok((self.act)(ctx))
    }
}

fn answer(class: RunClass, report: &str) -> Judgement {
    Judgement {
        class,
        report: report.into(),
        usage: Usage {
            input_tokens: Some(5),
            ..Usage::default()
        },
        denied_tool_calls: 0,
        warnings: Vec::new(),
        retry_after_secs: None,
    }
}

#[derive(Default)]
struct StubTokens {
    issued: Mutex<Vec<String>>,
    revoked: Mutex<Vec<String>>,
    refuse: bool,
}

#[async_trait]
impl TokenIssuer for StubTokens {
    async fn issue(&self, request: &TokenRequest) -> Result<RunToken, String> {
        if self.refuse {
            return Err("no budget".into());
        }
        let id = format!("id-{}", request.task_id);
        self.issued.lock().unwrap().push(id.clone());
        Ok(RunToken {
            id,
            secret: "mmr_0123456789abcdef0123456789abcdef".into(),
        })
    }

    async fn revoke(&self, id: &str) {
        self.revoked.lock().unwrap().push(id.to_string());
    }
}

struct Deny(RunClass);

#[async_trait]
impl Admission for Deny {
    async fn admit(&self, _: &AdmitRequest) -> Result<Permit, Denial> {
        Err(Denial {
            class: self.0,
            reason: "daily tokens".into(),
            retry_after_secs: Some(60),
        })
    }

    async fn release(&self, _: Permit, _: &Usage) {}
}

struct BrokenTools;

#[async_trait]
impl ToolsSource for BrokenTools {
    async fn tools(&self, _: &str, _: &str, _: &str) -> anyhow::Result<LaneTools> {
        anyhow::bail!("the hub is not answering")
    }
}

struct Env {
    source: tempfile::TempDir,
    work: tempfile::TempDir,
    result: tempfile::TempDir,
    task: Task,
    settings: RunSettings,
}

fn env() -> Env {
    let source = tempfile::tempdir().unwrap();
    fs::create_dir_all(source.path().join("src")).unwrap();
    fs::create_dir_all(source.path().join(".git")).unwrap();
    fs::write(source.path().join("src/a.rs"), "a").unwrap();
    fs::write(source.path().join("README.md"), "r").unwrap();
    fs::write(source.path().join(".git/HEAD"), "ref").unwrap();
    let task: Task = serde_json::from_str(
        r#"{"id":"t1","idempotency_key":"k","project":"repo","brief":"do it","data_class":"working",
            "scope":["src"],"model":"m1"}"#,
    )
    .unwrap();
    Env {
        source,
        work: tempfile::tempdir().unwrap(),
        result: tempfile::tempdir().unwrap(),
        task,
        settings: RunSettings::default(),
    }
}

fn selector(sandbox: StubSandbox, network: bool) -> Selector {
    Selector::new(vec![Candidate {
        sandbox: Box::new(sandbox),
        network,
    }])
}

async fn go(
    env: &Env,
    mode: Mode,
    sandboxes: &Selector,
    lane: &dyn LaneAttempt,
    tokens: &StubTokens,
    tools: &dyn ToolsSource,
    admission: Option<&dyn Admission>,
) -> mm_agent_run::AttemptResult {
    let input = AttemptInput {
        task: &env.task,
        attempt: 1,
        mode,
        source: env.source.path(),
        base_commit: Some("abcdef0123456789"),
        work_root: env.work.path(),
        result_dir: env.result.path(),
        model: ModelPlan {
            provider: "local".into(),
            model: None,
            broker_addr: "127.0.0.1:8787".into(),
        },
        settings: &env.settings,
    };
    let services = Services {
        sandboxes,
        lane,
        tokens,
        tools,
        admission,
    };
    run_attempt(&input, &services).await
}

fn empty(dir: &Path) -> bool {
    fs::read_dir(dir).unwrap().next().is_none()
}

#[tokio::test]
async fn no_sandbox_that_proves_itself_means_no_lane_and_no_token() {
    let e = env();
    let lane = stub(|_| answer(RunClass::Ok, "done"));
    let tokens = StubTokens::default();
    for sel in [
        selector(StubSandbox::new(false), true),
        selector(StubSandbox::new(true), false),
        Selector::new(vec![]),
    ] {
        let r = go(&e, Mode::Work, &sel, &lane, &tokens, &FixedTools(LaneTools::OFF), None).await;
        assert_eq!(r.record.class, RunClass::SandboxUnavailable);
        assert_eq!(r.record.sandbox, None);
        assert!(r.report.contains("no sandbox is available"));
    }
    assert!(lane.seen.lock().unwrap().is_empty());
    assert!(tokens.issued.lock().unwrap().is_empty());
    assert!(empty(e.work.path()), "no folders were made");
}

#[tokio::test]
async fn a_good_attempt_is_verified_and_bundled_and_leaves_nothing_behind() {
    let mut e = env();
    e.task.verify = vec!["make test".into()];
    let lane = stub(|ctx| {
        fs::write(ctx.base.workspace.join("src/new.rs"), "fn main() {}").unwrap();
        fs::write(ctx.base.workspace.join("src/a.rs"), "changed").unwrap();
        answer(RunClass::Ok, "all done")
    });
    let tokens = StubTokens::default();
    let sandboxes = selector(StubSandbox::new(true), true);
    let tools = FixedTools(LaneTools {
        hosted_web_search: true,
        ..LaneTools::OFF
    });
    let r = go(&e, Mode::Work, &sandboxes, &lane, &tokens, &tools, None).await;
    assert_eq!(r.record.class, RunClass::Ok, "{:?}", r.record.warnings);
    assert_eq!(r.record.sandbox.as_deref(), Some("stub"));
    assert_eq!(r.record.attempt, 1);
    assert_eq!(r.record.model.as_deref(), Some("m1"));
    assert_eq!(r.changed, ["src/a.rs", "src/new.rs"]);
    assert!(r.out_of_scope.is_empty());
    assert!(r.verify_log.as_deref().unwrap().contains("$ make test"));
    let bundle = r.bundle.expect("a bundle");
    assert!(bundle.starts_with(e.result.path()) && bundle.is_file());
    // The token went to the lane through the guest address, then was revoked.
    let seen = lane.seen.lock().unwrap();
    match &seen[0].0 {
        ModelRoute::Broker { base_url, token } => {
            assert_eq!(base_url, "http://127.0.0.1:8800");
            assert!(token.starts_with("mmr_"));
        }
        other => panic!("{other:?}"),
    }
    assert!(seen[0].1.hosted_web_search);
    assert_eq!(*tokens.revoked.lock().unwrap(), ["id-t1"]);
    assert!(empty(e.work.path()), "the attempt's folders are gone");
    // The source was never touched.
    assert_eq!(fs::read_to_string(e.source.path().join("src/a.rs")).unwrap(), "a");
}

#[tokio::test]
async fn the_verify_and_bundle_commands_run_with_no_network_and_no_stdin_and_git_is_hardened() {
    let mut e = env();
    e.task.verify = vec!["make".into()];
    let lane = stub(|ctx| {
        fs::write(ctx.base.workspace.join("src/x"), "x").unwrap();
        answer(RunClass::Ok, "ok")
    });
    let (sel, sb) = shared(StubSandbox::new(true));
    let r = go(
        &e,
        Mode::Work,
        &sel,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Ok, "{:?}", r.record.warnings);
    assert!(r.bundle.is_some());
    let runs = sb.runs.lock().unwrap();
    assert_eq!(runs.len(), 2, "verify, then the bundle");
    for spec in runs.iter() {
        assert_eq!(spec.network, Network::None);
        assert_eq!(spec.stdin, None);
        assert_eq!(&spec.argv[..2], ["/bin/sh", "-c"]);
    }
    let bundle = runs[1].argv.last().unwrap();
    assert!(bundle.contains("core.hooksPath=/dev/null") && bundle.contains("--no-verify"));
    assert!(bundle.contains("abcdef0123456789..HEAD"));
}

#[tokio::test]
async fn a_base_commit_that_is_not_a_hash_is_never_put_in_a_command() {
    let e = env();
    let lane = stub(|ctx| {
        fs::write(ctx.base.workspace.join("src/x"), "x").unwrap();
        answer(RunClass::Ok, "ok")
    });
    let (sel, sb) = shared(StubSandbox::new(true));
    let input = AttemptInput {
        task: &e.task,
        attempt: 1,
        mode: Mode::Work,
        source: e.source.path(),
        base_commit: Some("abc; rm -rf ~"),
        work_root: e.work.path(),
        result_dir: e.result.path(),
        model: ModelPlan {
            provider: "local".into(),
            model: None,
            broker_addr: "127.0.0.1:8787".into(),
        },
        settings: &e.settings,
    };
    let tokens = StubTokens::default();
    let tools = FixedTools(LaneTools::OFF);
    let services = Services {
        sandboxes: &sel,
        lane: &lane,
        tokens: &tokens,
        tools: &tools,
        admission: None,
    };
    let r = run_attempt(&input, &services).await;
    assert_eq!(r.record.class, RunClass::Unavailable);
    assert!(r.bundle.is_none() && sb.runs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_write_outside_the_scope_ends_the_attempt_with_no_verify_and_no_bundle() {
    let mut e = env();
    e.task.verify = vec!["make".into()];
    let lane = stub(|ctx| {
        fs::write(ctx.base.workspace.join("src/ok.rs"), "x").unwrap();
        fs::create_dir_all(ctx.base.workspace.join(".github/workflows")).unwrap();
        fs::write(ctx.base.workspace.join(".github/workflows/ci.yml"), "evil").unwrap();
        fs::write(ctx.base.workspace.join("README.md"), "pwned").unwrap();
        answer(RunClass::Ok, "done")
    });
    let sandbox = selector(StubSandbox::new(true), true);
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::PolicyDenied);
    assert_eq!(
        r.out_of_scope,
        [
            ".github/",
            ".github/workflows/",
            ".github/workflows/ci.yml",
            "README.md"
        ]
    );
    assert!(r.verify_log.is_none() && r.bundle.is_none());
    assert!(r.record.warnings.iter().any(|w| w.contains("outside the task's scope")));
    assert!(empty(e.result.path()));

    // With the check switched off the change is let through (the switch exists; it is the owner's).
    e.settings.set("scope-check", false).unwrap();
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Ok);
}

#[tokio::test]
async fn an_audit_may_change_nothing_and_has_an_effort_floor() {
    let mut e = env();
    e.task.effort = Effort::Low;
    let tokens = StubTokens::default();
    let sandbox = selector(StubSandbox::new(true), true);

    let reader = stub(|ctx| {
        let text = fs::read_to_string(ctx.base.workspace.join("src/a.rs")).unwrap();
        answer(RunClass::Ok, &format!("read {text}"))
    });
    let r = go(
        &e,
        Mode::Audit,
        &sandbox,
        &reader,
        &tokens,
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Ok);
    assert_eq!(r.record.effort, Effort::High);
    assert_eq!(reader.seen.lock().unwrap()[0].2, Effort::High);
    assert!(r.bundle.is_none() && r.changed.is_empty());

    let writer = stub(|ctx| {
        let _ = fs::write(ctx.base.workspace.join("src/a.rs"), "edited");
        fs::write(ctx.base.workspace.join("src/b.rs"), "new").unwrap();
        answer(RunClass::Ok, "done")
    });
    let r = go(
        &e,
        Mode::Audit,
        &sandbox,
        &writer,
        &tokens,
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::PolicyDenied);
    assert!(r.out_of_scope.contains(&"src/b.rs".to_string()), "{:?}", r.out_of_scope);
    assert!(r
        .record
        .warnings
        .iter()
        .any(|w| w.contains("an audit changed the workspace")));
    assert!(empty(e.work.path()), "a read-only copy is still removed");
}

#[tokio::test]
async fn safe_mode_has_every_hosted_tool_off_and_no_bundle() {
    let mut e = env();
    e.task.effort = Effort::Auto;
    let lane = stub(|ctx| {
        fs::write(ctx.base.workspace.join("src/new.rs"), "x").unwrap();
        answer(RunClass::Ok, "ok")
    });
    let tools = FixedTools(LaneTools {
        hosted_web_search: true,
        hosted_code_execution: true,
        hosted_mcp: true,
    });
    let sandbox = selector(StubSandbox::new(true), true);
    let r = go(&e, Mode::Safe, &sandbox, &lane, &StubTokens::default(), &tools, None).await;
    assert_eq!(r.record.class, RunClass::Ok);
    assert!(r.bundle.is_none());
    assert_eq!(lane.seen.lock().unwrap()[0].1, LaneTools::OFF);
    assert_eq!(r.record.effort, Effort::Medium);
    // Work mode never gets code execution or remote MCP, whatever the source says.
    let r = go(&e, Mode::Work, &sandbox, &lane, &StubTokens::default(), &tools, None).await;
    assert_eq!(r.record.class, RunClass::Ok);
    let seen = lane.seen.lock().unwrap();
    assert_eq!(
        seen[1].1,
        LaneTools {
            hosted_web_search: true,
            ..LaneTools::OFF
        }
    );
}

#[tokio::test]
async fn unreadable_lane_tools_mean_everything_off_with_a_warning() {
    let e = env();
    let lane = stub(|_| answer(RunClass::Ok, "ok"));
    let sandbox = selector(StubSandbox::new(true), true);
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &BrokenTools,
        None,
    )
    .await;
    assert_eq!(lane.seen.lock().unwrap()[0].1, LaneTools::OFF);
    assert!(r.record.warnings.iter().any(|w| w.contains("all off")));
}

#[tokio::test]
async fn hostile_output_is_cleaned_and_cut_and_the_token_is_never_kept() {
    let mut e = env();
    e.settings.max_report_bytes = 200;
    let lane = stub(|ctx| {
        let ModelRoute::Broker { token, .. } = &ctx.route else {
            unreachable!()
        };
        let mut j = answer(
            RunClass::Ok,
            &format!(
                "\u{1b}]0;owned\u{7}\u{1b}[2Jtoken {token} sk\x2dabcdefghijklmnopqrstuv {}",
                "A".repeat(10_000)
            ),
        );
        j.warnings.push(format!("leaked {token}"));
        j
    });
    let sandbox = selector(StubSandbox::new(true), true);
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert!(r.report.len() <= 200 + 3);
    let all = format!("{:?} {}", r.record, r.report);
    for gone in ["mmr_0123", "sk-abc", "\u{1b}", "\u{7}"] {
        assert!(!all.contains(gone), "{gone}");
    }
}

#[tokio::test]
async fn timeouts_refusals_and_denial_counts_are_recorded_and_stop_the_pipeline() {
    let mut e = env();
    e.task.verify = vec!["make".into()];
    let sandbox = selector(StubSandbox::new(true), true);

    let slow = stub(|_| answer(RunClass::Timeout, ""));
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &slow,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Timeout);
    assert!(r.verify_log.is_none());

    let refusing = stub(|_| Judgement {
        denied_tool_calls: 3,
        ..answer(RunClass::Refused, "")
    });
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &refusing,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Refused);
    assert_eq!(r.record.denied_tool_calls, 3);
    assert!(r.record.warnings.iter().any(|w| w.contains("3 tool call(s) denied")));
    assert_eq!(r.record.usage.input_tokens, Some(5));

    // A readable answer with denials is ok, with the count and a warning.
    let partial = stub(|_| Judgement {
        denied_tool_calls: 2,
        ..answer(RunClass::Ok, "mostly")
    });
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &partial,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!((r.record.class, r.record.denied_tool_calls), (RunClass::Ok, 2));
}

#[tokio::test]
async fn failed_verify_and_unmet_expectations_have_their_classes() {
    let mut e = env();
    e.task.verify = vec!["fail now".into(), "never reached".into()];
    let lane = stub(|_| answer(RunClass::Ok, "ok"));
    let sb = StubSandbox::new(true);
    let (sandbox, _) = shared(sb);
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Verify);
    let log = r.verify_log.unwrap();
    assert!(log.contains("fail now") && !log.contains("never reached"));

    e.task.verify.clear();
    e.task.expect = Some(Expect::File { path: "out.md".into() });
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &StubTokens::default(),
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::Empty);
}

#[tokio::test]
async fn a_denied_admission_or_token_stops_before_the_lane() {
    let e = env();
    let lane = stub(|_| answer(RunClass::Ok, "ok"));
    let sandbox = selector(StubSandbox::new(true), true);
    let tokens = StubTokens::default();
    let denied = Deny(RunClass::Quota);
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &tokens,
        &FixedTools(LaneTools::OFF),
        Some(&denied),
    )
    .await;
    assert_eq!(r.record.class, RunClass::Quota);
    assert!(r.report.contains("daily tokens"));

    let refusing = StubTokens {
        refuse: true,
        ..StubTokens::default()
    };
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &lane,
        &refusing,
        &FixedTools(LaneTools::OFF),
        None,
    )
    .await;
    assert_eq!(r.record.class, RunClass::PolicyDenied);
    assert!(lane.seen.lock().unwrap().is_empty());
    assert!(empty(e.work.path()));
}

#[tokio::test]
async fn a_sandbox_that_fails_to_run_is_a_class_not_a_panic() {
    let e = env();
    let lane_for = |error: fn() -> SandboxError| {
        let mut sb = StubSandbox::new(true);
        sb.error = Some(error);
        (selector(sb, true), SandboxedLane(Plain))
    };
    for (error, class) in [
        (
            (|| SandboxError::Unavailable("gone".into())) as fn() -> SandboxError,
            RunClass::SandboxUnavailable,
        ),
        (|| SandboxError::Failed("boom".into()), RunClass::Unavailable),
    ] {
        let (sandbox, lane) = lane_for(error);
        let r = go(
            &e,
            Mode::Work,
            &sandbox,
            &lane,
            &StubTokens::default(),
            &FixedTools(LaneTools::OFF),
            None,
        )
        .await;
        assert_eq!(r.record.class, class);
    }
}

/// A lane through the real `SandboxedLane`: the tool configuration reaches the sandbox's environment, nothing else of
/// the host does, and the output is judged by the shared judge.
struct Plain;

impl Lane for Plain {
    fn id(&self) -> &str {
        "text"
    }

    fn launch(&self, request: &LaneRequest) -> anyhow::Result<LaunchPlan> {
        Ok(LaunchPlan {
            argv: vec!["agent".into()],
            env: [("MODEL".to_string(), request.model.clone().unwrap_or_default())].into(),
            stdin: Some(request.brief.clone()),
        })
    }

    fn judge(&self, exit: &SandboxExit) -> Judgement {
        mm_agent_core::judge::judge("text", exit)
    }
}

#[tokio::test]
async fn the_real_lane_wrapper_passes_only_its_own_environment_and_the_tool_config() {
    std::env::set_var("MM_TEST_HOST_SECRET", "hostvalue");
    let e = env();
    let (sandbox, sb) = shared(StubSandbox::new(true));
    let tools = FixedTools(LaneTools {
        hosted_web_search: true,
        ..LaneTools::OFF
    });
    let r = go(
        &e,
        Mode::Work,
        &sandbox,
        &SandboxedLane(Plain),
        &StubTokens::default(),
        &tools,
        None,
    )
    .await;
    // The stub prints the command, not an end event, so the shared judge calls it what it is.
    assert_ne!(r.record.class, RunClass::Ok);
    let runs = sb.runs.lock().unwrap();
    let spec = &runs[0];
    let names: Vec<&str> = spec.env.keys().map(String::as_str).collect();
    assert_eq!(names, ["MM_LANE_TOOLS", "MODEL"]);
    assert_eq!(
        spec.env["MM_LANE_TOOLS"],
        r#"{"hosted_web_search":true,"hosted_code_execution":false,"hosted_mcp":false}"#
    );
    assert_eq!(spec.env["MODEL"], "m1");
    assert_eq!(
        spec.network,
        Network::Broker {
            addr: "127.0.0.1:8787".into()
        }
    );
    assert_eq!(spec.limits.wall_secs, 3600);
    assert!(spec.stdin.as_ref().unwrap().ends_with("brief.md"));
    assert_eq!(
        fs::read_to_string(spec.stdin.as_ref().unwrap()).ok(),
        None,
        "the scratch folder is gone"
    );
}
