//! Usage and spend records (P2g): what every broker call used, per task, project, provider and model, the price table
//! that turns tokens into dollars, and the spend caps the gate enforces.
//!
//! Records hold ids, counts and dollars only: never a prompt, an answer, a key or a token. They are appended to
//! `<home>/broker-usage.jsonl`, one line per finished call, so a restart loses nothing. The price table is
//! `<home>/broker-prices.json`, the caps and switches `<home>/broker-spend.json`.
//!
//! A call costs nothing when the provider is marked free or the model runs on the owner's machines. Otherwise the cost
//! is what the harness reported, else tokens times the price of the model. A paid model with no price has an unknown
//! cost: it is recorded as unknown, never as zero, and `refuse_unpriced` can refuse it while a cap is set.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use mm_agent_core::record::Usage;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::engine::{Fail, Result};

static WRITE: Mutex<()> = Mutex::new(());

/// What one finished call used and cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub at: String,
    pub day: String,
    pub task: String,
    pub project: String,
    pub provider: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    /// `None` when the cost is unknown (a paid model with no price and nothing reported).
    pub cost_usd: Option<f64>,
    /// `reported`, `priced`, `free` or `unknown`.
    pub cost_source: String,
}

/// Dollars per million tokens.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    /// Priced apart from the output when set; otherwise reasoning tokens are taken as part of the output tokens.
    pub reasoning_per_mtok: Option<f64>,
}

/// Keys are `provider/model`, or just `model` for any provider. Models with no entry are free only when the provider
/// is free or local; anything else is unknown.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prices {
    pub prices: BTreeMap<String, Price>,
}

impl Prices {
    pub fn find(&self, provider: &str, model: &str) -> Option<&Price> {
        self.prices
            .get(&format!("{provider}/{model}"))
            .or_else(|| self.prices.get(model))
    }
}

/// The switches and caps, in US dollars per UTC day. No cap means no limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spend {
    /// Whether finished calls are written to the usage log.
    pub record_usage: bool,
    /// Whether the caps below are enforced.
    pub limits_enabled: bool,
    /// Refuse a paid model with no price while any cap applies, since its spend could not be counted.
    pub refuse_unpriced: bool,
    /// All providers and projects together.
    pub per_day: Option<f64>,
    pub projects: BTreeMap<String, f64>,
    pub providers: BTreeMap<String, f64>,
}

impl Default for Spend {
    fn default() -> Self {
        Self {
            record_usage: true,
            limits_enabled: true,
            refuse_unpriced: false,
            per_day: None,
            projects: BTreeMap::new(),
            providers: BTreeMap::new(),
        }
    }
}

fn log_path(home: &Path) -> PathBuf {
    home.join("broker-usage.jsonl")
}
fn prices_path(home: &Path) -> PathBuf {
    home.join("broker-prices.json")
}
fn spend_path(home: &Path) -> PathBuf {
    home.join("broker-spend.json")
}

pub fn prices(home: &Path) -> Result<Prices> {
    crate::cloud::read_json(&prices_path(home))
}

pub fn save_prices(home: &Path, p: &Prices) -> Result<()> {
    let _one = WRITE.lock();
    crate::cloud::write_json(&prices_path(home), p, false)
}

pub fn spend(home: &Path) -> Result<Spend> {
    crate::cloud::read_json(&spend_path(home))
}

pub fn save_spend(home: &Path, s: &Spend) -> Result<()> {
    let _one = WRITE.lock();
    crate::cloud::write_json(&spend_path(home), s, false)
}

fn ok_money(v: f64) -> bool {
    v.is_finite() && v >= 0.0
}

impl Spend {
    pub fn validate(&self) -> Result<()> {
        let bad = self.per_day.is_some_and(|v| !ok_money(v))
            || self.projects.values().any(|v| !ok_money(*v))
            || self.providers.values().any(|v| !ok_money(*v));
        match bad {
            true => Err(Fail::invalid("a cap must be a number of dollars, zero or more")),
            false => Ok(()),
        }
    }

