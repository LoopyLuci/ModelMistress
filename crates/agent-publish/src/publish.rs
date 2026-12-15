use crate::checks::{flag_reason, in_scope, path_problem, secret_hits};
use crate::forge::{Forge, PullRequest, PullRequestSpec};
use crate::git::{scrub_secrets, scrub_url_credentials, Git};
use crate::settings::PublishSettings;
use std::path::{Path, PathBuf};

/// One reason a bundle was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub reason: String,
}

/// A changed path that needs the owner's yes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlaggedPath {
    pub path: String,
    pub reason: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("publishing is off")]
    Disabled,
    #[error("bad request: {0}")]
    BadInput(String),
    #[error("the bundle was refused: {}", .0.iter().map(|f| format!("{}: {}", f.path, f.reason)).collect::<Vec<_>>().join("; "))]
    Rejected(Vec<Finding>),
    #[error("the owner has to approve: {}", .0.iter().map(|f| format!("{} ({})", f.path, f.reason)).collect::<Vec<_>>().join("; "))]
    NeedsOwner(Vec<FlaggedPath>),
    #[error("{0}")]
    Git(String),
    #[error("forge: {0}")]
    Forge(String),
}

pub struct PublishRequest {
    pub task_id: String,
    pub bundle: PathBuf,
    /// The commit the attempt started from.
    pub base_commit: String,
    /// The task's scope entries.
    pub scope: Vec<String>,
    /// Where to push (a path or an address; may hold credentials, which are never logged).
    pub remote: String,
    /// The branch the pull request targets.
    pub base_branch: String,
    pub title: String,
    pub body: String,
    /// The owner said yes to the flagged paths.
    pub owner_approved_flags: bool,
    /// A folder the publisher may create its mirror and clone in; each call makes and removes its own sub-folder.
    pub work_dir: PathBuf,
    /// Strings to keep out of every message.
    pub secrets: Vec<String>,
}

#[derive(Debug)]
pub struct Published {
    pub branch: String,
    pub commit: String,
    pub files: Vec<String>,
    /// Flagged paths the owner approved.
    pub flagged: Vec<FlaggedPath>,
    pub pull_request: Option<PullRequest>,
}

struct Change {
    path: String,
    mode: String,
    sha: String,
    deleted: bool,
}

fn hex_ok(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn branch_name(task: &str) -> Result<String, PublishError> {
    if task.is_empty()
        || task.len() > 100
        || !task.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        || task.starts_with(['.', '-'])
        || task.contains("..")
        || task.ends_with(".lock")
    {
        return Err(PublishError::BadInput(
            "the task id is not usable in a branch name".into(),
        ));
    }
    Ok(format!("agent/{task}"))
}

/// Verify, apply, commit, push and open a pull request. Nothing is merged.
pub async fn publish(
    req: &PublishRequest,
    settings: &PublishSettings,
    forge: &dyn Forge,
) -> Result<Published, PublishError> {
    if !settings.enabled {
        return Err(PublishError::Disabled);
    }
    let branch = branch_name(&req.task_id)?;
    if !hex_ok(&req.base_commit) {
        return Err(PublishError::BadInput("the base commit is not a commit hash".into()));
    }
    if req.base_branch.is_empty()
        || req.base_branch.starts_with('-')
        || req.remote.is_empty()
        || req.remote.starts_with('-')
        || req.remote.starts_with("ext::")
    {
        return Err(PublishError::BadInput(
            "the remote or the base branch is not usable".into(),
        ));
    }
    let size = std::fs::metadata(&req.bundle)
        .map_err(|e| PublishError::BadInput(format!("bundle: {e}")))?
        .len();
    if size > settings.max_bundle_bytes {
        return Err(PublishError::Rejected(vec![Finding {
            path: "(bundle)".into(),
            reason: format!("{size} bytes is over the limit"),
        }]));
    }
    let root = req
        .work_dir
        .join(format!("{}-{}", branch.replace('/', "_"), uuid_like()));
    std::fs::create_dir_all(&root).map_err(|e| PublishError::Git(e.to_string()))?;
    let result = run(req, settings, forge, &branch, &root).await;
    let _ = std::fs::remove_dir_all(&root);
    result
}

fn uuid_like() -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:x}-{}", n, std::process::id())
}

