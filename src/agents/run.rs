//! A run: one prompt given to one agent program, running as an ACP server in a child process. Its events are written to
//! `<home>/agent-runs/<id>/events.jsonl` as they arrive, and its record (`run.json`) is rewritten when its state changes.
//! A run that was going when the hub stopped is marked `lost` on the next start: its events stay on disk.
//!
//! The owner's calls read and change runs through `Agents` (see `mod.rs`). The task that drives one run is `drive`.

use super::acp::{choose, outcome, parse_line, Conn, Incoming, Reply, Want, METHOD_NOT_FOUND, PROTOCOL_VERSION};
use super::kinds::{self, Kind, Served};
use crate::engine::Fail;
use crate::forge::runner::{pump_lines, spawn_with, Cmd};
use crate::hosting::Quotas;
use crate::hub::{call_boxed, Hub};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Notify};

pub const DIR: &str = "agent-runs";
const RECORD: &str = "run.json";
const EVENTS: &str = "events.jsonl";
const STDERR: &str = "stderr.log";
/// Runs that may be going at once. A ninth call waits for one to finish.
pub const MAX_ACTIVE: usize = 4;
pub const MAX_PROMPT_CHARS: usize = 200_000;
const DEFAULT_MINUTES: u64 = 30;
const MAX_MINUTES: u64 = 480;
/// The agent's own options a run may set (`config`), and how long a value may be.
const MAX_CONFIG: usize = 8;
const MAX_CONFIG_VALUE: usize = 128;
/// The stderr file stops growing at this size; the rest is dropped.
const STDERR_CAP: u64 = 1 << 20;
/// An event's raw payload larger than this is kept as a preview only.
const RAW_CAP: usize = 16 * 1024;
/// How much of the answer `agent get` returns: the end of it, when it is longer.
const ANSWER_TAIL: usize = 64 * 1024;
const STOP_GRACE: Duration = Duration::from_secs(15);
/// How long one setup request may take, at most: the run's time limit ends the wait sooner. A cold Hermes start installs
/// its Python packages first, which takes minutes.
const SETUP_REQUEST: Duration = Duration::from_secs(900);
/// Streamed text is collected into one event up to this size, or for this long (see `Live::chunk`).
const CHUNK_CAP: usize = 4 * 1024;
const CHUNK_AGE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Starting,
    Running,
    Stopping,
    Done,
    Cancelled,
    Failed,
    /// The hub stopped while the run was going.
    Lost,
}

impl State {
    pub fn active(self) -> bool {
        matches!(self, State::Starting | State::Running | State::Stopping)
    }
}

/// What happens to a permission request the owner does not answer in person.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Approval {
    /// Wait for `agent respond`.
    Ask,
    /// Refuse every request.
    Deny,
    /// Allow every request, once each.
    Allow,
}

impl Approval {
    pub fn parse(name: &str) -> Result<Approval, Fail> {
        match name {
            "ask" => Ok(Approval::Ask),
            "deny" => Ok(Approval::Deny),
            "allow" => Ok(Approval::Allow),
            other => Err(Fail::invalid(format!("approval is ask, deny or allow, not {other}"))),
        }
    }
}

/// A run's record: what was asked, and where it is. Written to `run.json`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    pub agent: Kind,
    pub state: State,
    pub prompt: String,
    pub cwd: String,
    pub approval: Approval,
    pub max_minutes: u64,
    /// The hub's model the agent is served (the peer key only allows this one), or None for the agent's own setup.
    pub served_model: Option<String>,
    /// The agent's own model, when one was asked for.
    pub model: Option<String>,
    /// The agent's own options set before the prompt (`reasoning_effort` and the like), by id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, String>,
    pub created: i64,
    pub updated: i64,
    pub finished: Option<i64>,
    pub session_id: Option<String>,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    /// The peer key a served run used. Its id, never its secret; the key is revoked when the run ends.
    pub key_id: Option<String>,
    pub pid: Option<u32>,
}

/// The answer to a permission request.
#[derive(Debug)]
pub enum Answer {
    Option(String),
    Cancelled,
}

/// A permission request waiting for the owner.
pub struct Pending {
    pub title: String,
    pub tool_kind: Option<String>,
    pub options: Vec<Value>,
    pub since: i64,
    pub answer: Option<oneshot::Sender<Answer>>,
}

/// What a run needs to start, worked out by `start` before the task is spawned.
pub struct Plan {
    pub kind: Kind,
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Extra environment for the agent (the served settings are added when the run starts; see `converse_with_child`).
    pub env: Vec<(String, String)>,
    /// The run's folder, where a served agent's own settings are written.
    pub run_dir: PathBuf,
    /// The hub model the agent is served, with its peer key. None for the agent's own setup.
    pub served: Option<Served>,
    pub cwd: PathBuf,
    pub prompt: String,
    pub approval: Approval,
    pub max_minutes: u64,
    pub served_model: Option<String>,
    pub native_model: Option<String>,
    pub config: Vec<(String, String)>,
}

/// A run this process holds: its record, its event file, and the controls the owner's calls use.
pub struct Live {
    pub id: String,
    pub dir: PathBuf,
    record: Mutex<Record>,
    /// The next sequence number, the open events file and the text chunk being collected, under one lock so the file's
    /// order is the sequence.
    events: Mutex<Events>,
    stop_requested: AtomicBool,
    timed_out: AtomicBool,
    wake: Notify,
    approval: Mutex<Option<Pending>>,
}

