//! Choosing the sandbox: the first backend whose probes pass. With none, there is no attempt: no unconfined fallback.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use mm_agent_core::traits::Sandbox;

pub struct Candidate {
    pub sandbox: Box<dyn Sandbox>,
    /// Whether the backend can carry a lane's route to the broker (a relay). One that cannot runs only commands that
    /// need no network.
    pub network: bool,
}

pub struct Selector {
    candidates: Vec<Candidate>,
    cache: Mutex<Option<(usize, Instant)>>,
}

impl Selector {
    pub fn new(candidates: Vec<Candidate>) -> Self {
        Self {
            candidates,
            cache: Mutex::new(None),
        }
    }

    pub fn candidates(&self) -> &[Candidate] {
        &self.candidates
    }

    /// The backend to run on, or what each one said about why not. `cache_for` keeps a passing probe for that long.
    pub async fn pick(&self, needs_network: bool, cache_for: Option<Duration>) -> Result<&dyn Sandbox, String> {
        if let Some(ttl) = cache_for {
            let cached = *self.cache.lock().expect("selector lock");
            if let Some((i, at)) = cached {
                let c = &self.candidates[i];
                if at.elapsed() < ttl && (c.network || !needs_network) {
                    return Ok(c.sandbox.as_ref());
                }
            }
        }
        let mut why = Vec::new();
        for (i, c) in self.candidates.iter().enumerate() {
            if needs_network && !c.network {
                why.push(format!("{}: cannot carry a model route", c.sandbox.backend()));
                continue;
            }
            let report = c.sandbox.probe().await;
            if report.passed() {
                *self.cache.lock().expect("selector lock") = Some((i, Instant::now()));
                return Ok(c.sandbox.as_ref());
            }
            why.push(format!("{}: {}", c.sandbox.backend(), report.detail));
        }
        *self.cache.lock().expect("selector lock") = None;
        if why.is_empty() {
            why.push("no sandbox backend is configured".into());
        }
        Err(why.join("; "))
    }
}
