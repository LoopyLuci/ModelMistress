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
