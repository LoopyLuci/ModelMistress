//! The engine's own checks: graphs, the six templates, crash resume, time travel, and a long mock run.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use super::builder::{iterations, WorkflowBuilder};
use super::scheduler::{cron_matches, new_schedule};
use super::store::StepRow;
use super::types::{idempotency_key, BudgetLimits, EdgeCondition, LoopSpec, StateReducer, WorkflowGraph};
use super::{DriveOpts, MockProviders, WorkflowError, WorkflowService};
use crate::testing::TestDir;

fn open() -> (TestDir, Arc<WorkflowService>, MockProviders) {
    let dir = TestDir::new("wf");
    let mocks = MockProviders::default();
    let svc = WorkflowService::open_with(&dir, mocks.provider_set()).expect("store");
    (dir, svc, mocks)
}

fn open_with(mocks: MockProviders) -> (TestDir, Arc<WorkflowService>, MockProviders) {
    let dir = TestDir::new("wf");
    let svc = WorkflowService::open_with(&dir, mocks.provider_set()).expect("store");
    (dir, svc, mocks)
}

fn chain(ids: &[&str]) -> WorkflowGraph {
    let mut builder = WorkflowBuilder::new("chain", "chain");
    for (index, id) in ids.iter().enumerate() {
        builder = builder.tool(*id, *id, json!({}), *id);
        if index > 0 {
            builder = builder.edge(ids[index - 1], *id);
        }
    }
    builder.build().expect("chain")
}

async fn finish(svc: &WorkflowService, graph: WorkflowGraph, input: Value) -> super::StoredRun {
    svc.run_graph(graph, input).await.expect("run")
}

#[test]
fn validation_rejects_a_dangling_edge_an_unguarded_cycle_and_a_do_not() {
    let dangling = WorkflowBuilder::new("d", "d")
        .code("a", "1", "n")
        .edge("a", "missing")
        .build();
    assert!(dangling
        .expect_err("dangling")
        .iter()
        .any(|issue| issue.message.contains("missing")));

    let cycle = WorkflowBuilder::new("c", "c")
        .code("a", "1", "n")
        .edge("a", "a")
        .build();
    assert!(cycle
        .expect_err("cycle")
        .iter()
        .any(|issue| issue.message.contains("no end")));

    let forbidden = WorkflowBuilder::new("p", "p")
        .description("please replay the traffic")
        .code("a", "1", "n")
        .build();
    assert!(forbidden
        .expect_err("policy")
        .iter()
        .any(|issue| issue.message.contains("replay")));

    let nested = WorkflowBuilder::new("f", "f")
        .fanout("outer", "items", "item", vec!["inner".into()], "out")
        .fanout("inner", "items", "item", vec!["work".into()], "out")
        .tool("work", "echo", json!({}), "one")
        .build();
    assert!(nested
        .expect_err("nested fan-out")
        .iter()
        .any(|issue| issue.message.contains("fan-out")));
}

#[test]
fn json_and_yaml_round_trip_and_reducers_are_deterministic() {
    let graph = super::templates::prompt_chaining();
    let yaml = graph.to_yaml().unwrap();
    let json_text = graph.to_json().unwrap();
    assert_eq!(WorkflowGraph::from_yaml(&yaml).unwrap(), graph);
    assert_eq!(WorkflowGraph::from_json(&json_text).unwrap(), graph);
    assert_eq!(WorkflowGraph::from_any(&yaml).unwrap(), graph);

    let channels = vec![
        super::types::StateChannel {
            key: "log".into(),
            reducer: StateReducer::Append,
            initial: json!([]),
        },
        super::types::StateChannel {
            key: "bag".into(),
            reducer: StateReducer::MergeObject,
            initial: json!({}),
        },
        super::types::StateChannel {
            key: "n".into(),
            reducer: StateReducer::Sum,
            initial: json!(1),
        },
        super::types::StateChannel {
            key: "m".into(),
            reducer: StateReducer::Max,
            initial: json!(3),
        },
        super::types::StateChannel {
            key: "first".into(),
            reducer: StateReducer::KeepFirst,
            initial: json!("kept"),
        },
    ];
    let mut state = super::WorkflowState {
        values: channels
            .iter()
            .map(|channel| (channel.key.clone(), channel.initial.clone()))
            .collect(),
    };
    let mut patch = serde_json::Map::new();
    patch.insert("log".into(), json!(["a"]));
    patch.insert("bag".into(), json!({"z": 1, "inner": {"a": 1}}));
    patch.insert("n".into(), json!(4));
    patch.insert("m".into(), json!(2));
    patch.insert("first".into(), json!("later"));
    state.apply_patch(&channels, &patch);
    let mut follow = serde_json::Map::new();
    follow.insert("log".into(), json!(["b"]));
    follow.insert("bag".into(), json!({"inner": {"b": 2}}));
    state.apply_patch(&channels, &follow);
    assert_eq!(state.get("log"), json!(["a", "b"]));
    assert_eq!(state.get("bag")["inner"]["a"], 1);
    assert_eq!(state.get("bag")["inner"]["b"], 2);
    assert_eq!(state.get("n"), json!(5));
    assert_eq!(state.get("m"), json!(3));
    assert_eq!(state.get("first"), json!("kept"));
}

