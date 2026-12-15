//! GitHub through the `gh` CLI. The token goes to the child in its environment only, never in arguments or logs.

use crate::forge::{Forge, ForgeError, PullRequest, PullRequestSpec};
use async_trait::async_trait;
use std::path::PathBuf;

pub struct GitHubForge {
    /// `owner/name`.
    pub repo: String,
    token: Option<String>,
    pub program: String,
    /// A folder for the body file.
    pub scratch: PathBuf,
}

impl std::fmt::Debug for GitHubForge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubForge")
            .field("repo", &self.repo)
            .field("token", &self.token.is_some())
            .finish()
    }
}

impl GitHubForge {
    pub fn new(repo: impl Into<String>, token: Option<String>, scratch: PathBuf) -> Self {
        Self {
            repo: repo.into(),
            token,
            program: "gh".into(),
            scratch,
        }
    }

    /// The arguments of `gh pr create`; the body is read from `body_file`.
    pub fn create_args(&self, spec: &PullRequestSpec, body_file: &str) -> Vec<String> {
        let mut a: Vec<String> = [
            "pr", "create", "--repo", &self.repo, "--head", &spec.head, "--base", &spec.base,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        a.extend([
            "--title".into(),
            spec.title.clone(),
            "--body-file".into(),
            body_file.to_string(),
        ]);
        if spec.draft {
            a.push("--draft".into());
        }
        a
    }

    fn scrub(&self, text: &str) -> String {
        match &self.token {
            Some(t) if !t.is_empty() => text.replace(t.as_str(), "***"),
            _ => text.to_string(),
        }
    }
}

#[async_trait]
impl Forge for GitHubForge {
    fn name(&self) -> &str {
        "github"
    }

    async fn open_pull_request(&self, spec: &PullRequestSpec) -> Result<PullRequest, ForgeError> {
        std::fs::create_dir_all(&self.scratch).map_err(|e| ForgeError(e.to_string()))?;
        let body = self.scratch.join("pr-body.md");
        std::fs::write(&body, &spec.body).map_err(|e| ForgeError(e.to_string()))?;
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.args(self.create_args(spec, &body.to_string_lossy()))
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(std::process::Stdio::null());
        if let Some(t) = &self.token {
            cmd.env("GH_TOKEN", t);
        }
        let out = cmd
            .output()
            .await
            .map_err(|e| ForgeError(format!("gh did not start: {e}")))?;
        let _ = std::fs::remove_file(&body);
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(ForgeError(format!("gh failed: {}", self.scrub(err.trim()))));
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let url = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with("https://"))
            .unwrap_or("")
            .to_string();
        if url.is_empty() {
            return Err(ForgeError("gh printed no pull request address".into()));
        }
        Ok(PullRequest { url })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_hold_no_token_and_no_merge_verb() {
        let f = GitHubForge::new("o/r", Some("tok-123".into()), PathBuf::from("x"));
        let spec = PullRequestSpec {
            head: "agent/t1".into(),
            base: "main".into(),
            title: "t".into(),
            body: "b".into(),
            draft: true,
        };
        let a = f.create_args(&spec, "body.md");
        assert!(a.contains(&"--draft".to_string()));
        assert!(!a.iter().any(|s| s.contains("tok-123") || s.contains("merge")));
        assert!(!f
            .create_args(&PullRequestSpec { draft: false, ..spec }, "b")
            .contains(&"--draft".to_string()));
        assert!(!format!("{f:?}").contains("tok-123"));
        assert_eq!(f.scrub("x tok-123 y"), "x *** y");
    }
}
