//! The step loop. It walks a graph, checkpoints after every node, and caches a finished step so a
//! resume does not run that step again.
//!
//! Providers are traits. The hub installs [`HubProviders`] once it is serving. Tests install
//! [`MockProviders`]. Nothing in the loop knows which one it has.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Map, Value};

use super::expr::{self, EvalEnv};
use super::harness::{self, BudgetEnforcer};
use super::store::{Approval, Frame, StepRow, StoredRun};
use super::types::{EdgeCondition, EdgeRole, Node, NodeKind, WorkflowGraph, WorkflowState};
use super::{now_ms, WorkflowError, WorkflowService};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: Option<String>,
    pub system: Option<String>,
    pub prompt: String,
    pub node_id: String,
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub text: String,
    pub tokens: u64,
    pub cost_micros: u64,
}

#[derive(Debug, Clone)]
pub struct ToolRequest {
    pub tool: String,
    pub arguments: Value,
    pub run_id: String,
    pub node_id: String,
}

#[derive(Debug, Clone)]
pub struct AgentRequest {
    pub agent: String,
    pub task: String,
    pub handoff: bool,
    pub state: Value,
}

pub trait LlmProvider: Send + Sync {
    fn complete<'a>(&'a self, req: LlmRequest) -> BoxFut<'a, Result<LlmResponse, WorkflowError>>;
}

pub trait ToolProvider: Send + Sync {
    fn call<'a>(&'a self, req: ToolRequest) -> BoxFut<'a, Result<Value, WorkflowError>>;
}

pub trait AgentProvider: Send + Sync {
    fn run<'a>(&'a self, req: AgentRequest) -> BoxFut<'a, Result<Value, WorkflowError>>;
}

#[derive(Clone)]
pub struct ProviderSet {
    pub llm: Arc<dyn LlmProvider>,
    pub tools: Arc<dyn ToolProvider>,
    pub agents: Arc<dyn AgentProvider>,
}

/// Options for one drive. The halt fields leave the run `running` on purpose: that is a crash.
#[derive(Debug, Clone, Default)]
pub struct DriveOpts {
    /// Stop once this 1-based step has its result cached, before the after-checkpoint.
    pub halt_before_after_checkpoint: Option<u64>,
    /// Stop once this 1-based step has its after-checkpoint.
    pub halt_after_step: Option<u64>,
    /// Use this wall time, in milliseconds, instead of the clock. Tests set it.
    pub wall_ms: Option<u64>,
}

enum Prefer {
    Continue,
    Exit,
    ForceExit,
}

enum StepEnd {
    Continue(WorkflowState),
    Wait,
    Halt,
    Stopped(WorkflowState),
}

struct Resume {
    stack: Vec<Frame>,
    phase: String,
    consumed: bool,
}

struct Produced {
    patch: Map<String, Value>,
    tokens: u64,
    cost_micros: u64,
    tool_calls: u64,
    /// Body nodes a fan-out already counted, so the parent can charge them.
    extra_steps: u64,
}

// ---- providers ------------------------------------------------------------------------------------------------

/// The fan-out node's own settings, grouped so the executor call stays small.
#[derive(Clone, Copy)]
struct FanOutSpec<'a> {
    items_key: &'a str,
    item_key: &'a str,
    body: &'a [String],
    output_key: &'a str,
}

type LlmFn = Arc<dyn Fn(&LlmRequest) -> Result<LlmResponse, WorkflowError> + Send + Sync>;
type ToolFn = Arc<dyn Fn(&ToolRequest) -> Result<Value, WorkflowError> + Send + Sync>;
type AgentFn = Arc<dyn Fn(&AgentRequest) -> Result<Value, WorkflowError> + Send + Sync>;

struct MockInner {
    llm: LlmFn,
    tool: ToolFn,
    agent: AgentFn,
    llm_log: Mutex<Vec<String>>,
    tool_log: Mutex<Vec<String>>,
    agent_log: Mutex<Vec<String>>,
}

/// Scripted providers for tests and for the built-in templates' default behaviour.
#[derive(Clone)]
pub struct MockProviders {
    inner: Arc<MockInner>,
}

impl MockProviders {
    pub fn new(
        llm: impl Fn(&LlmRequest) -> Result<LlmResponse, WorkflowError> + Send + Sync + 'static,
        tool: impl Fn(&ToolRequest) -> Result<Value, WorkflowError> + Send + Sync + 'static,
        agent: impl Fn(&AgentRequest) -> Result<Value, WorkflowError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(MockInner {
                llm: Arc::new(llm),
                tool: Arc::new(tool),
                agent: Arc::new(agent),
                llm_log: Mutex::new(Vec::new()),
                tool_log: Mutex::new(Vec::new()),
                agent_log: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn provider_set(&self) -> ProviderSet {
        let inner = self.inner.clone();
        ProviderSet {
            llm: inner.clone(),
            tools: inner.clone(),
            agents: inner,
        }
    }

    pub fn tool_log(&self) -> Vec<String> {
        self.inner.tool_log.lock().clone()
    }

    pub fn llm_log(&self) -> Vec<String> {
        self.inner.llm_log.lock().clone()
    }

    pub fn agent_log(&self) -> Vec<String> {
        self.inner.agent_log.lock().clone()
    }
}

impl Default for MockProviders {
    fn default() -> Self {
        Self::new(default_llm, default_tool, default_agent)
    }
}

pub(crate) fn default_llm(req: &LlmRequest) -> Result<LlmResponse, WorkflowError> {
    let p = req.prompt.as_str();
    let low = p.to_lowercase();
    let text = if p.contains("CLASSIFY") {
        if low.contains("invoice") || low.contains("billing") || low.contains("refund") {
            "billing".to_string()
        } else if low.contains("error") || low.contains("crash") || low.contains("bug") {
            "technical".to_string()
        } else {
            "general".to_string()
        }
    } else if p.contains("EVALUATE") {
        if p.contains("GOOD DRAFT") {
            "PASS the draft meets the bar".to_string()
        } else {
            "FAIL too short. Add detail.".to_string()
        }
    } else if p.contains("DRAFT") {
        if p.contains("too short") {
            "GOOD DRAFT polished and detailed enough for the bar.".to_string()
        } else {
            "short".to_string()
        }
    } else if p.contains("ORCHESTRATE") {
        "[\"read the brief\", \"draft the notes\", \"check the facts\"]".to_string()
    } else if let Some(rest) = p.split("WORKER").nth(1) {
        format!("done:{}", rest.trim())
    } else if p.contains("SYNTHESIZE") {
        "combined result".to_string()
    } else if p.contains("OUTLINE") {
        "1. intro 2. body 3. close".to_string()
    } else if p.contains("EXPAND") {
        "expanded outline into a full draft".to_string()
    } else if p.contains("POLISH") {
        "polished final".to_string()
    } else if p.contains("PLAN") {
        "1. gather\n2. act\n3. verify".to_string()
    } else if let Some(rest) = p.split("SUMMARIZE").nth(1) {
        format!("summary:{}", rest.trim())
    } else if p.contains("TECHNICAL") {
        "technical answer".to_string()
    } else if p.contains("BILLING") {
        "billing answer".to_string()
    } else if p.contains("GENERAL") {
        "general answer".to_string()
    } else {
        "ok".to_string()
    };
    Ok(LlmResponse {
        text,
        tokens: 8,
        cost_micros: 1,
    })
}

pub(crate) fn default_tool(req: &ToolRequest) -> Result<Value, WorkflowError> {
    Ok(json!({"tool": req.tool, "ok": true, "arguments": req.arguments}))
}

pub(crate) fn default_agent(req: &AgentRequest) -> Result<Value, WorkflowError> {
    Ok(json!({"agent": req.agent, "handoff": req.handoff, "ok": true, "task": req.task}))
}

impl LlmProvider for MockInner {
    fn complete<'a>(&'a self, req: LlmRequest) -> BoxFut<'a, Result<LlmResponse, WorkflowError>> {
        Box::pin(async move {
            self.llm_log.lock().push(req.node_id.clone());
            (self.llm)(&req)
        })
    }
}

impl ToolProvider for MockInner {
    fn call<'a>(&'a self, req: ToolRequest) -> BoxFut<'a, Result<Value, WorkflowError>> {
        Box::pin(async move {
            self.tool_log.lock().push(req.tool.clone());
            if let Some(ms) = req.arguments.get("_sleep_ms").and_then(Value::as_u64) {
                if ms > 0 {
                    tokio::time::sleep(Duration::from_millis(ms)).await;
                }
            }
            (self.tool)(&req)
        })
    }
}

