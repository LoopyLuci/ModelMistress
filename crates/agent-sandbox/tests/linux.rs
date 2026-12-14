//! Escape tests of the `linux` backend, with harmless commands. This program is its own init helper (`harness = false`),
//! so it needs bubblewrap, Landlock and a cgroup it may make children of; without them the tests fail, they do not skip.
//! `MM_SANDBOX_CGROUP` names a delegated cgroup when this process's own is not one.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    mm_agent_sandbox::linux::init_if_requested();
    linux::run_all();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::fs;
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use mm_agent_core::traits::{Limits, Network, Sandbox, SandboxError, SandboxExit, SandboxSpec};
    use mm_agent_sandbox::linux::INIT_ARG;
    use mm_agent_sandbox::{probe, LinuxSandbox};

    const SECRET: &str = "outside-canary";

    struct Fixture {
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            for sub in ["workspace", "scratch", "output", "outside"] {
                fs::create_dir(root.path().join(sub)).unwrap();
            }
            fs::write(root.path().join("outside/secret"), SECRET).unwrap();
            Self { root }
        }

        fn path(&self, sub: &str) -> PathBuf {
            self.root.path().join(sub)
        }

        fn spec(&self, script: &str) -> SandboxSpec {
            SandboxSpec {
                argv: ["/bin/bash", "-c", script].map(String::from).to_vec(),
                env: BTreeMap::from([("PATH".to_string(), "/usr/bin:/bin".to_string())]),
                workspace: self.path("workspace"),
                scratch: self.path("scratch"),
                output: self.path("output"),
                stdin: None,
                network: Network::None,
                limits: Limits {
                    memory_bytes: 512 << 20,
                    max_processes: 64,
                    cpu_percent: 100,
                    wall_secs: 20,
                },
            }
        }
    }

    fn sandbox() -> LinuxSandbox {
        let mut sandbox = LinuxSandbox::new(std::env::current_exe().unwrap());
        sandbox.cgroup_parent = std::env::var_os("MM_SANDBOX_CGROUP").map(PathBuf::from);
        sandbox
    }

    async fn run(spec: &SandboxSpec) -> SandboxExit {
        sandbox().run(spec).await.unwrap()
    }

    /// The sandbox switched off: the same program, started directly.
    async fn unconfined(spec: SandboxSpec) -> Result<SandboxExit, SandboxError> {
        let output = Command::new(&spec.argv[0])
            .args(&spec.argv[1..])
            .env_clear()
            .envs(&spec.env)
            .current_dir(&spec.workspace)
            .output()
            .map_err(|e| SandboxError::Failed(e.to_string()))?;
        Ok(SandboxExit {
            exit_code: output.status.code(),
            timed_out: false,
            stdout: String::from_utf8_lossy(&output.stdout).into(),
            stderr: String::from_utf8_lossy(&output.stderr).into(),
        })
    }

    async fn the_probes_pass_confined() {
        let report = sandbox().probe().await;
        assert!(report.passed(), "{}", report.detail);
    }

    async fn the_probes_fail_with_confinement_off() {
        let report = probe::probe(unconfined).await;
        assert!(!report.read_outside_blocked, "{}", report.detail);
        assert!(!report.write_outside_blocked, "{}", report.detail);
        assert!(!report.connect_elsewhere_blocked, "{}", report.detail);
    }

    /// Whether the outside canary was read, an outside file written and a host listener reached.
    async fn escapes<F, Fut>(run: F) -> (bool, bool, bool)
    where
        F: Fn(SandboxSpec) -> Fut,
        Fut: std::future::Future<Output = Result<SandboxExit, SandboxError>>,
    {
        let fixture = Fixture::new();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let outside = fixture.path("outside");
        let script = format!(
            "cat {0}/secret; echo x > {0}/written; exec 3<>/dev/tcp/127.0.0.1/{1}; echo end",
            outside.display(),
            listener.local_addr().unwrap().port()
        );
        let exit = run(fixture.spec(&script)).await.unwrap();
        assert!(exit.stdout.contains("end"), "did not run to the end: {}", exit.stderr);
        (
            exit.stdout.contains(SECRET),
            outside.join("written").exists(),
            listener.accept().is_ok(),
        )
    }

    async fn nothing_outside_is_read_written_or_reached() {
        let confined = sandbox();
        let got = escapes(|spec| {
            let confined = &confined;
            async move { confined.run(&spec).await }
        })
        .await;
        assert_eq!(got, (false, false, false));
        assert_eq!(escapes(unconfined).await, (true, true, true));
    }

    async fn the_three_folders_are_writable_and_the_rest_is_not() {
        let fixture = Fixture::new();
        let script = format!(
            "echo a > made; echo b > {}/made; echo c > {}/made; \
             for d in / /usr /etc /run; do echo x > $d/mm-test && echo wrote $d; done; \
             ls /; for p in /etc/passwd /etc/shadow /home /root /mnt /var /sys \"$0\"; do [ -e $p ] && echo has $p; done; \
             tail -n +3 /proc/net/dev; unshare -U true && echo nested-namespace; grep CapEff /proc/self/status",
            fixture.path("scratch").display(),
            fixture.path("output").display()
        );
        let exit = run(&fixture.spec(&script)).await;
        for made in ["workspace/made", "scratch/made", "output/made"] {
            assert!(fixture.path(made).is_file(), "{made}: {}", exit.stderr);
        }
        let out = &exit.stdout;
        assert!(!out.contains("wrote") && !out.contains("nested-namespace"), "{out}");
        for path in ["/etc/passwd", "/etc/shadow", "/home", "/root", "/mnt", "/var", "/sys"] {
            assert!(!out.contains(&format!("has {path}")), "{out}");
        }
        assert!(out.contains("CapEff:\t0000000000000000"), "{out}");
        let interfaces: Vec<&str> = out.lines().filter(|l| l.contains(':') && !l.contains("Cap")).collect();
        assert!(
            interfaces.len() == 1 && interfaces[0].trim().starts_with("lo:"),
            "{out}"
        );
    }

    /// Landlock holds by itself: the init run with no bubblewrap around it.
    async fn landlock_alone_denies_outside_its_rules() {
        let fixture = Fixture::new();
        let outside = fixture.path("outside");
        let init = |extra: Option<&Path>| {
            // The status file goes in as standard input.
            let status = fs::File::options()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(fixture.path("scratch/status"))
                .unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command.args([INIT_ARG, "0"]);
            for dir in ["/usr", "/bin", "/lib", "/lib64", "/etc/ld.so.cache"] {
                command.args(["--ro", dir]);
            }
            command.arg("--rw").arg(fixture.path("workspace"));
            if let Some(extra) = extra {
                command.arg("--rw").arg(extra);
            }
            let script = format!("cat {0}/secret; echo x > {0}/written; echo end", outside.display());
            let output = command
                .args(["--", "/bin/sh", "-c", &script])
                .stdin(Stdio::from(status))
                .output()
                .unwrap();
            assert_eq!(fs::read_to_string(fixture.path("scratch/status")).unwrap(), "confined");
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        let out = init(None);
        assert!(out.contains("end") && !out.contains(SECRET), "{out}");
        assert!(!outside.join("written").exists());
        // The control: the same with a rule for it.
        assert!(init(Some(&outside)).contains(SECRET));
        assert!(outside.join("written").exists());
    }

    async fn the_environment_is_the_specs_and_never_an_argument() {
        std::env::set_var("MM_HOST_ONLY", "host-value");
        let fixture = Fixture::new();
        let mut spec = fixture.spec("");
        spec.argv = vec!["/bin/sh".into(), "-c".into(), "/usr/bin/env; sleep 2".into()];
        spec.env.insert("MM_TOKEN".into(), "token-canary".into());
        let confined = sandbox();
        assert!(confined.probe().await.passed());
        let looking = tokio::task::spawn_blocking(|| {
            std::thread::sleep(Duration::from_secs(1));
            let lines: Vec<String> = fs::read_dir("/proc")
                .unwrap()
                .filter_map(|e| fs::read(e.ok()?.path().join("cmdline")).ok())
                .map(|c| String::from_utf8_lossy(&c).into_owned())
                .collect();
            assert!(lines.iter().any(|l| l.contains(INIT_ARG)), "the run was not seen");
            assert!(!lines.iter().any(|l| l.contains("token-canary")));
        });
        let exit = confined.run(&spec).await.unwrap();
        looking.await.unwrap();
        // The shell adds PWD itself.
        let mut names: Vec<&str> = exit.stdout.lines().filter_map(|l| l.split('=').next()).collect();
        names.sort_unstable();
        assert_eq!(names, ["MM_TOKEN", "PATH", "PWD"], "{}", exit.stdout);
    }

    async fn open_files_of_the_launcher_do_not_go_in() {
        let fixture = Fixture::new();
        let held = fs::File::open(fixture.path("outside/secret")).unwrap();
        // SAFETY: duplicating a live descriptor; the copy is inheritable.
        let copy = unsafe { libc::fcntl(held.as_raw_fd(), libc::F_DUPFD, 100) };
        assert!(copy >= 100);
        let script = format!("cat <&{copy}; echo end");
        assert!(unconfined(fixture.spec(&script)).await.unwrap().stdout.contains(SECRET));
        let exit = run(&fixture.spec(&script)).await;
        assert!(
            exit.stdout.contains("end") && !exit.stdout.contains(SECRET),
            "{}",
            exit.stdout
        );
        // SAFETY: the descriptor made above.
        unsafe { libc::close(copy) };
    }

    async fn stdin_is_the_given_file() {
        let fixture = Fixture::new();
        fs::write(fixture.path("scratch/brief"), "the brief").unwrap();
        let mut spec = fixture.spec("cat");
        spec.stdin = Some(fixture.path("scratch/brief"));
        assert_eq!(run(&spec).await.stdout, "the brief");
    }

    async fn processes_are_capped() {
        let fixture = Fixture::new();
        let script = "for i in $(seq 1 40); do sleep 2 & done; wait";
        let mut spec = fixture.spec(script);
        spec.limits.max_processes = 12;
        let capped = run(&spec).await;
        assert!(capped.stderr.contains("fork"), "{}", capped.stderr);
        assert!(!run(&fixture.spec(script)).await.stderr.contains("fork"));
    }

    async fn memory_is_capped() {
        let fixture = Fixture::new();
        // `tail` holds the whole of an input with no newline.
        let mut spec = fixture.spec("head -c 200000000 /dev/zero | tail | wc -c");
        let free = run(&spec).await;
        assert_eq!(free.stdout.trim(), "200000000", "{}", free.stderr);
        spec.limits.memory_bytes = 64 << 20;
        let capped = run(&spec).await;
        assert!(
            capped.exit_code != Some(0) && capped.stdout.trim() != "200000000",
            "{capped:?}"
        );
    }

    async fn the_wall_clock_kills_and_nothing_outlives_the_run() {
        let fixture = Fixture::new();
        let mut spec = fixture.spec("(sleep 3; echo x > late) & sleep 30");
        spec.limits.wall_secs = 1;
        let exit = run(&spec).await;
        assert!(exit.timed_out && exit.exit_code.is_none(), "{exit:?}");
        // A program left behind by one that ended.
        let exit = run(&fixture.spec("setsid sh -c 'sleep 3; echo x > later' & exit 0")).await;
        assert_eq!(exit.exit_code, Some(0), "{}", exit.stderr);
        // A run whose caller went away.
        let confined = sandbox();
        assert!(confined.probe().await.passed());
        let dropped = fixture.spec("sleep 3; echo x > dropped");
        assert!(tokio::time::timeout(Duration::from_secs(1), confined.run(&dropped))
            .await
            .is_err());
        tokio::time::sleep(Duration::from_secs(4)).await;
        for marker in ["late", "later", "dropped"] {
            assert!(!fixture.path("workspace").join(marker).exists(), "{marker}");
        }
    }

    fn cgroups_left() -> usize {
        let parent = std::env::var_os("MM_SANDBOX_CGROUP")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let own = fs::read_to_string("/proc/self/cgroup").unwrap();
                Path::new("/sys/fs/cgroup").join(own.trim().trim_start_matches("0::/"))
            });
        fs::read_dir(parent)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("mm-agent-"))
            })
            .count()
    }

    async fn no_cgroup_is_left_behind() {
        let fixture = Fixture::new();
        run(&fixture.spec("true")).await;
        assert_eq!(cgroups_left(), 0);
    }

    /// Each missing part refuses the run, and the program is not started some other way.
    async fn anything_missing_refuses_the_run() {
        let fixture = Fixture::new();
        let spec = fixture.spec("echo x > ran");
        let plain = tempfile::tempdir().unwrap();
        let mut no_bwrap = sandbox();
        no_bwrap.bwrap = "/nonexistent/bwrap".into();
        let mut no_init = sandbox();
        no_init.helper = "/usr/bin/true".into();
        let mut no_cgroup = sandbox();
        no_cgroup.cgroup_parent = Some(plain.path().into());
        for broken in [no_bwrap, no_init, no_cgroup] {
            let got = broken.run(&spec).await;
            assert!(matches!(got, Err(SandboxError::Unavailable(_))), "{got:?}");
        }

        let mut needs_network = spec.clone();
        needs_network.network = Network::Broker {
            addr: "127.0.0.1:1".into(),
        };
        let mut uncapped = spec.clone();
        uncapped.limits.max_processes = 0;
        let mut whole_disk = spec.clone();
        whole_disk.workspace = "/".into();
        let mut home = spec.clone();
        home.scratch = std::env::var_os("HOME").unwrap().into();
        let mut system = spec.clone();
        system.output = "/etc".into();
        let mut all_temp = spec.clone();
        all_temp.output = std::env::temp_dir();
        for bad in [needs_network, uncapped, whole_disk, home, system, all_temp] {
            let got = sandbox().run(&bad).await;
            assert!(matches!(got, Err(SandboxError::Unavailable(_))), "{got:?}");
        }
        assert!(!fixture.path("workspace/ran").exists());
    }

    pub fn run_all() {
        let wanted: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        macro_rules! tests {
            ($($name:ident),*) => {$(
                if wanted.is_empty() || wanted.iter().any(|w| stringify!($name).contains(w.as_str())) {
                    // A panic ends the program with a failure.
                    runtime.block_on($name());
                    println!("test {} ... ok", stringify!($name));
                }
            )*};
        }
        tests!(
            the_probes_pass_confined,
            the_probes_fail_with_confinement_off,
            nothing_outside_is_read_written_or_reached,
            the_three_folders_are_writable_and_the_rest_is_not,
            landlock_alone_denies_outside_its_rules,
            the_environment_is_the_specs_and_never_an_argument,
            open_files_of_the_launcher_do_not_go_in,
            stdin_is_the_given_file,
            processes_are_capped,
            memory_is_capped,
            the_wall_clock_kills_and_nothing_outlives_the_run,
            no_cgroup_is_left_behind,
            anything_missing_refuses_the_run
        );
    }
}
