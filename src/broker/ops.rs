//! The `broker.*` operations: the owner's controls for privacy profiles, internet access, free or paid models, and what
//! a provider may see. Every setting here is readable and changeable through the hub API (the GUI calls these).

use mm_agent_core::task::DataClass;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::policy::{self, Defaults, Internet, Locality, Profile, Project, Training};
use super::usage;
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
        op(
            "broker.usage.query",
            "What calls used and cost, from the usage log (ids, counts and dollars only, never text). Filter by project, provider, model, task and UTC days, and group by task, project, provider, model or day; without a group the latest records are listed. A call with an unknown cost is counted apart, never as zero",
            false,
            json!({"project": {"type": "string"}, "provider": {"type": "string"}, "model": {"type": "string"}, "task": {"type": "string"},
                   "from": {"type": "string", "description": "first UTC day, YYYY-MM-DD"}, "to": {"type": "string", "description": "last UTC day"},
                   "group_by": {"type": "string", "enum": ["task", "project", "provider", "model", "day"]},
                   "limit": {"type": "integer", "minimum": 1, "maximum": 1000}}),
            &[],
        ),
        op("broker.limits.get", "The spend switches and caps in dollars per UTC day (all together, per project, per provider), whether usage is recorded, and whether a paid model with no price is refused while a cap applies", false, json!({}), &[]),
        op(
            "broker.limits.set",
            "Change the spend switches and caps. A cap left out stays; a number sets it and `null` removes it. At the cap the broker refuses new calls with a quota error until the next UTC day. `record_usage` off stops the usage log; `limits_enabled` off stops enforcing the caps",
            true,
            json!({"record_usage": {"type": "boolean"}, "limits_enabled": {"type": "boolean"}, "refuse_unpriced": {"type": "boolean"},
                   "per_day": {"type": ["number", "null"], "minimum": 0},
                   "projects": {"type": "object", "additionalProperties": {"type": ["number", "null"], "minimum": 0}},
                   "providers": {"type": "object", "additionalProperties": {"type": ["number", "null"], "minimum": 0}}}),
            &[],
        ),
        op("broker.prices.get", "The price table: dollars per million tokens, per `provider/model` or per bare model name. A model that is not free and has no price has an unknown cost", false, json!({}), &[]),
        op(
            "broker.prices.set",
            "Set or remove the price of a model. Key is `provider/model` or a bare model name; a price is {input_per_mtok, output_per_mtok, reasoning_per_mtok?}; `null` removes the entry. Free providers and local models cost nothing without a price",
            true,
            json!({"key": {"type": "string"}, "price": {"type": ["object", "null"], "properties": {
                    "input_per_mtok": {"type": "number", "minimum": 0}, "output_per_mtok": {"type": "number", "minimum": 0},
                    "reasoning_per_mtok": {"type": ["number", "null"], "minimum": 0}}, "required": ["input_per_mtok", "output_per_mtok"], "additionalProperties": false}}),
            &["key", "price"],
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
        "broker.usage.query" => {
            let q: usage::Query = serde_json::from_value(a.clone())
                .map_err(|_| Fail::invalid("a filter has a value that is not allowed"))?;
            usage::query(home, &q)
        }
        "broker.limits.get" => Ok(json!(usage::spend(home)?)),
        "broker.limits.set" => {
            let mut s = usage::spend(home)?;
            for (k, slot) in [
                ("record_usage", &mut s.record_usage),
                ("limits_enabled", &mut s.limits_enabled),
                ("refuse_unpriced", &mut s.refuse_unpriced),
            ] {
                if let Some(v) = field::<bool>(a, k)? {
                    *slot = v;
                }
            }
            if a.get("per_day").is_some() {
                s.per_day = field::<Option<f64>>(a, "per_day")?.flatten();
            }
            for (k, map) in [("projects", &mut s.projects), ("providers", &mut s.providers)] {
                if let Some(v) = field::<BTreeMap<String, Option<f64>>>(a, k)? {
                    for (name, cap) in v {
                        match cap {
                            Some(c) => map.insert(name, c),
                            None => map.remove(&name),
                        };
                    }
                }
            }
            s.validate()?;
            usage::save_spend(home, &s)?;
            Ok(json!(s))
        }
        "broker.prices.get" => Ok(json!(usage::prices(home)?)),
        "broker.prices.set" => {
            let key = text(a, "key")?;
            let mut t = usage::prices(home)?;
            match a.get("price") {
                Some(Value::Null) => {
                    t.prices.remove(key);
                }
                Some(v) => {
                    let p: usage::Price = serde_json::from_value(v.clone())
                        .map_err(|_| Fail::invalid("price needs input_per_mtok and output_per_mtok, as numbers"))?;
                    let ok = |x: f64| x.is_finite() && x >= 0.0;
                    if !ok(p.input_per_mtok) || !ok(p.output_per_mtok) || p.reasoning_per_mtok.is_some_and(|r| !ok(r)) {
                        return Err(Fail::invalid("a price is dollars per million tokens, zero or more"));
                    }
                    t.prices.insert(key.to_string(), p);
                }
                None => return Err(Fail::invalid("price is needed (an object, or null to remove)")),
            }
            usage::save_prices(home, &t)?;
            Ok(json!(t))
        }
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

    #[test]
    fn spend_settings_and_prices_can_be_read_changed_and_a_bad_value_changes_nothing() {
        let h = home();
        let hub = hub(&h);
        let get = || call(&hub, "broker.limits.get", &json!({})).unwrap();
        assert_eq!(
            (get()["record_usage"].clone(), get()["limits_enabled"].clone()),
            (json!(true), json!(true))
        );
        assert_eq!(get()["per_day"], Value::Null);
        call(
            &hub,
            "broker.limits.set",
            &json!({"per_day": 5.0, "projects": {"repo": 1.5}, "providers": {"far": 2}, "refuse_unpriced": true}),
        )
        .unwrap();
        assert_eq!(get()["projects"]["repo"], 1.5);
        call(
            &hub,
            "broker.limits.set",
            &json!({"projects": {"repo": null}, "per_day": null, "record_usage": false}),
        )
        .unwrap();
        let now = get();
        assert_eq!((&now["per_day"], &now["record_usage"]), (&Value::Null, &json!(false)));
        assert!(now["projects"].as_object().unwrap().is_empty());
        assert_eq!(now["providers"]["far"], 2.0, "left out stays");
        assert!(call(
            &hub,
            "broker.limits.set",
            &json!({"per_day": -1, "limits_enabled": false})
        )
        .is_err());
        assert!(call(&hub, "broker.limits.set", &json!({"providers": {"far": "lots"}})).is_err());
        assert_eq!(get()["limits_enabled"], true, "nothing is half applied");

        let price = json!({"input_per_mtok": 3, "output_per_mtok": 15});
        call(&hub, "broker.prices.set", &json!({"key": "far/m", "price": price})).unwrap();
        assert_eq!(
            call(&hub, "broker.prices.get", &json!({})).unwrap()["prices"]["far/m"]["output_per_mtok"],
            15.0
        );
        assert!(call(
            &hub,
            "broker.prices.set",
            &json!({"key": "far/m", "price": {"input_per_mtok": -1, "output_per_mtok": 1}})
        )
        .is_err());
        assert!(call(
            &hub,
            "broker.prices.set",
            &json!({"key": "far/m", "price": {"input_per_mtok": 1}})
        )
        .is_err());
        assert!(call(&hub, "broker.prices.set", &json!({"key": "far/m"})).is_err());
        assert!(call(&hub, "broker.prices.get", &json!({})).unwrap()["prices"]["far/m"].is_object());
        call(&hub, "broker.prices.set", &json!({"key": "far/m", "price": null})).unwrap();
        assert!(call(&hub, "broker.prices.get", &json!({})).unwrap()["prices"]
            .as_object()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn the_usage_query_is_an_operation_and_refuses_an_unknown_grouping() {
        let h = home();
        let hub = hub(&h);
        let empty = call(&hub, "broker.usage.query", &json!({})).unwrap();
        assert_eq!(empty["totals"]["calls"], 0);
        assert!(call(&hub, "broker.usage.query", &json!({"group_by": "colour"})).is_err());
        assert!(call(&hub, "broker.usage.query", &json!({"limit": "many"})).is_err());
        assert!(operations().iter().any(|o| o["id"] == "broker.usage.query"));
    }
}
