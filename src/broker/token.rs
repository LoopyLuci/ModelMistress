//! Run tokens: the only credential a sandbox gets (design 4.2). `hosting::Keys` holds them as a kind of key of their
//! own: random, kept only as a hash and only in memory (a restarted hub knows none), good from this machine only,
//! expiring with the attempt, bound to one task, project, provider and model set, with its own budgets. A run token is
//! never a peer key and a peer key is never a run token.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use mm_agent_core::class::RunClass;
use parking_lot::Mutex;

use crate::hosting::hash_of;

/// What a token is good for. An empty model set or a zero budget is refused.
#[derive(Debug, Clone)]
pub struct Grant {
    pub task_id: String,
    pub project: String,
    pub provider: String,
    /// Exact model names.
    pub models: Vec<String>,
    pub max_requests: u32,
    pub max_tokens: u64,
    pub ttl: Duration,
}

struct Live {
    id: String,
    grant: Grant,
    expires: Instant,
    requests: u32,
    tokens: u64,
}

/// An admitted use of a token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunUse {
    pub id: String,
    pub task_id: String,
    pub project: String,
}

/// Why a token was refused. No variant carries the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("not a run token")]
    Unknown,
    #[error("the run token has expired")]
    Expired,
    #[error("run tokens work from this machine only")]
    NotLoopback,
    #[error("the run token is not for this provider and model")]
    OutOfScope,
    #[error("the run token's budget is spent")]
    BudgetSpent,
}

impl Refused {
    pub fn class(self) -> RunClass {
        match self {
            Self::Unknown | Self::Expired => RunClass::Auth,
            Self::NotLoopback | Self::OutOfScope => RunClass::PolicyDenied,
            Self::BudgetSpent => RunClass::Quota,
        }
    }
}

#[derive(Default)]
pub struct RunTokens {
    /// By the SHA-256 of the secret.
    live: Mutex<HashMap<String, Live>>,
}

