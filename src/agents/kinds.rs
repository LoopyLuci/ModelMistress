//! The two agent programs the hub drives: Hermes Agent and OpenCode. Each one is started as an ACP server over stdio
//! (`hermes acp`, `opencode acp`), and this file knows how to find it and how to point it at a model the hub serves.
//!
//! Nothing here writes to the owner's own configuration. A run that is served by the hub gets its settings through the
//! environment (OpenCode reads them from `OPENCODE_CONFIG_CONTENT`) or through a folder of its own (Hermes reads
//! `HERMES_HOME`), so the owner's `~/.hermes` and `opencode.json` are left as they are.

use crate::engine::Fail;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The variable that holds the run's peer key. The key is passed to the agent this way and never written to a file.
pub const KEY_ENV: &str = "MM_AGENT_KEY";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Hermes,
    Opencode,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Hermes, Kind::Opencode];

    pub fn parse(name: &str) -> Result<Kind, Fail> {
        match name.trim().to_ascii_lowercase().as_str() {
            "hermes" => Ok(Kind::Hermes),
            "opencode" => Ok(Kind::Opencode),
            other => Err(Fail::invalid(format!("agent is hermes or opencode, not {other}"))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Hermes => "hermes",
            Kind::Opencode => "opencode",
        }
    }

    /// The variable that names the program's file when it is not on PATH.
    pub fn override_var(self) -> &'static str {
        match self {
            Kind::Hermes => "MM_HERMES_BIN",
            Kind::Opencode => "MM_OPENCODE_BIN",
        }
    }

    /// The arguments that start the agent as an ACP server on stdin and stdout.
    pub fn acp_args(self) -> Vec<String> {
        vec!["acp".to_string()]
    }
}

