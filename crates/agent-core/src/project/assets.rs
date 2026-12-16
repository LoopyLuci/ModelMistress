//! The texts the installer and exporter hand out. One copy of each, compiled in from `assets/`.

use crate::catalog::Catalog;
use crate::route::Classes;

/// Each protocol file: its name and text.
pub const PROTOCOLS: &[(&str, &str)] = &[
    ("build", include_str!("../../assets/protocols/build.md")),
    ("checks", include_str!("../../assets/protocols/checks.md")),
    ("context", include_str!("../../assets/protocols/context.md")),
    ("decisions", include_str!("../../assets/protocols/decisions.md")),
    (
        "docs-then-prove",
        include_str!("../../assets/protocols/docs-then-prove.md"),
    ),
    ("gap-analysis", include_str!("../../assets/protocols/gap-analysis.md")),
    ("memory", include_str!("../../assets/protocols/memory.md")),
    ("numbers", include_str!("../../assets/protocols/numbers.md")),
    ("propagate", include_str!("../../assets/protocols/propagate.md")),
    ("research", include_str!("../../assets/protocols/research.md")),
];

/// The task template for the research fan-out (one copy per engine).
pub const RESEARCH_FANOUT: &str = include_str!("../../assets/protocols/research-fanout.json");

/// The eight subagents: name and text (front matter, then the instructions).
pub const AGENTS: &[(&str, &str)] = &[
    ("planner", include_str!("../../assets/agents/planner.md")),
    ("builder", include_str!("../../assets/agents/builder.md")),
    ("reviewer", include_str!("../../assets/agents/reviewer.md")),
    (
        "finding-verifier",
        include_str!("../../assets/agents/finding-verifier.md"),
    ),
    ("researcher", include_str!("../../assets/agents/researcher.md")),
    ("bulk", include_str!("../../assets/agents/bulk.md")),
    ("done-verifier", include_str!("../../assets/agents/done-verifier.md")),
    ("reader", include_str!("../../assets/agents/reader.md")),
];

/// The block written into a project's rules files.
pub const RULES_BLOCK: &str = include_str!("../../assets/rules/block.md");
pub const BOX_RULES: &str = include_str!("../../assets/rules/box.md");
pub const ALWAYS_ON: &str = include_str!("../../assets/rules/always-on.md");
const CHAT: &str = include_str!("../../assets/rules/chat.md");

/// The first words of a turn that follows the route gate.
pub const ROUTE_MARKER: &str = "Route:";

/// The text to paste into a chat app that has no tools and no files.
pub fn chat_block() -> String {
    CHAT.trim_end().to_string() + "\n"
}

/// One subagent file: its front matter and body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDef {
    pub name: String,
    pub description: String,
    /// The neutral tool words: read, search, edit, shell, web.
    pub tools: Vec<String>,
    pub body: String,
}

/// Reads an agent asset. A file without the front matter is a build error caught by the tests.
pub fn parse_agent(name: &str, text: &str) -> AgentDef {
    let (mut description, mut tools) = (String::new(), Vec::new());
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---\n") {
        if let Some((head, tail)) = rest.split_once("\n---\n") {
            for line in head.lines() {
                if let Some(v) = line.strip_prefix("description:") {
                    description = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("tools:") {
                    tools = v
                        .split(',')
                        .map(|t| t.trim().to_string())
                        .filter(|t| !t.is_empty())
                        .collect();
                }
            }
            body = tail;
        }
    }
    AgentDef {
        name: name.to_string(),
        description,
        tools,
        body: body.trim().to_string(),
    }
}

impl AgentDef {
    /// The Claude Code variant: named `mm-<name>`, with its own tool names.
    pub fn claude_file(&self) -> String {
        let mut tools: Vec<&str> = Vec::new();
        for tool in &self.tools {
            match tool.as_str() {
                "read" => tools.push("Read"),
                "search" => tools.extend(["Grep", "Glob"]),
                "edit" => tools.extend(["Edit", "Write"]),
                "shell" => tools.push("Bash"),
                "web" => tools.extend(["WebSearch", "WebFetch"]),
                _ => {}
            }
        }
        format!(
            "---\nname: mm-{}\ndescription: {}\ntools: {}\n---\n{}\n",
            self.name,
            self.description,
            tools.join(", "),
            self.body
        )
    }

