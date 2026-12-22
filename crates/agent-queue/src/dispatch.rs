//! The dispatcher: takes due tasks within the slot limits and supervises one attempt for each.

// async-trait marks the methods it rewrites `#[must_use]`, on return types that already are.
#![allow(clippy::double_must_use)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use mm_agent_core::class::RunClass;
use mm_agent_core::fallback::Fallback;
use mm_agent_core::record::Usage;
use mm_agent_core::task::{Task, TaskState};
use mm_agent_core::traits::Judgement;
use tokio::task::JoinSet;
use tokio::time::{interval_at, Instant, MissedTickBehavior};

use crate::store::{Entry, Queue, QueueError};

/// Where an attempt would run: what the lane and provider limits are counted against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub lane: String,
    pub provider: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AttemptRequest {
    pub task: Task,
    /// Counted from 1.
    pub attempt: u32,
    pub placement: Placement,
    /// What verification printed, when this is the repair attempt.
    pub repair: Option<String>,
}

/// How an attempt tells the queue that it is alive.
#[derive(Clone, Default)]
pub struct Progress {
    output: Arc<AtomicU64>,
    verifying: Arc<AtomicBool>,
}

impl Progress {
    /// The agent wrote this many more bytes.
    pub fn output(&self, bytes: u64) {
        self.output.fetch_add(bytes, Ordering::Relaxed);
    }

    /// The agent has ended and verification is running; the output watchdog stops watching.
    pub fn verifying(&self) {
        self.verifying.store(true, Ordering::Relaxed);
    }
}

/// The attempt function and what the queue needs to know around it.
///
/// The dispatcher stops an attempt (watchdog, cancel, shutdown) by dropping its future, so dropping it must end
/// the processes it started.
#[async_trait]
pub trait Attempt: Send + Sync + 'static {
    /// The lane and provider for a task; `lane` is the choice of an earlier fallback. `None`: no lane may run it.
    fn place(&self, task: &Task, lane: Option<&str>) -> Option<Placement>;

    /// One attempt, verification included.
    async fn run(&self, request: AttemptRequest, progress: Progress) -> Judgement;

    /// Publish a verified attempt.
    async fn publish(&self, request: &AttemptRequest) -> anyhow::Result<()>;

    /// The fallback for `quota` or `unavailable` ([`mm_agent_core::fallback::Fallbacks::next`]).
    fn fallback(&self, task: &Task, class: RunClass, lane: &str, tried: &BTreeSet<String>) -> Option<Fallback>;

    /// Whether a sandbox probe passes now. Asked only while a task is blocked on it.
    async fn sandbox_ready(&self) -> bool;
}

/// How many tasks may be in flight: overall, and per lane, project and provider.
#[derive(Debug, Clone)]
pub struct Slots {
    pub global: usize,
    pub per_lane: usize,
    pub per_project: usize,
    pub per_provider: usize,
    /// Named limits that replace the defaults above.
    pub lanes: BTreeMap<String, usize>,
    pub projects: BTreeMap<String, usize>,
    pub providers: BTreeMap<String, usize>,
}

impl Default for Slots {
    fn default() -> Self {
        Self {
            global: 4,
            per_lane: 2,
            per_project: 2,
            per_provider: 4,
            lanes: BTreeMap::new(),
            projects: BTreeMap::new(),
            providers: BTreeMap::new(),
        }
    }
}

impl Slots {
    pub(crate) fn lane(&self, id: &str) -> usize {
        self.lanes.get(id).copied().unwrap_or(self.per_lane)
    }

    pub(crate) fn project(&self, id: &str) -> usize {
        self.projects.get(id).copied().unwrap_or(self.per_project)
    }

    pub(crate) fn provider(&self, id: &str) -> usize {
        self.providers.get(id).copied().unwrap_or(self.per_provider)
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub paused: bool,
    pub slots: Slots,
    /// How long a lease lasts without a heartbeat; heartbeats come three times as often.
    pub lease: Duration,
    /// How often output growth is checked; two checks without any stop the attempt. `None`: no watchdog.
    pub watchdog: Option<Duration>,
    /// The first delay after `empty`; it doubles up to `backoff_max`.
    pub backoff: Duration,
    pub backoff_max: Duration,
    /// The wait for a quota whose reset time the provider did not give.
    pub quota_wait: Duration,
    /// How often [`Dispatcher::run`] looks at the queue.
    pub poll: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            paused: false,
            slots: Slots::default(),
            lease: Duration::from_secs(60),
            watchdog: Some(Duration::from_secs(300)),
            backoff: Duration::from_secs(30),
            backoff_max: Duration::from_secs(1800),
            quota_wait: Duration::from_secs(3600),
            poll: Duration::from_secs(2),
        }
    }
}

/// Runs the tasks of one queue. Dropping it stops its attempts; their leases then run out.
pub struct Dispatcher<A: Attempt> {
    queue: Arc<Queue>,
    attempt: Arc<A>,
    /// Who holds this dispatcher's leases.
    id: String,
    pub config: Config,
    running: JoinSet<()>,
}

impl<A: Attempt> Dispatcher<A> {
    pub fn new(queue: Arc<Queue>, attempt: Arc<A>, config: Config) -> Self {
        Self {
            queue,
            attempt,
            id: uuid::Uuid::new_v4().to_string(),
            config,
            running: JoinSet::new(),
        }
    }

