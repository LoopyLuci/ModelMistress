//! A fluent builder for a [`WorkflowGraph`](super::types::WorkflowGraph).
//!
//! `build` runs the same static checks as a YAML import, so a graph that leaves this builder has no
//! dangling edge, no unguarded cycle, and nothing on the Do-Not list.

use serde_json::Value;

use super::types::{
    BudgetLimits, Edge, EdgeCondition, EdgeRole, HarnessSpec, LoopSpec, Node, NodeKind, SafetyPolicy, StateChannel,
    StateReducer, ValidationIssue, WorkflowGraph,
};
use super::validate;

/// Accumulates a graph. Call [`build`](WorkflowBuilder::build) to validate it.
#[derive(Debug, Clone)]
pub struct WorkflowBuilder {
    graph: WorkflowGraph,
    errors: Vec<ValidationIssue>,
}

impl WorkflowBuilder {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        let id = id.into();
        Self {
            graph: WorkflowGraph {
                name: name.into(),
                entry: String::new(),
                id,
                description: String::new(),
                nodes: Vec::new(),
                edges: Vec::new(),
                channels: Vec::new(),
                budget: BudgetLimits::default(),
                safety: SafetyPolicy::default(),
                harness: HarnessSpec::default(),
                version: 1,
            },
            errors: Vec::new(),
        }
    }

    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.graph.description = text.into();
        self
    }

    pub fn budget(mut self, budget: BudgetLimits) -> Self {
        self.graph.budget = budget;
        self
    }

    pub fn safety(mut self, safety: SafetyPolicy) -> Self {
        self.graph.safety = safety;
        self
    }

    pub fn harness(mut self, harness: HarnessSpec) -> Self {
        self.graph.harness = harness;
        self
    }

    pub fn channel(mut self, key: impl Into<String>, reducer: StateReducer, initial: Value) -> Self {
        self.graph.channels.push(StateChannel {
            key: key.into(),
            reducer,
            initial,
        });
        self
    }

    pub fn entry(mut self, id: impl Into<String>) -> Self {
        self.graph.entry = id.into();
        self
    }

    pub fn node(mut self, node: Node) -> Self {
        self.graph.nodes.push(node);
        self
    }

    pub fn llm(self, id: impl Into<String>, prompt: impl Into<String>, output_key: impl Into<String>) -> Self {
        let id = id.into();
        self.node(Node {
            id,
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::LlmCall {
                prompt: prompt.into(),
                system: None,
                model: None,
                output_key: output_key.into(),
            },
        })
    }

    pub fn tool(
        self,
        id: impl Into<String>,
        tool: impl Into<String>,
        arguments: Value,
        output_key: impl Into<String>,
    ) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::ToolCall {
                tool: tool.into(),
                arguments,
                output_key: output_key.into(),
                idempotent: true,
                risky: false,
                timeout_ms: None,
                max_retries: None,
                backoff_ms: None,
            },
        })
    }

    pub fn code(self, id: impl Into<String>, expression: impl Into<String>, output_key: impl Into<String>) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::Code {
                expression: expression.into(),
                output_key: output_key.into(),
            },
        })
    }

    pub fn approval(self, id: impl Into<String>, prompt: impl Into<String>, output_key: impl Into<String>) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::HumanApproval {
                prompt: prompt.into(),
                output_key: output_key.into(),
            },
        })
    }

    pub fn router(self, id: impl Into<String>, prompt: impl Into<String>, output_key: impl Into<String>) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::Router {
                prompt: Some(prompt.into()),
                expression: None,
                output_key: output_key.into(),
            },
        })
    }

    pub fn evaluator(
        self,
        id: impl Into<String>,
        criteria: impl Into<String>,
        subject_key: impl Into<String>,
        output_key: impl Into<String>,
        pass_key: impl Into<String>,
    ) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::Evaluator {
                criteria: criteria.into(),
                subject_key: subject_key.into(),
                output_key: output_key.into(),
                pass_key: pass_key.into(),
                feedback_key: Some("feedback".into()),
            },
        })
    }

    pub fn fanout(
        self,
        id: impl Into<String>,
        items_key: impl Into<String>,
        item_key: impl Into<String>,
        body: Vec<String>,
        output_key: impl Into<String>,
    ) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::ParallelFanOut {
                items_key: items_key.into(),
                item_key: item_key.into(),
                body,
                output_key: output_key.into(),
            },
        })
    }

    pub fn subgraph_graph(self, id: impl Into<String>, graph: WorkflowGraph, output_key: impl Into<String>) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::Subgraph {
                graph: Some(Box::new(graph)),
                graph_id: None,
                output_key: output_key.into(),
            },
        })
    }

    pub fn handoff(self, id: impl Into<String>, agent: impl Into<String>, output_key: impl Into<String>) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::AgentHandoff {
                to_agent: agent.into(),
                task: String::new(),
                output_key: output_key.into(),
            },
        })
    }

    pub fn subagent(
        self,
        id: impl Into<String>,
        agent: impl Into<String>,
        task: impl Into<String>,
        output_key: impl Into<String>,
    ) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::SubAgent {
                agent: agent.into(),
                task: task.into(),
                output_key: output_key.into(),
            },
        })
    }

    pub fn compactor(
        self,
        id: impl Into<String>,
        input_key: impl Into<String>,
        output_key: impl Into<String>,
        max_chars: usize,
    ) -> Self {
        self.node(Node {
            id: id.into(),
            description: String::new(),
            loop_spec: None,
            kind: NodeKind::Compactor {
                input_key: input_key.into(),
                output_key: output_key.into(),
                max_chars,
            },
        })
    }

    pub fn edge(self, from: impl Into<String>, to: impl Into<String>) -> Self {
        self.edge_role(from, to, EdgeCondition::Always, EdgeRole::Normal)
    }

    pub fn edge_when(self, from: impl Into<String>, to: impl Into<String>, when: EdgeCondition) -> Self {
        self.edge_role(from, to, when, EdgeRole::Normal)
    }

    pub fn edge_loop(self, from: impl Into<String>, to: impl Into<String>, when: EdgeCondition) -> Self {
        self.edge_role(from, to, when, EdgeRole::Loop)
    }

    pub fn edge_exit(self, from: impl Into<String>, to: impl Into<String>, when: EdgeCondition) -> Self {
        self.edge_role(from, to, when, EdgeRole::Exit)
    }

    fn edge_role(
        mut self,
        from: impl Into<String>,
        to: impl Into<String>,
        when: EdgeCondition,
        role: EdgeRole,
    ) -> Self {
        self.graph.edges.push(Edge {
            from: from.into(),
            to: to.into(),
            when,
            role,
        });
        self
    }

    /// Attach a loop spec to a node that was already added.
    pub fn loop_on(mut self, id: &str, spec: LoopSpec) -> Self {
        if let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == id) {
            node.loop_spec = Some(spec);
        } else {
            self.errors.push(ValidationIssue {
                path: format!("nodes.{id}"),
                message: format!("there is no node `{id}` to attach a loop to"),
            });
        }
        self
    }

    pub fn describe(mut self, id: &str, text: impl Into<String>) -> Self {
        if let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == id) {
            node.description = text.into();
        }
        self
    }

    /// Mark a tool node risky, not idempotent, or give it a timeout and a retry count.
    pub fn tune_tool(
        mut self,
        id: &str,
        risky: bool,
        idempotent: bool,
        timeout_ms: Option<u64>,
        max_retries: Option<u32>,
        backoff_ms: Option<u64>,
    ) -> Self {
        if let Some(node) = self.graph.nodes.iter_mut().find(|n| n.id == id) {
            if let NodeKind::ToolCall {
                risky: r,
                idempotent: i,
                timeout_ms: t,
                max_retries: m,
                backoff_ms: b,
                ..
            } = &mut node.kind
            {
                *r = risky;
                *i = idempotent;
                *t = timeout_ms;
                *m = max_retries;
                *b = backoff_ms;
            }
        }
        self
    }

    pub fn build(mut self) -> Result<WorkflowGraph, Vec<ValidationIssue>> {
        if self.graph.entry.is_empty() {
            if let Some(first) = self.graph.nodes.first() {
                self.graph.entry = first.id.clone();
            }
        }
        let mut issues = validate(&self.graph);
        issues.append(&mut self.errors);
        if issues.is_empty() {
            Ok(self.graph)
        } else {
            Err(issues)
        }
    }
}

/// A loop spec that stops after `max_iterations` entries.
pub fn iterations(max_iterations: u32) -> LoopSpec {
    LoopSpec {
        max_iterations,
        convergence_key: None,
        convergence_delta: None,
        verifier_key: None,
    }
}

/// A loop spec that also ends when `verifier_key` becomes truthy.
pub fn iterations_until(max_iterations: u32, verifier_key: impl Into<String>) -> LoopSpec {
    LoopSpec {
        max_iterations,
        convergence_key: None,
        convergence_delta: None,
        verifier_key: Some(verifier_key.into()),
    }
}