#[test]
fn cron_matches_a_star_and_a_step() {
    let ts = chrono::DateTime::parse_from_rfc3339("2024-01-01T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    assert!(cron_matches("* * * * *", ts));
    assert!(cron_matches("0 0 1 1 *", ts));
    assert!(cron_matches("*/5 * * * *", ts));
    assert!(!cron_matches("1 0 * * *", ts));
    assert!(!cron_matches("not cron", ts));
}

#[tokio::test]
async fn every_template_finishes_on_the_mock_model() {
    let (_dir, svc, _) = open();
    let cases = [
        ("prompt_chaining", json!({"task": "a short note"}), "polished final"),
        (
            "routing",
            json!({"text": "I need a refund on an invoice"}),
            "billing answer",
        ),
        ("parallelization", json!({"items": ["a", "b", "c"]}), "a"),
        (
            "orchestrator_workers",
            json!({"goal": "write the notes"}),
            "combined result",
        ),
        ("evaluator_optimizer", json!({"task": "explain the gate"}), "GOOD DRAFT"),
        ("long_horizon_harness", json!({"goal": "ship the note"}), "GOOD DRAFT"),
    ];
    for (name, input, needle) in cases {
        let graph = super::by_name(name).expect(name);
        let run = finish(&svc, graph, input).await;
        assert_eq!(run.status, "succeeded", "{name} {}", run.error);
        let blob = serde_json::to_string(&run.state.values).unwrap_or_default();
        assert!(blob.contains(needle), "{name} state {blob}");
    }
}

#[tokio::test]
async fn routing_picks_the_technical_branch() {
    let (_dir, svc, _) = open();
    let run = finish(
        &svc,
        super::by_name("routing").unwrap(),
        json!({"text": "the app hit a crash"}),
    )
    .await;
    assert_eq!(run.status, "succeeded");
    assert_eq!(run.state.get("route"), json!("technical"));
    assert_eq!(run.state.get("answer"), json!("technical answer"));
}

#[tokio::test]
async fn parallel_fan_out_keeps_index_order_when_the_first_item_is_slowest() {
    let order = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen = order.clone();
    let mocks = MockProviders::new(
        super::executor::default_llm,
        move |req| {
            if let Some(i) = req.arguments.get("i").and_then(Value::as_u64) {
                seen.lock().push(i);
            }
            super::executor::default_tool(req)
        },
        super::executor::default_agent,
    );
    let (_dir, svc, _) = open_with(mocks);
    let graph = WorkflowBuilder::new("par", "par")
        .channel("items", StateReducer::Overwrite, json!([]))
        .fanout("all", "items", "item", vec!["work".into()], "results")
        .tool(
            "work",
            "echo",
            json!({"i": "{{item}}", "_sleep_ms": "{{80 - item * 80}}"}),
            "one",
        )
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({"items": [0, 1, 2]})).await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    let results = run.state.get("results");
    let got: Vec<u64> = results
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["arguments"]["i"].as_u64().unwrap())
        .collect();
    assert_eq!(got, vec![0, 1, 2]);
    let finished = order.lock().clone();
    assert_eq!(finished.len(), 3);
    assert_ne!(finished[0], 0, "the slow item must not finish first: {finished:?}");
}