    /// Recover, unblock, and start whatever may start now. Returns how many attempts it started.
    pub async fn tick(&mut self) -> Result<usize, QueueError> {
        while let Some(done) = self.running.try_join_next() {
            if let Err(error) = done {
                // Its heartbeat stopped with it, so the lease runs out and the task is recovered.
                tracing::error!(%error, "an attempt crashed");
                // A new name, so this dispatcher may recover that lease; the other attempts are stopped with it.
                self.id = uuid::Uuid::new_v4().to_string();
                self.running.abort_all();
            }
        }
        let ready = self.queue.any_awaits_sandbox()? && self.attempt.sandbox_ready().await;
        self.queue.settle(&self.id, ready, Utc::now())?;
        if self.config.paused {
            return Ok(0);
        }
        let attempt = self.attempt.clone();
        let place = |task: &Task, lane: Option<&str>| attempt.place(task, lane);
        let leased = self.queue.lease(&self.id, &self.config, place, Utc::now())?;
        let started = leased.len();
        for entry in leased {
            let (queue, attempt) = (self.queue.clone(), self.attempt.clone());
            let (id, config) = (self.id.clone(), self.config.clone());
            self.running.spawn(async move {
                if let Err(error) = drive(&queue, &*attempt, &id, &config, entry).await {
                    tracing::error!(%error, "the queue could not record an attempt");
                }
            });
        }
        Ok(started)
    }

    /// Wait until the attempts started so far have ended.
    pub async fn idle(&mut self) {
        while self.running.join_next().await.is_some() {}
    }

    pub async fn run(&mut self) -> Result<(), QueueError> {
        loop {
            self.tick().await?;
            tokio::time::sleep(self.config.poll).await;
        }
    }
}

/// Run `work` while renewing the lease. `None`: the task was taken from this holder, and `work` was dropped.
async fn held<T>(
    queue: &Queue,
    id: &str,
    me: &str,
    lease: Duration,
    work: impl Future<Output = T>,
) -> Result<Option<T>, QueueError> {
    tokio::pin!(work);
    let every = (lease / 3).max(Duration::from_millis(1));
    let mut beat = interval_at(Instant::now() + every, every);
    beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            done = &mut work => return Ok(Some(done)),
            _ = beat.tick() => {
                if !queue.beat(id, me, None, lease)? {
                    return Ok(None);
                }
            }
        }
    }
}

/// The attempt, stopped by the watchdog when its output stops growing.
async fn watched<A: Attempt>(
    queue: &Queue,
    attempt: &A,
    me: &str,
    config: &Config,
    request: AttemptRequest,
) -> Result<Judgement, QueueError> {
    let progress = Progress::default();
    let id = request.task.id.clone();
    let work = attempt.run(request, progress.clone());
    tokio::pin!(work);
    let every = config.watchdog.unwrap_or(Duration::from_secs(3600));
    let mut check = interval_at(Instant::now() + every, every);
    let mut look = tokio::time::interval(Duration::from_millis(100));
    let (mut seen, mut still, mut verifying) = (0, 0, false);
    loop {
        tokio::select! {
            done = &mut work => return Ok(done),
            _ = look.tick(), if !verifying => {
                if progress.verifying.load(Ordering::Relaxed) {
                    verifying = true;
                    queue.beat(&id, me, Some(TaskState::Verifying), config.lease)?;
                }
            }
            _ = check.tick(), if config.watchdog.is_some() && !verifying => {
                let now = progress.output.load(Ordering::Relaxed);
                still = if now > seen { 0 } else { still + 1 };
                seen = now;
                if still == 2 && !progress.verifying.load(Ordering::Relaxed) {
                    return Ok(Judgement {
                        class: RunClass::NoOutput,
                        report: "stopped by the watchdog: no output".into(),
                        usage: Usage::default(),
                        denied_tool_calls: 0,
                        warnings: Vec::new(),
                        retry_after_secs: None,
                    });
                }
            }
        }
    }
}

/// One leased task, from `running` to where the table sends it.
async fn drive<A: Attempt>(
    queue: &Queue,
    attempt: &A,
    me: &str,
    config: &Config,
    entry: Entry,
) -> Result<(), QueueError> {
    let id = entry.task.id.clone();
    if !queue.beat(&id, me, Some(TaskState::Running), config.lease)? {
        return Ok(());
    }
    let request = AttemptRequest {
        task: entry.task.clone(),
        attempt: entry.runs,
        placement: Placement {
            lane: entry.lane.clone().unwrap_or_default(),
            provider: entry.provider.clone(),
        },
        repair: entry.repair.clone(),
    };
    let work = watched(queue, attempt, me, config, request.clone());
    let Some(judgement) = held(queue, &id, me, config.lease, work).await? else {
        return Ok(());
    };
    let judgement = judgement?;
    if judgement.class == RunClass::Ok {
        if !queue.beat(&id, me, Some(TaskState::Publishing), config.lease)? {
            return Ok(());
        }
        match held(queue, &id, me, config.lease, attempt.publish(&request)).await? {
            None => return Ok(()),
            Some(Err(error)) => {
                return queue.publish_failed(&id, me, format!("{error:#}"), judgement.report);
            }
            Some(Ok(())) => {}
        }
    }
    let fallback = attempt.fallback(&entry.task, judgement.class, &request.placement.lane, &entry.tried);
    queue.finish(&id, me, judgement, fallback, config, Utc::now())
}
