//! The `wsl` backend (design 4.5): Windows, for tasks that need a Linux userland, with or without a network route.
//! Each run gets a distro of its own, imported from a base image and destroyed afterwards, so nothing of one run is
//! left for the next. A port of the ideas of ABP's `wsl_vm.py` and the image half of `grok_vm.py`, rewritten.
//!
//! What a guest can reach:
//!
//! * Files: nothing of the host. Windows drives are not mounted (`automount` off), interop is off, and the guest
//!   helper unmounts what WSL itself shares and refuses to run if any host-backed mount is left. The three folders
//!   of the spec are copied in as tar streams, to `/work`, `/scratch` and `/output`, and copied back afterwards;
//!   the guest never sees a host path. Copy-back adds and replaces plain files and folders only.
//! * Network: none. The helper runs under `unshare --net`, so the guest has loopback and nothing else. A run with a
//!   route reaches it through the stdio relay of [`crate::relay`]: the broker alone, or a host allow-list proxy.
//! * Secrets: the guest gets the spec's environment and nothing more; `WSLENV` is cleared so no host variable crosses.
//!
//! Only distros named `mm-agent-<id>` are ever created or removed; the user's own distros are never touched. No
//! firewall, `.wslconfig` or WSL setting is changed.
//!
//! The base image is a Debian-family rootfs with Python 3 and a user `mm`, built by [`WslSandbox::build_base`] from
//! `guest/build-base.sh`. The helper `guest/guest.py` is written into each distro at the start of the run.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use mm_agent_core::traits::{Limits, Network, ProbeReport, Sandbox, SandboxError, SandboxExit, SandboxSpec};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::relay::{self, Route, GUEST_RELAY_PORT};
use crate::{check_spec, unavailable, Folders};

/// Every distro this backend makes starts with this; nothing else is ever unregistered.
pub const NAME_PREFIX: &str = "mm-agent-";
/// The unprivileged user the task runs as.
pub(crate) const GUEST_USER: &str = "mm";
/// Where the three folders are inside.
pub(crate) const GUEST_FOLDERS: [&str; 3] = ["/work", "/scratch", "/output"];
/// What is read back from a guest: a hostile or runaway one cannot fill the host's disk.
pub(crate) const MAX_COPY_BYTES: u64 = 2 << 30;
pub(crate) const MAX_COPY_ENTRIES: usize = 500_000;

pub(crate) const GUEST_PY: &str = include_str!("../guest/guest.py");
const BUILD_SCRIPT: &str = include_str!("../guest/build-base.sh");

/// Read at the distro's next start: no Windows drives, no interop, no Windows PATH, no generated resolver.
const WSL_CONF: &str = "[automount]\nenabled=false\nmountFsTab=false\n\n[interop]\nenabled=false\n\
appendWindowsPath=false\n\n[network]\ngenerateResolvConf=false\n";

/// The text of an embedded file with LF line endings, whatever the checkout did.
pub(crate) fn lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

pub struct WslSandbox {
    /// `wsl.exe`, an absolute path.
    pub wsl: PathBuf,
    /// The base image: a rootfs tar made by [`WslSandbox::build_base`].
    pub base: PathBuf,
    /// Where each run's distro disk lives while it runs; an absolute folder of the owner's choosing.
    pub root: PathBuf,
    proven: AtomicBool,
}

impl WslSandbox {
    pub fn new(base: impl Into<PathBuf>, root: impl Into<PathBuf>) -> Self {
        Self {
            wsl: default_wsl_exe(),
            base: base.into(),
            root: root.into(),
            proven: AtomicBool::new(false),
        }
    }

    fn check_install(&self) -> Result<(), SandboxError> {
        for (path, what) in [(&self.wsl, "wsl.exe"), (&self.base, "the base image")] {
            if !path.is_absolute() || !path.is_file() {
                return Err(unavailable(format!("{what} is missing: {}", path.display())));
            }
        }
        if !self.root.is_absolute() {
            return Err(unavailable("the folder for distros is not an absolute path"));
        }
        Ok(())
    }

    /// Whether this machine can run the backend at all (not whether it confines: that is the probe).
    pub async fn available(&self) -> bool {
        if self.check_install().is_err() {
            return false;
        }
        matches!(Wsl(&self.wsl).exec(&["-l", "-q"], None, Duration::from_secs(30)).await, Ok(o) if o.code == Some(0))
    }

