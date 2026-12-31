//! Built-in graphs. Each one is a pattern from the agent literature, written so the default mock
//! model can finish it: classify, draft, evaluate, orchestrate, and a long-horizon plan.

use serde::Serialize;
use serde_json::{json, Value};

use super::builder::{iterations_until, WorkflowBuilder};
use super::types::{EdgeCondition, HarnessSpec, StateReducer, WorkflowGraph};

#[derive(Clone, Serialize)]
pub struct TemplateInfo {
    pub name: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
}

const INFO: &[TemplateInfo] = &[
    TemplateInfo {
        name: "prompt_chaining",
        title: "Prompt chaining",
        summary: "Outline, expand, then polish. Each step sees the previous text.",
    },
    TemplateInfo {
        name: "routing",
        title: "Routing",
        summary: "Classify the request, then take the matching specialist.",
    },
    TemplateInfo {
        name: "parallelization",
        title: "Parallelization",
        summary: "Fan a list out to one worker per item and join in index order.",
    },
    TemplateInfo {
        name: "orchestrator_workers",
        title: "Orchestrator and workers",
        summary: "A planner writes tasks, workers run them together, a synthesizer joins them.",
    },
    TemplateInfo {
        name: "evaluator_optimizer",
        title: "Evaluator and optimizer",
        summary: "Draft, grade, and revise until the grade passes or the loop cap is hit.",
    },
    TemplateInfo {
        name: "long_horizon_harness",
        title: "Long-horizon harness",
        summary: "Write a plan, compact a long context, then verify the draft.",
    },
];

pub fn catalog() -> &'static [TemplateInfo] {
    INFO
}

pub fn by_name(name: &str) -> Option<WorkflowGraph> {
    Some(match name {
        "prompt_chaining" => prompt_chaining(),
        "routing" => routing(),
        "parallelization" => parallelization(),
        "orchestrator_workers" => orchestrator_workers(),
        "evaluator_optimizer" => evaluator_optimizer(),
        "long_horizon_harness" => long_horizon_harness(),
        _ => return None,
    })
}

pub fn prompt_chaining() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("prompt_chaining", "Prompt chaining")
            .description("Outline, expand, and polish one piece of writing.")
            .llm("outline", "OUTLINE the task: {{input.task}}", "outline")
            .llm("expand", "EXPAND this outline:\n{{state.outline}}", "draft")
            .llm("polish", "POLISH the draft:\n{{state.draft}}", "final")
            .edge("outline", "expand")
            .edge("expand", "polish"),
    )
}

pub fn routing() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("routing", "Routing")
            .description("Send each request to the specialist the classifier names.")
            .router("route", "CLASSIFY this request: {{input.text}}", "route")
            .llm("billing", "BILLING answer for: {{input.text}}", "answer")
            .llm("technical", "TECHNICAL answer for: {{input.text}}", "answer")
            .llm("general", "GENERAL answer for: {{input.text}}", "answer")
            .edge_when("route", "billing", eq("route", json!("billing")))
            .edge_when("route", "technical", eq("route", json!("technical")))
            .edge("route", "general"),
    )
}

pub fn parallelization() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("parallelization", "Parallelization")
            .description("Run one tool call for each item, then keep the outputs in order.")
            .channel("items", StateReducer::Overwrite, json!([]))
            .fanout("all", "items", "item", vec!["work".into()], "results")
            .tool("work", "echo", json!({"text": "{{item}}"}), "one"),
    )
}

pub fn orchestrator_workers() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("orchestrator_workers", "Orchestrator and workers")
            .description("Plan a few tasks, run them in parallel, and write one combined result.")
            .llm("plan", "ORCHESTRATE the job: {{input.goal}}", "plan_text")
            .code("tasks", "parse_json(state.plan_text)", "tasks")
            .fanout("workers", "tasks", "task", vec!["work".into()], "pieces")
            .llm("work", "WORKER {{item}}", "piece")
            .llm("join", "SYNTHESIZE the worker notes:\n{{state.pieces}}", "answer")
            .edge("plan", "tasks")
            .edge("tasks", "workers")
            .edge("workers", "join"),
    )
}

pub fn evaluator_optimizer() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("evaluator_optimizer", "Evaluator and optimizer")
            .description("Revise a draft until the evaluator passes it.")
            .channel("feedback", StateReducer::Overwrite, json!(""))
            .llm(
                "draft",
                "DRAFT a solution for {{input.task}}. Feedback: {{state.feedback}}",
                "draft",
            )
            .evaluator("grade", "EVALUATE the draft against the bar.", "draft", "grade", "pass")
            .code("ship", "state.draft", "final")
            .loop_on("grade", iterations_until(6, "pass"))
            .edge("draft", "grade")
            .edge_loop("grade", "draft", EdgeCondition::StateFalsy { key: "pass".into() })
            .edge_exit("grade", "ship", EdgeCondition::StateTruthy { key: "pass".into() }),
    )
}

pub fn long_horizon_harness() -> WorkflowGraph {
    must(
        WorkflowBuilder::new("long_horizon_harness", "Long-horizon harness")
            .description("Keep a plan on disk, compact a long note, and verify the draft.")
            .harness(HarnessSpec {
                plan_key: Some("plan_text".into()),
                compact_after_chars: Some(500),
            })
            .channel("feedback", StateReducer::Overwrite, json!(""))
            .llm("plan", "PLAN the work for {{input.goal}}", "plan_text")
            .code("blob", "repeat(state.plan_text, 40)", "blob")
            .compactor("compact", "blob", "context", 180)
            .llm(
                "draft",
                "DRAFT the answer. The failure mode too short was already avoided.",
                "draft",
            )
            .evaluator("grade", "EVALUATE the draft against the bar.", "draft", "grade", "pass")
            .code("ship", "state.draft", "final")
            .loop_on("grade", iterations_until(4, "pass"))
            .edge("plan", "blob")
            .edge("blob", "compact")
            .edge("compact", "draft")
            .edge("draft", "grade")
            .edge_loop("grade", "draft", EdgeCondition::StateFalsy { key: "pass".into() })
            .edge_exit("grade", "ship", EdgeCondition::StateTruthy { key: "pass".into() }),
    )
}

fn eq(key: &str, value: Value) -> EdgeCondition {
    EdgeCondition::StateEq { key: key.into(), value }
}

fn must(builder: WorkflowBuilder) -> WorkflowGraph {
    builder
        .build()
        .unwrap_or_else(|issues| panic!("built-in template is not valid: {issues:?}"))
}
