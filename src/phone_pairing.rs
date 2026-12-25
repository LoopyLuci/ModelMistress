//! Pair a phone from the dashboard: the hub runs `mm-overlay serve`, asks it to `pair`, and reports the phrase and the QR text.
//!
//!   pairing.start   {name}   run mm-overlay (once; it stays up so the paired phone can reach the hub) and start a pairing
//!   pairing.status           the state: idle, starting, waiting, paired, declined, failed or stopped; the phrase and QR text
//!   pairing.cancel           stop mm-overlay (and so the pairing)
//!
//! This mm-overlay opens no port, so a phone reaches it through a relay (the `overlay_relays` setting): `pairing.start` is
//! refused while there is none. Once a phone has taken a pairing, `resume` starts mm-overlay again at each hub start.
//!
//! These are owner operations: a peer key reaches the model routes only (see `hub::peer_route`). Nothing about the program comes
//! from the request: the program is the `overlay_program` setting, or `mm-overlay` next to the hub's own program, and its
//! arguments are built here. The only value a request supplies is the phone's name, which is checked before it is written to
//! mm-overlay's input. The key for the phone is made by mm-overlay, which runs this hub's own program (`keys create`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex as SyncMutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex};

use crate::engine::{Fail, Result};
use crate::hub::Hub;

const MAX_NAME: usize = 32;

#[derive(Clone, Debug, Default)]
struct Snapshot {
    state: &'static str,
    name: String,
    phrase: String,
    qr_text: String,
    message: String,
}

impl Snapshot {
    fn json(&self) -> Value {
        json!({
            "state": if self.state.is_empty() { "idle" } else { self.state },
            "name": self.name,
            "phrase": self.phrase,
            "qr_text": self.qr_text,
            "message": self.message,
        })
    }
}

#[derive(Default)]
struct Session {
    snapshot: SyncMutex<Snapshot>,
    stdin: Mutex<Option<ChildStdin>>,
    kill: SyncMutex<Option<oneshot::Sender<()>>>,
    /// The pairing options mm-overlay was started with, and which start it was (a new start retires the old one's cleanup).
    used: SyncMutex<Vec<String>>,
    generation: std::sync::atomic::AtomicU64,
}

/// The options of `mm-overlay serve` that come from the saved settings, and only the ones that are set.
fn pairing_args(s: &crate::engine::Settings) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(h) = &s.pair_host {
        out.extend(["--pair-host".to_string(), h.clone()]);
    }
    if let Some(p) = s.pair_port {
        out.extend(["--pair-port".to_string(), p.to_string()]);
    }
    if let Some(m) = &s.mailbox {
        out.extend(["--mailbox".to_string(), m.clone()]);
    }
    for relay in &s.overlay_relays {
        out.extend(["--relay".to_string(), relay.clone()]);
    }
    out
}

/// Written in the overlay's folder once a phone has taken a pairing: from then on the hub starts mm-overlay by itself.
const PAIRED_MARK: &str = "phone-paired";

fn paired_mark(home: &Path) -> PathBuf {
    home.join("overlay").join(PAIRED_MARK)
}

/// Called when the hub starts: a phone paired earlier can only reach it while mm-overlay runs.
pub async fn resume(hub: &Hub) {
    let settings = hub.engine.settings();
    if settings.overlay_relays.is_empty() || !paired_mark(&hub.engine.home).is_file() {
        return;
    }
    let session = session_of(&hub.engine.home);
    if session.kill.lock().is_some() {
        return;
    }
    if let Err(e) = spawn(hub, &session, pairing_args(&settings)).await {
        eprintln!(
            "model-mistress: cannot start mm-overlay for the paired phone: {}",
            e.message
        );
    }
}

fn sessions() -> &'static SyncMutex<HashMap<PathBuf, Arc<Session>>> {
    static SESSIONS: OnceLock<SyncMutex<HashMap<PathBuf, Arc<Session>>>> = OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

fn session_of(home: &Path) -> Arc<Session> {
    sessions().lock().entry(home.to_path_buf()).or_default().clone()
}

