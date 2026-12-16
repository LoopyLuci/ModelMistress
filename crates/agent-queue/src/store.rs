//! The queue on disk: one SQLite file in the hub home. Every change is committed before anything acts on it.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use mm_agent_core::class::RunClass;
use mm_agent_core::fallback::Fallback;
use mm_agent_core::task::{Target, Task, TaskState};
use mm_agent_core::traits::Judgement;
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::action::{action, Action, Counts};
use crate::dispatch::{Config, Placement};
use crate::scope::overlaps;

/// Why a task is `blocked`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// A task it depends on failed or was cancelled.
    Deps,
    Sandbox,
}

/// A task and everything the queue knows about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub task: Task,
    pub state: TaskState,
    /// Attempts used up, of `task.max_attempts`.
    pub attempts: u32,
    /// Attempts started, counted or not; the number of the latest one.
    pub runs: u32,
    pub timeouts: u32,
    pub verify_failures: u32,
    pub lane: Option<String>,
    pub provider: Option<String>,
    /// The lane a fallback chose for the next attempt.
    pub next_lane: Option<String>,
    /// Lanes a fallback has left behind.
    pub tried: BTreeSet<String>,
    pub not_before: Option<DateTime<Utc>>,
    pub blocked: Option<Blocked>,
    /// Why the task is where it is.
    pub reason: Option<String>,
    pub report: Option<String>,
    /// The report of the latest successful attempt; a recurring task keeps it through later failures.
    pub last_good_report: Option<String>,
    /// What verification printed, for the repair attempt.
    pub repair: Option<String>,
    pub denied_tool_calls: u32,
    pub warnings: Vec<String>,
    /// The interval of a recurring task, and the time its current round was due.
    pub every_secs: Option<u64>,
    pub due: Option<DateTime<Utc>>,
    lease_owner: Option<String>,
    lease_until: Option<DateTime<Utc>>,
}

impl Entry {
    fn new(task: Task) -> Self {
        Self {
            task,
            state: TaskState::Queued,
            attempts: 0,
            runs: 0,
            timeouts: 0,
            verify_failures: 0,
            lane: None,
            provider: None,
            next_lane: None,
            tried: BTreeSet::new(),
            not_before: None,
            blocked: None,
            reason: None,
            report: None,
            last_good_report: None,
            repair: None,
            denied_tool_calls: 0,
            warnings: Vec::new(),
            every_secs: None,
            due: None,
            lease_owner: None,
            lease_until: None,
        }
    }

    /// Whether the task occupies a slot and holds its write scope.
    pub fn in_flight(&self) -> bool {
        use TaskState::*;
        matches!(self.state, Leased | Running | Verifying | Publishing)
    }

    fn held_by(&self, holder: &str) -> bool {
        self.in_flight() && self.lease_owner.as_deref() == Some(holder)
    }

    /// Stop in `state`; a recurring task that succeeded or failed is queued for its next round instead.
    fn end(&mut self, state: TaskState, reason: impl Into<String>, now: DateTime<Utc>) {
        self.state = state;
        self.reason = Some(reason.into()).filter(|r| !r.is_empty());
        let (Some(every), Some(due)) = (self.every_secs, self.due) else {
            return;
        };
        if matches!(state, TaskState::Succeeded | TaskState::Failed) {
            // Rounds missed while the machine was off are skipped, not replayed.
            let every = every as i64;
            let passed = (now - due).num_seconds().max(0) / every;
            let next = due + TimeDelta::seconds(every * (passed + 1));
            self.fresh();
            (self.due, self.not_before) = (Some(next), Some(next));
        }
    }

    /// Back to `queued` with every attempt available again.
    fn fresh(&mut self) {
        self.state = TaskState::Queued;
        (self.attempts, self.timeouts, self.verify_failures) = (0, 0, 0);
        (self.next_lane, self.repair, self.blocked, self.not_before) = (None, None, None, None);
        self.tried.clear();
    }

    fn wait(&mut self, why: &str, until: Option<DateTime<Utc>>) {
        self.state = TaskState::Queued;
        self.reason = Some(why.into());
        self.not_before = until;
    }

    /// Queued again if the attempts allow it, otherwise failed.
    fn retry(&mut self, why: &str, delay: Option<Duration>, now: DateTime<Utc>) {
        if self.attempts >= self.task.max_attempts {
            self.end(TaskState::Failed, format!("{why}: no attempts left"), now);
        } else {
            self.wait(why, delay.map(|d| after(now, d)));
        }
    }
}