impl AgentProvider for MockInner {
    fn run<'a>(&'a self, req: AgentRequest) -> BoxFut<'a, Result<Value, WorkflowError>> {
        Box::pin(async move {
            self.agent_log.lock().push(req.agent.clone());
            (self.agent)(&req)
        })
    }
}

/// Providers that call back into a running hub for model steps, and only expose safe local tools.
pub struct HubProviders {
    home: std::path::PathBuf,
}

pub fn hub_providers(home: &std::path::Path) -> ProviderSet {
    let hub = Arc::new(HubProviders {
        home: home.to_path_buf(),
    });
    ProviderSet {
        llm: hub.clone(),
        tools: hub.clone(),
        agents: hub,
    }
}

impl LlmProvider for HubProviders {
    fn complete<'a>(&'a self, req: LlmRequest) -> BoxFut<'a, Result<LlmResponse, WorkflowError>> {
        Box::pin(async move { hub_complete(&self.home, req).await })
    }
}

impl ToolProvider for HubProviders {
    fn call<'a>(&'a self, req: ToolRequest) -> BoxFut<'a, Result<Value, WorkflowError>> {
        Box::pin(async move {
            match req.tool.as_str() {
                "echo" => Ok(req.arguments),
                "clock" => Ok(json!({"now_ms": now_ms()})),
                "upper" => Ok(
                    json!({"text": expr::stringify(&req.arguments.get("text").cloned().unwrap_or(Value::Null)).to_uppercase()}),
                ),
                other => Err(WorkflowError::failed(format!(
                    "the hub workflow tools are echo, clock, and upper; `{other}` is not one of them"
                ))),
            }
        })
    }
}

impl AgentProvider for HubProviders {
    fn run<'a>(&'a self, req: AgentRequest) -> BoxFut<'a, Result<Value, WorkflowError>> {
        Box::pin(async move {
            Ok(json!({
                "agent": req.agent,
                "handoff": req.handoff,
                "status": "recorded",
                "task": req.task,
            }))
        })
    }
}

async fn hub_complete(home: &std::path::Path, req: LlmRequest) -> Result<LlmResponse, WorkflowError> {
    let control = std::fs::read_to_string(home.join("control.json"))
        .map_err(|_| WorkflowError::failed("the hub is not serving, so this workflow has no model to call"))?;
    let doc: Value = serde_json::from_str(&control)?;
    let url = doc["url"].as_str().unwrap_or("").trim_end_matches('/').to_string();
    let token = doc["token"].as_str().unwrap_or("").to_string();
    if url.is_empty() || token.is_empty() {
        return Err(WorkflowError::failed("the hub control file has no address"));
    }
    let model = req.model.clone().unwrap_or_else(|| "auto".into());
    let system = req
        .system
        .clone()
        .unwrap_or_else(|| "You are one step in a ModelMistress workflow. Answer the task directly.".into());
    let body = json!({
        "model": model,
        "temperature": 0,
        "stream": false,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": req.prompt}
        ]
    });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| WorkflowError::failed(e.to_string()))?;
    let response = client
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .map_err(|e| WorkflowError::failed(format!("the workflow model call failed: {e}")))?;
    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .map_err(|e| WorkflowError::failed(e.to_string()))?;
    if !status.is_success() {
        let message = payload["error"]["message"]
            .as_str()
            .unwrap_or("the model refused the step");
        return Err(WorkflowError::failed(message.to_string()));
    }
    let text = payload["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let tokens = payload["usage"]["total_tokens"].as_u64().unwrap_or(0);
    Ok(LlmResponse {
        text,
        tokens,
        cost_micros: 0,
    })
}

// ---- driving --------------------------------------------------------------------------------------------------

struct DriveGuard {
    driving: Arc<Mutex<std::collections::HashSet<String>>>,
    id: String,
}

impl Drop for DriveGuard {
    fn drop(&mut self) {
        self.driving.lock().remove(&self.id);
    }
}

