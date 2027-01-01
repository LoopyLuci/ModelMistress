//! Agent workflow engine.
//!
//! The model is one component. The harness (files, permissions, budgets, the Do-Not list) is outside
//! it. The loop turns a failed step into a checkpointed retry with an explicit end. The graph says
//! what depends on what, including branches, fan-out, subgraphs, and handoffs. A crash resumes from
//! the last checkpoint and does not run a finished idempotent step again.

mod builder;
mod executor;
mod expr;
mod harness;
mod scheduler;
mod store;
mod templates;
mod types;

pub mod api;

#[cfg(test)]
mod tests;

pub use builder::{iterations, iterations_until, WorkflowBuilder};
pub use executor::{
    hub_providers, AgentProvider, AgentRequest, DriveOpts, LlmProvider, LlmRequest, LlmResponse, MockProviders,
    ProviderSet, ToolProvider, ToolRequest,
};
pub use store::{Approval, AuditRow, Checkpoint, RunEvent, RunSummary, Schedule, StoredRun, WorkflowSummary};
pub use templates::{by_name, catalog, TemplateInfo};
pub use types::{
    validate, BudgetLimits, EdgeCondition, EdgeRole, HarnessSpec, LoopSpec, Node, NodeKind, SafetyPolicy, StateReducer,
    ValidationIssue, WorkflowGraph, WorkflowState,
};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Map, Value};
use tokio::task::JoinHandle;

use store::Store;