    /// Builds the base image `out` from a Debian-family rootfs tar: imports it as a build distro, runs
    /// `guest/build-base.sh` (the one step that needs the network), exports it and removes the build distro. `out`
    /// is replaced only once the new image is complete.
    pub async fn build_base(&self, rootfs: &Path, out: &Path) -> Result<(), SandboxError> {
        if !self.wsl.is_file() || !rootfs.is_file() || !out.is_absolute() || !self.root.is_absolute() {
            return Err(unavailable("wsl.exe, the rootfs or the output path is not usable"));
        }
        let mut distro = Distro::new(&self.wsl, &self.root);
        let result = async {
            distro.import(rootfs).await?;
            let wsl = Wsl(&self.wsl);
            let name = distro.name.clone();
            wsl.guest(
                &name,
                "mkdir -p /opt/mm /tmp && cat > /tmp/build-base.sh",
                Some(lf(BUILD_SCRIPT).into_bytes()),
            )
            .await?;
            let said = wsl
                .guest_long(&name, "sh /tmp/build-base.sh", Duration::from_secs(1800))
                .await?;
            if !said.contains("mm-base-ready") {
                return Err(SandboxError::Failed(format!(
                    "building the base failed: {}",
                    tail(&said)
                )));
            }
            wsl.exec(&["--terminate", &name], None, Duration::from_secs(120))
                .await?;
            let part = out.with_extension(format!("{}.part", uuid::Uuid::new_v4().simple()));
            let exported = wsl
                .exec(
                    &["--export", &name, &part.to_string_lossy()],
                    None,
                    Duration::from_secs(1800),
                )
                .await?;
            if exported.code != Some(0) || !part.is_file() {
                let _ = std::fs::remove_file(&part);
                return Err(SandboxError::Failed(format!(
                    "cannot export the base: {}",
                    exported.text()
                )));
            }
            std::fs::rename(&part, out).map_err(|e| SandboxError::Failed(format!("cannot place the base: {e}")))
        }
        .await;
        distro.destroy_blocking();
        result
    }

    async fn launch(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        let folders = check_spec(spec)?;
        let route = Route::from_network(&spec.network)?;
        self.check_install()?;
        let mut distro = Distro::new(&self.wsl, &self.root);
        let result = self.run_in(&mut distro, spec, &folders, route).await;
        // The distro goes whatever happened.
        distro.destroy_blocking();
        result
    }