/// The writing state of a run's events.
#[derive(Default)]
struct Events {
    next: u64,
    file: Option<std::fs::File>,
    chunk: Option<Chunk>,
}

/// Text the agent streams a few characters at a time (its answer, its thoughts). Consecutive chunks of one kind become
/// one event: see `Live::chunk` for when it is written.
struct Chunk {
    kind: String,
    text: String,
    at: i64,
    started: std::time::Instant,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// A raw payload, kept whole when it is small and as a preview when it is not.
fn cap_raw(v: Value) -> Value {
    let text = v.to_string();
    if text.len() <= RAW_CAP {
        return v;
    }
    let preview: String = text.chars().take(2000).collect();
    json!({"truncated": true, "bytes": text.len(), "preview": preview})
}

impl Live {
    /// A run's folder, its record written, and its event file open for appending.
    pub fn open(dir: PathBuf, record: Record) -> Result<Live, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("the run folder cannot be made: {e}"))?;
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(EVENTS))
            .map_err(|e| format!("the run's events cannot be written: {e}"))?;
        let seq = count_events(&dir.join(EVENTS));
        let live = Live {
            id: record.id.clone(),
            dir,
            record: Mutex::new(record),
            events: Mutex::new(Events {
                next: seq,
                file: Some(file),
                chunk: None,
            }),
            stop_requested: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            wake: Notify::new(),
            approval: Mutex::new(None),
        };
        live.save()?;
        Ok(live)
    }

    pub fn record(&self) -> Record {
        self.record.lock().clone()
    }

    pub fn state(&self) -> State {
        self.record.lock().state
    }

    /// Writes `run.json`: a temporary file, then a rename, so a crash never leaves half a record.
    fn save(&self) -> Result<(), String> {
        let mut rec = self.record.lock();
        rec.updated = now();
        let bytes = serde_json::to_vec_pretty(&*rec).map_err(|e| e.to_string())?;
        let tmp = self.dir.join("run.json.tmp");
        std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, self.dir.join(RECORD)).map_err(|e| e.to_string())
    }

    fn update(&self, f: impl FnOnce(&mut Record)) {
        {
            let mut rec = self.record.lock();
            f(&mut rec);
        }
        if let Err(e) = self.save() {
            eprintln!("model-mistress: run {} could not be saved: {e}", self.id);
        }
    }

    pub fn set_state(&self, state: State) {
        self.update(|r| r.state = state);
    }

    /// Appends one event to the run's file, after any text chunk still being collected. A failed write is logged, not
    /// fatal: the run goes on.
    pub fn event(&self, kind: &str, text: Option<String>, raw: Option<Value>) {
        let mut guard = self.events.lock();
        self.flush_locked(&mut guard);
        self.write_locked(&mut guard, kind, text, raw, now_ms());
    }

    /// Adds streamed text to the chunk being collected of the same kind. The chunk is written as one event when the
    /// kind changes, when it reaches 4 KiB, or when `flush` finds it half a second old: a long answer takes a few
    /// events, not one per token.
    pub fn chunk(&self, kind: &str, text: &str) {
        let mut guard = self.events.lock();
        if guard.chunk.as_ref().is_some_and(|c| c.kind != kind) {
            self.flush_locked(&mut guard);
        }
        let c = guard.chunk.get_or_insert_with(|| Chunk {
            kind: kind.to_string(),
            text: String::new(),
            at: now_ms(),
            started: std::time::Instant::now(),
        });
        c.text.push_str(text);
        if c.text.len() >= CHUNK_CAP {
            self.flush_locked(&mut guard);
        }
    }

    /// Writes the chunk being collected if it is at least `CHUNK_AGE` old. Called on a timer while the run goes.
    pub fn flush_due(&self) {
        let mut guard = self.events.lock();
        if guard.chunk.as_ref().is_some_and(|c| c.started.elapsed() >= CHUNK_AGE) {
            self.flush_locked(&mut guard);
        }
    }

    /// Writes the chunk being collected, whatever its age: the turn is over.
    pub fn flush(&self) {
        let mut guard = self.events.lock();
        self.flush_locked(&mut guard);
    }

    fn flush_locked(&self, guard: &mut Events) {
        if let Some(c) = guard.chunk.take() {
            self.write_locked(guard, &c.kind, Some(c.text), None, c.at);
        }
    }

    fn write_locked(&self, guard: &mut Events, kind: &str, text: Option<String>, raw: Option<Value>, at: i64) {
        let seq = guard.next;
        guard.next += 1;
        let mut line = json!({"seq": seq, "at": at, "type": kind});
        if let Some(t) = text {
            line["text"] = json!(t);
        }
        if let Some(r) = raw {
            line["raw"] = cap_raw(r);
        }
        let mut s = line.to_string();
        s.push('\n');
        if let Some(f) = guard.file.as_mut() {
            if let Err(e) = f.write_all(s.as_bytes()) {
                eprintln!("model-mistress: run {} event could not be written: {e}", self.id);
            }
        }
    }

    /// The number of events written or on their way: the next sequence number.
    fn next_seq(&self) -> u64 {
        self.events.lock().next
    }

    /// One `session/update` from the agent: a message or thought chunk, a tool call, a plan.
    fn update_from_agent(&self, params: &Value) {
        let u = &params["update"];
        let kind = u["sessionUpdate"].as_str().unwrap_or("update");
        let text = match kind {
            "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk" => {
                u["content"]["text"].as_str().map(str::to_string)
            }
            "tool_call" | "tool_call_update" => u["title"].as_str().map(str::to_string),
            _ => None,
        };
        let is_text = matches!(
            kind,
            "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk"
        );
        if let (true, Some(t)) = (is_text, text.as_deref()) {
            self.chunk(kind, t);
            return;
        }
        self.event(kind, text, Some(u.clone()));
    }

    fn stderr_line(&self, line: &str) {
        let path = self.dir.join(STDERR);
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) >= STDERR_CAP {
            return;
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }

    fn stop_is_asked(&self) -> bool {
        self.stop_requested.load(Ordering::SeqCst)
    }

    /// Set by the owner, or by the time limit. The loop checks it between steps.
    fn ask_stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        self.wake.notify_one();
    }

    /// Refuses the permission request that is waiting, if any: the owner's stop is an answer to it.
    fn cancel_pending(&self) {
        if let Some(p) = self.approval.lock().as_mut() {
            if let Some(tx) = p.answer.take() {
                let _ = tx.send(Answer::Cancelled);
            }
        }
    }

    pub fn pending_view(&self) -> Option<Value> {
        self.approval.lock().as_ref().map(|p| {
            json!({"title": p.title, "tool_kind": p.tool_kind, "options": p.options, "since": p.since,
                   "answered": p.answer.is_none()})
        })
    }
}

