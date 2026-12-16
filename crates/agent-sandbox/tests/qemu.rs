//! Live tests of the `qemu` backend. They start a virtual machine, so they run only when asked: `MM_LIVE_QEMU=1`,
//! `MM_QEMU_IMAGE` (the image made with `guest/qemu-install.sh`); `MM_QEMU` names the binary when it is not on PATH,
//! `MM_QEMU_ACCEL` the accelerator (default tcg).

use std::collections::BTreeMap;
use std::path::PathBuf;

use mm_agent_core::traits::{Limits, Network, Sandbox, SandboxSpec};
use mm_agent_sandbox::QemuSandbox;

fn live() -> Option<QemuSandbox> {
    if std::env::var("MM_LIVE_QEMU").ok().as_deref() != Some("1") {
        return None;
    }
    let mut sb = QemuSandbox::new(PathBuf::from(std::env::var("MM_QEMU_IMAGE").expect("MM_QEMU_IMAGE")));
    if let Ok(qemu) = std::env::var("MM_QEMU") {
        sb = sb.with_qemu(qemu);
    }
    if let Ok(accel) = std::env::var("MM_QEMU_ACCEL") {
        sb.accel = accel;
    }
    Some(sb)
}

fn spec(root: &std::path::Path, script: &str) -> SandboxSpec {
    for sub in ["workspace", "scratch", "output"] {
        std::fs::create_dir_all(root.join(sub)).unwrap();
    }
    SandboxSpec {
        argv: ["/bin/sh", "-c", script].map(String::from).to_vec(),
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
    }
}

#[tokio::test]
async fn qemu_live_probe_passes_and_files_come_back() {
    let Some(sb) = live() else { return };
    let report = sb.probe().await;
    assert!(report.passed(), "{}", report.detail);
    let dir = tempfile::tempdir().unwrap();
    let run = spec(dir.path(), "echo hi; echo data > /output/result.txt");
    let exit = sb.run(&run).await.unwrap();
    assert_eq!(exit.exit_code, Some(0), "{} {}", exit.stdout, exit.stderr);
    assert_eq!(exit.stdout.trim(), "hi");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("output/result.txt"))
            .unwrap()
            .trim(),
        "data"
    );
}

#[tokio::test]
async fn qemu_live_a_run_over_its_wall_time_is_killed() {
    let Some(sb) = live() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut run = spec(dir.path(), "sleep 600");
    run.limits.wall_secs = 20;
    let exit = sb.run(&run).await.unwrap();
    assert!(exit.timed_out);
}
