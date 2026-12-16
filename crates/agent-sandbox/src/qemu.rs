//! The `qemu` backend (design 4.5): a disposable virtual machine per run, for hosts where WSL is not an option or a
//! stronger boundary than a container is wanted.
//!
//! What a guest can reach:
//!
//! * Files: nothing of the host. The only host path QEMU is given is the image, opened with `-snapshot`, so every
//!   write goes to a throw-away overlay and the image is never changed. No 9p, virtfs or other share is configured.
//!   The three folders travel in and out as tar over one virtio-serial port, whose other end is QEMU's standard
//!   input and output (the same frames as the WSL relay, [`crate::relay`]). Copy-back adds and replaces plain files
//!   and folders only, as for WSL.
//! * Network: none. `-nic none`, no user-mode networking, no forwards. A run with a route reaches it through the
//!   relay on the same port: the broker alone, or the host allow-list proxy.
//! * Limits: `-m`, `-smp` and the guest's own cgroup (memory, processes, CPU), and a wall-clock timer that kills the
//!   QEMU process. On Linux hosts QEMU's seccomp sandbox is on unless turned off.
//!
//! There is no unconfined fallback: no QEMU binary or no image means the backend is unavailable, and a probe that
//! does not prove confinement refuses every run. The image is built by the owner from a Debian-family disk with
//! `guest/qemu-install.sh`; the helper `guest/qemu-guest.py` is part of it, and the per-run helper `guest/guest.py`
//! (shared with the WSL backend) is sent at the start of each run.
//!
//! Run order: boot, the guest says `hello` (channel 99), the host sends the run (spec, helper, folders, stdin) and
//! `Close` on 99, the relay session runs, then the guest sends the folders back and `Close` on 99 and powers off.
//! A run cut off by the wall-clock timer gets its machine killed and returns no files.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use mm_agent_core::traits::{Limits, Network, ProbeReport, Sandbox, SandboxError, SandboxExit, SandboxSpec};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use crate::relay::{self, Frame, Kind, Route, MAX_PAYLOAD};
use crate::wsl::{
    guest_spec, judge_probe, lf, no_window, pack, probe_script, tail, unpack, GUEST_FOLDERS, GUEST_PY, MAX_COPY_BYTES,
};
use crate::{check_spec, unavailable, Folders};

#[cfg(test)]
const GUEST_HELPER: &str = include_str!("../guest/qemu-guest.py");
#[cfg(test)]
const INSTALL_SCRIPT: &str = include_str!("../guest/qemu-install.sh");

/// The name of the virtio-serial port; the guest opens `/dev/virtio-ports/mm.relay`.
const PORT_NAME: &str = "mm.relay";
/// Setup channels (the control channel carries `hello`, the go-ahead and the end of the copy-back).
const CH_CONTROL: u32 = 99;
const CH_SPEC: u32 = 100;
const CH_FOLDERS: [u32; 3] = [101, 102, 103];
const CH_STDIN: u32 = 104;
const CH_GUEST: u32 = 105;

/// RAM added to the task's memory cap for the guest's own system.
const SYSTEM_RAM_MIB: u64 = 512;
/// How long a machine has to boot and say hello; how long copy-back may take.
const BOOT_SECS: u64 = 180;
const COPY_BACK_SECS: u64 = 300;
/// The most CPUs one machine gets.
const MAX_CPUS: u32 = 16;

/// The disk format of the image. Given explicitly so QEMU never probes the file's content for a format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Qcow2,
    Raw,
}

impl ImageFormat {
    fn name(self) -> &'static str {
        match self {
            Self::Qcow2 => "qcow2",
            Self::Raw => "raw",
        }
    }
}

pub struct QemuSandbox {
    /// `qemu-system-x86_64`, an absolute path; found on `PATH` by [`QemuSandbox::new`] when not given.
    pub qemu: Option<PathBuf>,
    /// The base image: a disk made with `guest/qemu-install.sh`.
    pub image: PathBuf,
    pub format: ImageFormat,
    /// The accelerator (`tcg` is always there; `kvm`, `whpx` or `hvf` are far faster where the host has them).
    pub accel: String,
    /// QEMU's seccomp sandbox (Linux hosts only).
    pub seccomp: bool,
    proven: AtomicBool,
}

