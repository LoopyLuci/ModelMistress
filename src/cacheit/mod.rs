//! CacheIt (the owner's tiered object cache: RAM first, then disk; `LoopyLuci/CacheIt`) as ModelMistress's cache.
//!
//! CacheIt is its own program. It needs nothing else to run: `cacheitd` serves a control hub on 127.0.0.1 and writes
//! `<cacheit home>/control.json` (`{url, token, pid, ...}`); this module reads that file and speaks to the hub's fast
//! path (`GET`/`PUT /v1/objects/{namespace}/{key}`, raw bytes). No other program (ABP, a service manager) has to be
//! there; when the daemon is not running, ModelMistress can start it itself (`autostart`).
//!
//! It is opt-in (`enabled: false` by default) and it is only ever a shortcut: with it off, or the daemon missing,
//! slow or gone, every request does exactly what it did before. A failure turns the cache off for ten seconds
//! (a circuit breaker), so a dead daemon costs a request nothing. What is cached, and what is not:
//!
//! - **embeddings**: a vector per (model file, text), for `/v1/embeddings` and for Misty's retrieval. A model is
//!   identified by its id, file size and modification time, so replacing the file makes new keys. Only local models
//!   (not `ollama/...`), only float vectors, only text input (not token ids).
//! - **web_fetch**: Misty's page fetch by URL, only when it got a 2xx. The address is still checked (no private
//!   hosts) before the cache is read; the fetch sends no credentials.
//!
//! Settings are `<home>/cacheit.json`; the operations are `cacheit.*` (`ops`).

pub mod embed;
/// Starts `cmd` without handing the child this process's own standard handles. On Windows a child inherits every
/// inheritable handle of its parent, not only the three it is given; a program that started this hub through pipes and
/// waits for them to close would otherwise wait for the daemon too. The flags are put back as they were.
#[cfg(windows)]
fn spawn_apart(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    use std::os::windows::io::AsRawHandle;
    unsafe extern "system" {
        fn GetHandleInformation(handle: *mut std::ffi::c_void, flags: *mut u32) -> i32;
        fn SetHandleInformation(handle: *mut std::ffi::c_void, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    let mut changed = Vec::new();
    for h in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        let mut flags = 0u32;
        // SAFETY: a handle of this process; when there is none (no console) or it is closed the calls fail and change
        // nothing.
        let inheritable = !h.is_null()
            && unsafe { GetHandleInformation(h, &mut flags) } != 0
            && flags & HANDLE_FLAG_INHERIT != 0
            && unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) } != 0;
        if inheritable {
            changed.push(h);
        }
    }
    let child = cmd.spawn();
    for h in changed {
        // SAFETY: as above.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    child
}

#[cfg(not(windows))]
fn spawn_apart(cmd: &mut std::process::Command) -> std::io::Result<std::process::Child> {
    cmd.spawn()
}

#[cfg(test)]
pub mod fake;
pub mod ops;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hub::Hub;

pub const EMBED_NS: &str = "mm.embed";
pub const WEB_NS: &str = "mm.web";

/// How long a failure keeps the cache switched off.
const BREAKER: Duration = Duration::from_secs(10);
/// The least time between two attempts to start the daemon by itself.
const RESPAWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// The master switch. Off: nothing here touches the network or the disk.
    pub enabled: bool,
    /// CacheIt's home folder (where its `control.json` is). Empty: `CACHEIT_HOME`, else CacheIt's own default.
    pub home: String,
    /// The `cacheitd` program. Empty: next to ModelMistress, then on the PATH.
    pub bin: String,
    /// Start `cacheitd` when the cache is on and nothing answers (at most once a minute).
    pub autostart: bool,
    /// How long one request to CacheIt may take.
    pub timeout_ms: u64,
    pub embeddings: bool,
    pub embeddings_ttl_s: u64,
    /// A request for more texts than this skips the lookups (it still stores its vectors): a big indexing batch
    /// would pay hundreds of round trips for what is mostly a cold cache.
    pub embeddings_max_lookups: usize,
    pub web_fetch: bool,
    pub web_fetch_ttl_s: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            home: String::new(),
            bin: String::new(),
            autostart: true,
            timeout_ms: 1500,
            embeddings: true,
            embeddings_ttl_s: 30 * 24 * 3600,
            embeddings_max_lookups: 256,
            web_fetch: true,
            web_fetch_ttl_s: 300,
        }
    }
}

