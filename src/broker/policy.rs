//! Which provider may see which project's data (design 4.3).
//!
//! Everything is denied until the owner allows it. A provider's record (kept with the provider in `providers.json`)
//! starts switched off and covers no data class; a project (`<home>/projects.json`) starts with no providers and no
//! lanes. A call needs a project record and an enabled provider, and then the project's privacy profile decides:
//!
//! - a model on this machine or the owner's own devices may see every project, listed or not, because nothing leaves
//!   (the call is pinned to those addresses and a task with private context has no outbound network);
//! - `local_only` (the default) refuses every other model;
//! - `trusted` also allows providers the project lists whose `max_data_class` covers the data, with zero retention
//!   and no training on it;
//! - `open` allows any enabled provider, for public data only.
//!
//! A model that is not on the owner's machines is also refused unless it is free (`Record::free`) or the project allows
//! paid use, and in privacy mode it is always refused. Internet access is its own setting ([`Internet`]) and never
//! reaches private data. A file that cannot be read allows nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mm_agent_core::task::DataClass;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::limits::Limits;
use crate::cloud::{read_json, write_json, Provider};
use crate::engine::{Fail, Result};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    #[default]
    Cloud,
    LocalEngine,
    LocalServer,
    Peer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    OpenaiChat,
    OpenaiResponses,
    AnthropicMessages,
}

/// Where a model's data goes. Unknown is `third_party`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Locality {
    ThisMachine,
    OwnDevices,
    #[default]
    ThirdParty,
}

/// Which models may see a project (owner decision: local only is the default).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// Models on the owner's own machines.
    #[default]
    LocalOnly,
    /// Plus providers the project lists, with zero retention and no training.
    Trusted,
    /// Any enabled provider, free tiers included; public data only.
    Open,
}

/// What a task's sandbox may reach on the internet. The sandbox never connects itself: this is what the broker does for it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Internet {
    #[default]
    None,
    /// Only the project's listed domains.
    Allowlist,
    /// Read-only fetches made by the broker, each logged.
    ReadOnlyFetch,
    /// Anything, including provider-hosted web search. Public context only.
    Open,
}

/// The hub-wide defaults a project starts from. A project's own setting wins. Unreadable: the strictest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Defaults {
    pub profile: Profile,
    pub internet: Internet,
    /// Whether a model that is neither local nor free may be used.
    pub allow_paid: bool,
    /// Whether a request with no credentials (`allow_loopback_no_token`) still passes while a sandboxed task runs. Off:
    /// a sandbox that drops its run token is refused, not treated as the owner.
    pub tokenless_during_runs: bool,
}

impl Default for Defaults {
    fn default() -> Self {
        Self {
            profile: Profile::LocalOnly,
            internet: Internet::None,
            allow_paid: false,
            tokenless_during_runs: false,
        }
    }
}

fn defaults_path(home: &Path) -> PathBuf {
    home.join("broker-defaults.json")
}

pub fn defaults(home: &Path) -> Result<Defaults> {
    read_json(&defaults_path(home))
}

/// The defaults, or the strictest ones when the file cannot be read.
pub fn defaults_or_strict(home: &Path) -> Defaults {
    defaults(home).unwrap_or_default()
}

pub fn save_defaults(home: &Path, d: &Defaults) -> Result<()> {
    let _one = WRITE.lock();
    write_json(&defaults_path(home), d, false)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Training {
    Yes,
    No,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    /// `None`: no project data at all.
    pub max_data_class: Option<DataClass>,
    pub trains_on_data: Training,
    pub retention_days: Option<u32>,
    pub region: Option<String>,
    pub note: String,
}

/// What the broker knows about a provider beyond what the hub's own chat needs. The default allows nothing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    /// Whether the broker may use this provider for tasks. The hub's chat does not ask.
    pub enabled: bool,
    /// Whether using it costs nothing (a free tier). A paid model needs the project's say-so.
    pub free: bool,
    pub host_kind: HostKind,
    /// Empty means `openai_chat`.
    pub protocols: Vec<Protocol>,
    pub locality: Locality,
    /// Models whose locality differs from the provider's.
    pub model_locality: BTreeMap<String, Locality>,
    pub policy: Policy,
    pub limits: Limits,
}

