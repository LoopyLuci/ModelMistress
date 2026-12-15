//! The forge behind a trait. It can open a pull request and nothing else: there is no merge, close, tag, release or
//! deploy call, so nothing in this crate can auto-merge.

use async_trait::async_trait;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestSpec {
    /// The pushed branch.
    pub head: String,
    /// The branch it targets.
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ForgeError(pub String);

#[async_trait]
#[allow(clippy::double_must_use)]
pub trait Forge: Send + Sync {
    fn name(&self) -> &str;
    async fn open_pull_request(&self, spec: &PullRequestSpec) -> Result<PullRequest, ForgeError>;
}
