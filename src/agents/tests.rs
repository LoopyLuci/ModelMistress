//! Tests of the agent driver. Most of them run the driver against `testdata/fake_acp.mjs` (Node), which speaks the same
//! protocol, so they need no model and no network. The last test runs an installed agent for real; it is skipped unless
//! the environment names a hub and a model (see docs/agents.md).

use super::kinds::{self, Kind, Served};
use super::run::{self, Approval, Live, Plan, Record, State};
use crate::engine::{Engine, Settings};
use crate::hub::Hub;
use crate::testing::TestDir;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("agents")
        .join("testdata")
        .join("fake_acp.mjs")
}

/// Node, when it is installed. The tests that need it are skipped without it.
fn node() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let name = if cfg!(windows) { "node.exe" } else { "node" };
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}

fn plan(home: &Path, node: &Path, prompt: &str, approval: Approval, native: Option<&str>) -> Plan {
    Plan {
        kind: Kind::Hermes,
        program: node.to_path_buf(),
        args: vec![fixture().display().to_string()],
        env: Vec::new(),
        cwd: home.to_path_buf(),
        prompt: prompt.to_string(),
        approval,
        max_minutes: 2,
        served_model: None,
        native_model: native.map(str::to_string),
        config: Vec::new(),
        run_dir: home.to_path_buf(),
        served: None,
    }
}

/// A run's folder with its record, as `start` makes it.
fn new_run(home: &Path, id: &str, p: &Plan) -> Arc<Live> {
    let rec = Record {
        id: id.to_string(),
        agent: p.kind,
        state: State::Starting,
        prompt: p.prompt.clone(),
        cwd: p.cwd.display().to_string(),
        approval: p.approval,
        max_minutes: p.max_minutes,
        served_model: p.served_model.clone(),
        model: p.native_model.clone(),
        config: p.config.iter().cloned().collect(),
        created: 0,
        updated: 0,
        finished: None,
        session_id: None,
        stop_reason: None,
        error: None,
        key_id: None,
        pid: None,
    };
    Arc::new(Live::open(home.join("agent-runs").join(id), rec).expect("a run folder"))
}

fn events(dir: &Path) -> Vec<Value> {
    run::read_events(dir, 0, usize::MAX).0
}

fn types(dir: &Path) -> Vec<String> {
    events(dir)
        .iter()
        .map(|e| e["type"].as_str().unwrap_or("").to_string())
        .collect()
}

async fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..800 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting until {what}");
}

#[tokio::test]
async fn a_plain_turn_streams_the_answer_and_ends_done() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-plain");
    let p = plan(&home, &node, "hello there", Approval::Ask, None);
    let live = new_run(&home, "a0000001", &p);
    run::drive(None, live.clone(), p).await;

    let rec = live.record();
    assert_eq!(rec.state, State::Done, "{rec:?}");
    assert_eq!(rec.stop_reason.as_deref(), Some("end_turn"));
    assert!(rec.session_id.is_some());
    assert!(rec.finished.is_some());
    let (answer, truncated) = run::answer_of(&live.dir);
    assert!(answer.contains("Echo: hello there [fake/alpha]"), "{answer}");
    assert!(!truncated);
    // the agent's stdout lines that are not JSON are kept as log events, not dropped
    assert!(types(&live.dir).iter().any(|t| t == "log"), "{:?}", types(&live.dir));
    // sequence numbers run 0, 1, 2 with no gaps
    let seqs: Vec<u64> = events(&live.dir).iter().map(|e| e["seq"].as_u64().unwrap()).collect();
    assert_eq!(seqs, (0..seqs.len() as u64).collect::<Vec<_>>());
    // the record on disk says what the memory says
    let on_disk: Record = serde_json::from_slice(&std::fs::read(live.dir.join("run.json")).unwrap()).unwrap();
    assert_eq!(on_disk.state, State::Done);
}

