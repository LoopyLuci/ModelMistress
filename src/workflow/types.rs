//! The workflow graph: typed state, reducers, node kinds, and the checks that run before a run starts.
//!
//! A graph is data. It can be built in Rust, written as YAML or JSON, and checked without executing it.
//! Parallel branches meet through an explicit reducer, so fan-in does not depend on which branch finished first.

use std::collections::{BTreeSet, HashMap, HashSet};

use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::expr;
use super::harness;

/// How two writes to the same state key combine. Parallel branches apply these in index order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateReducer {
    /// The later write replaces the earlier one.
    Overwrite,
    /// Values are pushed onto a JSON array. An array write is concatenated.
    Append,
    /// Two objects are merged key by key. Anything else is overwritten.
    MergeObject,
    /// Numbers are added. A value that is not a number counts as zero.
    Sum,
    /// The greater number wins.
    Max,
    /// The first non-null write stays. Later writes are ignored.
    KeepFirst,
}

/// One key in the run state, the reducer that owns it, and the value it starts as.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateChannel {
    pub key: String,
    pub reducer: StateReducer,
    #[serde(default)]
    pub initial: Value,
}

/// The run's memory. Keys that have no channel use [`StateReducer::Overwrite`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(transparent)]
pub struct WorkflowState {
    pub values: Map<String, Value>,
}

impl WorkflowState {
    pub fn get(&self, key: &str) -> Value {
        self.values.get(key).cloned().unwrap_or(Value::Null)
    }

    /// Apply `patch` through the graph's reducers. Keys are applied in sorted order so two equal
    /// patches always land the same way.
    pub fn apply_patch(&mut self, channels: &[StateChannel], patch: &Map<String, Value>) {
        let mut keys: Vec<&String> = patch.keys().collect();
        keys.sort();
        for key in keys {
            let reducer = reducer_for(channels, key);
            let current = self.values.get(key).cloned().unwrap_or(Value::Null);
            let next = reduce(reducer, &current, &patch[key]);
            self.values.insert(key.clone(), next);
        }
    }
}

pub fn reducer_for(channels: &[StateChannel], key: &str) -> StateReducer {
    channels
        .iter()
        .find(|c| c.key == key)
        .map(|c| c.reducer)
        .unwrap_or(StateReducer::Overwrite)
}

/// Combine `current` with `update` using `kind`.
pub fn reduce(kind: StateReducer, current: &Value, update: &Value) -> Value {
    match kind {
        StateReducer::Overwrite => update.clone(),
        StateReducer::KeepFirst => {
            if current.is_null() {
                update.clone()
            } else {
                current.clone()
            }
        }
        StateReducer::Sum => json_number(as_f64(current) + as_f64(update)),
        StateReducer::Max => json_number(as_f64(current).max(as_f64(update))),
        StateReducer::Append => {
            let mut items = match current {
                Value::Null => Vec::new(),
                Value::Array(existing) => existing.clone(),
                other => vec![other.clone()],
            };
            match update {
                Value::Array(extra) => items.extend(extra.clone()),
                other => items.push(other.clone()),
            }
            Value::Array(items)
        }
        StateReducer::MergeObject => merge_objects(current, update),
    }
}

