//! Bounded queue and the single writer. `try_send` never waits: a full queue increments the drop
//! counter and the agent continues. The writer thread runs below normal priority.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TryRecvError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

use super::redact;
use super::store::{self, Draft, Row, Store};

const CAPACITY: usize = 4096;

static DROPPED: AtomicU64 = AtomicU64::new(0);
static WRITE_ERRORS: AtomicU64 = AtomicU64::new(0);
static ACCEPTED: AtomicU64 = AtomicU64::new(0);
static STARTED: OnceLock<Instant> = OnceLock::new();
thread_local! {
    /// How many traced chats on this thread are inside `Engine::record` right now.
    /// A global flag would hide a concurrent untraced call.
    static ENGINE_SUPPRESS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub fn wall_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn mono_ns() -> i64 {
    let start = STARTED.get_or_init(Instant::now);
    i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX)
}

pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}

pub fn write_errors() -> u64 {
    WRITE_ERRORS.load(Ordering::Relaxed)
}

pub fn accepted() -> u64 {
    ACCEPTED.load(Ordering::Relaxed)
}

/// Traced chats record themselves. Hold this across one synchronous `Engine::record` call so that
/// call is not also logged as `gen_ai.invoke`. Drop it before the next `.await`: a task can move threads.
pub struct EngineSuppress;

impl EngineSuppress {
    pub fn new() -> Self {
        ENGINE_SUPPRESS.with(|c| c.set(c.get().saturating_add(1)));
        Self
    }
}

