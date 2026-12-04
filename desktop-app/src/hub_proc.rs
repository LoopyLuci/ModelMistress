//! The app's hub lifecycle: use the hub that already runs (found through its control file), else start the
//! `model-mistress` program that ships next to the app, and stop it again on quit only if the app started it.
//! With `start_hub` off (`<home>/desktop.json`, or `MM_DESKTOP_START_HUB=0`) the app never starts a hub: it waits
//! for one that something else starts (the Scheduled Task), and checks again when the user asks.
//!
//! The decisions (`plan`, `should_stop`, the control file and config parsing) are plain functions with tests;
//! `Shell` does the process work around them.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use model_mistress::client::Client;
use serde::Serialize;
use serde_json::Value;
use tokio::sync::watch;

/// With `start_hub` off: how long the app waits for a hub to appear, and how often it checks.
const WAIT_FOR_HUB: Duration = Duration::from_secs(90);
const WAIT_POLL: Duration = Duration::from_secs(2);

/// What `<home>/control.json` says about a hub.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Control {
    pub url: String,
    pub token: String,
    pub pid: Option<u32>,
}

pub fn parse_control(bytes: &[u8]) -> Option<Control> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    Some(Control {
        url: v["url"].as_str()?.trim_end_matches('/').to_string(),
        token: v["token"].as_str()?.to_string(),
        pid: v["pid"].as_u64().map(|p| p as u32),
    })
}

pub fn read_control(home: &Path) -> Option<Control> {
    parse_control(&std::fs::read(home.join("control.json")).ok()?)
}

/// What to do at start.
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// A hub answers: use it, leave it running at quit.
    Attach,
    /// Start this program as the hub.
    Spawn(PathBuf),
    /// No program shipped with the app (a development build): run the hub inside the app.
    Embedded,
    /// No hub answers and the app may not start one: wait for a hub that something else starts.
    Wait,
}

/// `may_start` is `start_hub`: when it is off, nothing is started, whatever is installed.
pub fn plan(hub_answers: bool, bundled: Option<PathBuf>, may_start: bool) -> Plan {
    match (hub_answers, bundled) {
        (true, _) => Plan::Attach,
        (false, _) if !may_start => Plan::Wait,
        (false, Some(bin)) => Plan::Spawn(bin),
        (false, None) => Plan::Embedded,
    }
}

/// `model-mistress(.exe)` in the folder of the app's own executable.
pub fn bundled_hub(app_exe: &Path) -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "model-mistress.exe"
    } else {
        "model-mistress"
    };
    let p = app_exe.parent()?.join(name);
    p.is_file().then_some(p)
}

/// A hub the app did not start is never stopped; one it started is, unless the user asked to keep it running.
pub fn should_stop(started_by_app: bool, stop_on_quit: bool) -> bool {
    started_by_app && stop_on_quit
}

/// A yes/no setting of `<home>/desktop.json`, `{"<key>": false}`, or `default` when the file does not say. The
/// environment variable `env` wins when it is set: `0`, `false`, `no` or `off` say no, anything else yes.
fn flag(config: Option<&[u8]>, key: &str, env: Option<&str>, default: bool) -> bool {
    if let Some(e) = env {
        return !matches!(e.trim(), "0" | "false" | "no" | "off");
    }
    config
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .and_then(|v| v[key].as_bool())
        .unwrap_or(default)
}

/// The app's own settings, `<home>/desktop.json`: `{"stop_hub_on_quit": true}`. `MM_STOP_HUB_ON_QUIT=0|1` wins.
pub fn stop_on_quit(config: Option<&[u8]>, env: Option<&str>) -> bool {
    flag(config, "stop_hub_on_quit", env, true)
}

/// May the app start a hub when none answers: `{"start_hub": false}` in `<home>/desktop.json` says no, and
/// `MM_DESKTOP_START_HUB=0|1` wins. The app then only attaches to a hub something else started.
pub fn may_start_hub(config: Option<&[u8]>, env: Option<&str>) -> bool {
    flag(config, "start_hub", env, true)
}

/// `Waiting`: `start_hub` is off and no hub answers yet, so the app waits for one (and starts nothing).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "phase", rename_all = "lowercase")]
pub enum Phase {
    Starting,
    Waiting,
    Ready { url: String, started_by_app: bool },
    Failed { message: String },
}

pub struct Shell {
    pub home: PathBuf,
    child: Mutex<Option<Child>>,
    phase: watch::Sender<Phase>,
    /// How long to wait for a hub when the app may not start one, and how often to check (tests shorten them).
    wait_limit: Duration,
    wait_poll: Duration,
}