fn merge_objects(current: &Value, update: &Value) -> Value {
    match (current, update) {
        (Value::Object(a), Value::Object(b)) => {
            let mut out = a.clone();
            for (k, v) in b {
                let merged = match out.get(k) {
                    Some(Value::Object(_)) if v.is_object() => merge_objects(&out[k], v),
                    _ => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        _ => update.clone(),
    }
}

fn as_f64(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn json_number(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && (i64::MIN as f64..=i64::MAX as f64).contains(&n) {
        serde_json::json!(n as i64)
    } else if let Some(num) = serde_json::Number::from_f64(n) {
        Value::Number(num)
    } else {
        Value::from(0)
    }
}

/// Hard limits enforced outside the model. Zero on a field means that dimension is not capped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimits {
    #[serde(default = "default_tokens")]
    pub max_tokens: u64,
    #[serde(default = "default_wall_ms")]
    pub max_wall_ms: u64,
    #[serde(default = "default_cost")]
    pub max_cost_micros: u64,
    #[serde(default = "default_steps")]
    pub max_steps: u64,
    #[serde(default = "default_tool_calls")]
    pub max_tool_calls: u64,
}

fn default_tokens() -> u64 {
    200_000
}
fn default_wall_ms() -> u64 {
    30 * 60 * 1000
}
fn default_cost() -> u64 {
    10_000_000
}
fn default_steps() -> u64 {
    500
}
fn default_tool_calls() -> u64 {
    200
}

impl Default for BudgetLimits {
    fn default() -> Self {
        Self {
            max_tokens: default_tokens(),
            max_wall_ms: default_wall_ms(),
            max_cost_micros: default_cost(),
            max_steps: default_steps(),
            max_tool_calls: default_tool_calls(),
        }
    }
}

/// What the harness turns on for a run. The Do-Not list is always on; it is not a field here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyPolicy {
    /// A tool marked risky waits for a person before it runs.
    #[serde(default = "yes")]
    pub require_approval_for_risky: bool,
    /// Feed each tool result to [`crate::loop_guard::LoopGuard`].
    #[serde(default = "yes")]
    pub loop_guard: bool,
}

fn yes() -> bool {
    true
}

impl Default for SafetyPolicy {
    fn default() -> Self {
        Self {
            require_approval_for_risky: true,
            loop_guard: true,
        }
    }
}

/// How a long run keeps a plan and a bounded context. Every run still gets PLAN.md and PROGRESS.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HarnessSpec {
    /// When this state key is non-empty, it is written into PLAN.md as the working plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_key: Option<String>,
    /// After a step, if the state JSON is longer than this, long string values are compacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_after_chars: Option<usize>,
}

/// Explicit end to a cycle. A cycle with none of these, and with only unconditional edges, is rejected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoopSpec {
    /// The most times the node may be entered. Zero means "no count limit".
    #[serde(default)]
    pub max_iterations: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convergence_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convergence_delta: Option<f64>,
    /// When this state key is truthy after the node, the loop takes its exit edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_key: Option<String>,
}

impl LoopSpec {
    pub fn guards(&self) -> bool {
        self.max_iterations > 0 || self.convergence_key.is_some() || self.verifier_key.is_some()
    }
}

/// What a node does. The `kind` tag is the YAML/JSON discriminator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NodeKind {
    LlmCall {
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        system: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        output_key: String,
    },
    ToolCall {
        tool: String,
        #[serde(default)]
        arguments: Value,
        output_key: String,
        /// A completed call is cached and is not executed again when the run resumes.
        #[serde(default = "yes")]
        idempotent: bool,
        #[serde(default)]
        risky: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        /// Extra attempts after the first. `Some(0)` does not retry. Absent means two retries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_retries: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backoff_ms: Option<u64>,
    },
    SubAgent {
        agent: String,
        task: String,
        output_key: String,
    },
    /// A deterministic expression. It cannot touch the disk, the network, or the clock.
    Code {
        expression: String,
        output_key: String,
    },
    HumanApproval {
        prompt: String,
        output_key: String,
    },
    ParallelFanOut {
        items_key: String,
        item_key: String,
        /// Node ids run, in order, for each item. Their own edges are not followed.
        body: Vec<String>,
        output_key: String,
    },
    Subgraph {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        graph: Option<Box<WorkflowGraph>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        graph_id: Option<String>,
        output_key: String,
    },
    AgentHandoff {
        to_agent: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        task: String,
        output_key: String,
    },
    Evaluator {
        criteria: String,
        subject_key: String,
        output_key: String,
        pass_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feedback_key: Option<String>,
    },
    Router {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expression: Option<String>,
        output_key: String,
    },
    Compactor {
        input_key: String,
        output_key: String,
        /// The compacted text is kept at or under this many characters. Zero means 2 000.
        #[serde(default)]
        max_chars: usize,
    },
}

impl NodeKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::LlmCall { .. } => "llm_call",
            Self::ToolCall { .. } => "tool_call",
            Self::SubAgent { .. } => "sub_agent",
            Self::Code { .. } => "code",
            Self::HumanApproval { .. } => "human_approval",
            Self::ParallelFanOut { .. } => "parallel_fan_out",
            Self::Subgraph { .. } => "subgraph",
            Self::AgentHandoff { .. } => "agent_handoff",
            Self::Evaluator { .. } => "evaluator",
            Self::Router { .. } => "router",
            Self::Compactor { .. } => "compactor",
        }
    }

    pub fn output_key(&self) -> Option<&str> {
        match self {
            Self::LlmCall { output_key, .. }
            | Self::ToolCall { output_key, .. }
            | Self::SubAgent { output_key, .. }
            | Self::Code { output_key, .. }
            | Self::HumanApproval { output_key, .. }
            | Self::ParallelFanOut { output_key, .. }
            | Self::Subgraph { output_key, .. }
            | Self::AgentHandoff { output_key, .. }
            | Self::Evaluator { output_key, .. }
            | Self::Router { output_key, .. }
            | Self::Compactor { output_key, .. } => Some(output_key),
        }
    }
}

