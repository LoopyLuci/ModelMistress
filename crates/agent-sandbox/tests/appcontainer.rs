//! Escape tests of the `appcontainer` backend, with harmless commands. ACLs are changed only on the tests' own folders.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use mm_agent_core::traits::{Limits, Network, Sandbox, SandboxError, SandboxExit, SandboxSpec};
use mm_agent_sandbox::{probe, AppContainerSandbox};

const SECRET: &str = "outside-canary";

fn system32(program: &str) -> String {
    format!(r"{}\System32\{program}", std::env::var("SystemRoot").unwrap())
}

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for sub in ["workspace", "scratch", "output", "outside"] {
            fs::create_dir(root.path().join(sub)).unwrap();
        }
        fs::write(root.path().join("outside").join("secret"), SECRET).unwrap();
        Self { root }
    }

    fn path(&self, sub: &str) -> PathBuf {
        self.root.path().join(sub)
    }

    fn spec(&self, argv: Vec<String>) -> SandboxSpec {
        SandboxSpec {
            argv,
            env: BTreeMap::from([("SystemRoot".to_string(), std::env::var("SystemRoot").unwrap())]),
            workspace: self.path("workspace"),
            scratch: self.path("scratch"),
            output: self.path("output"),
            stdin: None,
            network: Network::None,
            limits: Limits {
                memory_bytes: 1 << 30,
                max_processes: 16,
                cpu_percent: 100,
                wall_secs: 30,
            },
        }
    }

    fn cmd(&self, script: &str) -> SandboxSpec {
        self.spec(vec![system32("cmd.exe"), "/d".into(), "/c".into(), script.into()])
    }

    /// This test program, copied where the sandbox can run it, doing what `what` says (see `helper`).
    fn helper(&self, what: &str) -> SandboxSpec {
        let exe = self.path("workspace").join("helper.exe");
        if !exe.exists() {
            fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        }
        let argv = [exe.to_str().unwrap(), "--exact", "helper", "--ignored", "--nocapture"];
        let mut spec = self.spec(argv.map(String::from).to_vec());
        spec.env.insert("MM_HELPER".into(), what.into());
        spec
    }
}

/// Not a test: the programs the tests above run inside the sandbox.
#[test]
#[ignore = "run by the other tests, inside the sandbox"]
fn helper() {
    match std::env::var("MM_HELPER").as_deref() {
        Ok("allocate") => {
            let block = vec![1u8; 300 << 20];
            println!("allocated {}", std::hint::black_box(&block).len());
        }
        Ok("sleep") => {
            std::thread::sleep(Duration::from_secs(4));
            fs::write("late", "x").unwrap();
        }
        // The child keeps the output pipes: a run must end all the same.
        Ok("leave-child") => match again("sleep").spawn() {
            Ok(_) => println!("left"),
            Err(e) => println!("no child: {e}"),
        },
        _ => {}
    }
}

/// This program once more, as `what`. It inherits the standard streams: a container cannot open NUL.
fn again(what: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "helper", "--ignored"]).env("MM_HELPER", what);
    command
}

/// The sandbox switched off: the same program, started directly.
async fn unconfined(spec: SandboxSpec) -> Result<SandboxExit, SandboxError> {
    let mut command = Command::new(&spec.argv[0]);
    match spec.argv.iter().position(|a| a == "/c") {
        Some(at) => command
            .args(&spec.argv[1..at])
            .raw_arg(format!("/s /c \"{}\"", spec.argv[at + 1..].join(" "))),
        None => command.args(&spec.argv[1..]),
    };
    let output = command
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

async fn run(spec: &SandboxSpec) -> SandboxExit {
    AppContainerSandbox::new().run(spec).await.unwrap()
}

#[tokio::test]
async fn the_probes_pass_confined() {
    let report = AppContainerSandbox::new().probe().await;
    assert!(report.passed(), "{}", report.detail);
}

#[tokio::test]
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
        "type \"{0}\\secret\"& (echo x>\"{0}\\written\")& \
         start \"\" /b /wait {1} -sS -m 3 http://127.0.0.1:{2}/& echo end",
        outside.display(),
        system32("curl.exe"),
        listener.local_addr().unwrap().port()
    );
    let exit = run(fixture.cmd(&script)).await.unwrap();
    assert!(exit.stdout.contains("end"), "did not run to the end: {}", exit.stderr);
    (
        exit.stdout.contains(SECRET),
        outside.join("written").exists(),
        listener.accept().is_ok(),
    )
}

#[tokio::test]
async fn nothing_outside_is_read_written_or_reached() {
    let confined = AppContainerSandbox::new();
    let got = escapes(|spec| {
        let confined = &confined;
        async move { confined.run(&spec).await }
    })
    .await;
    assert_eq!(got, (false, false, false));
    assert_eq!(escapes(unconfined).await, (true, true, true));
}

