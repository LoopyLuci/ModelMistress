//! The lane catalog (design 4.4): every lane with its recorded facts, and the subscription plans. The one copy that
//! tables, docs and the installer are generated from.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

const BUILTIN: &str = include_str!("../assets/catalog.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Planning,
    Working,
    Cheap,
}

/// How a lane's use is paid for, preferred first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    Local,
    Free,
    Subscription,
    PerToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
}

/// One lane and what is recorded about it. `None` is unknown.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneEntry {
    pub id: String,
    pub harness: String,
    #[serde(default)]
    pub binary: Option<String>,
    #[serde(default)]
    pub tier: Option<Tier>,
    /// Protocols the harness can speak to the broker.
    #[serde(default)]
    pub broker: Vec<Protocol>,
    #[serde(default)]
    pub own_login: bool,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub billing: Option<Billing>,
    /// Lanes with the same pool spend the same quota.
    #[serde(default)]
    pub pool: Option<String>,
    /// The model runs locally.
    #[serde(default)]
    pub local: Option<bool>,
    #[serde(default)]
    pub writes: Option<bool>,
    #[serde(default)]
    pub web: Option<bool>,
    #[serde(default)]
    pub long_context: Option<bool>,
    #[serde(default)]
    pub parallel: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub id: String,
    pub name: String,
    pub pool: String,
}

/// The share of a plan's allowance still unused, from 0 to 1; `None` when either number is unknown.
pub fn headroom(used: Option<u64>, allowance: Option<u64>) -> Option<f64> {
    match (used, allowance) {
        (Some(used), Some(allowance)) if allowance > 0 => {
            Some(allowance.saturating_sub(used) as f64 / allowance as f64)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    #[serde(rename = "lane")]
    pub lanes: Vec<LaneEntry>,
    #[serde(rename = "plan", default)]
    pub plans: Vec<Plan>,
}

impl Catalog {
    /// A catalog that does not read, or names a lane twice, is an error: no lane of it is used.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let catalog: Self = toml::from_str(text)?;
        let mut seen = BTreeSet::new();
        for lane in &catalog.lanes {
            anyhow::ensure!(seen.insert(&lane.id), "lane `{}` is listed twice", lane.id);
        }
        Ok(catalog)
    }

    pub fn builtin() -> Self {
        Self::parse(BUILTIN).expect("the built-in catalog is checked by tests")
    }

    pub fn lane(&self, id: &str) -> Option<&LaneEntry> {
        self.lanes.iter().find(|lane| lane.id == id)
    }

    /// The lane table docs are generated from.
    pub fn markdown_table(&self) -> String {
        let mut table = String::from("| Lane | Harness | Tier |\n|---|---|---|\n");
        for lane in &self.lanes {
            let tier = match lane.tier {
                Some(Tier::Planning) => "planning",
                Some(Tier::Working) => "working",
                Some(Tier::Cheap) => "cheap",
                None => "none",
            };
            table.push_str(&format!("| `{}` | {} | {tier} |\n", lane.id, lane.harness));
        }
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_builtin_catalog_has_every_lane_of_the_design() {
        let catalog = Catalog::builtin();
        let ids: Vec<&str> = catalog.lanes.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(
            ids,
            ["claude", "codex", "opencode", "openclaw", "grok", "agy", "hermes", "qwen", "abp", "text", "chat"]
        );
        assert_eq!(catalog.lane("text").unwrap().writes, Some(false));
        assert_eq!(catalog.lane("abp").unwrap().broker.len(), 3);
        assert_eq!(catalog.lane("opencode").unwrap().web, None);
        assert!(catalog.lane("nope").is_none());
        for plan in &catalog.plans {
            assert!(
                catalog.lanes.iter().any(|l| l.pool.as_ref() == Some(&plan.pool)),
                "{}",
                plan.id
            );
        }
    }

    #[test]
    fn a_bad_catalog_is_refused_whole() {
        let lane = "[[lane]]\nid = \"a\"\nharness = \"h\"\n";
        assert!(Catalog::parse(lane).is_ok());
        assert!(Catalog::parse(&format!("{lane}{lane}")).is_err());
        assert!(Catalog::parse(&format!("{lane}wrtes = true\n")).is_err());
        assert!(Catalog::parse("not toml").is_err());
    }

    #[test]
    fn headroom_is_unknown_unless_both_numbers_are_known() {
        for (used, allowance, want) in [
            (Some(25), Some(100), Some(0.75)),
            (Some(200), Some(100), Some(0.0)),
            (None, Some(100), None),
            (Some(1), None, None),
            (Some(0), Some(0), None),
        ] {
            assert_eq!(headroom(used, allowance), want, "{used:?} {allowance:?}");
        }
    }

    #[test]
    fn the_catalog_table_lists_each_lane_once() {
        let table = Catalog::builtin().markdown_table();
        assert_eq!(table.lines().count(), 2 + 11);
        assert!(table.contains("| `codex` | codex exec --json | planning |"));
    }
}