impl Config {
    fn path(home: &Path) -> PathBuf {
        home.join("cacheit.json")
    }

    pub fn load(home: &Path) -> Config {
        std::fs::read(Self::path(home))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, home: &Path) -> Result<(), String> {
        std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
        let p = Self::path(home);
        let tmp = p.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, p).map_err(|e| e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    Embeddings,
    WebFetch,
}

#[derive(Default)]
struct Counter {
    hits: AtomicU64,
    misses: AtomicU64,
    puts: AtomicU64,
    errors: AtomicU64,
}

impl Counter {
    fn shown(&self, on: bool) -> Value {
        let (h, m) = (self.hits.load(Ordering::Relaxed), self.misses.load(Ordering::Relaxed));
        json!({"on": on, "hits": h, "misses": m, "puts": self.puts.load(Ordering::Relaxed),
               "errors": self.errors.load(Ordering::Relaxed),
               "hit_rate": if h + m == 0 { Value::Null } else { json!(h as f64 / (h + m) as f64) }})
    }
}

#[derive(Clone, PartialEq)]
struct Link {
    url: String,
    token: String,
}

#[derive(Default)]
struct State {
    link: Option<Link>,
    down_until: Option<Instant>,
    last_error: Option<String>,
    last_spawn: Option<Instant>,
    spawned_pid: Option<u32>,
}

pub struct Cache {
    mm_home: PathBuf,
    cfg: RwLock<Config>,
    http: reqwest::Client,
    st: Mutex<State>,
    embed: Counter,
    web: Counter,
    /// Times the daemon did not answer and the cache went to rest.
    trips: AtomicU64,
}

/// CacheIt's default home, as `cacheitd` itself picks it.
pub fn default_cacheit_home() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
    };
    base.unwrap_or_else(|| PathBuf::from(".")).join("cacheit")
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<Cache>>> {
    static ALL: OnceLock<Mutex<HashMap<PathBuf, Arc<Cache>>>> = OnceLock::new();
    ALL.get_or_init(Default::default)
}

/// The hub's cache (one per ModelMistress home, made on first use).
pub fn of(hub: &Hub) -> Arc<Cache> {
    registry()
        .lock()
        .entry(hub.engine.home.clone())
        .or_insert_with(|| Arc::new(Cache::new(&hub.engine.home)))
        .clone()
}

/// Drops the cache kept for a home (a test's folder that is going away).
pub fn forget(home: &Path) {
    registry().lock().remove(home);
}

fn object_url(link: &Link, ns: &str, key: &str) -> String {
    format!("{}/v1/objects/{ns}/{key}", link.url)
}

