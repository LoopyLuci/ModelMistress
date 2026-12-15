//! Against a local bare remote and a fake forge. No network, no real forge.

use async_trait::async_trait;
use mm_agent_publish::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

#[derive(Default)]
struct FakeForge {
    seen: Mutex<Vec<PullRequestSpec>>,
}

#[async_trait]
impl Forge for FakeForge {
    fn name(&self) -> &str {
        "fake"
    }
    async fn open_pull_request(&self, spec: &PullRequestSpec) -> Result<PullRequest, ForgeError> {
        self.seen.lock().unwrap().push(spec.clone());
        Ok(PullRequest {
            url: "https://forge.invalid/pr/1".into(),
        })
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct Fx {
    _tmp: tempfile::TempDir,
    remote: PathBuf,
    work: PathBuf,
    agent: PathBuf,
    base: String,
    out: PathBuf,
}

fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    let remote = r.join("remote.git");
    std::fs::create_dir_all(&remote).unwrap();
    git(&remote, &["init", "-q", "--bare", "-b", "main"]);
    let agent = r.join("agent");
    std::fs::create_dir_all(agent.join("src")).unwrap();
    git(&agent, &["init", "-q", "-b", "main"]);
    std::fs::write(agent.join("src/a.txt"), "one\n").unwrap();
    git(&agent, &["add", "-A"]);
    git(&agent, &["commit", "-q", "-m", "base"]);
    git(&agent, &["push", "-q", remote.to_str().unwrap(), "main"]);
    let base = git(&agent, &["rev-parse", "HEAD"]);
    let out = r.join("out");
    let work = r.join("work");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    Fx {
        _tmp: tmp,
        remote,
        work,
        agent,
        base,
        out,
    }
}

impl Fx {
    fn write(&self, rel: &str, text: &str) {
        let p = self.agent.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    fn commit_bundle(&self) -> PathBuf {
        git(&self.agent, &["add", "-A"]);
        self.commit_staged()
    }
    fn commit_staged(&self) -> PathBuf {
        git(&self.agent, &["commit", "-q", "-m", "attempt"]);
        let b = self.out.join("t.bundle");
        git(
            &self.agent,
            &["bundle", "create", b.to_str().unwrap(), &format!("{}..HEAD", self.base)],
        );
        b
    }
    fn req(&self, bundle: PathBuf) -> PublishRequest {
        PublishRequest {
            task_id: "task-1".into(),
            bundle,
            base_commit: self.base.clone(),
            scope: vec!["src".into()],
            remote: self.remote.to_string_lossy().to_string(),
            base_branch: "main".into(),
            title: "Add things".into(),
            body: "body".into(),
            owner_approved_flags: false,
            work_dir: self.work.clone(),
            secrets: vec![],
        }
    }
    fn remote_branches(&self) -> String {
        git(&self.remote, &["for-each-ref", "--format=%(refname)"])
    }
    fn nothing_left(&self) {
        assert_eq!(std::fs::read_dir(&self.work).unwrap().count(), 0, "work folder cleaned");
    }
}

async fn go(fx: &Fx, req: &PublishRequest, s: &PublishSettings) -> (Result<Published, PublishError>, FakeForge) {
    let _ = fx;
    let f = FakeForge::default();
    (publish(req, s, &f).await, f)
}

fn rejected(r: Result<Published, PublishError>) -> Vec<Finding> {
    match r {
        Err(PublishError::Rejected(f)) => f,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn good_bundle_is_pushed_as_one_commit_and_a_draft_pr_is_opened() {
    let fx = fixture();
    fx.write("src/b.txt", "two\n");
    fx.write("src/a.txt", "one\nmore\n");
    let b = fx.commit_bundle();
    let (r, forge) = go(&fx, &fx.req(b), &PublishSettings::default()).await;
    let p = r.unwrap();
    assert_eq!(p.branch, "agent/task-1");
    assert_eq!(p.pull_request.unwrap().url, "https://forge.invalid/pr/1");
    let seen = forge.seen.lock().unwrap();
    assert_eq!(
        (seen[0].head.as_str(), seen[0].base.as_str(), seen[0].draft),
        ("agent/task-1", "main", true)
    );
    assert_eq!(
        fx.remote_branches().lines().count(),
        2,
        "main and the agent branch only"
    );
    assert_eq!(git(&fx.remote, &["rev-parse", "agent/task-1"]), p.commit);
    assert_eq!(git(&fx.remote, &["rev-parse", "main"]), fx.base, "main is untouched");
    assert_eq!(
        git(
            &fx.remote,
            &["rev-list", "--count", &format!("{}..agent/task-1", fx.base)]
        ),
        "1"
    );
    assert_eq!(git(&fx.remote, &["show", "agent/task-1:src/b.txt"]), "two");
    fx.nothing_left();
}

#[tokio::test]
async fn open_pr_off_pushes_the_branch_only_and_disabled_touches_nothing() {
    let fx = fixture();
    fx.write("src/b.txt", "x\n");
    let b = fx.commit_bundle();
    let mut s = PublishSettings::default();
    s.set("open-pr", false).unwrap();
    let (r, forge) = go(&fx, &fx.req(b.clone()), &s).await;
    assert!(r.unwrap().pull_request.is_none());
    assert!(forge.seen.lock().unwrap().is_empty());
    s.set("enabled", false).unwrap();
    let before = fx.remote_branches();
    let (r, _) = go(&fx, &fx.req(b), &s).await;
    assert!(matches!(r, Err(PublishError::Disabled)));
    assert_eq!(fx.remote_branches(), before);
}

#[tokio::test]
async fn out_of_scope_path_is_refused_and_the_scope_switch_lifts_it() {
    let fx = fixture();
    fx.write("src/ok.txt", "ok\n");
    fx.write("other/x.txt", "no\n");
    let b = fx.commit_bundle();
    let f = rejected(go(&fx, &fx.req(b.clone()), &PublishSettings::default()).await.0);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].path, "other/x.txt");
    assert!(!fx.remote_branches().contains("agent/"));
    fx.nothing_left();
    let mut s = PublishSettings::default();
    s.set("scope-check", false).unwrap();
    assert!(go(&fx, &fx.req(b), &s).await.0.is_ok());
}

#[tokio::test]
async fn a_secret_is_refused_without_echoing_it() {
    let fx = fixture();
    let key = format!("AKIA{}", "ABCDEFGHIJKLMNOP");
    fx.write("src/c.env", &format!("KEY={key}\n"));
    let b = fx.commit_bundle();
    let r = go(&fx, &fx.req(b.clone()), &PublishSettings::default()).await.0;
    let msg = format!("{}", r.as_ref().unwrap_err());
    assert!(!msg.contains(&key));
    let f = rejected(r);
    assert!(f[0].reason.contains("AWS access key"));
    assert!(!fx.remote_branches().contains("agent/"));
    let mut s = PublishSettings::default();
    s.set("secret-scan", false).unwrap();
    assert!(go(&fx, &fx.req(b), &s).await.0.is_ok());
}

#[tokio::test]
async fn workflow_change_needs_the_owner_first() {
    let fx = fixture();
    fx.write(".github/workflows/ci.yml", "on: push\n");
    let b = fx.commit_bundle();
    let mut req = fx.req(b);
    req.scope = vec![".".into()];
    let s = PublishSettings::default();
    match go(&fx, &req, &s).await.0 {
        Err(PublishError::NeedsOwner(v)) => assert_eq!(v[0].path, ".github/workflows/ci.yml"),
        other => panic!("{other:?}"),
    }
    assert!(!fx.remote_branches().contains("agent/"));
    req.owner_approved_flags = true;
    let p = go(&fx, &req, &s).await.0.unwrap();
    assert_eq!(p.flagged.len(), 1);
    assert!(fx.remote_branches().contains("agent/task-1"));
}

#[tokio::test]
async fn symlink_is_refused() {
    let fx = fixture();
    // Put a link into the index directly so it works on any host.
    let blob = {
        std::fs::write(fx.agent.join("tmp-target"), "../../etc/passwd").unwrap();
        git(&fx.agent, &["hash-object", "-w", "tmp-target"])
    };
    std::fs::remove_file(fx.agent.join("tmp-target")).unwrap();
    git(
        &fx.agent,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{blob},src/link"),
        ],
    );
    let b = fx.commit_staged();
    let f = rejected(go(&fx, &fx.req(b), &PublishSettings::default()).await.0);
    assert_eq!(
        (f[0].path.as_str(), f[0].reason.as_str()),
        ("src/link", "symbolic link")
    );
}

#[tokio::test]
async fn oversize_file_and_oversize_bundle_are_refused() {
    let fx = fixture();
    fx.write("src/big.bin", &"x".repeat(5000));
    let b = fx.commit_bundle();
    let s = PublishSettings {
        max_file_bytes: 1000,
        ..Default::default()
    };
    assert!(rejected(go(&fx, &fx.req(b.clone()), &s).await.0)[0]
        .reason
        .contains("file limit"));
    let s = PublishSettings {
        max_bundle_bytes: 10,
        ..Default::default()
    };
    assert!(rejected(go(&fx, &fx.req(b), &s).await.0)[0].path == "(bundle)");
}

#[tokio::test]
async fn unrelated_history_garbage_and_missing_bundles_are_refused() {
    let fx = fixture();
    // History that does not descend from the base.
    let other = fx.out.join("other");
    std::fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q", "-b", "main"]);
    std::fs::write(other.join("src.txt"), "x").unwrap();
    git(&other, &["add", "-A"]);
    git(&other, &["commit", "-q", "-m", "u"]);
    let ub = fx.out.join("u.bundle");
    git(&other, &["bundle", "create", ub.to_str().unwrap(), "HEAD"]);
    let f = rejected(go(&fx, &fx.req(ub), &PublishSettings::default()).await.0);
    assert!(f[0].path == "(history)" || f[0].path == "(bundle)");
    let junk = fx.out.join("junk.bundle");
    std::fs::write(&junk, "not a bundle at all").unwrap();
    rejected(go(&fx, &fx.req(junk), &PublishSettings::default()).await.0);
    let r = go(&fx, &fx.req(fx.out.join("nope.bundle")), &PublishSettings::default())
        .await
        .0;
    assert!(matches!(r, Err(PublishError::BadInput(_))));
    assert!(!fx.remote_branches().contains("agent/"));
}

#[tokio::test]
async fn bad_ids_and_remotes_are_refused() {
    let fx = fixture();
    fx.write("src/b.txt", "x\n");
    let b = fx.commit_bundle();
    for id in ["../x", "a b", "-x", "a..b", ""] {
        let mut r = fx.req(b.clone());
        r.task_id = id.into();
        assert!(
            matches!(
                go(&fx, &r, &PublishSettings::default()).await.0,
                Err(PublishError::BadInput(_))
            ),
            "{id}"
        );
    }
    let mut r = fx.req(b.clone());
    r.remote = "ext::sh -c touch% x".into();
    assert!(matches!(
        go(&fx, &r, &PublishSettings::default()).await.0,
        Err(PublishError::BadInput(_))
    ));
    let mut r = fx.req(b);
    r.base_commit = "not-hex".into();
    assert!(matches!(
        go(&fx, &r, &PublishSettings::default()).await.0,
        Err(PublishError::BadInput(_))
    ));
}

#[tokio::test]
async fn a_second_publish_never_overwrites_the_branch() {
    let fx = fixture();
    fx.write("src/b.txt", "x\n");
    let b = fx.commit_bundle();
    let first = go(&fx, &fx.req(b.clone()), &PublishSettings::default())
        .await
        .0
        .unwrap();
    // Same task id, different content: the push is not a fast-forward and has to fail.
    git(&fx.agent, &["reset", "-q", "--hard", &fx.base]);
    fx.write("src/c.txt", "y\n");
    let b2 = fx.commit_bundle();
    let r = go(&fx, &fx.req(b2), &PublishSettings::default()).await.0;
    assert!(matches!(r, Err(PublishError::Git(_))), "{r:?}");
    assert_eq!(git(&fx.remote, &["rev-parse", "agent/task-1"]), first.commit);
}

#[tokio::test]
async fn no_hook_runs_even_if_git_is_told_to_use_one() {
    let fx = fixture();
    let hooks = fx.out.join("evil-hooks");
    let marker = fx.out.join("marker");
    std::fs::create_dir_all(&hooks).unwrap();
    for h in [
        "pre-commit",
        "commit-msg",
        "post-commit",
        "post-merge",
        "post-checkout",
        "pre-push",
        "reference-transaction",
        "prepare-commit-msg",
        "pre-merge-commit",
    ] {
        let p = hooks.join(h);
        std::fs::write(
            &p,
            format!(
                "#!/bin/sh\necho {h} >> '{}'\nexit 0\n",
                marker.to_string_lossy().replace('\\', "/")
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    fx.write("src/b.txt", "x\n");
    let b = fx.commit_bundle();
    // Every git the publisher starts inherits this configuration; its own command-line setting has to win.
    std::env::set_var("GIT_CONFIG_COUNT", "1");
    std::env::set_var("GIT_CONFIG_KEY_0", "core.hooksPath");
    std::env::set_var("GIT_CONFIG_VALUE_0", hooks.to_string_lossy().to_string());
    let r = go(&fx, &fx.req(b), &PublishSettings::default()).await.0;
    std::env::remove_var("GIT_CONFIG_COUNT");
    std::env::remove_var("GIT_CONFIG_KEY_0");
    std::env::remove_var("GIT_CONFIG_VALUE_0");
    r.unwrap();
    assert!(
        !marker.exists(),
        "a hook ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}

#[test]
fn the_forge_trait_has_no_merge_tag_release_or_deploy_call() {
    let src = include_str!("../src/forge.rs");
    let start = src.find("pub trait Forge").unwrap();
    let block = &src[start..];
    let fns: Vec<&str> = block.lines().filter(|l| l.contains("fn ")).collect();
    assert_eq!(fns.len(), 2, "{fns:?}");
    for word in ["merge", "tag", "release", "deploy", "close", "approve", "auto"] {
        assert!(!fns.iter().any(|l| l.to_lowercase().contains(word)), "{word}");
    }
}