impl WorkflowService {
    pub async fn drive(&self, run_id: &str, opts: DriveOpts) -> Result<StoredRun, WorkflowError> {
        let Some(_guard) = self.try_drive(run_id) else {
            return self.must_run(run_id).await;
        };
        let mut run = self.must_run(run_id).await?;
        if matches!(run.status.as_str(), "succeeded" | "failed" | "cancelled") {
            return Ok(run);
        }
        run.status = "running".into();
        run.error.clear();
        self.inner.db.update_run(&run)?;
        let mut budget = BudgetEnforcer::restore(
            run.definition.budget.clone(),
            run.tokens,
            run.cost_micros,
            run.steps,
            run.tool_calls,
            run.active_ms,
            opts.wall_ms,
        );
        let mut guard = harness::loop_guard(run.definition.safety.loop_guard);
        self.replay_guard(&run.id, &mut guard)?;
        let checkpoint = self.inner.db.last_checkpoint(&run.id)?;
        let fresh = checkpoint.is_none();
        let (start_node, start_state, mut resume) = match checkpoint {
            Some(cp) => {
                let root = cp
                    .stack
                    .first()
                    .cloned()
                    .ok_or_else(|| WorkflowError::failed("a checkpoint has no frame"))?;
                (
                    root.node_id,
                    root.state,
                    Some(Resume {
                        stack: cp.stack,
                        phase: cp.phase,
                        consumed: false,
                    }),
                )
            }
            None => (run.definition.entry.clone(), run.state.clone(), None),
        };
        if run.steps == 0 && fresh {
            let _ = harness::write_plan(&self.inner.home, &run.id, &run.definition, &start_state, &run.input);
            self.emit(&run.id, "run_started", &json!({"workflow_id": run.workflow_id}))
                .await;
        }
        let end = self
            .drive_graph(
                &mut run,
                &mut budget,
                &mut guard,
                &opts,
                start_node,
                start_state,
                String::new(),
                &mut resume,
                0,
                &[],
            )
            .await?;
        match end {
            StepEnd::Continue(state) => {
                run.state = state;
                run.status = "succeeded".into();
                run.current_node.clear();
                self.persist_budget(&mut run, &mut budget)?;
                self.emit(&run.id, "run_finished", &json!({"status": "succeeded"}))
                    .await;
                let _ = harness::append_progress(&self.inner.home, &run.id, "\nFinished.\n");
            }
            StepEnd::Stopped(state) => {
                run.state = state;
                if !matches!(run.status.as_str(), "failed" | "cancelled") {
                    run.status = "failed".into();
                    if run.error.is_empty() {
                        run.error = "stopped".into();
                    }
                }
                self.persist_budget(&mut run, &mut budget)?;
            }
            StepEnd::Wait => {
                run.status = "awaiting_approval".into();
                self.persist_budget(&mut run, &mut budget)?;
            }
            StepEnd::Halt => {
                if run.status != "paused" {
                    run.status = "running".into();
                }
                self.persist_budget(&mut run, &mut budget)?;
            }
        }
        Ok(run)
    }

    fn try_drive(&self, run_id: &str) -> Option<DriveGuard> {
        let driving = Arc::clone(&self.inner.driving);
        if !driving.lock().insert(run_id.to_string()) {
            return None;
        }
        Some(DriveGuard {
            driving,
            id: run_id.to_string(),
        })
    }

    #[allow(clippy::too_many_arguments, clippy::cognitive_complexity)]
    fn drive_graph<'a>(
        &'a self,
        run: &'a mut StoredRun,
        budget: &'a mut BudgetEnforcer,
        guard: &'a mut crate::loop_guard::LoopGuard,
        opts: &'a DriveOpts,
        mut node_id: String,
        mut state: WorkflowState,
        prefix: String,
        resume: &'a mut Option<Resume>,
        depth: u32,
        ancestors: &'a [Frame],
    ) -> BoxFut<'a, Result<StepEnd, WorkflowError>> {
        Box::pin(async move {
            if depth > 8 {
                return self.fail(run, state, "a subgraph is nested more than 8 deep").await;
            }
            let graph = run.definition.clone();
            loop {
                if self.inner.stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(StepEnd::Halt);
                }
                if self.flag(run, true) {
                    run.status = "cancelled".into();
                    run.error = "cancelled".into();
                    self.persist_budget(run, budget)?;
                    self.emit(&run.id, "run_finished", &json!({"status": "cancelled"}))
                        .await;
                    return Ok(StepEnd::Stopped(state));
                }
                if self.flag(run, false) {
                    run.status = "paused".into();
                    self.persist_budget(run, budget)?;
                    self.emit(&run.id, "run_paused", &json!({})).await;
                    return Ok(StepEnd::Halt);
                }
                let Some(node) = graph.node(&node_id).cloned() else {
                    return self
                        .fail(run, state, format!("the node `{node_id}` does not exist"))
                        .await;
                };
                let qualified = format!("{prefix}{}", node.id);
                let iteration = self.inner.db.after_count(&run.id, &qualified)? + 1;
                if let Some(spec) = &node.loop_spec {
                    if spec.max_iterations > 0 && iteration > u64::from(spec.max_iterations) {
                        state.values.insert("termination".into(), json!("max_iterations"));
                        if let Some(next) = pick_next(&graph, &node, &state, &run.input, Prefer::ForceExit, false)? {
                            node_id = next;
                            continue;
                        }
                        return Ok(StepEnd::Continue(state));
                    }
                }
                if let Some(action) = resume_action(resume, depth, &prefix, &node.id) {
                    match action {
                        ResumeAction::SkipDone => {
                            if let Some(frame) = resume.as_ref().and_then(|r| r.stack.get(depth as usize)).cloned() {
                                state = frame.state;
                            }
                            if let Some(r) = resume.as_mut() {
                                r.consumed = true;
                            }
                            if let Some(next) =
                                pick_next(&graph, &node, &state, &run.input, prefer_after(&node, &state), false)?
                            {
                                node_id = next;
                                continue;
                            }
                            return Ok(StepEnd::Continue(state));
                        }
                        ResumeAction::EnterNested => {}
                        ResumeAction::Execute => {
                            if let Some(r) = resume.as_mut() {
                                r.consumed = true;
                            }
                        }
                    }
                }
                if let Err(breach) = budget.check() {
                    return self.fail(run, state, format!("budget exceeded: {breach}")).await;
                }
                let frame = Frame {
                    prefix: prefix.clone(),
                    node_id: node.id.clone(),
                    state: state.clone(),
                };
                let mut stack = ancestors.to_vec();
                stack.push(frame.clone());
                self.inner.db.add_checkpoint(&run.id, &qualified, "before", &stack)?;
                self.emit(
                    &run.id,
                    "node_started",
                    &json!({"node": node.id, "iteration": iteration}),
                )
                .await;

                let nested = resume.as_ref().is_some_and(|r| {
                    !r.consumed
                        && r.stack.len() > depth as usize + 1
                        && r.stack
                            .get(depth as usize)
                            .is_some_and(|f| f.node_id == node.id && f.prefix == prefix)
                });
                let executed = if nested {
                    self.enter_subgraph(
                        run, budget, guard, opts, &node, &state, &qualified, resume, depth, &stack,
                    )
                    .await
                } else {
                    self.execute_node(
                        run, budget, guard, opts, &node, &state, &qualified, iteration, resume, depth, &stack,
                    )
                    .await
                };
                let produced = match executed {
                    Ok(ExecResult::Wait) => {
                        run.status = "awaiting_approval".into();
                        run.current_node = qualified.clone();
                        run.state = state.clone();
                        self.persist_budget(run, budget)?;
                        return Ok(StepEnd::Wait);
                    }
                    Ok(ExecResult::Halt) => return Ok(StepEnd::Halt),
                    Ok(ExecResult::Stopped(stopped)) => return Ok(StepEnd::Stopped(stopped)),
                    Ok(ExecResult::Done(produced)) => {
                        self.store_produced(run, &node, &state, &qualified, iteration, &produced)?;
                        produced
                    }
                    Err(err) => return self.finish_logical(run, state, err).await,
                };
                let step_no = budget.steps + 1;
                if opts.halt_before_after_checkpoint == Some(step_no) {
                    run.current_node = qualified;
                    run.state = state;
                    self.persist_budget(run, budget)?;
                    return Ok(StepEnd::Halt);
                }
                state.apply_patch(&graph.channels, &produced.patch);
                charge(budget, &produced);
                for _ in 0..produced.extra_steps {
                    budget.charge_step();
                }
                if self.note_convergence(&run.id, &node, &state)? {
                    state.values.insert("termination".into(), json!("convergence"));
                }
                if let Some(limit) = graph.harness.compact_after_chars {
                    if harness::maybe_compact_state(&mut state, limit) {
                        self.emit(&run.id, "compacted", &json!({"max_chars": limit})).await;
                    }
                }
                let done = Frame {
                    prefix: prefix.clone(),
                    node_id: node.id.clone(),
                    state: state.clone(),
                };
                let mut after = ancestors.to_vec();
                after.push(done);
                self.inner.db.add_checkpoint(&run.id, &qualified, "after", &after)?;
                run.steps = budget.steps;
                run.tokens = budget.tokens;
                run.cost_micros = budget.cost_micros;
                run.tool_calls = budget.tool_calls;
                run.active_ms = budget.checkpoint_clock();
                run.state = state.clone();
                run.current_node = qualified.clone();
                run.updated_ms = now_ms();
                self.inner.db.update_run(run)?;
                if let Some(key) = &graph.harness.plan_key {
                    if !expr::stringify(&state.get(key)).is_empty() {
                        let _ = harness::write_plan(&self.inner.home, &run.id, &graph, &state, &run.input);
                    }
                }
                let summary = state.get(node.kind.output_key().unwrap_or(""));
                let _ = harness::append_progress(
                    &self.inner.home,
                    &run.id,
                    &format!(
                        "## {step_no}. `{}` ({}) \n\n{}\n",
                        node.id,
                        node.kind.name(),
                        expr::stringify(&summary)
                    ),
                );
                self.emit(
                    &run.id,
                    "node_finished",
                    &json!({"node": node.id, "step": step_no, "output": summary}),
                )
                .await;
                if opts.halt_after_step == Some(step_no) {
                    return Ok(StepEnd::Halt);
                }
                if let Err(breach) = budget.check() {
                    return self.fail(run, state, format!("budget exceeded: {breach}")).await;
                }
                let prefer = prefer_after(&node, &state);
                let rejected = approval_rejected(&node, &state);
                if let Some(next) = pick_next(&graph, &node, &state, &run.input, prefer, rejected)? {
                    node_id = next;
                } else if rejected {
                    return self.fail(run, state, "the approval was rejected").await;
                } else {
                    return Ok(StepEnd::Continue(state));
                }
            }
        })
    }
}

