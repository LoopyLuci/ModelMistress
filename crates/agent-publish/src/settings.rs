//! The publisher's settings: every switch can be turned on or off by name, limits are plain values.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct PublishSettings {
    /// Publishing at all. Off: `publish` refuses and touches nothing.
    pub enabled: bool,
    /// Every changed path has to be inside the task's scope.
    pub scope_check: bool,
    /// Added content is scanned for credentials.
    pub secret_scan: bool,
    /// CI, hook, agent-rule and pipeline-script changes need the owner's yes first.
    pub flag_check: bool,
    /// Open a pull request after the push. Off: the branch is pushed and nothing else happens.
    pub open_pr: bool,
    /// The pull request is a draft.
    pub draft: bool,
    pub max_bundle_bytes: u64,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_files: usize,
    pub max_commits: usize,
    /// Name and address on the commit that is pushed.
    pub author_name: String,
    pub author_email: String,
}

impl Default for PublishSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            scope_check: true,
            secret_scan: true,
            flag_check: true,
            open_pr: true,
            draft: true,
            max_bundle_bytes: 50 * 1024 * 1024,
            max_file_bytes: 5 * 1024 * 1024,
            max_total_bytes: 20 * 1024 * 1024,
            max_files: 2000,
            max_commits: 500,
            author_name: "mm-agent".into(),
            author_email: "mm-agent@localhost".into(),
        }
    }
}

impl PublishSettings {
    pub const SWITCHES: &'static [&'static str] = &[
        "enabled",
        "scope-check",
        "secret-scan",
        "flag-check",
        "open-pr",
        "draft",
    ];

    pub fn set(&mut self, name: &str, on: bool) -> anyhow::Result<()> {
        match name {
            "enabled" => self.enabled = on,
            "scope-check" => self.scope_check = on,
            "secret-scan" => self.secret_scan = on,
            "flag-check" => self.flag_check = on,
            "open-pr" => self.open_pr = on,
            "draft" => self.draft = on,
            _ => anyhow::bail!("no setting {name:?}; the switches are {}", Self::SWITCHES.join(", ")),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_switch_toggles_and_unknown_ones_are_refused() {
        let mut s = PublishSettings::default();
        for n in PublishSettings::SWITCHES {
            s.set(n, false).unwrap();
        }
        assert!(!s.enabled && !s.scope_check && !s.secret_scan && !s.flag_check && !s.open_pr && !s.draft);
        for n in PublishSettings::SWITCHES {
            s.set(n, true).unwrap();
        }
        assert_eq!(s, PublishSettings::default());
        assert!(s.set("merge", true).is_err());
    }
}