#[tokio::test]
async fn subgraph_and_handoff_land_in_state() {
    let (_dir, svc, mocks) = open();
    let child = WorkflowBuilder::new("child", "child")
        .code("c", "7", "n")
        .build()
        .unwrap();
    let parent = WorkflowBuilder::new("parent", "parent")
        .subgraph_graph("sub", child, "child")
        .handoff("hand", "researcher", "who")
        .edge("sub", "hand")
        .build()
        .unwrap();
    let run = finish(&svc, parent, json!({})).await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    assert_eq!(run.state.get("child")["n"], json!(7));
    assert_eq!(run.state.get("who")["agent"], json!("researcher"));
    assert_eq!(run.state.get("who")["handoff"], json!(true));
    assert_eq!(mocks.agent_log(), vec!["researcher".to_string()]);
}

#[tokio::test]
async fn evaluator_loop_revises_until_pass() {
    let (_dir, svc, mocks) = open();
    let run = finish(
        &svc,
        super::by_name("evaluator_optimizer").unwrap(),
        json!({"task": "the gate"}),
    )
    .await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    assert_eq!(run.state.get("pass"), json!(true));
    assert!(
        mocks.llm_log().len() >= 3,
        "draft, fail, draft, pass: {:?}",
        mocks.llm_log()
    );
}

#[tokio::test]
async fn external_budget_and_wall_clock_stop_the_run() {
    let (_dir, svc, _) = open();
    let graph = WorkflowBuilder::new("cap", "cap")
        .budget(BudgetLimits {
            max_steps: 5,
            ..BudgetLimits::default()
        })
        .channel("n", StateReducer::Overwrite, json!(0))
        .code("inc", "state.n + 1", "n")
        .loop_on("inc", iterations(50))
        .edge_loop(
            "inc",
            "inc",
            EdgeCondition::Expr {
                expression: "state.n < 120".into(),
            },
        )
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "failed");
    assert!(run.error.contains("budget"), "{}", run.error);
    assert!(run.steps <= 5);

    let graph = WorkflowBuilder::new("wall", "wall")
        .budget(BudgetLimits {
            max_wall_ms: 1,
            ..BudgetLimits::default()
        })
        .code("a", "1", "n")
        .build()
        .unwrap();
    let created = svc.create_run(&graph, json!({})).unwrap();
    let run = svc
        .drive(
            &created.id,
            DriveOpts {
                wall_ms: Some(5_000),
                ..DriveOpts::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(run.status, "failed");
    assert!(run.error.contains("wall_ms"), "{}", run.error);
}

#[tokio::test]
async fn loop_guard_stops_a_repeated_tool() {
    let (_dir, svc, _) = open();
    let graph = WorkflowBuilder::new("spin", "spin")
        .tool("again", "echo", json!({}), "out")
        .loop_on("again", iterations(20))
        .edge_loop("again", "again", EdgeCondition::Always)
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "failed");
    assert!(run.error.contains("stopped"), "{}", run.error);
    assert!(run
        .state
        .get("loop_guard")
        .as_str()
        .unwrap_or("")
        .contains("already called"));
}

#[tokio::test]
async fn runtime_policy_refuses_before_the_tool_is_called() {
    let (_dir, svc, mocks) = open();
    let graph = WorkflowBuilder::new("bad", "bad")
        .tool("t", "echo", json!({"cmd": "{{state.cmd}}"}), "out")
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({"cmd": "replay the traffic"})).await;
    assert_eq!(run.status, "failed");
    assert!(run.error.to_lowercase().contains("replay"), "{}", run.error);
    assert!(mocks.tool_log().is_empty());
    let audit = svc.list_audit(&run.id).unwrap();
    assert!(audit.iter().any(|row| row.kind == "policy"));
}