impl Default for EngineSuppress {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EngineSuppress {
    fn drop(&mut self) {
        ENGINE_SUPPRESS.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

pub fn engine_suppressed() -> bool {
    ENGINE_SUPPRESS.with(|c| c.get() > 0)
}

#[derive(Clone, Debug)]
pub struct Ctx {
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub agent_id: String,
    pub session_id: String,
}

tokio::task_local! {
    static SCOPE: Ctx;
}

pub fn current() -> Option<Ctx> {
    SCOPE.try_with(|c| c.clone()).ok()
}

pub fn child(parent: Option<&Ctx>, agent: &str, session: &str) -> Ctx {
    let session_id = parent
        .map(|p| p.session_id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| session.to_string());
    Ctx {
        trace_id: parent.map(|p| p.trace_id.clone()).unwrap_or_else(new_trace),
        span_id: new_span(),
        parent_span_id: parent.map(|p| p.span_id.clone()),
        agent_id: parent.map(|p| p.agent_id.clone()).unwrap_or_else(|| agent.to_string()),
        session_id,
    }
}

pub async fn in_ctx<F: std::future::Future>(ctx: Ctx, fut: F) -> F::Output {
    SCOPE.scope(ctx, fut).await
}

pub fn new_trace() -> String {
    Uuid::new_v4().simple().to_string()
}

pub fn new_span() -> String {
    let s = Uuid::new_v4().simple().to_string();
    s[..16].to_string()
}

fn hex_id(id: &str, n: usize, fresh: fn() -> String) -> String {
    let hex: String = id
        .chars()
        .filter(|c| c.is_ascii_hexdigit())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if hex.len() >= n {
        hex[..n].to_string()
    } else if hex.is_empty() {
        fresh()
    } else {
        format!("{hex:0<width$}", width = n)
    }
}

#[derive(Clone)]
pub struct Event {
    pub kind: String,
    pub name: String,
    pub status: String,
    pub agent_id: String,
    pub session_id: String,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub ts_wall_ms: i64,
    pub ts_mono_ns: i64,
    pub duration_ms: Option<i64>,
    pub attrs: Value,
    pub links: Value,
    pub body: String,
    pub audit: bool,
}

impl Default for Event {
    fn default() -> Self {
        Self {
            kind: "agent.action".into(),
            name: "event".into(),
            status: "ok".into(),
            agent_id: String::new(),
            session_id: String::new(),
            trace_id: String::new(),
            span_id: String::new(),
            parent_span_id: None,
            ts_wall_ms: 0,
            ts_mono_ns: 0,
            duration_ms: None,
            attrs: json!({}),
            links: json!([]),
            body: String::new(),
            audit: false,
        }
    }
}

struct Job {
    home: PathBuf,
    draft: Draft,
}

enum Ctrl {
    Flush(std::sync::mpsc::Sender<()>),
    Forget(PathBuf, std::sync::mpsc::Sender<()>),
}

struct Slot {
    tx: SyncSender<Job>,
    ctrl: SyncSender<Ctrl>,
}

fn slot() -> &'static Slot {
    static SLOT: OnceLock<Slot> = OnceLock::new();
    SLOT.get_or_init(|| {
        let (tx, rx) = sync_channel(CAPACITY);
        let (ctrl_tx, ctrl_rx) = sync_channel::<Ctrl>(64);
        let _ = std::thread::Builder::new()
            .name("mm-sentinel".into())
            .spawn(move || writer(rx, ctrl_rx));
        Slot { tx, ctrl: ctrl_tx }
    })
}

/// Record one event. Never panics and never returns an error to the caller.
pub fn emit(home: &Path, mut ev: Event) {
    let pushed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        fill(&mut ev);
        let draft = Draft {
            event_id: new_trace(),
            trace_id: hex_id(&ev.trace_id, 32, new_trace),
            span_id: hex_id(&ev.span_id, 16, new_span),
            parent_span_id: ev.parent_span_id.as_deref().map(|s| hex_id(s, 16, new_span)),
            agent_id: redact::cut(&redact::text(&ev.agent_id), 120),
            session_id: redact::cut(&redact::text(&ev.session_id), 120),
            kind: redact::cut(&ev.kind, 64),
            name: redact::cut(&redact::text(&ev.name), 200),
            status: redact::cut(&ev.status, 32),
            ts_wall_ms: ev.ts_wall_ms,
            ts_mono_ns: ev.ts_mono_ns,
            duration_ms: ev.duration_ms,
            links: store::stored_json(&ev.links),
            attrs: store::stored_json(&ev.attrs),
            body: store::stored_text(&ev.body),
            audit: ev.audit,
        };
        slot()
            .tx
            .try_send(Job {
                home: home.to_path_buf(),
                draft,
            })
            .is_ok()
    }));
    match pushed {
        Ok(true) => {}
        _ => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn fill(ev: &mut Event) {
    if ev.ts_wall_ms == 0 {
        ev.ts_wall_ms = wall_ms();
    }
    if ev.ts_mono_ns == 0 {
        ev.ts_mono_ns = mono_ns();
    }
    if let Some(ctx) = current() {
        if ev.trace_id.is_empty() {
            ev.trace_id.clone_from(&ctx.trace_id);
            if ev.parent_span_id.is_none() {
                ev.parent_span_id = Some(ctx.span_id.clone());
            }
        }
        if ev.agent_id.is_empty() {
            ev.agent_id.clone_from(&ctx.agent_id);
        }
        if ev.session_id.is_empty() {
            ev.session_id.clone_from(&ctx.session_id);
        }
    }
    if ev.trace_id.is_empty() {
        ev.trace_id = new_trace();
    }
    if ev.span_id.is_empty() {
        ev.span_id = new_span();
    }
    if ev.agent_id.is_empty() {
        ev.agent_id = "hub".into();
    }
    if ev.session_id.is_empty() {
        ev.session_id = "hub".into();
    }
}

pub fn flush() {
    let (tx, rx) = std::sync::mpsc::channel();
    if slot().ctrl.try_send(Ctrl::Flush(tx)).is_err() {
        return;
    }
    let _ = rx.recv_timeout(Duration::from_secs(5));
}

pub fn forget(home: &Path) {
    let (tx, rx) = std::sync::mpsc::channel();
    if slot().ctrl.try_send(Ctrl::Forget(home.to_path_buf(), tx)).is_ok() {
        let _ = rx.recv_timeout(Duration::from_secs(5));
    }
}

pub fn remember_secret(value: &str) {
    redact::remember_secret(value);
}

struct Home {
    store: Store,
    bus: broadcast::Sender<Value>,
}

fn dir_of(home: &Path) -> PathBuf {
    super::super::dir(home).join("telemetry")
}

fn open_home(path: &Path) -> Result<Home, String> {
    let store = Store::open(&dir_of(path))?;
    let (bus, _) = broadcast::channel(512);
    Ok(Home { store, bus })
}

struct Homes {
    map: parking_lot::Mutex<HashMap<PathBuf, Home>>,
}

fn homes() -> &'static Homes {
    static HOMES: OnceLock<Homes> = OnceLock::new();
    HOMES.get_or_init(|| Homes {
        map: parking_lot::Mutex::new(HashMap::new()),
    })
}

