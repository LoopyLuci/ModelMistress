//! What came over from AgentSentinel (the owner's observability and control plane for agents, MIT): the command-safety
//! rules, an activity log, restorable overwrite, and a bridge that pushes ModelMistress traces to an AgentSentinel
//! daemon. The daemon itself, its agent bus and work board stay AgentSentinel's. See
//! `docs/agent-sentinel-and-roundtable.md` for the mapping, feature by feature. The telemetry store
//! (`docs/sentinel/agent-telemetry.md`) records what agents do inside this process. It does not replace the daemon.
//!
//! Files live under `<home>/sentinel/`: `activity.db`, `telemetry/events.sqlite`, `quarantine/`, `bridge.json` (the
//! daemon's address and token: a secret), `bridge-state.json`.

pub mod activity;
pub mod bridge;
pub mod guard;
pub mod ops;
pub mod quarantine;
pub mod telemetry;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use crate::misty::Misty;

/// The folder this module keeps its files in.
pub fn dir(home: &Path) -> PathBuf {
    home.join("sentinel")
}

/// Let go of what is held open for a home folder (tests, before they remove it).
pub fn forget(home: &Path) {
    activity::forget(home);
    telemetry::forget(home);
}

/// Start recording Misty's run events (tool calls, approvals and their answers) in the activity log. Safe to call
/// again: the first call wins.
pub fn attach(home: &Path, misty: &Arc<Misty>) {
    let home = home.to_path_buf();
    misty.runs.set_tap(Arc::new(move |run: &str, ev: &Value| {
        activity::from_run_event(&home, run, ev);
    }));
}
