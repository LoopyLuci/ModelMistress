//! The agent task queue as hub operations (design 4.6, 4.7, 4.9; P4a): `agents.*` (switches, sandbox, lanes), `task.*`,
//! `project.*` and `provider.policy.*` (thin wrappers over the broker's operations). All of them are the owner's: a peer
//! key reaches the model routes only, and the owner's token is accepted from this machine only, the same gate the key
//! operations pass. The frozen list is in `docs/agents.md`.
//!
//! The orchestrator is off until the owner switches it on (`agents.settings.set enabled`). Then the hub starts the
//! queue's dispatcher; each attempt is `mm_agent_run::run_attempt` and each publication is `mm_agent_publish::publish`
//! (off unless the owner turns it on). Settings live in `<home>/agents/settings.json`, the queue in
//! `<home>/agents/queue.db`, what an attempt left behind in `<home>/agents/tasks/<id>.json`.

// async-trait marks the methods it rewrites `#[must_use]`, on return types that already are.
#![allow(clippy::double_must_use)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mm_agent_core::class::RunClass;
use mm_agent_core::fallback::Fallback;
use mm_agent_core::record::Usage;
use mm_agent_core::task::{DataClass, Task, TaskState};
use mm_agent_core::traits::{Admission, Judgement};
use mm_agent_publish::{Forge, GitHubForge, PublishError, PublishRequest, PublishSettings, Published};
use mm_agent_queue::{
    Attempt, AttemptRequest, Config, Dispatcher, Entry, Placement, Progress, Queue, QueueError, Slots,
};
use mm_agent_run::{
    AttemptInput, ConfiguredLane, LaneConfig, LaneTools, Mode, ModelPlan, RunSettings, RunToken, SandboxedLane,
    Selector, Services, TokenIssuer, TokenRequest, ToolsSource,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::broker::policy;
use crate::engine::{Fail, Result};
use crate::hub::Hub;

const BACKENDS: &[&str] = &["auto", "wsl", "linux", "appcontainer"];

// ---- settings -----------------------------------------------------------------------------------------------

/// How many tasks may be in flight (the queue's limits).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlotSettings {
    pub global: usize,
    pub per_lane: usize,
    pub per_project: usize,
    pub per_provider: usize,
    pub lanes: BTreeMap<String, usize>,
    pub projects: BTreeMap<String, usize>,
    pub providers: BTreeMap<String, usize>,
}

impl Default for SlotSettings {
    fn default() -> Self {
        let s = Slots::default();
        Self {
            global: s.global,
            per_lane: s.per_lane,
            per_project: s.per_project,
            per_provider: s.per_provider,
            lanes: BTreeMap::new(),
            projects: BTreeMap::new(),
            providers: BTreeMap::new(),
        }
    }
}

/// Which confinement backend runs attempts. `auto` offers every backend this machine can have, first proven wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SandboxChoice {
    pub backend: String,
    /// The WSL base image and the folder its throw-away distros live in.
    pub wsl_base: Option<PathBuf>,
    pub wsl_root: Option<PathBuf>,
}

impl Default for SandboxChoice {
    fn default() -> Self {
        Self {
            backend: "auto".into(),
            wsl_base: None,
            wsl_root: None,
        }
    }
}

/// A lane the owner offers to tasks: the harness program and where it reads its route (see `LaneConfig`), and the
/// provider and model it uses unless the task names a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaneSetting {
    pub id: String,
    #[serde(default)]
    pub enabled: bool,
    pub binary: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub base_url_env: Option<String>,
    #[serde(default)]
    pub token_env: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "yes")]
    pub brief_on_stdin: bool,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
}

fn yes() -> bool {
    true
}

impl LaneSetting {
    fn config(&self) -> LaneConfig {
        LaneConfig {
            id: self.id.clone(),
            enabled: self.enabled,
            binary: self.binary.clone(),
            args: self.args.clone(),
            base_url_env: self.base_url_env.clone(),
            token_env: self.token_env.clone(),
            env: self.env.clone(),
            brief_on_stdin: self.brief_on_stdin,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsSettings {
    /// The master switch. Off: no queue runs, no task is accepted.
    pub enabled: bool,
    /// The queue takes no new task into work while this is on (running ones finish).
    pub paused: bool,
    pub slots: SlotSettings,
    /// Seconds between output-growth checks; `null` turns the watchdog off.
    pub watchdog_secs: Option<u64>,
    pub lease_secs: u64,
    pub backoff_secs: u64,
    pub backoff_max_secs: u64,
    pub quota_wait_secs: u64,
    /// How often the dispatcher looks at the queue.
    pub poll_ms: u64,
    pub default_mode: Mode,
    /// What a run token of one attempt may spend.
    pub token_max_requests: u32,
    pub token_max_tokens: u64,
    pub sandbox: SandboxChoice,
    pub run: RunSettings,
    /// Off by default: an attempt leaves its bundle and nothing is pushed.
    pub publish: PublishSettings,
    pub lanes: Vec<LaneSetting>,
}

impl Default for AgentsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            paused: false,
            slots: SlotSettings::default(),
            watchdog_secs: Some(300),
            lease_secs: 60,
            backoff_secs: 30,
            backoff_max_secs: 1800,
            quota_wait_secs: 3600,
            poll_ms: 2000,
            default_mode: Mode::Work,
            token_max_requests: 500,
            token_max_tokens: 2_000_000,
            sandbox: SandboxChoice::default(),
            run: RunSettings::default(),
            publish: PublishSettings {
                enabled: false,
                ..PublishSettings::default()
            },
            lanes: Vec::new(),
        }
    }
}

impl AgentsSettings {
    fn dispatch_config(&self) -> Config {
        Config {
            paused: self.paused,
            slots: Slots {
                global: self.slots.global,
                per_lane: self.slots.per_lane,
                per_project: self.slots.per_project,
                per_provider: self.slots.per_provider,
                lanes: self.slots.lanes.clone(),
                projects: self.slots.projects.clone(),
                providers: self.slots.providers.clone(),
            },
            lease: Duration::from_secs(self.lease_secs),
            watchdog: self.watchdog_secs.map(Duration::from_secs),
            backoff: Duration::from_secs(self.backoff_secs),
            backoff_max: Duration::from_secs(self.backoff_max_secs),
            quota_wait: Duration::from_secs(self.quota_wait_secs),
            poll: Duration::from_millis(self.poll_ms),
        }
    }

    fn check(&self) -> Result<()> {
        let bad = |what: &str| Err(Fail::invalid(format!("{what} must be at least 1")));
        let s = &self.slots;
        let all = [s.global, s.per_lane, s.per_project, s.per_provider];
        if all.contains(&0)
            || [&s.lanes, &s.projects, &s.providers]
                .iter()
                .any(|m| m.values().any(|v| *v == 0))
        {
            return bad("every slot limit");
        }
        if self.watchdog_secs == Some(0) {
            return bad("watchdog_secs (or null for off)");
        }
        if self.lease_secs == 0 || self.backoff_secs == 0 || self.backoff_max_secs == 0 || self.quota_wait_secs == 0 {
            return bad("lease_secs, backoff_secs, backoff_max_secs and quota_wait_secs");
        }
        if self.poll_ms < 20 {
            return Err(Fail::invalid("poll_ms must be at least 20"));
        }
        if self.token_max_requests == 0 || self.token_max_tokens == 0 {
            return bad("token_max_requests and token_max_tokens");
        }
        if !BACKENDS.contains(&self.sandbox.backend.as_str()) {
            return Err(Fail::invalid(format!(
                "sandbox backend must be one of {}",
                BACKENDS.join(", ")
            )));
        }
        Ok(())
    }
}

fn dir(home: &Path) -> PathBuf {
    home.join("agents")
}

pub fn settings(home: &Path) -> Result<AgentsSettings> {
    crate::cloud::read_json(&dir(home).join("settings.json"))
}

fn save_settings(home: &Path, s: &AgentsSettings) -> Result<()> {
    s.check()?;
    crate::cloud::write_json(&dir(home).join("settings.json"), s, false)
}

/// The settings with `patch` laid over them. A name that is not a setting is refused, so a typo changes nothing.
fn merge_checked<T: Serialize + for<'de> Deserialize<'de>>(current: &T, patch: &Value, what: &str) -> Result<T> {
    let mut value = serde_json::to_value(current).map_err(|e| Fail::invalid(e.to_string()))?;
    let (Some(into), Some(from)) = (value.as_object_mut(), patch.as_object()) else {
        return Err(Fail::invalid(format!("{what} must be an object")));
    };
    for (k, v) in from {
        if !into.contains_key(k) {
            return Err(Fail::invalid(format!("{what} has no setting {k:?}")));
        }
        into.insert(k.clone(), v.clone());
    }
    serde_json::from_value(value).map_err(|e| Fail::invalid(format!("{what}: {e}")))
}

// ---- projects and what an attempt leaves behind -------------------------------------------------------------

/// What the agents need to know about a project beyond its privacy record (`broker.project.*`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectRecord {
    /// The repository to copy into the sandbox.
    pub repo: Option<String>,
    /// Where `agent/<task-id>` is pushed.
    pub remote: Option<String>,
    /// `owner/name` of the repository on the forge, for the pull request.
    pub forge_repo: Option<String>,
    pub base_branch: String,
    /// The commit the copy is at; empty: the repository's HEAD when the attempt starts.
    pub base_commit: Option<String>,
    /// The write scope a task gets when it names none.
    pub scope: Vec<String>,
}

impl Default for ProjectRecord {
    fn default() -> Self {
        Self {
            repo: None,
            remote: None,
            forge_repo: None,
            base_branch: "main".into(),
            base_commit: None,
            scope: Vec::new(),
        }
    }
}