pub fn subscribe(home: &Path) -> Result<broadcast::Receiver<Value>, String> {
    let mut map = homes().map.lock();
    if !map.contains_key(home) {
        map.insert(home.to_path_buf(), open_home(home)?);
    }
    Ok(map.get(home).expect("just inserted").bus.subscribe())
}

pub fn with_store<T>(home: &Path, f: impl FnOnce(&Store) -> Result<T, String>) -> Result<T, String> {
    flush();
    let mut map = homes().map.lock();
    if !map.contains_key(home) {
        if !dir_of(home).join("events.sqlite").exists() {
            let scratch = std::env::temp_dir().join(format!("mm-sentinel-empty-{}", Uuid::new_v4()));
            let store = Store::open(&scratch)?;
            let out = f(&store);
            drop(store);
            let _ = std::fs::remove_dir_all(scratch);
            return out;
        }
        map.insert(home.to_path_buf(), open_home(home)?);
    }
    f(&map.get(home).expect("present").store)
}

pub fn status(home: &Path) -> Result<Value, String> {
    let (count, tip, retain, rotate, sample) = with_store(home, |s| {
        Ok((
            s.count()?,
            s.tip()?,
            s.setting("retain_days")?.unwrap_or_else(|| "30".into()),
            s.setting("rotate_mb")?.unwrap_or_else(|| "64".into()),
            s.setting("sample_s")?.unwrap_or_else(|| "60".into()),
        ))
    })?;
    Ok(json!({
        "events": count,
        "tip": tip,
        "dropped": dropped(),
        "write_errors": write_errors(),
        "accepted": accepted(),
        "queue_capacity": CAPACITY,
        "hmac": hmac_key().is_some(),
        "retain_days": retain,
        "rotate_mb": rotate,
        "sample_s": sample,
    }))
}

