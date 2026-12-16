//! One attempt, start to finish (design 4.5 to 4.7): a copy of the repository, a sandbox that probed OK, a run token,
//! the lane, the judge, the scope check, the verify commands inside the sandbox, and the bundle out. It never returns
//! an error: every way to fail is a run class.

use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use mm_agent_core::class::RunClass;
use mm_agent_core::contract::{apply_expect, cap_output, run_command, run_verify, VerifyOptions};
use mm_agent_core::record::{RunRecord, Usage};
use mm_agent_core::task::{Effort, Task};
use mm_agent_core::traits::{
    Admission, AdmitRequest, Judgement, Limits, ModelRoute, Network, Sandbox, SandboxError, SandboxSpec,
};
use mm_agent_sandbox::relay::GUEST_RELAY_PORT;

use crate::lane::{LaneAttempt, LaneContext};
use crate::redact::Redactor;
use crate::select::Selector;
use crate::settings::{Mode, RunSettings};
use crate::tools::{LaneTools, ToolsSource};
use crate::workspace;

/// Where a lane's route ends inside every relay-backed sandbox (changes/P2b.md).
pub fn guest_base_url() -> String {
    format!("http://127.0.0.1:{GUEST_RELAY_PORT}")
}

pub struct TokenRequest {
    pub task_id: String,
    pub project: String,
    pub provider: String,
    pub model: String,
    pub ttl_secs: u64,
}

/// A run token. It is never printed.
pub struct RunToken {
    pub id: String,
    pub secret: String,
}

impl fmt::Debug for RunToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunToken")
            .field("id", &self.id)
            .field("secret", &"<hidden>")
            .finish()
    }
}

/// The broker side of a run token: one per attempt, revoked when it ends.
#[async_trait]
pub trait TokenIssuer: Send + Sync {
    async fn issue(&self, request: &TokenRequest) -> Result<RunToken, String>;
    async fn revoke(&self, id: &str);
}

/// Which provider and model the lane's calls go to, and where the broker listens on this machine.
#[derive(Debug, Clone)]
pub struct ModelPlan {
    pub provider: String,
    pub model: Option<String>,
    pub broker_addr: String,
}

pub struct Services<'a> {
    pub sandboxes: &'a Selector,
    pub lane: &'a dyn LaneAttempt,
    pub tokens: &'a dyn TokenIssuer,
    pub tools: &'a dyn ToolsSource,
    pub admission: Option<&'a dyn Admission>,
}

pub struct AttemptInput<'a> {
    pub task: &'a Task,
    /// Counted from 1.
    pub attempt: u32,
    pub mode: Mode,
    /// The repository to copy.
    pub source: &'a Path,
    /// The commit the copy is at; without it nothing is bundled.
    pub base_commit: Option<&'a str>,
    /// A folder the attempt makes its own folders in, and removes them from.
    pub work_root: &'a Path,
    /// Where the bundle is put (it has to exist).
    pub result_dir: &'a Path,
    pub model: ModelPlan,
    pub settings: &'a RunSettings,
}

#[derive(Debug, Clone)]
pub struct AttemptResult {
    pub record: RunRecord,
    /// The lane's report, redacted, cut to the setting's size.
    pub report: String,
    /// What the verify commands printed, redacted.
    pub verify_log: Option<String>,
    pub bundle: Option<PathBuf>,
    pub changed: Vec<String>,
    pub out_of_scope: Vec<String>,
}

/// The folders of one attempt, removed when it ends. Only a folder the attempt made is ever removed.
struct Folders {
    root: PathBuf,
    workspace: PathBuf,
    scratch: PathBuf,
    output: PathBuf,
}

impl Folders {
    fn make(work_root: &Path, task_id: &str, attempt: u32) -> std::io::Result<Self> {
        let root = work_root.join(format!(
            "{}-{attempt}-{}",
            file_safe(task_id),
            uuid::Uuid::new_v4().simple()
        ));
        let me = Self {
            workspace: root.join("workspace"),
            scratch: root.join("scratch"),
            output: root.join("output"),
            root,
        };
        // Before the folders exist, a failure leaves nothing to remove.
        std::fs::create_dir(&me.root)?;
        for dir in [&me.workspace, &me.scratch, &me.output] {
            std::fs::create_dir(dir)?;
        }
        Ok(me)
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        // A read-only audit copy has to be writable again to be removed on Windows.
        let _ = clear_readonly(&self.root);
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn clear_readonly(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            clear_readonly(&entry.path())?;
        } else if kind.is_file() {
            let mut perms = std::fs::metadata(entry.path())?.permissions();
            if perms.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                perms.set_readonly(false);
                std::fs::set_permissions(entry.path(), perms)?;
            }
        }
    }
    Ok(())
}