fn project_records(home: &Path) -> Result<BTreeMap<String, ProjectRecord>> {
    crate::cloud::read_json(&dir(home).join("projects.json"))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flag {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishedInfo {
    pub branch: String,
    pub commit: String,
    pub files: Vec<String>,
    pub pull_request: Option<String>,
}

/// The files of a task's latest successful attempt, and what the owner decided about them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Extra {
    pub bundle: Option<PathBuf>,
    pub base_commit: Option<String>,
    pub changed: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub verify_log: Option<String>,
    pub report: Option<String>,
    /// Paths the publisher flagged; the task waits for `task.approve`.
    pub flagged: Vec<Flag>,
    pub approved_flags: bool,
    pub published: Option<PublishedInfo>,
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 100
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !id.starts_with(['.', '-'])
        && !id.contains("..")
}

fn extra_path(home: &Path, id: &str) -> PathBuf {
    dir(home).join("tasks").join(format!("{id}.json"))
}

fn load_extra(home: &Path, id: &str) -> Extra {
    if !safe_id(id) {
        return Extra::default();
    }
    crate::cloud::read_json(&extra_path(home, id)).unwrap_or_default()
}

fn save_extra(home: &Path, id: &str, extra: &Extra) -> Result<()> {
    if !safe_id(id) {
        return Err(Fail::invalid("the task id is not usable"));
    }
    crate::cloud::write_json(&extra_path(home, id), extra, false)
}

// ---- seams: what tests replace ------------------------------------------------------------------------------

/// What one attempt came to.
pub struct Outcome {
    pub judgement: Judgement,
    pub bundle: Option<PathBuf>,
    pub changed: Vec<String>,
    pub out_of_scope: Vec<String>,
    pub verify_log: Option<String>,
}

impl Outcome {
    pub fn failed(class: RunClass, why: impl Into<String>) -> Self {
        Self {
            judgement: judged(class, why),
            bundle: None,
            changed: Vec::new(),
            out_of_scope: Vec::new(),
            verify_log: None,
        }
    }
}

fn judged(class: RunClass, why: impl Into<String>) -> Judgement {
    Judgement {
        class,
        report: why.into(),
        usage: Usage::default(),
        denied_tool_calls: 0,
        warnings: Vec::new(),
        retry_after_secs: None,
    }
}

/// Everything one attempt needs, decided by the hub before it runs.
pub struct RunContext {
    pub hub: Hub,
    pub request: AttemptRequest,
    pub settings: AgentsSettings,
    pub project: ProjectRecord,
    pub lane: LaneSetting,
    pub mode: Mode,
    pub base_commit: Option<String>,
    pub work_root: PathBuf,
    pub result_dir: PathBuf,
}

/// One attempt, start to finish. The real one is `run_attempt` in the sandbox; tests put a stub here.
#[async_trait]
pub trait Runner: Send + Sync {
    async fn run(&self, ctx: &RunContext, progress: &Progress) -> Outcome;
}

/// Where the publishing token comes from. The secrets store is not built yet, so the hub ships a stub that has none;
/// the token is handed to the forge and the publisher only, and never logged.
pub trait Vault: Send + Sync {
    fn publishing_token(&self, project: &str) -> Option<String>;
}

pub struct NoVault;

impl Vault for NoVault {
    fn publishing_token(&self, _: &str) -> Option<String> {
        None
    }
}

pub trait Forges: Send + Sync {
    fn forge(&self, repo: &str, token: Option<String>, scratch: PathBuf) -> Box<dyn Forge>;
}

struct GitHubForges;

impl Forges for GitHubForges {
    fn forge(&self, repo: &str, token: Option<String>, scratch: PathBuf) -> Box<dyn Forge> {
        Box::new(GitHubForge::new(repo, token, scratch))
    }
}

#[async_trait]
pub trait Publisher: Send + Sync {
    async fn publish(
        &self,
        request: &PublishRequest,
        settings: &PublishSettings,
        forge: &dyn Forge,
    ) -> std::result::Result<Published, PublishError>;
}

struct RealPublisher;

#[async_trait]
impl Publisher for RealPublisher {
    async fn publish(
        &self,
        request: &PublishRequest,
        settings: &PublishSettings,
        forge: &dyn Forge,
    ) -> std::result::Result<Published, PublishError> {
        mm_agent_publish::publish(request, settings, forge).await
    }
}

#[derive(Clone)]
pub struct Hooks {
    pub runner: Arc<dyn Runner>,
    pub vault: Arc<dyn Vault>,
    pub forges: Arc<dyn Forges>,
    pub publisher: Arc<dyn Publisher>,
}

impl Default for Hooks {
    fn default() -> Self {
        Self {
            runner: Arc::new(SandboxRunner),
            vault: Arc::new(NoVault),
            forges: Arc::new(GitHubForges),
            publisher: Arc::new(RealPublisher),
        }
    }
}

/// The hub's agent runtime: the queue (opened when first needed) and the dispatcher task (only while enabled).
#[derive(Default)]
pub struct Agents {
    queue: parking_lot::Mutex<Option<Arc<Queue>>>,
    run: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
    pub hooks: parking_lot::Mutex<Hooks>,
}

impl Agents {
    fn queue(&self, home: &Path) -> Result<Arc<Queue>> {
        let mut q = self.queue.lock();
        if let Some(q) = q.as_ref() {
            return Ok(q.clone());
        }
        std::fs::create_dir_all(dir(home)).map_err(|e| Fail::new(500, "io", format!("agents folder: {e}")))?;
        let opened = Arc::new(Queue::open(&dir(home).join("queue.db")).map_err(queue_fail)?);
        *q = Some(opened.clone());
        Ok(opened)
    }

    pub fn running(&self) -> bool {
        self.run.lock().as_ref().is_some_and(|h| !h.is_finished())
    }
}

fn queue_fail(e: QueueError) -> Fail {
    match e {
        QueueError::Refused(why) => Fail::new(409, "refused", why),
        other => Fail::new(500, "queue", other.to_string()),
    }
}

/// Start the dispatcher when the owner has the orchestrator on (the hub calls this as it starts).
pub fn start_if_enabled(hub: &Hub) {
    match settings(&hub.engine.home) {
        Ok(s) if s.enabled => {
            if let Err(e) = start(hub) {
                eprintln!("model-mistress: the agent queue did not start: {}", e.message);
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!(
            "model-mistress: the agent settings cannot be read ({}); the queue stays off",
            e.message
        ),
    }
}

fn start(hub: &Hub) -> Result<()> {
    if hub.agents.running() {
        return Ok(());
    }
    let queue = hub.agents.queue(&hub.engine.home)?;
    let hub = hub.clone();
    let handle = tokio::spawn({
        let hub = hub.clone();
        async move { dispatch_loop(hub, queue).await }
    });
    *hub.agents.run.lock() = Some(handle);
    Ok(())
}

/// Stops the dispatcher; the attempts it held end, their leases run out and the tasks are queued again on the next start.
fn stop(hub: &Hub) {
    if let Some(h) = hub.agents.run.lock().take() {
        h.abort();
    }
}

async fn dispatch_loop(hub: Hub, queue: Arc<Queue>) {
    let attempt = Arc::new(HubAttempt { hub: hub.clone() });
    let mut dispatcher = Dispatcher::new(queue, attempt, Config::default());
    loop {
        let wait = match settings(&hub.engine.home) {
            Ok(s) if s.enabled => {
                dispatcher.config = s.dispatch_config();
                if let Err(e) = dispatcher.tick().await {
                    tracing::error!(error = %e, "the agent queue could not tick");
                }
                dispatcher.config.poll
            }
            Ok(_) => return,
            Err(e) => {
                tracing::error!(error = %e.message, "the agent settings cannot be read");
                Duration::from_secs(5)
            }
        };
        tokio::time::sleep(wait).await;
    }
}

// ---- the attempt function -----------------------------------------------------------------------------------

struct HubAttempt {
    hub: Hub,
}

impl HubAttempt {
    fn home(&self) -> &Path {
        &self.hub.engine.home
    }
}

/// The lane and provider that may run `task` now: an enabled lane (the task's, or the first), the project lists it, and
/// the provider may see the data.
fn place_task(home: &Path, s: &AgentsSettings, task: &Task, lane: Option<&str>) -> Option<(LaneSetting, String)> {
    let project = policy::projects(home)
        .ok()?
        .into_iter()
        .find(|p| p.id == task.project)?;
    let want = lane.or(task.lane.as_deref());
    s.lanes
        .iter()
        .filter(|l| l.enabled && want.is_none_or(|w| w == l.id) && project.allowed_lanes.contains(&l.id))
        .find_map(|l| {
            let provider = l.provider.clone()?;
            let model = task.model.clone().or_else(|| l.model.clone())?;
            policy::check(home, &task.project, &provider, &model, task.data_class, false)
                .ok()
                .map(|()| (l.clone(), provider))
        })
}

#[async_trait]
impl Attempt for HubAttempt {
    fn place(&self, task: &Task, lane: Option<&str>) -> Option<Placement> {
        let s = settings(self.home()).ok()?;
        place_task(self.home(), &s, task, lane).map(|(l, provider)| Placement {
            lane: l.id,
            provider: Some(provider),
        })
    }

    async fn run(&self, request: AttemptRequest, progress: Progress) -> Judgement {
        let home = self.home().to_path_buf();
        let id = request.task.id.clone();
        let mut extra = load_extra(&home, &id);
        // The owner approved flagged paths of a bundle that already passed: publish it, do not run the agent again.
        if extra.approved_flags && extra.published.is_none() && extra.bundle.as_ref().is_some_and(|b| b.exists()) {
            return judged(RunClass::Ok, extra.report.clone().unwrap_or_default());
        }
        let mut ctx = match self.context(request, &home) {
            Ok(c) => c,
            Err(j) => return *j,
        };
        if ctx.base_commit.is_none() {
            if let Some(repo) = &ctx.project.repo {
                ctx.base_commit = head_of(repo).await;
            }
        }
        let hooks = self.hub.agents.hooks.lock().clone();
        // The real attempt shows no output growth to the watchdog; its own timeouts end it (see docs/agents.md).
        let beat = {
            let progress = progress.clone();
            tokio::spawn(async move {
                loop {
                    progress.output(1);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            })
        };
        let outcome = hooks.runner.run(&ctx, &progress).await;
        beat.abort();
        let ok = outcome.judgement.class == RunClass::Ok;
        extra = Extra {
            bundle: outcome.bundle.filter(|_| ok),
            base_commit: ctx.base_commit.clone(),
            changed: outcome.changed,
            out_of_scope: outcome.out_of_scope,
            verify_log: outcome.verify_log,
            report: Some(outcome.judgement.report.clone()),
            ..Extra::default()
        };
        if let Err(e) = save_extra(&home, &id, &extra) {
            return judged(
                RunClass::Usage,
                format!("the attempt's result could not be kept: {}", e.message),
            );
        }
        outcome.judgement
    }

    async fn publish(&self, request: &AttemptRequest) -> anyhow::Result<()> {
        let home = self.home().to_path_buf();
        let id = &request.task.id;
        let s = settings(&home).map_err(|e| anyhow::anyhow!(e.message))?;
        let mut extra = load_extra(&home, id);
        let Some(bundle) = extra.bundle.clone().filter(|_| s.publish.enabled) else {
            // Publishing is off, or there is no change to publish: the task ends with its bundle (task.bundle says so).
            return Ok(());
        };
        let records = project_records(&home).map_err(|e| anyhow::anyhow!(e.message))?;
        let rec = records.get(&request.task.project).cloned().unwrap_or_default();
        let remote = rec
            .remote
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the project has no remote to push to"))?;
        let base_commit = extra
            .base_commit
            .clone()
            .ok_or_else(|| anyhow::anyhow!("the attempt had no base commit"))?;
        let hooks = self.hub.agents.hooks.lock().clone();
        let token = hooks.vault.publishing_token(&request.task.project);
        let scratch = dir(&home).join("publish");
        let mut publish = s.publish.clone();
        if let Some(p) = policy::projects(&home)
            .map_err(|e| anyhow::anyhow!(e.message))?
            .into_iter()
            .find(|p| p.id == request.task.project)
        {
            publish.open_pr &= p.open_pr;
        }
        let forge_repo = rec.forge_repo.clone().unwrap_or_default();
        if publish.open_pr && forge_repo.is_empty() {
            anyhow::bail!("the project has no forge_repo for the pull request (or turn open_pr off)");
        }
        let forge = hooks.forges.forge(&forge_repo, token.clone(), scratch.clone());
        let first = request
            .task
            .brief
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(72)
            .collect::<String>();
        let report: String = extra.report.clone().unwrap_or_default().chars().take(4000).collect();
        let req = PublishRequest {
            task_id: id.clone(),
            bundle,
            base_commit,
            scope: request.task.scope.clone(),
            remote,
            base_branch: rec.base_branch.clone(),
            title: format!("agent: {first}"),
            body: format!("Task {id}\n\n{report}"),
            owner_approved_flags: extra.approved_flags,
            work_dir: scratch,
            secrets: token.iter().cloned().collect(),
        };
        let scrub = |text: String| match &token {
            Some(t) if !t.is_empty() => text.replace(t.as_str(), "[token]"),
            _ => text,
        };
        match hooks.publisher.publish(&req, &publish, forge.as_ref()).await {
            Ok(p) => {
                extra.published = Some(PublishedInfo {
                    branch: p.branch,
                    commit: p.commit,
                    files: p.files,
                    pull_request: p.pull_request.map(|pr| pr.url),
                });
                extra.flagged.clear();
                save_extra(&home, id, &extra).map_err(|e| anyhow::anyhow!(e.message))?;
                Ok(())
            }
            Err(PublishError::NeedsOwner(flagged)) => {
                extra.flagged = flagged
                    .into_iter()
                    .map(|f| Flag {
                        path: f.path,
                        reason: f.reason.to_string(),
                    })
                    .collect();
                save_extra(&home, id, &extra).map_err(|e| anyhow::anyhow!(e.message))?;
                anyhow::bail!(
                    "the owner has to approve {} flagged path(s): task.approve",
                    extra.flagged.len()
                )
            }
            Err(e) => anyhow::bail!("{}", scrub(e.to_string())),
        }
    }

    fn fallback(&self, _: &Task, _: RunClass, _: &str, _: &std::collections::BTreeSet<String>) -> Option<Fallback> {
        None
    }

    async fn sandbox_ready(&self) -> bool {
        match settings(self.home()) {
            Ok(s) => selector(&s.sandbox).pick(false, None).await.is_ok(),
            Err(_) => false,
        }
    }
}

impl HubAttempt {
    /// The pieces of one attempt, or why it cannot start (a usage error: the owner has to fix a setting).
    fn context(&self, request: AttemptRequest, home: &Path) -> std::result::Result<RunContext, Box<Judgement>> {
        let usage = |why: &str| Box::new(judged(RunClass::Usage, why));
        let s = settings(home).map_err(|e| usage(&e.message))?;
        let lane = s
            .lanes
            .iter()
            .find(|l| l.id == request.placement.lane && l.enabled)
            .cloned()
            .ok_or_else(|| usage("the lane is not enabled"))?;
        let records = project_records(home).map_err(|e| usage(&e.message))?;
        let project = records.get(&request.task.project).cloned().unwrap_or_default();
        let may_write = policy::projects(home)
            .map_err(|e| usage(&e.message))?
            .into_iter()
            .find(|p| p.id == request.task.project)
            .is_some_and(|p| p.may_write);
        let mode = if may_write { s.default_mode } else { Mode::Audit };
        let work_root = dir(home).join("work");
        let result_dir = dir(home).join("results").join(&request.task.id);
        std::fs::create_dir_all(&work_root)
            .and_then(|()| std::fs::create_dir_all(&result_dir))
            .map_err(|e| usage(&format!("the attempt's folders: {e}")))?;
        let base_commit = project.base_commit.clone();
        Ok(RunContext {
            hub: self.hub.clone(),
            request,
            settings: s,
            project,
            lane,
            mode,
            base_commit,
            work_root,
            result_dir,
        })
    }
}

// ---- the real runner ----------------------------------------------------------------------------------------

/// The selector for the owner's sandbox choice. A backend that cannot exist here is left out, never faked.
fn selector(c: &SandboxChoice) -> Selector {
    use mm_agent_run::Candidate;
    use mm_agent_sandbox::{AppContainerSandbox, LinuxSandbox, WslSandbox};
    let wanted = |name: &str| c.backend == "auto" || c.backend == name;
    let mut out = Vec::new();
    if wanted("wsl") {
        if let (Some(base), Some(root)) = (&c.wsl_base, &c.wsl_root) {
            out.push(Candidate {
                sandbox: Box::new(WslSandbox::new(base, root)),
                network: true,
            });
        }
    }
    if wanted("linux") && cfg!(target_os = "linux") {
        // The helper is the `mm-agent` program next to the hub: it calls `init_if_requested` first.
        let helper = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("mm-agent")))
            .filter(|p| p.exists());
        if let Some(helper) = helper {
            out.push(Candidate {
                sandbox: Box::new(LinuxSandbox::new(helper)),
                network: false,
            });
        }
    }
    if wanted("appcontainer") && cfg!(windows) {
        out.push(Candidate {
            sandbox: Box::new(AppContainerSandbox::new()),
            network: false,
        });
    }
    Selector::new(out)
}

struct HubTokens {
    hub: Hub,
    max_requests: u32,
    max_tokens: u64,
}

#[async_trait]
impl TokenIssuer for HubTokens {
    async fn issue(&self, r: &TokenRequest) -> std::result::Result<RunToken, String> {
        let grant = crate::broker::token::Grant {
            task_id: r.task_id.clone(),
            project: r.project.clone(),
            provider: r.provider.clone(),
            models: vec![r.model.clone()],
            max_requests: self.max_requests,
            max_tokens: self.max_tokens,
            ttl: Duration::from_secs(r.ttl_secs),
        };
        let (id, secret) = self.hub.keys.runs.mint(grant)?;
        Ok(RunToken { id, secret })
    }

    async fn revoke(&self, id: &str) {
        self.hub.keys.runs.end(id);
    }
}

struct HubTools(PathBuf);

#[async_trait]
impl ToolsSource for HubTools {
    async fn tools(&self, project: &str, provider: &str, model: &str) -> anyhow::Result<LaneTools> {
        let t = policy::lane_tools(&self.0, project, provider, model);
        Ok(LaneTools::from_broker(&json!(t)))
    }
}

struct SandboxRunner;

#[async_trait]
impl Runner for SandboxRunner {
    async fn run(&self, c: &RunContext, progress: &Progress) -> Outcome {
        let home = &c.hub.engine.home;
        let task = &c.request.task;
        let Some(provider) = c.request.placement.provider.clone() else {
            return Outcome::failed(RunClass::Usage, "no provider was chosen for the task");
        };
        let Some(model) = task.model.clone().or_else(|| c.lane.model.clone()) else {
            return Outcome::failed(
                RunClass::Rejected,
                "no model was chosen: the task and the lane name none",
            );
        };
        let Some(repo) = c.project.repo.clone() else {
            return Outcome::failed(RunClass::Usage, "the project has no repo: set it with project.set");
        };
        let Some(addr) = crate::protocols::SELF_URL.get().map(|u| u.replace("http://", "")) else {
            return Outcome::failed(RunClass::Usage, "the hub has no address yet");
        };
        let selector = selector(&c.settings.sandbox);
        let lane = SandboxedLane(ConfiguredLane(c.lane.config()));
        let tokens = HubTokens {
            hub: c.hub.clone(),
            max_requests: c.settings.token_max_requests,
            max_tokens: c.settings.token_max_tokens,
        };
        let tools = HubTools(home.clone());
        let gate = crate::broker::forward::gate(home);
        let services = Services {
            sandboxes: &selector,
            lane: &lane,
            tokens: &tokens,
            tools: &tools,
            admission: Some(gate.as_ref() as &dyn Admission),
        };
        let repo_path = PathBuf::from(&repo);
        let input = AttemptInput {
            task,
            attempt: c.request.attempt,
            mode: c.mode,
            source: &repo_path,
            base_commit: c.base_commit.as_deref(),
            work_root: &c.work_root,
            result_dir: &c.result_dir,
            model: ModelPlan {
                provider,
                model: Some(model),
                broker_addr: addr,
            },
            settings: &c.settings.run,
        };
        let r = mm_agent_run::run_attempt(&input, &services).await;
        progress.verifying();
        Outcome {
            judgement: Judgement {
                class: r.record.class,
                report: r.report,
                usage: r.record.usage,
                denied_tool_calls: r.record.denied_tool_calls,
                warnings: r.record.warnings,
                retry_after_secs: None,
            },
            bundle: r.bundle,
            changed: r.changed,
            out_of_scope: r.out_of_scope,
            verify_log: r.verify_log,
        }
    }
}

/// The repository's HEAD, or none when it is not a git checkout. Reads only.
async fn head_of(repo: &str) -> Option<String> {
    let out = tokio::process::Command::new("git")
        .args(["-C", repo, "rev-parse", "HEAD"])
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

// ---- operations ---------------------------------------------------------------------------------------------

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": id.split('.').next().unwrap_or(id), "summary": summary, "mutating": mutating,
           "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

/// `provider.policy.*` is the broker's operation under this name.
const POLICY: &[(&str, &str)] = &[
    ("provider.policy.defaults.get", "broker.defaults.get"),
    ("provider.policy.defaults.set", "broker.defaults.set"),
    ("provider.policy.usage", "broker.usage.query"),
    ("provider.policy.limits.get", "broker.limits.get"),
    ("provider.policy.limits.set", "broker.limits.set"),
    ("provider.policy.prices.get", "broker.prices.get"),
    ("provider.policy.prices.set", "broker.prices.set"),
    ("provider.policy.set", "broker.provider.set"),
];

pub fn operations() -> Vec<Value> {
    let state = json!({"type": "string", "enum": ["queued", "blocked", "leased", "running", "verifying", "publishing",
                                                  "succeeded", "failed", "cancelled", "needs_owner"]});
    let id = json!({"type": "string", "description": "the task id"});
    let list = || json!({"type": "array", "items": {"type": "string"}});
    let mut all = vec![
        op("agents.status", "Whether the orchestrator is on and its queue is running, whether the queue is paused, publishing is on, and how many tasks are in each state", false, false, json!({}), &[]),
        op("agents.settings.get", "Every orchestrator setting: the master switch (off by default), pause, slot limits, watchdog and timing, default mode, run token budgets, the attempt's switches (`run`) and the publisher's (`publish`, off by default). Sandbox and lanes have their own operations", false, false, json!({}), &[]),
        op(
            "agents.settings.set",
            "Change orchestrator settings; a setting left out stays and a name that is not a setting is refused. `enabled` starts or stops the queue. `run` and `publish` are partial objects of their own settings; `slots` too (its `lanes`, `projects` and `providers` maps are replaced whole)",
            true,
            false,
            json!({"enabled": {"type": "boolean"}, "paused": {"type": "boolean"}, "slots": {"type": "object"},
                   "watchdog_secs": {"type": ["integer", "null"], "minimum": 1}, "lease_secs": {"type": "integer", "minimum": 1},
                   "backoff_secs": {"type": "integer", "minimum": 1}, "backoff_max_secs": {"type": "integer", "minimum": 1},
                   "quota_wait_secs": {"type": "integer", "minimum": 1}, "poll_ms": {"type": "integer", "minimum": 20},
                   "default_mode": {"type": "string", "enum": ["work", "audit", "safe"]},
                   "token_max_requests": {"type": "integer", "minimum": 1}, "token_max_tokens": {"type": "integer", "minimum": 1},
                   "run": {"type": "object", "description": "scope_check, verify, bundle, audit_readonly_files, probe_cache, probe_cache_secs, memory_mib, max_processes, cpu_percent, verify_timeout_secs, max_report_bytes, max_log_bytes, shell, exclude"},
                   "publish": {"type": "object", "description": "enabled, scope_check, secret_scan, flag_check, open_pr, draft, max_bundle_bytes, max_file_bytes, max_total_bytes, max_files, max_commits, author_name, author_email"}}),
            &[],
        ),
        op("agents.sandbox.get", "The confinement backend choice and what this machine can offer. Attempts run only in a backend that proved itself; there is no unconfined fallback", false, false, json!({}), &[]),
        op(
            "agents.sandbox.set",
            "Choose the sandbox backend (`auto` offers every one this machine can have) and the WSL base image and distro folder",
            true,
            false,
            json!({"backend": {"type": "string", "enum": BACKENDS}, "wsl_base": {"type": ["string", "null"]}, "wsl_root": {"type": ["string", "null"]}}),
            &[],
        ),
        op(
            "agents.sandbox.probe",
            "Run the probes of the chosen backends (read outside, write outside and a connection elsewhere must all fail) and report each. Starts no agent and no model",
            false,
            false,
            json!({}),
            &[],
        ),
        op("agents.lane.list", "The lanes the owner offers to tasks: harness program, arguments, environment variable names, provider and model", false, false, json!({}), &[]),
        op(
            "agents.lane.set",
            "Create or change a lane. A new lane needs a `binary` and starts off. Anything left out stays. Do not put secrets in `env`: the run token reaches the harness through `token_env` only",
            true,
            false,
            json!({"id": {"type": "string"}, "enabled": {"type": "boolean"}, "binary": {"type": "string"}, "args": list(),
                   "base_url_env": {"type": ["string", "null"]}, "token_env": {"type": ["string", "null"]},
                   "env": {"type": "object", "additionalProperties": {"type": "string"}}, "brief_on_stdin": {"type": "boolean"},
                   "provider": {"type": ["string", "null"]}, "model": {"type": ["string", "null"]}}),
            &["id"],
        ),
        op("agents.lane.remove", "Remove a lane from the list (a lane can also be switched off with agents.lane.set)", true, true, json!({"id": {"type": "string"}}), &["id"]),
        op(
            "task.submit",
            "Queue a task. Refused while the orchestrator is off, for a project with no record, and when no enabled lane the project allows has a provider that may see the data. A known idempotency key returns that task. Scope defaults to the project's",
            true,
            false,
            json!({"project": {"type": "string"}, "brief": {"type": "string"}, "id": {"type": "string"}, "idempotency_key": {"type": "string"},
                   "class": {"type": "string", "enum": ["frontier", "fast", "swarm"]},
                   "role": {"type": "string", "enum": ["plan", "build", "review", "attack_review", "verify_finding", "verify_done", "research", "bulk", "read", "private", "fan_out", "long_context"]},
                   "lane": {"type": "string"}, "model": {"type": "string"},
                   "effort": {"type": "string", "enum": ["auto", "low", "medium", "high", "xhigh"]},
                   "data_class": {"type": "string", "enum": ["public", "working", "confidential", "personal"]},
                   "scope": list(), "deps": list(), "verify": list(),
                   "expect": {"type": "object"}, "max_attempts": {"type": "integer", "minimum": 1}, "timeout_secs": {"type": "integer", "minimum": 1}}),
            &["project", "brief"],
        ),
        op(
            "task.list",
            "Tasks, newest first, with state, attempts, lane, provider and the reason they are where they are",
            false,
            false,
            json!({"state": state, "project": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 1000}}),
            &[],
        ),
        op("task.get", "One task with everything the queue and the last attempt know: state, counts, report, changed paths, flagged paths, publication", false, false, json!({"id": id}), &["id"]),
        op("task.approve", "The owner's yes for the flagged paths of a task that waits in `needs_owner` (CI, hooks, agent rules, scripts). The bundle is published without running the agent again", true, false, json!({"id": id}), &["id"]),
        op("task.cancel", "Cancel a task that has not finished (a running attempt stops at the next heartbeat)", true, false, json!({"id": id}), &["id"]),
        op("task.retry", "Queue a waiting or stopped task again with all its attempts", true, false, json!({"id": id}), &["id"]),
        op("task.pause", "Pause the queue: nothing new is taken into work; running tasks finish. The same switch as `agents.settings.set paused`", true, false, json!({}), &[]),
        op("task.resume", "Resume the queue", true, false, json!({}), &[]),
        op("task.bundle", "What a task's attempt left: the bundle (present, size), changed and out-of-scope paths, flagged paths and whether the owner approved them, and the publication (branch, commit, pull request) or why there is none", false, false, json!({"id": id}), &["id"]),
        op("project.list", "Every project: its privacy record with what applies after the defaults, and its agent record (repo, remote, base branch, default scope)", false, false, json!({}), &[]),
        op("project.get", "One project, as in project.list", false, false, json!({"id": {"type": "string"}}), &["id"]),
        op(
            "project.set",
            "Create or change a project. Privacy fields are those of broker.project.set (a new project needs a data_class and lists no providers and no lanes). Agent fields: repo, remote, forge_repo, base_branch, base_commit, default scope, and allowed_lanes, may_write and open_pr. Anything left out stays; `null` for profile, internet, allow_paid, remote, forge_repo, repo or base_commit clears it",
            true,
            false,
            json!({"id": {"type": "string"},
                   "data_class": {"type": "string", "enum": ["public", "working", "confidential", "personal"]},
                   "profile": {"type": ["string", "null"], "enum": ["local_only", "trusted", "open", null]},
                   "internet": {"type": ["string", "null"], "enum": ["none", "allowlist", "read_only_fetch", "open", null]},
                   "internet_domains": list(), "allow_paid": {"type": ["boolean", "null"]}, "allowed_providers": list(),
                   "allowed_lanes": list(), "may_write": {"type": "boolean"}, "open_pr": {"type": "boolean"},
                   "repo": {"type": ["string", "null"]}, "remote": {"type": ["string", "null"]},
                   "forge_repo": {"type": ["string", "null"]}, "base_branch": {"type": "string"},
                   "base_commit": {"type": ["string", "null"]}, "scope": list()}),
            &["id"],
        ),
    ];
    let broker = crate::broker::ops::operations();
    for (name, from) in POLICY {
        if let Some(b) = broker.iter().find(|o| o["id"] == *from) {
            let mut o = b.clone();
            o["id"] = json!(name);
            o["group"] = json!("provider");
            o["summary"] = json!(format!("{} (the broker's {from})", b["summary"].as_str().unwrap_or("")));
            all.push(o);
        }
    }
    all
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Fail::invalid(format!("{k} is needed")))
}

fn field<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<Option<T>> {
    match a.get(k) {
        None => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|_| Fail::invalid(format!("{k} has a value that is not allowed"))),
    }
}

