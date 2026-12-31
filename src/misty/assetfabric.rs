//! AssetFabric tools for Misty: discover and run AssetFabric's typed tool registry, and read its GPU courtesy request.
//!
//! AssetFabric (cloud/agent-mcp-connector) exposes one registry through `python -m forge.agent tool list --json` and
//! `python -m forge.agent tool call <name> --args-json <json> --json`. Misty calls that CLI directly: no shell, no
//! window, a time limit, bounded output. The checkout comes from `ASSETFABRIC_ROOT` or a known path, never from the
//! model's arguments. `misty_dispatch` is refused so a Misty call cannot start another Misty call.
//!
//! Contract: AssetFabric docs/design/MODELMISTRESS_BIDIRECTIONAL.md.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::toolbox::{Class, ToolSpec};

pub const SKILLS: &[(&str, &str)] = &[("assetfabric-tools", include_str!("skills/assetfabric-tools.md"))];

const TOOLS: &[&str] = &["assetfabric_tools", "assetfabric_call", "assetfabric_courtesy"];
const LIST_TIMEOUT_S: u64 = 30;
const CALL_TIMEOUT_S: u64 = 180;
const MAX_OUTPUT: usize = 200_000;

pub fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

fn spec(name: &'static str, class: Class, description: &str, props: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name,
        description: description.to_string(),
        class,
        parameters: json!({"type": "object", "properties": props, "required": required, "additionalProperties": false}),
    }
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        spec(
            "assetfabric_tools",
            Class::Read,
            "List AssetFabric's tools (forge generation, asset store, GroundWeave, 3D characters, game harness, ModelMistress status). Call this before assetfabric_call.",
            json!({}),
            &[],
        ),
        spec(
            "assetfabric_call",
            Class::Exec,
            "Run one AssetFabric tool by name with its arguments. Names come from assetfabric_tools. misty_dispatch is refused.",
            json!({
                "name": {"type": "string", "description": "AssetFabric tool name, e.g. forge_status"},
                "arguments": {"type": "object", "description": "arguments for that tool (default {})"}
            }),
            &["name"],
        ),
        spec(
            "assetfabric_courtesy",
            Class::Read,
            "Read the GPU/VRAM courtesy request AssetFabric writes before a heavy GPU job (ceilings: VRAM 72%, GPU compute 65%).",
            json!({}),
            &[],
        ),
    ]
}

/// AssetFabric checkout that has the agent tool registry.
pub fn root() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(v) = std::env::var_os("ASSETFABRIC_ROOT") {
        if !v.is_empty() {
            candidates.push(PathBuf::from(v));
        }
    }
    for p in [
        "X:\\Projects\\AssetFabric-mm-bidirectional",
        "X:\\Projects\\AssetFabric-mcp-connector",
        "X:\\Projects\\AssetFabric",
    ] {
        candidates.push(PathBuf::from(p));
    }
    candidates
        .into_iter()
        .find(|c| c.join("forge").join("agent").join("registry.py").is_file())
}

fn python() -> String {
    if let Some(v) = std::env::var_os("ASSETFABRIC_PYTHON") {
        if !v.is_empty() {
            return v.to_string_lossy().into_owned();
        }
    }
    let fixed = Path::new("X:\\Dev\\python312\\python.exe");
    if fixed.is_file() {
        return fixed.to_string_lossy().into_owned();
    }
    "python".to_string()
}

pub fn valid_tool_name(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

async fn run_cli(root: &Path, args: &[String], timeout_s: u64) -> Result<(i32, String, String), String> {
    let mut cmd = tokio::process::Command::new(python());
    cmd.arg("-m")
        .arg("forge.agent")
        .args(args)
        .current_dir(root)
        .env("PYTHONPATH", root)
        .env("PYTHONIOENCODING", "utf-8")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(timeout_s), cmd.output())
        .await
        .map_err(|_| format!("AssetFabric did not finish within {timeout_s} s"))?
        .map_err(|e| format!("could not start Python for AssetFabric: {e}"))?;
    let cut = |b: Vec<u8>| {
        let s = String::from_utf8_lossy(&b).into_owned();
        if s.len() > MAX_OUTPUT {
            s.chars().take(MAX_OUTPUT).collect::<String>()
        } else {
            s
        }
    };
    Ok((out.status.code().unwrap_or(-1), cut(out.stdout), cut(out.stderr)))
}