impl RunTokens {
    /// A new token: its id and the secret, which is not kept.
    pub fn mint(&self, grant: Grant) -> Result<(String, String), String> {
        if [&grant.task_id, &grant.project, &grant.provider]
            .iter()
            .any(|s| s.trim().is_empty())
            || grant.models.is_empty()
            || grant.max_requests == 0
            || grant.max_tokens == 0
            || grant.ttl.is_zero()
        {
            return Err("a run token needs a task, project, provider, models, budgets and a lifetime".into());
        }
        let now = Instant::now();
        let expires = now.checked_add(grant.ttl).ok_or("the lifetime is too long")?;
        let secret = format!("mmr_{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
        let id = uuid::Uuid::new_v4().simple().to_string();
        let mut live = self.live.lock();
        live.retain(|_, t| t.expires > now);
        live.insert(
            hash_of(&secret),
            Live {
                id: id.clone(),
                grant,
                expires,
                requests: 0,
                tokens: 0,
            },
        );
        Ok((id, secret))
    }

    /// Check a presented token for one request to `model` of `provider` from `from`; an admitted one is counted.
    pub fn check(&self, secret: &str, from: IpAddr, provider: &str, model: &str) -> Result<RunUse, Refused> {
        let mut live = self.live.lock();
        let token = live.get_mut(&hash_of(secret)).ok_or(Refused::Unknown)?;
        if !from.to_canonical().is_loopback() {
            return Err(Refused::NotLoopback);
        }
        if Instant::now() >= token.expires {
            return Err(Refused::Expired);
        }
        if token.grant.provider != provider || !token.grant.models.iter().any(|m| m == model) {
            return Err(Refused::OutOfScope);
        }
        if token.requests >= token.grant.max_requests || token.tokens >= token.grant.max_tokens {
            return Err(Refused::BudgetSpent);
        }
        token.requests += 1;
        Ok(RunUse {
            id: token.id.clone(),
            task_id: token.grant.task_id.clone(),
            project: token.grant.project.clone(),
        })
    }

    /// Count the tokens a request used against the budget.
    pub fn spend(&self, id: &str, tokens: u64) {
        if let Some(t) = self.live.lock().values_mut().find(|t| t.id == id) {
            t.tokens = t.tokens.saturating_add(tokens);
        }
    }

    /// Whether any token still works: a sandboxed task is running.
    pub fn any_live(&self) -> bool {
        let now = Instant::now();
        self.live.lock().values().any(|t| t.expires > now)
    }

    /// The attempt ended: its token stops working.
    pub fn end(&self, id: &str) {
        self.live.lock().retain(|_, t| t.id != id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hosting::{Keys, Quotas, Verdict};

    const HERE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    fn grant() -> Grant {
        Grant {
            task_id: "t".into(),
            project: "repo".into(),
            provider: "p".into(),
            models: vec!["m".into()],
            max_requests: 2,
            max_tokens: 100,
            ttl: Duration::from_secs(60),
        }
    }

    #[test]
    fn a_token_is_bound_to_this_machine_its_provider_and_its_models() {
        let runs = RunTokens::default();
        let (_, secret) = runs.mint(grant()).unwrap();
        let lan: IpAddr = "192.0.2.7".parse().unwrap();
        assert_eq!(runs.check(&secret, lan, "p", "m"), Err(Refused::NotLoopback));
        assert_eq!(runs.check(&secret, HERE, "q", "m"), Err(Refused::OutOfScope));
        assert_eq!(runs.check(&secret, HERE, "p", "n"), Err(Refused::OutOfScope));
        assert_eq!(runs.check("mmr_guess", HERE, "p", "m"), Err(Refused::Unknown));
        for from in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
            let (_, s) = runs.mint(grant()).unwrap();
            let used = runs.check(&s, from.parse().unwrap(), "p", "m").unwrap();
            assert_eq!((used.task_id.as_str(), used.project.as_str()), ("t", "repo"));
        }
    }

    #[test]
    fn budgets_end_and_expiry_stop_a_token() {
        let runs = RunTokens::default();
        let (_, secret) = runs.mint(grant()).unwrap();
        runs.check(&secret, HERE, "p", "m").unwrap();
        runs.check(&secret, HERE, "p", "m").unwrap();
        assert_eq!(runs.check(&secret, HERE, "p", "m"), Err(Refused::BudgetSpent));
        let (id, secret) = runs.mint(grant()).unwrap();
        runs.spend(&id, 100);
        assert_eq!(runs.check(&secret, HERE, "p", "m"), Err(Refused::BudgetSpent));
        runs.end(&id);
        assert_eq!(runs.check(&secret, HERE, "p", "m"), Err(Refused::Unknown));
        let mut short = grant();
        short.ttl = Duration::from_nanos(1);
        let (_, secret) = runs.mint(short).unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(runs.check(&secret, HERE, "p", "m"), Err(Refused::Expired));
        assert_eq!(Refused::Expired.class(), RunClass::Auth);
        assert_eq!(Refused::BudgetSpent.class(), RunClass::Quota);
    }

    #[test]
    fn an_empty_grant_is_refused() {
        let runs = RunTokens::default();
        for broken in [
            Grant {
                models: vec![],
                ..grant()
            },
            Grant {
                max_requests: 0,
                ..grant()
            },
            Grant {
                max_tokens: 0,
                ..grant()
            },
            Grant {
                ttl: Duration::ZERO,
                ..grant()
            },
            Grant {
                project: " ".into(),
                ..grant()
            },
        ] {
            assert!(runs.mint(broken).is_err());
        }
    }

    #[test]
    fn run_tokens_and_peer_keys_are_different_kinds_and_neither_is_written() {
        let home = crate::testing::TestDir::lazy("mm-runs");
        let keys = Keys::open(&home);
        let (_, peer) = keys.create("ann", Quotas::default(), vec![], "hub").unwrap();
        let (_, run) = keys.runs.mint(grant()).unwrap();
        assert!(matches!(keys.check(&run), Verdict::Unknown));
        assert!(!keys.knows(&run));
        assert_eq!(keys.runs.check(&peer, HERE, "p", "m"), Err(Refused::Unknown));
        assert_eq!((keys.active(), keys.list().len()), (1, 1));
        let file = std::fs::read_to_string(home.join("keys.json")).unwrap();
        assert!(!file.contains(&run) && !file.contains(&hash_of(&run)));
        assert!(Keys::open(&home).runs.check(&run, HERE, "p", "m").is_err());
    }
}
