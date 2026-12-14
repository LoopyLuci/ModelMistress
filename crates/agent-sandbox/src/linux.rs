//! The `linux` backend (design 4.5): bubblewrap with new user, network, process, IPC and mount namespaces, Landlock
//! applied inside them by the init helper, and cgroup limits. It has no relay yet, so it runs tasks that need no
//! network.
//!
//! The init helper is a program that calls [`init_if_requested`] first thing in `main`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use mm_agent_core::traits::{ProbeReport, Sandbox, SandboxError, SandboxExit, SandboxSpec};

use crate::probe;

/// The first argument that turns the helper into the sandbox's init.
pub const INIT_ARG: &str = "--mm-sandbox-init";

pub struct LinuxSandbox {
    /// A program that calls [`init_if_requested`]; it is bound read-only into the sandbox.
    pub helper: PathBuf,
    pub bwrap: PathBuf,
    /// The delegated cgroup under which each run gets its own; default: this process's cgroup.
    pub cgroup_parent: Option<PathBuf>,
    proven: AtomicBool,
}

impl LinuxSandbox {
    pub fn new(helper: impl Into<PathBuf>) -> Self {
        Self {
            helper: helper.into(),
            bwrap: "/usr/bin/bwrap".into(),
            cgroup_parent: None,
            proven: AtomicBool::new(false),
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn launch(&self, _spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        Err(crate::unavailable("the linux backend needs Linux"))
    }
}

#[async_trait]
impl Sandbox for LinuxSandbox {
    fn backend(&self) -> &str {
        "linux"
    }

    async fn probe(&self) -> ProbeReport {
        probe::probe(|spec| async move { self.launch(&spec).await }).await
    }

    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        if !self.proven.load(Ordering::Acquire) {
            let report = self.probe().await;
            if !report.passed() {
                return Err(crate::unavailable(format!("the probes failed: {}", report.detail)));
            }
            self.proven.store(true, Ordering::Release);
        }
        self.launch(spec).await
    }
}

/// In the helper's `main`: when started as the sandbox's init, confines this process with Landlock and becomes the
/// task's program. Returns only when the process was started for something else.
pub fn init_if_requested() {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).is_some_and(|a| a == INIT_ARG) {
        inside::init(std::env::args_os().skip(2).collect());
    }
}

#[cfg(target_os = "linux")]
mod inside {
    use std::ffi::OsString;
    use std::io::Write;
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use landlock::{
        path_beneath_rules, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetError, RulesetStatus, ABI,
    };

    /// What the init writes to its status file once Landlock holds.
    pub(super) const CONFINED: &str = "confined";

    /// Arguments: `STATUS_FD [--no-pwd] [--ro PATH]... [--rw PATH]... -- PROGRAM ARGS...`
    pub(super) fn init(args: Vec<OsString>) -> ! {
        let refuse = |why: String| -> ! {
            eprintln!("sandbox init: {why}; the program was not run");
            std::process::exit(126)
        };
        let mut args = args.into_iter();
        let Some(status) = args.next().and_then(|a| a.to_str()?.parse::<i32>().ok()) else {
            refuse("no status file".into())
        };
        let (mut ro, mut rw, mut no_pwd) = (Vec::new(), Vec::new(), false);
        loop {
            match args.next().as_ref().and_then(|a| a.to_str()) {
                Some("--ro") => ro.extend(args.next()),
                Some("--rw") => rw.extend(args.next()),
                Some("--no-pwd") => no_pwd = true,
                Some("--") => break,
                _ => refuse("bad arguments".into()),
            }
        }
        let Some(program) = args.next() else {
            refuse("no program".into())
        };
        if let Err(why) = restrict(&ro, &rw) {
            refuse(why);
        }
        {
            // SAFETY: the launcher left this descriptor open for us and nothing else in this process uses it. It is
            // closed here, before the program starts.
            let mut file = unsafe { std::fs::File::from_raw_fd(status) };
            if file.write_all(CONFINED.as_bytes()).is_err() {
                refuse("cannot report".into());
            }
        }
        let mut command = Command::new(&program);
        command.args(args);
        // bwrap sets it; the environment is the spec's and no more.
        if no_pwd {
            command.env_remove("PWD");
        }
        let error = command.exec();
        eprintln!("sandbox init: cannot start {}: {error}", program.to_string_lossy());
        std::process::exit(127)
    }

