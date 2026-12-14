//! The three seams of an attempt: the sandbox that confines it, the lane that does the work, and the admission that
//! lets it call a model.

// async-trait marks the methods it rewrites `#[must_use]`, on return types that already are.
#![allow(clippy::double_must_use)]

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;

use crate::class::RunClass;
use crate::record::Usage;
use crate::task::{DataClass, Effort};

/// The only way out of a sandbox (design 4.5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Network {
    #[default]
    None,
    /// A loopback relay to the broker at this address.
    Broker { addr: String },
    /// A loopback CONNECT proxy to these hosts, for a lane with its own sign-in.
    Proxy { hosts: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub memory_bytes: u64,
    pub max_processes: u32,
    pub cpu_percent: u32,
    pub wall_secs: u64,
}

/// One program to run confined. Only the three folders are reachable, and `env` is the whole environment.
#[derive(Debug, Clone)]
pub struct SandboxSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// The copy of the repository at the base commit; also the working directory.
    pub workspace: PathBuf,
    pub scratch: PathBuf,
    pub output: PathBuf,
    pub stdin: Option<PathBuf>,
    pub network: Network,
    pub limits: Limits,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxExit {
    /// `None` when the program was killed rather than ending.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
}

/// What the probes of a backend proved. Anything not proved is `false`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProbeReport {
    pub read_outside_blocked: bool,
    pub write_outside_blocked: bool,
    pub connect_elsewhere_blocked: bool,
    pub detail: String,
}

impl ProbeReport {
    pub fn passed(&self) -> bool {
        self.read_outside_blocked && self.write_outside_blocked && self.connect_elsewhere_blocked
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SandboxError {
    /// The backend cannot confine here. There is no unconfined fallback.
    #[error("sandbox unavailable: {0}")]
    Unavailable(String),
    #[error("sandbox failed: {0}")]
    Failed(String),
}

#[async_trait]
pub trait Sandbox: Send + Sync {
    /// The backend's name, as settings and records show it.
    fn backend(&self) -> &str;
    async fn probe(&self) -> ProbeReport;
    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError>;
}

/// How a lane reaches its model.
#[derive(Clone, PartialEq, Eq)]
pub enum ModelRoute {
    /// Through the broker, with a run token.
    Broker { base_url: String, token: String },
    /// With the lane's own sign-in, kept in a folder only this lane's sandbox sees.
    OwnLogin { config_dir: PathBuf },
}

/// Never prints the run token.
impl fmt::Debug for ModelRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Broker { base_url, .. } => f
                .debug_struct("Broker")
                .field("base_url", base_url)
                .field("token", &"<hidden>")
                .finish(),
            Self::OwnLogin { config_dir } => f.debug_struct("OwnLogin").field("config_dir", config_dir).finish(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaneRequest {
    /// The brief goes by file or stdin, never as an argument.
    pub brief: PathBuf,
    pub model: Option<String>,
    pub effort: Effort,
    pub route: ModelRoute,
}

#[derive(Clone, Default)]
pub struct LaunchPlan {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub stdin: Option<PathBuf>,
}

/// Never prints environment values, which carry the run token.
impl fmt::Debug for LaunchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LaunchPlan")
            .field("argv", &self.argv)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .field("stdin", &self.stdin)
            .finish()
    }
}

/// How a lane's run ended, judged from the harness's structured end event, never from model prose.
#[derive(Debug, Clone, PartialEq)]
pub struct Judgement {
    pub class: RunClass,
    pub report: String,
    pub usage: Usage,
    pub denied_tool_calls: u32,
    pub warnings: Vec<String>,
    /// From a provider's `Retry-After` or quota reset time.
    pub retry_after_secs: Option<u64>,
}

/// A harness plus a provider route (design 4.4).
pub trait Lane: Send + Sync {
    fn id(&self) -> &str;
    fn launch(&self, request: &LaneRequest) -> anyhow::Result<LaunchPlan>;
    fn judge(&self, exit: &SandboxExit) -> Judgement;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmitRequest {
    pub task_id: String,
    pub project: String,
    pub provider: String,
    pub model: String,
    pub data_class: DataClass,
    pub estimated_tokens: u64,
}

/// An admitted call; give it back to `Admission::release` when it ends.
#[derive(Debug, PartialEq, Eq)]
pub struct Permit {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {reason}", class.as_str())]
pub struct Denial {
    /// `PolicyDenied` or `Quota`.
    pub class: RunClass,
    pub reason: String,
    pub retry_after_secs: Option<u64>,
}

/// Policy and limits, asked before every call to a provider, fallbacks included.
#[async_trait]
pub trait Admission: Send + Sync {
    async fn admit(&self, request: &AdmitRequest) -> Result<Permit, Denial>;
    async fn release(&self, permit: Permit, usage: &Usage);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_passes_only_when_everything_is_proved() {
        let all = ProbeReport {
            read_outside_blocked: true,
            write_outside_blocked: true,
            connect_elsewhere_blocked: true,
            detail: String::new(),
        };
        assert!(all.passed());
        assert!(!ProbeReport::default().passed());
        assert!(!ProbeReport {
            connect_elsewhere_blocked: false,
            ..all
        }
        .passed());
    }

    #[test]
    fn debug_output_hides_the_run_token() {
        let route = ModelRoute::Broker {
            base_url: "http://127.0.0.1:1".into(),
            token: "canary-secret".into(),
        };
        let plan = LaunchPlan {
            env: [("API_KEY".into(), "canary-secret".into())].into(),
            ..LaunchPlan::default()
        };
        let shown = format!("{route:?} {plan:?}");
        assert!(shown.contains("API_KEY") && !shown.contains("canary-secret"));
    }

    /// The seams are used as trait objects.
    #[test]
    fn the_traits_are_object_safe() {
        fn takes(_: Option<&dyn Sandbox>, _: Option<&dyn Lane>, _: Option<&dyn Admission>) {}
        takes(None, None, None);
    }

    #[test]
    fn a_denial_says_its_class() {
        let denial = Denial {
            class: RunClass::Quota,
            reason: "daily tokens".into(),
            retry_after_secs: Some(60),
        };
        assert_eq!(denial.to_string(), "quota: daily tokens");
    }
}
