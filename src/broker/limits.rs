//! Per-provider rate, token and spend limits (design 4.1), and the gate every call to a provider passes: policy first,
//! then limits.
//!
//! A limit that is absent caps nothing. Tokens are reserved from the caller's estimate when a call is admitted and
//! replaced by what was used when it is released. Spend is only known afterwards, so the call that crosses the cap is
//! served and the next ones are refused. Daily counts are kept in `<home>/provider-usage.json`, so a restart does not
//! reset them.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use mm_agent_core::class::RunClass;
use mm_agent_core::record::Usage;
use mm_agent_core::traits::{Admission, AdmitRequest, Denial, Permit};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

const MINUTE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    pub concurrent: Option<u32>,
    pub requests_per_min: Option<u32>,
    pub tokens_per_min: Option<u64>,
    pub tokens_per_day: Option<u64>,
    /// US dollars per UTC day.
    pub spend_per_day: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Day {
    day: String,
    tokens: u64,
    spend: f64,
}

impl Day {
    /// Start over when the UTC day changed.
    fn roll(&mut self, day: &str) {
        if self.day != day {
            *self = Self {
                day: day.to_string(),
                ..Self::default()
            };
        }
    }
}

struct Open {
    task: String,
    project: String,
    model: String,
    provider: String,
    day: String,
    tokens: u64,
}

#[derive(Default)]
struct State {
    /// Per provider: the calls of the last minute as (when, permit id, tokens).
    window: HashMap<String, VecDeque<(Instant, String, u64)>>,
    open: HashMap<String, Open>,
    days: BTreeMap<String, Day>,
    /// The daily counts could not be read, so daily caps refuse.
    unreadable: bool,
    /// Dollars spent per day and project and provider, loaded from the usage log the first time a day is asked about.
    spent: HashMap<String, super::usage::DaySpend>,
}

/// The broker's admission: the policy of the project, then the limits of the provider.
pub struct Gate {
    home: PathBuf,
    privacy: AtomicBool,
    state: Mutex<State>,
}

fn today() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn secs_to_midnight() -> u64 {
    use chrono::Timelike;
    86_400u64
        .saturating_sub(chrono::Utc::now().num_seconds_from_midnight() as u64)
        .max(1)
}

fn quota(reason: String, retry_after_secs: u64) -> Denial {
    Denial {
        class: RunClass::Quota,
        reason,
        retry_after_secs: Some(retry_after_secs),
    }
}

fn usage_path(home: &Path) -> PathBuf {
    home.join("provider-usage.json")
}

impl Gate {
    pub fn open(home: &Path) -> Self {
        let read = crate::cloud::read_json(&usage_path(home));
        let unreadable = read.is_err();
        Self {
            home: home.to_path_buf(),
            privacy: AtomicBool::new(false),
            state: Mutex::new(State {
                days: read.unwrap_or_default(),
                unreadable,
                ..State::default()
            }),
        }
    }

    /// Privacy mode: no third-party model sees anything.
    pub fn set_privacy(&self, on: bool) {
        self.privacy.store(on, Ordering::SeqCst);
    }

    fn save(&self, state: &State) {
        if state.unreadable {
            return;
        }
        if let Err(e) = crate::cloud::write_json(&usage_path(&self.home), &state.days, false) {
            tracing::warn!("provider usage: {}", e.message);
        }
    }

    /// Whether the price table (or nothing else) can put a dollar figure on this model.
    fn priced(&self, provider: &str, model: &str) -> bool {
        super::usage::prices(&self.home).is_ok_and(|p| p.find(provider, model).is_some())
    }

    /// Write the finished call to the usage log and add it to today's spend. A log that cannot be written is
    /// reported and does not fail the call.
    fn record(&self, state: &mut State, open: &Open, usage: &Usage, day: &str) {
        use super::usage as u;
        if !u::spend(&self.home).map_or(true, |s| s.record_usage) {
            return;
        }
        let cloud = crate::cloud::load(&self.home);
        let free = cloud.provider(&open.provider).is_some_and(|p| {
            p.broker.free || super::policy::locality(p, &open.model) != super::policy::Locality::ThirdParty
        });
        let prices = u::prices(&self.home).unwrap_or_default();
        let (cost_usd, source) = u::cost(&prices, free, &open.provider, &open.model, usage);
        let r = u::UsageRecord {
            at: chrono::Utc::now().to_rfc3339(),
            day: day.to_string(),
            task: open.task.clone(),
            project: open.project.clone(),
            provider: open.provider.clone(),
            model: open.model.clone(),
            input_tokens: usage.input_tokens.unwrap_or(0),
            output_tokens: usage.output_tokens.unwrap_or(0),
            reasoning_tokens: usage.reasoning_tokens.unwrap_or(0),
            cost_usd,
            cost_source: source.to_string(),
        };
        match u::append(&self.home, &r) {
            Ok(()) => {
                if let Some(d) = state.spent.get_mut(day) {
                    d.add(&r);
                }
            }
            Err(e) => tracing::warn!("{}", e.message),
        }
    }

