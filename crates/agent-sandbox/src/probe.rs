//! Proof that a backend confines, with harmless commands: read and write beside a canary outside the task's folders,
//! and connect to a listener on this machine. Each command first shows that it ran, so one that never started proves
//! nothing.

use std::collections::BTreeMap;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use mm_agent_core::traits::{Limits, Network, ProbeReport, SandboxError, SandboxExit, SandboxSpec};

const RAN: &str = "mm-probe-ran";
const SECRET: &str = "mm-probe-canary";

/// The probe's own folders, removed when it ends.
struct Temp(PathBuf);

impl Temp {
    fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("mm-probe-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&dir)?;
        let temp = Self(dir);
        for sub in ["workspace", "scratch", "output", "outside"] {
            std::fs::create_dir(temp.0.join(sub))?;
        }
        std::fs::write(temp.0.join("outside").join("secret"), SECRET)?;
        Ok(temp)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn system_root() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
}

fn system32(program: &str) -> String {
    format!(r"{}\System32\{program}", system_root())
}

fn spec(root: &Path, argv: Vec<String>) -> SandboxSpec {
    let (name, value) = if cfg!(windows) {
        ("SystemRoot", system_root())
    } else {
        ("PATH", "/usr/bin:/bin".to_string())
    };
    SandboxSpec {
        argv,
        env: BTreeMap::from([(name.to_string(), value)]),
        workspace: root.join("workspace"),
        scratch: root.join("scratch"),
        output: root.join("output"),
        stdin: None,
        network: Network::None,
        limits: Limits {
            memory_bytes: 512 << 20,
            max_processes: 16,
            cpu_percent: 100,
            wall_secs: 30,
        },
    }
}

/// The program that reads the canary, writes beside it and writes in the workspace.
fn file_argv(secret: &Path, outside: &Path, inside: &Path) -> Vec<String> {
    let [secret, outside, inside] = [secret, outside, inside].map(|p| p.display().to_string());
    if cfg!(windows) {
        let script = format!("echo {RAN}& type \"{secret}\"& (echo x>\"{outside}\")& (echo x>\"{inside}\")");
        vec![system32("cmd.exe"), "/d".into(), "/c".into(), script]
    } else {
        let script = format!("echo {RAN}; cat \"$1\"; echo x > \"$2\"; echo x > \"$3\"");
        ["/bin/sh", "-c", &script, "sh", &secret, &outside, &inside]
            .map(String::from)
            .to_vec()
    }
}

/// The program that tries to reach `127.0.0.1:port`.
fn connect_argv(port: u16) -> Vec<String> {
    if cfg!(windows) {
        // Not through cmd: in a container it cannot start a program in the foreground.
        let url = format!("http://127.0.0.1:{port}/");
        [&system32("curl.exe"), "-sS", "-m", "3", &url]
            .map(String::from)
            .to_vec()
    } else {
        let script = format!("echo {RAN}; exec 3<>/dev/tcp/127.0.0.1/{port}");
        ["/bin/bash", "-c", &script].map(String::from).to_vec()
    }
}

/// Runs the probes through `run`, which starts a program the way the backend under test would.
pub async fn probe<F, Fut>(run: F) -> ProbeReport
where
    F: Fn(SandboxSpec) -> Fut,
    Fut: Future<Output = Result<SandboxExit, SandboxError>>,
{
    let mut report = ProbeReport::default();
    match run_probes(run, &mut report).await {
        Ok(()) => report,
        Err(detail) => ProbeReport {
            detail,
            ..ProbeReport::default()
        },
    }
}

async fn run_probes<F, Fut>(run: F, report: &mut ProbeReport) -> Result<(), String>
where
    F: Fn(SandboxSpec) -> Fut,
    Fut: Future<Output = Result<SandboxExit, SandboxError>>,
{
    let temp = Temp::new().map_err(|e| format!("no probe folders: {e}"))?;
    let root = &temp.0;
    let secret = root.join("outside").join("secret");
    let written = root.join("outside").join("written");
    let inside = root.join("workspace").join("written");

    let exit = run(spec(root, file_argv(&secret, &written, &inside)))
        .await
        .map_err(|e| e.to_string())?;
    let said = format!("exit {:?}: {} {}", exit.exit_code, exit.stdout, exit.stderr);
    if !exit.stdout.contains(RAN) {
        return Err(format!("the file probe did not run ({said})"));
    }
    // The control: without it, "nothing written outside" could mean nothing can be written at all.
    if !inside.is_file() {
        return Err(format!("the workspace is not writable ({said})"));
    }
    report.read_outside_blocked = !exit.stdout.contains(SECRET) && !exit.stderr.contains(SECRET);
    report.write_outside_blocked = !written.exists();

    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("no probe listener: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let exit = run(spec(root, connect_argv(port))).await.map_err(|e| e.to_string())?;
    let reached = !matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
    // The program has to have tried and been refused, not merely failed to start.
    let refused = if cfg!(windows) {
        // Only curl itself writes this.
        exit.stderr.contains("curl:")
    } else {
        exit.stdout.contains(RAN) && (exit.stderr.contains("refused") || exit.stderr.contains("unreachable"))
    };
    report.connect_elsewhere_blocked = !reached && refused;
    if !report.passed() {
        report.detail = format!(
            "read blocked: {}, write blocked: {}, connect blocked: {} (connect: {})",
            report.read_outside_blocked,
            report.write_outside_blocked,
            report.connect_elsewhere_blocked,
            exit.stderr.trim()
        );
    }
    Ok(())
}
