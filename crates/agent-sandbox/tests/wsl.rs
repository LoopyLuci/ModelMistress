//! Live tests of the `wsl` backend. They create and remove distros named `mm-agent-*` and nothing else, so they run
//! only when asked: `MM_LIVE_WSL=1`, `MM_WSL_BASE` (the base image tar) and `MM_WSL_ROOT` (a folder for the distros).
//! `MM_WSL_ROOTFS` (a Debian-family rootfs tar) makes the first test build the base image at `MM_WSL_BASE` first.

use std::collections::BTreeMap;
use std::path::PathBuf;

use mm_agent_core::traits::{Limits, Network, Sandbox, SandboxSpec};
use mm_agent_sandbox::WslSandbox;

fn live() -> Option<WslSandbox> {
    if std::env::var("MM_LIVE_WSL").ok().as_deref() != Some("1") {
        return None;
    }
    let base = PathBuf::from(std::env::var("MM_WSL_BASE").expect("MM_WSL_BASE"));
    let root = PathBuf::from(std::env::var("MM_WSL_ROOT").expect("MM_WSL_ROOT"));
    Some(WslSandbox::new(base, root))
}

fn spec(root: &std::path::Path, script: &str, network: Network) -> SandboxSpec {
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
        network,
        limits: Limits {
            memory_bytes: 512 << 20,
            max_processes: 64,
            cpu_percent: 100,
            wall_secs: 120,
        },
    }
}

#[tokio::test]
async fn wsl_live_builds_the_base_when_given_a_rootfs() {
    let (Some(sb), Ok(rootfs)) = (live(), std::env::var("MM_WSL_ROOTFS")) else {
        return;
    };
    sb.build_base(std::path::Path::new(&rootfs), &sb.base).await.unwrap();
    assert!(sb.base.is_file());
}

#[tokio::test]
async fn wsl_live_probe_passes_and_files_come_back() {
    let Some(sb) = live() else { return };
    let report = sb.probe().await;
    assert!(report.passed(), "{}", report.detail);
    let dir = tempfile::tempdir().unwrap();
    let run = spec(dir.path(), "echo hi; echo data > /output/result.txt", Network::None);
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
async fn wsl_live_a_runaway_is_cut_off() {
    let Some(sb) = live() else { return };
    let dir = tempfile::tempdir().unwrap();
    let mut run = spec(dir.path(), "sleep 300", Network::None);
    run.limits.wall_secs = 5;
    let exit = sb.run(&run).await.unwrap();
    assert!(exit.timed_out);
}