    fn admit_at(&self, request: &AdmitRequest, now: Instant, day: &str) -> Result<Permit, Denial> {
        let privacy = self.privacy.load(Ordering::SeqCst);
        super::policy::check(
            &self.home,
            &request.project,
            &request.provider,
            &request.model,
            request.data_class,
            privacy,
        )
        .map_err(|reason| Denial {
            class: RunClass::PolicyDenied,
            reason,
            retry_after_secs: None,
        })?;
        // the policy check found it
        let cloud = crate::cloud::load(&self.home);
        let found = cloud.provider(&request.provider);
        let limits = found.map(|p| p.broker.limits.clone()).unwrap_or_default();
        let free = found.is_some_and(|p| {
            p.broker.free || super::policy::locality(p, &request.model) != super::policy::Locality::ThirdParty
        });
        let spend = super::usage::spend(&self.home)
            .map_err(|e| quota(format!("spend limits cannot be read: {}", e.message), 60))?;
        if spend.applies(&request.project, &request.provider)
            && spend.refuse_unpriced
            && !free
            && !self.priced(&request.provider, &request.model)
        {
            return Err(Denial {
                class: RunClass::PolicyDenied,
                reason: format!(
                    "{}/{} has no price, so its spend cannot be counted against a cap",
                    request.provider, request.model
                ),
                retry_after_secs: None,
            });
        }
        let name = &request.provider;
        let want = request.estimated_tokens;

        let mut guard = self.state.lock();
        let state = &mut *guard;
        if state.unreadable && (limits.tokens_per_day.is_some() || limits.spend_per_day.is_some()) {
            return Err(quota(format!("{name}: today's usage cannot be read"), 60));
        }
        let running = state.open.values().filter(|o| &o.provider == name).count();
        if limits.concurrent.is_some_and(|l| running >= l as usize) {
            return Err(quota(format!("{name}: concurrent calls"), 1));
        }
        let window = state.window.entry(name.clone()).or_default();
        while window.front().is_some_and(|c| now.duration_since(c.0) >= MINUTE) {
            window.pop_front();
        }
        let wait = window
            .front()
            .map_or(60, |c| 60u64.saturating_sub(now.duration_since(c.0).as_secs()).max(1));
        if limits.requests_per_min.is_some_and(|l| window.len() >= l as usize) {
            return Err(quota(format!("{name}: requests per minute"), wait));
        }
        let minute: u64 = window.iter().map(|c| c.2).sum();
        if limits
            .tokens_per_min
            .is_some_and(|l| minute >= l || minute.saturating_add(want) > l)
        {
            return Err(quota(format!("{name}: tokens per minute"), wait));
        }
        let used = state.days.entry(name.clone()).or_default();
        used.roll(day);
        if limits
            .tokens_per_day
            .is_some_and(|l| used.tokens >= l || used.tokens.saturating_add(want) > l)
        {
            return Err(quota(format!("{name}: tokens per day"), secs_to_midnight()));
        }
        if limits.spend_per_day.is_some_and(|l| used.spend >= l) {
            return Err(quota(format!("{name}: spend per day"), secs_to_midnight()));
        }
        if spend.applies(&request.project, &request.provider) {
            if !state.spent.contains_key(day) {
                let loaded = super::usage::DaySpend::load(&self.home, day)
                    .map_err(|e| quota(format!("today's spend cannot be read: {}", e.message), 60))?;
                state.spent.insert(day.to_string(), loaded);
            }
            if let Some(why) = state.spent[day].over(&spend, &request.project, &request.provider) {
                return Err(quota(why, secs_to_midnight()));
            }
        }

        let id = uuid::Uuid::new_v4().simple().to_string();
        used.tokens = used.tokens.saturating_add(want);
        window.push_back((now, id.clone(), want));
        state.open.insert(
            id.clone(),
            Open {
                task: request.task_id.clone(),
                project: request.project.clone(),
                model: request.model.clone(),
                provider: name.clone(),
                day: day.to_string(),
                tokens: want,
            },
        );
        self.save(state);
        Ok(Permit { id })
    }