/// How many events a run's file holds. The next one gets this number.
fn count_events(path: &Path) -> u64 {
    let Ok(f) = std::fs::File::open(path) else {
        return 0;
    };
    BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
        .count() as u64
}

/// The runs' folder under the hub's home. None for a hub with no home (tests): no run can be started.
#[derive(Default)]
pub struct Agents {
    dir: Option<PathBuf>,
    /// Runs this process is driving or has just finished. The folder on disk is the record of every run.
    pub live: Mutex<HashMap<String, Arc<Live>>>,
}

impl Agents {
    pub fn open(home: &Path) -> Self {
        Self {
            dir: Some(home.join(DIR)),
            live: Mutex::new(HashMap::new()),
        }
    }

    pub fn root(&self) -> Result<&Path, Fail> {
        self.dir
            .as_deref()
            .ok_or_else(|| Fail::unavailable("this hub has no home folder, so it keeps no agent runs"))
    }

    /// A run's folder. An id is ours (a letter and hex digits), so a request cannot name a path outside the runs.
    pub fn run_dir(&self, id: &str) -> Result<PathBuf, Fail> {
        if id.len() < 2 || !id.starts_with('a') || !id[1..].chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(Fail::not_found(format!("no agent run {id:?} (agent list shows them)")));
        }
        Ok(self.root()?.join(id))
    }

    /// The record of a run: from this process when it holds the run, else from its folder.
    pub fn record_of(&self, id: &str) -> Result<(Record, Option<Arc<Live>>), Fail> {
        if let Some(live) = self.live.lock().get(id).cloned() {
            return Ok((live.record(), Some(live)));
        }
        let path = self.run_dir(id)?.join(RECORD);
        let bytes = std::fs::read(&path).map_err(|_| Fail::not_found(format!("no agent run {id}")))?;
        let rec: Record = serde_json::from_slice(&bytes)
            .map_err(|e| Fail::unavailable(format!("agent run {id}: run.json cannot be read: {e}")))?;
        Ok((rec, None))
    }

    /// Runs of every kind on disk, newest first, as records.
    pub fn all_records(&self) -> Vec<Record> {
        let Some(root) = self.dir.as_deref() else {
            return Vec::new();
        };
        let mut recs: Vec<Record> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::read(e.path().join(RECORD)).ok())
            .filter_map(|b| serde_json::from_slice::<Record>(&b).ok())
            .collect();
        recs.sort_by_key(|r| std::cmp::Reverse(r.created));
        recs
    }

    pub fn active_count(&self) -> usize {
        self.live.lock().values().filter(|l| l.state().active()).count()
    }
}

/// A summary of a run for the owner: its state and progress, not its events.
pub fn view(rec: &Record, live: Option<&Arc<Live>>) -> Value {
    let events = live.map(|l| l.next_seq());
    json!({"id": rec.id, "agent": rec.agent, "state": rec.state, "prompt": rec.prompt, "cwd": rec.cwd,
           "approval": rec.approval, "max_minutes": rec.max_minutes, "served_model": rec.served_model,
           "model": rec.model, "config": rec.config, "created": rec.created, "updated": rec.updated, "finished": rec.finished,
           "session_id": rec.session_id, "stop_reason": rec.stop_reason, "error": rec.error,
           "key_id": rec.key_id, "pid": rec.pid, "events": events,
           "pending_approval": live.and_then(|l| l.pending_view())})
}

/// The `agent start` arguments, checked. Nothing is written until every check passes.
pub struct Spec {
    pub kind: Kind,
    pub prompt: String,
    pub cwd: PathBuf,
    pub approval: Approval,
    pub max_minutes: u64,
    pub served_model: Option<String>,
    pub native_model: Option<String>,
    pub config: Vec<(String, String)>,
}