#[tokio::test]
async fn an_ask_policy_holds_the_permission_until_the_owner_answers() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-ask");
    let p = plan(&home, &node, "please ask first", Approval::Ask, None);
    let live = new_run(&home, "a0000002", &p);
    let task = tokio::spawn(run::drive(None, live.clone(), p));

    wait_until("the agent asks", || live.pending_view().is_some()).await;
    let pending = live.pending_view().unwrap();
    assert_eq!(pending["title"], "Write notes.txt");
    assert_eq!(pending["tool_kind"], "edit");
    assert_eq!(pending["options"][0]["optionId"], "allow_once");

    // an option the agent did not offer is refused, and the request stays open
    let refused = run::answer_pending(&live, Some("made_up".into()), None);
    assert!(refused.is_err(), "{refused:?}");
    assert!(live.pending_view().is_some());
    // a decision is answered once; the second answer is refused
    run::answer_pending(&live, None, Some("allow")).expect("the first answer");
    assert!(run::answer_pending(&live, None, Some("deny")).is_err());

    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the run ends")
        .unwrap();
    assert_eq!(live.state(), State::Done);
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("allowed"), "{answer}");
    let t = types(&live.dir);
    assert!(
        t.iter().any(|x| x == "approval_request") && t.iter().any(|x| x == "approval_answer"),
        "{t:?}"
    );
}

#[tokio::test]
async fn a_deny_policy_refuses_without_asking_the_owner() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-deny");
    let p = plan(&home, &node, "please ask", Approval::Deny, None);
    let live = new_run(&home, "a0000003", &p);
    run::drive(None, live.clone(), p).await;
    assert_eq!(live.state(), State::Done);
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("refused"), "{answer}");
    let t = types(&live.dir);
    assert!(t.iter().any(|x| x == "approval_auto"), "{t:?}");
    assert!(!t.iter().any(|x| x == "approval_request"), "{t:?}");
}

#[tokio::test]
async fn an_allow_policy_allows_each_request_once() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-allow");
    let p = plan(&home, &node, "please ask", Approval::Allow, None);
    let live = new_run(&home, "a0000004", &p);
    run::drive(None, live.clone(), p).await;
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("allowed"), "{answer}");
}

#[tokio::test]
async fn stop_ends_a_turn_the_agent_will_not_finish() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-stop");
    let p = plan(&home, &node, "slow work", Approval::Ask, None);
    let live = new_run(&home, "a0000005", &p);
    let task = tokio::spawn(run::drive(None, live.clone(), p));
    let dir = live.dir.clone();
    wait_until("the agent is working", || run::answer_of(&dir).0.contains("working")).await;

    let shown = run::stop_live(&live);
    assert_eq!(shown["state"], "stopping");
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the run ends")
        .unwrap();
    assert_eq!(live.state(), State::Cancelled, "{:?}", live.record());
    assert_eq!(live.record().stop_reason.as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn stop_ends_a_run_that_is_still_starting() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-starting");
    let mut p = plan(&home, &node, "hi", Approval::Ask, None);
    p.env = vec![("FAKE_ACP_HANG".into(), "1".into())];
    let live = new_run(&home, "a000000h", &p);
    let task = tokio::spawn(run::drive(None, live.clone(), p));
    tokio::time::sleep(Duration::from_millis(300)).await;
    run::stop_live(&live);
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("the run ends")
        .unwrap();
    assert_eq!(live.state(), State::Cancelled, "{:?}", live.record());
    assert!(!types(&live.dir).iter().any(|t| t == "agent_message_chunk"));
}

#[tokio::test]
async fn a_time_limit_stops_the_run_and_says_so() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-time");
    let mut p = plan(&home, &node, "slow work", Approval::Ask, None);
    p.max_minutes = 0;
    let live = new_run(&home, "a0000006", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Failed, "{rec:?}");
    assert!(rec.error.unwrap_or_default().contains("time limit"));
}

#[tokio::test]
async fn an_agent_that_exits_mid_turn_is_a_failed_run() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-crash");
    let p = plan(&home, &node, "crash now", Approval::Ask, None);
    let live = new_run(&home, "a0000007", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Failed, "{rec:?}");
    assert!(rec.error.is_some(), "{rec:?}");
    // what the agent sent before it died is still there
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("starting"), "{answer}");
}

#[tokio::test]
async fn a_native_model_is_chosen_through_the_agents_own_option() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-model");
    let p = plan(&home, &node, "which model", Approval::Ask, Some("beta"));
    let live = new_run(&home, "a0000008", &p);
    run::drive(None, live.clone(), p).await;
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("[fake/beta]"), "{answer}");
    assert_eq!(live.record().model.as_deref(), Some("beta"));
}

#[tokio::test]
async fn a_model_the_agent_does_not_offer_fails_the_run_before_the_prompt() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-nomodel");
    let p = plan(&home, &node, "which model", Approval::Ask, Some("gamma"));
    let live = new_run(&home, "a0000009", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Failed);
    assert!(rec.error.unwrap_or_default().contains("does not offer the model gamma"));
    assert!(!types(&live.dir).iter().any(|t| t == "agent_message_chunk"));
}