/// Where the program is: the override variable when it names a file, else the first match on PATH (`.exe` before the
/// `.cmd` shims on Windows). None when it cannot be found.
pub fn find_program(kind: Kind) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(kind.override_var()).filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        return p.is_file().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    let exts: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    for dir in std::env::split_paths(&path) {
        for ext in exts {
            let p = dir.join(format!("{}{}", kind.name(), ext));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// The first line of `<program> --version`, or None when it does not answer within 20 seconds.
pub async fn version(path: &Path) -> Option<String> {
    let mut c = tokio::process::Command::new(path);
    c.arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    crate::engine::no_window(&mut c);
    let out = tokio::time::timeout(Duration::from_secs(20), c.output())
        .await
        .ok()?
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
}

/// What a run needs in its environment and its folder to use a model the hub serves.
#[derive(Clone)]
pub struct Served {
    /// The hub's OpenAI-compatible root, `http://127.0.0.1:port/v1`.
    pub base_url: String,
    pub model: String,
    /// The peer key's secret. It goes into the environment only.
    pub secret: String,
    /// The tokens one conversation gets: the model's context per slot, as the hub loaded it. None until it is known.
    pub context: Option<u64>,
}

/// The environment variables and the files (path relative to the run's folder, text) that point the agent at the hub.
#[derive(Default)]
pub struct Setup {
    pub env: Vec<(String, String)>,
    pub files: Vec<(PathBuf, String)>,
}

/// The smallest window Hermes runs a conversation in: it refuses a local server that serves less (its
/// `_enforce_minimum_context`, agent/agent_init.py, "64K").
pub const HERMES_MIN_CONTEXT: u64 = 64_000;

/// Why a served model cannot run `kind`, given the window the hub loaded it with (`None` when unknown): the message the
/// run fails with, which names the call that loads the model with a big enough window.
pub fn window_problem(kind: Kind, model: &str, context: Option<u64>) -> Option<String> {
    match (kind, context) {
        (Kind::Hermes, Some(c)) if c < HERMES_MIN_CONTEXT => Some(format!(
            "Hermes needs a window of at least {HERMES_MIN_CONTEXT} tokens per conversation, and {model} is loaded with \
             {c}. Load it with a bigger window: model-mistress call model.load '{{\"model\": \"{model}\", \"ctx_size\": 65536, \
             \"parallel\": 1, \"reload\": true}}', then start the run again"
        )),
        _ => None,
    }
}

/// The settings that make `kind` use the hub's model. Hermes reads `config.yaml` from its own home folder (the run's
/// folder), so the owner's Hermes home is not touched. OpenCode reads its whole config from the environment.
pub fn served_setup(kind: Kind, run_dir: &Path, served: &Served) -> Setup {
    match kind {
        Kind::Hermes => {
            let home = run_dir.join("hermes-home");
            // The same format ModelMistress's Connect panel writes for Hermes (frontend/src/connect.ts).
            let mut lines = vec![
                "model:".to_string(),
                "  provider: custom".to_string(),
                format!(
                    "  base_url: {}",
                    serde_json::to_string(&served.base_url).unwrap_or_default()
                ),
                format!(
                    "  default: {}",
                    serde_json::to_string(&served.model).unwrap_or_default()
                ),
            ];
            // Hermes sizes its prompts by this window; without it, it assumes one it does not know for the model.
            if let Some(context) = served.context {
                lines.push(format!("  context_length: {context}"));
            }
            lines.push(String::new());
            let config = lines.join("\n");
            Setup {
                env: vec![
                    ("HERMES_HOME".into(), home.to_string_lossy().into_owned()),
                    ("OPENAI_BASE_URL".into(), served.base_url.clone()),
                    ("OPENAI_API_KEY".into(), served.secret.clone()),
                    (KEY_ENV.into(), served.secret.clone()),
                ],
                files: vec![(home.join("config.yaml"), config)],
            }
        }
        Kind::Opencode => {
            // The model's window, when known: its context, and an output allowance a quarter of it (at most 4096 tokens).
            let limit = served
                .context
                .map(|c| serde_json::json!({"context": c, "output": (c / 4).min(4096)}));
            let mut model = serde_json::json!({"name": served.model});
            if let Some(limit) = limit {
                model["limit"] = limit;
            }
            let config = serde_json::json!({
                "provider": {
                    "modelmistress": {
                        "npm": "@ai-sdk/openai-compatible",
                        "name": "ModelMistress",
                        "options": {"baseURL": served.base_url, "apiKey": format!("{{env:{KEY_ENV}}}")},
                        "models": {served.model.clone(): model},
                    }
                },
                "model": format!("modelmistress/{}", served.model),
                // Every tool that changes the machine asks first. The answer comes back through `agent respond`.
                "permission": {"edit": "ask", "bash": "ask", "webfetch": "ask"},
            });
            Setup {
                env: vec![
                    ("OPENCODE_CONFIG_CONTENT".into(), config.to_string()),
                    (KEY_ENV.into(), served.secret.clone()),
                ],
                files: Vec::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn served() -> Served {
        Served {
            context: None,
            base_url: "http://127.0.0.1:8000/v1".into(),
            model: "qwen-test".into(),
            secret: "mmk_secret_value".into(),
        }
    }

    #[test]
    fn names_parse_and_unknown_agents_are_refused() {
        assert_eq!(Kind::parse(" Hermes ").unwrap(), Kind::Hermes);
        assert_eq!(Kind::parse("opencode").unwrap(), Kind::Opencode);
        let e = Kind::parse("cursor").unwrap_err();
        assert!(e.message.contains("cursor"), "{}", e.message);
    }

    #[test]
    fn opencode_gets_its_provider_from_the_environment_and_the_key_by_reference() {
        let s = served_setup(Kind::Opencode, Path::new("/run"), &served());
        let (_, config) = s.env.iter().find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT").unwrap();
        let v: serde_json::Value = serde_json::from_str(config).unwrap();
        assert_eq!(v["model"], "modelmistress/qwen-test");
        assert_eq!(
            v["provider"]["modelmistress"]["options"]["baseURL"],
            "http://127.0.0.1:8000/v1"
        );
        // the key is referenced, never written into the config text
        assert_eq!(
            v["provider"]["modelmistress"]["options"]["apiKey"],
            "{env:MM_AGENT_KEY}"
        );
        assert!(!config.contains("mmk_secret_value"));
        assert!(s.files.is_empty());
        assert!(s.env.iter().any(|(k, v)| k == KEY_ENV && v == "mmk_secret_value"));
    }

    #[test]
    fn hermes_is_refused_a_window_below_its_floor_and_only_that() {
        assert!(window_problem(Kind::Hermes, "m", Some(16_384))
            .unwrap()
            .contains("loaded with 16384"));
        assert!(window_problem(Kind::Hermes, "m", Some(HERMES_MIN_CONTEXT)).is_none());
        assert!(window_problem(Kind::Hermes, "m", None).is_none());
        assert!(window_problem(Kind::Opencode, "m", Some(4_096)).is_none());
    }

    #[test]
    fn the_models_window_is_written_for_both_agents_once_it_is_known() {
        let run = Path::new("/runs/a2");
        let mut s = served();
        s.context = Some(16384);
        let hermes = served_setup(Kind::Hermes, run, &s);
        assert!(
            hermes.files[0].1.contains("  context_length: 16384\n"),
            "{}",
            hermes.files[0].1
        );
        let opencode = served_setup(Kind::Opencode, run, &s);
        let config = opencode
            .env
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .expect("the config");
        let config: serde_json::Value = serde_json::from_str(&config.1).expect("JSON");
        let limit = &config["provider"]["modelmistress"]["models"]["qwen-test"]["limit"];
        assert_eq!(
            (limit["context"].as_u64(), limit["output"].as_u64()),
            (Some(16384), Some(4096))
        );
        // without a window, neither file says one
        let plain = served_setup(Kind::Hermes, run, &served());
        assert!(!plain.files[0].1.contains("context_length"));
    }

    #[test]
    fn hermes_gets_its_own_home_with_a_custom_endpoint_and_no_key_in_the_file() {
        let run = Path::new("/runs/a1");
        let s = served_setup(Kind::Hermes, run, &served());
        let (path, text) = &s.files[0];
        assert_eq!(path, &run.join("hermes-home").join("config.yaml"));
        assert!(text.contains("  provider: custom\n"), "{text}");
        assert!(text.contains("  base_url: \"http://127.0.0.1:8000/v1\"\n"), "{text}");
        assert!(text.contains("  default: \"qwen-test\"\n"), "{text}");
        assert!(!text.contains("mmk_secret_value"));
        assert!(s.env.iter().any(|(k, _)| k == "HERMES_HOME"));
    }
}