/// The agent's own options to set before the prompt, as `{"id": "value"}`. An id is a plain word (letters, digits,
/// `_ . -`); a value is text of a few words at most. Whether the agent offers them is checked when the run starts.
fn parse_config(v: Option<&Value>) -> Result<Vec<(String, String)>, Fail> {
    let map = match v {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Object(m)) => m,
        Some(_) => {
            return Err(Fail::invalid(
                "config is an object from option id to value, such as {\"reasoning_effort\": \"none\"}",
            ))
        }
    };
    if map.len() > MAX_CONFIG {
        return Err(Fail::invalid(format!("config sets at most {MAX_CONFIG} options")));
    }
    map.iter()
        .map(|(id, value)| {
            let plain_id = !id.is_empty()
                && id.len() <= 64
                && id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
            let text = value
                .as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= MAX_CONFIG_VALUE && !s.chars().any(char::is_control));
            match (plain_id, text) {
                (true, Some(t)) => Ok((id.clone(), t.to_string())),
                _ => Err(Fail::invalid(format!(
                    "config {id:?} needs an id of letters, digits, _ . - and a text value"
                ))),
            }
        })
        .collect()
}

pub fn parse_spec(a: &Value) -> Result<Spec, Fail> {
    let kind = Kind::parse(a["agent"].as_str().unwrap_or(""))?;
    let prompt = a["prompt"].as_str().unwrap_or("").trim().to_string();
    if prompt.is_empty() {
        return Err(Fail::invalid("agent.start needs \"prompt\": what the agent should do"));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Err(Fail::invalid(format!(
            "a prompt is at most {MAX_PROMPT_CHARS} characters"
        )));
    }
    let cwd = PathBuf::from(a["cwd"].as_str().unwrap_or(""));
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(Fail::invalid(
            "agent.start needs \"cwd\": an existing folder, given as an absolute path",
        ));
    }
    let approval = Approval::parse(a["approval"].as_str().unwrap_or("ask"))?;
    let max_minutes = match a.get("max_minutes") {
        None | Some(Value::Null) => DEFAULT_MINUTES,
        Some(v) => v
            .as_u64()
            .filter(|m| (1..=MAX_MINUTES).contains(m))
            .ok_or_else(|| Fail::invalid(format!("max_minutes is a whole number from 1 to {MAX_MINUTES}")))?,
    };
    let text = |k: &str| {
        a.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let served_model = text("served_model");
    let native_model = text("model");
    if served_model.is_some() && native_model.is_some() {
        return Err(Fail::invalid(
            "give served_model (a model this hub serves) or model (the agent's own model), not both",
        ));
    }
    let config = parse_config(a.get("config"))?;
    Ok(Spec {
        kind,
        prompt,
        cwd,
        approval,
        max_minutes,
        served_model,
        native_model,
        config,
    })
}

/// `agent.start`: check the request, make the run's folder and peer key if the run is served, and start driving it.
/// Returns at once, with the run's summary; the answer comes through `agent.output`.
pub fn start(hub: &Hub, a: &Value) -> Result<Value, Fail> {
    let spec = parse_spec(a)?;
    let agents = &hub.agents;
    let root = agents.root()?.to_path_buf();
    // Every check that writes nothing comes first, so a refused request leaves no folder or key behind.
    if let Some(model) = spec.served_model.as_deref() {
        crate::hub::served_llama_model(hub, model)?;
    }
    if agents.active_count() >= MAX_ACTIVE {
        let mut busy = Fail::new(
            429,
            "busy",
            format!("{MAX_ACTIVE} agent runs are going already; wait for one to finish or stop one"),
        );
        busy.retry_after = Some(60);
        return Err(busy);
    }
    let program = kinds::find_program(spec.kind).ok_or_else(|| {
        Fail::unavailable(format!(
            "{} is not installed where this hub can find it: put {} on PATH, or set {} to its file",
            spec.kind.name(),
            spec.kind.name(),
            spec.kind.override_var()
        ))
    })?;
    let id = format!("a{}", uuid::Uuid::new_v4().simple());
    let dir = root.join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| Fail::unavailable(format!("the run folder cannot be made: {e}")))?;
    let mut key_id = None;
    let mut served = None;
    if let Some(model) = spec.served_model.as_deref() {
        let base = crate::protocols::SELF_URL
            .get()
            .ok_or_else(|| Fail::unavailable("this hub does not know its own address yet; try again in a moment"))?;
        let peer = format!("agent-{}-{}", spec.kind.name(), &id[1..9]);
        let (desc, secret) = hub
            .keys
            .create(&peer, Quotas::default(), vec![model.to_string()], "hub")
            .map_err(Fail::unavailable)?;
        key_id = desc["id"].as_str().map(str::to_string);
        // The agent's settings are written when its run starts, once the model is loaded and its context is known.
        served = Some(Served {
            base_url: format!("{base}/v1"),
            model: model.to_string(),
            secret,
            context: None,
        });
    }
    let key_for_cleanup = key_id.clone();
    let rec = Record {
        id: id.clone(),
        agent: spec.kind,
        state: State::Starting,
        prompt: spec.prompt.clone(),
        cwd: spec.cwd.display().to_string(),
        approval: spec.approval,
        max_minutes: spec.max_minutes,
        served_model: spec.served_model.clone(),
        model: spec.native_model.clone(),
        config: spec.config.iter().cloned().collect(),
        created: now(),
        updated: now(),
        finished: None,
        session_id: None,
        stop_reason: None,
        error: None,
        key_id,
        pid: None,
    };
    let live = match Live::open(dir, rec) {
        Ok(l) => Arc::new(l),
        Err(e) => {
            revoke(hub, key_for_cleanup.as_deref());
            return Err(Fail::unavailable(e));
        }
    };
    let shown = view(&live.record(), Some(&live));
    agents.live.lock().insert(id, live.clone());
    let plan = Plan {
        kind: spec.kind,
        program,
        args: spec.kind.acp_args(),
        env: Vec::new(),
        run_dir: live.dir.clone(),
        served,
        cwd: spec.cwd,
        prompt: spec.prompt,
        approval: spec.approval,
        max_minutes: spec.max_minutes,
        served_model: spec.served_model,
        native_model: spec.native_model,
        config: spec.config,
    };
    tokio::spawn(drive(Some(hub.clone()), live, plan));
    Ok(shown)
}