/// Why a workflow call failed. A run that finishes as `failed` is still `Ok(StoredRun)` from
/// [`WorkflowService::drive`]: this error is for a call that could not be carried out, or for a
/// policy, budget, or cancellation the caller asked to see directly.
#[derive(Debug, thiserror::Error)]
pub enum WorkflowError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Budget(String),
    #[error("{0}")]
    Policy(String),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
    #[error("sqlite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("yaml: {0}")]
    Yaml(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl WorkflowError {
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound(message.into())
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

/// Unix milliseconds. Checkpoints, audits, and schedules share this clock.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[derive(Default)]
pub(super) struct RunFlag {
    pub pause: bool,
    pub cancel: bool,
}

pub(super) struct Inner {
    pub home: PathBuf,
    pub db: Store,
    pub providers: ProviderSet,
    pub events: tokio::sync::broadcast::Sender<RunEvent>,
    pub tasks: Mutex<HashMap<String, JoinHandle<()>>>,
    pub driving: Arc<Mutex<HashSet<String>>>,
    pub flags: Mutex<HashMap<String, RunFlag>>,
    pub stop: AtomicBool,
}

/// One engine for a home folder. Cloning is cheap; every clone shares the store and the run tasks.
#[derive(Clone)]
pub struct WorkflowService {
    pub(super) inner: Arc<Inner>,
}

impl WorkflowService {
    /// Open the store under `home` and call the hub for model steps.
    pub fn open(home: &Path) -> Arc<Self> {
        Self::open_with(home, hub_providers(home)).expect("workflow store")
    }

    pub fn open_with(home: &Path, providers: ProviderSet) -> Result<Arc<Self>, WorkflowError> {
        let db = Store::open(&home.join("workflows").join("workflows.db"))?;
        let (events, _) = tokio::sync::broadcast::channel(1024);
        Ok(Arc::new(Self {
            inner: Arc::new(Inner {
                home: home.to_path_buf(),
                db,
                providers,
                events,
                tasks: Mutex::new(HashMap::new()),
                driving: Arc::new(Mutex::new(HashSet::new())),
                flags: Mutex::new(HashMap::new()),
                stop: AtomicBool::new(false),
            }),
        }))
    }

    pub fn upsert_workflow(&self, graph: &WorkflowGraph) -> Result<(), WorkflowError> {
        let issues = validate(graph);
        if !issues.is_empty() {
            return Err(WorkflowError::Invalid(issue_text(&issues)));
        }
        self.inner.db.upsert_workflow(graph)
    }

    pub fn get_workflow(&self, id: &str) -> Result<Option<WorkflowGraph>, WorkflowError> {
        self.inner.db.get_workflow(id)
    }

    pub fn list_workflows(&self) -> Result<Vec<WorkflowSummary>, WorkflowError> {
        self.inner.db.list_workflows()
    }

    pub fn delete_workflow(&self, id: &str) -> Result<bool, WorkflowError> {
        self.inner.db.delete_workflow(id)
    }

    /// Snapshot `graph` onto a new run, seed state from channels, then let input keys overwrite.
    pub fn create_run(&self, graph: &WorkflowGraph, input: Value) -> Result<StoredRun, WorkflowError> {
        let issues = validate(graph);
        if !issues.is_empty() {
            return Err(WorkflowError::Invalid(issue_text(&issues)));
        }
        self.inner.db.upsert_workflow(graph)?;
        let mut values = Map::new();
        for channel in &graph.channels {
            values.insert(channel.key.clone(), channel.initial.clone());
        }
        if let Some(obj) = input.as_object() {
            for (key, value) in obj {
                values.insert(key.clone(), value.clone());
            }
        }
        let state = WorkflowState { values };
        let now = now_ms();
        let run = StoredRun {
            id: uuid::Uuid::new_v4().to_string(),
            workflow_id: graph.id.clone(),
            status: "pending".into(),
            state: state.clone(),
            current_node: String::new(),
            error: String::new(),
            created_ms: now,
            updated_ms: now,
            parent_run_id: String::new(),
            parent_checkpoint_id: String::new(),
            tokens: 0,
            cost_micros: 0,
            steps: 0,
            tool_calls: 0,
            active_ms: 0,
            definition: graph.clone(),
            input: input.clone(),
        };
        self.inner.db.insert_run(&run)?;
        let _ = harness::write_plan(&self.inner.home, &run.id, graph, &state, &input);
        Ok(run)
    }

    pub async fn run_graph(&self, graph: WorkflowGraph, input: Value) -> Result<StoredRun, WorkflowError> {
        let run = self.create_run(&graph, input)?;
        self.drive(&run.id, DriveOpts::default()).await
    }

    pub fn start_spawned(&self, run_id: &str) {
        let svc = self.clone();
        let id = run_id.to_string();
        let handle = tokio::spawn(async move {
            let _ = svc.drive(&id, DriveOpts::default()).await;
        });
        self.inner.tasks.lock().insert(run_id.to_string(), handle);
    }

    pub fn get_run(&self, id: &str) -> Result<Option<StoredRun>, WorkflowError> {
        self.inner.db.get_run(id)
    }

    pub fn list_runs(&self, limit: i64) -> Result<Vec<RunSummary>, WorkflowError> {
        self.inner.db.list_runs(limit)
    }

    pub fn request_pause(&self, id: &str) -> Result<StoredRun, WorkflowError> {
        let run = self.require_run(id)?;
        if terminal(&run.status) {
            return Ok(run);
        }
        self.inner.flags.lock().entry(id.to_string()).or_default().pause = true;
        Ok(run)
    }

    pub fn request_cancel(&self, id: &str) -> Result<StoredRun, WorkflowError> {
        let mut run = self.require_run(id)?;
        if terminal(&run.status) {
            return Ok(run);
        }
        self.inner.flags.lock().entry(id.to_string()).or_default().cancel = true;
        let driving = self.inner.driving.lock().contains(id);
        if !driving {
            run.status = "cancelled".into();
            run.error = "cancelled".into();
            run.updated_ms = now_ms();
            self.inner.db.update_run(&run)?;
        }
        Ok(run)
    }

    pub async fn resume(&self, id: &str) -> Result<StoredRun, WorkflowError> {
        if let Some(flag) = self.inner.flags.lock().get_mut(id) {
            flag.pause = false;
        }
        self.drive(id, DriveOpts::default()).await
    }

    /// Copy a checkpoint into a new run. `state_override` replaces keys on that frame.
    pub fn fork(&self, checkpoint_id: &str, state_override: Option<Value>) -> Result<StoredRun, WorkflowError> {
        let cp = self
            .inner
            .db
            .get_checkpoint(checkpoint_id)?
            .ok_or_else(|| WorkflowError::not_found(format!("no checkpoint {checkpoint_id}")))?;
        let parent = self.require_run(&cp.run_id)?;
        let mut stack = cp.stack.clone();
        if let Some(over) = state_override {
            let obj = over
                .as_object()
                .cloned()
                .ok_or_else(|| WorkflowError::invalid("state_override must be an object"))?;
            let Some(frame) = stack.last_mut() else {
                return Err(WorkflowError::failed("the checkpoint has no frame"));
            };
            for (key, value) in obj {
                frame.state.values.insert(key, value);
            }
        }
        let state = stack
            .last()
            .map(|frame| frame.state.clone())
            .unwrap_or(WorkflowState { values: Map::new() });
        let now = now_ms();
        let run = StoredRun {
            id: uuid::Uuid::new_v4().to_string(),
            workflow_id: parent.workflow_id.clone(),
            status: "pending".into(),
            state: state.clone(),
            current_node: String::new(),
            error: String::new(),
            created_ms: now,
            updated_ms: now,
            parent_run_id: parent.id.clone(),
            parent_checkpoint_id: cp.id.clone(),
            tokens: 0,
            cost_micros: 0,
            steps: 0,
            tool_calls: 0,
            active_ms: 0,
            definition: parent.definition.clone(),
            input: parent.input.clone(),
        };
        self.inner.db.insert_run(&run)?;
        self.inner.db.add_checkpoint(&run.id, &cp.node_id, &cp.phase, &stack)?;
        let _ = harness::write_plan(&self.inner.home, &run.id, &run.definition, &state, &run.input);
        Ok(run)
    }

    pub fn record_decision(&self, id: &str, approve: bool, note: &str) -> Result<Approval, WorkflowError> {
        let status = if approve { "approved" } else { "rejected" };
        self.inner
            .db
            .decide_approval(id, status, note)?
            .ok_or_else(|| WorkflowError::not_found(format!("no approval {id}")))
    }

    pub async fn decide(&self, id: &str, approve: bool, note: &str) -> Result<StoredRun, WorkflowError> {
        let approval = self.record_decision(id, approve, note)?;
        self.drive(&approval.run_id, DriveOpts::default()).await
    }

    pub fn list_approvals(&self, status: Option<&str>) -> Result<Vec<Approval>, WorkflowError> {
        self.inner.db.list_approvals(status)
    }

    pub fn list_checkpoints(&self, run_id: &str) -> Result<Vec<Checkpoint>, WorkflowError> {
        self.inner.db.list_checkpoints(run_id)
    }

    pub fn get_checkpoint(&self, id: &str) -> Result<Option<Checkpoint>, WorkflowError> {
        self.inner.db.get_checkpoint(id)
    }

    pub fn list_audit(&self, run_id: &str) -> Result<Vec<AuditRow>, WorkflowError> {
        self.inner.db.list_audit(run_id)
    }

    pub fn events_after(&self, run_id: &str, after: i64) -> Result<Vec<RunEvent>, WorkflowError> {
        self.inner.db.events_after(run_id, after)
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<RunEvent> {
        self.inner.events.subscribe()
    }

    pub fn step_rows(&self, run_id: &str) -> Result<Vec<store::StepRow>, WorkflowError> {
        self.inner.db.step_rows(run_id)
    }

    pub fn plan_markdown(&self, run_id: &str) -> Result<String, WorkflowError> {
        read_optional(&harness::plan_path(&self.inner.home, run_id))
    }

    pub fn progress_markdown(&self, run_id: &str) -> Result<String, WorkflowError> {
        read_optional(&harness::progress_path(&self.inner.home, run_id))
    }

    pub fn list_schedules(&self) -> Result<Vec<Schedule>, WorkflowError> {
        self.inner.db.list_schedules()
    }

    pub fn upsert_schedule(&self, schedule: &Schedule) -> Result<(), WorkflowError> {
        self.inner.db.upsert_schedule(schedule)
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool, WorkflowError> {
        self.inner.db.delete_schedule(id)
    }

    pub fn tick_schedules(&self) -> Result<usize, WorkflowError> {
        scheduler::tick_once(self)
    }

    pub fn runs_to_recover(&self) -> Result<Vec<String>, WorkflowError> {
        self.inner.db.runs_with_status("running")
    }

    pub async fn recover_and_wait(&self) -> Result<Vec<StoredRun>, WorkflowError> {
        let ids = self.runs_to_recover()?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(self.drive(&id, DriveOpts::default()).await?);
        }
        Ok(out)
    }

    /// Resume runs that were `running` when the process stopped, then tick schedules.
    pub fn start_background(&self) {
        let svc = self.clone();
        let handle = tokio::spawn(async move {
            if let Ok(ids) = svc.runs_to_recover() {
                for id in ids {
                    let child = svc.clone();
                    tokio::spawn(async move {
                        let _ = child.drive(&id, DriveOpts::default()).await;
                    });
                }
            }
            scheduler::schedule_loop(svc).await;
        });
        self.inner.tasks.lock().insert("background".into(), handle);
    }

    /// Stop background work. Not called from `Drop`: a task holds this service, and aborting it
    /// while the last owner drops would deadlock.
    pub fn shutdown(&self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        let tasks = std::mem::take(&mut *self.inner.tasks.lock());
        for (_, handle) in tasks {
            handle.abort();
        }
    }

    fn require_run(&self, id: &str) -> Result<StoredRun, WorkflowError> {
        self.inner
            .db
            .get_run(id)?
            .ok_or_else(|| WorkflowError::not_found(format!("no run {id}")))
    }
}

fn terminal(status: &str) -> bool {
    matches!(status, "succeeded" | "failed" | "cancelled")
}

fn issue_text(issues: &[ValidationIssue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{}: {}", issue.path, issue.message))
        .collect::<Vec<_>>()
        .join("; ")
}

fn read_optional(path: &Path) -> Result<String, WorkflowError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(err) => Err(err.into()),
    }
}