#[tokio::test]
async fn streamed_text_is_written_in_a_few_events_not_one_per_chunk() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-stream");
    let p = plan(&home, &node, "stream a long answer", Approval::Ask, None);
    let live = new_run(&home, "a000000e", &p);
    run::drive(None, live.clone(), p).await;
    let evs = events(&live.dir);
    let text: String = evs
        .iter()
        .filter(|e| e["type"] == "agent_message_chunk")
        .filter_map(|e| e["text"].as_str())
        .collect();
    assert_eq!(text, "ab".repeat(200));
    let pieces = evs.iter().filter(|e| e["type"] == "agent_message_chunk").count();
    assert!(pieces <= 3, "{pieces} events for 200 chunks");
    let seqs: Vec<u64> = evs.iter().filter_map(|e| e["seq"].as_u64()).collect();
    assert_eq!(
        seqs,
        (0..seqs.len() as u64).collect::<Vec<_>>(),
        "sequence numbers have a gap"
    );
    assert_eq!(live.record().state, State::Done);
}

#[tokio::test]
async fn owner_options_are_set_before_the_prompt_and_the_run_keeps_them() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-config");
    let mut p = plan(&home, &node, "think less", Approval::Ask, None);
    p.config = vec![("reasoning_effort".into(), "none".into())];
    let live = new_run(&home, "a000000b", &p);
    run::drive(None, live.clone(), p).await;
    let (answer, _) = run::answer_of(&live.dir);
    assert!(answer.contains("[effort none]"), "{answer}");
    let rec = live.record();
    assert_eq!(rec.state, State::Done);
    assert_eq!(rec.config.get("reasoning_effort").map(String::as_str), Some("none"));
}

#[tokio::test]
async fn an_option_the_agent_does_not_offer_fails_the_run_before_the_prompt() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-noopt");
    let mut p = plan(&home, &node, "hi", Approval::Ask, None);
    p.config = vec![("colour".into(), "red".into())];
    let live = new_run(&home, "a000000c", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Failed);
    assert!(rec
        .error
        .unwrap_or_default()
        .contains("the agent offers no option colour"));
    assert!(!types(&live.dir).iter().any(|t| t == "agent_message_chunk"));
}

#[tokio::test]
async fn a_value_the_agent_does_not_offer_fails_the_run_and_says_what_it_offers() {
    let Some(node) = node() else {
        eprintln!("skipped: node is not on PATH");
        return;
    };
    let home = TestDir::new("mm-agent-noval");
    let mut p = plan(&home, &node, "hi", Approval::Ask, None);
    p.config = vec![("reasoning_effort".into(), "max".into())];
    let live = new_run(&home, "a000000d", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Failed);
    let error = rec.error.unwrap_or_default();
    assert!(error.contains("does not offer reasoning_effort = \"max\""), "{error}");
    assert!(error.contains("(it offers default, none, low)"), "{error}");
}

#[test]
fn owner_options_are_plain_words_and_short_text() {
    let dir = std::env::temp_dir().display().to_string();
    let with = |config: Value| json!({"agent": "hermes", "prompt": "hi", "cwd": dir.clone(), "config": config});
    let spec = run::parse_spec(&with(json!({"reasoning_effort": "none"}))).expect("a plain option");
    assert_eq!(spec.config, vec![("reasoning_effort".to_string(), "none".to_string())]);
    let many = Value::Object((0..9).map(|i| (format!("o{i}"), json!("v"))).collect());
    let bad = [
        json!("reasoning_effort=none"),
        json!({"reasoning_effort": 1}),
        json!({"reasoning effort": "none"}),
        json!({"": "none"}),
        json!({"reasoning_effort": ""}),
        json!({"reasoning_effort": "x".repeat(129)}),
        json!({"reasoning_effort": "none\nmore"}),
        many,
    ];
    for b in bad {
        assert!(run::parse_spec(&with(b.clone())).is_err(), "{b}");
    }
}