/// Letters, digits, `-` and `_`: what a task id may put into a file name.
fn file_safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The effort a mode allows: an audit is at least `high`, a safe run at least `medium`. `xhigh` stays explicit.
pub fn effort_floor(mode: Mode, asked: Effort) -> Effort {
    let rank = |e: Effort| match e {
        Effort::Auto | Effort::Low => 0,
        Effort::Medium => 1,
        Effort::High => 2,
        Effort::Xhigh => 3,
    };
    let floor = match mode {
        Mode::Audit => Effort::High,
        Mode::Safe => Effort::Medium,
        Mode::Work => return asked,
    };
    if rank(asked) < rank(floor) {
        floor
    } else {
        asked
    }
}

struct Ended {
    class: RunClass,
    report: String,
    usage: Usage,
    denied: u32,
    warnings: Vec<String>,
    sandbox: Option<String>,
    verify_log: Option<String>,
    bundle: Option<PathBuf>,
    changed: Vec<String>,
    out_of_scope: Vec<String>,
}

impl Ended {
    fn new(class: RunClass, why: impl Into<String>) -> Self {
        Self {
            class,
            report: why.into(),
            usage: Usage::default(),
            denied: 0,
            warnings: Vec::new(),
            sandbox: None,
            verify_log: None,
            bundle: None,
            changed: Vec::new(),
            out_of_scope: Vec::new(),
        }
    }
}

pub async fn run_attempt(input: &AttemptInput<'_>, services: &Services<'_>) -> AttemptResult {
    let started_at = Utc::now();
    let mut redactor = Redactor::default();
    let ended = attempt(input, services, &mut redactor).await;
    let redactor = redactor;
    let (report, _) = {
        let cleaned = redactor.redact(&ended.report);
        let (kept, cut) = cap_output(&cleaned, input.settings.max_report_bytes);
        (kept.to_string(), cut)
    };
    let mut warnings: Vec<String> = ended.warnings.iter().map(|w| redactor.redact(w)).collect();
    if ended.denied > 0 && !warnings.iter().any(|w| w.contains("denied")) {
        warnings.push(format!("{} tool call(s) denied", ended.denied));
    }
    let record = RunRecord {
        task_id: input.task.id.clone(),
        attempt: input.attempt,
        lane: services.lane.id().to_string(),
        provider: Some(input.model.provider.clone()),
        model: input.model.model.clone().or_else(|| input.task.model.clone()),
        effort: effort_floor(input.mode, input.task.effort),
        sandbox: ended.sandbox,
        class: ended.class,
        started_at,
        ended_at: Utc::now(),
        usage: ended.usage,
        denied_tool_calls: ended.denied,
        warnings,
    };
    AttemptResult {
        record,
        report,
        verify_log: ended.verify_log,
        bundle: ended.bundle,
        changed: ended.changed,
        out_of_scope: ended.out_of_scope,
    }
}

fn limits(settings: &RunSettings, wall_secs: u64) -> Limits {
    Limits {
        memory_bytes: settings.memory_mib << 20,
        max_processes: settings.max_processes,
        cpu_percent: settings.cpu_percent,
        wall_secs,
    }
}

