//! Host side only: from a git bundle to a draft pull request (design 4.7).
//!
//! The bundle is hostile input. It is fetched into a bare mirror with no hooks and no checkout, checked (ancestry,
//! path hygiene, symlinks and submodules, scope, size, credentials, flagged paths), applied as one commit to a clean
//! clone, and only `agent/<task-id>` is pushed, never forced. The [`Forge`] trait opens a pull request and has no
//! merge, tag, release or deploy call.

mod checks;
mod forge;
mod git;
mod github;
mod publish;
mod settings;

pub use checks::{flag_reason, in_scope, path_problem, secret_hits};
pub use forge::{Forge, ForgeError, PullRequest, PullRequestSpec};
pub use github::GitHubForge;
pub use publish::{publish, Finding, FlaggedPath, PublishError, PublishRequest, Published};
pub use settings::PublishSettings;