async fn run(
    req: &PublishRequest,
    settings: &PublishSettings,
    forge: &dyn Forge,
    branch: &str,
    root: &Path,
) -> Result<Published, PublishError> {
    let no_hooks = root.join("no-hooks");
    let template = root.join("no-template");
    let mirror = root.join("mirror.git");
    let clone = root.join("clone");
    for d in [&no_hooks, &template] {
        std::fs::create_dir_all(d).map_err(|e| PublishError::Git(e.to_string()))?;
    }
    let host = Git {
        dir: root,
        no_hooks: &no_hooks,
        secrets: &req.secrets,
    };

    // 2. A bare mirror with no hooks and no checkout; the base comes from the remote, the change from the bundle.
    host.run(&[
        "init",
        "-q",
        "--bare",
        &format!("--template={}", template.display()),
        "mirror.git",
    ])?;
    let m = Git {
        dir: &mirror,
        no_hooks: &no_hooks,
        secrets: &req.secrets,
    };
    m.run(&[
        "fetch",
        "-q",
        "--no-tags",
        &req.remote,
        &format!("+refs/heads/{0}:refs/mm/base", req.base_branch),
    ])?;
    let base = format!("{}^{{commit}}", req.base_commit);
    if !m.ok(&["rev-parse", "--verify", "-q", &base]) {
        return Err(PublishError::BadInput("the base commit is not in the remote".into()));
    }
    let base = m.run(&["rev-parse", &base])?;
    let bundle = req.bundle.to_string_lossy().to_string();
    m.run(&["bundle", "verify", &bundle]).map_err(|e| {
        PublishError::Rejected(vec![Finding {
            path: "(bundle)".into(),
            reason: e.to_string(),
        }])
    })?;
    m.run(&["fetch", "-q", "--no-tags", &bundle, "HEAD:refs/mm/incoming"])
        .map_err(|e| {
            PublishError::Rejected(vec![Finding {
                path: "(bundle)".into(),
                reason: e.to_string(),
            }])
        })?;
    let incoming = m.run(&["rev-parse", "refs/mm/incoming^{commit}"])?;

    // 3. The checks.
    if !m.ok(&["merge-base", "--is-ancestor", &base, &incoming]) || base == incoming {
        return Err(PublishError::Rejected(vec![Finding {
            path: "(history)".into(),
            reason: "the commits do not descend from the base".into(),
        }]));
    }
    let count: usize = m
        .run(&["rev-list", "--count", &format!("{base}..{incoming}")])?
        .parse()
        .unwrap_or(usize::MAX);
    if count > settings.max_commits {
        return Err(PublishError::Rejected(vec![Finding {
            path: "(history)".into(),
            reason: format!("{count} commits is over the limit"),
        }]));
    }
    let raw = m.raw(&[
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--raw",
        "--no-abbrev",
        &base,
        &incoming,
    ])?;
    let changes = parse_raw(&raw)?;
    if changes.len() > settings.max_files {
        return Err(PublishError::Rejected(vec![Finding {
            path: "(bundle)".into(),
            reason: format!("{} files is over the limit", changes.len()),
        }]));
    }
    let mut findings = Vec::new();
    let mut flagged = Vec::new();
    let mut total = 0u64;
    for c in &changes {
        if let Some(why) = path_problem(&c.path) {
            findings.push(Finding {
                path: c.path.clone(),
                reason: why.into(),
            });
            continue;
        }
        if settings.scope_check && !in_scope(&c.path, &req.scope) {
            findings.push(Finding {
                path: c.path.clone(),
                reason: "outside the task's scope".into(),
            });
        }
        if let Some(reason) = flag_reason(&c.path) {
            flagged.push(FlaggedPath {
                path: c.path.clone(),
                reason,
            });
        }
        if c.deleted {
            continue;
        }
        match c.mode.as_str() {
            "120000" => {
                findings.push(Finding {
                    path: c.path.clone(),
                    reason: "symbolic link".into(),
                });
                continue;
            }
            "160000" => {
                findings.push(Finding {
                    path: c.path.clone(),
                    reason: "submodule".into(),
                });
                continue;
            }
            "100644" | "100755" => {}
            other => {
                findings.push(Finding {
                    path: c.path.clone(),
                    reason: format!("unusual file mode {other}"),
                });
                continue;
            }
        }
        let bytes: u64 = m.run(&["cat-file", "-s", &c.sha])?.parse().unwrap_or(u64::MAX);
        total = total.saturating_add(bytes);
        if bytes > settings.max_file_bytes {
            findings.push(Finding {
                path: c.path.clone(),
                reason: format!("{bytes} bytes is over the file limit"),
            });
            continue;
        }
        if settings.secret_scan {
            let blob = m.raw(&["cat-file", "blob", &c.sha])?;
            for rule in secret_hits(&String::from_utf8_lossy(&blob)) {
                findings.push(Finding {
                    path: c.path.clone(),
                    reason: format!("looks like a credential ({rule})"),
                });
            }
        }
    }
    if total > settings.max_total_bytes {
        findings.push(Finding {
            path: "(bundle)".into(),
            reason: format!("{total} bytes in all is over the limit"),
        });
    }
    if !findings.is_empty() {
        return Err(PublishError::Rejected(findings));
    }
    if settings.flag_check && !flagged.is_empty() && !req.owner_approved_flags {
        return Err(PublishError::NeedsOwner(flagged));
    }
    if !settings.flag_check {
        flagged.clear();
    }

    // Apply to a clean clone as one commit: only the final tree is ever pushed, not the agent's history.
    host.run(&[
        "clone",
        "-q",
        "--no-checkout",
        "--no-hardlinks",
        &format!("--template={}", template.display()),
        "mirror.git",
        "clone",
    ])?;
    let c = Git {
        dir: &clone,
        no_hooks: &no_hooks,
        secrets: &req.secrets,
    };
    c.run(&[
        "fetch",
        "-q",
        "--no-tags",
        "origin",
        "refs/mm/base:refs/mm/base",
        "refs/mm/incoming:refs/mm/incoming",
    ])?;
    c.run(&["checkout", "-q", "--detach", &base])?;
    c.run(&["merge", "-q", "--squash", "--no-verify", &incoming])?;
    let message = format!("{}\n\nTask: {}\n", req.title.trim(), req.task_id);
    let name = format!("user.name={}", settings.author_name);
    let mail = format!("user.email={}", settings.author_email);
    c.run(&[
        "-c",
        &name,
        "-c",
        &mail,
        "commit",
        "-q",
        "--no-verify",
        "--allow-empty-message",
        "-m",
        &message,
    ])?;
    let commit = c.run(&["rev-parse", "HEAD"])?;
    if c.run(&["rev-parse", "HEAD^{tree}"])? != m.run(&["rev-parse", &format!("{incoming}^{{tree}}")])? {
        return Err(PublishError::Git("the applied tree differs from the bundle's".into()));
    }

    // 4. Push the one branch, never forced.
    let refspec = format!("{commit}:refs/heads/{branch}");
    c.run(&["push", "-q", "--no-follow-tags", &req.remote, &refspec])
        .map_err(|e| PublishError::Git(scrub_url_credentials(&scrub_secrets(&e.to_string(), &req.secrets))))?;

    let pull_request = if settings.open_pr {
        let spec = PullRequestSpec {
            head: branch.to_string(),
            base: req.base_branch.clone(),
            title: req.title.clone(),
            body: req.body.clone(),
            draft: settings.draft,
        };
        let pr = forge
            .open_pull_request(&spec)
            .await
            .map_err(|e| PublishError::Forge(scrub_secrets(&e.0, &req.secrets)))?;
        Some(pr)
    } else {
        None
    };
    Ok(Published {
        branch: branch.to_string(),
        commit,
        files: changes.into_iter().map(|c| c.path).collect(),
        flagged,
        pull_request,
    })
}

/// `:<old mode> <new mode> <old sha> <new sha> <status>\0<path>\0` records.
fn parse_raw(raw: &[u8]) -> Result<Vec<Change>, PublishError> {
    let text = String::from_utf8_lossy(raw);
    let mut parts = text.split('\0').filter(|p| !p.is_empty());
    let mut out = Vec::new();
    while let Some(meta) = parts.next() {
        let path = parts
            .next()
            .ok_or_else(|| PublishError::Git("unreadable diff".into()))?;
        let f: Vec<&str> = meta.trim_start_matches(':').split(' ').collect();
        if f.len() < 5 {
            return Err(PublishError::Git("unreadable diff".into()));
        }
        let status = f[4];
        out.push(Change {
            path: path.to_string(),
            mode: f[1].to_string(),
            sha: f[3].to_string(),
            deleted: status.starts_with('D'),
        });
    }
    Ok(out)
}