/// When an edge may be taken. `when: always` is accepted as well as `{op: always}`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EdgeCondition {
    #[default]
    Always,
    StateEq {
        key: String,
        value: Value,
    },
    StateNeq {
        key: String,
        value: Value,
    },
    StateTruthy {
        key: String,
    },
    StateFalsy {
        key: String,
    },
    Expr {
        expression: String,
    },
}

fn deserialize_when<'de, D: Deserializer<'de>>(deserializer: D) -> Result<EdgeCondition, D::Error> {
    struct WhenVisitor;
    impl<'de> Visitor<'de> for WhenVisitor {
        type Value = EdgeCondition;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("always, or a condition object")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<EdgeCondition, E> {
            match value {
                "always" => Ok(EdgeCondition::Always),
                other => Err(E::custom(format!("unknown condition `{other}`"))),
            }
        }

        fn visit_unit<E: de::Error>(self) -> Result<EdgeCondition, E> {
            Ok(EdgeCondition::Always)
        }

        fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<EdgeCondition, M::Error> {
            EdgeCondition::deserialize(de::value::MapAccessDeserializer::new(map))
        }
    }
    deserializer.deserialize_any(WhenVisitor)
}

/// `loop` edges are preferred while a loop continues. `exit` edges are preferred when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeRole {
    #[default]
    Normal,
    Loop,
    Exit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Edge {
    pub from: String,
    pub to: String,
    #[serde(default, deserialize_with = "deserialize_when")]
    pub when: EdgeCondition,
    #[serde(default)]
    pub role: EdgeRole,
}

/// A node. The kind's fields sit beside `id` in YAML and JSON. Serde's flatten of an internally
/// tagged enum is unreliable, so this type merges the fields itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub id: String,
    pub description: String,
    pub loop_spec: Option<LoopSpec>,
    pub kind: NodeKind,
}

impl Serialize for Node {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut value = serde_json::to_value(&self.kind).map_err(serde::ser::Error::custom)?;
        let obj = value
            .as_object_mut()
            .ok_or_else(|| serde::ser::Error::custom("a node kind is an object"))?;
        obj.insert("id".into(), Value::String(self.id.clone()));
        if !self.description.is_empty() {
            obj.insert("description".into(), Value::String(self.description.clone()));
        }
        if let Some(spec) = &self.loop_spec {
            obj.insert(
                "loop_spec".into(),
                serde_json::to_value(spec).map_err(serde::ser::Error::custom)?,
            );
        }
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = Value::deserialize(deserializer)?;
        let obj = value
            .as_object_mut()
            .ok_or_else(|| de::Error::custom("a node is an object"))?;
        let id = match obj.remove("id") {
            Some(Value::String(id)) if !id.is_empty() => id,
            _ => return Err(de::Error::custom("a node needs an id")),
        };
        let description = match obj.remove("description") {
            Some(Value::String(text)) => text,
            _ => String::new(),
        };
        let loop_spec = match obj.remove("loop_spec") {
            Some(v) => Some(serde_json::from_value(v).map_err(de::Error::custom)?),
            None => None,
        };
        let kind = serde_json::from_value(value).map_err(de::Error::custom)?;
        Ok(Self {
            id,
            description,
            loop_spec,
            kind,
        })
    }
}

/// One workflow. `entry` is the first node. Cycles are allowed only with an explicit end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowGraph {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub entry: String,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
    #[serde(default)]
    pub channels: Vec<StateChannel>,
    #[serde(default)]
    pub budget: BudgetLimits,
    #[serde(default)]
    pub safety: SafetyPolicy,
    #[serde(default)]
    pub harness: HarnessSpec,
    #[serde(default = "graph_version")]
    pub version: u32,
}

fn graph_version() -> u32 {
    1
}