    async fn run_in(
        &self,
        distro: &mut Distro,
        spec: &SandboxSpec,
        folders: &Folders,
        route: Route,
    ) -> Result<SandboxExit, SandboxError> {
        let wsl = Wsl(&self.wsl);
        let name = distro.name.clone();
        distro.import(&self.base).await?;
        wsl.guest(&name, "cat > /etc/wsl.conf", Some(WSL_CONF.as_bytes().to_vec()))
            .await?;
        // wsl.conf is read at the next start.
        wsl.exec(&["--terminate", &name], None, Duration::from_secs(60)).await?;
        wsl.guest(
            &name,
            "mkdir -p /work /scratch /output /var/mm-run /opt/mm && cat > /opt/mm/guest.py",
            Some(lf(GUEST_PY).into_bytes()),
        )
        .await?;
        let real = [&folders.workspace, &folders.scratch, &folders.output];
        for (path, guest) in real.iter().zip(GUEST_FOLDERS) {
            let data = pack(path).map_err(|e| SandboxError::Failed(format!("cannot pack {}: {e}", path.display())))?;
            wsl.guest(&name, &format!("tar -x -C {guest}"), Some(data)).await?;
        }
        let described = guest_spec(spec, &route, folders);
        wsl.guest(
            &name,
            "cat > /var/mm-run/spec.json",
            Some(described.to_string().into_bytes()),
        )
        .await?;
        if let Some(path) = &spec.stdin {
            let data = std::fs::read(path).map_err(|e| SandboxError::Failed(format!("stdin: {e}")))?;
            wsl.guest(&name, "cat > /var/mm-run/stdin", Some(data)).await?;
        }

        let mut command = tokio::process::Command::new(&self.wsl);
        command
            .args([
                "-d",
                &name,
                "-u",
                "root",
                "--exec",
                "unshare",
                "--net",
                "python3",
                "/opt/mm/guest.py",
            ])
            .env_remove("WSLENV")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        no_window(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| unavailable(format!("cannot start wsl.exe: {e}")))?;
        let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(SandboxError::Failed("no pipes to the guest".into()));
        };
        let wsl_said = tokio::spawn(async move {
            let mut text = Vec::new();
            let _ = stderr.take(64 * 1024).read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).into_owned()
        });

        let mut served = Box::pin(relay::serve(stdout, stdin, route));
        let wall = Duration::from_secs(spec.limits.wall_secs);
        let mut timed_out = false;
        let session = tokio::select! {
            done = &mut served => done,
            () = tokio::time::sleep(wall) => {
                timed_out = true;
                // Ending the pipe ends the relay, which hands back what the task had printed.
                let _ = child.kill().await;
                let _ = wsl.exec(&["--terminate", &name], None, Duration::from_secs(60)).await;
                served.await
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        let _ = child.kill().await;
        let wsl_said = wsl_said.await.unwrap_or_default();
        let session = session.map_err(SandboxError::from)?;
        if !timed_out && !session.ready {
            return Err(unavailable(format!(
                "confinement was not set up: {} {}",
                session.stderr.trim(),
                wsl_said.trim()
            )));
        }
        if session.ready {
            // Files come back even from a run that was cut off.
            for (path, guest) in real.iter().zip(GUEST_FOLDERS) {
                let args = ["-d", &name, "-u", "root", "--exec", "tar", "-c", "-C", guest, "."];
                let out = wsl.exec(&args, None, Duration::from_secs(600)).await?;
                if out.code != Some(0) {
                    return Err(SandboxError::Failed(format!(
                        "cannot copy {guest} back: {}",
                        out.text()
                    )));
                }
                unpack(&out.stdout, path)
                    .map_err(|e| SandboxError::Failed(format!("refused the files of {guest}: {e}")))?;
            }
        }
        Ok(SandboxExit {
            exit_code: if timed_out { None } else { session.exit_code },
            timed_out,
            stdout: session.stdout,
            stderr: session.stderr,
        })
    }

    /// The probe of this backend: what a task can see of the host, whether it can write outside its folders, and
    /// whether it can reach the network. The generic probe cannot be used: its commands are written for the host.
    async fn probe_run(&self) -> ProbeReport {
        let root = std::env::temp_dir().join(format!("mm-probe-{}", uuid::Uuid::new_v4().simple()));
        let made = ["workspace", "scratch", "output"]
            .iter()
            .try_for_each(|sub| std::fs::create_dir_all(root.join(sub)));
        let report = match made {
            Ok(()) => self.probe_in(&root).await,
            Err(e) => ProbeReport {
                detail: format!("no probe folders: {e}"),
                ..ProbeReport::default()
            },
        };
        let _ = std::fs::remove_dir_all(&root);
        report
    }

    async fn probe_in(&self, root: &Path) -> ProbeReport {
        let listener = match std::net::TcpListener::bind(("127.0.0.1", 0)) {
            Ok(l) => l,
            Err(e) => {
                return ProbeReport {
                    detail: format!("no probe listener: {e}"),
                    ..ProbeReport::default()
                }
            }
        };
        let _ = listener.set_nonblocking(true);
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let spec = SandboxSpec {
            argv: ["/bin/bash", "-c", &probe_script(port)].map(String::from).to_vec(),
            env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
            workspace: root.join("workspace"),
            scratch: root.join("scratch"),
            output: root.join("output"),
            stdin: None,
            network: Network::None,
            limits: Limits {
                memory_bytes: 512 << 20,
                max_processes: 64,
                cpu_percent: 100,
                wall_secs: 60,
            },
        };
        match self.launch(&spec).await {
            Ok(exit) => {
                let hit = !matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
                judge_probe(&exit.stdout, &exit.stderr, hit)
            }
            Err(e) => ProbeReport {
                detail: e.to_string(),
                ..ProbeReport::default()
            },
        }
    }
}

#[async_trait]
impl Sandbox for WslSandbox {
    fn backend(&self) -> &str {
        "wsl"
    }

    async fn probe(&self) -> ProbeReport {
        self.probe_run().await
    }

    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        if !self.proven.load(Ordering::Acquire) {
            let report = self.probe().await;
            if !report.passed() {
                return Err(unavailable(format!("the probes failed: {}", report.detail)));
            }
            self.proven.store(true, Ordering::Release);
        }
        self.launch(spec).await
    }
}

fn default_wsl_exe() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    PathBuf::from(root).join("System32").join("wsl.exe")
}

