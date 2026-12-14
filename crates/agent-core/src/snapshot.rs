//! Model snapshots (design 5): what a provider listed when the owner last approved it. A new model family or a price
//! rise needs approval, and an old snapshot expires.

use std::collections::BTreeSet;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default)]
    pub family: Option<String>,
    /// Per million tokens; `None` when the provider does not say.
    #[serde(default)]
    pub input_usd: Option<f64>,
    #[serde(default)]
    pub output_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub provider: String,
    pub taken_at: DateTime<Utc>,
    pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "change", rename_all = "snake_case")]
pub enum Change {
    /// Needs approval. A new model of unknown family is always one.
    NewFamily {
        model: String,
    },
    /// Needs approval. A price that is no longer known counts.
    PriceRise {
        model: String,
    },
    NewModel {
        model: String,
    },
    Removed {
        model: String,
    },
}

impl Change {
    pub fn needs_approval(&self) -> bool {
        matches!(self, Self::NewFamily { .. } | Self::PriceRise { .. })
    }

    pub fn model(&self) -> &str {
        match self {
            Self::NewFamily { model }
            | Self::PriceRise { model }
            | Self::NewModel { model }
            | Self::Removed { model } => model,
        }
    }
}

fn rose(before: Option<f64>, now: Option<f64>) -> bool {
    match (before, now) {
        (Some(before), Some(now)) => now > before,
        (Some(_), None) => true,
        // Never priced: there is nothing to compare with.
        (None, _) => false,
    }
}

impl Snapshot {
    pub fn is_expired(&self, now: DateTime<Utc>, max_age: Duration) -> bool {
        now - self.taken_at >= max_age
    }

    /// What differs in `probed`, a fresh list from the same provider, compared with this approved one.
    pub fn check(&self, probed: &Snapshot) -> Vec<Change> {
        let mut changes = Vec::new();
        for model in &probed.models {
            let id = model.id.clone();
            if let Some(old) = self.models.iter().find(|m| m.id == model.id) {
                if rose(old.input_usd, model.input_usd) || rose(old.output_usd, model.output_usd) {
                    changes.push(Change::PriceRise { model: id });
                }
                continue;
            }
            let family: Vec<&ModelInfo> = self
                .models
                .iter()
                .filter(|m| model.family.is_some() && m.family == model.family)
                .collect();
            // A new model of a known family is a rise when it costs more than any approved one of that family.
            let above = |price: fn(&ModelInfo) -> Option<f64>| {
                let highest = family.iter().filter_map(|m| price(m)).reduce(f64::max);
                rose(highest, price(model))
            };
            changes.push(if family.is_empty() {
                Change::NewFamily { model: id }
            } else if above(|m| m.input_usd) || above(|m| m.output_usd) {
                Change::PriceRise { model: id }
            } else {
                Change::NewModel { model: id }
            });
        }
        for old in &self.models {
            if !probed.models.iter().any(|m| m.id == old.id) {
                changes.push(Change::Removed { model: old.id.clone() });
            }
        }
        changes
    }

    /// The next approved snapshot: `probed`, where each change that needs approval and is not named in `approved`
    /// stays as it was (a new model stays out, a risen price stays the old one).
    pub fn approve(&self, probed: &Snapshot, approved: &BTreeSet<String>) -> Snapshot {
        let held: BTreeSet<String> = self
            .check(probed)
            .iter()
            .filter(|c| c.needs_approval() && !approved.contains(c.model()))
            .map(|c| c.model().to_string())
            .collect();
        let models = probed
            .models
            .iter()
            .filter_map(|model| {
                if held.contains(&model.id) {
                    self.models.iter().find(|m| m.id == model.id).cloned()
                } else {
                    Some(model.clone())
                }
            })
            .collect();
        Snapshot {
            provider: probed.provider.clone(),
            taken_at: probed.taken_at,
            models,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, family: Option<&str>, price: Option<f64>) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            family: family.map(Into::into),
            input_usd: price,
            output_usd: price,
        }
    }

    fn snapshot(models: Vec<ModelInfo>) -> Snapshot {
        Snapshot {
            provider: "p".into(),
            taken_at: DateTime::from_timestamp(0, 0).unwrap(),
            models,
        }
    }

    #[test]
    fn snapshot_check_finds_each_change() {
        let approved = snapshot(vec![
            model("a1", Some("a"), Some(2.0)),
            model("a0", Some("a"), Some(1.0)),
            model("gone", Some("a"), None),
        ]);
        let probed = snapshot(vec![
            model("a1", Some("a"), Some(3.0)),
            model("a0", Some("a"), None),
            model("a2", Some("a"), Some(2.0)),
            model("a3", Some("a"), Some(2.5)),
            model("b1", Some("b"), Some(0.1)),
            model("odd", None, Some(0.1)),
        ]);
        let changes = approved.check(&probed);
        let change = |id: &str| changes.iter().find(|c| c.model() == id).unwrap().clone();
        assert_eq!(change("a1"), Change::PriceRise { model: "a1".into() });
        assert_eq!(change("a0"), Change::PriceRise { model: "a0".into() });
        assert_eq!(change("a2"), Change::NewModel { model: "a2".into() });
        assert_eq!(change("a3"), Change::PriceRise { model: "a3".into() });
        assert_eq!(change("b1"), Change::NewFamily { model: "b1".into() });
        assert_eq!(change("odd"), Change::NewFamily { model: "odd".into() });
        assert_eq!(change("gone"), Change::Removed { model: "gone".into() });
        assert!(approved.check(&approved).is_empty());
    }

    #[test]
    fn snapshot_approval_holds_back_what_was_not_approved() {
        let approved = snapshot(vec![model("a1", Some("a"), Some(2.0))]);
        let probed = snapshot(vec![
            model("a1", Some("a"), Some(3.0)),
            model("b1", Some("b"), Some(1.0)),
            model("a2", Some("a"), Some(1.0)),
        ]);
        let none = approved.approve(&probed, &BTreeSet::new());
        assert_eq!(none.models, [approved.models[0].clone(), probed.models[2].clone()]);
        let all = approved.approve(&probed, &["a1".to_string(), "b1".to_string()].into());
        assert_eq!(all, probed);
    }

    #[test]
    fn snapshot_expiry() {
        let taken = snapshot(vec![]);
        let day = Duration::days(1);
        assert!(!taken.is_expired(taken.taken_at + Duration::hours(23), day));
        assert!(taken.is_expired(taken.taken_at + day, day));
    }
}
