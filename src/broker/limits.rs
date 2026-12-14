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
        let limits = crate::cloud::load(&self.home)
            .provider(&request.provider)
            .map(|p| p.broker.limits.clone())
            .unwrap_or_default();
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

        let id = uuid::Uuid::new_v4().simple().to_string();
        used.tokens = used.tokens.saturating_add(want);
        window.push_back((now, id.clone(), want));
        state.open.insert(
            id.clone(),
            Open {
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
        let used = state.days.entry(open.provider).or_default();
        used.roll(day);
        // the reservation counts only in the day it was made
        let reserved = if open.day == day { open.tokens } else { 0 };
        used.tokens = used.tokens.saturating_sub(reserved).saturating_add(actual);
        used.spend += usage.cost_usd.filter(|c| c.is_finite() && *c > 0.0).unwrap_or(0.0);
        self.save(state);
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
}