#[tokio::test]
async fn human_approval_can_pass_or_reject() {
    let (_dir, svc, _) = open();
    let graph = WorkflowBuilder::new("hitl", "hitl")
        .approval("ask", "Ship it?", "ok")
        .code("after", "state.ok", "done")
        .edge("ask", "after")
        .build()
        .unwrap();
    let pending = svc.create_run(&graph, json!({})).unwrap();
    let waiting = svc.drive(&pending.id, DriveOpts::default()).await.unwrap();
    assert_eq!(waiting.status, "awaiting_approval");
    let id = svc
        .list_approvals(Some("pending"))
        .unwrap()
        .into_iter()
        .find(|a| a.run_id == waiting.id)
        .unwrap()
        .id;
    let done = svc.decide(&id, true, "yes").await.unwrap();
    assert_eq!(done.status, "succeeded", "{}", done.error);
    assert_eq!(done.state.get("done"), json!(true));

    let pending = svc.create_run(&graph, json!({})).unwrap();
    let waiting = svc.drive(&pending.id, DriveOpts::default()).await.unwrap();
    let id = svc
        .list_approvals(Some("pending"))
        .unwrap()
        .into_iter()
        .find(|a| a.run_id == waiting.id)
        .unwrap()
        .id;
    let rejected = svc.decide(&id, false, "no").await.unwrap();
    assert_eq!(rejected.status, "failed");
    assert!(rejected.error.contains("rejected"), "{}", rejected.error);
}

#[tokio::test]
async fn a_risky_tool_waits_and_then_runs_once() {
    let (_dir, svc, mocks) = open();
    let graph = WorkflowBuilder::new("risk", "risk")
        .tool("t", "echo", json!({"x": 1}), "out")
        .tune_tool("t", true, true, None, Some(0), None)
        .build()
        .unwrap();
    let run = svc.create_run(&graph, json!({})).unwrap();
    let waiting = svc.drive(&run.id, DriveOpts::default()).await.unwrap();
    assert_eq!(waiting.status, "awaiting_approval");
    assert!(mocks.tool_log().is_empty());
    let id = svc.list_approvals(Some("pending")).unwrap()[0].id.clone();
    let done = svc.decide(&id, true, "ok").await.unwrap();
    assert_eq!(done.status, "succeeded", "{}", done.error);
    assert_eq!(mocks.tool_log(), vec!["echo".to_string()]);
}

#[tokio::test]
async fn tools_retry_with_backoff_and_time_out() {
    let tries = Arc::new(AtomicUsize::new(0));
    let seen = tries.clone();
    let mocks = MockProviders::new(
        super::executor::default_llm,
        move |req| {
            let n = seen.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                Err(WorkflowError::failed("nope"))
            } else {
                super::executor::default_tool(req)
            }
        },
        super::executor::default_agent,
    );
    let (_dir, svc, mocks) = open_with(mocks);
    let graph = WorkflowBuilder::new("retry", "retry")
        .tool("t", "echo", json!({}), "out")
        .tune_tool("t", false, true, None, Some(2), Some(1))
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    assert_eq!(mocks.tool_log().len(), 3);

    let slow = MockProviders::new(
        super::executor::default_llm,
        super::executor::default_tool,
        super::executor::default_agent,
    );
    let (_dir, svc, slow_mocks) = open_with(slow);
    let graph = WorkflowBuilder::new("slow", "slow")
        .tool("t", "echo", json!({"_sleep_ms": 300}), "out")
        .tune_tool("t", false, true, Some(40), Some(0), Some(1))
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "failed");
    assert!(run.error.contains("timed out"), "{}", run.error);
    assert_eq!(slow_mocks.tool_log().len(), 1);
}

#[tokio::test]
async fn a_crash_resumes_without_replaying_a_finished_idempotent_tool() {
    let dir = TestDir::new("wf-crash");
    let first = MockProviders::default();
    let engine = WorkflowService::open_with(&dir, first.provider_set()).unwrap();
    let run = engine.create_run(&chain(&["t1", "t2", "t3"]), json!({})).unwrap();
    let halted = engine
        .drive(
            &run.id,
            DriveOpts {
                halt_before_after_checkpoint: Some(2),
                ..DriveOpts::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(halted.status, "running", "{}", halted.error);
    assert_eq!(first.tool_log(), vec!["t1".to_string(), "t2".to_string()]);
    let id = halted.id.clone();
    drop(engine);

    let second = MockProviders::default();
    let resumed = WorkflowService::open_with(&dir, second.provider_set()).unwrap();
    assert!(resumed.runs_to_recover().unwrap().contains(&id));
    let done = resumed.recover_and_wait().await.unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].status, "succeeded", "{}", done[0].error);
    assert_eq!(second.tool_log(), vec!["t3".to_string()]);
    assert_eq!(done[0].state.get("t1")["tool"], "t1");
    assert_eq!(done[0].state.get("t2")["tool"], "t2");
    assert_eq!(done[0].state.get("t3")["tool"], "t3");
    let t2: Vec<_> = resumed
        .step_rows(&id)
        .unwrap()
        .into_iter()
        .filter(|row| row.node_id == "t2" && row.status == "succeeded")
        .collect();
    assert_eq!(t2.len(), 1);
}

