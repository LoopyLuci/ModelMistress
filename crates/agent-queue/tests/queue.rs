//! The queue with a faked attempt function: a real database file, real leases, and a really killed process.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{TimeDelta, Utc};
use mm_agent_core::class::RunClass;
use mm_agent_core::fallback::Fallback;
use mm_agent_core::record::Usage;
use mm_agent_core::task::{Task, TaskState};
use mm_agent_core::traits::Judgement;
use mm_agent_queue::{Attempt, AttemptRequest, Config, Dispatcher, Entry, Placement, Progress, Queue};

#[derive(Clone, Copy)]
enum Step {
    End(RunClass),
    RetryAfter(RunClass, u64),
    /// Never ends and writes nothing.
    Hang,
}

/// The faked attempt function: each attempt takes the next step, or succeeds when none is left.
#[derive(Default)]
struct Fake {
    steps: Mutex<VecDeque<Step>>,
    seen: Mutex<Vec<AttemptRequest>>,
    publish_fails: bool,
    sandbox: Mutex<bool>,
}

impl Fake {
    fn with(steps: &[Step]) -> Self {
        Self {
            steps: Mutex::new(steps.iter().copied().collect()),
            ..Self::default()
        }
    }
}

#[async_trait]
impl Attempt for Fake {
    fn place(&self, _: &Task, lane: Option<&str>) -> Option<Placement> {
        Some(Placement {
            lane: lane.unwrap_or("first").into(),
            provider: Some("local".into()),
        })
    }

    async fn run(&self, request: AttemptRequest, progress: Progress) -> Judgement {
        self.seen.lock().unwrap().push(request);
        let step = self.steps.lock().unwrap().pop_front();
        let (class, retry_after_secs) = match step.unwrap_or(Step::End(RunClass::Ok)) {
            Step::End(class) => (class, None),
            Step::RetryAfter(class, secs) => (class, Some(secs)),
            Step::Hang => std::future::pending().await,
        };
        progress.verifying();
        Judgement {
            class,
            report: class.as_str().into(),
            usage: Usage::default(),
            denied_tool_calls: 0,
            warnings: Vec::new(),
            retry_after_secs,
        }
    }

    async fn publish(&self, _: &AttemptRequest) -> anyhow::Result<()> {
        anyhow::ensure!(!self.publish_fails, "no remote");
        Ok(())
    }

    fn fallback(&self, _: &Task, class: RunClass, lane: &str, tried: &BTreeSet<String>) -> Option<Fallback> {
        Some(match (lane, class) {
            ("first", _) if !tried.contains("second") => Fallback::Run {
                lane: "second".into(),
                instead_of: lane.into(),
            },
            (_, RunClass::Quota) => Fallback::Wait,
            _ => Fallback::Fail,
        })
    }

    async fn sandbox_ready(&self) -> bool {
        *self.sandbox.lock().unwrap()
    }
}

fn task(id: &str, scope: &[&str]) -> Task {
    serde_json::from_value(serde_json::json!({
        "id": id, "idempotency_key": format!("key-{id}"), "project": "p", "brief": "do it",
        "data_class": "working", "scope": scope,
    }))
    .unwrap()
}

fn config() -> Config {
    Config {
        backoff: Duration::ZERO,
        ..Config::default()
    }
}

struct Rig {
    _home: tempfile::TempDir,
    queue: Arc<Queue>,
    fake: Arc<Fake>,
    dispatcher: Dispatcher<Fake>,
}

fn rig(fake: Fake, config: Config) -> Rig {
    let home = tempfile::tempdir().unwrap();
    let queue = Arc::new(Queue::open(&home.path().join("queue.db")).unwrap());
    let fake = Arc::new(fake);
    let dispatcher = Dispatcher::new(queue.clone(), fake.clone(), config);
    Rig {
        _home: home,
        queue,
        fake,
        dispatcher,
    }
}

impl Rig {
    fn entry(&self, id: &str) -> Entry {
        self.queue.get(id).unwrap().unwrap()
    }

    /// Tick until nothing more starts.
    async fn drain(&mut self) {
        while self.dispatcher.tick().await.unwrap() > 0 {
            self.dispatcher.idle().await;
        }
    }

    /// Submit one more task whose attempts take these steps, and run it as far as it goes.
    async fn end_of(&mut self, steps: &[Step]) -> Entry {
        self.fake.steps.lock().unwrap().extend(steps);
        let id = format!("t{}", self.queue.list().unwrap().len());
        self.queue.submit(task(&id, &[])).unwrap();
        self.drain().await;
        self.entry(&id)
    }
}

