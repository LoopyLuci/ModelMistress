//! Fallback order (design 4.6): which lane takes over when one is out of quota or unavailable.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::class::RunClass;

const BUILTIN: &str = include_str!("../assets/fallbacks.toml");

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fallbacks {
    /// The off switch.
    pub enabled: bool,
    pub order: BTreeMap<String, Vec<String>>,
}

/// What to do after a run that fallback is about. A `Run` names both lanes, for the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Fallback {
    Run {
        lane: String,
        instead_of: String,
    },
    /// Out of quota with no unused pool: wait for the reset.
    Wait,
    /// Unavailable with no other lane.
    Fail,
}

impl Fallbacks {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(text)?)
    }

    pub fn builtin() -> Self {
        Self::parse(BUILTIN).expect("the built-in fallbacks are checked by tests")
    }

    /// `None` for a class other than `quota` and `unavailable`. `tried` holds the lanes already run for this task;
    /// `eligible` is the routing eligibility, so a fallback never widens who sees the data.
    pub fn next(
        &self,
        catalog: &Catalog,
        class: RunClass,
        lane: &str,
        tried: &BTreeSet<String>,
        eligible: impl Fn(&str) -> bool,
    ) -> Option<Fallback> {
        let quota = match class {
            RunClass::Quota => true,
            RunClass::Unavailable => false,
            _ => return None,
        };
        let pool = |id: &str| catalog.lane(id).and_then(|entry| entry.pool.as_deref());
        let spent: BTreeSet<&str> = tried
            .iter()
            .map(String::as_str)
            .chain([lane])
            .filter_map(pool)
            .collect();
        let next = self
            .order
            .get(lane)
            .filter(|_| self.enabled)
            .into_iter()
            .flatten()
            .find(|next| {
                // For quota, a pool that is unknown is not known to be unused.
                next.as_str() != lane
                    && !tried.contains(next.as_str())
                    && eligible(next)
                    && (!quota || pool(next).is_some_and(|p| !spent.contains(p)))
            });
        Some(match next {
            Some(next) => Fallback::Run {
                lane: next.clone(),
                instead_of: lane.to_string(),
            },
            None if quota => Fallback::Wait,
            None => Fallback::Fail,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn run(lane: &str) -> Option<Fallback> {
        Some(Fallback::Run {
            lane: lane.into(),
            instead_of: "claude".into(),
        })
    }

    #[test]
    fn fallback_order_by_class_and_pool() {
        let (catalog, fallbacks) = (Catalog::builtin(), Fallbacks::builtin());
        let next = |class, tried: &[&str], banned: &[&str]| {
            fallbacks.next(&catalog, class, "claude", &set(tried), |id| !banned.contains(&id))
        };
        assert_eq!(next(RunClass::Quota, &[], &[]), run("codex"));
        assert_eq!(next(RunClass::Quota, &["codex"], &[]), run("grok"));
        assert_eq!(next(RunClass::Quota, &[], &["codex"]), run("grok"));
        // abp and opencode have no known pool.
        assert_eq!(
            next(RunClass::Quota, &["codex", "grok", "agy"], &[]),
            Some(Fallback::Wait)
        );
        assert_eq!(next(RunClass::Unavailable, &["codex", "grok", "agy"], &[]), run("abp"));
        let all = ["codex", "grok", "agy", "abp", "opencode"];
        assert_eq!(next(RunClass::Unavailable, &all, &[]), Some(Fallback::Fail));
        for &class in RunClass::ALL {
            if !matches!(class, RunClass::Quota | RunClass::Unavailable) {
                assert_eq!(next(class, &[], &[]), None, "{class:?}");
            }
        }
    }

    #[test]
    fn fallback_never_reuses_a_spent_pool() {
        let mut catalog = Catalog::builtin();
        for lane in &mut catalog.lanes {
            if lane.id == "codex" {
                lane.pool = Some("anthropic".into());
            }
        }
        let got = Fallbacks::builtin().next(&catalog, RunClass::Quota, "claude", &set(&[]), |_| true);
        assert_eq!(got, run("grok"));
    }

    #[test]
    fn fallback_off_switch_and_known_lanes() {
        let catalog = Catalog::builtin();
        let mut fallbacks = Fallbacks::builtin();
        for (from, to) in &fallbacks.order {
            for lane in to.iter().chain([from]) {
                assert!(catalog.lane(lane).is_some(), "{lane}");
            }
            assert!(!to.contains(from), "{from}");
        }
        fallbacks.enabled = false;
        let got = fallbacks.next(&catalog, RunClass::Quota, "claude", &set(&[]), |_| true);
        assert_eq!(got, Some(Fallback::Wait));
    }
}