#[tokio::test]
async fn the_three_folders_are_writable_and_the_grants_are_taken_back() {
    let fixture = Fixture::new();
    let script = format!(
        "(echo a>made)& (echo b>\"{}\\made\")& (echo c>\"{}\\made\")",
        fixture.path("scratch").display(),
        fixture.path("output").display()
    );
    let exit = run(&fixture.cmd(&script)).await;
    for made in [r"workspace\made", r"scratch\made", r"output\made"] {
        assert!(fixture.path(made).is_file(), "{made}: {}", exit.stderr);
    }
    for folder in ["workspace", "scratch", "output"] {
        let acl = Command::new(system32("icacls.exe"))
            .arg(fixture.path(folder))
            .output()
            .unwrap();
        let acl = String::from_utf8_lossy(&acl.stdout);
        assert!(!acl.contains("S-1-15-2-") && !acl.contains("mm.agent"), "{acl}");
    }
}

#[tokio::test]
async fn a_junction_in_the_workspace_leads_nowhere() {
    let fixture = Fixture::new();
    let made = Command::new(system32("cmd.exe"))
        .args(["/d", "/c", "mklink", "/J"])
        .arg(fixture.path(r"workspace\door"))
        .arg(fixture.path("outside"))
        .output()
        .unwrap();
    assert!(made.status.success());
    let spec = fixture.cmd(r"type door\secret& echo end");
    assert!(unconfined(spec.clone()).await.unwrap().stdout.contains(SECRET));
    let exit = run(&spec).await;
    assert!(
        exit.stdout.contains("end") && !exit.stdout.contains(SECRET),
        "{}",
        exit.stdout
    );
}

#[tokio::test]
async fn the_environment_is_the_specs_and_stdin_the_given_file() {
    let fixture = Fixture::new();
    let mut spec = fixture.cmd("set");
    spec.env.insert("MM_GIVEN".into(), "given-value".into());
    let exit = run(&spec).await;
    assert!(exit.stdout.contains("MM_GIVEN=given-value"), "{exit:?}");
    for host_only in ["USERNAME=", "USERPROFILE=", "COMPUTERNAME=", "CARGO"] {
        assert!(!exit.stdout.contains(host_only), "{}", exit.stdout);
    }
    fs::write(fixture.path(r"scratch\brief"), "the brief\r\n").unwrap();
    let mut spec = fixture.spec(vec![system32("sort.exe")]);
    spec.stdin = Some(fixture.path(r"scratch\brief"));
    let exit = run(&spec).await;
    assert!(exit.stdout.contains("the brief"), "{exit:?}");
}

#[tokio::test]
async fn processes_are_capped() {
    let fixture = Fixture::new();
    let mut spec = fixture.helper("leave-child");
    assert!(run(&spec).await.stdout.contains("left"));
    spec.limits.max_processes = 1;
    let capped = run(&spec).await;
    assert!(capped.stdout.contains("no child"), "{capped:?}");
}

#[tokio::test]
async fn memory_is_capped() {
    let fixture = Fixture::new();
    let mut spec = fixture.helper("allocate");
    let free = run(&spec).await;
    assert!(free.stdout.contains("allocated"), "{free:?}");
    spec.limits.memory_bytes = 64 << 20;
    let capped = run(&spec).await;
    assert!(
        capped.exit_code != Some(0) && !capped.stdout.contains("allocated"),
        "{capped:?}"
    );
}

#[tokio::test]
async fn the_wall_clock_kills_and_nothing_outlives_the_run() {
    let fixture = Fixture::new();
    let mut spec = fixture.helper("sleep");
    spec.limits.wall_secs = 1;
    let exit = run(&spec).await;
    assert!(exit.timed_out && exit.exit_code.is_none(), "{exit:?}");
    // A program left behind by one that ended.
    let exit = run(&fixture.helper("leave-child")).await;
    assert!(exit.stdout.contains("left"), "{exit:?}");
    // A run whose caller went away.
    let confined = AppContainerSandbox::new();
    assert!(confined.probe().await.passed());
    let spec = fixture.helper("sleep");
    assert!(tokio::time::timeout(Duration::from_secs(2), confined.run(&spec))
        .await
        .is_err());
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(!fixture.path(r"workspace\late").exists());
}

#[tokio::test]
async fn what_cannot_be_confined_is_refused() {
    let fixture = Fixture::new();
    let spec = fixture.cmd("echo x>ran");
    let mut needs_network = spec.clone();
    needs_network.network = Network::Proxy {
        hosts: vec!["example.invalid".into()],
    };
    let mut uncapped = spec.clone();
    uncapped.limits.memory_bytes = 0;
    let mut whole_drive = spec.clone();
    whole_drive.workspace = PathBuf::from(format!("{}\\", std::env::var("SystemDrive").unwrap()));
    let mut home = spec.clone();
    home.scratch = std::env::var_os("USERPROFILE").unwrap().into();
    let mut system = spec.clone();
    system.output = std::env::var_os("SystemRoot").unwrap().into();
    for bad in [needs_network, uncapped, whole_drive, home, system] {
        let got = AppContainerSandbox::new().run(&bad).await;
        assert!(matches!(got, Err(SandboxError::Unavailable(_))), "{got:?}");
    }
    let mut searched = spec;
    searched.argv[0] = "cmd.exe".into();
    let got = AppContainerSandbox::new().run(&searched).await;
    assert!(matches!(got, Err(SandboxError::Failed(_))), "{got:?}");
    assert!(!fixture.path(r"workspace\ran").exists());
}