impl Shell {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            child: Mutex::new(None),
            phase: watch::channel(Phase::Starting).0,
            wait_limit: WAIT_FOR_HUB,
            wait_poll: WAIT_POLL,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase.borrow().clone()
    }

    /// Every change of the phase, for the window to show.
    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.phase.subscribe()
    }

    fn set(&self, p: Phase) {
        self.phase.send_replace(p);
    }

    pub fn started_by_app(&self) -> bool {
        self.child.lock().unwrap().is_some()
    }

    /// Wait until the hub is up (or the start failed) and say where it is.
    pub async fn ready(&self) -> Result<Control> {
        let mut rx = self.phase.subscribe();
        loop {
            let p = rx.borrow_and_update().clone();
            match p {
                Phase::Ready { .. } => {
                    return read_control(&self.home).ok_or_else(|| anyhow!("the hub's control file is gone"))
                }
                Phase::Failed { message } => bail!(message),
                Phase::Starting | Phase::Waiting => {}
            }
            rx.changed().await.map_err(|_| anyhow!("the app is closing"))?;
        }
    }

    /// Find or start the hub; the outcome is the phase. `embedded` runs the in-process hub (development builds).
    /// `start_hub` is read now, so a retry after a change in `desktop.json` follows it.
    pub async fn start(&self, app_exe: Option<&Path>, embedded: impl Future<Output = Result<()>>) {
        let cfg = std::fs::read(self.home.join("desktop.json")).ok();
        let env = std::env::var("MM_DESKTOP_START_HUB").ok();
        self.start_with(app_exe, may_start_hub(cfg.as_deref(), env.as_deref()), embedded)
            .await
    }

    /// `start` with the `start_hub` decision given.
    async fn start_with(&self, app_exe: Option<&Path>, may_start: bool, embedded: impl Future<Output = Result<()>>) {
        self.set(Phase::Starting);
        match self.start_inner(app_exe, may_start, embedded).await {
            Ok(started) => {
                let url = read_control(&self.home).map(|c| c.url).unwrap_or_default();
                self.set(Phase::Ready {
                    url,
                    started_by_app: started,
                });
            }
            Err(e) => self.set(Phase::Failed {
                message: format!("{e:#}"),
            }),
        }
    }

    async fn start_inner(
        &self,
        app_exe: Option<&Path>,
        may_start: bool,
        embedded: impl Future<Output = Result<()>>,
    ) -> Result<bool> {
        let answers = hub_answers(&self.home).await;
        match plan(answers, app_exe.and_then(bundled_hub), may_start) {
            Plan::Attach => Ok(false),
            Plan::Wait => {
                note(
                    &self.home,
                    "start: no hub answers and start_hub is off; waiting for one",
                );
                self.set(Phase::Waiting);
                self.wait_for_hub().await?;
                Ok(false)
            }
            Plan::Embedded => {
                embedded.await?;
                Ok(false)
            }
            Plan::Spawn(bin) => {
                self.spawn(&bin).await?;
                Ok(true)
            }
        }
    }

    /// Check for a hub every `wait_poll` until one answers, for `wait_limit` at most. Starts nothing.
    async fn wait_for_hub(&self) -> Result<()> {
        let deadline = Instant::now() + self.wait_limit;
        loop {
            if hub_answers(&self.home).await {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!(
                    "no ModelMistress hub answered within {} seconds. This app does not start one (start_hub is off in {}): start the hub, then press Try again.",
                    self.wait_limit.as_secs(),
                    self.home.join("desktop.json").display()
                );
            }
            tokio::time::sleep(self.wait_poll).await;
        }
    }

    async fn spawn(&self, bin: &Path) -> Result<()> {
        std::fs::create_dir_all(&self.home)?;
        let _ = std::fs::remove_file(self.home.join("control.json")); // a dead hub's
        let log_path = self.home.join("desktop-hub.log");
        let log = std::fs::File::create(&log_path).with_context(|| format!("cannot write {}", log_path.display()))?;
        let mut cmd = Command::new(bin);
        cmd.args(["serve", "--host", "127.0.0.1", "--port", "0"])
            .env("MM_HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = cmd
            .spawn()
            .with_context(|| format!("cannot start the hub program {}", bin.display()))?;
        let pid = child.id();
        *self.child.lock().unwrap() = Some(child);
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if let Some(status) = self
                .child
                .lock()
                .unwrap()
                .as_mut()
                .and_then(|c| c.try_wait().ok().flatten())
            {
                *self.child.lock().unwrap() = None;
                bail!("the hub program exited at start ({status}).\n{}", log_tail(&log_path));
            }
            if read_control(&self.home).is_some_and(|c| c.pid == Some(pid)) && hub_answers(&self.home).await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        self.kill_child();
        bail!(
            "the hub did not answer /v1/health within 90 seconds.\n{}",
            log_tail(&log_path)
        )
    }

    fn kill_child(&self) {
        if let Some(mut c) = self.child.lock().unwrap().take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Stop the hub this app started (gracefully, so it unloads its models; killed if it does not leave in 10 s).
    /// A hub the app did not start is left alone. Returns whether one was stopped.
    pub async fn stop_owned(&self) -> bool {
        if !self.started_by_app() {
            return false;
        }
        if let Some(c) = read_control(&self.home) {
            let _ = Client::new(&c.url, &c.token).stop().await;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            let gone = {
                let mut g = self.child.lock().unwrap();
                match g.as_mut() {
                    Some(c) => c.try_wait().ok().flatten().is_some(),
                    None => true,
                }
            };
            if gone {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.kill_child();
        let _ = std::fs::remove_file(self.home.join("control.json"));
        true
    }

    /// At quit: stop the hub if policy says so.
    pub async fn on_quit(&self) {
        note(&self.home, &format!("quit: started_by_app={}", self.started_by_app()));
        let cfg = std::fs::read(self.home.join("desktop.json")).ok();
        let env = std::env::var("MM_STOP_HUB_ON_QUIT").ok();
        if should_stop(self.started_by_app(), stop_on_quit(cfg.as_deref(), env.as_deref())) {
            let stopped = self.stop_owned().await;
            note(&self.home, &format!("quit: hub stopped={stopped}"));
        }
    }
}

/// One line in `<home>/desktop-app.log`, for finding out afterwards what the app did.
pub fn note(home: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("desktop-app.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Does the hub named by the control file answer `/v1/health`?
pub async fn hub_answers(home: &Path) -> bool {
    let Some(c) = read_control(home) else { return false };
    let Ok(http) = reqwest::Client::builder().timeout(Duration::from_secs(3)).build() else {
        return false;
    };
    match http.get(format!("{}/v1/health", c.url)).send().await {
        Ok(r) => r.status().is_success(),
        Err(_) => false,
    }
}

fn log_tail(p: &Path) -> String {
    let text = std::fs::read_to_string(p).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(8)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_file_is_parsed() {
        let c = parse_control(br#"{"url":"http://127.0.0.1:5000/","token":"t","pid":7,"api":1}"#).unwrap();
        assert_eq!(
            (c.url.as_str(), c.token.as_str(), c.pid),
            ("http://127.0.0.1:5000", "t", Some(7))
        );
        assert!(parse_control(br#"{"url":"x"}"#).is_none());
        assert!(parse_control(b"not json").is_none());
    }

    #[test]
    fn a_running_hub_is_used_before_anything_is_started() {
        let bin = Some(PathBuf::from("model-mistress.exe"));
        assert_eq!(plan(true, bin.clone(), true), Plan::Attach);
        assert_eq!(
            plan(false, bin.clone(), true),
            Plan::Spawn(PathBuf::from("model-mistress.exe"))
        );
        assert_eq!(plan(false, None, true), Plan::Embedded);
    }

    #[test]
    fn with_start_hub_off_nothing_is_started_only_waited_for() {
        let bin = Some(PathBuf::from("model-mistress.exe"));
        // no hub answers: the bundled program and the embedded hub both stay unstarted
        assert_eq!(plan(false, bin, false), Plan::Wait);
        assert_eq!(plan(false, None, false), Plan::Wait);
        // a hub that answers is still used
        assert_eq!(
            plan(true, Some(PathBuf::from("model-mistress.exe")), false),
            Plan::Attach
        );
    }

    #[test]
    fn start_hub_is_configurable_like_stop_on_quit() {
        assert!(may_start_hub(None, None));
        assert!(!may_start_hub(Some(br#"{"start_hub": false}"#), None));
        assert!(may_start_hub(Some(br#"{"start_hub": true}"#), None));
        assert!(may_start_hub(Some(b"garbage"), None));
        assert!(
            may_start_hub(Some(br#"{"start_hub": "no"}"#), None),
            "only a JSON false says no"
        );
        assert!(!may_start_hub(None, Some("0")));
        assert!(!may_start_hub(None, Some(" off ")));
        assert!(!may_start_hub(Some(br#"{"start_hub": true}"#), Some("false")));
        assert!(may_start_hub(Some(br#"{"start_hub": false}"#), Some("1")));
    }

    #[tokio::test]
    async fn a_hub_that_may_not_be_started_is_never_spawned() {
        let d = model_mistress::testing::TestDir::new("mm-desktop-test-wait");
        // a bundled hub next to the app: it would be spawned if the app were allowed to start one
        let name = if cfg!(windows) {
            "model-mistress.exe"
        } else {
            "model-mistress"
        };
        let exe = d.join("app.exe");
        std::fs::write(d.join(name), b"x").unwrap();
        let mut shell = Shell::new(d.clone());
        shell.wait_limit = Duration::from_millis(80);
        shell.wait_poll = Duration::from_millis(10);
        let embedded_ran = std::cell::Cell::new(false);
        shell
            .start_with(Some(exe.as_path()), false, async {
                embedded_ran.set(true);
                Ok(())
            })
            .await;
        match shell.phase() {
            Phase::Failed { message } => assert!(message.contains("no ModelMistress hub answered"), "{message}"),
            other => panic!("expected the error screen, got {other:?}"),
        }
        assert!(!embedded_ran.get(), "the in-app hub was not started");
        assert!(!shell.started_by_app());
        // spawn() creates the hub's log before it starts the program, so its absence shows nothing was started
        assert!(!d.join("desktop-hub.log").exists(), "the hub program was not started");
    }

    #[tokio::test]
    async fn a_hub_that_starts_while_the_app_waits_is_attached_to() {
        let hub_home = model_mistress::testing::temp_home();
        let hub = model_mistress::testing::hub(&hub_home, &[]);
        let (addr, server) = model_mistress::testing::serve(hub).await;
        let d = model_mistress::testing::TestDir::new("mm-desktop-test-attach");
        let mut shell = Shell::new(d.clone());
        shell.wait_limit = Duration::from_secs(10);
        shell.wait_poll = Duration::from_millis(10);
        // the Scheduled Task's hub comes up a moment later and writes its control file
        let token = model_mistress::testing::TOKEN;
        let control = format!(r#"{{"url":"http://{addr}","token":"{token}","pid":1}}"#);
        let control_path = d.join("control.json");
        let later = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            std::fs::write(control_path, control).unwrap();
        });
        let embedded_ran = std::cell::Cell::new(false);
        shell
            .start_with(None, false, async {
                embedded_ran.set(true);
                Ok(())
            })
            .await;
        later.await.unwrap();
        server.abort();
        match shell.phase() {
            Phase::Ready { url, started_by_app } => {
                assert_eq!(url, format!("http://{addr}"));
                assert!(!started_by_app, "the app attached to the hub, it did not start it");
            }
            other => panic!("expected the hub to be attached, got {other:?}"),
        }
        assert!(!embedded_ran.get());
        assert!(!shell.started_by_app());
    }

    #[test]
    fn only_a_hub_the_app_started_is_stopped() {
        assert!(should_stop(true, true));
        assert!(!should_stop(true, false));
        assert!(!should_stop(false, true));
        assert!(!should_stop(false, false));
    }

    #[test]
    fn stop_on_quit_is_configurable() {
        assert!(stop_on_quit(None, None));
        assert!(!stop_on_quit(Some(br#"{"stop_hub_on_quit": false}"#), None));
        assert!(stop_on_quit(Some(b"garbage"), None));
        assert!(!stop_on_quit(Some(br#"{"stop_hub_on_quit": true}"#), Some("0")));
        assert!(stop_on_quit(Some(br#"{"stop_hub_on_quit": false}"#), Some("1")));
    }

    #[test]
    fn the_bundled_hub_is_the_program_next_to_the_app() {
        let d = model_mistress::testing::TestDir::new("mm-desktop-test");
        let exe = d.join("app.exe");
        assert!(bundled_hub(&exe).is_none());
        let name = if cfg!(windows) {
            "model-mistress.exe"
        } else {
            "model-mistress"
        };
        std::fs::write(d.join(name), b"x").unwrap();
        assert_eq!(bundled_hub(&exe), Some(d.join(name)));
    }

    #[tokio::test]
    async fn a_missing_hub_does_not_answer_and_ready_reports_failure() {
        let d = model_mistress::testing::TestDir::new("mm-desktop-test-home");
        assert!(!hub_answers(&d).await);
        let shell = Shell::new(d.clone());
        shell
            .start_with(None, true, async { Err(anyhow!("no hub could be started")) })
            .await;
        let e = shell.ready().await.unwrap_err();
        assert!(format!("{e}").contains("no hub could be started"));
        assert!(!shell.stop_owned().await, "nothing was started, so nothing is stopped");
    }
}