    /// Landlock: read and run beneath `ro`, everything beneath `rw`, nothing else. A kernel that cannot enforce all
    /// of it is refused.
    fn restrict(ro: &[OsString], rw: &[OsString]) -> Result<(), String> {
        // V3 is the first that also covers truncation.
        let abi = ABI::V3;
        let apply = || -> Result<RulesetStatus, RulesetError> {
            Ok(Ruleset::default()
                .set_compatibility(CompatLevel::HardRequirement)
                .handle_access(AccessFs::from_all(abi))?
                .create()?
                .add_rules(path_beneath_rules(ro, AccessFs::from_read(abi)))?
                .add_rules(path_beneath_rules(rw, AccessFs::from_all(abi)))?
                .restrict_self()?
                .ruleset)
        };
        match apply() {
            Ok(RulesetStatus::FullyEnforced) => Ok(()),
            Ok(_) => Err("Landlock is not fully enforced".into()),
            Err(e) => Err(format!("no Landlock: {e}")),
        }
    }
}

#[cfg(target_os = "linux")]
mod outside {
    use std::ffi::OsString;
    use std::fs::File;
    use std::io::{Read, Seek, Write};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::process::Stdio;
    use std::time::Duration;

    use mm_agent_core::traits::Network;
    use tokio::io::{AsyncRead, AsyncReadExt};
    use tokio::task::JoinHandle;

    use super::*;
    use crate::limits::{Cgroup, Tail};
    use crate::{check_spec, unavailable};

    /// Where the helper appears inside.
    const INIT_PATH: &str = "/run/mm-init";
    /// The parts of /etc that running programs and checking TLS need; none holds a secret.
    const ETC: &[&str] = &[
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/ld.so.conf.d",
        "/etc/alternatives",
        "/etc/ssl/certs",
    ];

