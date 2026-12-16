//! Project setup: installer, protocols, subagents and hooks (design section 5, phase P2d).
//!
//! The installer writes only inside the project folder, shows what it will do before it does it, keeps a manifest
//! of what it wrote (with hashes) so an update or an uninstall leaves anything you edited alone, and backs up every
//! file it changes.

pub mod assets;
pub mod export;
mod install;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use assets::{chat_block, route_table, ROUTE_MARKER};
pub use install::{check, install, uninstall, update, Action, Check, Health, Part, Report, Step};

/// Where the installer keeps its own files, inside the project.
pub const DIR: &str = ".mm-agent";
pub const MANIFEST: &str = ".mm-agent/manifest.json";

/// A coding host the project is used from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Host {
    /// Claude Code: `CLAUDE.md`, `.claude/`.
    Claude,
    /// Hosts that read `AGENTS.md`.
    Agents,
    /// Gemini CLI: `GEMINI.md`.
    Gemini,
}

impl Host {
    pub const ALL: [Host; 3] = [Host::Claude, Host::Agents, Host::Gemini];

    pub fn rules_file(self) -> &'static str {
        match self {
            Host::Claude => "CLAUDE.md",
            Host::Agents => "AGENTS.md",
            Host::Gemini => "GEMINI.md",
        }
    }

    fn markers(self) -> [&'static str; 2] {
        match self {
            Host::Claude => ["CLAUDE.md", ".claude"],
            Host::Agents => ["AGENTS.md", ".codex"],
            Host::Gemini => ["GEMINI.md", ".gemini"],
        }
    }

    pub fn parse(name: &str) -> Option<Host> {
        Host::ALL.into_iter().find(|h| {
            serde_json::to_value(h)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .as_deref()
                == Some(name)
        })
    }

    /// The hosts a project folder shows signs of. A folder with none is treated as `AGENTS.md` only.
    pub fn detect(root: &Path) -> Vec<Host> {
        let found: Vec<Host> = Host::ALL
            .into_iter()
            .filter(|h| h.markers().iter().any(|m| root.join(m).exists()))
            .collect();
        if found.is_empty() {
            vec![Host::Agents]
        } else {
            found
        }
    }
}

/// How much is installed. Each level adds to the one before; every part can still be switched on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// Rules block, protocols and the generated tables.
    Docs,
    /// Docs and the eight subagents.
    Agents,
    /// Agents and the four hooks.
    Full,
}

impl Level {
    pub fn parse(name: &str) -> Option<Level> {
        match name {
            "docs" => Some(Level::Docs),
            "agents" => Some(Level::Agents),
            "full" => Some(Level::Full),
            _ => None,
        }
    }
}

/// Every setting of the installer. Companions are opt-in: no level turns them on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The marked block in the rules files.
    pub rules: bool,
    /// The protocol files, box rules, generated delegation table and the context and decision templates.
    pub protocols: bool,
    pub agents: bool,
    pub route_gate: bool,
    pub session_start: bool,
    pub subagent_context: bool,
    pub metrics: bool,
    /// The always-on machine steps (printed for a person, never run).
    pub always_on: bool,
    pub codecalc: bool,
    pub reliquary_tc: bool,
    pub context7: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self::for_level(Level::Docs)
    }
}

/// The names `Settings::set` takes.
pub const SETTING_NAMES: [&str; 11] = [
    "rules",
    "protocols",
    "agents",
    "route-gate",
    "session-start",
    "subagent-context",
    "metrics",
    "always-on",
    "codecalc",
    "reliquary-tc",
    "context7",
];

impl Settings {
    pub fn for_level(level: Level) -> Self {
        let agents = level != Level::Docs;
        let hooks = level == Level::Full;
        Self {
            rules: true,
            protocols: true,
            agents,
            route_gate: hooks,
            session_start: hooks,
            subagent_context: hooks,
            metrics: hooks,
            always_on: false,
            codecalc: false,
            reliquary_tc: false,
            context7: false,
        }
    }

    pub fn set(&mut self, name: &str, on: bool) -> anyhow::Result<()> {
        match name {
            "rules" => self.rules = on,
            "protocols" => self.protocols = on,
            "agents" => self.agents = on,
            "route-gate" => self.route_gate = on,
            "session-start" => self.session_start = on,
            "subagent-context" => self.subagent_context = on,
            "metrics" => self.metrics = on,
            "always-on" => self.always_on = on,
            "codecalc" => self.codecalc = on,
            "reliquary-tc" => self.reliquary_tc = on,
            "context7" => self.context7 = on,
            _ => anyhow::bail!(
                "unknown setting `{name}`; the settings are {}",
                SETTING_NAMES.join(", ")
            ),
        }
        Ok(())
    }
}

/// What to install and where.
#[derive(Debug, Clone)]
pub struct Options {
    pub root: PathBuf,
    /// Empty means: the hosts the folder shows signs of.
    pub hosts: Vec<Host>,
    pub level: Level,
    pub settings: Settings,
    /// Show the plan and write nothing.
    pub dry_run: bool,
    /// The user's home folder, whose configuration is never written. `None` reads it from the environment.
    pub home: Option<PathBuf>,
}

impl Options {
    pub fn new(root: impl Into<PathBuf>, level: Level) -> Self {
        Self {
            root: root.into(),
            hosts: Vec::new(),
            level,
            settings: Settings::for_level(level),
            dry_run: false,
            home: None,
        }
    }
}

/// The command each hook runs.
pub fn hook_command(name: &str) -> String {
    format!("mm-agent hook {name}")
}