#[tokio::test]
async fn a_non_idempotent_tool_interrupted_mid_call_is_not_retried() {
    let (_dir, svc, mocks) = open();
    let graph = WorkflowBuilder::new("once", "once")
        .tool("t", "echo", json!({}), "out")
        .tune_tool("t", false, false, None, Some(0), None)
        .build()
        .unwrap();
    let run = svc.create_run(&graph, json!({})).unwrap();
    let key = idempotency_key(&run.id, "t", 1, &json!({}));
    svc.inner
        .db
        .put_step(&StepRow {
            key,
            run_id: run.id.clone(),
            node_id: "t".into(),
            iteration: 1,
            status: "started".into(),
            result: json!({}),
            accounted: false,
        })
        .unwrap();
    let done = svc.drive(&run.id, DriveOpts::default()).await.unwrap();
    assert_eq!(done.status, "failed");
    assert!(done.error.contains("uncertain"), "{}", done.error);
    assert!(mocks.tool_log().is_empty());
}

#[tokio::test]
async fn time_travel_forks_from_a_checkpoint_without_touching_the_original() {
    let (_dir, svc, mocks) = open();
    let original = finish(&svc, chain(&["t1", "t2", "t3"]), json!({})).await;
    assert_eq!(original.status, "succeeded");
    let checkpoint = svc
        .list_checkpoints(&original.id)
        .unwrap()
        .into_iter()
        .find(|cp| cp.node_id == "t1" && cp.phase == "after")
        .expect("after t1");
    let forked = svc.fork(&checkpoint.id, Some(json!({"note": "forked"}))).unwrap();
    let done = svc.drive(&forked.id, DriveOpts::default()).await.unwrap();
    assert_eq!(done.status, "succeeded", "{}", done.error);
    assert_eq!(done.state.get("note"), json!("forked"));
    assert_eq!(done.state.get("t1")["tool"], "t1");
    assert_eq!(done.state.get("t3")["tool"], "t3");
    assert_eq!(done.parent_run_id, original.id);
    let again = svc.get_run(&original.id).unwrap().unwrap();
    assert!(again.state.get("note").is_null());
    assert_eq!(again.status, "succeeded");
    let log = mocks.tool_log();
    assert_eq!(&log[log.len() - 2..], ["t2".to_string(), "t3".to_string()]);
}

#[tokio::test]
async fn convergence_takes_the_exit_edge() {
    let (_dir, svc, _) = open();
    let spec = LoopSpec {
        max_iterations: 10,
        convergence_key: Some("n".into()),
        convergence_delta: Some(0.0),
        verifier_key: None,
    };
    let graph = WorkflowBuilder::new("conv", "conv")
        .code("step", "5", "n")
        .code("done", "state.n", "final")
        .loop_on("step", spec)
        .edge_loop(
            "step",
            "step",
            EdgeCondition::Expr {
                expression: "true".into(),
            },
        )
        .edge_exit("step", "done", EdgeCondition::Always)
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    assert_eq!(run.state.get("final"), json!(5));
    assert_eq!(run.state.get("termination"), json!("convergence"));
    assert!(run.steps < 6, "steps {}", run.steps);
}

#[tokio::test]
async fn long_horizon_writes_plan_and_progress_and_compacts() {
    let (_dir, svc, _) = open();
    let run = finish(
        &svc,
        super::by_name("long_horizon_harness").unwrap(),
        json!({"goal": "ship the note"}),
    )
    .await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    let plan = svc.plan_markdown(&run.id).unwrap();
    let progress = svc.progress_markdown(&run.id).unwrap();
    assert!(plan.contains("gather"), "{plan}");
    assert!(progress.contains("plan"), "{progress}");
    assert!(run
        .state
        .get("context_summary")
        .as_str()
        .unwrap_or("")
        .contains("compacted"));
    assert!(run.state.get("context").as_str().unwrap_or("").chars().count() <= 180);
}

