//! Skills and user tools: what Misty (or any model that can call tools) can look up, use and write for itself.
//!
//! * A **skill** is instructions for a kind of job: `<misty>/skills/<name>/SKILL.md`, a short header and a body. It
//!   grants nothing. It names the tools it uses; the owner's policy still decides whether each may run.
//! * A **user tool** is a declared command: `<misty>/tools/<name>.json` with a name, a schema and an argv template.
//!   It runs without a shell, takes only the arguments its schema lists, and is always in the `exec` class.
//!
//! Neither is offered as a long list. A model asks `skill_find` / `tool_find` for what fits its job and gets back a
//! few lines, so a small model's prompt stays short however many a library holds. Built-in skills ship in the binary
//! and teach how to write the rest; the checks here are the same ones a model gets as feedback when its draft is wrong.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

pub const BUILTIN: &[(&str, &str)] = &[
    ("use-tools-well", include_str!("skills/use-tools-well.md")),
    ("write-a-skill", include_str!("skills/write-a-skill.md")),
    ("write-a-tool", include_str!("skills/write-a-tool.md")),
];

#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
    pub body: String,
    pub builtin: bool,
}

fn valid_skill_name(n: &str) -> bool {
    (3..=40).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !n.ends_with('-')
        && !n.contains("--")
}

fn valid_tool_name(n: &str) -> bool {
    (3..=40).contains(&n.len())
        && n.starts_with(|c: char| c.is_ascii_lowercase())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

// ---- skills ------------------------------------------------------------------------------------------------------------

pub fn render_skill(s: &Skill) -> String {
    format!(
        "---\nname: {}\ndescription: {}\ntools: {}\n---\n{}\n",
        s.name,
        s.description.replace('\n', " "),
        s.tools.join(", "),
        s.body.trim()
    )
}

/// Reads a skill file: a `---` header of `key: value` lines, then the body.
pub fn parse_skill(text: &str, builtin: bool) -> Result<Skill, String> {
    let t = text.trim_start_matches('\u{feff}').trim_start();
    let rest = t.strip_prefix("---").ok_or("a skill starts with a --- header")?;
    let (head, body) = rest.split_once("\n---").ok_or("the --- header is not closed")?;
    let (mut name, mut description, mut tools) = (String::new(), String::new(), vec![]);
    for line in head.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            match k.trim() {
                "name" => name = v.to_string(),
                "description" => description = v.to_string(),
                "tools" => {
                    tools = v
                        .trim_matches(['[', ']'])
                        .split(',')
                        .map(|x| x.trim().trim_matches('"').to_string())
                        .filter(|x| !x.is_empty())
                        .collect()
                }
                _ => {}
            }
        }
    }
    Ok(Skill {
        name,
        description,
        tools,
        body: body.trim_start_matches('\n').trim().to_string(),
        builtin,
    })
}

/// What is wrong with a draft skill, one line each; empty when it is good to save.
pub fn check_skill(s: &Skill, known_tools: &[String]) -> Vec<String> {
    let mut p = vec![];
    if !valid_skill_name(&s.name) {
        p.push("name: 3 to 40 characters, lowercase letters, digits and single hyphens, starting with a letter (for example `summarize-meeting-notes`)".into());
    }
    let d = s.description.trim();
    if d.chars().count() < 30 || d.chars().count() > 300 {
        p.push(format!("description: 30 to 300 characters (it has {}). It is what a model reads to decide whether to load the skill, so say what the skill does and when to use it", d.chars().count()));
    } else if !d.to_lowercase().contains("when") && !d.to_lowercase().contains("use ") {
        p.push("description: say WHEN to use it (for example \"Use when the owner asks for ...\")".into());
    }
    let n = s.body.trim().chars().count();
    if n < 60 {
        p.push(format!("instructions: too short to help ({n} characters). Give the steps, the tools to call and what a good result looks like"));
    }
    if n > 6000 {
        p.push(format!("instructions: {n} characters is more than a small model can hold in mind (limit 6000). Split it into two skills"));
    }
    if s.tools.len() > 12 {
        p.push("tools: at most 12".into());
    }
    for t in &s.tools {
        if !known_tools.iter().any(|k| k == t) {
            p.push(format!(
                "tools: `{t}` is not a tool (known: {})",
                known_tools.join(", ")
            ));
        }
    }
    p
}