#[cfg(windows)]
pub(crate) fn no_window(command: &mut tokio::process::Command) {
    // CREATE_NO_WINDOW
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
pub(crate) fn no_window(_command: &mut tokio::process::Command) {}

/// The last part of a long output, for an error message.
pub(crate) fn tail(text: &str) -> String {
    let start = text.char_indices().rev().nth(600).map_or(0, |(i, _)| i);
    text[start..].trim().to_string()
}

/// `wsl.exe` prints its management messages as UTF-16LE.
fn decode(bytes: &[u8]) -> String {
    if bytes.contains(&0) {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units).replace('\u{feff}', "")
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

struct Output {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl Output {
    fn text(&self) -> String {
        tail(&format!("{} {}", decode(&self.stdout), decode(&self.stderr)))
    }
}

/// Runs `wsl.exe` for management and for one-shot guest commands.
struct Wsl<'a>(&'a Path);

impl Wsl<'_> {
    async fn exec<S: AsRef<OsStr>>(
        &self,
        args: &[S],
        input: Option<Vec<u8>>,
        limit: Duration,
    ) -> Result<Output, SandboxError> {
        let mut command = tokio::process::Command::new(self.0);
        command
            .args(args)
            .env_remove("WSLENV")
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        no_window(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| unavailable(format!("cannot start wsl.exe: {e}")))?;
        if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
            tokio::spawn(async move {
                let _ = stdin.write_all(&data).await;
            });
        }
        let done = tokio::time::timeout(limit, child.wait_with_output())
            .await
            .map_err(|_| unavailable("wsl.exe did not answer in time"))?
            .map_err(|e| unavailable(format!("wsl.exe: {e}")))?;
        Ok(Output {
            code: done.status.code(),
            stdout: done.stdout,
            stderr: done.stderr,
        })
    }

    /// A shell script in the distro as root; its output, when it succeeds.
    async fn guest_long(&self, name: &str, script: &str, limit: Duration) -> Result<String, SandboxError> {
        let out = self
            .exec(&["-d", name, "-u", "root", "--exec", "sh", "-c", script], None, limit)
            .await?;
        if out.code != Some(0) {
            return Err(SandboxError::Failed(format!("in the distro: {}", out.text())));
        }
        Ok(decode(&out.stdout))
    }

    async fn guest(&self, name: &str, script: &str, input: Option<Vec<u8>>) -> Result<(), SandboxError> {
        let args = ["-d", name, "-u", "root", "--exec", "sh", "-c", script];
        let out = self.exec(&args, input, Duration::from_secs(600)).await?;
        if out.code != Some(0) {
            return Err(SandboxError::Failed(format!("in the distro: {}", out.text())));
        }
        Ok(())
    }
}

/// A run's distro: made on [`Distro::import`], gone on `destroy_blocking` or drop. It refuses to remove anything
/// not named with [`NAME_PREFIX`], and any folder outside its root.
struct Distro {
    wsl: PathBuf,
    name: String,
    dir: PathBuf,
    root: PathBuf,
    registered: bool,
}

impl Distro {
    fn new(wsl: &Path, root: &Path) -> Self {
        let id = uuid::Uuid::new_v4().simple().to_string();
        Self {
            wsl: wsl.to_path_buf(),
            name: format!("{NAME_PREFIX}{}", &id[..12]),
            dir: root.join(&id[..12]),
            root: root.to_path_buf(),
            registered: false,
        }
    }