impl WorkflowGraph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn to_json(&self) -> Result<String, super::WorkflowError> {
        Ok(serde_json::to_string_pretty(self)?)
    }

    pub fn to_yaml(&self) -> Result<String, super::WorkflowError> {
        serde_yaml::to_string(self).map_err(|e| super::WorkflowError::Yaml(e.to_string()))
    }

    pub fn from_json(text: &str) -> Result<Self, super::WorkflowError> {
        Ok(serde_json::from_str(text)?)
    }

    pub fn from_yaml(text: &str) -> Result<Self, super::WorkflowError> {
        serde_yaml::from_str(text).map_err(|e| super::WorkflowError::Yaml(e.to_string()))
    }

    /// JSON when the text starts with `{`, otherwise YAML.
    pub fn from_any(text: &str) -> Result<Self, super::WorkflowError> {
        let trimmed = text.trim_start();
        if trimmed.starts_with('{') {
            Self::from_json(trimmed)
        } else {
            Self::from_yaml(text)
        }
    }
}

/// One reason `validate` rejected a graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

/// Every static problem with `graph`. An empty list means the graph may run.
pub fn validate(graph: &WorkflowGraph) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    validate_into(graph, "graph", &mut issues, 0);
    issues
}

fn validate_into(graph: &WorkflowGraph, path: &str, issues: &mut Vec<ValidationIssue>, depth: u32) {
    if depth > 8 {
        issues.push(issue(path, "a subgraph is nested more than 8 deep"));
        return;
    }
    if graph.id.trim().is_empty() {
        issues.push(issue(path, "the workflow id is empty"));
    }
    if graph.name.trim().is_empty() {
        issues.push(issue(path, "the workflow name is empty"));
    }
    let mut ids = HashSet::new();
    for (i, node) in graph.nodes.iter().enumerate() {
        let np = format!("{path}.nodes[{i}]");
        if node.id.trim().is_empty() {
            issues.push(issue(&np, "a node id is empty"));
            continue;
        }
        if !ids.insert(node.id.clone()) {
            issues.push(issue(&np, format!("the node id `{}` is used twice", node.id)));
        }
        validate_node(graph, node, &np, issues, depth);
    }
    if graph.node(&graph.entry).is_none() {
        issues.push(issue(path, format!("the entry node `{}` does not exist", graph.entry)));
    }
    for (i, edge) in graph.edges.iter().enumerate() {
        let ep = format!("{path}.edges[{i}]");
        if graph.node(&edge.from).is_none() {
            issues.push(issue(
                &ep,
                format!("the edge leaves `{}`, which is not a node", edge.from),
            ));
        }
        if graph.node(&edge.to).is_none() {
            issues.push(issue(
                &ep,
                format!("the edge enters `{}`, which is not a node", edge.to),
            ));
        }
        if let EdgeCondition::Expr { expression } = &edge.when {
            if let Err(err) = expr::check_syntax(expression) {
                issues.push(issue(&ep, format!("the edge expression is not valid: {err}")));
            }
        }
    }
    shadowing_always(graph, path, issues);
    unguarded_cycles(graph, path, issues);
    for (i, text) in policy_strings(graph) {
        for hit in harness::policy_hits(&text) {
            issues.push(issue(format!("{path}.{i}"), hit.detail));
        }
    }
}

