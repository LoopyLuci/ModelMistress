//! Managing the hub from another device (the Android app). A peer key may do it only after the owner switches it on for
//! that key (`key.manage`, off by default), and then only for the operations listed here, over `POST /v1/call/{op}`.
//!
//! The requests must arrive from this machine (which includes the Transferd overlay and a TLS proxy run here) or over
//! Tailscale: the hub itself speaks plain HTTP, and these requests can carry a provider's API key.
//!
//! The orchestrator's operations (`agents.*`, `task.*`, `project.*`, `provider.policy.*`) follow the same rules, except
//! lanes (a program to run), the sandbox's image and folder, and a project's repository paths: those stay local.
//!
//! What a key can never do here: make or change keys, change any setting but the default model, hand a model server
//! its own arguments, or name a file on this machine.

use std::net::{IpAddr, SocketAddr};

use serde_json::{json, Value};

use crate::engine::Fail;
use crate::hosting::Permit;
use crate::hub::{ApiError, Hub};

/// The request came from this machine or over Tailscale (100.64.0.0/10 and fd7a:115c:a1e0::/48).
pub fn private_link(from: Option<SocketAddr>) -> bool {
    match from.map(|a| a.ip().to_canonical()) {
        Some(IpAddr::V4(a)) => a.is_loopback() || (a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64),
        Some(IpAddr::V6(a)) => a.is_loopback() || a.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
        None => false,
    }
}

/// Operations a managing key runs with the arguments as given.
const AS_GIVEN: &[&str] = &[
    "service.status",
    "model.list",
    "model.loaded",
    "model.info",
    "model.unload",
    "model.delete",
    "model.search",
    "model.files",
    "job.list",
    "job.get",
    "job.cancel",
    "job.restart",
    "provider.list",
    "provider.remove",
    "provider.key.set",
    "provider.refresh",
    "provider.show",
    "router.status",
    "metrics.get",
    "usage.get",
];

/// Operations a managing key runs with these arguments only.
const ONLY_THESE: &[(&str, &[&str])] = &[
    ("model.load", LOAD),
    ("model.plan", LOAD),
    ("model.pull", &["model", "source", "file", "projector"]),
    ("provider.save", &["id", "name", "base_url", "kind", "models"]),
    ("config.get", &[]),
    ("config.set", &["settings"]),
];

const LOAD: &[&str] = &[
    "model",
    "ctx_size",
    "gpu_layers",
    "parallel",
    "cpu_moe",
    "n_cpu_moe",
    "reload",
];

/// The orchestrator's operations (`agents.*`, `task.*`, `project.*`, `provider.policy.*`; docs/agents.md).
fn is_agent_op(op: &str) -> bool {
    ["agents.", "task.", "project.", "provider.policy."]
        .iter()
        .any(|p| op.starts_with(p))
}