impl Record {
    pub fn protocols(&self) -> Vec<Protocol> {
        match self.protocols.is_empty() {
            true => vec![Protocol::OpenaiChat],
            false => self.protocols.clone(),
        }
    }
}

/// Where `model` of this provider runs. An Ollama cloud model is `third_party` although its server is local, and an
/// address that is not this machine cannot be `this_machine`.
pub fn locality(provider: &Provider, model: &str) -> Locality {
    let name = model.to_ascii_lowercase();
    if name.ends_with(":cloud") || name.ends_with("-cloud") {
        return Locality::ThirdParty;
    }
    let record = &provider.broker;
    let said = record.model_locality.get(model).copied().unwrap_or(record.locality);
    let loopback = reqwest::Url::parse(&provider.base_url)
        .is_ok_and(|u| matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")));
    match said {
        Locality::ThisMachine if !loopback => Locality::ThirdParty,
        other => other,
    }
}

/// A repository and what may happen to it (design 4.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// The repository identity.
    pub id: String,
    pub data_class: DataClass,
    #[serde(default)]
    pub allowed_providers: BTreeSet<String>,
    #[serde(default)]
    pub allowed_lanes: BTreeSet<String>,
    /// Lanes that may use their own subscription sign-in for this project. Off unless named here.
    #[serde(default)]
    pub own_login_lanes: BTreeSet<String>,
    #[serde(default)]
    pub may_write: bool,
    #[serde(default)]
    pub open_pr: bool,
    /// `None`: the hub default.
    #[serde(default)]
    pub profile: Option<Profile>,
    /// `None`: the hub default.
    #[serde(default)]
    pub internet: Option<Internet>,
    /// The domains `internet = allowlist` reaches.
    #[serde(default)]
    pub internet_domains: BTreeSet<String>,
    /// `None`: the hub default.
    #[serde(default)]
    pub allow_paid: Option<bool>,
}

impl Project {
    /// A project that nothing may see yet.
    pub fn new(id: &str, data_class: DataClass) -> Self {
        Self {
            id: id.to_string(),
            data_class,
            allowed_providers: BTreeSet::new(),
            allowed_lanes: BTreeSet::new(),
            own_login_lanes: BTreeSet::new(),
            may_write: false,
            open_pr: false,
            profile: None,
            internet: None,
            internet_domains: BTreeSet::new(),
            allow_paid: None,
        }
    }
}

static WRITE: Mutex<()> = Mutex::new(());

fn path(home: &Path) -> PathBuf {
    home.join("projects.json")
}

pub fn projects(home: &Path) -> Result<Vec<Project>> {
    read_json(&path(home))
}

/// Change the projects. An unreadable file is an error, so it is never overwritten.
fn update(home: &Path, f: impl FnOnce(&mut Vec<Project>)) -> Result<()> {
    let _one = WRITE.lock();
    let mut all = projects(home)?;
    f(&mut all);
    write_json(&path(home), &all, false)
}

/// Add a project, or replace the one with the same id.
pub fn save_project(home: &Path, project: Project) -> Result<()> {
    if project.id.trim().is_empty() {
        return Err(Fail::invalid("a project needs an id"));
    }
    update(home, |all| match all.iter_mut().find(|p| p.id == project.id) {
        Some(p) => *p = project,
        None => all.push(project),
    })
}

pub fn remove_project(home: &Path, id: &str) -> Result<()> {
    update(home, |all| all.retain(|p| p.id != id))
}

/// Take a provider off every project: it was removed or moved, so the owner's yes was for something else.
pub(crate) fn forget_provider(home: &Path, provider: &str) -> Result<()> {
    if !path(home).exists() {
        return Ok(());
    }
    update(home, |all| {
        for p in all {
            p.allowed_providers.remove(provider);
        }
    })
}

fn project(home: &Path, id: &str) -> std::result::Result<Project, String> {
    projects(home)
        .map_err(|_| "the project records cannot be read".to_string())?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| format!("project \"{id}\" has no record, so nothing may see it"))
}

/// The project's profile with the hub default behind it.
fn profile_of(project: &Project, defaults: &Defaults) -> Profile {
    project.profile.unwrap_or(defaults.profile)
}