impl QemuSandbox {
    pub fn new(image: impl Into<PathBuf>) -> Self {
        Self {
            qemu: find_in_path(QEMU_BINARY, std::env::var_os("PATH").as_deref()),
            image: image.into(),
            format: ImageFormat::Qcow2,
            accel: "tcg".into(),
            seccomp: cfg!(target_os = "linux"),
            proven: AtomicBool::new(false),
        }
    }

    /// Uses this QEMU binary instead of the one on `PATH`.
    pub fn with_qemu(mut self, qemu: impl Into<PathBuf>) -> Self {
        self.qemu = Some(qemu.into());
        self
    }

    fn check_install(&self) -> Result<&Path, SandboxError> {
        let qemu = self
            .qemu
            .as_deref()
            .ok_or_else(|| unavailable(format!("{QEMU_BINARY} was not found")))?;
        for (path, what) in [(qemu, "the QEMU binary"), (self.image.as_path(), "the image")] {
            if !path.is_absolute() || !path.is_file() {
                return Err(unavailable(format!("{what} is missing: {}", path.display())));
            }
        }
        if !valid_accel(&self.accel) {
            return Err(unavailable("the accelerator name is not usable"));
        }
        Ok(qemu)
    }

    /// Whether QEMU is installed and answers (not whether it confines: that is the probe).
    pub async fn available(&self) -> bool {
        let Ok(qemu) = self.check_install() else {
            return false;
        };
        let mut command = tokio::process::Command::new(qemu);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        no_window(&mut command);
        match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
            Ok(Ok(out)) => out.status.success() && String::from_utf8_lossy(&out.stdout).contains("QEMU"),
            _ => false,
        }
    }

    async fn launch(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        let folders = check_spec(spec)?;
        let route = Route::from_network(&spec.network)?;
        let qemu = self.check_install()?;
        let args = build_args(&MachineConfig {
            id: &uuid::Uuid::new_v4().simple().to_string(),
            image: &self.image,
            format: self.format,
            accel: &self.accel,
            seccomp: self.seccomp,
            limits: &spec.limits,
        })?;
        let mut command = tokio::process::Command::new(qemu);
        command
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        no_window(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| unavailable(format!("cannot start QEMU: {e}")))?;
        let result = self.run_in(&mut child, spec, &folders, route).await;
        // The machine goes whatever happened.
        let _ = child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
        result
    }

    async fn run_in(
        &self,
        child: &mut tokio::process::Child,
        spec: &SandboxSpec,
        folders: &Folders,
        route: Route,
    ) -> Result<SandboxExit, SandboxError> {
        let (Some(mut stdin), Some(mut stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(SandboxError::Failed("no pipes to the machine".into()));
        };
        let qemu_said = tokio::spawn(async move {
            let mut text = Vec::new();
            let _ = stderr.take(64 * 1024).read_to_end(&mut text).await;
            String::from_utf8_lossy(&text).into_owned()
        });
        let io_err = |e: std::io::Error| SandboxError::Failed(format!("the machine's channel: {e}"));

        // 1. The guest has booted and its helper is listening.
        let hello = tokio::time::timeout(Duration::from_secs(BOOT_SECS), relay::read_frame(&mut stdout)).await;
        match hello {
            Ok(Ok(Some(f))) if f.kind == Kind::Data && f.chan == CH_CONTROL && f.data == b"hello" => {}
            _ => {
                let _ = child.kill().await;
                let said = qemu_said.await.unwrap_or_default();
                return Err(unavailable(format!("the machine did not come up: {}", tail(&said))));
            }
        }

        // 2. The run goes in.
        let described = guest_spec(spec, &route, folders);
        send_stream(&mut stdin, CH_SPEC, described.to_string().as_bytes())
            .await
            .map_err(io_err)?;
        send_stream(&mut stdin, CH_GUEST, lf(GUEST_PY).as_bytes())
            .await
            .map_err(io_err)?;
        let real = [&folders.workspace, &folders.scratch, &folders.output];
        for (path, chan) in real.iter().zip(CH_FOLDERS) {
            let data = pack(path).map_err(|e| SandboxError::Failed(format!("cannot pack {}: {e}", path.display())))?;
            send_stream(&mut stdin, chan, &data).await.map_err(io_err)?;
        }
        if let Some(path) = &spec.stdin {
            let data = std::fs::read(path).map_err(|e| SandboxError::Failed(format!("stdin: {e}")))?;
            send_stream(&mut stdin, CH_STDIN, &data).await.map_err(io_err)?;
        }
        write_close(&mut stdin, CH_CONTROL).await.map_err(io_err)?;

        // 3. The relay session. The writer half is a pipe a task copies into QEMU, so the stdin handle outlives it.
        let (to_relay, mut from_relay) = tokio::io::duplex(MAX_PAYLOAD * 2);
        let pump = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut from_relay, &mut stdin).await;
            stdin
        });
        let wall = Duration::from_secs(spec.limits.wall_secs);
        let mut timed_out = false;
        let session = tokio::select! {
            done = relay::serve(&mut stdout, to_relay, route) => done,
            () = tokio::time::sleep(wall) => {
                timed_out = true;
                Ok(relay::Session::default())
            }
        };
        pump.abort();
        if timed_out {
            let _ = child.kill().await;
            return Ok(SandboxExit {
                exit_code: None,
                timed_out: true,
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        let session = session.map_err(SandboxError::from)?;
        if !session.ready {
            let _ = child.kill().await;
            let said = qemu_said.await.unwrap_or_default();
            return Err(unavailable(format!(
                "confinement was not set up: {} {}",
                session.stderr.trim(),
                tail(&said)
            )));
        }

        // 4. The folders come back, if the task ended on its own.
        if session.ended {
            let back = tokio::time::timeout(
                Duration::from_secs(COPY_BACK_SECS),
                collect(&mut stdout, MAX_COPY_BYTES),
            )
            .await
            .map_err(|_| SandboxError::Failed("the folders did not come back in time".into()))??;
            for (path, (chan, guest)) in real.iter().zip(CH_FOLDERS.iter().zip(GUEST_FOLDERS)) {
                let data = back.get(chan).map(Vec::as_slice).unwrap_or_default();
                if data.is_empty() {
                    continue;
                }
                unpack(data, path).map_err(|e| SandboxError::Failed(format!("refused the files of {guest}: {e}")))?;
            }
        }
        Ok(SandboxExit {
            exit_code: session.exit_code,
            timed_out: false,
            stdout: session.stdout,
            stderr: session.stderr,
        })
    }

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
                wall_secs: 120,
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
impl Sandbox for QemuSandbox {
    fn backend(&self) -> &str {
        "qemu"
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

#[cfg(windows)]
const QEMU_BINARY: &str = "qemu-system-x86_64.exe";
#[cfg(not(windows))]
const QEMU_BINARY: &str = "qemu-system-x86_64";

/// The first absolute `dir/name` that is a file, over the folders of `path_var`.
pub(crate) fn find_in_path(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path_var = path_var?;
    std::env::split_paths(path_var)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

fn valid_accel(name: &str) -> bool {
    matches!(name, "tcg" | "kvm" | "whpx" | "hvf" | "xen")
}

pub(crate) struct MachineConfig<'a> {
    pub id: &'a str,
    pub image: &'a Path,
    pub format: ImageFormat,
    pub accel: &'a str,
    pub seccomp: bool,
    pub limits: &'a Limits,
}

/// The QEMU command line. The image is the only host path in it; there is no network device and no share.
pub(crate) fn build_args(cfg: &MachineConfig<'_>) -> Result<Vec<String>, SandboxError> {
    crate::limits::check(cfg.limits)?;
    if !valid_accel(cfg.accel) {
        return Err(unavailable("the accelerator name is not usable"));
    }
    if cfg.id.is_empty() || !cfg.id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(SandboxError::Failed("a machine id that is not hex".into()));
    }
    let image = cfg.image.to_string_lossy();
    if image.contains([',', '\0']) {
        // A comma would add options to `-drive`.
        return Err(unavailable(
            "the image path cannot be passed to QEMU (it holds a comma)",
        ));
    }
    let ram_mib = cfg.limits.memory_bytes.div_ceil(1 << 20) + SYSTEM_RAM_MIB;
    let cpus = cfg.limits.cpu_percent.div_ceil(100).clamp(1, MAX_CPUS);
    let mut args: Vec<String> = Vec::new();
    let mut add = |items: &[&str]| args.extend(items.iter().map(|s| s.to_string()));
    add(&["-name", &format!("mm-agent-{}", cfg.id)]);
    // No default devices, no config files, no display, no monitor, no console: the one channel is the port below.
    add(&[
        "-nodefaults",
        "-no-user-config",
        "-display",
        "none",
        "-monitor",
        "none",
        "-serial",
        "none",
    ]);
    add(&["-machine", &format!("q35,accel={}", cfg.accel)]);
    add(&["-m", &ram_mib.to_string(), "-smp", &cpus.to_string()]);
    // Nothing persists: writes go to a throw-away overlay.
    add(&[
        "-snapshot",
        "-drive",
        &format!(
            "file={image},if=virtio,format={},snapshot=on,cache=unsafe",
            cfg.format.name()
        ),
    ]);
    add(&["-nic", "none", "-no-reboot"]);
    add(&["-device", "virtio-serial-pci,id=mmser"]);
    add(&["-chardev", "stdio,id=mmch,signal=off"]);
    add(&[
        "-device",
        &format!("virtserialport,chardev=mmch,name={PORT_NAME},bus=mmser.0"),
    ]);
    if cfg.seccomp {
        add(&[
            "-sandbox",
            "on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny",
        ]);
    }
    Ok(args)
}

async fn write_close<W: AsyncWrite + Unpin>(writer: &mut W, chan: u32) -> std::io::Result<()> {
    relay::write_frame(
        writer,
        &Frame {
            kind: Kind::Close,
            chan,
            data: Vec::new(),
        },
    )
    .await
}

/// `data` as Data frames on `chan`, then a Close.
pub(crate) async fn send_stream<W: AsyncWrite + Unpin>(writer: &mut W, chan: u32, data: &[u8]) -> std::io::Result<()> {
    for part in data.chunks(MAX_PAYLOAD) {
        let frame = Frame {
            kind: Kind::Data,
            chan,
            data: part.to_vec(),
        };
        relay::write_frame(writer, &frame).await?;
    }
    write_close(writer, chan).await
}

/// Reads the streams a guest sends until its Close on the control channel. More than `limit` bytes in all, a frame
/// that is not Data or Close, or an end of the pipe first, is an error.
pub(crate) async fn collect<R: AsyncRead + Unpin>(
    reader: &mut R,
    limit: u64,
) -> Result<HashMap<u32, Vec<u8>>, SandboxError> {
    let mut streams: HashMap<u32, Vec<u8>> = HashMap::new();
    let mut total = 0u64;
    loop {
        let Some(frame) = relay::read_frame(reader).await? else {
            return Err(SandboxError::Failed(
                "the machine ended before sending the folders".into(),
            ));
        };
        match frame.kind {
            Kind::Data => {
                total += frame.data.len() as u64;
                if total > limit {
                    return Err(SandboxError::Failed("the folders that came back are too large".into()));
                }
                streams.entry(frame.chan).or_default().extend(frame.data);
            }
            Kind::Close if frame.chan == CH_CONTROL => return Ok(streams),
            Kind::Close => {}
            _ => return Err(SandboxError::Failed("a frame that is not part of the copy-back".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits {
            memory_bytes: 1 << 30,
            max_processes: 64,
            cpu_percent: 250,
            wall_secs: 30,
        }
    }

    fn args_for(image: &Path) -> Vec<String> {
        build_args(&MachineConfig {
            id: "0123456789ab",
            image,
            format: ImageFormat::Qcow2,
            accel: "tcg",
            seccomp: true,
            limits: &limits(),
        })
        .unwrap()
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["w", "s", "o"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        dir
    }

    fn spec(dir: &Path) -> SandboxSpec {
        SandboxSpec {
            argv: vec!["/bin/true".into()],
            env: BTreeMap::new(),
            workspace: dir.join("w"),
            scratch: dir.join("s"),
            output: dir.join("o"),
            stdin: None,
            network: Network::None,
            limits: limits(),
        }
    }

    #[test]
    fn the_image_is_the_only_host_path_and_nothing_is_shared_or_networked() {
        let args = args_for(Path::new("/imgs/base.qcow2"));
        let joined = args.join(" ");
        let with_path: Vec<&String> = args.iter().filter(|a| a.contains(['/', '\\'])).collect();
        assert_eq!(with_path.len(), 1, "{with_path:?}");
        assert!(with_path[0].starts_with("file=/imgs/base.qcow2,"));
        for banned in [
            "9p", "virtfs", "-fsdev", "hostfwd", "-netdev", "user,", "-net ", "smb", "-kernel", "-initrd",
        ] {
            assert!(!joined.contains(banned), "{banned} in {joined}");
        }
        for needed in [
            "-nic none",
            "-snapshot",
            "snapshot=on",
            "-nodefaults",
            "-display none",
            "-serial none",
            "-monitor none",
            "name=mm.relay",
            "-sandbox on,",
            "format=qcow2",
        ] {
            assert!(joined.contains(needed), "{needed} missing from {joined}");
        }
    }

    #[test]
    fn memory_and_cpus_follow_the_limits() {
        let args = args_for(Path::new("/i.qcow2"));
        let value = |flag: &str| args.iter().position(|a| a == flag).map(|i| args[i + 1].clone());
        assert_eq!(value("-m").unwrap(), (1024 + SYSTEM_RAM_MIB).to_string());
        assert_eq!(value("-smp").unwrap(), "3");
    }

    #[test]
    fn bad_input_never_reaches_the_command_line() {
        let build = |image: &str, accel: &str, id: &str, mem: u64| {
            let l = Limits {
                memory_bytes: mem,
                ..limits()
            };
            build_args(&MachineConfig {
                id,
                image: Path::new(image),
                format: ImageFormat::Raw,
                accel,
                seccomp: false,
                limits: &l,
            })
        };
        assert!(build("/i.img", "tcg", "ab12", 1 << 28).is_ok());
        assert!(build("/i,file=/etc/passwd.img", "tcg", "ab12", 1 << 28).is_err());
        assert!(build("/i.img", "tcg,x=1", "ab12", 1 << 28).is_err());
        assert!(build("/i.img", "tcg", "ab,12", 1 << 28).is_err());
        assert!(build("/i.img", "tcg", "", 1 << 28).is_err());
        assert!(build("/i.img", "tcg", "ab12", 0).is_err(), "no limit set");
        let raw = build("/i.img", "kvm", "ab12", 1 << 28).unwrap().join(" ");
        assert!(raw.contains("format=raw") && raw.contains("accel=kvm") && !raw.contains("-sandbox"));
    }

    #[test]
    fn qemu_is_found_on_the_path_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(QEMU_BINARY), b"x").unwrap();
        let path = std::env::join_paths([other.path(), dir.path()]).unwrap();
        assert_eq!(
            find_in_path(QEMU_BINARY, Some(&path)),
            Some(dir.path().join(QEMU_BINARY))
        );
        assert_eq!(find_in_path(QEMU_BINARY, Some(other.path().as_os_str())), None);
        assert_eq!(find_in_path(QEMU_BINARY, None), None);
        // A relative folder on PATH is never searched.
        assert_eq!(find_in_path("Cargo.toml", Some(std::ffi::OsStr::new("."))), None);
    }

    #[tokio::test]
    async fn streams_round_trip_over_the_frames() {
        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        let big = vec![7u8; MAX_PAYLOAD * 2 + 5];
        send_stream(&mut a, CH_FOLDERS[0], &big).await.unwrap();
        send_stream(&mut a, CH_FOLDERS[2], b"out").await.unwrap();
        write_close(&mut a, CH_CONTROL).await.unwrap();
        let got = collect(&mut b, 1 << 20).await.unwrap();
        assert_eq!(got[&CH_FOLDERS[0]], big);
        assert_eq!(got[&CH_FOLDERS[2]], b"out");
    }

    #[tokio::test]
    async fn a_guest_cannot_overflow_or_cut_the_copy_back() {
        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        send_stream(&mut a, 101, &[1u8; 2000]).await.unwrap();
        write_close(&mut a, CH_CONTROL).await.unwrap();
        assert!(collect(&mut b, 1000).await.is_err(), "too large");

        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        send_stream(&mut a, 101, b"x").await.unwrap();
        drop(a);
        assert!(collect(&mut b, 1000).await.is_err(), "no end marker");

        let (mut a, mut b) = tokio::io::duplex(1 << 20);
        let open = Frame {
            kind: Kind::Open,
            chan: 1,
            data: vec![],
        };
        relay::write_frame(&mut a, &open).await.unwrap();
        assert!(collect(&mut b, 1000).await.is_err(), "a connection during copy-back");
    }

    #[test]
    fn the_embedded_guest_files_agree_with_the_host() {
        let helper = lf(GUEST_HELPER);
        assert!(helper.starts_with("#!/usr/bin/env python3"));
        assert!(helper.contains(&format!("PORT = \"/dev/virtio-ports/{PORT_NAME}\"")));
        assert!(helper.contains("DATA, CLOSE = 2, 3"));
        assert!(helper.contains(&format!(
            "CH_CONTROL, CH_SPEC, CH_GUEST = {CH_CONTROL}, {CH_SPEC}, {CH_GUEST}"
        )));
        assert!(helper.contains(&format!("CH_STDIN = {CH_STDIN}")));
        assert!(helper.contains(&format!(
            "CH_FOLDERS = {{{}: \"/work\", {}: \"/scratch\", {}: \"/output\"}}",
            CH_FOLDERS[0], CH_FOLDERS[1], CH_FOLDERS[2]
        )));
        assert_eq!(GUEST_FOLDERS, ["/work", "/scratch", "/output"]);
        assert!(helper.contains("MAX_PAYLOAD = 64 * 1024"));
        assert!(
            helper.contains("filter=\"data\""),
            "tar is extracted with the safe filter"
        );
        assert!(lf(INSTALL_SCRIPT).contains("mm-qemu-image-ready"));
        assert!(lf(INSTALL_SCRIPT).contains("qemu-guest.py"));
    }

    #[tokio::test]
    async fn a_missing_install_is_unavailable_never_a_host_run() {
        let dir = fixture();
        let run = spec(dir.path());
        // No image.
        let sb = QemuSandbox::new(dir.path().join("none.qcow2")).with_qemu(dir.path().join("qemu"));
        assert!(matches!(sb.launch(&run).await, Err(SandboxError::Unavailable(_))));
        assert!(matches!(sb.run(&run).await, Err(SandboxError::Unavailable(_))));
        assert!(!sb.probe().await.passed());
        assert!(!sb.available().await);
        assert_eq!(sb.backend(), "qemu");
        // An image but no QEMU binary.
        std::fs::write(dir.path().join("img"), b"x").unwrap();
        let mut sb = QemuSandbox::new(dir.path().join("img"));
        sb.qemu = None;
        assert!(matches!(sb.launch(&run).await, Err(SandboxError::Unavailable(_))));
        assert!(!sb.probe().await.passed());
        // A binary and an image, but a bad accelerator.
        std::fs::write(dir.path().join("qemu"), b"x").unwrap();
        let mut sb = QemuSandbox::new(dir.path().join("img")).with_qemu(dir.path().join("qemu"));
        sb.accel = "tcg,x".into();
        assert!(matches!(sb.launch(&run).await, Err(SandboxError::Unavailable(_))));
    }

    #[tokio::test]
    async fn a_spec_that_hands_over_too_much_is_refused_before_qemu() {
        let dir = fixture();
        let sb = QemuSandbox::new(dir.path().join("img")).with_qemu(dir.path().join("qemu"));
        let mut run = spec(dir.path());
        run.network = Network::Proxy {
            hosts: vec!["*".into()],
        };
        assert!(sb.launch(&run).await.is_err(), "a wildcard over everything");
        run.network = Network::None;
        run.limits.memory_bytes = 0;
        assert!(sb.launch(&run).await.is_err());
    }
}