/// A field that may be set to `null` (clears it): `None` left out, `Some(None)` cleared.
fn nullable<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<Option<Option<T>>> {
    match a.get(k) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(_) => Ok(field::<T>(a, k)?.map(Some)),
    }
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value> {
    let home = hub.engine.home.clone();
    if let Some((_, broker)) = POLICY.iter().find(|(name, _)| *name == id) {
        return crate::broker::ops::call(hub, broker, a);
    }
    match id {
        "agents.status" => status(hub),
        "agents.settings.get" => Ok(json!(settings(&home)?)),
        "agents.settings.set" => settings_set(hub, a),
        "agents.sandbox.get" => {
            let s = settings(&home)?;
            Ok(json!({"sandbox": s.sandbox, "backends": &BACKENDS[1..],
                      "offered_here": selector(&s.sandbox).candidates().iter().map(|c| c.sandbox.backend()).collect::<Vec<_>>()}))
        }
        "agents.sandbox.set" => {
            let mut s = settings(&home)?;
            if let Some(v) = field::<String>(a, "backend")? {
                s.sandbox.backend = v;
            }
            if let Some(v) = nullable::<PathBuf>(a, "wsl_base")? {
                s.sandbox.wsl_base = v;
            }
            if let Some(v) = nullable::<PathBuf>(a, "wsl_root")? {
                s.sandbox.wsl_root = v;
            }
            save_settings(&home, &s)?;
            Ok(json!(s.sandbox))
        }
        "agents.sandbox.probe" => {
            let s = settings(&home)?;
            let selector = selector(&s.sandbox);
            let mut reports = Vec::new();
            for c in selector.candidates() {
                let r = c.sandbox.probe().await;
                reports.push(json!({"backend": c.sandbox.backend(), "carries_model_route": c.network, "passed": r.passed(),
                                    "read_outside_blocked": r.read_outside_blocked, "write_outside_blocked": r.write_outside_blocked,
                                    "connect_elsewhere_blocked": r.connect_elsewhere_blocked, "detail": r.detail}));
            }
            let usable = reports.iter().any(|r| r["passed"] == true);
            Ok(json!({"usable": usable, "backends": reports,
                      "note": if reports.is_empty() { "no sandbox backend is configured on this machine" } else { "" }}))
        }
        "agents.lane.list" => Ok(json!({"lanes": settings(&home)?.lanes})),
        "agents.lane.set" => lane_set(&home, a),
        "agents.lane.remove" => {
            let lane = text(a, "id")?;
            let mut s = settings(&home)?;
            let before = s.lanes.len();
            s.lanes.retain(|l| l.id != lane);
            if s.lanes.len() == before {
                return Err(Fail::not_found(format!("no lane {lane:?}")));
            }
            save_settings(&home, &s)?;
            Ok(json!({"removed": lane}))
        }
        "task.submit" => task_submit(hub, a),
        "task.list" => task_list(hub, a),
        "task.get" => {
            let (entry, extra) = entry_of(hub, text(a, "id")?)?;
            Ok(json!({"task": entry, "result": extra}))
        }
        "task.approve" => {
            let (entry, mut extra) = entry_of(hub, text(a, "id")?)?;
            if entry.state != TaskState::NeedsOwner || extra.flagged.is_empty() {
                return Err(Fail::new(
                    409,
                    "nothing_to_approve",
                    "the task is not waiting for approval of flagged paths",
                ));
            }
            if !settings(&home)?.enabled {
                return Err(off());
            }
            extra.approved_flags = true;
            save_extra(&home, &entry.task.id, &extra)?;
            hub.agents.queue(&home)?.requeue(&entry.task.id).map_err(queue_fail)?;
            Ok(json!({"id": entry.task.id, "approved": extra.flagged}))
        }
        "task.cancel" => {
            let tid = text(a, "id")?;
            entry_of(hub, tid)?;
            hub.agents.queue(&home)?.cancel(tid).map_err(queue_fail)?;
            Ok(json!({"id": tid, "state": "cancelled"}))
        }
        "task.retry" => {
            let (entry, _) = entry_of(hub, text(a, "id")?)?;
            if !settings(&home)?.enabled {
                return Err(off());
            }
            hub.agents.queue(&home)?.requeue(&entry.task.id).map_err(queue_fail)?;
            Ok(json!({"id": entry.task.id, "state": "queued"}))
        }
        "task.pause" | "task.resume" => {
            let mut s = settings(&home)?;
            s.paused = id == "task.pause";
            save_settings(&home, &s)?;
            Ok(json!({"paused": s.paused}))
        }
        "task.bundle" => {
            let (entry, extra) = entry_of(hub, text(a, "id")?)?;
            Ok(bundle_status(&home, &entry, &extra))
        }
        "project.list" => {
            let records = project_records(&home)?;
            let all = policy::projects(&home)?;
            Ok(json!({"projects": all.iter().map(|p| describe(&home, p, records.get(&p.id))).collect::<Vec<_>>()}))
        }
        "project.get" => {
            let pid = text(a, "id")?;
            let p = policy::projects(&home)?
                .into_iter()
                .find(|p| p.id == pid)
                .ok_or_else(|| Fail::not_found(format!("no project {pid:?}")))?;
            Ok(describe(&home, &p, project_records(&home)?.get(pid)))
        }
        "project.set" => project_set(hub, a),
        _ => Err(Fail::not_found(format!("no operation {id}"))),
    }
}