fn validate_node(graph: &WorkflowGraph, node: &Node, path: &str, issues: &mut Vec<ValidationIssue>, depth: u32) {
    match &node.kind {
        NodeKind::Code { expression, .. } => {
            if let Err(err) = expr::check_syntax(expression) {
                issues.push(issue(path, format!("the code expression is not valid: {err}")));
            }
        }
        NodeKind::LlmCall { prompt, system, .. } => {
            check_templates(prompt, path, issues);
            if let Some(system) = system {
                check_templates(system, path, issues);
            }
        }
        NodeKind::ToolCall { arguments, .. } => {
            if let Err(err) = check_value_templates(arguments) {
                issues.push(issue(path, err));
            }
        }
        NodeKind::ParallelFanOut { body, .. } => {
            if body.is_empty() {
                issues.push(issue(path, "a fan-out needs at least one body node"));
            }
            for id in body {
                if id == &node.id {
                    issues.push(issue(path, "a fan-out cannot contain itself"));
                } else if let Some(body_node) = graph.node(id) {
                    if matches!(
                        body_node.kind,
                        NodeKind::ParallelFanOut { .. } | NodeKind::Subgraph { .. }
                    ) {
                        issues.push(issue(
                            path,
                            format!(
                                "the fan-out body `{id}` cannot be a fan-out or a subgraph; nest it as its own step"
                            ),
                        ));
                    }
                } else {
                    issues.push(issue(path, format!("the fan-out body `{id}` is not a node")));
                }
            }
        }
        NodeKind::Subgraph {
            graph: child, graph_id, ..
        } => {
            if child.is_none() && graph_id.as_ref().is_none_or(|s| s.trim().is_empty()) {
                issues.push(issue(path, "a subgraph needs an embedded graph or a graph id"));
            }
            if let Some(child) = child {
                validate_into(child, &format!("{path}.graph"), issues, depth + 1);
            }
        }
        NodeKind::Router { prompt, expression, .. } => {
            if prompt.is_none() && expression.is_none() {
                issues.push(issue(path, "a router needs a prompt or an expression"));
            }
            if let Some(expression) = expression {
                if let Err(err) = expr::check_syntax(expression) {
                    issues.push(issue(path, format!("the router expression is not valid: {err}")));
                }
            }
            if let Some(prompt) = prompt {
                check_templates(prompt, path, issues);
            }
        }
        NodeKind::Evaluator { criteria, .. } => check_templates(criteria, path, issues),
        NodeKind::HumanApproval { prompt, .. } => check_templates(prompt, path, issues),
        NodeKind::SubAgent { task, .. } | NodeKind::AgentHandoff { task, .. } => check_templates(task, path, issues),
        NodeKind::Compactor { .. } => {}
    }
    if let Some(spec) = &node.loop_spec {
        if !spec.guards() {
            issues.push(issue(
                path,
                "a loop spec needs a max iteration count, a convergence delta, or a verifier",
            ));
        }
    }
}

fn check_templates(text: &str, path: &str, issues: &mut Vec<ValidationIssue>) {
    if let Err(err) = check_template_syntax(text) {
        issues.push(issue(path, err));
    }
}

fn check_template_syntax(text: &str) -> Result<(), String> {
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err("a template is missing its closing }}".into());
        };
        expr::check_syntax(after[..end].trim())?;
        rest = &after[end + 2..];
    }
    Ok(())
}