fn parse_json(text: &str) -> Option<Value> {
    let t = text.trim();
    if let Ok(v) = serde_json::from_str::<Value>(t) {
        return Some(v);
    }
    // tolerate a leading log line: take from the first '{'
    let i = t.find('{')?;
    serde_json::from_str::<Value>(&t[i..]).ok()
}

fn unavailable(reason: String) -> Value {
    json!({"available": false, "ok": false, "reason": reason})
}

pub async fn list_tools() -> Value {
    let Some(root) = root() else {
        return unavailable(
            "AssetFabric checkout with forge/agent/registry.py was not found (set ASSETFABRIC_ROOT)".into(),
        );
    };
    match run_cli(&root, &["tool".into(), "list".into(), "--json".into()], LIST_TIMEOUT_S).await {
        Ok((code, stdout, stderr)) => match parse_json(&stdout) {
            Some(doc) => {
                let names: Vec<String> = doc["tools"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t["name"].as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                json!({"available": true, "ok": code == 0, "root": root, "tools": names, "registry": doc})
            }
            None => {
                json!({"available": true, "ok": false, "root": root, "exit": code, "stderr": stderr.chars().take(2000).collect::<String>()})
            }
        },
        Err(e) => unavailable(e),
    }
}

pub async fn call_tool(name: &str, arguments: &Value) -> Result<Value, String> {
    if !valid_tool_name(name) {
        return Err(format!("invalid AssetFabric tool name {name:?}"));
    }
    if name == "misty_dispatch" {
        return Err("misty_dispatch is refused from ModelMistress: it would call Misty again".into());
    }
    if !arguments.is_object() {
        return Err("arguments must be a JSON object".into());
    }
    let Some(root) = root() else {
        return Ok(unavailable(
            "AssetFabric checkout with forge/agent/registry.py was not found (set ASSETFABRIC_ROOT)".into(),
        ));
    };
    let args_json = serde_json::to_string(arguments).map_err(|e| e.to_string())?;
    let argv = vec![
        "tool".to_string(),
        "call".to_string(),
        name.to_string(),
        "--args-json".to_string(),
        args_json,
        "--json".to_string(),
        "--root".to_string(),
        root.to_string_lossy().into_owned(),
    ];
    match run_cli(&root, &argv, CALL_TIMEOUT_S).await {
        Ok((code, stdout, stderr)) => {
            let result = parse_json(&stdout).unwrap_or_else(|| json!({"stdout": stdout}));
            Ok(json!({
                "available": true,
                "ok": code == 0,
                "tool": name,
                "exit": code,
                "result": result,
                "stderr": if code == 0 { String::new() } else { stderr.chars().take(2000).collect::<String>() },
            }))
        }
        Err(e) => Ok(unavailable(e)),
    }
}

pub fn courtesy_path() -> PathBuf {
    if let Some(v) = std::env::var_os("ASSETFABRIC_COURTESY_FILE") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("ModelMistress")
        .join("courtesy")
        .join("assetfabric-request.json")
}

/// Reads the courtesy request. Missing file means no request. Never changes a model.
pub fn courtesy() -> Value {
    let path = courtesy_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return json!({"request": false, "path": path, "action": "none"});
    };
    let Ok(v) = serde_json::from_str::<Value>(&text) else {
        return json!({"request": false, "path": path, "action": "none", "error": "courtesy file is not JSON"});
    };
    if v["schema"].as_str() != Some("assetfabric.courtesy/1") {
        return json!({"request": false, "path": path, "action": "none", "error": "unknown courtesy schema"});
    }
    let action = v["action"].as_str().unwrap_or("none");
    json!({
        "request": action != "restore" && action != "none",
        "path": path,
        "action": action,
        "job": v["job"],
        "target_tier": v["target_tier"],
        "need_mib": v["need_mib"],
        "vram_used_pct": v["vram_used_pct"],
        "gpu_compute_pct": v["gpu_compute_pct"],
        "vram_ceiling_pct": v["vram_ceiling_pct"].as_f64().unwrap_or(72.0),
        "compute_ceiling_pct": v["compute_ceiling_pct"].as_f64().unwrap_or(65.0),
        "created": v["created"],
        "note": "Advisory. ModelMistress steps down the omni-v7 ladder or unloads idle models; it never unloads a model that is serving and never stops the hub.",
    })
}