fn off() -> Fail {
    Fail::new(
        409,
        "orchestrator_off",
        "the orchestrator is off: switch it on with agents.settings.set enabled",
    )
}

fn entry_of(hub: &Hub, id: &str) -> Result<(Entry, Extra)> {
    let entry = hub
        .agents
        .queue(&hub.engine.home)?
        .get(id)
        .map_err(queue_fail)?
        .ok_or_else(|| Fail::not_found(format!("no task {id:?}")))?;
    let extra = load_extra(&hub.engine.home, id);
    Ok((entry, extra))
}

fn status(hub: &Hub) -> Result<Value> {
    let home = &hub.engine.home;
    let s = settings(home)?;
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    if dir(home).join("queue.db").exists() {
        for e in hub.agents.queue(home)?.list().map_err(queue_fail)? {
            *counts.entry(format!("{:?}", e.state).to_lowercase()).or_default() += 1;
        }
    }
    Ok(
        json!({"enabled": s.enabled, "running": hub.agents.running(), "paused": s.paused,
              "publishing": s.publish.enabled, "sandbox": s.sandbox.backend,
              "lanes_enabled": s.lanes.iter().filter(|l| l.enabled).count(), "tasks": counts}),
    )
}

fn settings_set(hub: &Hub, a: &Value) -> Result<Value> {
    let home = &hub.engine.home;
    let old = settings(home)?;
    let patch = a
        .as_object()
        .ok_or_else(|| Fail::invalid("the body must be an object"))?;
    for k in ["sandbox", "lanes"] {
        if patch.contains_key(k) {
            return Err(Fail::invalid(format!(
                "{k} has its own operations (agents.sandbox.*, agents.lane.*)"
            )));
        }
    }
    // nested sections are partial: lay them over the current ones first
    let mut top = a.clone();
    for k in ["run", "publish", "slots"] {
        if let Some(p) = a.get(k) {
            let merged = match k {
                "run" => json!(merge_checked(&old.run, p, "run")?),
                "publish" => json!(merge_checked(&old.publish, p, "publish")?),
                _ => json!(merge_checked(&old.slots, p, "slots")?),
            };
            top[k] = merged;
        }
    }
    let new: AgentsSettings = merge_checked(&old, &top, "settings")?;
    save_settings(home, &new)?;
    if new.enabled {
        start(hub)?;
    } else {
        stop(hub);
    }
    Ok(json!(new))
}

