//! mm-agent doctor: whether an attempt can start here. It starts no agent and sends nothing.

use std::path::PathBuf;

use clap::Args;
use mm_agent_run::LaneConfig;

use crate::sandbox::{self, Backends};

#[derive(Args)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub backends: Backends,
    /// Lane settings: a JSON list of lanes (id, binary, args, ...).
    #[arg(long)]
    pub lane_config: Option<PathBuf>,
}

pub fn read_lanes(path: Option<&PathBuf>) -> anyhow::Result<Vec<LaneConfig>> {
    match path {
        None => Ok(Vec::new()),
        Some(p) => {
            let text = std::fs::read_to_string(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
            serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("lane settings: {e}"))
        }
    }
}

/// Exit 0 when an attempt could start, 20 (`sandbox_unavailable`) when no sandbox proves itself.
pub fn run(args: &DoctorArgs) -> anyhow::Result<i32> {
    let selector = sandbox::selector(&args.backends)?;
    let lanes = read_lanes(args.lane_config.as_ref())?;
    let report = sandbox::runtime()?.block_on(mm_agent_run::doctor::doctor(&selector, &lanes));
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(if report.ready { 0 } else { 20 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lane_settings_are_read_strictly() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join("lanes.json");
        std::fs::write(&ok, r#"[{"id":"claude","binary":"claude"}]"#).unwrap();
        assert_eq!(read_lanes(Some(&ok)).unwrap()[0].id, "claude");
        let bad = dir.path().join("bad.json");
        std::fs::write(&bad, r#"[{"id":"claude","binary":"claude","oops":1}]"#).unwrap();
        assert!(read_lanes(Some(&bad)).is_err());
        assert!(read_lanes(Some(&dir.path().join("none.json"))).is_err());
        assert!(read_lanes(None).unwrap().is_empty());
    }
}