async fn attempt(input: &AttemptInput<'_>, services: &Services<'_>, redactor: &mut Redactor) -> Ended {
    let (task, settings) = (input.task, input.settings);
    let Some(model) = input.model.model.clone().or_else(|| task.model.clone()) else {
        return Ended::new(RunClass::Usage, "no model was chosen for the lane");
    };

    // 1. A sandbox that proved itself. Nothing else happens first.
    let ttl = settings
        .probe_cache
        .then(|| Duration::from_secs(settings.probe_cache_secs));
    let sandbox: &dyn Sandbox = match services.sandboxes.pick(true, ttl).await {
        Ok(s) => s,
        Err(why) => return Ended::new(RunClass::SandboxUnavailable, format!("no sandbox is available: {why}")),
    };
    let backend = sandbox.backend().to_string();
    let done = |mut e: Ended| {
        e.sandbox = Some(backend.clone());
        e
    };

    // 2. The copy and the folders.
    let folders = match Folders::make(input.work_root, &task.id, input.attempt) {
        Ok(f) => f,
        Err(e) => {
            return done(Ended::new(
                RunClass::Unavailable,
                format!("no folders for the attempt: {e}"),
            ))
        }
    };
    if let Err(e) = workspace::copy_tree(input.source, &folders.workspace, &settings.exclude) {
        return done(Ended::new(
            RunClass::Unavailable,
            format!("the workspace copy failed: {e}"),
        ));
    }
    let brief = folders.scratch.join("brief.md");
    if let Err(e) = std::fs::write(&brief, &task.brief) {
        return done(Ended::new(
            RunClass::Unavailable,
            format!("the brief could not be written: {e}"),
        ));
    }
    let before = match workspace::snapshot(&folders.workspace) {
        Ok(s) => s,
        Err(e) => {
            return done(Ended::new(
                RunClass::Unavailable,
                format!("the workspace could not be read: {e}"),
            ))
        }
    };
    if input.mode == Mode::Audit && settings.audit_readonly_files {
        if let Err(e) = workspace::make_readonly(&folders.workspace) {
            return done(Ended::new(
                RunClass::Unavailable,
                format!("the workspace could not be locked: {e}"),
            ));
        }
    }

    // 3. What the lane may use, from the broker. Unreadable is everything off.
    let mut warnings = Vec::new();
    let tools = match services.tools.tools(&task.project, &input.model.provider, &model).await {
        Ok(t) => t,
        Err(e) => {
            warnings.push(format!("lane tools unreadable, all off: {e}"));
            LaneTools::OFF
        }
    }
    .for_mode(input.mode);

    // 4. Admission, then the run token.
    let permit = match services.admission {
        Some(admission) => {
            let request = AdmitRequest {
                task_id: task.id.clone(),
                project: task.project.clone(),
                provider: input.model.provider.clone(),
                model: model.clone(),
                data_class: task.data_class,
                estimated_tokens: task.brief.len() as u64 / 4 + 1,
            };
            match admission.admit(&request).await {
                Ok(p) => Some((admission, p)),
                Err(denial) => {
                    let mut e = Ended::new(denial.class, denial.reason);
                    e.warnings = warnings;
                    return done(e);
                }
            }
        }
        None => None,
    };
    let wall = task.timeout_secs.max(1);
    let token = services
        .tokens
        .issue(&TokenRequest {
            task_id: task.id.clone(),
            project: task.project.clone(),
            provider: input.model.provider.clone(),
            model: model.clone(),
            ttl_secs: wall.saturating_add(60),
        })
        .await;
    let token = match token {
        Ok(t) => t,
        Err(why) => {
            if let Some((admission, permit)) = permit {
                admission.release(permit, &Usage::default()).await;
            }
            let mut e = Ended::new(RunClass::PolicyDenied, format!("no run token: {why}"));
            e.warnings = warnings;
            return done(e);
        }
    };
    *redactor = Redactor::new([token.secret.clone()]);

    // 5. The lane.
    let effort = effort_floor(input.mode, task.effort);
    let base = SandboxSpec {
        argv: Vec::new(),
        env: Default::default(),
        workspace: folders.workspace.clone(),
        scratch: folders.scratch.clone(),
        output: folders.output.clone(),
        stdin: None,
        network: Network::Broker {
            addr: input.model.broker_addr.clone(),
        },
        limits: limits(settings, wall),
    };
    let ctx = LaneContext {
        sandbox,
        task,
        attempt: input.attempt,
        effort,
        model: Some(model),
        route: ModelRoute::Broker {
            base_url: guest_base_url(),
            token: token.secret.clone(),
        },
        tools,
        brief,
        base: base.clone(),
    };
    let ran = services.lane.run(&ctx).await;
    services.tokens.revoke(&token.id).await;
    let mut judgement = match ran {
        Ok(j) => j,
        Err(e) => {
            if let Some((admission, permit)) = permit {
                admission.release(permit, &Usage::default()).await;
            }
            let class = match e {
                SandboxError::Unavailable(_) => RunClass::SandboxUnavailable,
                SandboxError::Failed(_) => RunClass::Unavailable,
            };
            let mut ended = Ended::new(class, e.to_string());
            ended.warnings = warnings;
            return done(ended);
        }
    };
    if let Some((admission, permit)) = permit {
        admission.release(permit, &judgement.usage).await;
    }
    warnings.append(&mut judgement.warnings);

    // 6. What changed, and whether it was allowed.
    let mut ended = from_judgement(judgement);
    ended.warnings.splice(0..0, warnings);
    let after = workspace::snapshot(&folders.workspace);
    let changed = match &after {
        Ok(after) => workspace::changed(&before, after),
        Err(e) => {
            ended.class = RunClass::PolicyDenied;
            ended
                .warnings
                .push(format!("the workspace could not be checked afterwards: {e}"));
            Vec::new()
        }
    };
    if settings.scope_check {
        let outside = if input.mode == Mode::Audit {
            changed.clone()
        } else {
            workspace::out_of_scope(&changed, &task.scope)
        };
        if !outside.is_empty() {
            ended.class = RunClass::PolicyDenied;
            let shown: Vec<&str> = outside.iter().take(20).map(String::as_str).collect();
            let why = if input.mode == Mode::Audit {
                "an audit changed the workspace"
            } else {
                "writes outside the task's scope"
            };
            ended.warnings.push(format!("{why}: {}", shown.join(", ")));
            ended.out_of_scope = outside;
        }
    }
    ended.changed = changed;
    if ended.class == RunClass::PolicyDenied {
        return done(ended);
    }

    // 7. Expectations, then the verify commands, in the sandbox with no network.
    if ended.class == RunClass::Ok {
        let mut j = Judgement {
            class: ended.class,
            report: ended.report.clone(),
            usage: ended.usage.clone(),
            denied_tool_calls: ended.denied,
            warnings: Vec::new(),
            retry_after_secs: None,
        };
        apply_expect(&mut j, task.expect.as_ref(), &folders.workspace);
        ended.class = j.class;
        ended.warnings.append(&mut j.warnings);
    }
    let shell: Vec<&str> = settings.shell.iter().map(String::as_str).collect();
    let options = VerifyOptions {
        shell: &shell,
        timeout_secs: settings.verify_timeout_secs,
        max_log_bytes: settings.max_log_bytes,
    };
    let redact = |text: &str| redactor.redact(text);
    if ended.class == RunClass::Ok && settings.verify && input.mode != Mode::Audit && !task.verify.is_empty() {
        match run_verify(sandbox, &base, &task.verify, options, &redact).await {
            Ok(v) => {
                ended.verify_log = Some(v.log);
                if !v.passed {
                    ended.class = RunClass::Verify;
                    ended
                        .warnings
                        .push(format!("verify failed: {}", v.failed.unwrap_or_default()));
                }
            }
            Err(e) => {
                ended.class = RunClass::SandboxUnavailable;
                ended.warnings.push(format!("verify could not run: {e}"));
            }
        }
    }

    // 8. The bundle, made inside the sandbox: the host never runs git in the copy.
    if ended.class == RunClass::Ok && settings.bundle && input.mode == Mode::Work && !ended.changed.is_empty() {
        match bundle(input, sandbox, &base, &folders, options, &redact).await {
            Ok(path) => ended.bundle = Some(path),
            Err(why) => {
                ended.class = RunClass::Unavailable;
                ended.warnings.push(format!("no bundle: {why}"));
            }
        }
    }
    done(ended)
}