impl Cache {
    pub fn new(mm_home: &Path) -> Cache {
        Cache {
            mm_home: mm_home.to_path_buf(),
            cfg: RwLock::new(Config::load(mm_home)),
            http: reqwest::Client::builder()
                .connect_timeout(Duration::from_millis(500))
                .build()
                .unwrap_or_default(),
            st: Mutex::new(State::default()),
            embed: Counter::default(),
            web: Counter::default(),
            trips: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> Config {
        self.cfg.read().clone()
    }

    /// Replaces the settings (and saves them). A new setting gets a fresh start: the breaker is cleared.
    pub fn set_config(&self, new: Config) -> Result<(), String> {
        new.save(&self.mm_home)?;
        *self.cfg.write() = new;
        let mut st = self.st.lock();
        st.down_until = None;
        st.link = None;
        Ok(())
    }

    pub fn on(&self, f: Feature) -> bool {
        let c = self.cfg.read();
        c.enabled
            && match f {
                Feature::Embeddings => c.embeddings,
                Feature::WebFetch => c.web_fetch,
            }
    }

    fn counter(&self, f: Feature) -> &Counter {
        match f {
            Feature::Embeddings => &self.embed,
            Feature::WebFetch => &self.web,
        }
    }

    pub fn note_hit(&self, f: Feature) {
        self.counter(f).hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_miss(&self, f: Feature) {
        self.counter(f).misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Where CacheIt keeps its control file.
    pub fn cacheit_home(&self) -> PathBuf {
        let c = self.cfg.read();
        if !c.home.trim().is_empty() {
            return PathBuf::from(c.home.trim());
        }
        match std::env::var_os("CACHEIT_HOME").filter(|h| !h.is_empty()) {
            Some(h) => PathBuf::from(h),
            None => default_cacheit_home(),
        }
    }

    /// The hub `<cacheit home>/control.json` describes (whether or not it is running).
    fn discover(&self) -> Option<Link> {
        let doc: Value = serde_json::from_slice(&std::fs::read(self.cacheit_home().join("control.json")).ok()?).ok()?;
        Some(Link {
            url: doc["url"].as_str()?.trim_end_matches('/').to_string(),
            token: doc["token"].as_str()?.to_string(),
        })
    }

    /// One request to the hub. `None` when the cache is off, in its ten seconds of rest, or does not answer; a
    /// control file that changed (the daemon was restarted) is read again once before giving up.
    async fn send(
        &self,
        build: impl Fn(&reqwest::Client, &Link) -> reqwest::RequestBuilder,
    ) -> Option<reqwest::Response> {
        let cfg = self.config();
        if !cfg.enabled {
            return None;
        }
        if self.st.lock().down_until.is_some_and(|t| t > Instant::now()) {
            return None;
        }
        let timeout = Duration::from_millis(cfg.timeout_ms.clamp(100, 60_000));
        let mut failed: Option<Link> = None;
        let mut why = "CacheIt is not running (no control file)".to_string();
        // is the daemon certainly not there (no control file, or a refused connection)? A slow one is not "gone".
        let mut gone = true;
        for _ in 0..2 {
            let cached = self.st.lock().link.clone();
            let Some(link) = cached.or_else(|| self.discover()) else {
                break;
            };
            if failed.as_ref() == Some(&link) {
                break; // the control file has not changed: asking again would only wait again
            }
            self.st.lock().link = Some(link.clone());
            match build(&self.http, &link).timeout(timeout).send().await {
                Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => {
                    why = "CacheIt refused the token in its control file".into();
                    gone = false;
                }
                Ok(r) => {
                    self.st.lock().last_error = None;
                    return Some(r);
                }
                Err(e) => {
                    why = format!("CacheIt at {} did not answer: {e}", link.url);
                    gone = e.is_connect();
                }
            }
            self.st.lock().link = None;
            failed = Some(link);
        }
        self.trip(&cfg, why, gone);
        None
    }

    /// Switches the cache off for a while, and starts the daemon when the settings say it may and it is certainly not
    /// running (a daemon that is only slow is left alone). Requests that were already in flight when the first one
    /// failed find the rest period begun and add nothing.
    fn trip(&self, cfg: &Config, why: String, gone: bool) {
        let mut st = self.st.lock();
        if st.down_until.is_some_and(|t| t > Instant::now()) {
            return;
        }
        self.trips.fetch_add(1, Ordering::Relaxed);
        st.down_until = Some(Instant::now() + BREAKER);
        st.last_error = Some(why);
        if gone && cfg.autostart && st.last_spawn.is_none_or(|t| t.elapsed() > RESPAWN) {
            st.last_spawn = Some(Instant::now());
            match self.spawn_daemon(cfg) {
                Ok(pid) => st.spawned_pid = Some(pid),
                Err(e) => {
                    let first = st.last_error.take().unwrap_or_default();
                    st.last_error = Some(format!("{first}; and it could not be started: {e}"));
                }
            }
        }
    }

    /// The `cacheitd` program: the setting, else next to this program, else on the PATH.
    pub fn find_bin(cfg: &Config) -> Option<PathBuf> {
        let exe = if cfg!(windows) { "cacheitd.exe" } else { "cacheitd" };
        if !cfg.bin.trim().is_empty() {
            return Some(PathBuf::from(cfg.bin.trim())).filter(|p| p.is_file());
        }
        if let Some(p) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join(exe)))
        {
            if p.is_file() {
                return Some(p);
            }
        }
        std::env::var_os("PATH")
            .and_then(|path| std::env::split_paths(&path).map(|d| d.join(exe)).find(|p| p.is_file()))
    }

    /// Starts `cacheitd` detached (it keeps running after ModelMistress). Two daemons on one home cannot happen:
    /// cacheitd takes a lock on its home, and a second one exits.
    fn spawn_daemon(&self, cfg: &Config) -> Result<u32, String> {
        let bin = Self::find_bin(cfg).ok_or("cacheitd was not found (set `bin` in cacheit.config.set)")?;
        let home = self.cacheit_home();
        std::fs::create_dir_all(&home).map_err(|e| format!("{}: {e}", home.display()))?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(home.join("cacheitd.log"))
            .map_err(|e| e.to_string())?;
        let mut cmd = std::process::Command::new(&bin);
        cmd.arg("--home")
            .arg(&home)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::from(log));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0008); // CREATE_NO_WINDOW | DETACHED_PROCESS
        }
        spawn_apart(&mut cmd)
            .map(|c| c.id())
            .map_err(|e| format!("{}: {e}", bin.display()))
    }

    /// A value, or `None` for a miss, a daemon that does not answer, or the cache being off. The caller counts hit
    /// and miss (only it knows whether the bytes were usable).
    pub async fn get(&self, f: Feature, ns: &str, key: &str) -> Option<Vec<u8>> {
        let r = self
            .send(|h, l| h.get(object_url(l, ns, key)).bearer_auth(&l.token))
            .await;
        let r = r?; // not answering: the breaker has it (see `trips`)
        match r.status().as_u16() {
            200 => match r.bytes().await {
                Ok(b) => Some(b.to_vec()),
                Err(_) => {
                    self.counter(f).errors.fetch_add(1, Ordering::Relaxed);
                    None
                }
            },
            404 => None,
            _ => {
                self.counter(f).errors.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    pub async fn put(&self, f: Feature, ns: &str, key: &str, bytes: Vec<u8>, ttl_s: u64) {
        let r = self
            .send(|h, l| {
                h.put(object_url(l, ns, key))
                    .bearer_auth(&l.token)
                    .header("X-TTL-Seconds", ttl_s.to_string())
                    .body(bytes.clone())
            })
            .await;
        let c = self.counter(f);
        match r {
            Some(r) if r.status().is_success() => {
                c.puts.fetch_add(1, Ordering::Relaxed);
            }
            Some(_) => {
                c.errors.fetch_add(1, Ordering::Relaxed);
            }
            None => {} // not answering: the breaker has it
        }
    }

    // ---- web_fetch ---------------------------------------------------------------------------------------------

    fn web_key(url: &str) -> String {
        blake3::hash(format!("web\0{url}").as_bytes()).to_hex().to_string()
    }

    /// A page this URL gave earlier (the tool's own answer), when the cache has one.
    pub async fn web_get(&self, url: &str) -> Option<Value> {
        if !self.on(Feature::WebFetch) {
            return None;
        }
        match self
            .get(Feature::WebFetch, WEB_NS, &Self::web_key(url))
            .await
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|v| v["text"].is_string())
        {
            Some(v) => {
                self.note_hit(Feature::WebFetch);
                Some(v)
            }
            None => {
                self.note_miss(Feature::WebFetch);
                None
            }
        }
    }

    pub async fn web_put(&self, url: &str, answer: &Value) {
        if !self.on(Feature::WebFetch) {
            return;
        }
        let ttl = self.cfg.read().web_fetch_ttl_s;
        self.put(
            Feature::WebFetch,
            WEB_NS,
            &Self::web_key(url),
            serde_json::to_vec(answer).unwrap_or_default(),
            ttl,
        )
        .await;
    }

    // ---- status --------------------------------------------------------------------------------------------------

    /// Asks the daemon directly (the breaker is not consulted): is it there, and what does it say.
    async fn probe(&self) -> Result<(Link, Value), String> {
        let link = self
            .discover()
            .ok_or_else(|| format!("no control file in {}", self.cacheit_home().display()))?;
        // (a lock guard must not be alive across the await below: it is read first)
        let timeout = Duration::from_millis(self.cfg.read().timeout_ms.clamp(100, 60_000));
        let r = self
            .http
            .get(format!("{}/v1/health", link.url))
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| format!("{} does not answer: {e}", link.url))?;
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if v["ok"] != json!(true) {
            return Err(format!("{} is not CacheIt's hub", link.url));
        }
        Ok((link, v))
    }

    pub async fn status(&self) -> Value {
        let cfg = self.config();
        let found = Self::find_bin(&cfg);
        let probe = self.probe().await;
        let (reachable, link) = match &probe {
            Ok((_, v)) => (
                true,
                json!({"url": self.discover().map(|l| l.url), "pid": v["pid"], "version": v["version"],
                                        "uptime_s": v["uptime_s"]}),
            ),
            Err(e) => (false, json!({"error": e})),
        };
        if reachable {
            // it answers: the rest period (if any) is over
            self.st.lock().down_until = None;
        }
        let store = if reachable {
            match self
                .send(|h, l| {
                    h.post(format!("{}/v1/call/cache.stats", l.url))
                        .bearer_auth(&l.token)
                        .json(&json!({}))
                })
                .await
            {
                Some(r) => r.json::<Value>().await.ok().map(|v| v["result"].clone()),
                None => None,
            }
        } else {
            None
        };
        let st = self.st.lock();
        json!({
            "enabled": cfg.enabled,
            "cacheit_home": self.cacheit_home(),
            "reachable": reachable,
            "hub": link,
            "binary": found,
            "autostart": cfg.autostart,
            "resting": st.down_until.is_some_and(|t| t > Instant::now()),
            "last_error": st.last_error,
            "started_by_us": st.spawned_pid,
            "features": {
                "embeddings": self.embed.shown(cfg.enabled && cfg.embeddings),
                "web_fetch": self.web.shown(cfg.enabled && cfg.web_fetch),
            },
            "store": store,
            "trips": self.trips.load(Ordering::Relaxed),
        })
    }

    /// Starts the daemon now (when none answers) and waits for it, up to ten seconds.
    pub async fn start(&self) -> Result<Value, String> {
        if let Ok((link, v)) = self.probe().await {
            return Ok(json!({"started": false, "already_running": true, "url": link.url, "pid": v["pid"]}));
        }
        let cfg = self.config();
        let pid = self.spawn_daemon(&cfg)?;
        {
            let mut st = self.st.lock();
            st.last_spawn = Some(Instant::now());
            st.spawned_pid = Some(pid);
        }
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            if let Ok((link, v)) = self.probe().await {
                let mut st = self.st.lock();
                st.down_until = None;
                st.link = None;
                st.last_error = None;
                return Ok(json!({"started": true, "url": link.url, "pid": v["pid"]}));
            }
        }
        Err(format!(
            "cacheitd did not come up within 10 s (see {})",
            self.cacheit_home().join("cacheitd.log").display()
        ))
    }

    /// Removes what this program cached: both namespaces (or one).
    pub async fn clear(&self, which: Option<&str>) -> Result<Value, String> {
        let mut removed = serde_json::Map::new();
        for ns in [EMBED_NS, WEB_NS] {
            if which.is_some_and(|w| w != ns) {
                continue;
            }
            let r = self
                .send(|h, l| {
                    h.post(format!("{}/v1/call/cache.clear", l.url))
                        .bearer_auth(&l.token)
                        .json(&json!({"namespace": ns}))
                })
                .await
                .ok_or("CacheIt does not answer")?;
            let v: Value = r.json().await.map_err(|e| e.to_string())?;
            removed.insert(ns.into(), v["result"]["removed"].clone());
        }
        Ok(Value::Object(removed))
    }
}