/// May `model` of `provider` see data of this project? `data_class` is what the task claims; the stricter of it and the
/// project's counts. `privacy` is privacy mode. The error says why not; it is a `policy_denied`, never retried.
pub fn check(
    home: &Path,
    project_id: &str,
    provider: &str,
    model: &str,
    data_class: DataClass,
    privacy: bool,
) -> std::result::Result<(), String> {
    let project = project(home, project_id)?;
    let defaults = defaults(home).map_err(|_| "the broker defaults cannot be read".to_string())?;
    let state = crate::cloud::load(home);
    let listed = project.allowed_providers.contains(provider);
    let Some(found) = state.provider(provider) else {
        return Err(match listed {
            true => format!("there is no provider \"{provider}\""),
            false => format!("project \"{project_id}\" does not allow provider \"{provider}\""),
        });
    };
    if !found.broker.enabled {
        return Err(format!("provider \"{provider}\" is not enabled for tasks"));
    }
    // a model on the owner's own machines may see every project: nothing leaves
    if locality(found, model) != Locality::ThirdParty {
        return Ok(());
    }
    if privacy {
        return Err(format!("privacy mode refuses the third-party model \"{model}\""));
    }
    let data = data_class.max(project.data_class);
    let profile = profile_of(&project, &defaults);
    match profile {
        Profile::LocalOnly => {
            return Err(format!(
                "project \"{project_id}\" is local only, so the third-party model \"{model}\" may not see it"
            ))
        }
        Profile::Trusted => {
            if !listed {
                return Err(format!(
                    "project \"{project_id}\" does not allow provider \"{provider}\""
                ));
            }
            if found.broker.policy.max_data_class.is_none_or(|max| max < data) {
                return Err(format!("provider \"{provider}\" may not see data of this class"));
            }
            let policy = &found.broker.policy;
            if policy.retention_days != Some(0) || policy.trains_on_data != Training::No {
                return Err(format!(
                    "provider \"{provider}\" is not known to keep nothing and not train on it, which a trusted project needs"
                ));
            }
        }
        Profile::Open => {
            if data > DataClass::Public {
                return Err(format!(
                    "project \"{project_id}\" is open, which is for public data only"
                ));
            }
            if found.broker.policy.max_data_class.is_none() {
                return Err(format!("provider \"{provider}\" may not see data of this class"));
            }
        }
    }
    if !found.broker.free && !project.allow_paid.unwrap_or(defaults.allow_paid) {
        return Err(format!(
            "provider \"{provider}\" is not marked free and the project does not allow paid models"
        ));
    }
    Ok(())
}

/// What the sandbox of a task on this project may reach: the project's setting, cut back to none when the data would
/// leave. Private data under a local-only profile has no outbound network, and `open` is for public context only.
pub fn effective_internet(home: &Path, project_id: &str, data_class: DataClass) -> Internet {
    let (Ok(project), Ok(defaults)) = (project(home, project_id), defaults(home)) else {
        return Internet::None;
    };
    let level = project.internet.unwrap_or(defaults.internet);
    let data = data_class.max(project.data_class);
    match level {
        Internet::None => Internet::None,
        _ if profile_of(&project, &defaults) == Profile::LocalOnly && data > DataClass::Public => Internet::None,
        Internet::Open if data > DataClass::Public => Internet::None,
        other => other,
    }
}

/// The domains an allow-listed project reaches (empty unless the effective setting is `allowlist`).
pub fn allowed_domains(home: &Path, project_id: &str, data_class: DataClass) -> BTreeSet<String> {
    match (
        effective_internet(home, project_id, data_class),
        project(home, project_id),
    ) {
        (Internet::Allowlist, Ok(p)) => p.internet_domains,
        _ => BTreeSet::new(),
    }
}

/// What a lane's harness may use that the provider runs for it. Lane configs are built from this: everything is off
/// unless the internet setting allows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LaneTools {
    pub hosted_web_search: bool,
    /// Provider-hosted code execution, remote MCP and stored files are never allowed from a sandbox.
    pub hosted_code_execution: bool,
    pub hosted_mcp: bool,
}

/// Provider-hosted web search is allowed only when the effective internet setting is `open` and the model is not one
/// of the owner's own (a local model never sends data outbound).
pub fn lane_tools(home: &Path, project_id: &str, provider: &str, model: &str) -> LaneTools {
    let third_party = crate::cloud::load(home)
        .provider(provider)
        .is_some_and(|p| locality(p, model) == Locality::ThirdParty);
    LaneTools {
        hosted_web_search: third_party && effective_internet(home, project_id, DataClass::Public) == Internet::Open,
        hosted_code_execution: false,
        hosted_mcp: false,
    }
}

