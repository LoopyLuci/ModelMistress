//! mm-agent sandbox: which confinement backends this machine has, and whether they prove themselves.

use std::path::PathBuf;

use clap::{Args, Subcommand};
use mm_agent_run::{Candidate, Selector};
use mm_agent_sandbox::{AppContainerSandbox, LinuxSandbox, WslSandbox};

/// The backends to offer, shared by `run`, `doctor` and `sandbox probe`.
#[derive(Args, Clone, Default)]
pub struct Backends {
    /// Offer only these backends (linux, wsl, appcontainer). Repeatable; default: every one this machine can have.
    #[arg(long = "backend")]
    pub backends: Vec<String>,
    /// The WSL base image (a rootfs tar made by the sandbox crate).
    #[arg(long, env = "MM_WSL_BASE")]
    pub wsl_base: Option<PathBuf>,
    /// The folder the throw-away WSL distros live in.
    #[arg(long, env = "MM_WSL_ROOT")]
    pub wsl_root: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run every backend's probes and print what each proved. Starts no agent.
    Probe {
        #[command(flatten)]
        backends: Backends,
    },
}

pub const NAMES: &[&str] = &["linux", "wsl", "appcontainer"];

/// The selector for the chosen backends. A backend that cannot exist here is left out, never faked.
pub fn selector(b: &Backends) -> anyhow::Result<Selector> {
    for name in &b.backends {
        anyhow::ensure!(
            NAMES.contains(&name.as_str()),
            "backend must be one of {}",
            NAMES.join(", ")
        );
    }
    let wanted = |name: &str| b.backends.is_empty() || b.backends.iter().any(|n| n == name);
    let mut out = Vec::new();
    if wanted("wsl") {
        if let (Some(base), Some(root)) = (&b.wsl_base, &b.wsl_root) {
            out.push(Candidate {
                sandbox: Box::new(WslSandbox::new(base, root)),
                network: true,
            });
        }
    }
    if wanted("linux") && cfg!(target_os = "linux") {
        // The helper is this program: `main` calls `init_if_requested` first.
        out.push(Candidate {
            sandbox: Box::new(LinuxSandbox::new(std::env::current_exe()?)),
            network: false,
        });
    }
    if wanted("appcontainer") && cfg!(windows) {
        out.push(Candidate {
            sandbox: Box::new(AppContainerSandbox::new()),
            network: false,
        });
    }
    Ok(Selector::new(out))
}

pub fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread().enable_all().build()?)
}

pub fn dispatch(command: Command) -> anyhow::Result<i32> {
    match command {
        Command::Probe { backends } => {
            let selector = selector(&backends)?;
            let rt = runtime()?;
            let mut all = true;
            let mut out = Vec::new();
            for c in selector.candidates() {
                let report = rt.block_on(c.sandbox.probe());
                all &= report.passed();
                out.push(serde_json::json!({
                    "backend": c.sandbox.backend(),
                    "carries_model_route": c.network,
                    "passed": report.passed(),
                    "read_outside_blocked": report.read_outside_blocked,
                    "write_outside_blocked": report.write_outside_blocked,
                    "connect_elsewhere_blocked": report.connect_elsewhere_blocked,
                    "detail": report.detail,
                }));
            }
            println!("{}", serde_json::to_string_pretty(&out)?);
            // With none offered, nothing is proved.
            Ok(if all && !out.is_empty() { 0 } else { 20 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_backend_is_refused_and_a_missing_wsl_setup_offers_no_wsl() {
        let bad = Backends {
            backends: vec!["docker".into()],
            ..Backends::default()
        };
        assert!(selector(&bad).is_err());
        let only_wsl = Backends {
            backends: vec!["wsl".into()],
            ..Backends::default()
        };
        assert!(selector(&only_wsl).unwrap().candidates().is_empty());
    }
}
