//! Plugin, marketplace and skill-pack layouts, as lists of files. Writing them out, and publishing, is the caller's
//! and then the owner's step: nothing here touches the network.

use serde_json::json;

use super::assets::{self, PROTOCOLS};
use super::hook_command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// A Claude Code plugin: agents, skills and hooks.
    Plugin,
    /// Only the skills, one folder each.
    Skills,
}

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub format: Format,
    pub name: String,
    pub version: String,
    /// A marketplace file next to the plugin.
    pub marketplace: bool,
    pub agents: bool,
    pub hooks: bool,
}

impl ExportOptions {
    pub fn new(format: Format) -> Self {
        Self {
            format,
            name: "mm-agent".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            marketplace: true,
            agents: true,
            hooks: true,
        }
    }
}

fn pretty(v: &serde_json::Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// The hook block of a plugin: the same commands the installer merges into a project.
pub fn hooks_json() -> serde_json::Value {
    let entry = |event: &str, name: &str| {
        (
            event.to_string(),
            json!([{ "hooks": [{ "type": "command", "command": hook_command(name), "timeout": 5 }] }]),
        )
    };
    let mut hooks = serde_json::Map::new();
    for (event, name) in [
        ("UserPromptSubmit", "route-gate"),
        ("SessionStart", "session-start"),
        ("SubagentStart", "subagent-context"),
        ("Stop", "metrics"),
        ("SubagentStop", "metrics"),
    ] {
        let (k, v) = entry(event, name);
        hooks.insert(k, v);
    }
    json!({ "hooks": hooks })
}

/// Relative path and text of every file of the export.
pub fn files(opts: &ExportOptions) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, text) in PROTOCOLS {
        out.push((format!("skills/{name}/SKILL.md"), assets::skill_file(name, text)));
    }
    out.push((
        "skills/research/research-fanout.json".into(),
        assets::RESEARCH_FANOUT.to_string(),
    ));
    if opts.format == Format::Skills {
        return out;
    }
    out.push((
        ".claude-plugin/plugin.json".into(),
        pretty(&json!({
            "name": opts.name,
            "version": opts.version,
            "description": "Protocols, subagents and hooks for orchestrating coding agents",
            "license": "Apache-2.0",
        })),
    ));
    if opts.marketplace {
        out.push((
            ".claude-plugin/marketplace.json".into(),
            pretty(&json!({
                "name": opts.name,
                "owner": { "name": "ModelMistress contributors" },
                "plugins": [{ "name": opts.name, "source": "./", "description": "Orchestration protocols and subagents" }],
            })),
        ));
    }
    if opts.agents {
        for a in assets::agents() {
            out.push((format!("agents/mm-{}.md", a.name), a.claude_file()));
        }
    }
    if opts.hooks {
        out.push(("hooks/hooks.json".into(), pretty(&hooks_json())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_has_every_part() {
        let files = files(&ExportOptions::new(Format::Plugin));
        let has = |p: &str| files.iter().any(|f| f.0 == p);
        for p in [
            ".claude-plugin/plugin.json",
            ".claude-plugin/marketplace.json",
            "agents/mm-builder.md",
            "skills/build/SKILL.md",
            "hooks/hooks.json",
        ] {
            assert!(has(p), "{p}");
        }
        let manifest = &files.iter().find(|f| f.0 == ".claude-plugin/plugin.json").unwrap().1;
        assert!(serde_json::from_str::<serde_json::Value>(manifest).is_ok());
    }

    #[test]
    fn a_skill_pack_has_only_skills_and_each_part_can_be_left_out() {
        let pack = files(&ExportOptions::new(Format::Skills));
        assert!(pack.iter().all(|f| f.0.starts_with("skills/")));
        let mut o = ExportOptions::new(Format::Plugin);
        (o.marketplace, o.agents, o.hooks) = (false, false, false);
        let f = files(&o);
        assert!(f
            .iter()
            .all(|f| !f.0.starts_with("agents/") && !f.0.starts_with("hooks/") && !f.0.contains("marketplace")));
    }
}