fn lane_set(home: &Path, a: &Value) -> Result<Value> {
    let lane = text(a, "id")?.to_string();
    if !safe_id(&lane) {
        return Err(Fail::invalid(
            "a lane id is letters, digits, dots, dashes and underscores",
        ));
    }
    let mut s = settings(home)?;
    let mut l = match s.lanes.iter().find(|l| l.id == lane) {
        Some(l) => l.clone(),
        None => LaneSetting {
            id: lane.clone(),
            enabled: false,
            binary: field::<String>(a, "binary")?
                .filter(|b| !b.trim().is_empty())
                .ok_or_else(|| Fail::invalid("a new lane needs a binary"))?,
            args: Vec::new(),
            base_url_env: None,
            token_env: None,
            env: BTreeMap::new(),
            brief_on_stdin: true,
            provider: None,
            model: None,
        },
    };
    if let Some(v) = field(a, "enabled")? {
        l.enabled = v;
    }
    if let Some(v) = field::<String>(a, "binary")? {
        if v.trim().is_empty() {
            return Err(Fail::invalid("binary must not be empty"));
        }
        l.binary = v;
    }
    if let Some(v) = field(a, "args")? {
        l.args = v;
    }
    if let Some(v) = nullable(a, "base_url_env")? {
        l.base_url_env = v;
    }
    if let Some(v) = nullable(a, "token_env")? {
        l.token_env = v;
    }
    if let Some(v) = field(a, "env")? {
        l.env = v;
    }
    if let Some(v) = field(a, "brief_on_stdin")? {
        l.brief_on_stdin = v;
    }
    if let Some(v) = nullable(a, "provider")? {
        l.provider = v;
    }
    if let Some(v) = nullable(a, "model")? {
        l.model = v;
    }
    match s.lanes.iter_mut().find(|x| x.id == lane) {
        Some(x) => *x = l.clone(),
        None => s.lanes.push(l.clone()),
    }
    save_settings(home, &s)?;
    Ok(json!(l))
}

fn task_submit(hub: &Hub, a: &Value) -> Result<Value> {
    let home = &hub.engine.home;
    let s = settings(home)?;
    if !s.enabled {
        return Err(off());
    }
    let pid = text(a, "project")?;
    text(a, "brief")?;
    let project = policy::projects(home)?
        .into_iter()
        .find(|p| p.id == pid)
        .ok_or_else(|| Fail::not_found(format!("no project {pid:?}: create it with project.set")))?;
    let records = project_records(home)?;
    let mut t = a.clone();
    let new_id = || uuid::Uuid::new_v4().to_string();
    if t.get("id").is_none() {
        t["id"] = json!(new_id());
    }
    let tid = t["id"].as_str().unwrap_or_default().to_string();
    if !safe_id(&tid) {
        return Err(Fail::invalid("id is letters, digits, dots, dashes and underscores"));
    }
    if t.get("idempotency_key").is_none() {
        t["idempotency_key"] = json!(tid);
    }
    if t.get("data_class").is_none() {
        t["data_class"] = json!(project.data_class);
    }
    let rec = records.get(pid);
    if t.get("scope").is_none() {
        t["scope"] = json!(rec.map(|r| r.scope.clone()).unwrap_or_default());
    }
    let task: Task = serde_json::from_value(t).map_err(|e| Fail::invalid(format!("the task: {e}")))?;
    let class: DataClass = task.data_class;
    if place_task(home, &s, &task, None).is_none() {
        return Err(Fail::new(
            409,
            "no_lane",
            format!(
                "no enabled lane that project {pid:?} allows has a provider that may see {class:?} data: check agents.lane.list, project.set and provider.policy.*"
            ),
        ));
    }
    let queue = hub.agents.queue(home)?;
    let id = queue.submit(task).map_err(queue_fail)?;
    Ok(json!({"id": id, "state": queue.get(&id).map_err(queue_fail)?.map(|e| e.state)}))
}

fn task_list(hub: &Hub, a: &Value) -> Result<Value> {
    let state = field::<TaskState>(a, "state")?;
    let project = field::<String>(a, "project")?;
    let limit = field::<usize>(a, "limit")?.unwrap_or(100).clamp(1, 1000);
    let mut all = hub.agents.queue(&hub.engine.home)?.list().map_err(queue_fail)?;
    all.reverse();
    let tasks: Vec<Value> = all
        .into_iter()
        .filter(|e| state.is_none_or(|s| e.state == s) && project.as_deref().is_none_or(|p| e.task.project == p))
        .take(limit)
        .map(|e| {
            json!({"id": e.task.id, "project": e.task.project, "state": e.state, "attempts": e.attempts,
                   "max_attempts": e.task.max_attempts, "lane": e.lane, "provider": e.provider, "reason": e.reason,
                   "brief": e.task.brief.chars().take(120).collect::<String>()})
        })
        .collect();
    Ok(json!({"tasks": tasks}))
}

fn bundle_status(home: &Path, entry: &Entry, extra: &Extra) -> Value {
    let size = extra
        .bundle
        .as_ref()
        .and_then(|b| std::fs::metadata(b).ok())
        .map(|m| m.len());
    let publishing = settings(home).map(|s| s.publish.enabled).unwrap_or(false);
    let why_not = match (&extra.published, &extra.bundle, publishing) {
        (Some(_), _, _) => None,
        (None, None, _) => Some("the attempt left no bundle"),
        (None, Some(_), false) => Some("publishing is off"),
        (None, Some(_), true) if !extra.flagged.is_empty() && !extra.approved_flags => {
            Some("flagged paths wait for task.approve")
        }
        (None, Some(_), true) => Some("not published yet"),
    };
    json!({"id": entry.task.id, "state": entry.state,
           "bundle": {"present": size.is_some(), "bytes": size, "path": extra.bundle},
           "changed": extra.changed, "out_of_scope": extra.out_of_scope,
           "flagged": extra.flagged, "approved": extra.approved_flags,
           "published": extra.published, "not_published_because": why_not})
}