enum ResumeAction {
    SkipDone,
    EnterNested,
    Execute,
}

fn resume_action(resume: &Option<Resume>, depth: u32, prefix: &str, node_id: &str) -> Option<ResumeAction> {
    let resume = resume.as_ref()?;
    if resume.consumed {
        return None;
    }
    let frame = resume.stack.get(depth as usize)?;
    if frame.node_id != node_id || frame.prefix != prefix {
        return None;
    }
    if resume.stack.len() > depth as usize + 1 {
        Some(ResumeAction::EnterNested)
    } else if resume.phase == "after" {
        Some(ResumeAction::SkipDone)
    } else {
        Some(ResumeAction::Execute)
    }
}

fn prefer_after(node: &Node, state: &WorkflowState) -> Prefer {
    let Some(spec) = &node.loop_spec else {
        return Prefer::Continue;
    };
    if let Some(key) = &spec.verifier_key {
        if expr::truthy(&state.get(key)) {
            return Prefer::Exit;
        }
    }
    if spec.convergence_key.is_some() && state.get("termination") == Value::String("convergence".into()) {
        return Prefer::Exit;
    }
    Prefer::Continue
}

fn approval_rejected(node: &Node, state: &WorkflowState) -> bool {
    match &node.kind {
        NodeKind::HumanApproval { output_key, .. } => state.get(output_key) == Value::Bool(false),
        _ => false,
    }
}

fn tool_non_idempotent(node: &Node) -> bool {
    matches!(node.kind, NodeKind::ToolCall { idempotent: false, .. })
}

fn charge(budget: &mut BudgetEnforcer, produced: &Produced) {
    budget.charge_step();
    budget.charge_tokens(produced.tokens);
    budget.charge_cost(produced.cost_micros);
    for _ in 0..produced.tool_calls {
        budget.charge_tool();
    }
}

enum ExecResult {
    Done(Produced),
    Wait,
    Halt,
    Stopped(WorkflowState),
}