fn hmac_key() -> Option<Vec<u8>> {
    std::env::var("MM_SENTINEL_HMAC_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(String::into_bytes)
}

fn writer(rx: Receiver<Job>, ctrl: Receiver<Ctrl>) {
    below_normal();
    let mut batch: Vec<Job> = Vec::new();
    loop {
        loop {
            match ctrl.try_recv() {
                Ok(Ctrl::Flush(ack)) => {
                    drain(&rx, &mut batch);
                    write_batch(&mut batch);
                    let _ = ack.send(());
                }
                Ok(Ctrl::Forget(path, ack)) => {
                    drain(&rx, &mut batch);
                    write_batch(&mut batch);
                    homes().map.lock().remove(&path);
                    let _ = ack.send(());
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(job) => {
                batch.push(job);
                while batch.len() < 64 {
                    match rx.try_recv() {
                        Ok(j) => batch.push(j),
                        Err(_) => break,
                    }
                }
                write_batch(&mut batch);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => maybe_sample(),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn drain(rx: &Receiver<Job>, batch: &mut Vec<Job>) {
    while let Ok(j) = rx.try_recv() {
        batch.push(j);
    }
}

fn write_batch(batch: &mut Vec<Job>) {
    let key = hmac_key();
    let mut spin: Vec<PathBuf> = Vec::new();
    for job in batch.drain(..) {
        match write_one(&job, key.as_deref()) {
            Ok((row, rotate)) => {
                ACCEPTED.fetch_add(1, Ordering::Relaxed);
                if let Some(home) = homes().map.lock().get(&job.home) {
                    let _ = home.bus.send(row.json());
                }
                if rotate {
                    spin.push(job.home.clone());
                }
            }
            Err(_) => {
                WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    spin.sort();
    spin.dedup();
    for path in spin {
        if take_and_rotate(&path).is_err() {
            WRITE_ERRORS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Append one row. The map lock is not held across rotation: `parking_lot`'s mutex is not reentrant,
/// and Windows will not rename a database that still has a connection.
fn write_one(job: &Job, key: Option<&[u8]>) -> Result<(Row, bool), String> {
    let mut map = homes().map.lock();
    if !map.contains_key(&job.home) {
        map.insert(job.home.clone(), open_home(&job.home)?);
    }
    let home = map.get(&job.home).expect("present");
    let row = home.store.append(&job.draft, key)?;
    let mb: u64 = home
        .store
        .setting("rotate_mb")?
        .and_then(|s| s.parse().ok())
        .unwrap_or(64);
    let rotate = mb != 0 && home.store.file_len() >= mb.saturating_mul(1024 * 1024);
    Ok((row, rotate))
}

fn rotate_draft(tip: &str) -> Draft {
    Draft {
        event_id: new_trace(),
        trace_id: new_trace(),
        span_id: new_span(),
        parent_span_id: None,
        agent_id: "sentinel".into(),
        session_id: "chain".into(),
        kind: "chain.rotate".into(),
        name: "rotate".into(),
        status: "ok".into(),
        ts_wall_ms: wall_ms(),
        ts_mono_ns: mono_ns(),
        duration_ms: None,
        links: "[]".into(),
        attrs: serde_json::to_string(&json!({"previous_tip": tip})).unwrap_or_else(|_| "{}".into()),
        body: format!("rotated; previous tip {tip}"),
        audit: true,
    }
}

/// Drop the open connection, archive the file, and open a new chain anchored at the old tip.
fn take_and_rotate(path: &Path) -> Result<String, String> {
    let tip = {
        let map = homes().map.lock();
        match map.get(path) {
            Some(h) => h.store.tip()?,
            None => return Err("there is no event store to rotate".into()),
        }
    };
    homes().map.lock().remove(path);
    let dir = dir_of(path);
    let dest = Store::rotate(&dir)?;
    let fresh = Store::open(&dir)?;
    if tip != super::chain::GENESIS {
        fresh.reanchor(&tip)?;
    }
    let _ = fresh.append(&rotate_draft(&tip), None);
    let (bus, _) = broadcast::channel(512);
    homes()
        .map
        .lock()
        .insert(path.to_path_buf(), Home { store: fresh, bus });
    Ok(dest.display().to_string())
}

pub fn retain(home: &Path, days: u64) -> Result<u64, String> {
    flush();
    let n = with_store(home, |s| s.retain(days))?;
    if n > 0 {
        emit(
            home,
            Event {
                kind: "chain.retain".into(),
                name: "retain".into(),
                agent_id: "sentinel".into(),
                session_id: "chain".into(),
                attrs: json!({"days": days, "deleted": n}),
                body: format!("dropped {n} events older than {days} days"),
                audit: true,
                ..Event::default()
            },
        );
    }
    Ok(n)
}

pub fn verify(home: &Path) -> Result<u64, String> {
    flush();
    let key = hmac_key();
    with_store(home, |s| s.verify(key.as_deref()))
}

pub fn set_setting(home: &Path, key: &str, value: &str) -> Result<(), String> {
    flush();
    let mut map = homes().map.lock();
    if !map.contains_key(home) {
        map.insert(home.to_path_buf(), open_home(home)?);
    }
    map.get(home).expect("present").store.set_setting(key, value)
}

pub fn rotate_now(home: &Path) -> Result<String, String> {
    flush();
    {
        let mut map = homes().map.lock();
        if !map.contains_key(home) {
            map.insert(home.to_path_buf(), open_home(home)?);
        }
    }
    take_and_rotate(home)
}

fn maybe_sample() {
    if cfg!(test) && std::env::var("MM_SENTINEL_SAMPLE").ok().as_deref() != Some("1") {
        return;
    }
    static LAST: OnceLock<std::sync::Mutex<Instant>> = OnceLock::new();
    let slot = LAST.get_or_init(|| std::sync::Mutex::new(Instant::now() - Duration::from_secs(86_400)));
    let Ok(mut last) = slot.lock() else {
        return;
    };
    if last.elapsed() < Duration::from_secs(60) {
        return;
    }
    *last = Instant::now();
    drop(last);
    let mut sys = sysinfo::System::new();
    sys.refresh_cpu_usage();
    sys.refresh_memory();
    let cpu = f64::from(sys.global_cpu_info().cpu_usage());
    let total = sys.total_memory() / (1024 * 1024);
    let used = total.saturating_sub(sys.available_memory() / (1024 * 1024));
    let paths: Vec<PathBuf> = homes().map.lock().keys().cloned().collect();
    for home in paths {
        super::hooks::hook_host(&home, Some(cpu), Some(used), Some(total), None);
    }
}

fn below_normal() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
        };
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// A full queue drops. The test uses a private channel so it does not depend on the process writer.
#[cfg(test)]
pub fn offer_drops_when_full(capacity: usize) -> u64 {
    let (tx, _rx) = sync_channel(capacity);
    let mut dropped = 0u64;
    for _ in 0..(capacity + 3) {
        if tx.try_send(1u8).is_err() {
            dropped += 1;
        }
    }
    dropped
}