fn check_value_templates(value: &Value) -> Result<(), String> {
    match value {
        Value::String(s) => check_template_syntax(s),
        Value::Array(items) => {
            for item in items {
                check_value_templates(item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for v in map.values() {
                check_value_templates(v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn shadowing_always(graph: &WorkflowGraph, path: &str, issues: &mut Vec<ValidationIssue>) {
    for node in &graph.nodes {
        let outs: Vec<&Edge> = graph.edges.iter().filter(|e| e.from == node.id).collect();
        for (i, edge) in outs.iter().enumerate() {
            if edge.when == EdgeCondition::Always && i + 1 != outs.len() {
                issues.push(issue(
                    path,
                    format!(
                        "the unconditional edge from `{}` to `{}` hides the edges after it; put it last",
                        edge.from, edge.to
                    ),
                ));
            }
        }
    }
}

fn unguarded_cycles(graph: &WorkflowGraph, path: &str, issues: &mut Vec<ValidationIssue>) {
    let index: HashMap<&str, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); graph.nodes.len()];
    for (ei, edge) in graph.edges.iter().enumerate() {
        if let (Some(&from), Some(&to)) = (index.get(edge.from.as_str()), index.get(edge.to.as_str())) {
            adj[from].push((to, ei));
        }
    }
    let mut color = vec![0u8; graph.nodes.len()];
    let mut stack = Vec::new();
    let mut entered_by = vec![None; graph.nodes.len()];
    let mut reported = BTreeSet::new();
    let mut cx = CycleSearch {
        graph,
        adj: &adj,
        color: &mut color,
        stack: &mut stack,
        entered_by: &mut entered_by,
        reported: &mut reported,
        path,
        issues,
    };
    for start in 0..cx.graph.nodes.len() {
        if cx.color[start] == 0 {
            walk(start, &mut cx);
        }
    }
}

/// State shared by the depth-first cycle search.
struct CycleSearch<'a> {
    graph: &'a WorkflowGraph,
    adj: &'a [Vec<(usize, usize)>],
    color: &'a mut [u8],
    stack: &'a mut Vec<usize>,
    entered_by: &'a mut [Option<usize>],
    reported: &'a mut BTreeSet<String>,
    path: &'a str,
    issues: &'a mut Vec<ValidationIssue>,
}

fn walk(node: usize, cx: &mut CycleSearch<'_>) {
    cx.color[node] = 1;
    cx.stack.push(node);
    for &(next, edge_i) in &cx.adj[node] {
        if cx.color[next] == 1 {
            consider_cycle(cx, next, edge_i);
        } else if cx.color[next] == 0 {
            cx.entered_by[next] = Some(edge_i);
            walk(next, cx);
        }
    }
    cx.stack.pop();
    cx.color[node] = 2;
}

fn consider_cycle(cx: &mut CycleSearch<'_>, back_to: usize, back_edge: usize) {
    let CycleSearch {
        graph,
        stack,
        entered_by,
        reported,
        path,
        issues,
        ..
    } = cx;
    let Some(start) = stack.iter().position(|n| *n == back_to) else {
        return;
    };
    let nodes = &stack[start..];
    let mut key_ids: Vec<&str> = nodes.iter().map(|&i| graph.nodes[i].id.as_str()).collect();
    key_ids.sort_unstable();
    let key = key_ids.join(",");
    if !reported.insert(key) {
        return;
    }
    let mut edge_indexes = vec![back_edge];
    for &node in nodes.iter().skip(1) {
        if let Some(ei) = entered_by[node] {
            edge_indexes.push(ei);
        }
    }
    let node_guard = nodes
        .iter()
        .any(|&i| graph.nodes[i].loop_spec.as_ref().is_some_and(LoopSpec::guards));
    let edge_guard = edge_indexes
        .iter()
        .any(|&ei| graph.edges[ei].when != EdgeCondition::Always);
    if node_guard || edge_guard {
        return;
    }
    let names: Vec<&str> = nodes.iter().map(|&i| graph.nodes[i].id.as_str()).collect();
    issues.push(issue(
        *path,
        format!(
            "the cycle {} has no end; give a node max_iterations, a convergence delta, or a verifier, or make an edge conditional",
            names.join(" -> ")
        ),
    ));
}

fn policy_strings(graph: &WorkflowGraph) -> Vec<(String, String)> {
    let mut out = Vec::new();
    out.push(("description".into(), graph.description.clone()));
    for node in &graph.nodes {
        let label = format!("nodes.{}", node.id);
        out.push((format!("{label}.description"), node.description.clone()));
        match &node.kind {
            NodeKind::LlmCall { prompt, system, .. } => {
                out.push((format!("{label}.prompt"), prompt.clone()));
                if let Some(system) = system {
                    out.push((format!("{label}.system"), system.clone()));
                }
            }
            NodeKind::ToolCall { tool, arguments, .. } => {
                out.push((format!("{label}.tool"), tool.clone()));
                out.push((format!("{label}.arguments"), arguments.to_string()));
            }
            NodeKind::Code { expression, .. } => out.push((format!("{label}.expression"), expression.clone())),
            NodeKind::HumanApproval { prompt, .. } => out.push((format!("{label}.prompt"), prompt.clone())),
            NodeKind::SubAgent { agent, task, .. } => {
                out.push((format!("{label}.agent"), agent.clone()));
                out.push((format!("{label}.task"), task.clone()));
            }
            NodeKind::AgentHandoff { to_agent, task, .. } => {
                out.push((format!("{label}.agent"), to_agent.clone()));
                out.push((format!("{label}.task"), task.clone()));
            }
            NodeKind::Evaluator { criteria, .. } => out.push((format!("{label}.criteria"), criteria.clone())),
            NodeKind::Router { prompt, expression, .. } => {
                if let Some(prompt) = prompt {
                    out.push((format!("{label}.prompt"), prompt.clone()));
                }
                if let Some(expression) = expression {
                    out.push((format!("{label}.expression"), expression.clone()));
                }
            }
            _ => {}
        }
    }
    out
}

fn issue(path: impl Into<String>, message: impl Into<String>) -> ValidationIssue {
    ValidationIssue {
        path: path.into(),
        message: message.into(),
    }
}

/// Canonical JSON: object keys are sorted, so two equal values hash the same.
pub fn canonical_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for key in keys {
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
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

/// Stable id of one step attempt. A succeeded row with this key is never executed again.
pub fn idempotency_key(run_id: &str, node_id: &str, iteration: u64, payload: &Value) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(run_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(node_id.as_bytes());
    hasher.update(&[0]);
    hasher.update(&iteration.to_le_bytes());
    hasher.update(&[0]);
    hasher.update(canonical_json(payload).as_bytes());
    hasher.finalize().to_hex().to_string()
}