#[tokio::test]
async fn classes_lead_to_their_states() {
    use RunClass as C;
    use Step::End;
    let mut rig = rig(Fake::default(), config());

    let ok = rig.end_of(&[]).await;
    assert_eq!((ok.state, ok.attempts), (TaskState::Succeeded, 1));
    assert_eq!(ok.last_good_report.as_deref(), Some("ok"));
    for class in [C::Usage, C::Rejected, C::PolicyDenied] {
        assert_eq!(rig.end_of(&[End(class)]).await.state, TaskState::Failed);
    }
    for class in [C::Auth, C::Refused] {
        assert_eq!(rig.end_of(&[End(class)]).await.state, TaskState::NeedsOwner);
    }
    let retried = rig
        .end_of(&[End(C::Empty), End(C::CutShort), End(C::Interrupted)])
        .await;
    assert_eq!((retried.state, retried.attempts), (TaskState::Failed, 3));
    let timeout = rig.end_of(&[End(C::Timeout), End(C::Timeout)]).await;
    assert_eq!((timeout.state, timeout.attempts), (TaskState::NeedsOwner, 2));

    let verify = rig.end_of(&[End(C::Verify), End(C::Verify)]).await;
    assert_eq!((verify.state, verify.attempts), (TaskState::NeedsOwner, 2));
    let repair = rig.fake.seen.lock().unwrap().last().unwrap().repair.clone();
    assert_eq!(repair.as_deref(), Some("verify"));

    // Another lane first; with none left, failure.
    let moved = rig.end_of(&[End(C::Unavailable)]).await;
    assert_eq!((moved.state, moved.attempts), (TaskState::Succeeded, 1));
    assert_eq!(moved.lane.as_deref(), Some("second"));
    let none = rig.end_of(&[End(C::Unavailable), End(C::Unavailable)]).await;
    assert_eq!(none.state, TaskState::Failed);
}

#[tokio::test]
async fn retry_after_and_quota_delay_without_using_an_attempt() {
    let mut rig = rig(Fake::default(), config());
    let quota = [Step::End(RunClass::Quota), Step::RetryAfter(RunClass::Quota, 600)];
    let waiting = rig.end_of(&quota).await;
    assert_eq!(
        (waiting.state, waiting.attempts, waiting.runs),
        (TaskState::Queued, 0, 2)
    );
    let wait = (waiting.not_before.unwrap() - Utc::now()).num_seconds();
    assert!((590..=600).contains(&wait), "{wait}");

    let cut = rig.end_of(&[Step::RetryAfter(RunClass::CutShort, 600)]).await;
    assert_eq!((cut.state, cut.attempts), (TaskState::Queued, 0));
    assert!(cut.not_before.is_some());
}

#[tokio::test]
async fn slots_and_scopes_limit_what_runs_together() {
    let mut config = config();
    config.slots.per_project = 9;
    config.slots.per_lane = 9;
    config.slots.providers.insert("local".into(), 2);
    let mut rig = rig(Fake::with(&[Step::Hang; 4]), config);
    for (id, scope) in [("a", "src"), ("b", "src/x.rs"), ("c", "docs"), ("d", "other")] {
        rig.queue.submit(task(id, &[scope])).unwrap();
    }
    assert_eq!(rig.dispatcher.tick().await.unwrap(), 2);
    assert!(rig.entry("a").in_flight() && rig.entry("c").in_flight());
    assert_eq!(rig.entry("b").state, TaskState::Queued, "scope held by a");
    assert_eq!(rig.entry("d").state, TaskState::Queued, "no provider slot");

    rig.queue.cancel("a").unwrap();
    assert_eq!(rig.dispatcher.tick().await.unwrap(), 1);
    assert!(rig.entry("b").in_flight());
    assert_eq!(rig.entry("a").state, TaskState::Cancelled);
}

#[tokio::test]
async fn submitting_is_idempotent_and_dependencies_come_first() {
    let mut rig = rig(Fake::with(&[Step::End(RunClass::Rejected)]), config());
    assert_eq!(rig.queue.submit(task("a", &[])).unwrap(), "a");
    let mut again = task("other", &[]);
    again.idempotency_key = "key-a".into();
    assert_eq!(rig.queue.submit(again).unwrap(), "a");
    assert_eq!(rig.queue.list().unwrap().len(), 1);

    let mut b = task("b", &[]);
    b.deps = vec!["missing".into()];
    assert!(rig.queue.submit(b.clone()).is_err());
    b.deps = vec!["a".into()];
    rig.queue.submit(b).unwrap();
    rig.drain().await;
    rig.dispatcher.tick().await.unwrap();
    assert_eq!(rig.entry("b").state, TaskState::Blocked);

    rig.queue.requeue("a").unwrap();
    rig.drain().await;
    assert_eq!(rig.entry("b").state, TaskState::Succeeded);
    assert_eq!(rig.fake.seen.lock().unwrap().last().unwrap().task.id, "b");
}

