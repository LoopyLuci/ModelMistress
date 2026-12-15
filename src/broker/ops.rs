//! The `broker.*` operations: the owner's controls for privacy profiles, internet access, free or paid models, and what
//! a provider may see. Every setting here is readable and changeable through the hub API (the GUI calls these).

use mm_agent_core::task::DataClass;
use serde_json::{json, Value};

use super::policy::{self, Defaults, Internet, Locality, Profile, Project, Training};
use crate::engine::{Fail, Result};
use crate::hub::Hub;

fn op(id: &str, summary: &str, mutating: bool, props: Value, required: &[&str]) -> Value {
    json!({"id": id, "group": "broker", "summary": summary, "mutating": mutating, "destructive": false,
           "input_schema": {"type": "object", "properties": props, "required": required, "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let profile = json!({"type": "string", "enum": ["local_only", "trusted", "open"]});
    let internet = json!({"type": "string", "enum": ["none", "allowlist", "read_only_fetch", "open"]});
    let class = json!({"type": "string", "enum": ["public", "working", "confidential", "personal"]});
    vec![
        op("broker.defaults.get", "The hub-wide defaults every project starts from: privacy profile, internet access, paid models, and whether a request with no credentials passes while a sandboxed task runs", false, json!({}), &[]),
        op(
            "broker.defaults.set",
            "Change the hub-wide defaults. Local only is the default profile: only models on the owner's machines see a project. Trusted adds listed providers with zero retention and no training. Open allows any enabled provider, for public data",
            true,
            json!({"profile": profile, "internet": internet, "allow_paid": {"type": "boolean"}, "tokenless_during_runs": {"type": "boolean"}}),
            &[],
        ),
        op("broker.project.list", "Every project with its privacy profile, internet setting and what actually applies after the defaults", false, json!({}), &[]),
        op(
            "broker.project.set",
            "Create a project or change its privacy settings. A field left out stays; `null` for profile, internet or allow_paid goes back to the hub default. A new project lists no providers and no lanes",
            true,
            json!({"id": {"type": "string"}, "data_class": class,
                   "profile": {"type": ["string", "null"], "enum": ["local_only", "trusted", "open", null]},
                   "internet": {"type": ["string", "null"], "enum": ["none", "allowlist", "read_only_fetch", "open", null]},
                   "internet_domains": {"type": "array", "items": {"type": "string"}, "description": "what internet=allowlist reaches"},
                   "allow_paid": {"type": ["boolean", "null"]},
                   "allowed_providers": {"type": "array", "items": {"type": "string"}}}),
            &["id"],
        ),
        op(
            "broker.provider.set",
            "What the broker may do with a provider: switch it on for tasks, mark it free, say where it runs and what it keeps. Anything left out stays. A provider starts off, not free, third party, covering no data",
            true,
            json!({"id": {"type": "string"}, "enabled": {"type": "boolean"}, "free": {"type": "boolean"},
                   "locality": {"type": "string", "enum": ["this_machine", "own_devices", "third_party"]},
                   "max_data_class": {"type": ["string", "null"], "enum": ["public", "working", "confidential", "personal", null]},
                   "trains_on_data": {"type": "string", "enum": ["yes", "no", "unknown"]},
                   "retention_days": {"type": ["integer", "null"], "minimum": 0}}),
            &["id"],
        ),
        op(
            "broker.lane.tools",
            "What a lane's harness may use that the provider runs for it (web search, code execution, remote MCP) for this project and model. All off unless the project's internet setting is open",
            false,
            json!({"project": {"type": "string"}, "provider": {"type": "string"}, "model": {"type": "string"}}),
            &["project", "provider", "model"],
        ),
    ]
}

fn field<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<Option<T>> {
    match a.get(k) {
        None => Ok(None),
        Some(v) => serde_json::from_value(v.clone())
            .map(Some)
            .map_err(|_| Fail::invalid(format!("{k} has a value that is not allowed"))),
    }
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| Fail::invalid(format!("{k} is needed")))
}

fn describe(home: &std::path::Path, p: &Project) -> Value {
    json!({
        "id": p.id, "data_class": p.data_class,
        "profile": p.profile, "internet": p.internet, "internet_domains": p.internet_domains, "allow_paid": p.allow_paid,
        "allowed_providers": p.allowed_providers,
        "effective": {
            "profile": p.profile.unwrap_or(policy::defaults_or_strict(home).profile),
            "internet": policy::effective_internet(home, &p.id, p.data_class),
            "allow_paid": p.allow_paid.unwrap_or(policy::defaults_or_strict(home).allow_paid),
        },
    })
}

pub fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value> {
    let home = &hub.engine.home;
    match id {
        "broker.defaults.get" => Ok(json!(policy::defaults(home)?)),
        "broker.defaults.set" => {
            let mut d: Defaults = policy::defaults(home)?;
            if let Some(v) = field::<Profile>(a, "profile")? {
                d.profile = v;
            }
            if let Some(v) = field::<Internet>(a, "internet")? {
                d.internet = v;
            }
            if let Some(v) = field::<bool>(a, "allow_paid")? {
                d.allow_paid = v;
            }
            if let Some(v) = field::<bool>(a, "tokenless_during_runs")? {
                d.tokenless_during_runs = v;
            }
            policy::save_defaults(home, &d)?;
            Ok(json!(d))
        }
        "broker.project.list" => {
            let all = policy::projects(home)?;
            Ok(json!({"projects": all.iter().map(|p| describe(home, p)).collect::<Vec<_>>()}))
        }
        "broker.project.set" => {
            let pid = text(a, "id")?;
            let old = policy::projects(home)?.into_iter().find(|p| p.id == pid);
            let mut p = match old {
                Some(p) => p,
                None => Project::new(
                    pid,
                    field::<DataClass>(a, "data_class")?
                        .ok_or_else(|| Fail::invalid("a new project needs a data_class"))?,
                ),
            };
            if let Some(v) = field::<DataClass>(a, "data_class")? {
                p.data_class = v;
            }
            if a.get("profile").is_some() {
                p.profile = field::<Option<Profile>>(a, "profile")?.flatten();
            }
            if a.get("internet").is_some() {
                p.internet = field::<Option<Internet>>(a, "internet")?.flatten();
            }
            if a.get("allow_paid").is_some() {
                p.allow_paid = field::<Option<bool>>(a, "allow_paid")?.flatten();
            }
            if let Some(v) = field(a, "internet_domains")? {
                p.internet_domains = v;
            }
            if let Some(v) = field(a, "allowed_providers")? {
                p.allowed_providers = v;
            }
            policy::save_project(home, p.clone())?;
            Ok(describe(home, &p))
        }
        "broker.provider.set" => {
            let pid = text(a, "id")?;
            let state = crate::cloud::load(home);
            let mut r = state
                .provider(pid)
                .ok_or_else(|| Fail::not_found(format!("no provider \"{pid}\"")))?
                .broker
                .clone();
            if let Some(v) = field::<bool>(a, "enabled")? {
                r.enabled = v;
            }
            if let Some(v) = field::<bool>(a, "free")? {
                r.free = v;
            }
            if let Some(v) = field::<Locality>(a, "locality")? {
                r.locality = v;
            }
            if a.get("max_data_class").is_some() {
                r.policy.max_data_class = field::<Option<DataClass>>(a, "max_data_class")?.flatten();
            }
            if let Some(v) = field::<Training>(a, "trains_on_data")? {
                r.policy.trains_on_data = v;
            }
            if a.get("retention_days").is_some() {
                r.policy.retention_days = field::<Option<u32>>(a, "retention_days")?.flatten();
            }
            crate::cloud::set_record(home, pid, r.clone())?;
            Ok(json!(r))
        }
        "broker.lane.tools" => Ok(json!(policy::lane_tools(
            home,
            text(a, "project")?,
            text(a, "provider")?,
            text(a, "model")?
        ))),
        _ => Err(Fail::not_found(format!("no operation {id}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::policy::Record;
    use crate::broker::testing::{home, provider};
    use crate::engine::{Engine, Settings};

    fn hub(h: &crate::testing::TestDir) -> Hub {
        Hub::new(
            Engine::new(h.to_path_buf(), Settings::default()),
            crate::hub::new_token(),
        )
    }

    #[test]
    fn every_setting_can_be_read_and_changed_and_a_bad_value_changes_nothing() {
        let h = home();
        let hub = hub(&h);
        let get = || call(&hub, "broker.defaults.get", &json!({})).unwrap();
        assert_eq!(get()["profile"], "local_only");
        assert_eq!(get()["internet"], "none");
        assert_eq!(get()["allow_paid"], false);
        assert_eq!(get()["tokenless_during_runs"], false);
        call(
            &hub,
            "broker.defaults.set",
            &json!({"profile": "trusted", "internet": "allowlist", "allow_paid": true, "tokenless_during_runs": true}),
        )
        .unwrap();
        let now = get();
        assert_eq!(
            (&now["profile"], &now["internet"], &now["allow_paid"]),
            (&json!("trusted"), &json!("allowlist"), &json!(true))
        );
        let bad = call(&hub, "broker.defaults.set", &json!({"profile": "everything"}));
        assert!(bad.is_err());
        assert_eq!(get()["profile"], "trusted");
        let bad = call(
            &hub,
            "broker.defaults.set",
            &json!({"internet": "open", "allow_paid": "yes"}),
        );
        assert!(bad.is_err());
        assert_eq!(get()["internet"], "allowlist", "nothing is half applied");
    }

    #[test]
    fn a_project_overrides_the_defaults_and_null_goes_back_to_them() {
        let h = home();
        let hub = hub(&h);
        assert!(
            call(&hub, "broker.project.set", &json!({"id": "repo"})).is_err(),
            "a new project needs a class"
        );
        let made = call(
            &hub,
            "broker.project.set",
            &json!({"id": "repo", "data_class": "public"}),
        )
        .unwrap();
        assert_eq!(made["effective"]["profile"], "local_only");
        assert_eq!(made["effective"]["internet"], "none");
        let set = call(&hub, "broker.project.set", &json!({"id": "repo", "profile": "open", "internet": "read_only_fetch", "internet_domains": ["docs.example"], "allow_paid": true})).unwrap();
        assert_eq!(set["effective"]["profile"], "open");
        assert_eq!(set["effective"]["internet"], "read_only_fetch");
        let back = call(
            &hub,
            "broker.project.set",
            &json!({"id": "repo", "profile": null, "internet": null, "allow_paid": null}),
        )
        .unwrap();
        assert_eq!(back["profile"], Value::Null);
        assert_eq!(back["effective"]["internet"], "none");
        assert_eq!(back["internet_domains"], json!(["docs.example"]), "left out stays");
        // the project's class cuts a private project's internet back
        call(
            &hub,
            "broker.project.set",
            &json!({"id": "repo", "data_class": "working", "profile": "open", "internet": "open"}),
        )
        .unwrap();
        let list = call(&hub, "broker.project.list", &json!({})).unwrap();
        assert_eq!(list["projects"][0]["effective"]["internet"], "none");
        assert!(call(&hub, "broker.project.set", &json!({"id": "repo", "profile": "weird"})).is_err());
    }

    #[test]
    fn a_provider_starts_off_and_not_free_and_its_settings_can_be_set() {
        let h = home();
        let hub = hub(&h);
        provider(&h, "p", "https://api.example/v1", Record::default());
        let r = call(&hub, "broker.provider.set", &json!({"id": "p", "enabled": true, "free": true, "max_data_class": "public", "retention_days": 0, "trains_on_data": "no", "locality": "own_devices"})).unwrap();
        assert_eq!((r["enabled"].clone(), r["free"].clone()), (json!(true), json!(true)));
        let rec = crate::cloud::load(&h).provider("p").unwrap().broker.clone();
        assert_eq!(rec.policy.retention_days, Some(0));
        assert_eq!(rec.locality, Locality::OwnDevices);
        let off = call(
            &hub,
            "broker.provider.set",
            &json!({"id": "p", "max_data_class": null, "free": false}),
        )
        .unwrap();
        assert_eq!(off["policy"]["max_data_class"], Value::Null);
        assert!(call(&hub, "broker.provider.set", &json!({"id": "nobody", "enabled": true})).is_err());
        assert!(call(&hub, "broker.provider.set", &json!({"id": "p", "locality": "mars"})).is_err());
    }

    #[test]
    fn the_lane_tools_operation_says_everything_is_off_by_default() {
        let h = home();
        let hub = hub(&h);
        provider(&h, "far", "https://api.example/v1", Record::default());
        call(
            &hub,
            "broker.project.set",
            &json!({"id": "repo", "data_class": "public", "profile": "open"}),
        )
        .unwrap();
        let ask = json!({"project": "repo", "provider": "far", "model": "m"});
        let off = call(&hub, "broker.lane.tools", &ask).unwrap();
        assert_eq!(
            off,
            json!({"hosted_web_search": false, "hosted_code_execution": false, "hosted_mcp": false})
        );
        call(&hub, "broker.project.set", &json!({"id": "repo", "internet": "open"})).unwrap();
        assert_eq!(
            call(&hub, "broker.lane.tools", &ask).unwrap()["hosted_web_search"],
            true
        );
    }
}