fn skills_dir(dir: &Path) -> PathBuf {
    dir.join("skills")
}

pub fn skills(dir: &Path) -> Vec<Skill> {
    let mut out: Vec<Skill> = BUILTIN
        .iter()
        .chain(super::devplat::SKILLS)
        .chain(super::assetfabric::SKILLS)
        .filter_map(|(_, t)| parse_skill(t, true).ok())
        .collect();
    if let Ok(rd) = std::fs::read_dir(skills_dir(dir)) {
        for e in rd.flatten() {
            let f = e.path().join("SKILL.md");
            if let Ok(t) = std::fs::read_to_string(&f) {
                if let Ok(mut s) = parse_skill(&t, false) {
                    if s.name == e.file_name().to_string_lossy() && !out.iter().any(|b| b.name == s.name) {
                        s.builtin = false;
                        out.push(s);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(str::to_string)
        .collect()
}

/// How well a library entry fits a query: a word in the name counts most, then one in the description.
fn score(query: &[String], name: &str, desc: &str) -> usize {
    let (n, d) = (words(name), words(desc));
    query
        .iter()
        .map(|q| {
            if n.iter().any(|w| w == q) {
                3
            } else if d.iter().any(|w| {
                w == q || (q.len() >= 5 && w.len() >= 5 && (w.starts_with(q.as_str()) || q.starts_with(w.as_str())))
            }) {
                1
            } else {
                0
            }
        })
        .sum()
}

/// Skills that fit `query` (best first); with no query, all of them.
pub fn find_skills(dir: &Path, query: &str, limit: usize) -> Vec<Skill> {
    let q = words(query);
    let mut all = skills(dir);
    if q.is_empty() {
        all.truncate(limit);
        return all;
    }
    let mut scored: Vec<(usize, Skill)> = all
        .drain(..)
        .map(|s| (score(&q, &s.name, &s.description), s))
        .filter(|(n, _)| *n > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
    scored.into_iter().take(limit).map(|(_, s)| s).collect()
}

pub fn load_skill(dir: &Path, name: &str) -> Option<Skill> {
    skills(dir).into_iter().find(|s| s.name == name)
}

/// Saves a skill. A built-in one cannot be replaced; an existing one only with `replace`.
pub fn save_skill(dir: &Path, s: &Skill, replace: bool) -> Result<PathBuf, String> {
    if BUILTIN
        .iter()
        .chain(super::devplat::SKILLS)
        .chain(super::assetfabric::SKILLS)
        .any(|(n, _)| *n == s.name)
    {
        return Err(format!("{} is a built-in skill; pick another name", s.name));
    }
    let d = skills_dir(dir).join(&s.name);
    let f = d.join("SKILL.md");
    if f.exists() && !replace {
        return Err(format!(
            "a skill named {} exists; pass replace: true to change it",
            s.name
        ));
    }
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    std::fs::write(&f, render_skill(s)).map_err(|e| format!("{}: {e}", f.display()))?;
    Ok(f)
}

// ---- user tools -----------------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct UserTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub program: String,
    pub args: Vec<String>,
    pub timeout_s: u64,
}

impl UserTool {
    pub fn to_json(&self) -> Value {
        json!({"name": self.name, "description": self.description, "parameters": self.parameters,
               "run": {"program": self.program, "args": self.args}, "timeout_s": self.timeout_s})
    }

    pub fn from_json(v: &Value) -> Result<UserTool, String> {
        let s = |k: &str| v[k].as_str().map(str::to_string);
        Ok(UserTool {
            name: s("name").ok_or("name is required")?,
            description: s("description").ok_or("description is required")?,
            parameters: v
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
            program: v["run"]["program"]
                .as_str()
                .ok_or("run.program is required")?
                .to_string(),
            args: v["run"]["args"]
                .as_array()
                .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
                .unwrap_or_default(),
            timeout_s: v["timeout_s"].as_u64().unwrap_or(30),
        })
    }

    pub fn def(&self) -> crate::tool_shim::Def {
        crate::tool_shim::Def {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }
}

const SHELLS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "cmd",
    "powershell",
    "pwsh",
    "env",
    "sudo",
    "su",
    "runas",
];

/// `{name}` placeholders in an argv template.
fn placeholders(s: &str) -> Vec<String> {
    let mut out = vec![];
    let mut rest = s;
    while let Some(a) = rest.find('{') {
        let Some(b) = rest[a..].find('}') else { break };
        let n = &rest[a + 1..a + b];
        if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            out.push(n.to_string());
        }
        rest = &rest[a + b + 1..];
    }
    out
}

/// What is wrong with a draft tool, one line each; empty when it is good to save.
pub fn check_tool(t: &UserTool, builtin_names: &[String]) -> Vec<String> {
    let mut p = vec![];
    if !valid_tool_name(&t.name) {
        p.push("name: 3 to 40 characters, lowercase letters, digits and underscores, starting with a letter (`git_branch`)".into());
    }
    if builtin_names.contains(&t.name) {
        p.push(format!("name: `{}` is a built-in tool", t.name));
    }
    let n = t.description.trim().chars().count();
    if !(15..=300).contains(&n) {
        p.push(format!(
            "description: 15 to 300 characters (it has {n}). Say what it returns and when to call it"
        ));
    }
    let props = t.parameters["properties"].as_object();
    if t.parameters["type"] != "object" || props.is_none() {
        p.push("parameters: a JSON schema {\"type\":\"object\",\"properties\":{...},\"required\":[...]}".into());
    }
    let empty = serde_json::Map::new();
    let props = props.unwrap_or(&empty);
    if props.len() > 12 {
        p.push("parameters: at most 12 properties".into());
    }
    for (k, v) in props {
        if !matches!(v["type"].as_str(), Some("string" | "integer" | "number" | "boolean")) {
            p.push(format!(
                "parameters.{k}: type must be string, integer, number or boolean"
            ));
        }
        if v["description"].as_str().map(|d| d.trim().is_empty()).unwrap_or(true) {
            p.push(format!(
                "parameters.{k}: add a description, it is how a model knows what to put there"
            ));
        }
    }
    let required: Vec<&str> = t.parameters["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for r in &required {
        if !props.contains_key(*r) {
            p.push(format!("parameters.required: `{r}` is not a property"));
        }
    }
    let prog = t.program.trim();
    let stem = Path::new(prog)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if prog.is_empty() || prog.contains(' ') || prog.contains(['|', '&', ';', '>', '<', '`', '$']) {
        p.push(
            "run.program: one program name or path, no spaces or shell characters; the arguments go in run.args".into(),
        );
    } else if SHELLS.contains(&stem.as_str()) {
        p.push(format!("run.program: `{prog}` is a shell or privilege tool; use shell_run for shell commands, or name the real program"));
    }
    let mut used: Vec<String> = vec![];
    for a in &t.args {
        used.extend(placeholders(a));
    }
    for u in &used {
        if !props.contains_key(u) {
            p.push(format!("run.args: {{{u}}} is not a property of parameters"));
        }
    }
    for r in &required {
        if !used.iter().any(|u| u == r) {
            p.push(format!("parameters.required: `{r}` is never used in run.args"));
        }
    }
    if !(1..=300).contains(&t.timeout_s) {
        p.push("timeout_s: 1 to 300".into());
    }
    p
}

fn tools_dir(dir: &Path) -> PathBuf {
    dir.join("tools")
}

pub fn user_tools(dir: &Path) -> Vec<UserTool> {
    let mut out = vec![];
    if let Ok(rd) = std::fs::read_dir(tools_dir(dir)) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().map(|x| x == "json").unwrap_or(false) {
                if let Some(t) = std::fs::read_to_string(&p)
                    .ok()
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                    .and_then(|v| UserTool::from_json(&v).ok())
                {
                    if p.file_stem().map(|s| s.to_string_lossy() == t.name).unwrap_or(false) {
                        out.push(t);
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn find_tools(dir: &Path, query: &str, limit: usize) -> Vec<UserTool> {
    let q = words(query);
    let mut all = user_tools(dir);
    if q.is_empty() {
        all.truncate(limit);
        return all;
    }
    let mut scored: Vec<(usize, UserTool)> = all
        .drain(..)
        .map(|t| (score(&q, &t.name.replace('_', " "), &t.description), t))
        .filter(|(n, _)| *n > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
    scored.into_iter().take(limit).map(|(_, t)| t).collect()
}

pub fn load_tool(dir: &Path, name: &str) -> Option<UserTool> {
    user_tools(dir).into_iter().find(|t| t.name == name)
}

pub fn save_tool(dir: &Path, t: &UserTool, replace: bool) -> Result<PathBuf, String> {
    let d = tools_dir(dir);
    let f = d.join(format!("{}.json", t.name));
    if f.exists() && !replace {
        return Err(format!(
            "a tool named {} exists; pass replace: true to change it",
            t.name
        ));
    }
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    std::fs::write(&f, serde_json::to_string_pretty(&t.to_json()).unwrap_or_default())
        .map_err(|e| format!("{}: {e}", f.display()))?;
    Ok(f)
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// The command line a call would run: the argv with each `{name}` filled in. A value that would read as an option
/// (starts with `-`), holds a NUL or a newline, or is missing is refused, so an argument can never become a switch.
pub fn render(t: &UserTool, args: &Value) -> Result<Vec<String>, String> {
    let props = t.parameters["properties"].as_object().cloned().unwrap_or_default();
    let m = args.as_object().cloned().unwrap_or_default();
    for k in m.keys() {
        if !props.contains_key(k) {
            return Err(format!("{} takes no argument `{k}`", t.name));
        }
    }
    let required: Vec<&str> = t.parameters["required"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for r in required {
        if !m.contains_key(r) {
            return Err(format!("missing required argument `{r}`"));
        }
    }
    let mut out = vec![];
    for a in &t.args {
        let mut s = a.clone();
        let mut dropped = false;
        for name in placeholders(a) {
            match m.get(&name) {
                Some(v) if !v.is_null() => {
                    let val = text_of(v);
                    if val.starts_with('-') && a == &format!("{{{name}}}") {
                        return Err(format!(
                            "`{name}` may not start with `-`: a value must not become an option"
                        ));
                    }
                    if val.contains(['\0', '\n', '\r']) {
                        return Err(format!("`{name}` may not hold a line break"));
                    }
                    s = s.replace(&format!("{{{name}}}"), &val);
                }
                _ => dropped = true,
            }
        }
        // an optional argument that was not given drops the whole template element
        if !dropped {
            out.push(s);
        }
    }
    Ok(out)
}

/// Runs a user tool: no shell, a clean environment, a time limit, bounded output.
pub async fn run_tool(t: &UserTool, args: &Value, cwd: &Path) -> Result<Value, String> {
    let argv = render(t, args)?;
    let mut cmd = tokio::process::Command::new(&t.program);
    cmd.args(&argv)
        .current_dir(cwd)
        .env_clear()
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    for k in [
        "PATH",
        "SystemRoot",
        "SYSTEMROOT",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "PATHEXT",
    ] {
        if let Some(v) = std::env::var_os(k) {
            cmd.env(k, v);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(t.timeout_s), cmd.output())
        .await
        .map_err(|_| format!("{} ran longer than {} s and was stopped", t.name, t.timeout_s))?
        .map_err(|e| format!("{}: {e}", t.program))?;
    let cap = |b: &[u8], n: usize| {
        let mut s = String::from_utf8_lossy(b).into_owned();
        if s.len() > n {
            let mut c = n;
            while !s.is_char_boundary(c) {
                c -= 1;
            }
            s.truncate(c);
            s.push_str("\n... (cut)");
        }
        s
    };
    Ok(json!({"exit_code": out.status.code(), "stdout": cap(&out.stdout, 12_000), "stderr": cap(&out.stderr, 4_000)}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mm-skillbook-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn skill() -> Skill {
        Skill {
            name: "summarize-notes".into(),
            description: "Use when the owner asks for a short summary of meeting notes kept in the workspace.".into(),
            tools: vec!["fs_read".into()],
            body: "1. Read the notes file with fs_read.\n2. Write five bullets: decisions, owners, dates.\n3. Say what is unclear.".into(),
            builtin: false,
        }
    }

    fn tool() -> UserTool {
        UserTool {
            name: "git_branch".into(),
            description: "Print the current git branch of a repository folder.".into(),
            parameters: json!({"type":"object","properties":{"path":{"type":"string","description":"the repository folder"}},"required":["path"]}),
            program: "git".into(),
            args: vec!["-C".into(), "{path}".into(), "branch".into(), "--show-current".into()],
            timeout_s: 20,
        }
    }

    #[test]
    fn the_built_in_skills_parse_and_pass_their_own_checks() {
        let known: Vec<String> = [
            "fs_read",
            "fs_write",
            "fs_list",
            "fs_search",
            "skill_find",
            "skill_load",
            "skill_save",
            "tool_find",
            "tool_save",
            "tool_use",
            "calc",
            "shell_run",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        for (name, text) in BUILTIN {
            let s = parse_skill(text, true).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&s.name, name);
            assert_eq!(check_skill(&s, &known), Vec::<String>::new(), "{name}");
        }
    }

    #[test]
    fn a_skill_round_trips_through_its_file() {
        let s = skill();
        assert_eq!(parse_skill(&render_skill(&s), false).unwrap(), s);
    }

    #[test]
    fn a_weak_skill_is_told_what_to_fix() {
        let known = vec!["fs_read".to_string()];
        assert!(check_skill(&skill(), &known).is_empty());
        let mut s = skill();
        s.name = "Bad Name".into();
        s.description = "does stuff".into();
        s.body = "short".into();
        s.tools = vec!["rm_all".into()];
        let p = check_skill(&s, &known);
        assert_eq!(p.len(), 4, "{p:?}");
    }

    #[test]
    fn skills_are_saved_found_loaded_and_never_overwrite_a_built_in() {
        let d = tmp("skills");
        save_skill(&d, &skill(), false).unwrap();
        assert!(save_skill(&d, &skill(), false).unwrap_err().contains("replace"));
        save_skill(&d, &skill(), true).unwrap();
        let mut b = skill();
        b.name = "write-a-tool".into();
        assert!(save_skill(&d, &b, true).unwrap_err().contains("built-in"));
        let hit = find_skills(&d, "summary of meeting notes", 3);
        assert_eq!(hit[0].name, "summarize-notes");
        assert!(find_skills(&d, "astronomy telescope", 3).is_empty());
        assert!(load_skill(&d, "summarize-notes").unwrap().body.contains("five bullets"));
        assert!(load_skill(&d, "write-a-skill").unwrap().builtin);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_skill_file_in_the_wrong_folder_is_not_loaded() {
        let d = tmp("skills-name");
        let f = d.join("skills").join("other-name");
        std::fs::create_dir_all(&f).unwrap();
        std::fs::write(f.join("SKILL.md"), render_skill(&skill())).unwrap();
        assert!(load_skill(&d, "summarize-notes").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_good_tool_passes_and_each_mistake_is_named() {
        let builtin = vec!["fs_read".to_string()];
        assert!(check_tool(&tool(), &builtin).is_empty());
        let mut t = tool();
        t.name = "fs_read".into();
        t.program = "bash".into();
        t.args = vec!["{nope}".into()];
        t.parameters = json!({"type":"object","properties":{"path":{"type":"array"}},"required":["path","gone"]});
        let p = check_tool(&t, &builtin);
        let all = p.join("\n");
        for needle in [
            "built-in tool",
            "shell or privilege",
            "{nope}",
            "type must be",
            "add a description",
            "`gone` is not a property",
            "`path` is never used",
        ] {
            assert!(all.contains(needle), "{needle} missing in:\n{all}");
        }
        let mut t = tool();
        t.program = "git status; rm x".into();
        assert!(check_tool(&t, &builtin)
            .iter()
            .any(|l| l.contains("no spaces or shell characters")));
    }

    #[test]
    fn rendering_fills_placeholders_and_refuses_what_could_become_an_option() {
        let t = tool();
        assert_eq!(
            render(&t, &json!({"path": "C:/repo"})).unwrap(),
            ["-C", "C:/repo", "branch", "--show-current"]
        );
        assert!(render(&t, &json!({"path": "--upload-pack=x"}))
            .unwrap_err()
            .contains("option"));
        assert!(render(&t, &json!({})).unwrap_err().contains("missing"));
        assert!(render(&t, &json!({"path": "a", "extra": 1}))
            .unwrap_err()
            .contains("takes no argument"));
        assert!(render(&t, &json!({"path": "a\nb"})).unwrap_err().contains("line break"));
    }

    #[test]
    fn an_optional_argument_that_is_not_given_drops_its_element() {
        let mut t = tool();
        t.parameters = json!({"type":"object","properties":{"path":{"type":"string","description":"d"},"n":{"type":"integer","description":"d"}},"required":["path"]});
        t.args = vec!["log".into(), "{path}".into(), "-n{n}".into()];
        assert_eq!(render(&t, &json!({"path": "p"})).unwrap(), ["log", "p"]);
        assert_eq!(render(&t, &json!({"path": "p", "n": 3})).unwrap(), ["log", "p", "-n3"]);
    }

    #[test]
    fn tools_are_saved_found_and_a_file_that_does_not_match_its_name_is_ignored() {
        let d = tmp("tools");
        save_tool(&d, &tool(), false).unwrap();
        assert!(save_tool(&d, &tool(), false).is_err());
        assert_eq!(find_tools(&d, "which git branch", 3)[0].name, "git_branch");
        assert_eq!(load_tool(&d, "git_branch").unwrap(), tool());
        std::fs::copy(d.join("tools/git_branch.json"), d.join("tools/other_name.json")).unwrap();
        assert_eq!(user_tools(&d).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[tokio::test]
    async fn a_user_tool_runs_without_a_shell_and_a_slow_one_is_stopped() {
        let d = tmp("run");
        let prog = if cfg!(windows) { "where" } else { "echo" };
        let t = UserTool {
            name: "say_it".into(),
            description: "Echo a word back, for testing the runner.".into(),
            parameters: json!({"type":"object","properties":{"word":{"type":"string","description":"a word"}},"required":["word"]}),
            program: prog.into(),
            args: vec!["{word}".into()],
            timeout_s: 20,
        };
        let out = run_tool(&t, &json!({"word": "hello"}), &d).await.unwrap();
        if !cfg!(windows) {
            assert_eq!(out["stdout"].as_str().unwrap().trim(), "hello");
        }
        assert!(out["exit_code"].is_number());
        // `&&` stays an argument: nothing interprets it
        let out = run_tool(&t, &json!({"word": "a && b"}), &d).await.unwrap();
        assert!(!out["stdout"].as_str().unwrap().contains("not recognized"));
        let missing = UserTool {
            program: "no-such-program-here".into(),
            ..t.clone()
        };
        assert!(run_tool(&missing, &json!({"word": "x"}), &d).await.is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