fn revoke(hub: &Hub, key_id: Option<&str>) -> Option<String> {
    let id = key_id?;
    match hub.keys.revoke(id, "hub") {
        Ok(_) => None,
        Err(e) => Some(format!("the run's key could not be revoked: {e}")),
    }
}

/// Runs the agent for one run to its end, and records how it ended.
pub async fn drive(hub: Option<Hub>, live: Arc<Live>, plan: Plan) {
    let ticker = tokio::spawn(flush_on_a_timer(live.clone()));
    let outcome = converse_with_child(hub.as_ref(), &live, &plan).await;
    ticker.abort();
    live.flush();
    finish(hub.as_ref(), &live, outcome);
}

/// Writes streamed text that has waited a while, so `follow` shows it while the agent is still going.
async fn flush_on_a_timer(live: Arc<Live>) {
    let mut tick = tokio::time::interval(CHUNK_AGE);
    loop {
        tick.tick().await;
        live.flush_due();
    }
}

/// The run's end: its state, its stop reason or error, the key revoked, and the controls dropped.
fn finish(hub: Option<&Hub>, live: &Arc<Live>, outcome: Result<String, String>) {
    let stopped = live.stop_is_asked();
    let timed_out = live.timed_out.load(Ordering::SeqCst);
    live.cancel_pending();
    *live.approval.lock() = None;
    let (state, reason, error) = match outcome {
        _ if timed_out => (
            State::Failed,
            None,
            Some(format!(
                "the run passed its time limit of {} minutes and was stopped",
                live.record().max_minutes
            )),
        ),
        Ok(reason) if stopped || reason == "cancelled" => (State::Cancelled, Some(reason), None),
        Ok(reason) => (State::Done, Some(reason), None),
        // Stopped by the owner: the message says why the stop did not end in an answer, if it did not.
        Err(e) if stopped => (State::Cancelled, None, Some(e)),
        Err(e) => (State::Failed, None, Some(e)),
    };
    let key = live.record().key_id;
    let revoke_problem = hub.and_then(|h| revoke(h, key.as_deref()));
    live.update(|r| {
        r.state = state;
        r.stop_reason = reason;
        r.error = match (error, revoke_problem) {
            (Some(e), Some(p)) => Some(format!("{e}; {p}")),
            (Some(e), None) => Some(e),
            (None, p) => p,
        };
        r.finished = Some(now());
    });
    if let Some(h) = hub {
        h.agents.live.lock().remove(&live.id);
    }
}

async fn converse_with_child(hub: Option<&Hub>, live: &Arc<Live>, plan: &Plan) -> Result<String, String> {
    let mut env = plan.env.clone();
    if let (Some(hub), Some(served)) = (hub, plan.served.as_ref()) {
        // Loads the model as `model.load` does, for the owner who asked for this run. The agent is told the context
        // the model gets per conversation, so it packs its prompts to fit (Hermes refuses a window it does not know).
        let loaded = call_boxed(hub, "model.load", &json!({"model": served.model}))
            .await
            .map_err(|e| format!("could not load {}: {}", served.model, Fail::from(e).message))?;
        let context = loaded["loaded"]["serving"]["n_ctx_per_slot"].as_u64();
        if let Some(problem) = kinds::window_problem(plan.kind, &served.model, context) {
            return Err(problem);
        }
        let setup = kinds::served_setup(
            plan.kind,
            &plan.run_dir,
            &Served {
                context,
                ..served.clone()
            },
        );
        for (path, text) in &setup.files {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("the agent's settings cannot be written: {e}"))?;
            }
            std::fs::write(path, text).map_err(|e| format!("the agent's settings cannot be written: {e}"))?;
        }
        env.extend(setup.env);
    }
    let cmd = Cmd {
        program: plan.program.clone(),
        args: plan.args.clone(),
        env,
        cwd: Some(plan.cwd.clone()),
        stdin: None,
        protocol: true,
        timeout: None,
    };
    let (mut child, group) = spawn_with(&cmd, true)?;
    live.update(|r| {
        r.pid = child.id();
        r.state = State::Running;
    });
    let stdin = child.stdin.take().ok_or("the agent has no input")?;
    let (tx, rx) = mpsc::unbounded_channel();
    if let Some(out) = child.stdout.take() {
        pump_lines(out, false, tx.clone());
    }
    if let Some(err) = child.stderr.take() {
        pump_lines(err, true, tx.clone());
    }
    drop(tx);
    let conn = Arc::new(Conn::new(stdin));
    let reader = tokio::spawn(read_loop(rx, conn.clone(), live.clone(), plan.approval));

    let result = converse(&conn, live, plan).await;
    let result = match result {
        Err(e) => match child.try_wait() {
            Ok(Some(status)) => Err(format!("{e} (the agent exited: {status})")),
            _ => Err(e),
        },
        ok => ok,
    };

    // Close the agent's input, give it a moment to exit by itself, then end its process tree.
    conn.close().await;
    if tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_err()
    {
        if let Some(g) = &group {
            g.kill();
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(3), reader).await;
    drop(group);
    result
}