fn describe(home: &Path, p: &policy::Project, rec: Option<&ProjectRecord>) -> Value {
    let d = policy::defaults_or_strict(home);
    json!({"id": p.id, "data_class": p.data_class,
           "profile": p.profile, "internet": p.internet, "internet_domains": p.internet_domains, "allow_paid": p.allow_paid,
           "allowed_providers": p.allowed_providers, "allowed_lanes": p.allowed_lanes,
           "may_write": p.may_write, "open_pr": p.open_pr,
           "effective": {"profile": p.profile.unwrap_or(d.profile),
                         "internet": policy::effective_internet(home, &p.id, p.data_class),
                         "allow_paid": p.allow_paid.unwrap_or(d.allow_paid)},
           "agent": rec.cloned().unwrap_or_default()})
}

fn project_set(hub: &Hub, a: &Value) -> Result<Value> {
    let home = &hub.engine.home;
    let pid = text(a, "id")?;
    // everything is parsed before anything is written
    let lanes = field::<std::collections::BTreeSet<String>>(a, "allowed_lanes")?;
    let may_write = field::<bool>(a, "may_write")?;
    let open_pr = field::<bool>(a, "open_pr")?;
    let mut records = project_records(home)?;
    let mut rec = records.get(pid).cloned().unwrap_or_default();
    if let Some(v) = nullable::<String>(a, "repo")? {
        rec.repo = v;
    }
    if let Some(v) = nullable::<String>(a, "remote")? {
        rec.remote = v;
    }
    if let Some(v) = nullable::<String>(a, "forge_repo")? {
        rec.forge_repo = v;
    }
    if let Some(v) = field::<String>(a, "base_branch")? {
        if v.trim().is_empty() {
            return Err(Fail::invalid("base_branch must not be empty"));
        }
        rec.base_branch = v;
    }
    if let Some(v) = nullable::<String>(a, "base_commit")? {
        rec.base_commit = v;
    }
    if let Some(v) = field(a, "scope")? {
        rec.scope = v;
    }
    let mut privacy = serde_json::Map::new();
    for k in [
        "id",
        "data_class",
        "profile",
        "internet",
        "internet_domains",
        "allow_paid",
        "allowed_providers",
    ] {
        if let Some(v) = a.get(k) {
            privacy.insert(k.into(), v.clone());
        }
    }
    crate::broker::ops::call(hub, "broker.project.set", &Value::Object(privacy))?;
    if lanes.is_some() || may_write.is_some() || open_pr.is_some() {
        let mut p = policy::projects(home)?
            .into_iter()
            .find(|p| p.id == pid)
            .ok_or_else(|| Fail::not_found(format!("no project {pid:?}")))?;
        if let Some(v) = lanes {
            p.allowed_lanes = v;
        }
        if let Some(v) = may_write {
            p.may_write = v;
        }
        if let Some(v) = open_pr {
            p.open_pr = v;
        }
        policy::save_project(home, p)?;
    }
    records.insert(pid.to_string(), rec);
    crate::cloud::write_json(&dir(home).join("projects.json"), &records, false)?;
    let p = policy::projects(home)?
        .into_iter()
        .find(|p| p.id == pid)
        .ok_or_else(|| Fail::not_found(format!("no project {pid:?}")))?;
    Ok(describe(home, &p, records.get(pid)))
}