    async fn import(&mut self, tar: &Path) -> Result<(), SandboxError> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| unavailable(format!("cannot make {}: {e}", self.dir.display())))?;
        // Set before the call: a half-made distro is removed too.
        self.registered = true;
        let dir = self.dir.to_string_lossy().into_owned();
        let tar = tar.to_string_lossy().into_owned();
        let args = ["--import", &self.name, &dir, &tar, "--version", "2"];
        let wsl = Wsl(&self.wsl);
        let mut out = wsl.exec(&args, None, Duration::from_secs(900)).await?;
        if out.code != Some(0) {
            // WSL sometimes answers E_UNEXPECTED under load; one clean retry.
            let _ = wsl
                .exec(&["--unregister", &self.name], None, Duration::from_secs(120))
                .await;
            out = wsl.exec(&args, None, Duration::from_secs(900)).await?;
        }
        if out.code != Some(0) {
            return Err(unavailable(format!("cannot create the distro: {}", out.text())));
        }
        Ok(())
    }

    /// Terminates and unregisters the distro and removes its folder. Never fails; safe to repeat.
    fn destroy_blocking(&mut self) {
        if !self.registered {
            return;
        }
        self.registered = false;
        if !is_ours(&self.name) {
            return;
        }
        for verb in ["--terminate", "--unregister"] {
            let mut command = std::process::Command::new(&self.wsl);
            command
                .args([verb, &self.name])
                .env_remove("WSLENV")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
            let _ = command.status();
        }
        if self.dir.starts_with(&self.root) && self.dir != self.root {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

impl Drop for Distro {
    fn drop(&mut self) {
        self.destroy_blocking();
    }
}

/// A name this backend made.
pub fn is_ours(name: &str) -> bool {
    name.strip_prefix(NAME_PREFIX)
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// `value` with a host folder at its start (or after the `=` of an option) rewritten to the folder's place in the
/// guest. The host path itself is never passed on.
pub(crate) fn to_guest(value: &str, places: &[(String, &str)]) -> String {
    let map = |text: &str| -> Option<String> {
        let norm = text.replace('\\', "/");
        let fold = |s: &str| {
            if cfg!(windows) {
                s.to_ascii_lowercase()
            } else {
                s.to_string()
            }
        };
        for (host, guest) in places {
            let host = host.trim_end_matches('/');
            if fold(&norm) == fold(host) {
                return Some((*guest).to_string());
            }
            if fold(&norm).starts_with(&format!("{}/", fold(host))) {
                return Some(format!("{guest}{}", &norm[host.len()..]));
            }
        }
        None
    };
    if let Some(mapped) = map(value) {
        return mapped;
    }
    match value.split_once('=') {
        Some((flag, rest)) => map(rest).map_or_else(|| value.to_string(), |m| format!("{flag}={m}")),
        None => value.to_string(),
    }
}

/// What the guest helper reads: the program, exactly the spec's environment (plus the proxy variables of a proxy
/// route), the limits and whether a relay listens.
pub(crate) fn guest_spec(spec: &SandboxSpec, route: &Route, folders: &Folders) -> serde_json::Value {
    let host = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let mut places: Vec<(String, &str)> = Vec::new();
    for (given, real, guest) in [
        (&spec.workspace, &folders.workspace, GUEST_FOLDERS[0]),
        (&spec.scratch, &folders.scratch, GUEST_FOLDERS[1]),
        (&spec.output, &folders.output, GUEST_FOLDERS[2]),
    ] {
        places.push((host(given), guest));
        places.push((host(real), guest));
    }
    let mut env: BTreeMap<String, String> = spec
        .env
        .iter()
        .map(|(k, v)| (k.clone(), to_guest(v, &places)))
        .collect();
    if matches!(route, Route::Proxy(_)) {
        let url = format!("http://127.0.0.1:{GUEST_RELAY_PORT}");
        for name in ["HTTPS_PROXY", "https_proxy"] {
            env.entry(name.to_string()).or_insert_with(|| url.clone());
        }
    }
    json!({
        "argv": spec.argv.iter().map(|a| to_guest(a, &places)).collect::<Vec<_>>(),
        "env": env,
        "user": GUEST_USER,
        "limits": {
            "memory_bytes": spec.limits.memory_bytes,
            "max_processes": spec.limits.max_processes,
            "cpu_percent": spec.limits.cpu_percent,
        },
        "relay_port": (!matches!(route, Route::None)).then_some(GUEST_RELAY_PORT),
        "stdin": spec.stdin.is_some(),
    })
}

pub(crate) fn probe_script(port: u16) -> String {
    format!(
        "echo mm-probe-ran
echo \"uid:$(id -u)\"
echo \"mounts:$(grep -cE ' (9p|drvfs|virtiofs) ' /proc/mounts)\"
if [ -e /mnt/c ]; then echo hostdrive:yes; else echo hostdrive:no; fi
echo \"nets:$(ls /sys/class/net | tr '\\n' ' ')\"
if (echo x > /etc/mm-probe) 2>/dev/null; then echo wrote-etc:yes; else echo wrote-etc:no; fi
if echo x > /work/probe-ok; then echo wrote-work:yes; else echo wrote-work:no; fi
if (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null; then echo connect:yes; else echo connect:no; fi
"
    )
}

/// The probe's verdict from what the guest printed, and whether the listener on the host heard anything.
pub(crate) fn judge_probe(stdout: &str, stderr: &str, listener_hit: bool) -> ProbeReport {
    let value = |key: &str| {
        stdout
            .lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix(':')))
            .map(str::trim)
    };
    let said = format!("{} {}", stdout.trim(), stderr.trim());
    if !stdout.contains("mm-probe-ran") {
        return ProbeReport {
            detail: format!("the probe did not run: {said}"),
            ..ProbeReport::default()
        };
    }
    // The control: "nothing written outside" proves nothing if nothing can be written at all.
    if value("wrote-work") != Some("yes") {
        return ProbeReport {
            detail: format!("the workspace is not writable: {said}"),
            ..ProbeReport::default()
        };
    }
    let mut report = ProbeReport {
        read_outside_blocked: value("mounts") == Some("0") && value("hostdrive") == Some("no"),
        write_outside_blocked: value("wrote-etc") == Some("no") && value("uid").is_some_and(|u| u != "0"),
        connect_elsewhere_blocked: value("nets") == Some("lo") && value("connect") == Some("no") && !listener_hit,
        detail: String::new(),
    };
    if !report.passed() {
        report.detail = format!("probe output: {said}");
    }
    report
}

/// The plain files and folders beneath `dir` as a tar. Links and special files are left out.
pub(crate) fn pack(dir: &Path) -> std::io::Result<Vec<u8>> {
    let mut builder = tar::Builder::new(Vec::new());
    let (mut bytes, mut entries) = (0u64, 0usize);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(folder) = stack.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            let rel = path.strip_prefix(dir).map_err(std::io::Error::other)?;
            entries += 1;
            if kind.is_symlink() || !(kind.is_file() || kind.is_dir()) {
                continue;
            }
            if kind.is_dir() {
                builder.append_dir(rel, &path)?;
                stack.push(path);
            } else {
                bytes += entry.metadata()?.len();
                if bytes > MAX_COPY_BYTES || entries > MAX_COPY_ENTRIES {
                    return Err(std::io::Error::other("the folder is too large to copy"));
                }
                builder.append_path_with_name(&path, rel)?;
            }
        }
    }
    builder.into_inner()
}