/// What a managing key may not hand the orchestrator: it names programs or paths on this machine.
fn check_agent_op(op: &str, args: &Value) -> Result<(), Fail> {
    let refused = |m: String| Fail::new(403, "not_allowed_remotely", m);
    match op {
        // a lane is a program run for tasks, with its arguments
        "agents.lane.set" | "agents.lane.remove" => Err(refused(format!("{op} is run on the hub's own machine only"))),
        "agents.sandbox.set" => match args.as_object().into_iter().flatten().find(|(k, _)| *k != "backend") {
            Some((k, _)) => Err(refused(format!("{op} takes no \"{k}\" from another device"))),
            None => Ok(()),
        },
        "project.set" => match ["repo", "remote", "forge_repo", "base_commit"]
            .iter()
            .find(|k| args.get(**k).is_some_and(|v| !v.is_null()))
        {
            Some(k) => Err(refused(format!("{op} takes no \"{k}\" from another device"))),
            None => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Whether a managing key may run `op` with `args`.
fn check(op: &str, args: &Value) -> Result<(), Fail> {
    let refused = |m: String| Fail::new(403, "not_allowed_remotely", m);
    if is_agent_op(op) {
        return check_agent_op(op, args);
    }
    if AS_GIVEN.contains(&op) {
        return Ok(());
    }
    let Some((_, names)) = ONLY_THESE.iter().find(|(id, _)| *id == op) else {
        return Err(refused(format!("{op} is run on the hub's own machine only")));
    };
    let given = args.as_object().into_iter().flatten();
    if let Some((k, _)) = given.into_iter().find(|(k, _)| !names.contains(&k.as_str())) {
        return Err(refused(format!("{op} takes no \"{k}\" from another device")));
    }
    if op == "config.set" {
        let ok = args["settings"].as_object().is_some_and(|s| {
            s.iter()
                .all(|(k, v)| k == "default_model" && (v.is_string() || v.is_null()))
        });
        if !ok {
            return Err(refused("only default_model can be set from another device".to_string()));
        }
    }
    if op == "provider.save" {
        // plain HTTP to "this machine" would point the hub at its own loopback services
        if args["base_url"]
            .as_str()
            .is_some_and(|u| !u.trim().starts_with("https://"))
        {
            return Err(refused(
                "a provider added from another device needs an https address".to_string(),
            ));
        }
    }
    Ok(())
}

/// Run `op` for a peer key. The arguments are never logged: they can hold an API key.
pub async fn call(
    hub: &Hub,
    key: &Permit,
    from: Option<SocketAddr>,
    op: &str,
    args: &Value,
) -> Result<Value, ApiError> {
    if !key.can_manage() {
        return Err(Fail::new(
            403,
            "forbidden",
            "this key may not manage the hub; the owner switches that on for a key on the hub's Models page",
        )
        .into());
    }
    if !private_link(from) {
        return Err(Fail::new(
            403,
            "private_link_needed",
            "the hub is managed from another device over Tailscale or the Transferd overlay only, not plain network HTTP",
        )
        .into());
    }
    check(op, args)?;
    tracing::info!("remote management: {op} by {}", key.peer);
    let out = crate::hub::call(hub, op, args).await?;
    // the settings hold paths and tokens: another device sees the default model only
    Ok(match op {
        "config.get" | "config.set" => json!({"default_model": out["default_model"]}),
        _ => out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_and_tailscale_are_private() {
        let at = |s: &str| private_link(Some(s.parse().unwrap()));
        for ok in [
            "127.0.0.1:1",
            "[::1]:1",
            "[::ffff:127.0.0.1]:1",
            "100.64.0.1:1",
            "100.127.255.254:1",
            "[fd7a:115c:a1e0::1]:1",
        ] {
            assert!(at(ok), "{ok}");
        }
        for no in [
            "192.168.1.20:1",
            "10.0.0.5:1",
            "100.63.0.1:1",
            "100.128.0.1:1",
            "8.8.8.8:1",
            "[fd00::1]:1",
        ] {
            assert!(!at(no), "{no}");
        }
        assert!(!private_link(None));
    }

    #[test]
    fn a_managing_key_gets_the_listed_operations_and_arguments_only() {
        for (op, args) in [
            ("model.load", json!({"model": "m", "gpu_layers": 999})),
            ("provider.key.set", json!({"id": "openai", "key": "k"})),
            ("config.set", json!({"settings": {"default_model": "auto"}})),
            (
                "provider.save",
                json!({"id": "x", "base_url": "https://example.com/v1"}),
            ),
            ("agents.settings.set", json!({"enabled": true})),
            ("agents.sandbox.set", json!({"backend": "wsl"})),
            ("agents.lane.list", json!({})),
            ("task.approve", json!({"id": "t"})),
            ("project.set", json!({"id": "p", "profile": "local_only", "repo": null})),
            ("provider.policy.limits.set", json!({})),
        ] {
            assert!(check(op, &args).is_ok(), "{op}");
        }
        for (op, args) in [
            ("key.create", json!({"peer": "x"})),
            ("key.manage", json!({"key": "x", "manage": true})),
            ("model.load", json!({"model": "m", "extra_args": ["--log-file", "f"]})),
            ("model.load", json!({"model": "m", "chat_template_file": "f"})),
            ("config.set", json!({"settings": {"llama_server": "p"}})),
            (
                "config.set",
                json!({"settings": {"default_model": "m", "extra_args": []}}),
            ),
            ("config.set", json!({})),
            ("provider.save", json!({"id": "x", "base_url": "http://127.0.0.1:1/v1"})),
            ("model.import", json!({})),
            ("device.send", json!({})),
            ("agents.lane.set", json!({"id": "x", "binary": "/bin/sh"})),
            ("agents.lane.remove", json!({"id": "x"})),
            ("agents.sandbox.set", json!({"wsl_base": "x"})),
            ("project.set", json!({"id": "p", "repo": "/some/path"})),
        ] {
            let e = check(op, &args).unwrap_err();
            assert_eq!((e.status, e.code), (403, "not_allowed_remotely"), "{op}");
        }
    }
}
