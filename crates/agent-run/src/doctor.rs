//! Is this machine ready to run an attempt: which sandbox backends prove themselves, and which lane programs are
//! there. It starts no lane and sends nothing; a live canary is a separate, explicit step.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::lane::LaneConfig;
use crate::select::Selector;

#[derive(Debug, Serialize)]
pub struct SandboxStatus {
    pub backend: String,
    pub carries_model_route: bool,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Serialize)]
pub struct LaneStatus {
    pub id: String,
    pub enabled: bool,
    pub binary: String,
    /// Where the program was found on this machine, if it was. It is not run.
    pub found: Option<String>,
    /// Whether the shared judge knows the lane.
    pub judged: bool,
}

#[derive(Debug, Serialize)]
pub struct DoctorReport {
    /// A sandbox passed its probes that can carry a model route: an attempt can start.
    pub ready: bool,
    pub sandboxes: Vec<SandboxStatus>,
    pub lanes: Vec<LaneStatus>,
}

/// Looks `name` up like a shell would, without running it. A name with a separator is taken as it is.
pub fn find_program(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let direct = Path::new(name);
    if direct.components().count() > 1 {
        return direct.is_file().then(|| direct.to_path_buf());
    }
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(path_var?).find_map(|dir| {
        exts.iter()
            .map(|e| dir.join(format!("{name}{e}")))
            .find(|p| p.is_file())
    })
}

pub async fn doctor(sandboxes: &Selector, lanes: &[LaneConfig]) -> DoctorReport {
    let mut statuses = Vec::new();
    for c in sandboxes.candidates() {
        let report = c.sandbox.probe().await;
        statuses.push(SandboxStatus {
            backend: c.sandbox.backend().to_string(),
            carries_model_route: c.network,
            passed: report.passed(),
            detail: report.detail,
        });
    }
    let path = std::env::var_os("PATH");
    let lanes = lanes
        .iter()
        .map(|l| LaneStatus {
            id: l.id.clone(),
            enabled: l.enabled,
            binary: l.binary.clone(),
            found: find_program(&l.binary, path.as_deref()).map(|p| p.display().to_string()),
            judged: mm_agent_core::judge::LANES.contains(&l.id.as_str()),
        })
        .collect();
    DoctorReport {
        ready: statuses.iter().any(|s| s.passed && s.carries_model_route),
        sandboxes: statuses,
        lanes,
    }
}