    /// Whether any cap applies to a call of this project and provider.
    pub fn applies(&self, project: &str, provider: &str) -> bool {
        self.limits_enabled
            && (self.per_day.is_some() || self.projects.contains_key(project) || self.providers.contains_key(provider))
    }
}

/// The cost of a call and where the number came from.
pub fn cost(prices: &Prices, free: bool, provider: &str, model: &str, usage: &Usage) -> (Option<f64>, &'static str) {
    if free {
        return (Some(0.0), "free");
    }
    if let Some(c) = usage.cost_usd.filter(|c| c.is_finite() && *c >= 0.0) {
        return (Some(c), "reported");
    }
    let Some(p) = prices.find(provider, model) else {
        return (None, "unknown");
    };
    let input = usage.input_tokens.unwrap_or(0) as f64 * p.input_per_mtok;
    let output = usage.output_tokens.unwrap_or(0) as f64 * p.output_per_mtok;
    let reasoning = match p.reasoning_per_mtok {
        Some(r) => usage.reasoning_tokens.unwrap_or(0) as f64 * r,
        None => 0.0,
    };
    (Some((input + output + reasoning) / 1e6), "priced")
}

/// Append a record. Failing to write is reported to the caller, which logs it and carries on.
pub fn append(home: &Path, r: &UsageRecord) -> Result<()> {
    let _one = WRITE.lock();
    let path = log_path(home);
    let io = |e: std::io::Error| Fail::invalid(format!("usage log: {e}"));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io)?;
    }
    let mut line = serde_json::to_string(r).map_err(|e| Fail::invalid(format!("usage log: {e}")))?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| f.write_all(line.as_bytes()))
        .map_err(io)
}

/// Every readable record. A line that does not parse is skipped; a log that cannot be opened is an error.
pub fn read_all(home: &Path) -> Result<Vec<UsageRecord>> {
    match std::fs::read_to_string(log_path(home)) {
        Ok(t) => Ok(t.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(Fail::invalid(format!("usage log: {e}"))),
    }
}

/// Dollars spent in one day.
#[derive(Debug, Clone, Default)]
pub struct DaySpend {
    pub total: f64,
    pub projects: BTreeMap<String, f64>,
    pub providers: BTreeMap<String, f64>,
}

impl DaySpend {
    pub fn add(&mut self, r: &UsageRecord) {
        let c = r.cost_usd.unwrap_or(0.0);
        self.total += c;
        *self.projects.entry(r.project.clone()).or_default() += c;
        *self.providers.entry(r.provider.clone()).or_default() += c;
    }

    pub fn load(home: &Path, day: &str) -> Result<Self> {
        let mut d = Self::default();
        read_all(home)?.iter().filter(|r| r.day == day).for_each(|r| d.add(r));
        Ok(d)
    }

    /// The first cap this day's spend has reached, as a message.
    pub fn over(&self, s: &Spend, project: &str, provider: &str) -> Option<String> {
        if !s.limits_enabled {
            return None;
        }
        let hit = |what: String, spent: f64, cap: f64| {
            (spent >= cap).then(|| format!("{what}: ${spent:.4} of ${cap:.4} spent today"))
        };
        s.projects
            .get(project)
            .and_then(|c| {
                hit(
                    format!("project {project} spend per day"),
                    self.projects.get(project).copied().unwrap_or(0.0),
                    *c,
                )
            })
            .or_else(|| {
                s.providers.get(provider).and_then(|c| {
                    hit(
                        format!("provider {provider} spend per day"),
                        self.providers.get(provider).copied().unwrap_or(0.0),
                        *c,
                    )
                })
            })
            .or_else(|| s.per_day.and_then(|c| hit("spend per day".into(), self.total, c)))
    }
}

/// Filters of a query; an empty one matches everything.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Query {
    pub project: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub task: Option<String>,
    /// First and last UTC day, `YYYY-MM-DD`, both included.
    pub from: Option<String>,
    pub to: Option<String>,
    /// `task`, `project`, `provider`, `model` or `day`.
    pub group_by: Option<String>,
    /// How many of the latest records to list when not grouping (default 100, at most 1000).
    pub limit: Option<usize>,
}