/// The protocol steps, in order. Each one must answer before the next starts; the prompt is the long one. The run's time
/// limit covers all of them, so an agent that takes minutes to start (Hermes installs its Python packages on its first
/// run in a data root) is still bounded, and the owner's stop ends the wait at once.
async fn converse(conn: &Conn, live: &Arc<Live>, plan: &Plan) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(plan.max_minutes * 60);
    let init = setup_step(
        live,
        deadline,
        conn.request(
            "initialize",
            json!({"protocolVersion": PROTOCOL_VERSION,
                   "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": false}, "terminal": false},
                   "clientInfo": {"name": "model-mistress", "title": "ModelMistress", "version": crate::hub::VERSION}}),
            Some(SETUP_REQUEST),
        ),
    )
    .await?;
    live.event(
        "agent",
        init["agentInfo"]["name"]
            .as_str()
            .map(|n| format!("{n} {}", init["agentInfo"]["version"].as_str().unwrap_or(""))),
        None,
    );
    let created = setup_step(
        live,
        deadline,
        conn.request(
            "session/new",
            json!({"cwd": plan.cwd.display().to_string(), "mcpServers": []}),
            Some(SETUP_REQUEST),
        ),
    )
    .await?;
    let sid = created["sessionId"]
        .as_str()
        .ok_or("session/new gave no sessionId")?
        .to_string();
    live.update(|r| r.session_id = Some(sid.clone()));
    // The model first, then the owner's options; each call returns the options as the agent now reports them.
    let mut options = created["configOptions"].clone();
    if let Some(want) = plan.served_model.as_deref().or(plan.native_model.as_deref()) {
        let model_id = options
            .as_array()
            .into_iter()
            .flatten()
            .find(|o| o["id"].as_str() == Some("model") || o["category"].as_str() == Some("model"))
            .map(|o| o["id"].as_str().unwrap_or("model").to_string())
            .ok_or_else(|| format!("the agent offers no model choice, so it cannot be given {want}"))?;
        options = setup_step(live, deadline, set_config(conn, &sid, &options, &model_id, want, true)).await?;
    }
    for (id, value) in &plan.config {
        options = setup_step(live, deadline, set_config(conn, &sid, &options, id, value, false)).await?;
    }
    check_stop(live)?;
    let mut prompt = conn
        .start(
            "session/prompt",
            json!({"sessionId": sid, "prompt": [{"type": "text", "text": plan.prompt}]}),
        )
        .await?;
    // The answer when the agent gives it; None when the owner stopped the run or its time ran out first.
    let answered: Option<Reply> = tokio::select! {
        r = &mut prompt => Some(r.unwrap_or_else(|_| Err("the agent went away before it answered".into()))),
        _ = live.wake.notified() => None,
        _ = tokio::time::sleep_until(deadline) => {
            live.timed_out.store(true, Ordering::SeqCst);
            None
        }
    };
    let reply = match answered {
        Some(r) => r,
        None => stop_turn(conn, live, &sid, &mut prompt).await,
    };
    reply.map(|v| v["stopReason"].as_str().unwrap_or("end_turn").to_string())
}

/// One request before the prompt: it ends early when the owner stops the run or the run's time limit comes first.
async fn setup_step<T>(
    live: &Live,
    deadline: tokio::time::Instant,
    step: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::select! {
        r = step => r,
        _ = live.wake.notified() => Err("the run was stopped before the agent answered".into()),
        _ = tokio::time::sleep_until(deadline) => {
            live.timed_out.store(true, Ordering::SeqCst);
            Err("the agent did not answer before the time limit".into())
        }
    }
}

fn check_stop(live: &Live) -> Result<(), String> {
    if live.stop_is_asked() {
        Err("the run was stopped before the agent answered".into())
    } else {
        Ok(())
    }
}

/// The owner asked to stop mid-turn: say so to the agent, then wait for it to answer with a stop reason. An agent that
/// does not answer within the grace period is ended by the caller.
async fn stop_turn(conn: &Conn, live: &Live, sid: &str, prompt: &mut oneshot::Receiver<Reply>) -> Reply {
    live.ask_stop();
    live.cancel_pending();
    let _ = conn.notify("session/cancel", json!({"sessionId": sid})).await;
    match tokio::time::timeout(STOP_GRACE, prompt).await {
        Ok(Ok(reply)) => reply,
        Ok(Err(_)) => Err("the agent went away while it was stopping".into()),
        Err(_) => Err("the agent did not stop within 15 seconds; its process was ended".into()),
    }
}

/// Sets one of the agent's options to `want` and returns the options as the agent now reports them. The value must be
/// one the agent offers. With `loose`, the part after the provider also matches (`qwen` matches `modelmistress/qwen`
/// and `custom:qwen`), which is how a model is named; other options are matched exactly.
async fn set_config(
    conn: &Conn,
    sid: &str,
    options: &Value,
    config_id: &str,
    want: &str,
    loose: bool,
) -> Result<Value, String> {
    let Some(opt) = options
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["id"].as_str() == Some(config_id))
    else {
        return Err(format!("the agent offers no option {config_id}"));
    };
    let matches =
        |v: &str| v == want || (loose && (v.ends_with(&format!("/{want}")) || v.ends_with(&format!(":{want}"))));
    if opt["currentValue"].as_str().is_some_and(matches) {
        return Ok(options.clone());
    }
    let offered: Vec<&str> = opt["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|o| o["value"].as_str())
        .collect();
    let value = offered
        .iter()
        .copied()
        .find(|v| matches(v))
        .map(str::to_string)
        .ok_or_else(|| {
            let what = if loose {
                format!("the model {want}")
            } else {
                format!("{config_id} = {want:?}")
            };
            let shown: Vec<&str> = offered.iter().copied().take(12).collect();
            format!("the agent does not offer {what} (it offers {})", shown.join(", "))
        })?;
    let reply = conn
        .request(
            "session/set_config_option",
            json!({"sessionId": sid, "configId": config_id, "type": "id", "value": value}),
            Some(Duration::from_secs(60)),
        )
        .await?;
    let now = reply["configOptions"].clone();
    let now_value = now
        .as_array()
        .into_iter()
        .flatten()
        .find(|o| o["id"].as_str() == Some(config_id))
        .and_then(|o| o["currentValue"].as_str())
        .unwrap_or("");
    if now_value == value {
        Ok(now)
    } else {
        Err(format!(
            "the agent kept {config_id} {now_value:?} when {value:?} was asked"
        ))
    }
}