/// A phone's name: 1 to 32 letters, digits, `-` or `_`. It becomes the key's peer name and a word on mm-overlay's input line.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn operations() -> Vec<Value> {
    let op = |id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]| {
        json!({"id": id, "group": "pairing", "summary": summary, "mutating": mutating, "destructive": false,
               "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
    };
    vec![
        op(
            "pairing.start",
            "Pair a phone: runs mm-overlay, makes a hub key for the phone and returns when the phrase is ready (see pairing.status). The program comes from the overlay_program setting, never from the request",
            true,
            json!({"name": {"type": "string", "description": "the phone's name: 1 to 32 letters, digits, - or _ (default phone)"}}),
            &[],
        ),
        op("pairing.status", "The pairing in progress: state, phrase, the QR code's text and a message", false, json!({}), &[]),
        op("pairing.cancel", "Stop mm-overlay and the pairing; a paired phone stops reaching the hub until the next pairing.start or hub start", true, json!({}), &[]),
    ]
}

/// mm-overlay: the `overlay_program` setting, else the program of that name beside this one.
fn program(hub: &Hub) -> Result<PathBuf> {
    let configured = hub.engine.settings().overlay_program.clone();
    let found = match configured {
        Some(path) => Some(path),
        None => std::env::current_exe().ok().and_then(|exe| {
            let name = if cfg!(windows) { "mm-overlay.exe" } else { "mm-overlay" };
            exe.parent().map(|dir| dir.join(name))
        }),
    };
    match found {
        Some(path) if path.is_file() => Ok(path),
        Some(path) => Err(Fail::new(
            404,
            "overlay_missing",
            format!(
                "mm-overlay was not found at {}. Build it (overlay/README.md) and set overlay_program in the settings to its path",
                path.display()
            ),
        )),
        None => Err(Fail::new(404, "overlay_missing", "set overlay_program in the settings to the path of mm-overlay")),
    }
}

/// The hub's own `host:port`, from the control file the hub wrote when it started.
fn hub_address(home: &Path) -> Result<String> {
    let text = std::fs::read(home.join("control.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["url"].as_str().map(str::to_string))
        .ok_or_else(|| Fail::new(503, "no_control_file", "the hub has not written its control.json yet"))?;
    Ok(text.trim_start_matches("http://").trim_end_matches('/').to_string())
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value> {
    let session = session_of(&hub.engine.home);
    match id {
        "pairing.start" => start(hub, &session, a).await,
        "pairing.status" => Ok(session.snapshot.lock().json()),
        "pairing.cancel" => {
            if let Some(kill) = session.kill.lock().take() {
                let _ = kill.send(());
            }
            Ok(session.snapshot.lock().json())
        }
        _ => Err(Fail::not_found(format!("no operation {id}"))),
    }
}

async fn start(hub: &Hub, session: &Arc<Session>, a: &Value) -> Result<Value> {
    if let Some(args) = a.as_object() {
        if let Some(extra) = args.keys().find(|k| k.as_str() != "name") {
            return Err(Fail::invalid(format!("pairing.start takes only a name, not {extra:?}")));
        }
    }
    let name = match a.get("name") {
        None | Some(Value::Null) => "phone".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(Fail::invalid("name must be a string")),
    };
    if !valid_name(&name) {
        return Err(Fail::invalid("name is 1 to 32 letters, digits, - or _"));
    }
    if matches!(session.snapshot.lock().state, "starting" | "waiting") {
        return Err(Fail::new(
            409,
            "pairing_in_progress",
            "a pairing is already waiting for a phone; cancel it first",
        ));
    }
    // The hub's mm-overlay opens no port, so a relay is the only way a phone could reach it.
    if hub.engine.settings().overlay_relays.is_empty() {
        return Err(Fail::new(
            409,
            "no_route",
            "a phone paired now could not connect: set overlay_relays in the settings to a Transferd relay (host:port) that this computer and the phone can both reach",
        ));
    }
    let wanted = pairing_args(&hub.engine.settings());
    // Settings changed since mm-overlay started: start it again with them.
    if session.kill.lock().is_some() && *session.used.lock() != wanted {
        if let Some(kill) = session.kill.lock().take() {
            let _ = kill.send(());
        }
        *session.stdin.lock().await = None;
    }
    let running = session.kill.lock().is_some();
    if !running {
        spawn(hub, session, wanted).await?;
    }
    *session.snapshot.lock() = Snapshot {
        state: "starting",
        name: name.clone(),
        ..Snapshot::default()
    };
    let mut guard = session.stdin.lock().await;
    let stdin = guard
        .as_mut()
        .ok_or_else(|| Fail::new(500, "overlay_stopped", "mm-overlay is not running"))?;
    stdin
        .write_all(format!("pair {name}\n").as_bytes())
        .await
        .map_err(|e| Fail::new(500, "overlay_stopped", format!("cannot talk to mm-overlay: {e}")))?;
    let _ = stdin.flush().await;
    drop(guard);
    // Wait briefly for the phrase, so the answer carries it.
    for _ in 0..150 {
        let snap = session.snapshot.lock().clone();
        if !snap.phrase.is_empty() || matches!(snap.state, "failed" | "stopped") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(session.snapshot.lock().json())
}

async fn spawn(hub: &Hub, session: &Arc<Session>, extra: Vec<String>) -> Result<()> {
    let program = program(hub)?;
    let home = hub.engine.home.clone();
    let address = hub_address(&home)?;
    let me = std::env::current_exe().map_err(|e| Fail::new(500, "io", e.to_string()))?;
    let mut child: Child = Command::new(program)
        .arg("serve")
        .arg("--home")
        .arg(home.join("overlay"))
        .arg("--hub")
        .arg(address)
        .arg("--cli")
        .arg(me)
        .arg("--hub-home")
        .arg(&home)
        .args(&extra)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Fail::new(500, "overlay_start", format!("cannot start mm-overlay: {e}")))?;
    let mine = session.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    *session.used.lock() = extra;
    *session.stdin.lock().await = child.stdin.take();
    let out = child.stdout.take().expect("stdout is piped");
    let (kill, killed) = oneshot::channel();
    *session.kill.lock() = Some(kill);
    let s = session.clone();
    let mark = paired_mark(&home);
    tokio::spawn(async move {
        let mut lines = BufReader::new(out).lines();
        let mut killed = killed;
        loop {
            tokio::select! {
                _ = &mut killed => { let _ = child.kill().await; break; }
                line = lines.next_line() => match line {
                    Ok(Some(text)) => {
                        if text.trim_start().starts_with("paired:") {
                            if let Some(dir) = mark.parent() {
                                let _ = std::fs::create_dir_all(dir);
                            }
                            let _ = std::fs::write(&mark, b"");
                        }
                        read_line(&s, &text);
                    }
                    _ => break,
                },
            }
        }
        let _ = child.wait().await;
        if s.generation.load(std::sync::atomic::Ordering::SeqCst) != mine {
            return; // a newer mm-overlay took over
        }
        *s.stdin.lock().await = None;
        *s.kill.lock() = None;
        let mut snap = s.snapshot.lock();
        if !matches!(snap.state, "paired" | "declined" | "failed") {
            snap.state = "stopped";
            snap.message = "mm-overlay stopped".into();
        }
        snap.phrase.clear();
        snap.qr_text.clear();
    });
    Ok(())
}

fn read_line(session: &Session, line: &str) {
    let line = line.trim();
    let mut snap = session.snapshot.lock();
    if let Some(v) = line.strip_prefix("pairing phrase:") {
        snap.phrase = v.trim().to_string();
        snap.state = "waiting";
    } else if let Some(v) = line.strip_prefix("QR text:") {
        snap.qr_text = v.trim().to_string();
    } else if line.starts_with("paired:") {
        snap.state = "paired";
        snap.message = "the phone took the pairing; it can reach this hub through the overlay".into();
        snap.phrase.clear();
        snap.qr_text.clear();
    } else if line.starts_with("the phone declined") {
        snap.state = "declined";
        snap.message = "the phone declined the pairing; revoke the key made for it if it is not used".into();
        snap.phrase.clear();
        snap.qr_text.clear();
    } else if let Some(v) = line.strip_prefix("pairing failed:") {
        snap.state = "failed";
        snap.message = v.trim().to_string();
        snap.phrase.clear();
        snap.qr_text.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{self, TOKEN};

    #[test]
    fn names_are_checked() {
        for good in ["phone", "Luci-s_phone2", "a"] {
            assert!(valid_name(good), "{good}");
        }
        for bad in ["", " ", "a b", "phone\nquit", "a;b", "../x", "ü", &"x".repeat(33)] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    /// A stand-in for mm-overlay: prints a phrase when told to `pair`, then says it was paired.
    fn fake_program(dir: &Path) -> PathBuf {
        if cfg!(windows) {
            let p = dir.join("fake-overlay.cmd");
            std::fs::write(
                &p,
                "@echo off\r\n> \"%~dp0args.txt\" echo %*\r\necho node: x\r\nset /p line=\r\necho got %line%> \"%~dp0got.txt\"\r\necho pairing phrase: 4217-absurd-aftermath-acme\r\n\
                 echo QR text:        transferd-pair:1?c=4217-absurd-aftermath-acme^&m=wss%%3A%%2F%%2Fx\r\nping -n 3 127.0.0.1 >nul\r\necho paired: the phone took the pairing\r\n\
                 set /p line=\r\n",
            )
            .unwrap();
            p
        } else {
            let p = dir.join("fake-overlay.sh");
            std::fs::write(
                &p,
                "#!/bin/sh\necho \"$@\" > \"$(dirname \"$0\")/args.txt\"\necho 'node: x'\nread line\necho \"got $line\" > \"$(dirname \"$0\")/got.txt\"\necho 'pairing phrase: 4217-absurd-aftermath-acme'\n\
                 echo 'QR text:        transferd-pair:1?c=4217-absurd-aftermath-acme&m=wss%3A%2F%2Fx'\nsleep 2\necho 'paired: the phone took the pairing'\nread line\n",
            )
            .unwrap();
            make_executable(&p);
            p
        }
    }

    #[cfg(unix)]
    fn make_executable(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(not(unix))]
    fn make_executable(_: &Path) {}

    async fn rig(program: Option<PathBuf>) -> (Hub, testing::TestDir) {
        let home = testing::temp_home();
        std::fs::write(home.join("control.json"), br#"{"url":"http://127.0.0.1:9"}"#).unwrap();
        let hub = testing::hub(&home, &[]);
        let mut s = hub.engine.settings();
        s.overlay_relays = vec!["10.0.0.9:5901".into()];
        if let Some(p) = program {
            s.overlay_program = Some(p);
        }
        hub.engine.set_settings(s).unwrap();
        (hub, home)
    }

    #[tokio::test]
    async fn without_a_relay_pairing_is_refused_because_the_phone_could_never_connect() {
        let dir = testing::temp_home();
        let program = fake_program(&dir);
        let (hub, _home) = rig(Some(program)).await;
        let mut s = hub.engine.settings();
        s.overlay_relays.clear();
        hub.engine.set_settings(s).unwrap();
        let e = call(&hub, "pairing.start", &json!({"name": "p"})).await.unwrap_err();
        assert_eq!((e.status, e.code), (409, "no_route"));
        assert!(e.message.contains("overlay_relays"), "{}", e.message);
        assert!(!dir.join("args.txt").exists(), "the program must not have run");
    }

    #[tokio::test]
    async fn after_a_hub_restart_the_overlay_runs_again_for_a_paired_phone_only() {
        let dir = testing::temp_home();
        let program = fake_program(&dir);
        let (hub, home) = rig(Some(program)).await;
        resume(&hub).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!dir.join("args.txt").exists(), "nothing was paired yet");
        std::fs::create_dir_all(home.join("overlay")).unwrap();
        std::fs::write(paired_mark(&home), "").unwrap();
        resume(&hub).await;
        let mut args = String::new();
        for _ in 0..100 {
            args = std::fs::read_to_string(dir.join("args.txt")).unwrap_or_default();
            if args.contains("--relay") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            args.contains("serve") && args.contains("--relay 10.0.0.9:5901"),
            "{args:?}"
        );
        call(&hub, "pairing.cancel", &json!({})).await.unwrap();
    }

    #[test]
    fn relays_are_host_and_port() {
        let check = |relay: &str| {
            let mut s = crate::engine::Settings {
                overlay_relays: vec![relay.into()],
                ..Default::default()
            };
            s.check_pairing().map(|()| s.overlay_relays)
        };
        for ok in ["100.64.0.1:5901", "relay.example.com:7777", "[::1]:7777"] {
            assert_eq!(check(ok).unwrap(), [ok], "{ok}");
        }
        assert!(check("  ").unwrap().is_empty());
        for bad in [
            "relay.example.com",
            ":5901",
            "h:0",
            "h:70000",
            "a b:1",
            "-x:1",
            "wss://h:1",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    async fn wait_for(hub: &Hub, state: &str) -> Value {
        for _ in 0..100 {
            let v = call(hub, "pairing.status", &json!({})).await.unwrap();
            if v["state"] == state {
                return v;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!(
            "never reached {state}: {}",
            call(hub, "pairing.status", &json!({})).await.unwrap()
        );
    }

    #[tokio::test]
    async fn a_valid_pairing_shows_the_phrase_and_then_that_the_phone_took_it() {
        let dir = testing::temp_home();
        let program = fake_program(&dir);
        let (hub, _home) = rig(Some(program)).await;
        let started = call(&hub, "pairing.start", &json!({"name": "my-phone"})).await.unwrap();
        assert_eq!(started["phrase"], "4217-absurd-aftermath-acme", "{started}");
        assert!(
            started["qr_text"]
                .as_str()
                .unwrap_or("")
                .starts_with("transferd-pair:1?"),
            "{started}"
        );
        let done = wait_for(&hub, "paired").await;
        assert_eq!(done["phrase"], "");
        assert!(
            paired_mark(&_home).is_file(),
            "the next hub start must know a phone is paired"
        );
        let got = std::fs::read_to_string(dir.join("got.txt")).unwrap();
        assert!(got.contains("pair my-phone"), "{got}");
        call(&hub, "pairing.cancel", &json!({})).await.unwrap();
    }

    #[tokio::test]
    async fn a_bad_name_is_refused_and_nothing_is_run() {
        let dir = testing::temp_home();
        let program = fake_program(&dir);
        let (hub, _home) = rig(Some(program)).await;
        for name in ["", "a b", "x\nquit", "../../evil", &"n".repeat(40)] {
            let e = call(&hub, "pairing.start", &json!({"name": name})).await.unwrap_err();
            assert_eq!(e.status, 400, "{name:?}");
        }
        assert!(!dir.join("got.txt").exists(), "the program must not have run");
    }

    #[tokio::test]
    async fn the_program_and_its_arguments_do_not_come_from_the_request() {
        let dir = testing::temp_home();
        let program = fake_program(&dir);
        let (hub, _home) = rig(Some(program)).await;
        for extra in [
            "program",
            "args",
            "cli",
            "home",
            "hub",
            "pair_host",
            "pair_port",
            "mailbox",
            "--mailbox",
        ] {
            let e = call(&hub, "pairing.start", &json!({"name": "p", extra: "/bin/evil"}))
                .await
                .unwrap_err();
            assert_eq!(e.status, 400, "{extra}");
        }
        assert!(!dir.join("got.txt").exists());
    }

    #[test]
    fn a_set_value_is_passed_and_an_unset_one_is_not() {
        let mut s = crate::engine::Settings::default();
        assert!(pairing_args(&s).is_empty());
        s.pair_host = Some("192.168.1.20".into());
        assert_eq!(pairing_args(&s), ["--pair-host", "192.168.1.20"]);
        s.pair_port = Some(4443);
        s.mailbox = Some("wss://10.0.0.5:4443#sha256-abc".into());
        assert_eq!(
            pairing_args(&s),
            [
                "--pair-host",
                "192.168.1.20",
                "--pair-port",
                "4443",
                "--mailbox",
                "wss://10.0.0.5:4443#sha256-abc"
            ]
        );
    }

    #[test]
    fn the_pairing_settings_are_checked_and_empty_means_unset() {
        let mut s = crate::engine::Settings {
            pair_host: Some("  ".into()),
            mailbox: Some("".into()),
            ..Default::default()
        };
        s.check_pairing().unwrap();
        assert!(s.pair_host.is_none() && s.mailbox.is_none());
        for host in ["not-an-ip", "1.2.3.4 --evil", "host.local"] {
            let mut s = crate::engine::Settings {
                pair_host: Some(host.into()),
                ..Default::default()
            };
            assert!(s.check_pairing().is_err(), "{host}");
        }
        for ok in ["192.168.1.20", "::1"] {
            let mut s = crate::engine::Settings {
                pair_host: Some(ok.into()),
                ..Default::default()
            };
            s.check_pairing().unwrap();
        }
        let mut s = crate::engine::Settings {
            pair_port: Some(0),
            ..Default::default()
        };
        assert!(s.check_pairing().is_err());
        let print = "ab".repeat(32);
        let bad = [
            format!("https://x:1#{print}"),
            "wss://x:1".to_string(),
            format!("wss://#{print}"),
            format!("wss://x:1#{print} b"),
            "x".to_string(),
            // What mm-overlay refuses is refused here, not first when a phone is being paired.
            "wss://x:1#abc".to_string(),
            format!("wss://x:1#{}", &print[1..]),
            format!("wss://x:1#{}g", &print[1..]),
            format!("wss://x:1#sha256-{print}"),
        ];
        for bad in bad {
            let mut s = crate::engine::Settings {
                mailbox: Some(bad.clone()),
                ..Default::default()
            };
            assert!(s.check_pairing().is_err(), "{bad}");
        }
        for ok in [print.clone(), print.to_uppercase(), ["AB"; 32].join(":")] {
            let mut s = crate::engine::Settings {
                mailbox: Some(format!("wss://10.0.0.5:4443#{ok}")),
                ..Default::default()
            };
            s.check_pairing().unwrap();
        }
        assert!(serde_json::from_value::<crate::engine::Settings>(json!({"pair_port": 70000})).is_err());
    }

    #[tokio::test]
    async fn the_hub_refuses_to_save_an_invalid_port_or_host() {
        let (hub, _home) = rig(None).await;
        let mut s = hub.engine.settings();
        s.pair_port = Some(0);
        assert_eq!(hub.engine.set_settings(s).unwrap_err().status, 400);
        let mut s = hub.engine.settings();
        s.pair_host = Some("nope".into());
        assert_eq!(hub.engine.set_settings(s).unwrap_err().status, 400);
        let mut s = hub.engine.settings();
        s.pair_host = Some("10.0.0.2".into());
        s.pair_port = Some(4443);
        hub.engine.set_settings(s).unwrap();
        assert_eq!(hub.engine.settings().pair_port, Some(4443));
    }

    #[tokio::test]
    async fn a_missing_program_is_reported_with_how_to_fix_it() {
        let (hub, home) = rig(Some(PathBuf::from("does-not-exist-mm-overlay"))).await;
        let e = call(&hub, "pairing.start", &json!({"name": "p"})).await.unwrap_err();
        assert_eq!((e.status, e.code), (404, "overlay_missing"));
        assert!(e.message.contains("overlay_program"), "{}", e.message);
        drop(home);
    }

    #[tokio::test]
    async fn only_the_owner_can_use_it_over_http() {
        let home = testing::temp_home();
        let hub = testing::hub(&home, &[]);
        let (addr, _server) = testing::serve(hub.clone()).await;
        let http = reqwest::Client::new();
        let key = hub.keys.create("alice", Default::default(), vec![], "test").unwrap().1;
        let url = format!("http://{addr}/v1/call/pairing.status");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&key)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
        assert_eq!(http.post(&url).json(&json!({})).send().await.unwrap().status(), 401);
        assert_eq!(
            http.post(&url)
                .bearer_auth(TOKEN)
                .json(&json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            200
        );
    }
}
