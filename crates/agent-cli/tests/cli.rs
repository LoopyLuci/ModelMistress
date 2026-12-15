//! The built program, run as a person or a host would run it.

use std::io::Write;
use std::process::{Command, Stdio};

fn mm() -> Command {
    Command::new(env!("CARGO_BIN_EXE_mm-agent"))
}

#[test]
fn hooks_fail_open_on_garbage_and_answer_on_a_prompt() {
    let run = |input: &str| {
        let mut child = mm()
            .args(["hook", "route-gate"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let bad = run("not json at all");
    assert!(bad.status.success() && bad.stdout.is_empty());
    let good = run(r#"{"prompt":"fix this typo in the readme"}"#);
    assert!(good.status.success());
    let v: serde_json::Value = serde_json::from_slice(&good.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
}

#[test]
fn project_apply_dry_run_then_install_check_and_uninstall() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_str().unwrap();
    let dry = mm()
        .args(["project", "apply", "--path", dir, "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(dry.status.success());
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    // Without --yes and with no answer on stdin nothing is written.
    let no = mm()
        .args(["project", "apply", "--path", dir])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(no.status.code(), Some(2));
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    let yes = mm()
        .args([
            "project", "apply", "--path", dir, "--yes", "--level", "agents", "--off", "rules",
        ])
        .output()
        .unwrap();
    assert!(yes.status.success(), "{}", String::from_utf8_lossy(&yes.stderr));
    assert!(tmp.path().join(".mm-agent/protocols/build.md").is_file());
    assert!(!tmp.path().join("AGENTS.md").exists());
    let out = mm().args(["project", "check", "--path", dir]).output().unwrap();
    assert!(out.status.success());
    let un = mm().args(["project", "uninstall", "--path", dir]).output().unwrap();
    assert!(un.status.success());
    assert!(!tmp.path().join(".mm-agent/manifest.json").exists());
}

#[test]
fn export_and_chat_block_and_metrics_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("plugin");
    let ok = mm().args(["export", "--out", out.to_str().unwrap()]).output().unwrap();
    assert!(ok.status.success());
    assert!(out.join(".claude-plugin/plugin.json").is_file());
    let again = mm().args(["export", "--out", out.to_str().unwrap()]).output().unwrap();
    assert!(!again.status.success());
    let chat = mm().args(["project", "chat-block"]).output().unwrap();
    assert!(String::from_utf8_lossy(&chat.stdout).contains("UNVERIFIED"));
    let sum = mm()
        .args([
            "metrics",
            "summary",
            "--file",
            tmp.path().join("none.jsonl").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&sum.stdout).unwrap();
    assert_eq!(v["turns"], 0);
}

#[test]
fn run_refuses_to_start_a_lane_when_no_sandbox_is_offered_and_doctor_says_so() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path();
    for dir in ["repo", "work", "out"] {
        std::fs::create_dir(p.join(dir)).unwrap();
    }
    std::fs::write(p.join("repo/a.txt"), "a").unwrap();
    std::fs::write(
        p.join("task.json"),
        r#"{"id":"t1","idempotency_key":"k","project":"repo","brief":"do it","data_class":"working","model":"m"}"#,
    )
    .unwrap();
    // A lane that would leave a mark if it were ever started.
    let mark = p.join("started");
    std::fs::write(
        p.join("lanes.json"),
        format!(
            r#"[{{"id":"text","binary":"touch","args":["{}"]}}]"#,
            mark.display().to_string().replace('\\', "/")
        ),
    )
    .unwrap();
    let path = |name: &str| p.join(name).to_str().unwrap().to_string();
    // `--backend wsl` with no base image offers nothing: no backend probes OK.
    let out = mm()
        .args(["run", "--task", &path("task.json"), "--repo", &path("repo")])
        .args(["--work-root", &path("work"), "--result-dir", &path("out")])
        .args(["--lane-config", &path("lanes.json"), "--provider", "local"])
        .args(["--broker-addr", "127.0.0.1:1", "--backend", "wsl"])
        .env("MM_RUN_TOKEN", "mmr_0123456789abcdef0123")
        .env_remove("MM_WSL_BASE")
        .env_remove("MM_WSL_ROOT")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(20), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["class"], "sandbox_unavailable");
    assert!(!mark.exists());
    assert_eq!(std::fs::read_dir(p.join("work")).unwrap().count(), 0);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("mmr_0123"));

    let doctor = mm()
        .args(["doctor", "--backend", "wsl", "--lane-config", &path("lanes.json")])
        .env_remove("MM_WSL_BASE")
        .env_remove("MM_WSL_ROOT")
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(20));
    let v: serde_json::Value = serde_json::from_slice(&doctor.stdout).unwrap();
    assert_eq!(v["ready"], false);
    assert_eq!(v["lanes"][0]["id"], "text");
    assert_eq!(v["lanes"][0]["judged"], true);
}