impl WorkflowService {
    #[allow(clippy::too_many_arguments)]
    async fn execute_node(
        &self,
        run: &mut StoredRun,
        budget: &mut BudgetEnforcer,
        guard: &mut crate::loop_guard::LoopGuard,
        opts: &DriveOpts,
        node: &Node,
        state: &WorkflowState,
        qualified: &str,
        iteration: u64,
        resume: &mut Option<Resume>,
        depth: u32,
        stack: &[Frame],
    ) -> Result<ExecResult, WorkflowError> {
        if let NodeKind::Subgraph { .. } = &node.kind {
            return self
                .enter_subgraph(run, budget, guard, opts, node, state, qualified, resume, depth, stack)
                .await;
        }
        if let NodeKind::ParallelFanOut { items_key, body, .. } = &node.kind {
            let wave = state.get(items_key).as_array().map(|a| a.len()).unwrap_or(0) as u64 * body.len() as u64;
            if let Some(limit) = nonzero(budget.limits().max_steps) {
                if budget.steps + wave > limit {
                    let reached = budget.steps + wave;
                    return Err(WorkflowError::Budget(format!(
                        "budget exceeded: steps would reach {reached} and the cap is {limit}"
                    )));
                }
            }
        }
        if let Some(produced) = self.cached_produced(&run.id, node, state, qualified, iteration, &run.input)? {
            return Ok(ExecResult::Done(produced));
        }
        match self.produce(run, guard, node, state, qualified, iteration).await? {
            Produce::Wait => Ok(ExecResult::Wait),
            Produce::Value(produced) => Ok(ExecResult::Done(produced)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn enter_subgraph(
        &self,
        run: &mut StoredRun,
        budget: &mut BudgetEnforcer,
        guard: &mut crate::loop_guard::LoopGuard,
        opts: &DriveOpts,
        node: &Node,
        state: &WorkflowState,
        qualified: &str,
        resume: &mut Option<Resume>,
        depth: u32,
        stack: &[Frame],
    ) -> Result<ExecResult, WorkflowError> {
        let (child, output_key) = match &node.kind {
            NodeKind::Subgraph {
                graph,
                graph_id,
                output_key,
            } => {
                let child = if let Some(graph) = graph {
                    (**graph).clone()
                } else if let Some(id) = graph_id {
                    self.inner
                        .db
                        .get_workflow(id)?
                        .ok_or_else(|| WorkflowError::not_found(format!("no workflow `{id}`")))?
                } else {
                    return Err(WorkflowError::invalid("a subgraph needs a graph"));
                };
                (child, output_key.clone())
            }
            _ => return Err(WorkflowError::failed("enter_subgraph on a node that is not a subgraph")),
        };
        let saved = std::mem::replace(&mut run.definition, child);
        let child_entry = run.definition.entry.clone();
        let mut child_state = state.clone();
        for channel in &run.definition.channels {
            child_state
                .values
                .entry(channel.key.clone())
                .or_insert_with(|| channel.initial.clone());
        }
        let child_prefix = format!("{qualified}/");
        let start = if let Some(r) = resume.as_ref() {
            if !r.consumed {
                r.stack
                    .get(depth as usize + 1)
                    .map(|f| (f.node_id.clone(), f.state.clone()))
                    .unwrap_or((child_entry, child_state))
            } else {
                (child_entry, child_state)
            }
        } else {
            (child_entry, child_state)
        };
        let end = self
            .drive_graph(
                run,
                budget,
                guard,
                opts,
                start.0,
                start.1,
                child_prefix,
                resume,
                depth + 1,
                stack,
            )
            .await;
        run.definition = saved;
        if end.is_err() {
            let _ = self.inner.db.update_run(run);
        }
        match end? {
            StepEnd::Continue(child_state) => {
                let mut patch = Map::new();
                patch.insert(output_key, Value::Object(child_state.values));
                Ok(ExecResult::Done(Produced {
                    patch,
                    tokens: 0,
                    cost_micros: 0,
                    tool_calls: 0,
                    extra_steps: 0,
                }))
            }
            StepEnd::Stopped(child_state) => Ok(ExecResult::Stopped(child_state)),
            StepEnd::Wait => Ok(ExecResult::Wait),
            StepEnd::Halt => Ok(ExecResult::Halt),
        }
    }

    async fn produce(
        &self,
        run: &StoredRun,
        guard: &mut crate::loop_guard::LoopGuard,
        node: &Node,
        state: &WorkflowState,
        qualified: &str,
        iteration: u64,
    ) -> Result<Produce, WorkflowError> {
        let env = EvalEnv {
            state,
            input: &run.input,
            item: state.values.get("item"),
        };
        match &node.kind {
            NodeKind::Code { expression, output_key } => {
                self.ensure_allowed(run, expression)?;
                let value = expr::eval_expr(expression, &env).map_err(WorkflowError::failed)?;
                Ok(Produce::Value(patch_one(output_key, value, 0, 0, 0)))
            }
            NodeKind::LlmCall {
                prompt,
                system,
                model,
                output_key,
            } => {
                let prompt = expr::render_template(prompt, &env).map_err(WorkflowError::failed)?;
                let system = match system {
                    Some(s) => Some(expr::render_template(s, &env).map_err(WorkflowError::failed)?),
                    None => None,
                };
                self.ensure_allowed(run, &prompt)?;
                if let Some(system) = &system {
                    self.ensure_allowed(run, system)?;
                }
                let response = self
                    .inner
                    .providers
                    .llm
                    .complete(LlmRequest {
                        model: model.clone(),
                        system,
                        prompt,
                        node_id: qualified.into(),
                    })
                    .await?;
                self.ensure_allowed(run, &response.text)?;
                Ok(Produce::Value(patch_one(
                    output_key,
                    Value::String(response.text),
                    response.tokens,
                    response.cost_micros,
                    0,
                )))
            }
            NodeKind::ToolCall {
                tool,
                arguments,
                output_key,
                idempotent,
                risky,
                timeout_ms,
                max_retries,
                backoff_ms,
            } => {
                self.ensure_allowed(run, tool)?;
                let arguments = expr::render_value(arguments, &env).map_err(WorkflowError::failed)?;
                self.ensure_allowed(run, &arguments.to_string())?;
                if *risky && run.definition.safety.require_approval_for_risky {
                    let prompt = format!("Run tool `{tool}` with {arguments}?");
                    if self.need_approval(run, qualified, iteration, &prompt).await? {
                        return Ok(Produce::Wait);
                    }
                }
                if !*idempotent {
                    self.mark_started(run, node, state, qualified, iteration)?;
                }
                let (value, steer) = self
                    .call_tool(
                        run,
                        guard,
                        tool,
                        &arguments,
                        qualified,
                        timeout_ms.unwrap_or(30_000),
                        max_retries.unwrap_or(2),
                        backoff_ms.unwrap_or(25),
                    )
                    .await?;
                let mut produced = patch_one(output_key, value, 0, 0, 1);
                if let Some(message) = steer {
                    produced.patch.insert("loop_guard".into(), Value::String(message));
                }
                Ok(Produce::Value(produced))
            }
            NodeKind::HumanApproval { prompt, output_key } => {
                let prompt = expr::render_template(prompt, &env).map_err(WorkflowError::failed)?;
                self.ensure_allowed(run, &prompt)?;
                let decision = self.approval_decision(run, qualified, iteration, &prompt).await?;
                let Some(approved) = decision else {
                    return Ok(Produce::Wait);
                };
                Ok(Produce::Value(patch_one(output_key, Value::Bool(approved), 0, 0, 0)))
            }
            NodeKind::Router {
                prompt,
                expression,
                output_key,
            } => {
                let label = if let Some(expression) = expression {
                    self.ensure_allowed(run, expression)?;
                    expr::stringify(&expr::eval_expr(expression, &env).map_err(WorkflowError::failed)?)
                } else {
                    let prompt =
                        expr::render_template(prompt.as_deref().unwrap_or(""), &env).map_err(WorkflowError::failed)?;
                    self.ensure_allowed(run, &prompt)?;
                    let response = self
                        .inner
                        .providers
                        .llm
                        .complete(LlmRequest {
                            model: None,
                            system: None,
                            prompt,
                            node_id: qualified.into(),
                        })
                        .await?;
                    route_label(&response.text)
                };
                Ok(Produce::Value(patch_one(
                    output_key,
                    Value::String(route_label(&label)),
                    4,
                    0,
                    0,
                )))
            }
            NodeKind::Evaluator {
                criteria,
                subject_key,
                output_key,
                pass_key,
                feedback_key,
            } => {
                let criteria = expr::render_template(criteria, &env).map_err(WorkflowError::failed)?;
                let subject = expr::stringify(&state.get(subject_key));
                let prompt = format!("{criteria}\nSubject:\n{subject}");
                self.ensure_allowed(run, &prompt)?;
                let response = self
                    .inner
                    .providers
                    .llm
                    .complete(LlmRequest {
                        model: None,
                        system: None,
                        prompt,
                        node_id: qualified.into(),
                    })
                    .await?;
                let pass = parse_pass(&response.text);
                let mut patch = Map::new();
                patch.insert(output_key.clone(), Value::String(response.text.clone()));
                patch.insert(pass_key.clone(), Value::Bool(pass));
                if let Some(key) = feedback_key {
                    patch.insert(
                        key.clone(),
                        Value::String(if pass { String::new() } else { response.text }),
                    );
                }
                Ok(Produce::Value(Produced {
                    patch,
                    tokens: response.tokens,
                    cost_micros: response.cost_micros,
                    tool_calls: 0,
                    extra_steps: 0,
                }))
            }
            NodeKind::Compactor {
                input_key,
                output_key,
                max_chars,
            } => {
                let max = if *max_chars == 0 { 2_000 } else { *max_chars };
                let text = harness::compact_text(&expr::stringify(&state.get(input_key)), max);
                Ok(Produce::Value(patch_one(output_key, Value::String(text), 0, 0, 0)))
            }
            NodeKind::SubAgent {
                agent,
                task,
                output_key,
            } => {
                let task = expr::render_template(task, &env).map_err(WorkflowError::failed)?;
                self.ensure_allowed(run, agent)?;
                self.ensure_allowed(run, &task)?;
                let value = self
                    .inner
                    .providers
                    .agents
                    .run(AgentRequest {
                        agent: agent.clone(),
                        task,
                        handoff: false,
                        state: Value::Object(state.values.clone()),
                    })
                    .await?;
                Ok(Produce::Value(patch_one(output_key, value, 0, 0, 0)))
            }
            NodeKind::AgentHandoff {
                to_agent,
                task,
                output_key,
            } => {
                let task = expr::render_template(task, &env).map_err(WorkflowError::failed)?;
                self.ensure_allowed(run, to_agent)?;
                self.ensure_allowed(run, &task)?;
                let value = self
                    .inner
                    .providers
                    .agents
                    .run(AgentRequest {
                        agent: to_agent.clone(),
                        task,
                        handoff: true,
                        state: Value::Object(state.values.clone()),
                    })
                    .await?;
                self.audit(run, "handoff", &format!("handed to {to_agent}"), &value)?;
                Ok(Produce::Value(patch_one(output_key, value, 0, 0, 0)))
            }
            NodeKind::ParallelFanOut {
                items_key,
                item_key,
                body,
                output_key,
            } => {
                self.fan_out(
                    run,
                    state,
                    qualified,
                    FanOutSpec {
                        items_key,
                        item_key,
                        body,
                        output_key,
                    },
                )
                .await
            }
            NodeKind::Subgraph { .. } => Err(WorkflowError::failed("a subgraph is executed by enter_subgraph")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn call_tool(
        &self,
        run: &StoredRun,
        guard: &mut crate::loop_guard::LoopGuard,
        tool: &str,
        arguments: &Value,
        qualified: &str,
        timeout_ms: u64,
        retries: u32,
        backoff_ms: u64,
    ) -> Result<(Value, Option<String>), WorkflowError> {
        let attempts = retries.saturating_add(1);
        let mut last = String::from("the tool was not called");
        for attempt in 0..attempts {
            if self.flag(run, true) {
                return Err(WorkflowError::Cancelled);
            }
            let call = self.inner.providers.tools.call(ToolRequest {
                tool: tool.into(),
                arguments: arguments.clone(),
                run_id: run.id.clone(),
                node_id: qualified.into(),
            });
            let result = if timeout_ms == 0 {
                call.await
            } else {
                match tokio::time::timeout(Duration::from_millis(timeout_ms), call).await {
                    Ok(inner) => inner,
                    Err(_) => Err(WorkflowError::failed(format!(
                        "tool `{tool}` timed out after {timeout_ms} ms"
                    ))),
                }
            };
            match result {
                Ok(value) => {
                    self.audit(
                        run,
                        "tool_result",
                        tool,
                        &json!({"arguments": arguments, "result": value}),
                    )?;
                    let verdict = guard.observe(tool, arguments, &value.to_string());
                    match &verdict {
                        crate::loop_guard::Verdict::Stop(message) => {
                            self.audit(run, "loop_guard", message, &json!({"tool": tool}))?;
                            return Err(WorkflowError::failed(message.clone()));
                        }
                        crate::loop_guard::Verdict::Steer(message) => {
                            self.audit(run, "loop_guard", message, &json!({"tool": tool}))?;
                            return Ok((value, Some(message.clone())));
                        }
                        crate::loop_guard::Verdict::Continue => return Ok((value, None)),
                    }
                }
                Err(err) => {
                    last = err.to_string();
                    if attempt + 1 >= attempts {
                        break;
                    }
                    let delay = backoff_ms.saturating_mul(1u64 << attempt.min(8));
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                    }
                }
            }
        }
        Err(WorkflowError::failed(format!(
            "tool `{tool}` failed after {attempts} attempt(s): {last}"
        )))
    }

    async fn fan_out(
        &self,
        run: &StoredRun,
        state: &WorkflowState,
        qualified: &str,
        spec: FanOutSpec<'_>,
    ) -> Result<Produce, WorkflowError> {
        let FanOutSpec {
            items_key,
            item_key,
            body,
            output_key,
        } = spec;
        let items = state.get(items_key);
        let items = items.as_array().cloned().unwrap_or_default();
        let mut futs = Vec::new();
        for (index, item) in items.iter().cloned().enumerate() {
            let svc = self.clone();
            let run = run.clone();
            let body = body.to_vec();
            let item_key = item_key.to_string();
            let qualified = qualified.to_string();
            let graph = run.definition.clone();
            let base = state.clone();
            futs.push(async move {
                svc.one_branch(&run, &graph, &base, &qualified, index, item, &item_key, &body)
                    .await
            });
        }
        let finished = futures::future::join_all(futs).await;
        let mut collected = Vec::with_capacity(finished.len());
        let mut extra_steps = 0u64;
        let mut tool_calls = 0u64;
        let mut tokens = 0u64;
        for branch in finished {
            let branch = branch?;
            collected.push(branch.value);
            extra_steps += branch.steps;
            tool_calls += branch.tool_calls;
            tokens += branch.tokens;
        }
        let mut patch = Map::new();
        patch.insert(output_key.to_string(), Value::Array(collected));
        Ok(Produce::Value(Produced {
            patch,
            tokens,
            cost_micros: 0,
            tool_calls,
            extra_steps,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn one_branch(
        &self,
        run: &StoredRun,
        graph: &WorkflowGraph,
        base: &WorkflowState,
        qualified: &str,
        index: usize,
        item: Value,
        item_key: &str,
        body: &[String],
    ) -> Result<BranchOut, WorkflowError> {
        let mut local = base.clone();
        local.values.insert(item_key.to_string(), item.clone());
        local.values.insert("item".into(), item.clone());
        let mut guard = harness::loop_guard(false);
        let mut tokens = 0u64;
        let mut tool_calls = 0u64;
        let mut steps = 0u64;
        let mut last_key = String::new();
        for body_id in body {
            let Some(node) = graph.node(body_id).cloned() else {
                return Err(WorkflowError::failed(format!("fan-out body `{body_id}` is missing")));
            };
            last_key = node.kind.output_key().unwrap_or("").to_string();
            let q = format!("{qualified}/{index}/{body_id}");
            let iteration = self.inner.db.after_count(&run.id, &q)? + 1;
            let frame = Frame {
                prefix: format!("{qualified}/{index}/"),
                node_id: body_id.clone(),
                state: local.clone(),
            };
            self.inner.db.add_checkpoint(&run.id, &q, "before", &[frame])?;
            let produced = if let Some(hit) = self.cached_produced(&run.id, &node, &local, &q, iteration, &run.input)? {
                hit
            } else {
                match self.produce(run, &mut guard, &node, &local, &q, iteration).await? {
                    Produce::Wait => {
                        return Err(WorkflowError::failed(
                            "a fan-out branch asked for approval; put that node on the main path",
                        ))
                    }
                    Produce::Value(produced) => {
                        self.store_produced(run, &node, &local, &q, iteration, &produced)?;
                        produced
                    }
                }
            };
            tokens += produced.tokens;
            tool_calls += produced.tool_calls;
            local.apply_patch(&graph.channels, &produced.patch);
            let after = Frame {
                prefix: format!("{qualified}/{index}/"),
                node_id: body_id.clone(),
                state: local.clone(),
            };
            self.inner.db.add_checkpoint(&run.id, &q, "after", &[after])?;
            steps += 1;
        }
        Ok(BranchOut {
            value: if last_key.is_empty() {
                Value::Object(local.values)
            } else {
                local.get(&last_key)
            },
            steps,
            tool_calls,
            tokens,
        })
    }
}

struct BranchOut {
    value: Value,
    steps: u64,
    tool_calls: u64,
    tokens: u64,
}

enum Produce {
    Value(Produced),
    Wait,
}

fn patch_one(key: &str, value: Value, tokens: u64, cost_micros: u64, tool_calls: u64) -> Produced {
    let mut patch = Map::new();
    patch.insert(key.to_string(), value);
    Produced {
        patch,
        tokens,
        cost_micros,
        tool_calls,
        extra_steps: 0,
    }
}

fn cache_payload(node: &Node, state: &WorkflowState, input: &Value) -> Value {
    let env = EvalEnv {
        state,
        input,
        item: state.values.get("item"),
    };
    match &node.kind {
        NodeKind::ToolCall { arguments, .. } => {
            expr::render_value(arguments, &env).unwrap_or_else(|_| arguments.clone())
        }
        NodeKind::LlmCall { prompt, .. }
        | NodeKind::Router {
            prompt: Some(prompt), ..
        } => {
            json!(expr::render_template(prompt, &env).unwrap_or_else(|_| prompt.clone()))
        }
        NodeKind::Code { expression, .. } => json!({"expression": expression, "state": state.values}),
        _ => json!({"state": state.values, "kind": node.kind.name()}),
    }
}

fn route_label(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| !c.is_ascii_alphanumeric())
        .to_lowercase()
}

fn parse_pass(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    let pass = lower.find("pass");
    let fail = lower.find("fail");
    match (pass, fail) {
        (Some(p), Some(f)) => p < f,
        (Some(_), None) => true,
        _ => false,
    }
}

fn pick_next(
    graph: &WorkflowGraph,
    node: &Node,
    state: &WorkflowState,
    input: &Value,
    prefer: Prefer,
    ignore_always: bool,
) -> Result<Option<String>, WorkflowError> {
    let edges: Vec<&super::types::Edge> = graph.edges.iter().filter(|e| e.from == node.id).collect();
    let mut matched = Vec::new();
    for edge in &edges {
        if ignore_always && matches!(edge.when, EdgeCondition::Always) {
            continue;
        }
        if condition_holds(&edge.when, state, input)? {
            matched.push(*edge);
        }
    }
    let chosen = match prefer {
        Prefer::ForceExit => edges
            .iter()
            .copied()
            .find(|e| e.role == EdgeRole::Exit)
            .or_else(|| matched.iter().copied().find(|e| e.role != EdgeRole::Loop)),
        Prefer::Exit => matched
            .iter()
            .copied()
            .find(|e| e.role == EdgeRole::Exit)
            .or_else(|| matched.iter().copied().find(|e| e.role != EdgeRole::Loop)),
        Prefer::Continue => matched
            .iter()
            .copied()
            .find(|e| e.role == EdgeRole::Loop)
            .or_else(|| matched.first().copied()),
    };
    Ok(chosen.map(|e| e.to.clone()))
}

fn condition_holds(when: &EdgeCondition, state: &WorkflowState, input: &Value) -> Result<bool, WorkflowError> {
    let env = EvalEnv {
        state,
        input,
        item: state.values.get("item"),
    };
    let ok = match when {
        EdgeCondition::Always => true,
        EdgeCondition::StateEq { key, value } => values_eq(&state.get(key), value),
        EdgeCondition::StateNeq { key, value } => !values_eq(&state.get(key), value),
        EdgeCondition::StateTruthy { key } => expr::truthy(&state.get(key)),
        EdgeCondition::StateFalsy { key } => !expr::truthy(&state.get(key)),
        EdgeCondition::Expr { expression } => {
            expr::truthy(&expr::eval_expr(expression, &env).map_err(WorkflowError::failed)?)
        }
    };
    Ok(ok)
}

fn values_eq(left: &Value, right: &Value) -> bool {
    if let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) {
        return a == b;
    }
    left == right
}

fn nonzero(n: u64) -> Option<u64> {
    (n > 0).then_some(n)
}

impl WorkflowService {
    fn cached_produced(
        &self,
        run_id: &str,
        node: &Node,
        state: &WorkflowState,
        node_id: &str,
        iteration: u64,
        input: &Value,
    ) -> Result<Option<Produced>, WorkflowError> {
        let payload = cache_payload(node, state, input);
        let key = super::types::idempotency_key(run_id, node_id, iteration, &payload);
        let Some(step) = self.inner.db.get_step(&key)? else {
            return Ok(None);
        };
        if step.status == "succeeded" {
            return Ok(Some(produced_from_step(&step)));
        }
        if step.status == "started" && tool_non_idempotent(node) {
            return Err(WorkflowError::failed(format!(
                "uncertain side effect: tool step `{node_id}` was interrupted and is not idempotent"
            )));
        }
        Ok(None)
    }

    fn mark_started(
        &self,
        run: &StoredRun,
        node: &Node,
        state: &WorkflowState,
        node_id: &str,
        iteration: u64,
    ) -> Result<(), WorkflowError> {
        let payload = cache_payload(node, state, &run.input);
        let key = super::types::idempotency_key(&run.id, node_id, iteration, &payload);
        self.inner.db.put_step(&StepRow {
            key,
            run_id: run.id.clone(),
            node_id: node_id.to_string(),
            iteration,
            status: "started".into(),
            result: json!({}),
            accounted: false,
        })
    }

    async fn need_approval(
        &self,
        run: &StoredRun,
        node_id: &str,
        iteration: u64,
        prompt: &str,
    ) -> Result<bool, WorkflowError> {
        self.approval_decision(run, node_id, iteration, prompt)
            .await
            .map(|d| d.is_none())
    }

    async fn approval_decision(
        &self,
        run: &StoredRun,
        node_id: &str,
        iteration: u64,
        prompt: &str,
    ) -> Result<Option<bool>, WorkflowError> {
        if let Some(existing) = self.inner.db.approval_for(&run.id, node_id, iteration)? {
            return Ok(match existing.status.as_str() {
                "approved" => Some(true),
                "rejected" => Some(false),
                _ => None,
            });
        }
        let approval = Approval {
            id: uuid::Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            node_id: node_id.to_string(),
            iteration,
            prompt: prompt.to_string(),
            status: "pending".into(),
            note: String::new(),
            created_ms: now_ms(),
            decided_ms: 0,
        };
        let id = approval.id.clone();
        self.inner.db.insert_approval(&approval)?;
        self.audit(run, "approval_requested", prompt, &json!({"id": id, "node": node_id}))?;
        self.emit(
            &run.id,
            "approval_needed",
            &json!({"id": id, "node": node_id, "prompt": prompt}),
        )
        .await;
        Ok(None)
    }

    fn ensure_allowed(&self, run: &StoredRun, text: &str) -> Result<(), WorkflowError> {
        if let Some(hit) = harness::policy_violation(text) {
            self.audit(run, "policy", &hit.detail, &json!({"rule": hit.rule}))?;
            Err(WorkflowError::Policy(hit.detail))
        } else {
            Ok(())
        }
    }

    fn note_convergence(&self, run_id: &str, node: &Node, state: &WorkflowState) -> Result<bool, WorkflowError> {
        let Some(spec) = &node.loop_spec else {
            return Ok(false);
        };
        let (Some(key), Some(delta)) = (&spec.convergence_key, spec.convergence_delta) else {
            return Ok(false);
        };
        let now = state.get(key).as_f64().unwrap_or(0.0);
        let mem = format!("conv:{}:{key}", node.id);
        let prev = self.inner.db.memory_get(run_id, &mem)?;
        self.inner.db.memory_set(run_id, &mem, &json!(now))?;
        Ok(prev
            .and_then(|p| p.as_f64())
            .is_some_and(|old| (old - now).abs() <= delta))
    }

    fn replay_guard(&self, run_id: &str, guard: &mut crate::loop_guard::LoopGuard) -> Result<(), WorkflowError> {
        for row in self.inner.db.list_audit(run_id)? {
            if row.kind != "tool_result" {
                continue;
            }
            let args = row.detail.get("arguments").cloned().unwrap_or(Value::Null);
            let result = row.detail.get("result").map(|v| v.to_string()).unwrap_or_default();
            let _ = guard.observe(&row.message, &args, &result);
        }
        Ok(())
    }

    async fn fail(
        &self,
        run: &mut StoredRun,
        state: WorkflowState,
        message: impl Into<String>,
    ) -> Result<StepEnd, WorkflowError> {
        let message = message.into();
        run.state = state.clone();
        run.status = "failed".into();
        run.error = message.clone();
        run.updated_ms = now_ms();
        self.inner.db.update_run(run)?;
        self.audit(run, "failed", &message, &json!({}))?;
        self.emit(&run.id, "run_failed", &json!({"error": message})).await;
        let _ = harness::append_progress(&self.inner.home, &run.id, &format!("\nFailed: {message}\n"));
        Ok(StepEnd::Stopped(state))
    }

    async fn finish_logical(
        &self,
        run: &mut StoredRun,
        state: WorkflowState,
        err: WorkflowError,
    ) -> Result<StepEnd, WorkflowError> {
        match err {
            WorkflowError::Sql(_) | WorkflowError::Io(_) | WorkflowError::Json(_) | WorkflowError::Yaml(_) => Err(err),
            WorkflowError::Cancelled => {
                run.state = state.clone();
                run.status = "cancelled".into();
                run.error = "cancelled".into();
                run.updated_ms = now_ms();
                self.inner.db.update_run(run)?;
                self.emit(&run.id, "run_finished", &json!({"status": "cancelled"}))
                    .await;
                Ok(StepEnd::Stopped(state))
            }
            other => self.fail(run, state, other.to_string()).await,
        }
    }

    fn persist_budget(&self, run: &mut StoredRun, budget: &mut BudgetEnforcer) -> Result<(), WorkflowError> {
        run.tokens = budget.tokens;
        run.cost_micros = budget.cost_micros;
        run.steps = budget.steps;
        run.tool_calls = budget.tool_calls;
        run.active_ms = budget.checkpoint_clock();
        run.updated_ms = now_ms();
        self.inner.db.update_run(run)?;
        Ok(())
    }

    fn flag(&self, run: &StoredRun, cancel: bool) -> bool {
        self.inner
            .flags
            .lock()
            .get(&run.id)
            .is_some_and(|f| if cancel { f.cancel } else { f.pause })
    }

    fn audit(&self, run: &StoredRun, kind: &str, message: &str, detail: &Value) -> Result<(), WorkflowError> {
        self.inner.db.audit(&run.id, kind, message, detail)
    }

    async fn emit(&self, run_id: &str, kind: &str, data: &Value) {
        if let Ok(event) = self.inner.db.add_event(run_id, kind, data) {
            let _ = self.inner.events.send(event);
        }
    }

    async fn must_run(&self, id: &str) -> Result<StoredRun, WorkflowError> {
        self.inner
            .db
            .get_run(id)?
            .ok_or_else(|| WorkflowError::not_found(format!("no run {id}")))
    }
}

/// The step cache key includes the rendered input, so a resume of the same attempt hits the row
/// written before the crash and does not call the provider again.
impl WorkflowService {
    fn store_produced(
        &self,
        run: &StoredRun,
        node: &Node,
        state: &WorkflowState,
        node_id: &str,
        iteration: u64,
        produced: &Produced,
    ) -> Result<(), WorkflowError> {
        let payload = cache_payload(node, state, &run.input);
        let key = super::types::idempotency_key(&run.id, node_id, iteration, &payload);
        self.inner.db.put_step(&StepRow {
            key,
            run_id: run.id.clone(),
            node_id: node_id.to_string(),
            iteration,
            status: "succeeded".into(),
            result: json!({
                "patch": produced.patch,
                "tokens": produced.tokens,
                "cost_micros": produced.cost_micros,
                "tool_calls": produced.tool_calls,
                "extra_steps": produced.extra_steps,
            }),
            accounted: false,
        })
    }
}

fn produced_from_step(step: &StepRow) -> Produced {
    let patch = match step.result.get("patch").cloned() {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    let n = |key: &str| step.result.get(key).and_then(Value::as_u64).unwrap_or(0);
    Produced {
        patch,
        tokens: n("tokens"),
        cost_micros: n("cost_micros"),
        tool_calls: n("tool_calls"),
        extra_steps: n("extra_steps"),
    }
}