    /// The neutral variant for hosts without a subagent folder: the same text, with the tool words kept.
    pub fn neutral_file(&self) -> String {
        format!(
            "# {}\n\n{}\n\nTools: {}\n\n{}\n",
            self.name,
            self.description,
            self.tools.join(", "),
            self.body
        )
    }
}

/// The agents, parsed.
pub fn agents() -> Vec<AgentDef> {
    AGENTS.iter().map(|(n, t)| parse_agent(n, t)).collect()
}

/// A protocol as a skill: the same text with the skill's name in the front matter.
pub fn skill_file(name: &str, text: &str) -> String {
    match text.strip_prefix("---\n") {
        Some(rest) => format!("---\nname: {name}\n{rest}"),
        None => format!("---\nname: {name}\n---\n{text}"),
    }
}

/// Which agent takes a role (the role names of `classes.toml`).
fn agent_for(role: &str) -> &'static str {
    match role {
        "plan" => "planner",
        "build" => "builder",
        "review" | "attack_review" => "reviewer",
        "verify_finding" => "finding-verifier",
        "verify_done" => "done-verifier",
        "research" | "fan_out" => "researcher",
        "bulk" => "bulk",
        "read" | "long_context" => "reader",
        _ => "builder",
    }
}

/// The delegation matrix and the cost guidance, from the built-in classes and catalog.
pub fn delegation_md() -> String {
    let classes = Classes::builtin();
    let mut out = String::from(
        "# Delegation\n\nGenerated by `mm-agent project`; do not edit, run `mm-agent project update` instead.\n\n\
         ## Who takes which role\n\n| Role | Model class | Subagent |\n|---|---|---|\n",
    );
    for (role, class) in &classes.roles {
        let class = serde_json::to_value(class)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        out.push_str(&format!("| {role} | {class} | mm-{} |\n", agent_for(role)));
    }
    out.push_str(
        "\nHigh stakes always ask for the frontier class. A reviewer comes from another model family than the builder.\n\n\
         ## Cost\n\n\
         - Frontier models cost the most: use them to plan, to review and to check findings.\n\
         - Fast models do the building. Swarm models do bulk and read-many work.\n\
         - Prefer a lane whose subscription has headroom over a metered one.\n\n\
         ## Lanes\n\n",
    );
    out.push_str(&Catalog::builtin().markdown_table());
    out
}

/// The short table the route gate injects on each prompt.
pub fn route_table() -> String {
    let classes = Classes::builtin();
    let rows: Vec<String> = classes
        .roles
        .iter()
        .map(|(role, class)| {
            let class = serde_json::to_value(class)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default();
            format!("{role}={class}")
        })
        .collect();
    format!("Roles and classes: {}.", rows.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_agent_has_a_description_and_tools() {
        let all = agents();
        assert_eq!(all.len(), 8);
        for a in all {
            assert!(
                !a.description.is_empty() && !a.tools.is_empty() && !a.body.is_empty(),
                "{}",
                a.name
            );
            assert!(a.claude_file().contains("tools: "));
        }
    }

    #[test]
    fn claude_variant_maps_tool_names() {
        let a = parse_agent("builder", AGENTS[1].1);
        let file = a.claude_file();
        assert!(file.starts_with("---\nname: mm-builder\n"));
        assert!(file.contains("tools: Read, Grep, Glob, Edit, Write, Bash"));
    }

    #[test]
    fn assets_hold_no_machine_paths() {
        let all: Vec<&str> = PROTOCOLS
            .iter()
            .map(|p| p.1)
            .chain(AGENTS.iter().map(|a| a.1))
            .chain([RULES_BLOCK, BOX_RULES, ALWAYS_ON, CHAT, RESEARCH_FANOUT])
            .collect();
        let re = regex::Regex::new(r"[A-Za-z]:\\|/home/|/Users/|\.claude/|password\s*=").unwrap();
        for text in all {
            assert!(!re.is_match(text));
        }
    }

    #[test]
    fn the_delegation_matrix_names_every_role() {
        let md = delegation_md();
        for role in Classes::builtin().roles.keys() {
            assert!(md.contains(&format!("| {role} |")), "{role}");
        }
        assert!(md.contains("| Lane | Harness | Tier |"));
    }

    #[test]
    fn skills_get_a_name() {
        let s = skill_file("build", PROTOCOLS[0].1);
        assert!(s.starts_with("---\nname: build\ndescription:"));
    }
}
