//! Which provider may see which project's data (design 4.3).
//!
//! Everything is denied until the owner allows it. A provider's record (kept with the provider in `providers.json`)
//! starts switched off and covers no data class; a project (`<home>/projects.json`) starts with no providers and no
//! lanes. A call needs all of: a project record, an enabled provider the project lists, a `max_data_class` that covers
//! the data, and, in privacy mode, a model that is not `third_party`. A file that cannot be read allows nothing.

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
    if !project.allowed_providers.contains(provider) {
        return Err(format!(
            "project \"{project_id}\" does not allow provider \"{provider}\""
        ));
    }
    let state = crate::cloud::load(home);
    let found = state
        .provider(provider)
        .ok_or_else(|| format!("there is no provider \"{provider}\""))?;
    if !found.broker.enabled {
        return Err(format!("provider \"{provider}\" is not enabled for tasks"));
    }
    let data = data_class.max(project.data_class);
    if found.broker.policy.max_data_class.is_none_or(|max| max < data) {
        return Err(format!("provider \"{provider}\" may not see data of this class"));
    }
    if privacy && locality(found, model) == Locality::ThirdParty {
        return Err(format!("privacy mode refuses the third-party model \"{model}\""));
    }
    Ok(())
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
        save_project(&h, project).unwrap();
        assert!(ask(false).unwrap_err().contains("no provider"));
        provider(&h, "p", "https://api.example/v1", Record::default());
        assert!(ask(false).unwrap_err().contains("not enabled"));
        let mut record = Record {
            enabled: true,
            ..Record::default()
        };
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
}