// ---- tests --------------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::policy::Record;
    use crate::broker::testing::{allow, provider};
    use crate::testing::{temp_home, TestDir};
    use axum::body::Body;
    use mm_agent_publish::{FlaggedPath, ForgeError, PullRequest, PullRequestSpec};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;
    use tower::ServiceExt;

    const SECRET: &str = "ghp_canary_secret_value";

    struct Stub {
        calls: AtomicUsize,
        hang_first: bool,
        class: RunClass,
    }

    impl Stub {
        fn ok() -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                hang_first: false,
                class: RunClass::Ok,
            })
        }
    }

    #[async_trait]
    impl Runner for Stub {
        async fn run(&self, c: &RunContext, _: &Progress) -> Outcome {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.hang_first && n == 0 {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            let bundle = c.result_dir.join("task.bundle");
            std::fs::write(&bundle, b"bundle").unwrap();
            let mut o = Outcome::failed(self.class, "did the work");
            o.bundle = Some(bundle);
            o.changed = vec!["src/a.rs".into()];
            o
        }
    }

    /// A publisher that flags a path until the owner approved it.
    struct FlagPublisher {
        calls: AtomicUsize,
        seen_token: parking_lot::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl Publisher for FlagPublisher {
        async fn publish(
            &self,
            req: &PublishRequest,
            s: &PublishSettings,
            forge: &dyn Forge,
        ) -> std::result::Result<Published, PublishError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen_token.lock().extend(req.secrets.clone());
            if !s.enabled {
                return Err(PublishError::Disabled);
            }
            if !req.owner_approved_flags {
                return Err(PublishError::NeedsOwner(vec![FlaggedPath {
                    path: ".github/workflows/ci.yml".into(),
                    reason: "a CI workflow",
                }]));
            }
            let pr = forge
                .open_pull_request(&PullRequestSpec {
                    head: format!("agent/{}", req.task_id),
                    base: req.base_branch.clone(),
                    title: req.title.clone(),
                    body: req.body.clone(),
                    draft: s.draft,
                })
                .await
                .map_err(|e| PublishError::Forge(e.0))?;
            Ok(Published {
                branch: format!("agent/{}", req.task_id),
                commit: "abc1234".into(),
                files: vec!["src/a.rs".into()],
                flagged: Vec::new(),
                pull_request: Some(pr),
            })
        }
    }

    struct FakeForge(Arc<parking_lot::Mutex<Vec<String>>>);

    #[async_trait]
    impl Forge for FakeForge {
        fn name(&self) -> &str {
            "fake"
        }

        async fn open_pull_request(&self, spec: &PullRequestSpec) -> std::result::Result<PullRequest, ForgeError> {
            self.0.lock().push(spec.head.clone());
            Ok(PullRequest {
                url: format!("https://forge.example/pr/{}", spec.head),
            })
        }
    }

    struct FakeForges(Arc<parking_lot::Mutex<Vec<String>>>);

    impl Forges for FakeForges {
        fn forge(&self, _: &str, _: Option<String>, _: PathBuf) -> Box<dyn Forge> {
            Box::new(FakeForge(self.0.clone()))
        }
    }

    struct TokenVault;

    impl Vault for TokenVault {
        fn publishing_token(&self, _: &str) -> Option<String> {
            Some(SECRET.into())
        }
    }

    struct Rig {
        home: TestDir,
        hub: Hub,
        prs: Arc<parking_lot::Mutex<Vec<String>>>,
        publisher: Arc<FlagPublisher>,
    }

    fn rig(stub: Arc<Stub>) -> Rig {
        let home = temp_home();
        let hub = crate::testing::hub(&home, &[]);
        let prs = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let publisher = Arc::new(FlagPublisher {
            calls: AtomicUsize::new(0),
            seen_token: Default::default(),
        });
        *hub.agents.hooks.lock() = Hooks {
            runner: stub,
            vault: Arc::new(TokenVault),
            forges: Arc::new(FakeForges(prs.clone())),
            publisher: publisher.clone(),
        };
        Rig {
            home,
            hub,
            prs,
            publisher,
        }
    }

    impl Rig {
        async fn call(&self, id: &str, a: Value) -> Result<Value> {
            call(&self.hub, id, &a).await
        }

        /// A project that one provider may see and one lane may serve; orchestrator on with a quick poll.
        async fn ready(&self, publish: bool) {
            provider(&self.home, "p1", "http://127.0.0.1:1", Record::default());
            self.call("project.set", json!({"id": "repo", "data_class": "working", "allowed_lanes": ["stub"], "may_write": true,
                                            "remote": "/remote.git", "forge_repo": "o/r", "base_commit": "abc1234", "repo": "/src",
                                            "scope": ["src/"]}))
                .await
                .unwrap();
            allow(&self.home, "repo", "p1", DataClass::Working);
            self.call(
                "agents.lane.set",
                json!({"id": "stub", "binary": "stub", "enabled": true, "provider": "p1", "model": "m"}),
            )
            .await
            .unwrap();
            let mut set = json!({"enabled": true, "poll_ms": 20, "lease_secs": 1});
            if publish {
                set["publish"] = json!({"enabled": true});
            }
            self.call("agents.settings.set", set).await.unwrap();
        }

        async fn state(&self, id: &str) -> String {
            let t = self.call("task.get", json!({"id": id})).await.unwrap();
            t["task"]["state"].as_str().unwrap().to_string()
        }

        async fn wait(&self, id: &str, want: &str) {
            let end = Instant::now() + Duration::from_secs(20);
            while Instant::now() < end {
                if self.state(id).await == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            panic!("task {id} is {} and not {want}", self.state(id).await);
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            stop(&self.hub);
        }
    }

    #[tokio::test]
    async fn the_orchestrator_is_off_by_default_and_refuses_tasks() {
        let r = rig(Stub::ok());
        let s = r.call("agents.settings.get", json!({})).await.unwrap();
        assert_eq!(s["enabled"], false);
        assert_eq!(s["publish"]["enabled"], false, "publishing is off by default");
        let st = r.call("agents.status", json!({})).await.unwrap();
        assert_eq!(
            (st["enabled"].clone(), st["running"].clone()),
            (json!(false), json!(false))
        );
        let e = r
            .call("task.submit", json!({"project": "repo", "brief": "do it"}))
            .await
            .unwrap_err();
        assert_eq!(e.code, "orchestrator_off");
        assert!(!r.hub.agents.running(), "no dispatcher without the switch");
        assert!(r.call("task.retry", json!({"id": "x"})).await.is_err());
    }

    #[tokio::test]
    async fn every_listed_operation_is_dispatched_and_the_list_is_frozen() {
        let r = rig(Stub::ok());
        let ops = operations();
        let ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len(), "no id twice");
        let all: Vec<String> = crate::hub::operations()
            .iter()
            .map(|o| o["id"].as_str().unwrap().to_string())
            .collect();
        for id in &ids {
            assert!(all.iter().any(|a| a == id), "{id} is in /v1/operations");
        }
        for id in [
            "agents.status",
            "agents.settings.get",
            "agents.sandbox.get",
            "agents.lane.list",
            "task.list",
            "project.list",
        ] {
            r.call(id, json!({}))
                .await
                .unwrap_or_else(|e| panic!("{id}: {}", e.message));
        }
        // not an operation of this module: refused, not guessed
        assert_eq!(r.call("task.nothing", json!({})).await.unwrap_err().status, 404);
        assert_eq!(ids.len(), 29);
    }

    #[tokio::test]
    async fn settings_round_trip_and_a_bad_value_changes_nothing() {
        let r = rig(Stub::ok());
        let set = |v: Value| async { r.call("agents.settings.set", v).await };
        let got = set(
            json!({"slots": {"global": 7, "lanes": {"stub": 1}}, "watchdog_secs": null, "run": {"verify": false},
                             "publish": {"draft": false}, "default_mode": "audit", "paused": true}),
        )
        .await
        .unwrap();
        assert_eq!(got["slots"]["global"], 7);
        assert_eq!(got["slots"]["per_lane"], 2, "a slot left out stays");
        assert_eq!(got["watchdog_secs"], Value::Null);
        assert_eq!(
            (got["run"]["verify"].clone(), got["run"]["bundle"].clone()),
            (json!(false), json!(true))
        );
        assert_eq!(
            (got["publish"]["draft"].clone(), got["publish"]["enabled"].clone()),
            (json!(false), json!(false))
        );
        let again = r.call("agents.settings.get", json!({})).await.unwrap();
        assert_eq!(again, got);
        for bad in [
            json!({"enabld": true}),
            json!({"slots": {"global": 0}}),
            json!({"run": {"verifyy": true}}),
            json!({"publish": {"enabled": "yes"}}),
            json!({"poll_ms": 1}),
            json!({"sandbox": {"backend": "wsl"}}),
            json!({"default_mode": "everything", "paused": false}),
        ] {
            assert!(set(bad.clone()).await.is_err(), "{bad}");
            assert_eq!(
                r.call("agents.settings.get", json!({})).await.unwrap(),
                got,
                "{bad} changed something"
            );
        }
    }

    #[tokio::test]
    async fn sandbox_choice_is_validated_and_a_machine_with_no_backend_proves_nothing() {
        let r = rig(Stub::ok());
        assert!(r
            .call("agents.sandbox.set", json!({"backend": "docker"}))
            .await
            .is_err());
        let s = r
            .call(
                "agents.sandbox.set",
                json!({"backend": "wsl", "wsl_base": "/b.tar", "wsl_root": "/r"}),
            )
            .await
            .unwrap();
        assert_eq!(s["backend"], "wsl");
        assert_eq!(
            r.call("agents.sandbox.get", json!({})).await.unwrap()["sandbox"]["wsl_root"],
            "/r"
        );
        r.call("agents.sandbox.set", json!({"backend": "linux", "wsl_base": null}))
            .await
            .unwrap();
        let p = r.call("agents.sandbox.probe", json!({})).await.unwrap();
        if !cfg!(target_os = "linux") {
            assert_eq!(p["usable"], false, "no unconfined fallback: {p}");
        }
    }

    #[tokio::test]
    async fn lanes_are_listed_changed_and_removed() {
        let r = rig(Stub::ok());
        assert!(
            r.call("agents.lane.set", json!({"id": "x"})).await.is_err(),
            "a new lane needs a binary"
        );
        let l = r
            .call(
                "agents.lane.set",
                json!({"id": "x", "binary": "tool", "args": ["--m", "{model}"], "token_env": "KEY"}),
            )
            .await
            .unwrap();
        assert_eq!(
            (l["enabled"].clone(), l["brief_on_stdin"].clone()),
            (json!(false), json!(true))
        );
        let l = r
            .call(
                "agents.lane.set",
                json!({"id": "x", "enabled": true, "token_env": null, "model": "m"}),
            )
            .await
            .unwrap();
        assert_eq!(
            (l["enabled"].clone(), l["token_env"].clone(), l["binary"].clone()),
            (json!(true), Value::Null, json!("tool"))
        );
        assert_eq!(
            r.call("agents.lane.list", json!({})).await.unwrap()["lanes"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(r
            .call("agents.lane.set", json!({"id": "../x", "binary": "t"}))
            .await
            .is_err());
        r.call("agents.lane.remove", json!({"id": "x"})).await.unwrap();
        assert_eq!(
            r.call("agents.lane.remove", json!({"id": "x"}))
                .await
                .unwrap_err()
                .status,
            404
        );
    }

    #[tokio::test]
    async fn projects_carry_privacy_and_agent_records_and_a_bad_field_writes_nothing() {
        let r = rig(Stub::ok());
        let e = r.call("project.set", json!({"id": "p"})).await.unwrap_err();
        assert_eq!(e.status, 400, "a new project needs a class");
        let p = r
            .call("project.set", json!({"id": "p", "data_class": "confidential", "profile": "trusted", "internet": "allowlist",
                                         "internet_domains": ["docs.rs"], "allow_paid": true, "scope": ["a/", "b/"], "repo": "/x",
                                         "base_branch": "dev", "open_pr": true}))
            .await
            .unwrap();
        assert_eq!(p["effective"]["profile"], "trusted");
        assert_eq!(p["allow_paid"], true);
        assert_eq!(p["agent"]["scope"], json!(["a/", "b/"]));
        assert_eq!(p["agent"]["base_branch"], "dev");
        assert_eq!(p["open_pr"], true);
        let bad = r
            .call(
                "project.set",
                json!({"id": "p", "scope": ["z/"], "profile": "everything"}),
            )
            .await;
        assert!(bad.is_err());
        let again = r.call("project.get", json!({"id": "p"})).await.unwrap();
        assert_eq!(again["agent"]["scope"], json!(["a/", "b/"]), "nothing half applied");
        let cleared = r
            .call("project.set", json!({"id": "p", "allow_paid": null, "repo": null}))
            .await
            .unwrap();
        assert_eq!(
            (cleared["allow_paid"].clone(), cleared["agent"]["repo"].clone()),
            (Value::Null, Value::Null)
        );
        assert_eq!(
            r.call("project.list", json!({})).await.unwrap()["projects"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(r.call("project.get", json!({"id": "q"})).await.unwrap_err().status, 404);
    }

    #[tokio::test]
    async fn provider_policy_is_the_brokers_answer_under_its_own_names() {
        let r = rig(Stub::ok());
        let direct = crate::broker::ops::call(&r.hub, "broker.defaults.get", &json!({})).unwrap();
        assert_eq!(r.call("provider.policy.defaults.get", json!({})).await.unwrap(), direct);
        r.call("provider.policy.defaults.set", json!({"allow_paid": true}))
            .await
            .unwrap();
        assert_eq!(
            crate::broker::ops::call(&r.hub, "broker.defaults.get", &json!({})).unwrap()["allow_paid"],
            true
        );
        assert!(r
            .call("provider.policy.defaults.set", json!({"profile": "all"}))
            .await
            .is_err());
        r.call("provider.policy.limits.set", json!({"per_day": 5.0}))
            .await
            .unwrap();
        assert_eq!(
            r.call("provider.policy.limits.get", json!({})).await.unwrap()["per_day"],
            5.0
        );
        r.call(
            "provider.policy.prices.set",
            json!({"key": "p/m", "price": {"input_per_mtok": 1.0, "output_per_mtok": 2.0}}),
        )
        .await
        .unwrap();
        assert!(r
            .call("provider.policy.prices.get", json!({}))
            .await
            .unwrap()
            .to_string()
            .contains("p/m"));
        r.call("provider.policy.usage", json!({})).await.unwrap();
        provider(&r.home, "p1", "http://127.0.0.1:1", Record::default());
        r.call("provider.policy.set", json!({"id": "p1", "enabled": true}))
            .await
            .unwrap();
        // the listing says where each one comes from
        let ops = operations();
        let o = ops.iter().find(|o| o["id"] == "provider.policy.limits.set").unwrap();
        assert_eq!(o["group"], "provider");
        assert!(o["summary"].as_str().unwrap().contains("broker.limits.set"));
    }

    #[tokio::test]
    async fn a_task_runs_to_success_and_publishing_off_leaves_the_bundle() {
        let stub = Stub::ok();
        let r = rig(stub.clone());
        r.ready(false).await;
        let t = r
            .call(
                "task.submit",
                json!({"project": "repo", "brief": "add a thing", "id": "t1"}),
            )
            .await
            .unwrap();
        assert_eq!(t["id"], "t1");
        // the same idempotency key is the same task
        let dup = r
            .call(
                "task.submit",
                json!({"project": "repo", "brief": "add a thing", "id": "t2", "idempotency_key": "t1"}),
            )
            .await
            .unwrap();
        assert_eq!(dup["id"], "t1");
        r.wait("t1", "succeeded").await;
        assert_eq!(stub.calls.load(Ordering::SeqCst), 1);
        let b = r.call("task.bundle", json!({"id": "t1"})).await.unwrap();
        assert_eq!(b["bundle"]["present"], true);
        assert_eq!(b["changed"], json!(["src/a.rs"]));
        assert_eq!(b["not_published_because"], "publishing is off");
        assert_eq!(
            r.publisher.calls.load(Ordering::SeqCst),
            0,
            "the publisher is not called while publishing is off"
        );
        let got = r.call("task.get", json!({"id": "t1"})).await.unwrap();
        assert_eq!(
            got["task"]["task"]["scope"],
            json!(["src/"]),
            "the project's scope is the default"
        );
        let list = r.call("task.list", json!({"state": "succeeded"})).await.unwrap();
        assert_eq!(list["tasks"].as_array().unwrap().len(), 1);
        assert_eq!(
            r.call("task.list", json!({"project": "other"})).await.unwrap()["tasks"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        let st = r.call("agents.status", json!({})).await.unwrap();
        assert_eq!(
            (st["running"].clone(), st["tasks"]["succeeded"].clone()),
            (json!(true), json!(1))
        );
    }

    #[tokio::test]
    async fn submit_refuses_unknown_projects_forbidden_lanes_and_bad_tasks() {
        let r = rig(Stub::ok());
        r.ready(false).await;
        let code = |e: Fail| (e.status, e.code);
        assert_eq!(
            code(
                r.call("task.submit", json!({"project": "nope", "brief": "x"}))
                    .await
                    .unwrap_err()
            )
            .0,
            404
        );
        assert_eq!(
            r.call("task.submit", json!({"project": "repo", "brief": "x", "lane": "other"}))
                .await
                .unwrap_err()
                .code,
            "no_lane"
        );
        assert!(r
            .call("task.submit", json!({"project": "repo", "brief": "x", "id": "../up"}))
            .await
            .is_err());
        assert!(r
            .call("task.submit", json!({"project": "repo", "brief": "x", "verfy": []}))
            .await
            .is_err());
        assert!(r
            .call("task.submit", json!({"project": "repo", "brief": ""}))
            .await
            .is_err());
        // a project that lists no lane
        r.call("project.set", json!({"id": "bare", "data_class": "public"}))
            .await
            .unwrap();
        assert_eq!(
            r.call("task.submit", json!({"project": "bare", "brief": "x"}))
                .await
                .unwrap_err()
                .code,
            "no_lane"
        );
        // the provider is switched off by the owner
        r.call("provider.policy.set", json!({"id": "p1", "enabled": false}))
            .await
            .unwrap();
        assert_eq!(
            r.call("task.submit", json!({"project": "repo", "brief": "x"}))
                .await
                .unwrap_err()
                .code,
            "no_lane"
        );
    }

    #[tokio::test]
    async fn flagged_paths_wait_for_the_owner_and_the_token_never_shows() {
        let stub = Stub::ok();
        let r = rig(stub.clone());
        r.ready(true).await;
        r.call(
            "task.submit",
            json!({"project": "repo", "brief": "touch ci", "id": "t1"}),
        )
        .await
        .unwrap();
        r.wait("t1", "needs_owner").await;
        let b = r.call("task.bundle", json!({"id": "t1"})).await.unwrap();
        assert_eq!(b["flagged"][0]["path"], ".github/workflows/ci.yml");
        assert_eq!(b["not_published_because"], "flagged paths wait for task.approve");
        assert!(r.prs.lock().is_empty());
        r.call("task.approve", json!({"id": "t1"})).await.unwrap();
        r.wait("t1", "succeeded").await;
        assert_eq!(
            stub.calls.load(Ordering::SeqCst),
            1,
            "approval publishes the same bundle, the agent does not run again"
        );
        assert_eq!(r.prs.lock().as_slice(), ["agent/t1"]);
        let b = r.call("task.bundle", json!({"id": "t1"})).await.unwrap();
        assert_eq!(b["published"]["pull_request"], "https://forge.example/pr/agent/t1");
        assert_eq!(b["approved"], true);
        // approving what is not waiting is refused
        let e = r.call("task.approve", json!({"id": "t1"})).await.unwrap_err();
        assert_eq!(e.code, "nothing_to_approve");
        assert_eq!(
            r.call("task.approve", json!({"id": "missing"}))
                .await
                .unwrap_err()
                .status,
            404
        );
        // the token reached the publisher and nothing the owner can read
        assert_eq!(r.publisher.seen_token.lock().first().map(String::as_str), Some(SECRET));
        let mut shown = String::new();
        for id in ["task.get", "task.bundle"] {
            shown += &r.call(id, json!({"id": "t1"})).await.unwrap().to_string();
        }
        shown += &r.call("task.list", json!({})).await.unwrap().to_string();
        shown += &r.call("agents.settings.get", json!({})).await.unwrap().to_string();
        assert!(!shown.contains(SECRET));
        let on_disk = std::fs::read_to_string(extra_path(&r.home, "t1")).unwrap();
        assert!(!on_disk.contains(SECRET));
    }

    #[tokio::test]
    async fn cancel_pause_and_resume() {
        let r = rig(Stub::ok());
        r.ready(false).await;
        assert_eq!(r.call("task.pause", json!({})).await.unwrap()["paused"], true);
        r.call("task.submit", json!({"project": "repo", "brief": "a", "id": "a"}))
            .await
            .unwrap();
        r.call("task.submit", json!({"project": "repo", "brief": "b", "id": "b"}))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(r.state("a").await, "queued", "a paused queue takes nothing");
        r.call("task.cancel", json!({"id": "b"})).await.unwrap();
        assert_eq!(r.state("b").await, "cancelled");
        assert_eq!(
            r.call("task.cancel", json!({"id": "b"})).await.unwrap_err().code,
            "refused"
        );
        assert_eq!(
            r.call("task.cancel", json!({"id": "zz"})).await.unwrap_err().status,
            404
        );
        assert_eq!(r.call("agents.status", json!({})).await.unwrap()["paused"], true);
        r.call("task.resume", json!({})).await.unwrap();
        r.wait("a", "succeeded").await;
        assert_eq!(r.state("b").await, "cancelled");
        r.call("task.retry", json!({"id": "b"})).await.unwrap();
        r.wait("b", "succeeded").await;
    }

    #[tokio::test]
    async fn a_task_held_by_a_dead_hub_is_queued_again_on_restart() {
        let stub = Arc::new(Stub {
            calls: AtomicUsize::new(0),
            hang_first: true,
            class: RunClass::Ok,
        });
        let r = rig(stub.clone());
        r.ready(false).await;
        r.call("task.submit", json!({"project": "repo", "brief": "slow", "id": "t1"}))
            .await
            .unwrap();
        r.wait("t1", "running").await;
        // the owner switches the orchestrator off: the attempt is dropped and its lease is no longer renewed
        let off = r.call("agents.settings.set", json!({"enabled": false})).await.unwrap();
        assert_eq!(off["enabled"], false);
        assert!(!r.hub.agents.running());
        assert_eq!(
            r.state("t1").await,
            "running",
            "the row still says running: only a new dispatcher can tell"
        );
        // a restarted hub: a fresh Agents over the same home, starting because the setting is on
        r.call("agents.settings.set", json!({"enabled": true})).await.unwrap();
        r.wait("t1", "succeeded").await;
        assert_eq!(stub.calls.load(Ordering::SeqCst), 2);
        let got = r.call("task.get", json!({"id": "t1"})).await.unwrap();
        assert_eq!(got["task"]["runs"], 2);
    }

    #[tokio::test]
    async fn turning_the_switch_off_stops_the_queue_and_start_if_enabled_follows_the_setting() {
        let r = rig(Stub::ok());
        r.ready(false).await;
        assert!(r.hub.agents.running());
        r.call("agents.settings.set", json!({"enabled": false})).await.unwrap();
        assert!(!r.hub.agents.running());
        start_if_enabled(&r.hub);
        assert!(!r.hub.agents.running(), "off stays off");
        r.call("agents.settings.set", json!({"enabled": true})).await.unwrap();
        stop(&r.hub);
        start_if_enabled(&r.hub);
        assert!(r.hub.agents.running());
    }

    async fn status_of(hub: &Hub, bearer: &str, peer: Option<std::net::SocketAddr>) -> u16 {
        let mut req = axum::http::Request::post("/v1/call/agents.settings.get")
            .header("authorization", format!("Bearer {bearer}"))
            .body(Body::from("{}"))
            .unwrap();
        if let Some(p) = peer {
            req.extensions_mut().insert(axum::extract::ConnectInfo(p));
        }
        crate::hub::router(hub.clone())
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .as_u16()
    }

    #[tokio::test]
    async fn only_the_owner_on_this_machine_may_manage_the_agents() {
        let r = rig(Stub::ok());
        let (_, peer_key) = r
            .hub
            .keys
            .create("someone", crate::hosting::Quotas::default(), vec!["*".into()], "hub")
            .unwrap();
        // the owner's token, from this machine: yes
        assert_eq!(status_of(&r.hub, r.hub.token.as_str(), None).await, 200);
        // a peer key reaches the model routes only
        assert_eq!(status_of(&r.hub, &peer_key, None).await, 403);
        // the owner's token from another machine is refused, as for the key operations
        let far: std::net::SocketAddr = "192.0.2.7:5000".parse().unwrap();
        assert_eq!(status_of(&r.hub, r.hub.token.as_str(), Some(far)).await, 403);
        // no credentials, an unknown one
        assert_eq!(status_of(&r.hub, "mmk_nope", None).await, 401);
        // and a peer key cannot reach a task operation either
        let mut req = axum::http::Request::post("/v1/call/task.submit")
            .header("authorization", format!("Bearer {peer_key}"))
            .body(Body::from(r#"{"project":"repo","brief":"x"}"#))
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:1".parse::<std::net::SocketAddr>().unwrap(),
        ));
        assert_eq!(
            crate::hub::router(r.hub.clone()).oneshot(req).await.unwrap().status(),
            403
        );
        assert!(r.hub.agents.queue.lock().is_none(), "nothing reached the queue");
    }
    async fn call_as(hub: &Hub, bearer: &str, peer: &str, op: &str, body: &str) -> (u16, Value) {
        let mut req = axum::http::Request::post(format!("/v1/call/{op}"))
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            peer.parse::<std::net::SocketAddr>().unwrap(),
        ));
        let resp = crate::hub::router(hub.clone()).oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn a_key_the_owner_lets_manage_runs_the_agent_operations_over_private_links_only() {
        let r = rig(Stub::ok());
        let mk = |name: &str| {
            r.hub
                .keys
                .create(name, crate::hosting::Quotas::default(), vec!["*".into()], "hub")
                .unwrap()
                .1
        };
        let (plain, managing) = (mk("plain"), mk("phone"));
        r.hub.keys.set_manage("phone", true, "hub").unwrap();
        let (local, tailnet, far) = ("127.0.0.1:9", "100.64.1.2:9", "192.0.2.7:9");
        // without key.manage: refused, from anywhere
        for from in [local, tailnet, far] {
            let (s, _) = call_as(&r.hub, &plain, from, "agents.settings.get", "{}").await;
            assert_eq!(s, 403, "{from}");
        }
        // with it: this machine and Tailscale, not another network over plain HTTP
        for from in [local, tailnet] {
            let (s, v) = call_as(&r.hub, &managing, from, "agents.settings.get", "{}").await;
            assert_eq!(s, 200, "{from}");
            assert_eq!(v["result"]["enabled"], false);
        }
        let (s, v) = call_as(&r.hub, &managing, far, "agents.settings.get", "{}").await;
        assert_eq!((s, v["error"]["code"].as_str()), (403, Some("private_link_needed")));
        // it can change a setting and read the tasks, but not name a program or a path
        let (s, v) = call_as(&r.hub, &managing, tailnet, "agents.settings.set", r#"{"paused":true}"#).await;
        assert_eq!((s, &v["result"]["paused"]), (200, &json!(true)));
        let (s, _) = call_as(&r.hub, &managing, tailnet, "task.list", "{}").await;
        assert_eq!(s, 200);
        let (s, v) = call_as(
            &r.hub,
            &managing,
            tailnet,
            "agents.lane.set",
            r#"{"id":"x","binary":"/bin/sh"}"#,
        )
        .await;
        assert_eq!((s, v["error"]["code"].as_str()), (403, Some("not_allowed_remotely")));
        let (s, _) = call_as(&r.hub, &managing, tailnet, "project.set", r#"{"id":"p","repo":"/x"}"#).await;
        assert_eq!(s, 403);
        let (s, _) = call_as(&r.hub, &managing, tailnet, "key.list", "{}").await;
        assert_eq!(s, 403, "keys stay the owner's");
        // the routes outside /v1/call stay closed to it
        let mut req = axum::http::Request::post("/v1/call/agents.status")
            .header("authorization", format!("Bearer {plain}"))
            .body(Body::from("{}"))
            .unwrap();
        req.extensions_mut().insert(axum::extract::ConnectInfo(
            "127.0.0.1:1".parse::<std::net::SocketAddr>().unwrap(),
        ));
        assert_eq!(
            crate::hub::router(r.hub.clone()).oneshot(req).await.unwrap().status(),
            403
        );
    }
}