#[tokio::test]
async fn a_missing_sandbox_blocks_until_a_probe_passes() {
    let mut rig = rig(Fake::default(), config());
    let blocked = rig.end_of(&[Step::End(RunClass::SandboxUnavailable)]).await;
    assert_eq!((blocked.state, blocked.attempts), (TaskState::Blocked, 0));
    *rig.fake.sandbox.lock().unwrap() = true;
    rig.drain().await;
    assert_eq!(rig.entry("t0").state, TaskState::Succeeded);
}

#[tokio::test]
async fn a_paused_queue_starts_nothing_and_a_failed_publish_waits_for_the_owner() {
    let fake = Fake {
        publish_fails: true,
        ..Fake::default()
    };
    let mut rig = rig(fake, config());
    rig.dispatcher.config.paused = true;
    assert_eq!(rig.end_of(&[]).await.state, TaskState::Queued);
    rig.dispatcher.config.paused = false;
    rig.drain().await;
    let entry = rig.entry("t0");
    assert_eq!(entry.state, TaskState::NeedsOwner);
    assert_eq!(entry.reason.as_deref(), Some("publishing failed: no remote"));
}

#[tokio::test]
async fn the_watchdog_stops_a_silent_attempt() {
    let config = Config {
        watchdog: Some(Duration::from_millis(30)),
        ..config()
    };
    let mut rig = rig(Fake::with(&[Step::Hang]), config);
    let entry = rig.end_of(&[]).await;
    assert_eq!((entry.state, entry.attempts, entry.runs), (TaskState::Succeeded, 2, 2));
}

#[tokio::test]
async fn a_recurring_task_comes_back_and_keeps_its_last_good_report() {
    let mut rig = rig(Fake::default(), config());
    let first = Utc::now() - TimeDelta::seconds(250);
    rig.queue.schedule(task("review", &[]), 100, first).unwrap();
    rig.drain().await;
    let entry = rig.entry("review");
    assert_eq!((entry.state, entry.attempts, entry.runs), (TaskState::Queued, 0, 1));
    // The two missed rounds are skipped.
    assert_eq!(entry.due, Some(first + TimeDelta::seconds(300)));
    assert_eq!(entry.not_before, entry.due);
    assert_eq!(entry.last_good_report.as_deref(), Some("ok"));
}

const CHILD: &str = "MM_QUEUE_TEST_CHILD";

fn short_lease() -> Config {
    Config {
        lease: Duration::from_millis(900),
        ..config()
    }
}

/// The process to be killed: does something only when the test below starts it.
#[tokio::test]
async fn child_that_holds_a_task() {
    let Some(path) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let queue = Arc::new(Queue::open(&path).unwrap());
    let mut dispatcher = Dispatcher::new(queue, Arc::new(Fake::with(&[Step::Hang])), short_lease());
    dispatcher.tick().await.unwrap();
    // Ends by itself should the parent die first.
    tokio::time::timeout(Duration::from_secs(30), dispatcher.idle())
        .await
        .ok();
}

fn wait_for(path: &Path, state: TaskState) {
    let queue = Queue::open(path).unwrap();
    let start = Instant::now();
    while queue.get("a").unwrap().unwrap().state != state {
        assert!(start.elapsed() < Duration::from_secs(20), "never {state:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test]
async fn kill_and_reopen_requeues_the_task_and_counts_an_attempt() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("queue.db");
    Queue::open(&path).unwrap().submit(task("a", &["src"])).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_that_holds_a_task"])
        .env(CHILD, &path)
        .spawn()
        .unwrap();
    wait_for(&path, TaskState::Running);

    let queue = Arc::new(Queue::open(&path).unwrap());
    let mut dispatcher = Dispatcher::new(queue.clone(), Arc::new(Fake::default()), short_lease());
    // Its holder lives and renews the lease, past the first lease's end.
    std::thread::sleep(Duration::from_millis(1300));
    let alive = dispatcher.tick().await.unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(alive, 0);

    std::thread::sleep(Duration::from_millis(1000));
    dispatcher.config.paused = true;
    dispatcher.tick().await.unwrap();
    let entry = queue.get("a").unwrap().unwrap();
    assert_eq!((entry.state, entry.attempts), (TaskState::Queued, 1));

    dispatcher.config.paused = false;
    assert_eq!(dispatcher.tick().await.unwrap(), 1);
    dispatcher.idle().await;
    let entry = queue.get("a").unwrap().unwrap();
    assert_eq!((entry.state, entry.attempts, entry.runs), (TaskState::Succeeded, 2, 2));
}