pub async fn run(name: &str, a: &Value) -> Result<Value, String> {
    match name {
        "assetfabric_tools" => Ok(list_tools().await),
        "assetfabric_call" => {
            let n = a["name"].as_str().ok_or("name is required")?;
            let args = a.get("arguments").cloned().unwrap_or_else(|| json!({}));
            call_tool(n, &args).await
        }
        "assetfabric_courtesy" => Ok(courtesy()),
        other => Err(format!("no tool named {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_are_checked() {
        assert!(valid_tool_name("forge_status"));
        assert!(!valid_tool_name("Forge"));
        assert!(!valid_tool_name("a b"));
        assert!(!valid_tool_name("--root"));
        assert!(!valid_tool_name("x;rm"));
    }

    #[test]
    fn specs_are_registered_in_misty() {
        let names: Vec<&str> = super::super::toolbox::specs().iter().map(|s| s.name).collect();
        for t in TOOLS {
            assert!(names.contains(t), "{t} missing from Misty specs");
        }
        assert!(super::super::skillbook::skills(Path::new("no-such-misty-dir"))
            .iter()
            .any(|s| s.name == "assetfabric-tools"));
    }

    #[tokio::test]
    async fn misty_dispatch_and_bad_arguments_are_refused() {
        assert!(call_tool("misty_dispatch", &json!({})).await.is_err());
        assert!(call_tool("forge_status", &json!([])).await.is_err());
        assert!(call_tool("../x", &json!({})).await.is_err());
    }

    #[test]
    fn courtesy_request_is_read_and_restore_clears_it() {
        let dir = std::env::temp_dir().join(format!("mm-courtesy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("assetfabric-request.json");
        std::env::set_var("ASSETFABRIC_COURTESY_FILE", &f);
        let _ = std::fs::remove_file(&f);
        assert_eq!(courtesy()["request"], json!(false));
        std::fs::write(
            &f,
            r#"{"schema":"assetfabric.courtesy/1","action":"downshift","target_tier":"2gb","job":"blender"}"#,
        )
        .unwrap();
        let c = courtesy();
        assert_eq!(c["request"], json!(true));
        assert_eq!(c["target_tier"], json!("2gb"));
        std::fs::write(&f, r#"{"schema":"assetfabric.courtesy/1","action":"restore"}"#).unwrap();
        assert_eq!(courtesy()["request"], json!(false));
        std::env::remove_var("ASSETFABRIC_COURTESY_FILE");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lists_and_calls_the_real_assetfabric_registry_when_present() {
        let Some(root) = root() else {
            eprintln!("AssetFabric checkout not present; skipped");
            return;
        };
        let listed = list_tools().await;
        assert_eq!(listed["available"], json!(true), "{listed}");
        let names = listed["tools"].as_array().cloned().unwrap_or_default();
        assert!(
            names.iter().any(|n| n == "forge_status"),
            "root {} listed {listed}",
            root.display()
        );
        let called = call_tool("forge_status", &json!({})).await.unwrap();
        assert_eq!(called["ok"], json!(true), "{called}");
    }
}