/// Reads what the agent sends, one line at a time: answers to our requests, notifications, its own requests, and the
/// log lines it prints on stderr. When the agent's output ends, every request still waiting fails.
async fn read_loop(
    mut rx: mpsc::UnboundedReceiver<(bool, String)>,
    conn: Arc<Conn>,
    live: Arc<Live>,
    approval: Approval,
) {
    while let Some((is_err, line)) = rx.recv().await {
        if is_err {
            live.stderr_line(&line);
            continue;
        }
        match parse_line(&line) {
            Incoming::Response { id, reply } => conn.resolve(id, reply),
            Incoming::Notification { method, params } => {
                if method == "session/update" {
                    live.update_from_agent(&params);
                } else {
                    live.event("notification", Some(method), None);
                }
            }
            Incoming::Request { id, method, params } => {
                if method == "session/request_permission" {
                    let conn = conn.clone();
                    let live = live.clone();
                    tokio::spawn(async move { permission(&conn, &live, approval, id, params).await });
                } else {
                    let _ = conn
                        .reply_error(&id, METHOD_NOT_FOUND, "ModelMistress does not offer this method")
                        .await;
                }
            }
            Incoming::Text(t) => live.event("log", Some(t), None),
        }
    }
    conn.fail_all("the agent closed its output");
}

/// One permission request: answered by the policy, or held for the owner's `agent respond`.
async fn permission(conn: &Conn, live: &Arc<Live>, approval: Approval, id: Value, params: Value) {
    let options: Vec<Value> = params["options"].as_array().cloned().unwrap_or_default();
    let tool = params
        .get("toolCall")
        .or_else(|| params["subject"].get("toolCall"))
        .cloned()
        .unwrap_or(Value::Null);
    let title = tool["title"]
        .as_str()
        .or_else(|| params["title"].as_str())
        .unwrap_or("a tool call")
        .to_string();
    let tool_kind = tool["kind"].as_str().map(str::to_string);
    let chosen = match approval {
        Approval::Allow | Approval::Deny => {
            let want = if approval == Approval::Allow {
                Want::Allow
            } else {
                Want::Deny
            };
            let option = choose(&options, want);
            live.event(
                "approval_auto",
                Some(format!("{title}: {}", option.as_deref().unwrap_or("refused"))),
                Some(params.clone()),
            );
            option
        }
        Approval::Ask => {
            let (tx, rx) = oneshot::channel();
            live.event(
                "approval_request",
                Some(title.clone()),
                Some(json!({"kind": tool_kind, "options": options})),
            );
            *live.approval.lock() = Some(Pending {
                title: title.clone(),
                tool_kind,
                options,
                since: now(),
                answer: Some(tx),
            });
            let answer = rx.await.unwrap_or(Answer::Cancelled);
            *live.approval.lock() = None;
            let option = match answer {
                Answer::Option(o) => Some(o),
                Answer::Cancelled => None,
            };
            live.event("approval_answer", Some(title), Some(json!({"option_id": option})));
            option
        }
    };
    let _ = conn.reply(&id, outcome(chosen.as_deref())).await;
}

/// Hands the owner's answer to the permission request that is waiting. Err when none is.
pub fn respond(hub: &Hub, id: &str, option: Option<String>, decision: Option<&str>) -> Result<Value, Fail> {
    let (_, live) = hub.agents.record_of(id)?;
    let live = live.ok_or_else(|| Fail::new(409, "not_running", format!("run {id} is not going in this hub")))?;
    answer_pending(&live, option, decision)
}

/// The answer itself: `option` names one of the options the agent offered; `decision` (allow or deny) picks the
/// matching option. The request is answered once; a second answer is refused.
pub fn answer_pending(live: &Arc<Live>, option: Option<String>, decision: Option<&str>) -> Result<Value, Fail> {
    let mut slot = live.approval.lock();
    let pending = slot.as_mut().ok_or_else(|| {
        Fail::new(
            409,
            "no_approval",
            format!("run {} is not waiting for an approval", live.id),
        )
    })?;
    let chosen: Option<String> = match (option, decision) {
        (Some(o), _) => {
            if !pending
                .options
                .iter()
                .any(|x| x["optionId"].as_str() == Some(o.as_str()))
            {
                let ids: Vec<&str> = pending.options.iter().filter_map(|x| x["optionId"].as_str()).collect();
                return Err(Fail::invalid(format!("option_id is one of {ids:?}, not {o}")));
            }
            Some(o)
        }
        (None, Some("allow")) => choose(&pending.options, Want::Allow),
        (None, Some("deny")) => choose(&pending.options, Want::Deny),
        (None, Some(other)) => return Err(Fail::invalid(format!("decision is allow or deny, not {other}"))),
        (None, None) => {
            return Err(Fail::invalid(
                "agent.respond needs \"decision\" (allow or deny) or \"option_id\"",
            ))
        }
    };
    let tx = pending
        .answer
        .take()
        .ok_or_else(|| Fail::new(409, "already_answered", "this approval was answered already"))?;
    let _ = tx.send(match chosen {
        Some(o) => Answer::Option(o),
        None => Answer::Cancelled,
    });
    drop(slot);
    Ok(view(&live.record(), Some(live)))
}