fn after(now: DateTime<Utc>, delay: Duration) -> DateTime<Utc> {
    TimeDelta::from_std(delay)
        .ok()
        .and_then(|delay| now.checked_add_signed(delay))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error("queue database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("queue record: {0}")]
    Record(#[from] serde_json::Error),
    #[error("{0}")]
    Refused(String),
}

type Result<T> = std::result::Result<T, QueueError>;

fn refused<T>(why: impl Into<String>) -> Result<T> {
    Err(QueueError::Refused(why.into()))
}

pub struct Queue {
    db: Mutex<Connection>,
}

impl Queue {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS tasks (
                 id TEXT PRIMARY KEY, key TEXT NOT NULL UNIQUE, final INTEGER NOT NULL, entry TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS tasks_final ON tasks(final);",
        )?;
        Ok(Self { db: Mutex::new(db) })
    }

    fn db(&self) -> MutexGuard<'_, Connection> {
        // Every write is a transaction, so a panic elsewhere leaves nothing half done.
        self.db.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write<T>(&self, change: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.db();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = change(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Queue a task and return its id. A known idempotency key returns the task that has it.
    pub fn submit(&self, task: Task) -> Result<String> {
        self.insert(Entry::new(task))
    }

    /// Queue a recurring task: due at `first`, then every `every_secs` after that.
    pub fn schedule(&self, task: Task, every_secs: u64, first: DateTime<Utc>) -> Result<String> {
        if every_secs == 0 || every_secs > u64::from(u32::MAX) {
            return refused("a schedule needs an interval of at least a second");
        }
        let mut entry = Entry::new(task);
        (entry.every_secs, entry.due, entry.not_before) = (Some(every_secs), Some(first), Some(first));
        self.insert(entry)
    }

    fn insert(&self, entry: Entry) -> Result<String> {
        let task = &entry.task;
        if task.target != Target::Local {
            return refused("a cluster task belongs to the cluster's queue");
        }
        if task.max_attempts == 0 {
            return refused("a task needs at least one attempt");
        }
        self.write(|tx| {
            let known: Option<String> = tx
                .query_row("SELECT id FROM tasks WHERE key = ?1", [&task.idempotency_key], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(id) = known {
                return Ok(id);
            }
            if load(tx, &task.id)?.is_some() {
                return refused(format!("task id {} is taken", task.id));
            }
            // Dependencies must exist already, so they cannot form a cycle.
            for dep in &task.deps {
                match load(tx, dep)? {
                    None => return refused(format!("unknown dependency {dep}")),
                    Some(dep) if dep.every_secs.is_some() => {
                        return refused("a recurring task cannot be a dependency");
                    }
                    Some(_) => {}
                }
            }
            save(tx, &entry)?;
            Ok(task.id.clone())
        })
    }

    pub fn get(&self, id: &str) -> Result<Option<Entry>> {
        load(&self.db(), id)
    }

    /// Every task, oldest first.
    pub fn list(&self) -> Result<Vec<Entry>> {
        select(&self.db(), "SELECT entry FROM tasks ORDER BY rowid")
    }

    fn change(&self, id: &str, edit: impl FnOnce(&mut Entry) -> Result<()>) -> Result<()> {
        self.write(|tx| {
            let Some(mut entry) = load(tx, id)? else {
                return refused(format!("unknown task {id}"));
            };
            edit(&mut entry)?;
            save(tx, &entry)
        })
    }

    /// Cancel a task that has not finished. A running attempt is stopped at its dispatcher's next heartbeat.
    pub fn cancel(&self, id: &str) -> Result<()> {
        self.change(id, |entry| {
            if entry.state.is_final() || entry.state == TaskState::Publishing {
                return refused("the task has finished or is being published");
            }
            entry.state = TaskState::Cancelled;
            (entry.lease_owner, entry.lease_until) = (None, None);
            Ok(())
        })
    }

    /// The owner's "try again": a waiting or stopped task goes back to the queue with all its attempts.
    pub fn requeue(&self, id: &str) -> Result<()> {
        self.change(id, |entry| {
            if entry.in_flight() || entry.state == TaskState::Succeeded {
                return refused("only a waiting or stopped task can be queued again");
            }
            entry.fresh();
            entry.reason = None;
            Ok(())
        })
    }

    /// Requeue what a gone process held, and move tasks into and out of `blocked`.
    pub(crate) fn settle(&self, me: &str, sandbox_ready: bool, now: DateTime<Utc>) -> Result<()> {
        self.write(|tx| {
            for mut entry in open_entries(tx)? {
                let gone =
                    entry.in_flight() && !entry.held_by(me) && entry.lease_until.is_none_or(|until| until <= now);
                if gone {
                    (entry.lease_owner, entry.lease_until) = (None, None);
                    entry.attempts += 1;
                    if entry.state == TaskState::Publishing {
                        // What reached the remote is unknown, and a second attempt would not be the same commit.
                        entry.end(TaskState::NeedsOwner, "publishing was interrupted", now);
                    } else {
                        entry.retry("the process running it is gone", None, now);
                    }
                } else if entry.blocked == Some(Blocked::Sandbox) && sandbox_ready {
                    (entry.state, entry.blocked) = (TaskState::Queued, None);
                } else if entry.state == TaskState::Queued || entry.blocked == Some(Blocked::Deps) {
                    let mut dead = None;
                    for id in &entry.task.deps {
                        let state = load(tx, id)?.map(|dep| dep.state);
                        if matches!(state, None | Some(TaskState::Failed | TaskState::Cancelled)) {
                            dead = Some(format!("dependency {id} did not succeed"));
                        }
                    }
                    if let Some(why) = dead {
                        (entry.state, entry.blocked) = (TaskState::Blocked, Some(Blocked::Deps));
                        entry.reason = Some(why);
                    } else if entry.blocked.is_some() {
                        (entry.state, entry.blocked, entry.reason) = (TaskState::Queued, None, None);
                    } else {
                        continue;
                    }
                } else {
                    continue;
                }
                save(tx, &entry)?;
            }
            Ok(())
        })
    }

    pub(crate) fn any_awaits_sandbox(&self) -> Result<bool> {
        Ok(open_entries(&self.db())?
            .iter()
            .any(|e| e.blocked == Some(Blocked::Sandbox)))
    }

    /// Lease every task that is due and has a free slot and a free scope, oldest first.
    pub(crate) fn lease(
        &self,
        me: &str,
        config: &Config,
        place: impl Fn(&Task, Option<&str>) -> Option<Placement>,
        now: DateTime<Utc>,
    ) -> Result<Vec<Entry>> {
        self.write(|tx| {
            let (mut held, waiting): (Vec<Entry>, Vec<Entry>) =
                open_entries(tx)?.into_iter().partition(Entry::in_flight);
            let mut leased = Vec::new();
            'next: for mut entry in waiting {
                if entry.state != TaskState::Queued || entry.not_before.is_some_and(|at| at > now) {
                    continue;
                }
                for id in &entry.task.deps {
                    if load(tx, id)?.is_none_or(|dep| dep.state != TaskState::Succeeded) {
                        continue 'next;
                    }
                }
                let Some(placement) = place(&entry.task, entry.next_lane.as_deref()) else {
                    entry.end(TaskState::Failed, "no eligible lane", now);
                    save(tx, &entry)?;
                    continue;
                };
                if !fits(&config.slots, &held, &entry.task, &placement) {
                    continue;
                }
                entry.state = TaskState::Leased;
                entry.runs += 1;
                (entry.lane, entry.provider) = (Some(placement.lane), placement.provider);
                (entry.not_before, entry.reason) = (None, None);
                (entry.lease_owner, entry.lease_until) = (Some(me.into()), Some(after(now, config.lease)));
                save(tx, &entry)?;
                held.push(entry.clone());
                leased.push(entry);
            }
            Ok(leased)
        })
    }

    /// Renew the lease and move to `state` if one is given. `false`: the task is no longer this holder's.
    pub(crate) fn beat(&self, id: &str, me: &str, state: Option<TaskState>, lease: Duration) -> Result<bool> {
        self.write(|tx| {
            let Some(mut entry) = load(tx, id)?.filter(|e| e.held_by(me)) else {
                return Ok(false);
            };
            entry.state = state.unwrap_or(entry.state);
            entry.lease_until = Some(after(Utc::now(), lease));
            save(tx, &entry)?;
            Ok(true)
        })
    }

    /// Apply the class-to-action table to an attempt that ended. Ignored when the task is no longer this holder's.
    /// A judgement of class `ok` means the publish has succeeded too.
    pub(crate) fn finish(
        &self,
        id: &str,
        me: &str,
        judgement: Judgement,
        fallback: Option<Fallback>,
        config: &Config,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.write(|tx| {
            let Some(mut entry) = load(tx, id)?.filter(|e| e.held_by(me)) else {
                return Ok(());
            };
            (entry.lease_owner, entry.lease_until) = (None, None);
            apply(&mut entry, judgement, fallback, config, now);
            save(tx, &entry)
        })
    }

    /// Publishing failed: the work is done, and only the owner can decide what to do with it.
    pub(crate) fn publish_failed(&self, id: &str, me: &str, why: String, report: String) -> Result<()> {
        self.change(id, |entry| {
            if entry.held_by(me) {
                (entry.lease_owner, entry.lease_until) = (None, None);
                entry.attempts += 1;
                entry.report = Some(report);
                entry.end(TaskState::NeedsOwner, format!("publishing failed: {why}"), Utc::now());
            }
            Ok(())
        })
    }
}

/// Whether the global, lane, project and provider slots and the write scope all allow one more.
fn fits(slots: &crate::Slots, held: &[Entry], task: &Task, placement: &Placement) -> bool {
    let project: Vec<&Entry> = held.iter().filter(|h| h.task.project == task.project).collect();
    let lane = held
        .iter()
        .filter(|h| h.lane.as_deref() == Some(&placement.lane))
        .count();
    let provider_full = placement.provider.as_deref().is_some_and(|p| {
        let used = held.iter().filter(|h| h.provider.as_deref() == Some(p)).count();
        used >= slots.provider(p)
    });
    held.len() < slots.global
        && lane < slots.lane(&placement.lane)
        && project.len() < slots.project(&task.project)
        && !provider_full
        && !project.iter().any(|h| overlaps(&h.task.scope, &task.scope))
}

fn apply(entry: &mut Entry, judgement: Judgement, fallback: Option<Fallback>, config: &Config, now: DateTime<Utc>) {
    let class = judgement.class;
    let why = class.as_str();
    let wait = judgement.retry_after_secs.map(Duration::from_secs);
    let act = action(
        class,
        Counts {
            timeouts: entry.timeouts,
            verify_failures: entry.verify_failures,
        },
    );
    entry.report = Some(judgement.report.clone());
    entry.denied_tool_calls = judgement.denied_tool_calls;
    entry.warnings = judgement.warnings;
    entry.next_lane = None;
    // A provider that says when to come back delays the task without using an attempt.
    let free = matches!(act, Action::Fallback | Action::AwaitSandbox)
        || (wait.is_some() && matches!(act, Action::Retry | Action::Backoff));
    if !free {
        entry.attempts += 1;
    }
    if class == RunClass::Timeout {
        entry.timeouts += 1;
    }
    match act {
        Action::Publish => {
            entry.last_good_report = Some(judgement.report);
            entry.end(TaskState::Succeeded, "", now);
        }
        Action::Fail => entry.end(TaskState::Failed, why, now),
        Action::NeedsOwner => entry.end(TaskState::NeedsOwner, why, now),
        Action::Retry if free => entry.wait(why, wait.map(|d| after(now, d))),
        Action::Retry => entry.retry(why, None, now),
        Action::Backoff if free => entry.wait(why, wait.map(|d| after(now, d))),
        Action::Backoff => {
            let doubled = 2u32.saturating_pow(entry.attempts.saturating_sub(1));
            let delay = config.backoff.saturating_mul(doubled).min(config.backoff_max);
            entry.retry(why, Some(delay), now);
        }
        // Without an attempt left for the repair, the owner decides.
        Action::Repair if entry.attempts >= entry.task.max_attempts => entry.end(TaskState::NeedsOwner, why, now),
        Action::Repair => {
            entry.verify_failures += 1;
            entry.repair = Some(judgement.report);
            entry.wait(why, wait.map(|d| after(now, d)));
        }
        Action::Fallback => match fallback {
            Some(Fallback::Run { lane, .. }) => {
                entry.tried.extend(entry.lane.clone());
                entry.next_lane = Some(lane);
                entry.wait(why, None);
            }
            other => {
                let quota = class == RunClass::Quota && other != Some(Fallback::Fail);
                match wait.or(quota.then_some(config.quota_wait)) {
                    Some(delay) => {
                        entry.tried.clear();
                        entry.wait(why, Some(after(now, delay)));
                    }
                    None => entry.end(TaskState::Failed, why, now),
                }
            }
        },
        Action::AwaitSandbox => {
            (entry.state, entry.blocked) = (TaskState::Blocked, Some(Blocked::Sandbox));
            entry.reason = Some(why.into());
        }
    }
}

fn load(db: &Connection, id: &str) -> Result<Option<Entry>> {
    let text: Option<String> = db
        .query_row("SELECT entry FROM tasks WHERE id = ?1", [id], |r| r.get(0))
        .optional()?;
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

fn select(db: &Connection, sql: &str) -> Result<Vec<Entry>> {
    let mut statement = db.prepare(sql)?;
    let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
    rows.map(|text| Ok(serde_json::from_str(&text?)?)).collect()
}

fn open_entries(db: &Connection) -> Result<Vec<Entry>> {
    select(db, "SELECT entry FROM tasks WHERE final = 0 ORDER BY rowid")
}

/// An upsert, so a task keeps its place (`rowid`) in the queue.
fn save(db: &Connection, entry: &Entry) -> Result<()> {
    db.execute(
        "INSERT INTO tasks (id, key, final, entry) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO UPDATE SET final = excluded.final, entry = excluded.entry",
        params![
            entry.task.id,
            entry.task.idempotency_key,
            entry.state.is_final(),
            serde_json::to_string(entry)?
        ],
    )?;
    Ok(())
}