    /// An anonymous file the sandbox can be handed by number.
    fn memfd() -> std::io::Result<File> {
        // SAFETY: a constant, terminated name; a negative result is checked before the descriptor is owned.
        let fd = unsafe { libc::memfd_create(c"mm-sandbox".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: a descriptor this process just made and nothing else owns.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// bwrap's options, and the folders Landlock lets the program read. The options go by file, not argument list:
    /// the environment holds the run token.
    fn options(spec: &SandboxSpec, helper: &Path, folders: [&Path; 3]) -> (Vec<u8>, Vec<OsString>) {
        let mut out = Vec::new();
        let mut readable: Vec<OsString> = vec!["/usr".into(), "/proc".into()];
        let mut add = |parts: &[&[u8]]| {
            for part in parts {
                out.extend_from_slice(part);
                out.push(0);
            }
        };
        for flag in [
            "--unshare-user",
            "--unshare-net",
            "--unshare-pid",
            "--unshare-ipc",
            "--unshare-uts",
            "--unshare-cgroup",
            "--disable-userns",
            "--die-with-parent",
            "--new-session",
        ] {
            add(&[flag.as_bytes()]);
        }
        add(&[b"--cap-drop", b"ALL"]);
        add(&[b"--ro-bind", b"/usr", b"/usr"]);
        for dir in ["/bin", "/sbin", "/lib", "/lib32", "/lib64"] {
            if let Ok(target) = std::fs::read_link(dir) {
                add(&[b"--symlink", target.as_os_str().as_bytes(), dir.as_bytes()]);
            } else if Path::new(dir).is_dir() {
                add(&[b"--ro-bind", dir.as_bytes(), dir.as_bytes()]);
                readable.push(dir.into());
            }
        }
        for path in ETC {
            if Path::new(path).exists() {
                add(&[b"--ro-bind", path.as_bytes(), path.as_bytes()]);
                readable.push((*path).into());
            }
        }
        add(&[b"--proc", b"/proc", b"--dev", b"/dev", b"--tmpfs", b"/tmp"]);
        add(&[b"--ro-bind", helper.as_os_str().as_bytes(), INIT_PATH.as_bytes()]);
        // At the paths the spec names, so arguments and variables that name them hold inside.
        let given = [&spec.workspace, &spec.scratch, &spec.output];
        for (real, inside) in folders.iter().zip(given) {
            add(&[b"--bind", real.as_os_str().as_bytes(), inside.as_os_str().as_bytes()]);
        }
        add(&[b"--remount-ro", b"/"]);
        add(&[b"--chdir", spec.workspace.as_os_str().as_bytes()]);
        for (name, value) in &spec.env {
            add(&[b"--setenv", name.as_bytes(), value.as_bytes()]);
        }
        (out, readable)
    }

    fn collect(stream: Option<impl AsyncRead + Unpin + Send + 'static>) -> JoinHandle<String> {
        tokio::spawn(async move {
            let mut tail = Tail::default();
            if let Some(mut stream) = stream {
                let mut buffer = vec![0; 64 * 1024];
                while let Ok(n @ 1..) = stream.read(&mut buffer).await {
                    tail.push(&buffer[..n]);
                }
            }
            tail.text()
        })
    }

    impl LinuxSandbox {
        pub(super) async fn launch(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
            let folders = check_spec(spec)?;
            if spec.network != Network::None {
                return Err(unavailable("the linux backend has no relay yet"));
            }
            for (path, what) in [(&self.bwrap, "bubblewrap"), (&self.helper, "the init helper")] {
                if !path.is_absolute() || !path.is_file() {
                    return Err(unavailable(format!("{what} is missing: {}", path.display())));
                }
            }
            let cgroup = Cgroup::create(self.cgroup_parent.as_deref(), &spec.limits)?;
            let procs = cgroup.procs()?;

            let real = [&folders.workspace, &folders.scratch, &folders.output].map(|p| p.as_path());
            let (options, readable) = options(spec, &self.helper, real);
            let mut args_file = memfd().map_err(unavailable)?;
            args_file
                .write_all(&options)
                .and_then(|()| args_file.rewind())
                .map_err(unavailable)?;
            let mut status = memfd().map_err(unavailable)?;

            let mut command = tokio::process::Command::new(&self.bwrap);
            command
                .arg("--args")
                .arg(args_file.as_raw_fd().to_string())
                .arg("--")
                .arg(INIT_PATH)
                .arg(INIT_ARG)
                .arg(status.as_raw_fd().to_string());
            if !spec.env.contains_key("PWD") {
                command.arg("--no-pwd");
            }
            for path in &readable {
                command.arg("--ro").arg(path);
            }
            for path in [&spec.workspace, &spec.scratch, &spec.output] {
                command.arg("--rw").arg(path);
            }
            command.args(["--rw", "/tmp", "--rw", "/dev", "--"]).args(&spec.argv);
            let stdin = match &spec.stdin {
                Some(path) => Stdio::from(File::open(path).map_err(|e| SandboxError::Failed(format!("stdin: {e}")))?),
                None => Stdio::null(),
            };
            command
                .env_clear()
                .stdin(stdin)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            let (procs_fd, args_fd, status_fd) = (procs.as_raw_fd(), args_file.as_raw_fd(), status.as_raw_fd());
            // SAFETY: only async-signal-safe system calls, on descriptors that outlive the spawn.
            unsafe {
                command.pre_exec(move || {
                    let check = |ok: bool| ok.then_some(()).ok_or_else(std::io::Error::last_os_error);
                    // Into the cgroup before anything runs, so nothing can be outside it.
                    check(libc::write(procs_fd, b"0".as_ptr().cast(), 1) == 1)?;
                    // Nothing this process happens to hold open goes in, only the two files below.
                    check(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, libc::CLOSE_RANGE_CLOEXEC) == 0)?;
                    check(libc::fcntl(args_fd, libc::F_SETFD, 0) == 0)?;
                    check(libc::fcntl(status_fd, libc::F_SETFD, 0) == 0)
                });
            }
            let mut child = command
                .spawn()
                .map_err(|e| unavailable(format!("cannot start bubblewrap: {e}")))?;
            let stdout = collect(child.stdout.take());
            let stderr = collect(child.stderr.take());

            let wall = Duration::from_secs(spec.limits.wall_secs);
            let ended = tokio::time::timeout(wall, child.wait()).await;
            let timed_out = ended.is_err();
            // Whatever is still running goes, which also ends the output streams.
            cgroup.kill();
            let failed = |e: &dyn std::fmt::Display| SandboxError::Failed(e.to_string());
            let exit = match ended {
                Ok(exit) => exit,
                Err(_) => child.wait().await,
            }
            .map_err(|e| failed(&e))?;
            let stdout = stdout.await.map_err(|e| failed(&e))?;
            let stderr = stderr.await.map_err(|e| failed(&e))?;

            let mut said = String::new();
            status
                .rewind()
                .and_then(|()| status.read_to_string(&mut said))
                .map_err(unavailable)?;
            if !timed_out && said != inside::CONFINED {
                return Err(unavailable(format!("confinement was not set up: {}", stderr.trim())));
            }
            Ok(SandboxExit {
                exit_code: if timed_out { None } else { exit.code() },
                timed_out,
                stdout,
                stderr,
            })
        }
    }
}