fn from_judgement(j: Judgement) -> Ended {
    let mut e = Ended::new(j.class, j.report);
    e.usage = j.usage;
    e.denied = j.denied_tool_calls;
    e.warnings = j.warnings;
    e
}

/// Commits the change and bundles it, both inside the sandbox, then copies the bundle out of the output folder.
async fn bundle(
    input: &AttemptInput<'_>,
    sandbox: &dyn Sandbox,
    base: &SandboxSpec,
    folders: &Folders,
    options: VerifyOptions<'_>,
    redact: &(dyn Fn(&str) -> String + Send + Sync),
) -> Result<PathBuf, String> {
    let commit = input.base_commit.ok_or("the base commit is not known")?;
    if !(7..=64).contains(&commit.len()) || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the base commit is not a commit hash".into());
    }
    let out = folders.output.join("attempt.bundle");
    // Hooks and filters off: nothing in the copy's config may run.
    let git = "git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c commit.gpgsign=false";
    let script = format!(
        "{git} add -A && {git} -c user.name=mm-agent -c user.email=mm-agent@localhost commit -q --no-verify -m 'mm-agent attempt' \
         && {git} bundle create '{}' {commit}..HEAD",
        out.display()
    );
    let outcome = run_command(sandbox, base, &script, options, redact)
        .await
        .map_err(|e| e.to_string())?;
    if !outcome.passed || !out.is_file() {
        return Err(format!("git failed: {}", outcome.log.trim()));
    }
    let name = format!("{}-{}.bundle", file_safe(&input.task.id), input.attempt);
    let dest = input.result_dir.join(name);
    std::fs::copy(&out, &dest).map_err(|e| e.to_string())?;
    Ok(dest)
}