/// `agent.stop`: ask the agent to stop, and end its process if it does not stop in time.
pub fn stop(hub: &Hub, id: &str) -> Result<Value, Fail> {
    let (rec, live) = hub.agents.record_of(id)?;
    if !rec.state.active() {
        return Err(Fail::new(
            409,
            "not_running",
            format!("run {id} is {:?}, not going", rec.state),
        ));
    }
    // Active on disk but not held here: it was lost with the hub that drove it, so there is nothing to stop.
    let live = live.ok_or_else(|| Fail::new(409, "not_running", format!("run {id} is not going in this hub")))?;
    Ok(stop_live(&live))
}

/// The stop itself: the run is asked to cancel, and an open approval is refused.
pub fn stop_live(live: &Arc<Live>) -> Value {
    live.ask_stop();
    live.cancel_pending();
    live.set_state(State::Stopping);
    view(&live.record(), Some(live))
}

/// Events of a run from a sequence number on, at most `limit`. `more` says whether any are left after them.
pub fn read_events(dir: &Path, from: u64, limit: usize) -> (Vec<Value>, bool) {
    let mut events = Vec::new();
    let mut more = false;
    if let Ok(f) = std::fs::File::open(dir.join(EVENTS)) {
        for line in BufReader::new(f).lines().map_while(Result::ok) {
            let Ok(e) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if e["seq"].as_u64().unwrap_or(0) < from {
                continue;
            }
            if events.len() == limit {
                more = true;
                break;
            }
            events.push(e);
        }
    }
    (events, more)
}

/// `agent.output`: a page of a run's events.
pub fn output(hub: &Hub, id: &str, from: u64, limit: usize) -> Result<Value, Fail> {
    let (rec, live) = hub.agents.record_of(id)?;
    let (events, more) = read_events(&hub.agents.run_dir(id)?, from, limit);
    let next = events.last().and_then(|e| e["seq"].as_u64()).map_or(from, |s| s + 1);
    Ok(
        json!({"id": id, "state": rec.state, "done": !rec.state.active(), "events": events, "next": next,
              "more": more, "pending_approval": live.as_ref().and_then(|l| l.pending_view())}),
    )
}

/// The answer so far: every message chunk the agent sent, in order (the end of it when it is long).
pub fn answer(hub: &Hub, id: &str) -> Result<(String, bool), Fail> {
    let dir = hub.agents.run_dir(id)?;
    Ok(answer_of(&dir))
}

/// The answer in a run's folder: the message chunks in order, the last `ANSWER_TAIL` bytes of them.
pub fn answer_of(dir: &Path) -> (String, bool) {
    let mut text = String::new();
    let (events, _) = read_events(dir, 0, usize::MAX);
    for e in events {
        if e["type"] == "agent_message_chunk" {
            text.push_str(e["text"].as_str().unwrap_or(""));
        }
    }
    let truncated = text.len() > ANSWER_TAIL;
    if truncated {
        let mut cut = text.len() - ANSWER_TAIL;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text = text[cut..].to_string();
    }
    (text, truncated)
}

/// `agent.delete`: removes a finished run's folder, its events and its settings.
pub fn delete(hub: &Hub, id: &str) -> Result<Value, Fail> {
    let (rec, live) = hub.agents.record_of(id)?;
    if rec.state.active() || live.is_some() {
        return Err(Fail::new(
            409,
            "not_finished",
            format!("run {id} is {:?}; stop it first", rec.state),
        ));
    }
    let dir = hub.agents.run_dir(id)?;
    std::fs::remove_dir_all(&dir).map_err(|e| Fail::unavailable(format!("the run cannot be deleted: {e}")))?;
    Ok(json!({"deleted": id}))
}

/// Startup: a run that was going when the hub stopped is `lost`, and its key is revoked.
pub fn resume(hub: &Hub) {
    for rec in hub.agents.all_records().into_iter().filter(|r| r.state.active()) {
        let Ok(dir) = hub.agents.run_dir(&rec.id) else {
            continue;
        };
        let problem = revoke(hub, rec.key_id.as_deref());
        if let Err(e) = mark_lost(&dir, problem) {
            eprintln!("model-mistress: run {} could not be marked lost: {e}", rec.id);
        }
    }
}

/// Writes a run's record as lost: its state, when it ended, and why. `problem` adds a note (a key that was not revoked).
pub fn mark_lost(dir: &Path, problem: Option<String>) -> Result<Record, String> {
    let bytes = std::fs::read(dir.join(RECORD)).map_err(|e| e.to_string())?;
    let mut rec: Record = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    rec.state = State::Lost;
    rec.finished = Some(now());
    rec.updated = now();
    let why = "the hub stopped while this run was going";
    rec.error = Some(match problem {
        Some(p) => format!("{why}; {p}"),
        None => why.to_string(),
    });
    let tmp = dir.join("run.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&rec).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, dir.join(RECORD)).map_err(|e| e.to_string())?;
    Ok(rec)
}