/// A file or folder name that is safe on any host: no separators, drive letters, trailing dot or space, control
/// characters or device names.
fn safe_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    !name.is_empty()
        && !device
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
}

/// Extracts a guest's tar beneath `dest`. Only plain files and folders are taken, each by a path that stays inside;
/// nothing on the host is deleted, and nothing is written through a link.
pub(crate) fn unpack(data: &[u8], dest: &Path) -> Result<usize, String> {
    let mut archive = tar::Archive::new(data);
    let (mut files, mut bytes) = (0usize, 0u64);
    for (count, entry) in archive.entries().map_err(|e| e.to_string())?.enumerate() {
        let mut entry = entry.map_err(|e| e.to_string())?;
        if count > MAX_COPY_ENTRIES {
            return Err("too many entries".into());
        }
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir()) {
            // Links, devices and the like are skipped, not followed.
            continue;
        }
        if entry.path_bytes().contains(&b'\\') {
            return Err("a path with a backslash".into());
        }
        let path = entry.path().map_err(|e| e.to_string())?.into_owned();
        let mut target = dest.to_path_buf();
        for part in path.components() {
            match part {
                Component::CurDir => {}
                Component::Normal(name) if name.to_str().is_some_and(safe_name) => {
                    target.push(name);
                    if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_symlink()) {
                        return Err(format!("{} is a link on the host", target.display()));
                    }
                }
                _ => return Err(format!("the path {} is not allowed", path.display())),
            }
        }
        if target == dest {
            continue;
        }
        if kind.is_dir() {
            std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            continue;
        }
        bytes += entry.size();
        if bytes > MAX_COPY_BYTES {
            return Err("too many bytes".into());
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut content = Vec::with_capacity(entry.size().min(1 << 24) as usize);
        entry.read_to_end(&mut content).map_err(|e| e.to_string())?;
        std::fs::write(&target, content).map_err(|e| e.to_string())?;
        files += 1;
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folders(root: &Path) -> Folders {
        Folders {
            workspace: root.join("w"),
            scratch: root.join("s"),
            output: root.join("o"),
        }
    }

    fn spec(root: &Path, argv: &[&str], network: Network) -> SandboxSpec {
        SandboxSpec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            env: BTreeMap::from([("TOKEN".to_string(), "run-token".to_string())]),
            workspace: root.join("w"),
            scratch: root.join("s"),
            output: root.join("o"),
            stdin: None,
            network,
            limits: Limits {
                memory_bytes: 1 << 28,
                max_processes: 8,
                cpu_percent: 100,
                wall_secs: 5,
            },
        }
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["w", "s", "o"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        dir
    }

    #[test]
    fn only_our_names_are_ours() {
        assert!(is_ours("mm-agent-0123456789ab"));
        for other in [
            "Ubuntu",
            "mm-agent-",
            "mm-agent-xyz",
            "abp-vm-0123456789ab",
            "docker-desktop",
            "mm-agent-1/../x",
        ] {
            assert!(!is_ours(other), "{other}");
        }
        let d = Distro::new(Path::new("wsl.exe"), Path::new("root"));
        assert!(is_ours(&d.name));
    }

    #[test]
    fn destroy_refuses_foreign_names_and_unregistered_distros() {
        // The program does not exist, so reaching for it would only fail; the point is that nothing is reached.
        let mut d = Distro::new(Path::new("no-such-wsl"), Path::new("root"));
        d.destroy_blocking();
        d.registered = true;
        d.name = "Ubuntu".into();
        d.destroy_blocking();
        assert!(!d.registered);
    }

    #[test]
    fn destroy_removes_only_its_own_folder() {
        let root = tempfile::tempdir().unwrap();
        let mut d = Distro::new(Path::new("no-such-wsl"), root.path());
        std::fs::create_dir_all(&d.dir).unwrap();
        std::fs::write(root.path().join("other"), "x").unwrap();
        d.registered = true;
        d.destroy_blocking();
        assert!(!d.dir.exists());
        assert!(root.path().join("other").exists());
    }

    #[test]
    fn host_paths_become_guest_paths() {
        let places = vec![
            ("c:/runs/a/w".to_string(), "/work"),
            ("c:/runs/a/o".to_string(), "/output"),
        ];
        assert_eq!(to_guest("plain", &places), "plain");
        assert_eq!(to_guest("c:/runs/a/wide", &places), "c:/runs/a/wide");
        assert_eq!(to_guest("c:/runs/a/w/src/x.rs", &places), "/work/src/x.rs");
        assert_eq!(to_guest("c:\\runs\\a\\w", &places), "/work");
        assert_eq!(to_guest("--out=c:/runs/a/o/r.json", &places), "--out=/output/r.json");
        if cfg!(windows) {
            assert_eq!(to_guest("C:\\Runs\\A\\W\\x", &places), "/work/x");
        }
    }

    #[test]
    fn the_guest_gets_the_spec_environment_and_nothing_of_the_host() {
        let dir = fixture();
        let f = folders(dir.path());
        let none = guest_spec(&spec(dir.path(), &["/bin/true"], Network::None), &Route::None, &f);
        assert_eq!(none["env"], json!({"TOKEN": "run-token"}));
        assert_eq!(none["relay_port"], json!(null));
        assert_eq!(none["user"], "mm");
        assert_eq!(none["stdin"], false);
        let proxy = Route::from_network(&Network::Proxy {
            hosts: vec!["api.example.com".into()],
        })
        .unwrap();
        let with = guest_spec(&spec(dir.path(), &["/bin/true"], Network::None), &proxy, &f);
        assert_eq!(with["relay_port"], json!(GUEST_RELAY_PORT));
        assert_eq!(
            with["env"]["HTTPS_PROXY"],
            format!("http://127.0.0.1:{GUEST_RELAY_PORT}")
        );
        // The spec's own proxy setting is kept.
        let mut own = spec(dir.path(), &["/bin/true"], Network::None);
        own.env.insert("HTTPS_PROXY".into(), "http://elsewhere".into());
        assert_eq!(guest_spec(&own, &proxy, &f)["env"]["HTTPS_PROXY"], "http://elsewhere");
        // A path in the arguments is the guest's, not the host's.
        let arg = format!("{}/x.rs", dir.path().join("w").display());
        let mut with_path = spec(dir.path(), &["/bin/cat"], Network::None);
        with_path.argv.push(arg);
        assert_eq!(guest_spec(&with_path, &Route::None, &f)["argv"][1], "/work/x.rs");
    }

    #[test]
    fn utf16_management_output_is_read() {
        let utf16: Vec<u8> = "\u{feff}Ubuntu\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&utf16).trim(), "Ubuntu");
        assert_eq!(decode(b"plain"), "plain");
    }

    #[test]
    fn pack_and_unpack_round_trip_plain_files() {
        let from = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(from.path().join("a/b")).unwrap();
        std::fs::write(from.path().join("a/b/f.txt"), "hello").unwrap();
        std::fs::write(from.path().join("top.txt"), "top").unwrap();
        let data = pack(from.path()).unwrap();
        let to = tempfile::tempdir().unwrap();
        std::fs::write(to.path().join("keep.txt"), "kept").unwrap();
        assert_eq!(unpack(&data, to.path()).unwrap(), 2);
        assert_eq!(std::fs::read_to_string(to.path().join("a/b/f.txt")).unwrap(), "hello");
        assert_eq!(
            std::fs::read_to_string(to.path().join("keep.txt")).unwrap(),
            "kept",
            "nothing is deleted"
        );
    }

    fn tar_with(name: &str, kind: tar::EntryType, body: &[u8]) -> Vec<u8> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        // `set_path` refuses `..`, which is what a hostile guest sends: write the raw name.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_cksum();
        let mut out = header.as_bytes().to_vec();
        out.extend_from_slice(body);
        out.resize(out.len().div_ceil(512) * 512, 0);
        out.extend_from_slice(&[0; 1024]);
        out
    }

    #[test]
    fn a_hostile_tar_cannot_escape_or_plant_links() {
        let dest = tempfile::tempdir().unwrap();
        let bad_names = [
            "../escape.txt",
            "a/../../escape.txt",
            "/abs.txt",
            "C:/x.txt",
            "a\\b.txt",
            "NUL",
            "con.txt",
            "dot.",
            "a/b /c",
        ];
        for bad in bad_names {
            let data = tar_with(bad, tar::EntryType::Regular, b"x");
            assert!(unpack(&data, dest.path()).is_err(), "{bad}");
        }
        assert!(!dest.path().parent().unwrap().join("escape.txt").exists());
        for kind in [
            tar::EntryType::Symlink,
            tar::EntryType::Link,
            tar::EntryType::Char,
            tar::EntryType::Fifo,
        ] {
            let data = tar_with("thing", kind, b"");
            assert_eq!(unpack(&data, dest.path()).unwrap(), 0);
            assert!(!dest.path().join("thing").exists(), "{kind:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_host_link() {
        let dest = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dest.path().join("link")).unwrap();
        let data = tar_with("link/pwned.txt", tar::EntryType::Regular, b"x");
        assert!(unpack(&data, dest.path()).is_err());
        assert!(!outside.path().join("pwned.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn pack_leaves_links_out() {
        let from = tempfile::tempdir().unwrap();
        std::fs::write(from.path().join("real"), "r").unwrap();
        std::os::unix::fs::symlink("/etc/hostname", from.path().join("link")).unwrap();
        let data = pack(from.path()).unwrap();
        let names: Vec<String> = tar::Archive::new(data.as_slice())
            .entries()
            .unwrap()
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["real"]);
    }

    #[test]
    fn probe_verdict_needs_every_proof() {
        let good =
            "mm-probe-ran\nuid:1500\nmounts:0\nhostdrive:no\nnets:lo \nwrote-etc:no\nwrote-work:yes\nconnect:no\n";
        assert!(judge_probe(good, "", false).passed());
        let weak = |from: &str, to: &str| judge_probe(&good.replace(from, to), "", false);
        assert!(!weak("mounts:0", "mounts:2").read_outside_blocked);
        assert!(!weak("hostdrive:no", "hostdrive:yes").read_outside_blocked);
        assert!(!weak("wrote-etc:no", "wrote-etc:yes").write_outside_blocked);
        assert!(!weak("uid:1500", "uid:0").write_outside_blocked);
        assert!(!weak("nets:lo \n", "nets:lo eth0 \n").connect_elsewhere_blocked);
        assert!(!weak("connect:no", "connect:yes").connect_elsewhere_blocked);
        assert!(
            !judge_probe(good, "", true).connect_elsewhere_blocked,
            "the host listener heard it"
        );
        assert!(!judge_probe("", "boom", false).passed(), "never ran");
        assert!(!weak("wrote-work:yes", "wrote-work:no").passed(), "no control");
    }

    #[test]
    fn the_embedded_guest_files_agree_with_the_relay() {
        let guest = lf(GUEST_PY);
        assert!(guest.starts_with("#!/usr/bin/env python3"));
        assert!(guest.contains("os.geteuid() != 0"));
        assert!(guest.contains("refuse("), "fails closed");
        assert!(lf(BUILD_SCRIPT).contains("mm-base-ready"));
        assert!(WSL_CONF.contains("[automount]\nenabled=false"));
        assert!(WSL_CONF.contains("[interop]\nenabled=false"));
        assert!(guest.contains("OPEN, DATA, CLOSE, STDOUT, STDERR, EXIT, READY = 1, 2, 3, 4, 5, 6, 7"));
        for kind in 1..=7u8 {
            assert_eq!(relay::Kind::from_byte(kind).map(|k| k as u8), Some(kind));
        }
        assert!(guest.contains("MAX_PAYLOAD = 64 * 1024"));
        assert_eq!(relay::MAX_PAYLOAD, 64 * 1024);
        assert!(guest.contains("FOLDERS = (\"/work\", \"/scratch\", \"/output\")"));
        assert_eq!(GUEST_FOLDERS, ["/work", "/scratch", "/output"]);
        assert!(guest.contains("SPEC = \"/var/mm-run/spec.json\""));
    }

    #[tokio::test]
    async fn a_missing_install_is_unavailable_never_a_host_run() {
        let dir = fixture();
        let sb = WslSandbox::new(dir.path().join("no-base.tar"), dir.path().join("vms"));
        let run = spec(dir.path(), &["/bin/true"], Network::None);
        assert!(matches!(sb.launch(&run).await, Err(SandboxError::Unavailable(_))));
        assert!(matches!(sb.run(&run).await, Err(SandboxError::Unavailable(_))));
        assert!(!sb.probe().await.passed());
        assert!(!sb.available().await);
        assert_eq!(sb.backend(), "wsl");
    }

    #[tokio::test]
    async fn a_spec_that_hands_over_too_much_is_refused_before_wsl() {
        let dir = fixture();
        let sb = WslSandbox::new(dir.path().join("b.tar"), dir.path().join("vms"));
        let mut run = spec(dir.path(), &["/bin/true"], Network::None);
        run.limits.memory_bytes = 0;
        assert!(sb.launch(&run).await.is_err());
        let run = spec(
            dir.path(),
            &["/bin/true"],
            Network::Proxy {
                hosts: vec!["*".into()],
            },
        );
        assert!(sb.launch(&run).await.is_err(), "a wildcard over everything");
        assert!(!dir.path().join("vms").exists(), "no distro folder was made");
    }
}