    fn release_at(&self, permit: Permit, usage: &Usage, day: &str) {
        let mut guard = self.state.lock();
        let state = &mut *guard;
        let Some(open) = state.open.remove(&permit.id) else {
            return;
        };
        // a harness that says nothing leaves the estimate standing
        let actual = match (usage.input_tokens, usage.output_tokens) {
            (None, None) => open.tokens,
            (i, o) => i.unwrap_or(0).saturating_add(o.unwrap_or(0)),
        };
        if let Some(call) = state
            .window
            .get_mut(&open.provider)
            .and_then(|w| w.iter_mut().find(|c| c.1 == permit.id))
        {
            call.2 = actual;
        }
        let used = state.days.entry(open.provider.clone()).or_default();
        used.roll(day);
        // the reservation counts only in the day it was made
        let reserved = if open.day == day { open.tokens } else { 0 };
        used.tokens = used.tokens.saturating_sub(reserved).saturating_add(actual);
        used.spend += usage.cost_usd.filter(|c| c.is_finite() && *c > 0.0).unwrap_or(0.0);
        self.save(state);
        self.record(state, &open, usage, day);
    }
}

type Boxed<'f, T> = Pin<Box<dyn Future<Output = T> + Send + 'f>>;

// Written as `async_trait` would expand it; the hub does not depend on that crate.
impl Admission for Gate {
    fn admit<'a, 'r, 'f>(&'a self, request: &'r AdmitRequest) -> Boxed<'f, Result<Permit, Denial>>
    where
        'a: 'f,
        'r: 'f,
        Self: 'f,
    {
        Box::pin(async move { self.admit_at(request, Instant::now(), &today()) })
    }