#[test]
fn a_page_of_events_starts_at_its_sequence_number_and_says_when_more_follow() {
    let home = TestDir::new("mm-agent-page");
    let dir = home.join("run");
    std::fs::create_dir_all(&dir).unwrap();
    let lines: String = (0..5)
        .map(|s| {
            format!(
                "{}\n",
                json!({"seq": s, "type": "agent_message_chunk", "text": format!("t{s}")})
            )
        })
        .collect();
    std::fs::write(dir.join("events.jsonl"), lines).unwrap();
    let (page, more) = run::read_events(&dir, 1, 2);
    assert_eq!(
        page.iter().map(|e| e["seq"].as_u64().unwrap()).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(more);
    let (page, more) = run::read_events(&dir, 3, 10);
    assert_eq!(page.len(), 2);
    assert!(!more);
    let (answer, _) = run::answer_of(&dir);
    assert_eq!(answer, "t0t1t2t3t4");
}

#[test]
fn a_run_that_was_going_is_marked_lost_with_its_reason() {
    let home = TestDir::new("mm-agent-lost");
    let rec = Record {
        id: "a00000aa".into(),
        agent: Kind::Opencode,
        state: State::Running,
        prompt: "p".into(),
        cwd: home.display().to_string(),
        approval: Approval::Ask,
        max_minutes: 30,
        served_model: Some("m".into()),
        model: None,
        config: Default::default(),
        created: 1,
        updated: 1,
        finished: None,
        session_id: None,
        stop_reason: None,
        error: None,
        key_id: Some("k1".into()),
        pid: Some(4242),
    };
    let dir = home.join("agent-runs").join("a00000aa");
    drop(Live::open(dir.clone(), rec).unwrap());
    let lost = run::mark_lost(&dir, Some("the run's key could not be revoked".into())).unwrap();
    assert_eq!(lost.state, State::Lost);
    assert!(lost.finished.is_some());
    let text = lost.error.unwrap();
    assert!(
        text.contains("stopped while") && text.contains("key could not be revoked"),
        "{text}"
    );
    // a second look at the folder sees the same record
    let again: Record = serde_json::from_slice(&std::fs::read(dir.join("run.json")).unwrap()).unwrap();
    assert_eq!(again.state, State::Lost);
}

#[test]
fn start_arguments_are_checked_before_anything_is_written() {
    let dir = std::env::temp_dir();
    let ok = json!({"agent": "hermes", "prompt": "hi", "cwd": dir.display().to_string()});
    let spec = run::parse_spec(&ok).expect("a plain request");
    assert_eq!(spec.approval, Approval::Ask);
    assert_eq!(spec.max_minutes, 30);
    let cwd = dir.display().to_string();
    let bad = [
        json!({"agent": "cursor", "prompt": "hi", "cwd": cwd}),
        json!({"agent": "hermes", "prompt": "   ", "cwd": cwd}),
        json!({"agent": "hermes", "prompt": "hi"}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": "relative/folder"}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": "/definitely/not/a/folder/here"}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": cwd, "approval": "maybe"}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": cwd, "max_minutes": 0}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": cwd, "max_minutes": 481}),
        json!({"agent": "hermes", "prompt": "hi", "cwd": cwd, "served_model": "a", "model": "b"}),
        json!({"agent": "hermes", "prompt": "x".repeat(200_001), "cwd": cwd}),
    ];
    for b in bad {
        assert!(run::parse_spec(&b).is_err(), "{b}");
    }
}

fn hub_on(home: &Path) -> Hub {
    Hub::new(
        Engine::new(home.to_path_buf(), Settings::default()),
        "test-token-0123456789".into(),
    )
}