/// May this lane work on the project? With `own_login` the lane signs in itself, which the project has to allow by name,
/// and which privacy mode refuses because it reaches a third party.
pub fn check_lane(
    home: &Path,
    project_id: &str,
    lane: &str,
    own_login: bool,
    privacy: bool,
) -> std::result::Result<(), String> {
    let project = project(home, project_id)?;
    if !project.allowed_lanes.contains(lane) {
        return Err(format!("project \"{project_id}\" does not allow lane \"{lane}\""));
    }
    if own_login && (privacy || !project.own_login_lanes.contains(lane)) {
        return Err(format!("lane \"{lane}\" may not use its own sign-in here"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::testing::{allow, home, provider};
    use serde_json::json;

    #[test]
    fn everything_is_denied_until_the_owner_allows_it() {
        let h = home();
        let ask = |privacy| check(&h, "repo", "p", "m", DataClass::Working, privacy);
        assert!(ask(false).unwrap_err().contains("no record"));
        save_project(&h, Project::new("repo", DataClass::Working)).unwrap();
        assert!(ask(false).unwrap_err().contains("does not allow provider"));
        let mut project = Project::new("repo", DataClass::Working);
        project.allowed_providers.insert("p".into());
        project.profile = Some(Profile::Trusted);
        save_project(&h, project).unwrap();
        assert!(ask(false).unwrap_err().contains("no provider"));
        provider(&h, "p", "https://api.example/v1", Record::default());
        assert!(ask(false).unwrap_err().contains("not enabled"));
        let mut record = Record {
            enabled: true,
            free: true,
            ..Record::default()
        };
        record.policy.retention_days = Some(0);
        record.policy.trains_on_data = Training::No;
        crate::cloud::set_record(&h, "p", record.clone()).unwrap();
        assert!(ask(false).unwrap_err().contains("class"), "no data class covered");
        record.policy.max_data_class = Some(DataClass::Public);
        crate::cloud::set_record(&h, "p", record.clone()).unwrap();
        assert!(ask(false).unwrap_err().contains("class"));
        record.policy.max_data_class = Some(DataClass::Working);
        crate::cloud::set_record(&h, "p", record).unwrap();
        ask(false).unwrap();
        assert!(ask(true).unwrap_err().contains("privacy"));
        // the task may claim more than the project, never less
        assert!(check(&h, "repo", "p", "m", DataClass::Personal, false).is_err());
        let mut stricter = projects(&h).unwrap().remove(0);
        stricter.data_class = DataClass::Confidential;
        save_project(&h, stricter).unwrap();
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
    }

    #[test]
    fn locality_is_per_model_and_unknown_is_third_party() {
        let h = home();
        let mut record = Record {
            locality: Locality::ThisMachine,
            ..Record::default()
        };
        record.model_locality.insert("far".into(), Locality::ThirdParty);
        provider(&h, "here", "http://127.0.0.1:1/v1", record.clone());
        provider(&h, "lan", "https://box.example/v1", record);
        provider(&h, "new", "http://127.0.0.1:2/v1", Record::default());
        let state = crate::cloud::load(&h);
        let at = |p: &str, m: &str| locality(state.provider(p).unwrap(), m);
        assert_eq!(at("here", "qwen3:8b"), Locality::ThisMachine);
        assert_eq!(at("here", "far"), Locality::ThirdParty);
        assert_eq!(at("here", "big:120b-cloud"), Locality::ThirdParty);
        assert_eq!(at("here", "kimi:cloud"), Locality::ThirdParty);
        assert_eq!(at("lan", "qwen3:8b"), Locality::ThirdParty);
        assert_eq!(at("new", "m"), Locality::ThirdParty);
        allow(&h, "repo", "here", DataClass::Confidential);
        check(&h, "repo", "here", "qwen3:8b", DataClass::Confidential, true).unwrap();
        assert!(check(&h, "repo", "here", "kimi:cloud", DataClass::Confidential, true).is_err());
    }

    #[test]
    fn lanes_and_own_sign_in_are_off_until_named() {
        let h = home();
        let mut project = Project::new("repo", DataClass::Working);
        save_project(&h, project.clone()).unwrap();
        assert!(check_lane(&h, "repo", "claude", false, false).is_err());
        project.allowed_lanes.insert("claude".into());
        save_project(&h, project.clone()).unwrap();
        check_lane(&h, "repo", "claude", false, false).unwrap();
        assert!(check_lane(&h, "repo", "claude", true, false).is_err());
        project.own_login_lanes.insert("claude".into());
        save_project(&h, project).unwrap();
        check_lane(&h, "repo", "claude", true, false).unwrap();
        assert!(check_lane(&h, "repo", "claude", true, true).is_err());
        remove_project(&h, "repo").unwrap();
        assert!(check_lane(&h, "repo", "claude", false, false).is_err());
    }

    #[test]
    fn a_damaged_project_file_allows_nothing_and_is_not_overwritten() {
        let h = home();
        std::fs::create_dir_all(&*h).unwrap();
        std::fs::write(path(&h), b"{ not json").unwrap();
        assert!(check_lane(&h, "repo", "claude", false, false).is_err());
        assert!(save_project(&h, Project::new("repo", DataClass::Public)).is_err());
        assert_eq!(std::fs::read(path(&h)).unwrap(), b"{ not json".to_vec());
    }

    #[tokio::test]
    async fn moving_or_removing_a_provider_withdraws_the_yes() {
        let h = home();
        for id in ["moved", "gone"] {
            provider(&h, id, "https://api.example/v1", Record::default());
            allow(&h, "repo", id, DataClass::Working);
        }
        // a rename keeps the record, a new address does not
        let rename = json!({"id": "moved", "name": "Other"});
        crate::cloud::run(&h, "provider.save", &rename).await.unwrap();
        check(&h, "repo", "moved", "m", DataClass::Working, false).unwrap();
        let mv = json!({"id": "moved", "base_url": "https://elsewhere.example/v1"});
        crate::cloud::run(&h, "provider.save", &mv).await.unwrap();
        assert_eq!(
            crate::cloud::load(&h).provider("moved").unwrap().broker,
            Record::default()
        );
        crate::cloud::run(&h, "provider.remove", &json!({"id": "gone"}))
            .await
            .unwrap();
        let left = projects(&h).unwrap().remove(0).allowed_providers;
        assert!(left.is_empty(), "{left:?}");
    }

    fn enabled(h: &Path, id: &str, f: impl FnOnce(&mut Record)) {
        let mut r = crate::cloud::load(h).provider(id).unwrap().broker.clone();
        r.enabled = true;
        f(&mut r);
        crate::cloud::set_record(h, id, r).unwrap();
    }

    fn project_with(h: &Path, f: impl FnOnce(&mut Project)) {
        let mut p = Project::new("repo", DataClass::Personal);
        f(&mut p);
        save_project(h, p).unwrap();
    }

    #[test]
    fn a_local_model_sees_every_project_without_being_listed() {
        let h = home();
        provider(&h, "here", "http://127.0.0.1:1/v1", Record::default());
        enabled(&h, "here", |r| r.locality = Locality::ThisMachine);
        // the project lists nothing and the provider covers no data class
        project_with(&h, |_| {});
        check(&h, "repo", "here", "m", DataClass::Personal, true).unwrap();
        // the owner's off switch and a missing project record still count
        enabled(&h, "here", |r| r.enabled = false);
        assert!(check(&h, "repo", "here", "m", DataClass::Public, false).is_err());
        enabled(&h, "here", |_| {});
        assert!(check(&h, "other", "here", "m", DataClass::Public, false).is_err());
        // an address that is not this machine is not local, whatever the record says
        provider(&h, "lan", "https://box.example/v1", Record::default());
        enabled(&h, "lan", |r| r.locality = Locality::ThisMachine);
        assert!(check(&h, "repo", "lan", "m", DataClass::Public, false).is_err());
        // an ollama cloud model is not local
        assert!(check(&h, "repo", "here", "big:cloud", DataClass::Public, false).is_err());
    }

    #[test]
    fn local_only_is_the_default_and_refuses_third_parties_even_when_listed() {
        let h = home();
        provider(&h, "p", "https://api.example/v1", Record::default());
        enabled(&h, "p", |r| {
            r.free = true;
            r.policy.max_data_class = Some(DataClass::Personal);
            r.policy.retention_days = Some(0);
            r.policy.trains_on_data = Training::No;
        });
        project_with(&h, |p| {
            p.allowed_providers.insert("p".into());
        });
        let err = check(&h, "repo", "p", "m", DataClass::Public, false).unwrap_err();
        assert!(err.contains("local only"), "{err}");
        // the hub default moves every project that does not override it
        save_defaults(
            &h,
            &Defaults {
                profile: Profile::Trusted,
                ..Defaults::default()
            },
        )
        .unwrap();
        check(&h, "repo", "p", "m", DataClass::Personal, false).unwrap();
        project_with(&h, |p| {
            p.allowed_providers.insert("p".into());
            p.profile = Some(Profile::LocalOnly);
        });
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
    }

    #[test]
    fn trusted_needs_listing_zero_retention_no_training_and_a_covering_class() {
        let h = home();
        provider(&h, "p", "https://api.example/v1", Record::default());
        let ask = || check(&h, "repo", "p", "m", DataClass::Working, false);
        let trusted = |listed: bool| {
            project_with(&h, |p| {
                p.profile = Some(Profile::Trusted);
                if listed {
                    p.allowed_providers.insert("p".into());
                }
            })
        };
        let good = |r: &mut Record| {
            r.free = true;
            r.policy.max_data_class = Some(DataClass::Personal);
            r.policy.retention_days = Some(0);
            r.policy.trains_on_data = Training::No;
        };
        trusted(false);
        enabled(&h, "p", good);
        assert!(ask().unwrap_err().contains("does not allow provider"));
        trusted(true);
        ask().unwrap();
        for (what, spoil) in [
            (
                "retention",
                (|r: &mut Record| r.policy.retention_days = Some(30)) as fn(&mut Record),
            ),
            ("unknown retention", |r| r.policy.retention_days = None),
            ("training", |r| r.policy.trains_on_data = Training::Unknown),
            ("class", |r| r.policy.max_data_class = Some(DataClass::Public)),
        ] {
            enabled(&h, "p", good);
            enabled(&h, "p", spoil);
            assert!(ask().is_err(), "{what}");
        }
    }

    #[test]
    fn open_is_for_public_data_and_needs_no_listing() {
        let h = home();
        provider(&h, "p", "https://api.example/v1", Record::default());
        enabled(&h, "p", |r| {
            r.free = true;
            r.policy.max_data_class = Some(DataClass::Public);
        });
        let open = |class| {
            let mut p = Project::new("repo", class);
            p.profile = Some(Profile::Open);
            save_project(&h, p).unwrap();
        };
        open(DataClass::Public);
        check(&h, "repo", "p", "m", DataClass::Public, false).unwrap();
        assert!(
            check(&h, "repo", "p", "m", DataClass::Public, true).is_err(),
            "privacy mode"
        );
        assert!(
            check(&h, "repo", "p", "m", DataClass::Working, false).is_err(),
            "a task claims more"
        );
        open(DataClass::Working);
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
        open(DataClass::Public);
        enabled(&h, "p", |r| r.enabled = false);
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
        enabled(&h, "p", |r| r.policy.max_data_class = None);
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
    }

    #[test]
    fn a_model_that_is_not_free_needs_the_project_to_allow_paid_use() {
        let h = home();
        provider(&h, "p", "https://api.example/v1", Record::default());
        enabled(&h, "p", |r| r.policy.max_data_class = Some(DataClass::Public));
        let open = |paid: Option<bool>| {
            let mut p = Project::new("repo", DataClass::Public);
            p.profile = Some(Profile::Open);
            p.allow_paid = paid;
            save_project(&h, p).unwrap();
        };
        let ask = || check(&h, "repo", "p", "m", DataClass::Public, false);
        open(None);
        assert!(ask().unwrap_err().contains("free"));
        open(Some(true));
        ask().unwrap();
        open(None);
        save_defaults(
            &h,
            &Defaults {
                allow_paid: true,
                ..Defaults::default()
            },
        )
        .unwrap();
        ask().unwrap();
        open(Some(false));
        assert!(ask().is_err(), "the project's own no beats the default");
    }

    #[test]
    fn internet_is_none_by_default_and_never_reaches_private_data() {
        let h = home();
        let set = |class, profile: Option<Profile>, internet: Option<Internet>| {
            let mut p = Project::new("repo", class);
            p.profile = profile;
            p.internet = internet;
            p.internet_domains.insert("docs.example".into());
            save_project(&h, p).unwrap();
        };
        let got = |class| effective_internet(&h, "repo", class);
        set(DataClass::Public, None, None);
        assert_eq!(got(DataClass::Public), Internet::None);
        assert_eq!(
            effective_internet(&h, "no such project", DataClass::Public),
            Internet::None
        );
        for level in [Internet::Allowlist, Internet::ReadOnlyFetch, Internet::Open] {
            set(DataClass::Public, Some(Profile::Open), Some(level));
            assert_eq!(got(DataClass::Public), level);
            // a task claiming more than the project cuts `open` back, and only `open`
            let more = if level == Internet::Open { Internet::None } else { level };
            assert_eq!(got(DataClass::Working), more, "{level:?}");
        }
        // local only: private context has no outbound network at all
        set(
            DataClass::Working,
            Some(Profile::LocalOnly),
            Some(Internet::ReadOnlyFetch),
        );
        assert_eq!(got(DataClass::Working), Internet::None);
        set(
            DataClass::Public,
            Some(Profile::LocalOnly),
            Some(Internet::ReadOnlyFetch),
        );
        assert_eq!(got(DataClass::Public), Internet::ReadOnlyFetch);
        // trusted may fetch or use a list for private data, but never `open`
        set(DataClass::Working, Some(Profile::Trusted), Some(Internet::Allowlist));
        assert_eq!(got(DataClass::Working), Internet::Allowlist);
        assert_eq!(allowed_domains(&h, "repo", DataClass::Working).len(), 1);
        set(DataClass::Working, Some(Profile::Trusted), Some(Internet::Open));
        assert_eq!(got(DataClass::Working), Internet::None);
        assert!(allowed_domains(&h, "repo", DataClass::Working).is_empty());
        // the hub default applies to a project that says nothing
        save_defaults(
            &h,
            &Defaults {
                internet: Internet::ReadOnlyFetch,
                ..Defaults::default()
            },
        )
        .unwrap();
        set(DataClass::Public, None, None);
        assert_eq!(got(DataClass::Public), Internet::ReadOnlyFetch);
    }

    #[test]
    fn unreadable_defaults_are_the_strictest_and_are_not_overwritten_by_a_read() {
        let h = home();
        provider(&h, "p", "https://api.example/v1", Record::default());
        allow(&h, "repo", "p", DataClass::Public);
        std::fs::write(defaults_path(&h), b"{ nope").unwrap();
        assert!(check(&h, "repo", "p", "m", DataClass::Public, false).is_err());
        assert_eq!(defaults_or_strict(&h), Defaults::default());
        assert_eq!(effective_internet(&h, "repo", DataClass::Public), Internet::None);
        assert_eq!(std::fs::read(defaults_path(&h)).unwrap(), b"{ nope".to_vec());
    }

    #[test]
    fn lane_configs_turn_hosted_tools_off_unless_internet_is_open() {
        let h = home();
        provider(&h, "far", "https://api.example/v1", Record::default());
        provider(&h, "here", "http://127.0.0.1:1/v1", Record::default());
        enabled(&h, "here", |r| r.locality = Locality::ThisMachine);
        let set = |internet: Option<Internet>| {
            let mut p = Project::new("repo", DataClass::Public);
            p.profile = Some(Profile::Open);
            p.internet = internet;
            save_project(&h, p).unwrap();
        };
        let tools = |p: &str| lane_tools(&h, "repo", p, "m");
        set(None);
        assert!(!tools("far").hosted_web_search);
        set(Some(Internet::ReadOnlyFetch));
        assert!(!tools("far").hosted_web_search);
        set(Some(Internet::Open));
        assert!(tools("far").hosted_web_search);
        // a local model never sends anything outbound, and an unknown provider has no tools
        assert!(!tools("here").hosted_web_search);
        assert!(!tools("nobody").hosted_web_search);
        let t = tools("far");
        assert!(!t.hosted_code_execution && !t.hosted_mcp, "never from a sandbox");
    }
}