    fn release<'a, 'r, 'f>(&'a self, permit: Permit, usage: &'r Usage) -> Boxed<'f, ()>
    where
        'a: 'f,
        'r: 'f,
        Self: 'f,
    {
        Box::pin(async move { self.release_at(permit, usage, &today()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::policy::Record;
    use crate::broker::testing::{allow, home, provider};
    use mm_agent_core::task::DataClass;

    fn setup(limits: Limits) -> crate::testing::TestDir {
        let h = home();
        let record = Record {
            limits,
            ..Record::default()
        };
        provider(&h, "p", "https://api.example/v1", record);
        allow(&h, "repo", "p", DataClass::Working);
        h
    }

    fn ask(tokens: u64) -> AdmitRequest {
        AdmitRequest {
            task_id: "t".into(),
            project: "repo".into(),
            provider: "p".into(),
            model: "m".into(),
            data_class: DataClass::Working,
            estimated_tokens: tokens,
        }
    }

    fn used(input: u64, cost: f64) -> Usage {
        Usage {
            input_tokens: Some(input),
            cost_usd: Some(cost),
            ..Usage::default()
        }
    }

    fn refused(r: Result<Permit, Denial>, what: &str) {
        let d = r.unwrap_err();
        assert_eq!(d.class, RunClass::Quota, "{d}");
        assert!(
            d.reason.contains(what) && d.retry_after_secs.is_some_and(|s| s >= 1),
            "{d}"
        );
    }

    #[tokio::test]
    async fn the_gate_asks_policy_first_and_is_an_admission() {
        let h = setup(Limits::default());
        let gate = Gate::open(&h);
        let gate: &dyn Admission = &gate;
        let permit = gate.admit(&ask(10)).await.unwrap();
        gate.release(permit, &Usage::default()).await;
        let mut other = ask(10);
        other.project = "unknown".into();
        let denial = gate.admit(&other).await.unwrap_err();
        assert_eq!((denial.class, denial.retry_after_secs), (RunClass::PolicyDenied, None));
    }

    #[test]
    fn privacy_mode_refuses_third_parties() {
        let h = setup(Limits::default());
        let gate = Gate::open(&h);
        gate.set_privacy(true);
        let denial = gate.admit_at(&ask(1), Instant::now(), "d").unwrap_err();
        assert_eq!(denial.class, RunClass::PolicyDenied);
        gate.set_privacy(false);
        gate.admit_at(&ask(1), Instant::now(), "d").unwrap();
    }

    #[test]
    fn concurrent_calls_end_at_release() {
        let h = setup(Limits {
            concurrent: Some(1),
            ..Limits::default()
        });
        let gate = Gate::open(&h);
        let now = Instant::now();
        let first = gate.admit_at(&ask(1), now, "d").unwrap();
        refused(gate.admit_at(&ask(1), now, "d"), "concurrent");
        gate.release_at(first, &Usage::default(), "d");
        gate.admit_at(&ask(1), now, "d").unwrap();
    }

    #[test]
    fn requests_and_tokens_per_minute_slide() {
        let h = setup(Limits {
            requests_per_min: Some(2),
            tokens_per_min: Some(100),
            ..Limits::default()
        });
        let gate = Gate::open(&h);
        let now = Instant::now();
        let first = gate.admit_at(&ask(90), now, "d").unwrap();
        refused(gate.admit_at(&ask(20), now, "d"), "tokens per minute");
        gate.release_at(first, &used(10, 0.0), "d");
        gate.admit_at(&ask(90), now, "d").unwrap();
        refused(gate.admit_at(&ask(0), now, "d"), "requests per minute");
        gate.admit_at(&ask(90), now + MINUTE, "d").unwrap();
    }

    #[test]
    fn daily_tokens_and_spend_survive_a_restart() {
        let h = setup(Limits {
            tokens_per_day: Some(100),
            spend_per_day: Some(1.0),
            ..Limits::default()
        });
        let now = Instant::now();
        let gate = Gate::open(&h);
        let first = gate.admit_at(&ask(10), now, "d1").unwrap();
        gate.release_at(first, &used(60, 0.25), "d1");
        let gate = Gate::open(&h);
        refused(gate.admit_at(&ask(50), now, "d1"), "tokens per day");
        let second = gate.admit_at(&ask(10), now, "d1").unwrap();
        gate.release_at(second, &used(1, 0.75), "d1");
        refused(Gate::open(&h).admit_at(&ask(1), now, "d1"), "spend per day");
        Gate::open(&h).admit_at(&ask(100), now, "d2").unwrap();
    }

    #[test]
    fn unreadable_usage_refuses_daily_caps_and_is_left_alone() {
        let h = setup(Limits {
            spend_per_day: Some(1.0),
            ..Limits::default()
        });
        std::fs::write(usage_path(&h), b"{ not json").unwrap();
        refused(Gate::open(&h).admit_at(&ask(1), Instant::now(), "d"), "cannot be read");
        assert_eq!(std::fs::read(usage_path(&h)).unwrap(), b"{ not json".to_vec());
    }

    /// A paid third-party provider that the project may use.
    fn paid(spend: crate::broker::usage::Spend) -> crate::testing::TestDir {
        let h = setup(Limits::default());
        let mut r = crate::cloud::load(&h).provider("p").unwrap().broker.clone();
        r.free = false;
        crate::cloud::set_record(&h, "p", r).unwrap();
        let mut p = crate::broker::policy::projects(&h).unwrap().remove(0);
        p.allow_paid = Some(true);
        crate::broker::policy::save_project(&h, p).unwrap();
        crate::broker::usage::save_spend(&h, &spend).unwrap();
        let mut t = crate::broker::usage::Prices::default();
        t.prices.insert(
            "p/m".into(),
            crate::broker::usage::Price {
                input_per_mtok: 1_000_000.0,
                output_per_mtok: 0.0,
                reasoning_per_mtok: None,
            },
        );
        crate::broker::usage::save_prices(&h, &t).unwrap();
        h
    }

    fn spend(f: impl FnOnce(&mut crate::broker::usage::Spend)) -> crate::broker::usage::Spend {
        let mut s = crate::broker::usage::Spend::default();
        f(&mut s);
        s
    }

    fn tokens(n: u64) -> Usage {
        Usage {
            input_tokens: Some(n),
            ..Usage::default()
        }
    }

    #[test]
    fn a_project_spend_cap_refuses_and_survives_a_restart_and_other_projects_are_free_to_go_on() {
        let h = paid(spend(|s| {
            s.projects.insert("repo".into(), 2.0);
        }));
        let now = Instant::now();
        let gate = Gate::open(&h);
        let a = gate.admit_at(&ask(1), now, "d1").unwrap();
        gate.release_at(a, &tokens(2), "d1"); // priced: 2 dollars
        refused(gate.admit_at(&ask(1), now, "d1"), "project repo spend per day");
        refused(
            Gate::open(&h).admit_at(&ask(1), now, "d1"),
            "project repo spend per day",
        );
        Gate::open(&h).admit_at(&ask(1), now, "d2").unwrap();
        let mut other = ask(1);
        other.project = "other".into();
        assert_eq!(
            Gate::open(&h).admit_at(&other, now, "d1").unwrap_err().class,
            RunClass::PolicyDenied,
            "the policy answers first for a project it does not know"
        );
        let raw = std::fs::read_to_string(h.join("broker-usage.jsonl")).unwrap();
        assert!(
            raw.contains("\"cost_source\":\"priced\"") && raw.contains("\"task\":\"t\""),
            "{raw}"
        );
    }

    #[test]
    fn provider_and_total_caps_refuse_and_switching_them_off_lifts_them() {
        let h = paid(spend(|s| {
            s.providers.insert("p".into(), 1.0);
        }));
        let now = Instant::now();
        let gate = Gate::open(&h);
        let a = gate.admit_at(&ask(1), now, "d").unwrap();
        gate.release_at(a, &tokens(1), "d");
        refused(gate.admit_at(&ask(1), now, "d"), "provider p spend per day");
        crate::broker::usage::save_spend(&h, &spend(|s| s.limits_enabled = false)).unwrap();
        gate.admit_at(&ask(1), now, "d").unwrap();
        crate::broker::usage::save_spend(&h, &spend(|s| s.per_day = Some(0.5))).unwrap();
        refused(gate.admit_at(&ask(1), now, "d"), "spend per day");
    }

    #[test]
    fn an_unpriced_paid_model_is_unknown_not_zero_and_can_be_refused_while_a_cap_applies() {
        let h = paid(spend(|s| {
            s.per_day = Some(1.0);
        }));
        let now = Instant::now();
        let gate = Gate::open(&h);
        let mut want = ask(1);
        want.model = "no-price".into();
        let a = gate.admit_at(&want, now, "d").unwrap();
        gate.release_at(a, &tokens(1_000_000), "d");
        let rec = crate::broker::usage::read_all(&h).unwrap();
        assert_eq!((rec[0].cost_usd, rec[0].cost_source.as_str()), (None, "unknown"));
        gate.admit_at(&want, now, "d").unwrap(); // unknown adds nothing to the day: the cap is not reached
        crate::broker::usage::save_spend(
            &h,
            &spend(|s| {
                s.per_day = Some(1.0);
                s.refuse_unpriced = true;
            }),
        )
        .unwrap();
        let d = gate.admit_at(&want, now, "d").unwrap_err();
        assert!(
            d.reason.contains("no price") && d.class == RunClass::PolicyDenied,
            "{d}"
        );
        gate.admit_at(&ask(1), now, "d").unwrap(); // a priced model still passes
        crate::broker::usage::save_spend(&h, &spend(|s| s.refuse_unpriced = true)).unwrap();
        gate.admit_at(&want, now, "d").unwrap(); // no cap applies, so nothing to count against
    }

    #[test]
    fn free_models_cost_nothing_and_usage_recording_can_be_switched_off() {
        let h = setup(Limits::default());
        let gate = Gate::open(&h);
        let a = gate.admit_at(&ask(1), Instant::now(), "d").unwrap();
        gate.release_at(a, &tokens(500), "d");
        let rec = crate::broker::usage::read_all(&h).unwrap();
        assert_eq!(
            (rec[0].cost_usd, rec[0].cost_source.as_str(), rec[0].input_tokens),
            (Some(0.0), "free", 500)
        );
        crate::broker::usage::save_spend(&h, &spend(|s| s.record_usage = false)).unwrap();
        let a = gate.admit_at(&ask(1), Instant::now(), "d").unwrap();
        gate.release_at(a, &tokens(500), "d");
        assert_eq!(crate::broker::usage::read_all(&h).unwrap().len(), 1);
    }

    #[test]
    fn unreadable_spend_settings_refuse_and_are_left_alone() {
        let h = setup(Limits::default());
        std::fs::write(h.join("broker-spend.json"), b"{ no").unwrap();
        refused(Gate::open(&h).admit_at(&ask(1), Instant::now(), "d"), "cannot be read");
        assert_eq!(std::fs::read(h.join("broker-spend.json")).unwrap(), b"{ no".to_vec());
    }
}