#[tokio::test]
async fn the_operations_refuse_what_they_must_and_write_nothing_for_a_refused_start() {
    let home = TestDir::new("mm-agent-ops");
    let hub = hub_on(&home);

    let status = super::call(&hub, "agent.status", &json!({})).await.unwrap();
    let names: Vec<&str> = status["agents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["agent"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["hermes", "opencode"]);
    assert_eq!(status["active_runs"], 0);

    let list = super::call(&hub, "agent.list", &json!({})).await.unwrap();
    assert_eq!(list["runs"], json!([]));

    // a served model the hub does not have is refused, and no run folder is made for it
    let cwd = std::env::temp_dir().display().to_string();
    let refused = super::call(
        &hub,
        "agent.start",
        &json!({"agent": "opencode", "prompt": "hi", "cwd": cwd, "served_model": "no-such-model"}),
    )
    .await;
    assert!(refused.is_err());
    let runs_dir = home.join("agent-runs");
    assert!(!runs_dir.exists() || std::fs::read_dir(&runs_dir).unwrap().next().is_none());

    for (op, args) in [
        ("agent.get", json!({"id": "a0000000"})),
        ("agent.output", json!({"id": "a0000000"})),
        ("agent.stop", json!({"id": "a0000000"})),
        ("agent.respond", json!({"id": "a0000000", "decision": "allow"})),
        ("agent.delete", json!({"id": "a0000000"})),
        ("agent.get", json!({"id": "../../etc"})),
    ] {
        assert!(super::call(&hub, op, &args).await.is_err(), "{op} {args}");
    }
    assert!(super::call(&hub, "agent.nothing", &json!({})).await.is_err());
}

#[test]
fn the_operations_are_owner_operations_with_object_schemas() {
    let ops = super::operations();
    let ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
    for id in [
        "agent.status",
        "agent.start",
        "agent.list",
        "agent.get",
        "agent.output",
        "agent.respond",
        "agent.stop",
        "agent.delete",
    ] {
        assert!(ids.contains(&id), "{id}");
    }
    for o in &ops {
        assert_eq!(o["input_schema"]["type"], "object");
        if o["id"] == "agent.start" || o["id"] == "agent.stop" || o["id"] == "agent.respond" {
            assert_eq!(o["mutating"], true);
        }
        if o["id"] == "agent.delete" {
            assert_eq!(o["destructive"], true);
        }
    }
    // the hub keeps the operations of the peer keys' allow list separate; nothing in them is a model route
    assert!(ops.iter().all(|o| o["group"] == "agent"));
}

#[test]
fn a_served_run_points_each_agent_at_the_hub_without_writing_the_owner_settings() {
    let home = TestDir::new("mm-agent-served");
    let served = Served {
        base_url: "http://127.0.0.1:8790/v1".into(),
        model: "Qwen3.5-0.8B-UD-IQ2_XXS".into(),
        secret: "mmk_never_written".into(),
        context: Some(16384),
    };
    for kind in Kind::ALL {
        let s = kinds::served_setup(kind, &home, &served);
        for (path, text) in &s.files {
            assert!(path.starts_with(&*home), "{}", path.display());
            assert!(!text.contains("mmk_never_written"));
        }
        assert!(s
            .env
            .iter()
            .any(|(k, v)| k == kinds::KEY_ENV && v == "mmk_never_written"));
    }
}

/// The installed agents, for real. Skipped unless `MM_AGENT_LIVE=1`. It needs a hub that serves a model, with a peer
/// key allowed to use that model, both named in the environment:
///   MM_AGENT_LIVE_KIND   hermes or opencode
///   MM_AGENT_LIVE_BASE   the hub's OpenAI root, e.g. http://127.0.0.1:8790/v1
///   MM_AGENT_LIVE_MODEL  the model the hub serves (loaded)
///   MM_AGENT_LIVE_KEY    the peer key's secret (set in the environment only; never printed)
#[tokio::test]
#[ignore = "runs the installed hermes or opencode against a hub: see docs/agents.md"]
async fn live_the_installed_agent_answers_through_a_served_model() {
    if std::env::var("MM_AGENT_LIVE").as_deref() != Ok("1") {
        eprintln!("skipped: MM_AGENT_LIVE is not 1");
        return;
    }
    let need = |k: &str| std::env::var(k).unwrap_or_else(|_| panic!("{k} is not set"));
    let kind = Kind::parse(&need("MM_AGENT_LIVE_KIND")).unwrap();
    let program = kinds::find_program(kind).unwrap_or_else(|| panic!("{} is not installed", kind.name()));
    let model = need("MM_AGENT_LIVE_MODEL");
    let served = Served {
        base_url: need("MM_AGENT_LIVE_BASE"),
        model: model.clone(),
        secret: need("MM_AGENT_LIVE_KEY"),
        context: None,
    };
    let home = TestDir::new("mm-agent-live");
    let setup = kinds::served_setup(kind, &home, &served);
    for (path, text) in &setup.files {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let p = Plan {
        kind,
        program,
        args: kind.acp_args(),
        env: setup.env,
        cwd: home.to_path_buf(),
        prompt: "Reply with one short sentence that contains the word hello.".into(),
        approval: Approval::Deny,
        max_minutes: 10,
        served_model: Some(model.clone()),
        native_model: None,
        config: Vec::new(),
        run_dir: home.to_path_buf(),
        // this test writes the agent's settings itself (above), so the driver needs no hub to set them up
        served: None,
    };
    let live = new_run(&home, "a00000ff", &p);
    run::drive(None, live.clone(), p).await;
    let rec = live.record();
    assert_eq!(rec.state, State::Done, "{rec:?}");
    let (answer, _) = run::answer_of(&live.dir);
    assert!(!answer.trim().is_empty(), "the agent gave no answer");
    println!("{} answered: {answer}", kind.name());
}
