//! What an attempt may do, each switch with a name `--on` and `--off` take (design 4.9).

use serde::{Deserialize, Serialize};

/// How much an attempt may change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Writes inside the task's scope, verified, returned as a bundle.
    Work,
    /// Reads only: any change to the workspace ends the attempt as `policy_denied`. Effort is at least `high`.
    Audit,
    /// Like work, but with every provider-hosted tool off and nothing bundled: the result is the report alone.
    Safe,
}

impl Mode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "work" => Some(Self::Work),
            "audit" => Some(Self::Audit),
            "safe" => Some(Self::Safe),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RunSettings {
    /// Refuse a change outside the task's scope (and any change in audit mode).
    pub scope_check: bool,
    /// Run the task's verify commands in the sandbox after the agent ends.
    pub verify: bool,
    /// Make a git bundle of the change inside the sandbox (work mode).
    pub bundle: bool,
    /// Mark the workspace's files read-only before an audit.
    pub audit_readonly_files: bool,
    /// Keep the result of a passing sandbox probe for a while instead of probing before every attempt.
    pub probe_cache: bool,
    pub probe_cache_secs: u64,
    pub memory_mib: u64,
    pub max_processes: u32,
    pub cpu_percent: u32,
    pub verify_timeout_secs: u64,
    pub max_report_bytes: usize,
    pub max_log_bytes: usize,
    /// What a verify command line is handed to, inside the sandbox.
    pub shell: Vec<String>,
    /// Folder or file names left out of the workspace copy.
    pub exclude: Vec<String>,
}

impl Default for RunSettings {
    fn default() -> Self {
        Self {
            scope_check: true,
            verify: true,
            bundle: true,
            audit_readonly_files: true,
            probe_cache: true,
            probe_cache_secs: 600,
            memory_mib: 4096,
            max_processes: 256,
            cpu_percent: 100,
            verify_timeout_secs: 900,
            max_report_bytes: 256 * 1024,
            max_log_bytes: 64 * 1024,
            shell: vec!["/bin/sh".into(), "-c".into()],
            exclude: Vec::new(),
        }
    }
}

impl RunSettings {
    /// The names of the switches.
    pub const SWITCHES: &'static [&'static str] =
        &["scope-check", "verify", "bundle", "audit-readonly-files", "probe-cache"];

    pub fn set(&mut self, name: &str, on: bool) -> anyhow::Result<()> {
        match name {
            "scope-check" => self.scope_check = on,
            "verify" => self.verify = on,
            "bundle" => self.bundle = on,
            "audit-readonly-files" => self.audit_readonly_files = on,
            "probe-cache" => self.probe_cache = on,
            _ => anyhow::bail!("no setting {name:?}; the switches are {}", Self::SWITCHES.join(", ")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_switch_can_be_turned_off_and_on_and_unknown_ones_are_refused() {
        let mut s = RunSettings::default();
        for name in RunSettings::SWITCHES {
            s.set(name, false).unwrap();
        }
        assert!(!s.scope_check && !s.verify && !s.bundle && !s.audit_readonly_files && !s.probe_cache);
        for name in RunSettings::SWITCHES {
            s.set(name, true).unwrap();
        }
        assert_eq!(s, RunSettings::default());
        assert!(s.set("everything", true).is_err());
        assert!(serde_json::from_str::<RunSettings>(r#"{"scope_chek":false}"#).is_err());
    }

    #[test]
    fn modes_parse() {
        assert_eq!(Mode::parse("audit"), Some(Mode::Audit));
        assert_eq!(Mode::parse("yolo"), None);
    }
}