#[tokio::test]
async fn a_hundred_step_soak_stays_inside_the_budget() {
    let (_dir, svc, _) = open();
    let graph = WorkflowBuilder::new("soak", "soak")
        .budget(BudgetLimits {
            max_steps: 200,
            ..BudgetLimits::default()
        })
        .channel("n", StateReducer::Overwrite, json!(0))
        .code("inc", "state.n + 1", "n")
        .loop_on("inc", iterations(200))
        .edge_loop(
            "inc",
            "inc",
            EdgeCondition::Expr {
                expression: "state.n < 120".into(),
            },
        )
        .build()
        .unwrap();
    let run = finish(&svc, graph, json!({})).await;
    assert_eq!(run.status, "succeeded", "{}", run.error);
    assert_eq!(run.state.get("n"), json!(120));
    assert!(run.steps >= 100, "steps {}", run.steps);
    assert_eq!(run.steps, 120);
}

#[tokio::test]
async fn pause_resume_and_cancel_are_honoured_between_nodes() {
    let (_dir, svc, mocks) = open();
    let graph = WorkflowBuilder::new("pace", "pace")
        .tool("a", "a", json!({"_sleep_ms": 400}), "a")
        .tool("b", "b", json!({}), "b")
        .edge("a", "b")
        .build()
        .unwrap();
    let run = svc.create_run(&graph, json!({})).unwrap();
    let driver = {
        let svc = svc.clone();
        let id = run.id.clone();
        tokio::spawn(async move { svc.drive(&id, DriveOpts::default()).await.unwrap() })
    };
    tokio::time::sleep(Duration::from_millis(40)).await;
    svc.request_pause(&run.id).unwrap();
    let paused = driver.await.unwrap();
    assert_eq!(paused.status, "paused", "{}", paused.error);
    assert!(!mocks.tool_log().iter().any(|name| name == "b"));
    let done = svc.resume(&run.id).await.unwrap();
    assert_eq!(done.status, "succeeded", "{}", done.error);
    assert!(mocks.tool_log().iter().any(|name| name == "b"));

    let idle = svc.create_run(&chain(&["t1"]), json!({})).unwrap();
    let cancelled = svc.request_cancel(&idle.id).unwrap();
    assert_eq!(cancelled.status, "cancelled");
}

#[tokio::test]
async fn a_schedule_fires_and_a_webhook_checks_its_token() {
    let (_dir, svc, _) = open();
    let graph = WorkflowBuilder::new("tick", "tick")
        .code("a", "1", "n")
        .build()
        .unwrap();
    svc.upsert_workflow(&graph).unwrap();
    let mut schedule = new_schedule(
        &graph.id,
        "interval",
        json!({"every_ms": 60_000}),
        json!({}),
        String::new(),
    )
    .unwrap();
    schedule.next_fire_ms = 1;
    svc.upsert_schedule(&schedule).unwrap();
    assert_eq!(svc.tick_schedules().unwrap(), 1);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let mut status = String::new();
    while std::time::Instant::now() < deadline {
        let runs = svc.list_runs(10).unwrap();
        if let Some(run) = runs.iter().find(|run| run.workflow_id == graph.id) {
            status = run.status.clone();
            if matches!(status.as_str(), "succeeded" | "failed" | "cancelled") {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status, "succeeded");

    let hook = new_schedule(&graph.id, "webhook", json!({}), json!({}), String::new()).unwrap();
    let token = hook.token.clone();
    svc.upsert_schedule(&hook).unwrap();
    assert!(!token.is_empty());
}

#[tokio::test]
async fn the_templates_route_is_not_captured_by_a_workflow_id() {
    let dir = TestDir::new("wf-api");
    let engine = crate::engine::Engine::new(dir.to_path_buf(), crate::engine::Settings::default());
    let hub = crate::hub::Hub::new(engine, crate::testing::TOKEN.into());
    let app = crate::hub::router(hub);
    let request = axum::http::Request::builder()
        .uri("/v1/workflows/templates")
        .header("authorization", format!("Bearer {}", crate::testing::TOKEN))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = tower::ServiceExt::oneshot(app, request).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1_000_000).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["templates"].as_array().unwrap().len() >= 6);
}