#[derive(Debug, Default, Serialize)]
pub struct Totals {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cost_usd: f64,
    /// Calls whose cost is not in `cost_usd` because it is unknown.
    pub unknown_cost_calls: u64,
}

impl Totals {
    fn add(&mut self, r: &UsageRecord) {
        self.calls += 1;
        self.input_tokens += r.input_tokens;
        self.output_tokens += r.output_tokens;
        self.reasoning_tokens += r.reasoning_tokens;
        match r.cost_usd {
            Some(c) => self.cost_usd += c,
            None => self.unknown_cost_calls += 1,
        }
    }
}

pub fn query(home: &Path, q: &Query) -> Result<serde_json::Value> {
    use serde_json::json;
    let group = match q.group_by.as_deref() {
        None => None,
        Some(g @ ("task" | "project" | "provider" | "model" | "day")) => Some(g),
        Some(_) => return Err(Fail::invalid("group_by must be task, project, provider, model or day")),
    };
    let keep = |r: &&UsageRecord| {
        q.project.as_ref().is_none_or(|v| &r.project == v)
            && q.provider.as_ref().is_none_or(|v| &r.provider == v)
            && q.model.as_ref().is_none_or(|v| &r.model == v)
            && q.task.as_ref().is_none_or(|v| &r.task == v)
            && q.from.as_ref().is_none_or(|v| r.day >= *v)
            && q.to.as_ref().is_none_or(|v| r.day <= *v)
    };
    let all = read_all(home)?;
    let hits: Vec<&UsageRecord> = all.iter().filter(keep).collect();
    let mut totals = Totals::default();
    hits.iter().for_each(|r| totals.add(r));
    let mut out = json!({"totals": totals});
    match group {
        Some(g) => {
            let mut groups: BTreeMap<&str, Totals> = BTreeMap::new();
            for r in &hits {
                let k = match g {
                    "task" => &r.task,
                    "project" => &r.project,
                    "provider" => &r.provider,
                    "model" => &r.model,
                    _ => &r.day,
                };
                groups.entry(k).or_default().add(r);
            }
            out["groups"] = json!(groups);
        }
        None => {
            let n = q.limit.unwrap_or(100).min(1000);
            out["records"] = json!(hits.iter().rev().take(n).rev().collect::<Vec<_>>());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::testing::home;

    fn rec(day: &str, project: &str, provider: &str, cost: Option<f64>) -> UsageRecord {
        UsageRecord {
            at: "t".into(),
            day: day.into(),
            task: "t1".into(),
            project: project.into(),
            provider: provider.into(),
            model: "m".into(),
            input_tokens: 10,
            output_tokens: 5,
            reasoning_tokens: 0,
            cost_usd: cost,
            cost_source: "x".into(),
        }
    }

    fn table() -> Prices {
        let mut p = Prices::default();
        p.prices.insert(
            "far/m".into(),
            Price {
                input_per_mtok: 3.0,
                output_per_mtok: 15.0,
                reasoning_per_mtok: None,
            },
        );
        p
    }

    #[test]
    fn cost_is_free_reported_priced_or_unknown_and_unknown_is_never_zero() {
        let u = Usage {
            input_tokens: Some(1_000_000),
            output_tokens: Some(100_000),
            ..Usage::default()
        };
        let p = table();
        assert_eq!(cost(&p, true, "far", "m", &u), (Some(0.0), "free"));
        assert_eq!(cost(&p, false, "far", "m", &u), (Some(4.5), "priced"));
        assert_eq!(cost(&p, false, "far", "other", &u), (None, "unknown"));
        assert_eq!(
            cost(&p, false, "near", "m", &u),
            (None, "unknown"),
            "a price is per provider"
        );
        let said = Usage {
            cost_usd: Some(0.5),
            ..u.clone()
        };
        assert_eq!(cost(&p, false, "far", "other", &said), (Some(0.5), "reported"));
        let bad = Usage {
            cost_usd: Some(f64::NAN),
            ..u
        };
        assert_eq!(cost(&p, false, "far", "other", &bad).0, None);
        let mut any = Prices::default();
        any.prices.insert(
            "m".into(),
            Price {
                input_per_mtok: 1.0,
                ..Price::default()
            },
        );
        assert!(
            any.find("whoever", "m").is_some(),
            "a bare model name fits any provider"
        );
    }

    #[test]
    fn records_persist_hold_no_text_and_unreadable_lines_are_skipped() {
        let h = home();
        append(&h, &rec("d1", "repo", "far", Some(1.0))).unwrap();
        append(&h, &rec("d1", "repo", "far", None)).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(log_path(&h))
            .unwrap()
            .write_all(b"{ torn\n")
            .unwrap();
        append(&h, &rec("d2", "other", "near", Some(2.0))).unwrap();
        assert_eq!(read_all(&h).unwrap().len(), 3);
        let raw = std::fs::read_to_string(log_path(&h)).unwrap();
        for word in ["prompt", "content", "key", "token\":", "secret"] {
            assert!(!raw.contains(word), "{word}");
        }
        let d = DaySpend::load(&h, "d1").unwrap();
        assert_eq!(d.total, 1.0, "unknown adds nothing to the sum");
    }

    #[test]
    fn query_filters_groups_and_counts_unknown_apart() {
        let h = home();
        append(&h, &rec("d1", "repo", "far", Some(1.0))).unwrap();
        append(&h, &rec("d1", "repo", "far", None)).unwrap();
        append(&h, &rec("d2", "other", "near", Some(2.0))).unwrap();
        let all = query(&h, &Query::default()).unwrap();
        assert_eq!(all["totals"]["calls"], 3);
        assert_eq!(all["totals"]["unknown_cost_calls"], 1);
        assert_eq!(all["totals"]["cost_usd"], 3.0);
        assert_eq!(all["records"].as_array().unwrap().len(), 3);
        let q = Query {
            project: Some("repo".into()),
            group_by: Some("day".into()),
            ..Query::default()
        };
        let r = query(&h, &q).unwrap();
        assert_eq!(r["groups"]["d1"]["calls"], 2);
        assert!(r["groups"].get("d2").is_none());
        let q = Query {
            from: Some("d2".into()),
            limit: Some(1),
            ..Query::default()
        };
        assert_eq!(query(&h, &q).unwrap()["totals"]["calls"], 1);
        let bad = Query {
            group_by: Some("colour".into()),
            ..Query::default()
        };
        assert!(query(&h, &bad).is_err());
    }

    #[test]
    fn caps_are_checked_per_project_provider_and_total_and_can_be_switched_off() {
        let mut d = DaySpend::default();
        d.add(&rec("d", "repo", "far", Some(2.0)));
        let mut s = Spend::default();
        assert!(d.over(&s, "repo", "far").is_none(), "no cap, no limit");
        s.projects.insert("repo".into(), 2.0);
        assert!(d.over(&s, "repo", "far").unwrap().contains("project repo"));
        assert!(d.over(&s, "elsewhere", "far").is_none());
        s.providers.insert("far".into(), 1.0);
        assert!(d.over(&s, "elsewhere", "far").unwrap().contains("provider far"));
        s.projects.clear();
        s.providers.clear();
        s.per_day = Some(1.5);
        assert!(d.over(&s, "x", "y").unwrap().starts_with("spend per day"));
        s.limits_enabled = false;
        assert!(d.over(&s, "x", "y").is_none());
        s.per_day = Some(-1.0);
        assert!(s.validate().is_err());
        s.per_day = Some(f64::NAN);
        assert!(s.validate().is_err());
    }
}
