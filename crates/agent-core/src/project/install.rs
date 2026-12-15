//! The installer: plan what the settings ask for, compare it with the manifest of the last run, and make the
//! project match. Anything the user edited since is kept; every changed file is backed up first.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::assets;
use super::{hook_command, Host, Level, Options, Settings, DIR, MANIFEST};
use crate::runlog::sha256_hex;

const BEGIN: &str = "<!-- mm-agent:begin -->";
const END: &str = "<!-- mm-agent:end -->";
const MANIFEST_VERSION: u32 = 1;

/// Docs are the texts; runtime is what the host executes (subagents, hooks, MCP entries).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    Docs,
    Runtime,
}

/// What an update touches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Docs,
    Runtime,
    All,
}

impl Part {
    pub fn parse(name: &str) -> Option<Part> {
        match name {
            "docs" => Some(Part::Docs),
            "runtime" => Some(Part::Runtime),
            "all" => Some(Part::All),
            _ => None,
        }
    }

    fn covers(self, group: Group) -> bool {
        match self {
            Part::All => true,
            Part::Docs => group == Group::Docs,
            Part::Runtime => group == Group::Runtime,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Create,
    Update,
    Unchanged,
    Remove,
    /// The file was edited since the last run, so it was left as it is.
    KeepEdited,
    /// Something of the user's is already there, so it was left as it is.
    KeepExisting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    pub action: Action,
    pub path: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Health {
    pub checks: Vec<Check>,
    /// What only the owner can do.
    pub left_for_you: Vec<String>,
}

impl Health {
    pub fn ok(&self) -> bool {
        self.checks.iter().all(|c| c.ok)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub dry_run: bool,
    pub root: String,
    pub hosts: Vec<Host>,
    pub steps: Vec<Step>,
    pub health: Option<Health>,
}

impl Report {
    pub fn changed(&self) -> bool {
        self.steps
            .iter()
            .any(|s| matches!(s.action, Action::Create | Action::Update | Action::Remove))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    kind: String,
    group: Group,
    rel: String,
    hash: String,
    /// A hook's event or an MCP server's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    /// A hook's command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    tool_version: String,
    level: Level,
    hosts: Vec<Host>,
    settings: Settings,
    entries: BTreeMap<String, Entry>,
}

enum Kind {
    File { content: String, create_only: bool },
    Block { content: String },
    Hook { event: &'static str, command: String },
    Mcp { name: &'static str, value: Value },
}

struct Artifact {
    group: Group,
    rel: String,
    kind: Kind,
}

impl Artifact {
    fn key(&self) -> String {
        match &self.kind {
            Kind::File { .. } => format!("file:{}", self.rel),
            Kind::Block { .. } => format!("block:{}", self.rel),
            Kind::Hook { event, command } => format!("hook:{}:{event}:{command}", self.rel),
            Kind::Mcp { name, .. } => format!("mcp:{}:{name}", self.rel),
        }
    }
}

// ---- planning ----

fn desired(settings: &Settings, hosts: &[Host], project: &str) -> Vec<Artifact> {
    let mut out = Vec::new();
    let file = |group, rel: String, content: String, create_only| Artifact {
        group,
        rel,
        kind: Kind::File { content, create_only },
    };
    if settings.rules {
        for host in hosts {
            out.push(Artifact {
                group: Group::Docs,
                rel: host.rules_file().into(),
                kind: Kind::Block {
                    content: assets::RULES_BLOCK.trim().into(),
                },
            });
        }
    }
    if settings.protocols {
        for (name, text) in assets::PROTOCOLS {
            out.push(file(
                Group::Docs,
                format!("{DIR}/protocols/{name}.md"),
                text.to_string(),
                false,
            ));
        }
        out.push(file(
            Group::Docs,
            format!("{DIR}/protocols/research-fanout.json"),
            assets::RESEARCH_FANOUT.into(),
            false,
        ));
        out.push(file(
            Group::Docs,
            format!("{DIR}/box.md"),
            assets::BOX_RULES.into(),
            false,
        ));
        out.push(file(
            Group::Docs,
            format!("{DIR}/delegation.md"),
            assets::delegation_md(),
            false,
        ));
        out.push(file(
            Group::Docs,
            format!("{DIR}/context.md"),
            crate::brief::context_template(project),
            true,
        ));
        out.push(file(
            Group::Docs,
            format!("{DIR}/decisions.md"),
            crate::brief::DECISION_LOG_HEADER.into(),
            true,
        ));
    }
    if settings.always_on {
        out.push(file(
            Group::Docs,
            format!("{DIR}/always-on.md"),
            assets::ALWAYS_ON.into(),
            false,
        ));
    }
    if settings.agents {
        for agent in assets::agents() {
            if hosts.contains(&Host::Claude) {
                out.push(file(
                    Group::Runtime,
                    format!(".claude/agents/mm-{}.md", agent.name),
                    agent.claude_file(),
                    false,
                ));
            }
            if hosts.iter().any(|h| *h != Host::Claude) {
                out.push(file(
                    Group::Runtime,
                    format!("{DIR}/agents/{}.md", agent.name),
                    agent.neutral_file(),
                    false,
                ));
            }
        }
    }
    if hosts.contains(&Host::Claude) {
        let hook = |event, name: &str| Artifact {
            group: Group::Runtime,
            rel: ".claude/settings.json".into(),
            kind: Kind::Hook {
                event,
                command: hook_command(name),
            },
        };
        if settings.route_gate {
            out.push(hook("UserPromptSubmit", "route-gate"));
        }
        if settings.session_start {
            out.push(hook("SessionStart", "session-start"));
        }
        if settings.subagent_context {
            out.push(hook("SubagentStart", "subagent-context"));
        }
        if settings.metrics {
            for event in ["Stop", "SubagentStart", "SubagentStop"] {
                out.push(hook(event, "metrics"));
            }
        }
        let mcp = |name, value| Artifact {
            group: Group::Runtime,
            rel: ".mcp.json".into(),
            kind: Kind::Mcp { name, value },
        };
        if settings.codecalc {
            out.push(mcp("codecalc", json!({ "command": "codecalc", "args": ["mcp"] })));
        }
        if settings.reliquary_tc {
            out.push(mcp(
                "reliquary-tc",
                json!({ "command": "reliquary-tc", "args": ["mcp"] }),
            ));
        }
        if settings.context7 {
            out.push(mcp(
                "context7",
                json!({ "command": "npx", "args": ["-y", "@upstash/context7-mcp"] }),
            ));
        }
    }
    out
}

// ---- guards ----

/// Home-level configuration is never written: not the home folder itself, nor a configuration folder inside it.
fn refuse_home(root: &Path, home: Option<&Path>) -> anyhow::Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("`{}` is not a folder", root.display()))?;
    if !root.is_dir() {
        bail!("`{}` is not a folder", root.display());
    }
    if root.parent().is_none() {
        bail!("refusing to install into a drive or filesystem root");
    }
    let home = match home {
        Some(h) => Some(h.to_path_buf()),
        None => std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from),
    };
    if let Some(home) = home.and_then(|h| h.canonicalize().ok()) {
        if root == home {
            bail!("refusing to install into the home folder: that is home-level configuration; pick a project folder");
        }
        if let Ok(inside) = root.strip_prefix(&home) {
            if let Some(Component::Normal(name)) = inside.components().next() {
                let name = name.to_string_lossy();
                if name.starts_with('.') {
                    bail!("refusing to install into `{name}` in the home folder: that is home-level configuration");
                }
            }
        }
    }
    Ok(())
}

// ---- state ----

struct Ctx {
    root: PathBuf,
    dry: bool,
    stamp: String,
    backed: BTreeSet<String>,
    steps: Vec<Step>,
}

impl Ctx {
    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn read(&self, rel: &str) -> anyhow::Result<Option<String>> {
        match std::fs::read(self.path(rel)) {
            Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {rel}")),
        }
    }

    fn step(&mut self, action: Action, rel: &str, detail: &str) {
        self.steps.push(Step {
            action,
            path: rel.into(),
            detail: detail.into(),
        });
    }

    /// Copies a file that exists to the backup folder, once per run.
    fn backup(&mut self, rel: &str) -> anyhow::Result<()> {
        if self.dry || !self.path(rel).is_file() || !self.backed.insert(rel.to_string()) {
            return Ok(());
        }
        let to = self.root.join(DIR).join("backups").join(&self.stamp).join(rel);
        if let Some(dir) = to.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::copy(self.path(rel), to).with_context(|| format!("backing up {rel}"))?;
        Ok(())
    }

    fn write(&mut self, rel: &str, text: &str) -> anyhow::Result<()> {
        if self.dry {
            return Ok(());
        }
        let p = self.path(rel);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&p, text).with_context(|| format!("writing {rel}"))
    }

    fn delete(&mut self, rel: &str) -> anyhow::Result<()> {
        if self.dry {
            return Ok(());
        }
        std::fs::remove_file(self.path(rel)).with_context(|| format!("removing {rel}"))?;
        // Folders go only when they are empty.
        let mut dir = self.path(rel).parent().map(Path::to_path_buf);
        while let Some(d) = dir {
            if d == self.root || std::fs::remove_dir(&d).is_err() {
                break;
            }
            dir = d.parent().map(Path::to_path_buf);
        }
        Ok(())
    }
}

fn load_manifest(root: &Path) -> anyhow::Result<Option<Manifest>> {
    match std::fs::read_to_string(root.join(MANIFEST)) {
        Ok(text) => Ok(Some(
            serde_json::from_str(&text).context("the manifest does not read; fix or delete it")?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn region(text: &str) -> Option<(usize, usize, String)> {
    let start = text.find(BEGIN)?;
    let end_at = start + text[start..].find(END)?;
    let inner = text[start + BEGIN.len()..end_at]
        .trim_matches('\n')
        .trim_end()
        .to_string();
    Some((start, end_at + END.len(), inner))
}

fn parse_json(rel: &str, text: Option<String>) -> anyhow::Result<Value> {
    match text {
        None => Ok(json!({})),
        Some(t) if t.trim().is_empty() => Ok(json!({})),
        Some(t) => {
            let v: Value =
                serde_json::from_str(&t).with_context(|| format!("{rel} is not valid JSON; fix it first"))?;
            if !v.is_object() {
                bail!("{rel} is not a JSON object");
            }
            Ok(v)
        }
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

fn entry(a: &Artifact, hash: String) -> Entry {
    let (kind, name, command) = match &a.kind {
        Kind::File { .. } => ("file", None, None),
        Kind::Block { .. } => ("block", None, None),
        Kind::Hook { event, command } => ("hook", Some(event.to_string()), Some(command.clone())),
        Kind::Mcp { name, .. } => ("mcp", Some(name.to_string()), None),
    };
    Entry {
        kind: kind.into(),
        group: a.group,
        rel: a.rel.clone(),
        hash,
        name,
        command,
    }
}

/// Makes one wanted artifact true. Returns the manifest entry to keep (none when it is not ours).
fn apply_artifact(ctx: &mut Ctx, a: &Artifact, old: Option<&Entry>) -> anyhow::Result<Option<Entry>> {
    let rel = a.rel.as_str();
    match &a.kind {
        Kind::File { content, create_only } => {
            let new_hash = sha256_hex(content.as_bytes());
            let Some(current) = ctx.read(rel)? else {
                ctx.write(rel, content)?;
                ctx.step(Action::Create, rel, "");
                return Ok(Some(entry(a, new_hash)));
            };
            let cur_hash = sha256_hex(current.as_bytes());
            match old {
                Some(o) if cur_hash == o.hash => {
                    if cur_hash == new_hash || *create_only {
                        ctx.step(Action::Unchanged, rel, "");
                        return Ok(Some(entry(a, cur_hash)));
                    }
                    ctx.backup(rel)?;
                    ctx.write(rel, content)?;
                    ctx.step(Action::Update, rel, "");
                    Ok(Some(entry(a, new_hash)))
                }
                Some(o) => {
                    ctx.step(Action::KeepEdited, rel, "edited since it was written");
                    Ok(Some(entry(a, o.hash.clone())))
                }
                None if cur_hash == new_hash => {
                    ctx.step(Action::Unchanged, rel, "");
                    Ok(Some(entry(a, cur_hash)))
                }
                None if *create_only => {
                    ctx.step(Action::KeepExisting, rel, "already there");
                    Ok(None)
                }
                None => {
                    ctx.backup(rel)?;
                    ctx.write(rel, content)?;
                    ctx.step(Action::Update, rel, "replaced a file that was not ours (backed up)");
                    Ok(Some(entry(a, new_hash)))
                }
            }
        }
        Kind::Block { content } => {
            let new_hash = sha256_hex(content.as_bytes());
            let block = format!("{BEGIN}\n{content}\n{END}");
            let Some(text) = ctx.read(rel)? else {
                ctx.write(rel, &format!("{block}\n"))?;
                ctx.step(Action::Create, rel, "rules block");
                return Ok(Some(entry(a, new_hash)));
            };
            match region(&text) {
                Some((_, _, inner)) if inner == *content => {
                    ctx.step(Action::Unchanged, rel, "rules block");
                    Ok(Some(entry(a, new_hash)))
                }
                Some((start, end, inner)) => {
                    if old.is_some_and(|o| o.hash != sha256_hex(inner.as_bytes())) {
                        ctx.step(Action::KeepEdited, rel, "rules block edited since it was written");
                        return Ok(old.cloned());
                    }
                    ctx.backup(rel)?;
                    ctx.write(rel, &format!("{}{block}{}", &text[..start], &text[end..]))?;
                    ctx.step(Action::Update, rel, "rules block");
                    Ok(Some(entry(a, new_hash)))
                }
                None => {
                    ctx.backup(rel)?;
                    let head = text.trim_end();
                    let joined = if head.is_empty() {
                        format!("{block}\n")
                    } else {
                        format!("{head}\n\n{block}\n")
                    };
                    ctx.write(rel, &joined)?;
                    ctx.step(Action::Update, rel, "rules block added");
                    Ok(Some(entry(a, new_hash)))
                }
            }
        }
        Kind::Hook { event, command } => {
            let mut doc = parse_json(rel, ctx.read(rel)?)?;
            let existed = ctx.path(rel).is_file();
            let groups = doc
                .as_object_mut()
                .expect("checked")
                .entry("hooks")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .with_context(|| format!("`hooks` in {rel} is not an object"))?
                .entry(event.to_string())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .with_context(|| format!("`hooks.{event}` in {rel} is not a list"))?;
            let present = groups.iter().any(|g| {
                g["hooks"]
                    .as_array()
                    .is_some_and(|hs| hs.iter().any(|h| h["command"].as_str() == Some(command)))
            });
            let detail = format!("{event} hook");
            let hash = sha256_hex(command.as_bytes());
            if present {
                if old.is_some() {
                    ctx.step(Action::Unchanged, rel, &detail);
                    return Ok(Some(entry(a, hash)));
                }
                ctx.step(Action::KeepExisting, rel, &format!("{detail} already there"));
                return Ok(None);
            }
            groups.push(json!({ "hooks": [{ "type": "command", "command": command, "timeout": 5 }] }));
            ctx.backup(rel)?;
            ctx.write(rel, &pretty(&doc))?;
            ctx.step(if existed { Action::Update } else { Action::Create }, rel, &detail);
            Ok(Some(entry(a, hash)))
        }
        Kind::Mcp { name, value } => {
            let mut doc = parse_json(rel, ctx.read(rel)?)?;
            let existed = ctx.path(rel).is_file();
            let new_hash = sha256_hex(value.to_string().as_bytes());
            let servers = doc
                .as_object_mut()
                .expect("checked")
                .entry("mcpServers")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .with_context(|| format!("`mcpServers` in {rel} is not an object"))?;
            let detail = format!("MCP server {name}");
            if let Some(cur) = servers.get(*name) {
                let cur_hash = sha256_hex(cur.to_string().as_bytes());
                if cur == value {
                    ctx.step(Action::Unchanged, rel, &detail);
                    return Ok(old.map(|_| entry(a, new_hash)));
                }
                if old.is_none_or(|o| o.hash != cur_hash) {
                    ctx.step(
                        Action::KeepExisting,
                        rel,
                        &format!("{detail} is already set up differently"),
                    );
                    return Ok(old.cloned());
                }
            }
            servers.insert(name.to_string(), value.clone());
            ctx.backup(rel)?;
            ctx.write(rel, &pretty(&doc))?;
            ctx.step(if existed { Action::Update } else { Action::Create }, rel, &detail);
            Ok(Some(entry(a, new_hash)))
        }
    }
}

/// Takes back what an old entry installed, unless it was edited.
fn remove_entry(ctx: &mut Ctx, e: &Entry) -> anyhow::Result<()> {
    let rel = e.rel.as_str();
    let Some(text) = ctx.read(rel)? else {
        return Ok(());
    };
    match e.kind.as_str() {
        "file" => {
            if sha256_hex(text.as_bytes()) == e.hash {
                ctx.backup(rel)?;
                ctx.delete(rel)?;
                ctx.step(Action::Remove, rel, "");
            } else {
                ctx.step(Action::KeepEdited, rel, "edited since it was written");
            }
        }
        "block" => match region(&text) {
            Some((start, end, inner)) if sha256_hex(inner.as_bytes()) == e.hash => {
                ctx.backup(rel)?;
                let rest = format!("{}{}", text[..start].trim_end(), &text[end..]);
                if rest.trim().is_empty() {
                    ctx.delete(rel)?;
                } else {
                    ctx.write(rel, &(rest.trim_end().to_string() + "\n"))?;
                }
                ctx.step(Action::Remove, rel, "rules block");
            }
            Some(_) => ctx.step(Action::KeepEdited, rel, "rules block edited since it was written"),
            None => {}
        },
        "hook" => {
            let mut doc = parse_json(rel, Some(text))?;
            let (event, command) = (
                e.name.clone().unwrap_or_default(),
                e.command.clone().unwrap_or_default(),
            );
            let mut found = false;
            if let Some(groups) = doc["hooks"][&event].as_array_mut() {
                for g in groups.iter_mut() {
                    if let Some(hs) = g["hooks"].as_array_mut() {
                        let before = hs.len();
                        hs.retain(|h| h["command"].as_str() != Some(command.as_str()));
                        found |= hs.len() != before;
                    }
                }
                groups.retain(|g| g["hooks"].as_array().is_none_or(|h| !h.is_empty()));
            }
            if found {
                prune(&mut doc, "hooks", &event);
                ctx.backup(rel)?;
                write_or_delete_json(ctx, rel, &doc)?;
                ctx.step(Action::Remove, rel, &format!("{event} hook"));
            }
        }
        "mcp" => {
            let mut doc = parse_json(rel, Some(text))?;
            let name = e.name.clone().unwrap_or_default();
            match doc["mcpServers"].get(&name) {
                Some(cur) if sha256_hex(cur.to_string().as_bytes()) == e.hash => {
                    doc["mcpServers"].as_object_mut().expect("object").remove(&name);
                    prune(&mut doc, "mcpServers", "");
                    ctx.backup(rel)?;
                    write_or_delete_json(ctx, rel, &doc)?;
                    ctx.step(Action::Remove, rel, &format!("MCP server {name}"));
                }
                Some(_) => ctx.step(
                    Action::KeepEdited,
                    rel,
                    &format!("MCP server {name} edited since it was written"),
                ),
                None => {}
            }
        }
        _ => {}
    }
    Ok(())
}

/// Drops an emptied list (`section.key`) and an emptied section from a JSON object.
fn prune(doc: &mut Value, section: &str, key: &str) {
    if let Some(sec) = doc.get_mut(section).and_then(Value::as_object_mut) {
        if !key.is_empty() && sec.get(key).and_then(Value::as_array).is_some_and(Vec::is_empty) {
            sec.remove(key);
        }
        if sec.is_empty() {
            doc.as_object_mut().expect("object").remove(section);
        }
    }
}

fn write_or_delete_json(ctx: &mut Ctx, rel: &str, doc: &Value) -> anyhow::Result<()> {
    if doc.as_object().is_some_and(|o| o.is_empty()) {
        ctx.delete(rel)
    } else {
        ctx.write(rel, &pretty(doc))
    }
}

// ---- public operations ----

struct Plan {
    dry: bool,
    part: Part,
    level: Level,
    hosts: Vec<Host>,
    settings: Settings,
}

fn reconcile(root: &Path, plan: Plan, old: Option<Manifest>, wanted: Vec<Artifact>) -> anyhow::Result<Report> {
    let mut ctx = Ctx {
        root: root.to_path_buf(),
        dry: plan.dry,
        stamp: chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string(),
        backed: BTreeSet::new(),
        steps: Vec::new(),
    };
    // Every JSON file must read before anything is written.
    for a in wanted
        .iter()
        .filter(|a| matches!(a.kind, Kind::Hook { .. } | Kind::Mcp { .. }))
    {
        parse_json(&a.rel, ctx.read(&a.rel)?)?;
    }
    let old_entries = old.map(|m| m.entries).unwrap_or_default();
    let wanted_keys: BTreeSet<String> = wanted.iter().map(Artifact::key).collect();
    let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
    for (key, e) in &old_entries {
        if !plan.part.covers(e.group) {
            entries.insert(key.clone(), e.clone());
        } else if !wanted_keys.contains(key) {
            remove_entry(&mut ctx, e)?;
        }
    }
    for a in &wanted {
        if !plan.part.covers(a.group) {
            continue;
        }
        let key = a.key();
        if let Some(e) = apply_artifact(&mut ctx, a, old_entries.get(&key))? {
            entries.insert(key, e);
        }
    }
    if !plan.dry {
        if entries.is_empty() {
            let _ = std::fs::remove_file(root.join(MANIFEST));
            let _ = std::fs::remove_dir(root.join(DIR));
        } else {
            let manifest = Manifest {
                version: MANIFEST_VERSION,
                tool_version: env!("CARGO_PKG_VERSION").into(),
                level: plan.level,
                hosts: plan.hosts.clone(),
                settings: plan.settings,
                entries,
            };
            ctx.write(MANIFEST, &pretty(&serde_json::to_value(&manifest)?))?;
        }
    }
    let health = if plan.dry { None } else { check(root) };
    Ok(Report {
        dry_run: plan.dry,
        root: root.display().to_string(),
        hosts: plan.hosts,
        steps: ctx.steps,
        health,
    })
}

fn project_name(root: &Path) -> String {
    root.file_name()
        .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned())
}

/// Installs, or brings an earlier install in line with the settings (the settings are the whole truth: a part that
/// is off is taken back unless it was edited).
pub fn install(opts: &Options) -> anyhow::Result<Report> {
    refuse_home(&opts.root, opts.home.as_deref())?;
    let root = opts.root.canonicalize()?;
    let hosts = if opts.hosts.is_empty() {
        Host::detect(&root)
    } else {
        opts.hosts.clone()
    };
    let old = load_manifest(&root)?;
    let wanted = desired(&opts.settings, &hosts, &project_name(&root));
    let plan = Plan {
        dry: opts.dry_run,
        part: Part::All,
        level: opts.level,
        hosts,
        settings: opts.settings.clone(),
    };
    reconcile(&root, plan, old, wanted)
}

/// Re-writes the installed parts from the current texts, with the settings of the install.
pub fn update(root: &Path, part: Part, dry_run: bool, home: Option<&Path>) -> anyhow::Result<Report> {
    refuse_home(root, home)?;
    let root = root.canonicalize()?;
    let Some(old) = load_manifest(&root)? else {
        bail!("nothing is installed here (no {MANIFEST})");
    };
    let wanted = desired(&old.settings, &old.hosts, &project_name(&root));
    let plan = Plan {
        dry: dry_run,
        part,
        level: old.level,
        hosts: old.hosts.clone(),
        settings: old.settings.clone(),
    };
    reconcile(&root, plan, Some(old), wanted)
}

/// Takes back everything the manifest lists, except what was edited. Backups stay.
pub fn uninstall(root: &Path, dry_run: bool, home: Option<&Path>) -> anyhow::Result<Report> {
    refuse_home(root, home)?;
    let root = root.canonicalize()?;
    let Some(old) = load_manifest(&root)? else {
        bail!("nothing is installed here (no {MANIFEST})");
    };
    let plan = Plan {
        dry: dry_run,
        part: Part::All,
        level: old.level,
        hosts: old.hosts.clone(),
        settings: old.settings.clone(),
    };
    reconcile(&root, plan, Some(old), Vec::new())
}

fn on_path(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        ["", ".exe", ".cmd", ".bat"]
            .iter()
            .any(|ext| dir.join(format!("{program}{ext}")).is_file())
    })
}

/// Reads the manifest and checks that what it lists is still there, and what the owner has left to do. `None` when
/// nothing is installed.
pub fn check(root: &Path) -> Option<Health> {
    let manifest = load_manifest(root).ok()??;
    let mut health = Health::default();
    let mut add = |name: &str, ok: bool, detail: &str| {
        health.checks.push(Check {
            name: name.into(),
            ok,
            detail: detail.into(),
        })
    };
    for e in manifest.entries.values() {
        let text = std::fs::read_to_string(root.join(&e.rel)).ok();
        let label = format!("{} {}", e.kind, e.rel);
        let Some(text) = text else {
            add(&label, false, "missing");
            continue;
        };
        let name = e.name.as_deref().unwrap_or("-");
        match e.kind.as_str() {
            "file" => {
                let same = sha256_hex(text.as_bytes()) == e.hash;
                add(&label, true, if same { "as written" } else { "edited by you" });
            }
            "block" => add(&label, region(&text).is_some(), "rules block"),
            "hook" => {
                let ok =
                    text.contains(e.command.as_deref().unwrap_or("-")) && serde_json::from_str::<Value>(&text).is_ok();
                add(&format!("hook {name} {}", e.rel), ok, "");
            }
            _ => {
                let ok = serde_json::from_str::<Value>(&text).is_ok_and(|d| d["mcpServers"].get(name).is_some());
                add(&format!("mcp {name}"), ok, "");
            }
        }
    }
    let s = &manifest.settings;
    if s.route_gate || s.session_start || s.subagent_context || s.metrics {
        let ok = on_path("mm-agent");
        add(
            "mm-agent on PATH",
            ok,
            if ok {
                "found"
            } else {
                "hooks do nothing until it is found"
            },
        );
        if !ok {
            health
                .left_for_you
                .push("Put `mm-agent` on your PATH so the hooks can run.".into());
        }
    }
    for (on, program, label) in [
        (s.codecalc, "codecalc", "codecalc"),
        (s.reliquary_tc, "reliquary-tc", "reliquary-tc"),
        (s.context7, "npx", "context7 (npx)"),
    ] {
        if on {
            let ok = on_path(program);
            add(
                &format!("companion {label}"),
                ok,
                if ok { "found" } else { "program not found" },
            );
            if !ok {
                health
                    .left_for_you
                    .push(format!("Install `{program}` for the {label} companion."));
            }
        }
    }
    health
        .left_for_you
        .push("Sign in to your coding host if you have not (the installer cannot do that).".into());
    health
        .left_for_you
        .push("Fill in `.mm-agent/context.md` with what is true of this project.".into());
    if manifest.hosts.iter().any(|h| *h != Host::Claude) && s.agents {
        health.left_for_you.push(
            "Hosts other than Claude Code get the subagents as text in `.mm-agent/agents/`; register them in your host."
                .into(),
        );
    }
    if s.always_on {
        health
            .left_for_you
            .push("Follow `.mm-agent/always-on.md` yourself: the installer does not run it.".into());
    }
    Some(health)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(dir: &Path, level: Level) -> Options {
        let mut o = Options::new(dir, level);
        o.home = Some(dir.join("elsewhere-home"));
        o
    }

    fn actions(r: &Report, a: Action) -> usize {
        r.steps.iter().filter(|s| s.action == a).count()
    }

    fn read(dir: &Path, rel: &str) -> String {
        std::fs::read_to_string(dir.join(rel)).unwrap()
    }

    #[test]
    fn install_edit_update_uninstall() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("CLAUDE.md"), "# Mine\n\nKeep this.\n").unwrap();
        std::fs::create_dir_all(dir.join(".claude")).unwrap();
        std::fs::write(
            dir.join(".claude/settings.json"),
            r#"{"permissions":{"allow":["Bash(ls)"]},"hooks":{"Stop":[{"hooks":[{"type":"command","command":"my-own"}]}]}}"#,
        )
        .unwrap();

        let mut o = opts(dir, Level::Full);
        o.settings.context7 = true;
        let r = install(&o).unwrap();
        assert!(r.changed());
        let rules = read(dir, "CLAUDE.md");
        assert!(rules.starts_with("# Mine\n\nKeep this.\n") && rules.contains(BEGIN) && rules.contains(END));
        assert!(dir.join(".claude/agents/mm-builder.md").is_file());
        assert!(dir.join(".mm-agent/protocols/build.md").is_file());
        assert!(dir.join(".mm-agent/delegation.md").is_file());
        let settings: Value = serde_json::from_str(&read(dir, ".claude/settings.json")).unwrap();
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(settings["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert!(settings["hooks"]["UserPromptSubmit"]
            .to_string()
            .contains("mm-agent hook route-gate"));
        let mcp: Value = serde_json::from_str(&read(dir, ".mcp.json")).unwrap();
        assert!(mcp["mcpServers"]["context7"].is_object() && mcp["mcpServers"].get("codecalc").is_none());
        // The CLAUDE.md and settings.json that existed were backed up.
        let stamp = std::fs::read_dir(dir.join(".mm-agent/backups"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        assert!(stamp.path().join("CLAUDE.md").is_file() && stamp.path().join(".claude/settings.json").is_file());
        assert!(r.health.unwrap().checks.iter().any(|c| c.name.starts_with("hook")));

        // A second run changes nothing.
        let again = install(&o).unwrap();
        assert!(!again.changed(), "{:?}", again.steps);

        // Edits: a protocol, the rules block, and a user-owned template.
        std::fs::write(dir.join(".mm-agent/protocols/build.md"), "mine now").unwrap();
        std::fs::write(dir.join(".mm-agent/context.md"), "my context").unwrap();
        let edited = rules.replace("Orchestrator rules", "My rules");
        assert_ne!(edited, rules);
        std::fs::write(dir.join("CLAUDE.md"), &edited).unwrap();
        let up = update(dir, Part::All, false, o.home.as_deref()).unwrap();
        assert_eq!(actions(&up, Action::KeepEdited), 3, "{:?}", up.steps);
        assert_eq!(read(dir, ".mm-agent/protocols/build.md"), "mine now");
        assert_eq!(read(dir, "CLAUDE.md"), edited);
        assert_eq!(read(dir, ".mm-agent/context.md"), "my context");

        // Uninstall leaves what was edited and what was the user's own.
        let un = uninstall(dir, false, o.home.as_deref()).unwrap();
        assert!(actions(&un, Action::Remove) > 10);
        assert!(!dir.join(".claude/agents").exists());
        assert!(!dir.join(".mcp.json").exists());
        assert!(!dir.join(MANIFEST).exists());
        assert_eq!(read(dir, ".mm-agent/protocols/build.md"), "mine now");
        assert_eq!(read(dir, "CLAUDE.md"), edited);
        let settings: Value = serde_json::from_str(&read(dir, ".claude/settings.json")).unwrap();
        assert_eq!(settings["hooks"]["Stop"][0]["hooks"][0]["command"], "my-own");
        assert!(settings["hooks"].get("UserPromptSubmit").is_none());
        assert_eq!(settings["permissions"]["allow"][0], "Bash(ls)");
    }

    #[test]
    fn uninstall_of_an_untouched_install_leaves_the_project_as_it_was() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("AGENTS.md"), "# Notes\n").unwrap();
        let o = opts(dir, Level::Docs);
        install(&o).unwrap();
        assert!(read(dir, "AGENTS.md").contains(BEGIN));
        uninstall(dir, false, o.home.as_deref()).unwrap();
        assert_eq!(read(dir, "AGENTS.md"), "# Notes\n");
        assert!(!dir.join(".mm-agent/protocols").exists());
    }

    #[test]
    fn a_new_rules_file_is_removed_again() {
        let tmp = tempfile::tempdir().unwrap();
        let o = opts(tmp.path(), Level::Docs);
        install(&o).unwrap();
        assert!(tmp.path().join("AGENTS.md").is_file());
        uninstall(tmp.path(), false, o.home.as_deref()).unwrap();
        assert!(!tmp.path().join("AGENTS.md").exists());
    }

    #[test]
    fn dry_run_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = opts(tmp.path(), Level::Full);
        o.dry_run = true;
        let r = install(&o).unwrap();
        assert!(r.changed() && r.health.is_none());
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn settings_switch_parts_off() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = opts(tmp.path(), Level::Full);
        o.hosts = vec![Host::Claude];
        install(&o).unwrap();
        assert!(tmp.path().join(".claude/agents/mm-planner.md").is_file());
        o.settings.set("agents", false).unwrap();
        o.settings.set("metrics", false).unwrap();
        let r = install(&o).unwrap();
        assert!(actions(&r, Action::Remove) >= 8);
        assert!(!tmp.path().join(".claude/agents").exists());
        let s = read(tmp.path(), ".claude/settings.json");
        assert!(!s.contains("hook metrics") && s.contains("hook route-gate"));
        assert!(o.settings.set("nonsense", true).is_err());
    }

    #[test]
    fn update_can_be_limited_to_docs_or_runtime() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut o = opts(dir, Level::Full);
        o.hosts = vec![Host::Claude];
        install(&o).unwrap();
        // Make two files look like an older, unedited version: their hash in the manifest is that of the old text.
        let mut m: Value = serde_json::from_str(&read(dir, MANIFEST)).unwrap();
        for rel in [".mm-agent/box.md", ".claude/agents/mm-builder.md"] {
            std::fs::write(dir.join(rel), "old text").unwrap();
            m["entries"][format!("file:{rel}")]["hash"] = Value::String(sha256_hex(b"old text"));
        }
        std::fs::write(dir.join(MANIFEST), pretty(&m)).unwrap();
        let r = update(dir, Part::Docs, false, o.home.as_deref()).unwrap();
        assert_eq!(actions(&r, Action::Update), 1);
        assert_eq!(read(dir, ".claude/agents/mm-builder.md"), "old text");
        let r = update(dir, Part::Runtime, false, o.home.as_deref()).unwrap();
        assert_eq!(actions(&r, Action::Update), 1);
        assert_ne!(read(dir, ".claude/agents/mm-builder.md"), "old text");
    }

    #[test]
    fn home_level_configuration_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(home.join("proj")).unwrap();
        for bad in [home.clone(), home.join(".claude")] {
            let mut o = Options::new(&bad, Level::Docs);
            o.home = Some(home.clone());
            let e = install(&o).unwrap_err().to_string();
            assert!(e.contains("home"), "{e}");
        }
        let mut ok = Options::new(home.join("proj"), Level::Docs);
        ok.home = Some(home.clone());
        install(&ok).unwrap();
        assert!(!home.join("CLAUDE.md").exists() && !home.join(".claude/settings.json").exists());
        assert!(install(&Options::new(tmp.path().join("missing"), Level::Docs)).is_err());
    }

    #[test]
    fn invalid_json_stops_before_anything_is_written() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        std::fs::write(tmp.path().join(".claude/settings.json"), "{ not json").unwrap();
        let o = opts(tmp.path(), Level::Full);
        assert!(install(&o).is_err());
        assert!(!tmp.path().join(".mm-agent").exists());
    }

    #[test]
    fn a_users_own_mcp_entry_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join(".mcp.json"),
            r#"{"mcpServers":{"context7":{"command":"mine"}}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        let mut o = opts(tmp.path(), Level::Docs);
        o.settings.context7 = true;
        let r = install(&o).unwrap();
        assert_eq!(actions(&r, Action::KeepExisting), 1);
        uninstall(tmp.path(), false, o.home.as_deref()).unwrap();
        assert!(read(tmp.path(), ".mcp.json").contains("mine"));
    }

    #[test]
    fn other_hosts_get_neutral_agents_and_no_hooks() {
        let tmp = tempfile::tempdir().unwrap();
        let mut o = opts(tmp.path(), Level::Full);
        o.hosts = vec![Host::Gemini];
        install(&o).unwrap();
        assert!(tmp.path().join("GEMINI.md").is_file());
        assert!(tmp.path().join(".mm-agent/agents/builder.md").is_file());
        assert!(!tmp.path().join(".claude").exists());
    }

    #[test]
    fn detection_reads_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(Host::detect(tmp.path()), vec![Host::Agents]);
        std::fs::create_dir(tmp.path().join(".claude")).unwrap();
        std::fs::write(tmp.path().join("GEMINI.md"), "").unwrap();
        assert_eq!(Host::detect(tmp.path()), vec![Host::Claude, Host::Gemini]);
    }
}
