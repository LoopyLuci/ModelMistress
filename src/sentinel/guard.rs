//! Command safety: would this shell command destroy something it should not? Pure functions, no I/O, so Misty's
//! `shell_run`, the `sentinel.check` operation and any other caller share one judgment.
//!
//! Ported from AgentSentinel's `agent_sentinel/recovery/safety.py` (MIT, the owner's own project), rule for rule, with the
//! same test cases (see the tests below). The rules come from real incidents. On 2026-10-04 and 2026-10-06 two swarm
//! agents ran `$home = "<temp dir>"; Remove-Item -Recurse -Force $home` in PowerShell. `$home` is a read-only automatic
//! variable, so the assignment failed, `$home` stayed the user's profile folder, and the delete ran against
//! `C:\Users\<name>`.
//!
//! Levels: `block` (never run this unattended), `warn` (a person should look), `ok`.
//!
//! The judgment is on the text of the command. What it cannot see (a script file, `eval`, a path built at run time)
//! is not judged; a delete of a variable is a `warn`, never silently `ok`.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

/// PowerShell automatic variables that cannot be assigned: an assignment fails and the variable keeps its real value.
const PS_READONLY: &[&str] = &[
    "home",
    "pshome",
    "pid",
    "host",
    "shellid",
    "iswindows",
    "islinux",
    "ismacos",
    "iscoreclr",
    "executioncontext",
    "true",
    "false",
    "null",
];

/// Folders whose loss is unrecoverable or locks the owner out: never delete anything inside them unattended.
const CREDENTIAL_DIRS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".abp-release",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".claude",
    ".config",
    "Local Extension Settings",
    "Login Data",
    "Wallet",
    "keystore",
];

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("guard pattern {p}: {e}"))
}

static PS_DELETE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s;{(|&])(remove-item|rm|ri|del|erase|rd|rmdir)\b(?P<args>[^;\n\r|}]*)"));
static CMD_DELETE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s;&|(])(rd|rmdir|del|erase)\s+(?P<args>(?:/[a-z]\s+)*[^&|\n\r]*)"));
static SH_RM: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s;&|(])rm\s+(?P<args>[^;&|\n\r]*)"));
static PY_RMTREE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:shutil\.rmtree|os\.removedirs)\((?P<args>[^;\n]*)"));
static PY_HOME_ARG: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"(?i)^\s*(?:\w+\.)*(?:path\.home\(\)|expanduser\(\s*['"]~['"]\s*\)|environ\[\s*['"](?:userprofile|home)['"]\s*\])\s*\)"#,
    )
});
static PY_LITERAL: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*r?['"]([^'"]+)['"]\s*\)"#));
static FIND_DELETE: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|[\s;&|(])find\s+(?P<args>[^;&|\n\r]*?)\s-delete\b"));
static GIT_DESTRUCTIVE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\bgit\s+(?:reset\s+--hard|clean\s+-[a-z]*f[a-z]*d|clean\s+-[a-z]*d[a-z]*f|push\s+(?:[^;&|\n]*\s)?(?:--force\b|-f\b)|checkout\s+--\s+\.|restore\s+--source)",
    )
});
static DISK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)\b(format(?:-volume)?\s+[a-z]:|diskpart|cipher\s+/w|vssadmin\s+delete|wbadmin\s+delete|clear-disk|initialize-disk|remove-partition|mkfs(?:\.\w+)?\s|dd\s+[^;\n]*of=/dev/)",
    )
});
// Windows state that is not a file: registry, services and tasks, WSL distros, Docker volumes, ACLs.
static REG_DELETE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s;&|(])reg(?:\.exe)?\s+delete\s+(?P<args>[^;&|\n\r]*)"));
static REG_KEY: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)^(?:hkcu|hkey_current_user)(?::)?\\software(?:\\|$)|^(?:hklm|hkey_local_machine)(?::)?(?:\\|$)")
});
static SERVICE_TASK: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s;&|(])(schtasks(?:\.exe)?\s+/delete\b|sc(?:\.exe)?\s+delete\b|unregister-scheduledtask\b|remove-service\b)",
    )
});
static WSL: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s;&|(])(wsl(?:\.exe)?\s+(?:[^;&|\n]*\s)?--(?:unregister|uninstall)\b|wslconfig(?:\.exe)?\s+/unregister\b)",
    )
});
static DOCKER: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s;&|(])docker\s+(?P<sub>volume\s+(?:rm|remove|prune)|system\s+prune|image\s+prune|compose\s+down|container\s+prune)\b(?P<args>[^;&|\n\r]*)",
    )
});
static DOCKER_VOLUMES: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)(?:--volumes|-v)\b"));
static ACL: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s;&|(])(?P<verb>takeown|icacls)(?:\.exe)?\s+(?P<args>[^;&|\n\r]*)"));
static ACL_GRANT: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)/grant(?::r)?\s+(?:everyone|\*s-1-1-0|users|\*s-1-5-32-545):\(?[a-z(),]*f"));
static ROBOCOPY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)(?:^|[\s;&|(])robocopy(?:\.exe)?\s+(?P<args>[^;&|\n\r]*)"));
static CACHE_PURGE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?i)(?:^|[\s;&|(])(npm\s+cache\s+clean\b[^;&|\n]*--force|pip3?\s+cache\s+purge\b|yarn\s+cache\s+clean\b|pnpm\s+store\s+prune\b)",
    )
});
static RECURSE_PS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|\s)-r(?:e(?:c(?:u(?:r(?:s(?:e)?)?)?)?)?)?\b"));
static RECURSE_CMD: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)(?:^|\s)/s\b"));
static RECURSE_SH: LazyLock<Regex> = LazyLock::new(|| re(r"(?:^|\s)(?:-[a-zA-Z]*[rR][a-zA-Z]*|--recursive)\b"));
static SH_SHORT_FLAGS: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+-[a-zA-Z]*[rf]"));
static PS_LONG_FLAGS: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)-recurse|-force"));
static PS_ASSIGN: LazyLock<Regex> = LazyLock::new(|| re(r"(?im)(?:^|[;{(\n]|\bthen\b)\s*\$(\w+)\s*="));
static PS_SET_VARIABLE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)set-variable\s+(?:-name\s+)?['"]?(home|pshome)\b"#));
static SET_NOUNSET: LazyLock<Regex> = LazyLock::new(|| re(r"set\s+-[a-z]*u"));
static VAR_PREFIX: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^\$(\w+)"));
static SH_VAR_PATH: LazyLock<Regex> = LazyLock::new(|| re(r"^\$\{?(\w+)\}?/"));
static SH_GUARDED_VAR: LazyLock<Regex> = LazyLock::new(|| re(r"\$\{\w+:\?"));
static DRIVE_SLASH: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^[a-z]:[\\/]"));
static DRIVE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)^[a-z]:"));
static SWITCH_SLASH: LazyLock<Regex> = LazyLock::new(|| re(r"^/[a-zA-Z]$"));

/// Targets that mean "the whole home folder" (or a drive root) in each shell.
static HOME_TARGETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)^\$(?:home|env:userprofile|env:homepath|env:home)\\?/?$",
        r"(?i)^%(?:userprofile|homepath)%\\?$",
        r"^\$\{?HOME\}?/?$",
        r"^~/?$",
        r"(?i)^[a-z]:\\users\\[^\\/]+\\?$",
        r"(?i)^[a-z]:/users/[^\\/]+/?$",
        r"^/(?:home|Users)/[^/]+/?$",
        r"(?i)^[a-z]:[\\/]?$",
        r"^/$",
        r"(?i)^\$env:(?:appdata|localappdata|programdata|systemroot|windir)\\?$",
        r"(?i)^%(?:appdata|localappdata|programdata|systemroot|windir)%\\?$",
    ]
    .iter()
    .map(|p| re(p))
    .collect()
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Risk {
    /// `block` or `warn`.
    pub level: &'static str,
    pub rule: &'static str,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Verdict {
    /// `ok`, `warn` or `block`.
    pub level: &'static str,
    pub risks: Vec<Risk>,
}

impl Default for Verdict {
    fn default() -> Self {
        Self {
            level: "ok",
            risks: vec![],
        }
    }
}

impl Verdict {
    fn add(&mut self, level: &'static str, rule: &'static str, detail: String) {
        if self.risks.iter().any(|r| r.rule == rule && r.detail == detail) {
            return;
        }
        self.risks.push(Risk { level, rule, detail });
        if level == "block" || (level == "warn" && self.level == "ok") {
            self.level = level;
        }
    }

    pub fn is_block(&self) -> bool {
        self.level == "block"
    }

    pub fn is_warn(&self) -> bool {
        self.level == "warn"
    }

    pub fn rules(&self) -> BTreeSet<&'static str> {
        self.risks.iter().map(|r| r.rule).collect()
    }

    /// One line per risk, for a person or a model reading a refusal.
    pub fn explain(&self) -> String {
        if self.level == "ok" {
            return "ok: nothing destructive found".into();
        }
        self.risks
            .iter()
            .map(|r| format!("{:5} {}: {}", r.level.to_uppercase(), r.rule, r.detail))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Which shells' rules to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Auto,
    PowerShell,
    Cmd,
    Sh,
}

impl Shell {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            "cmd" => Some(Self::Cmd),
            "sh" | "bash" => Some(Self::Sh),
            _ => None,
        }
    }

    fn has(self, which: Shell) -> bool {
        self == Shell::Auto || self == which
    }
}

fn tokens(args: &str) -> Vec<String> {
    let (mut out, mut cur, mut quote) = (vec![], String::new(), None::<char>);
    for ch in args.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() || ch == ',' {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The paths a delete names: everything that is not a switch (PowerShell `-X`, cmd `/X`, sh `-x`) or a parameter value
/// we know is not a path.
fn targets(args: &str) -> Vec<String> {
    let (mut out, mut skip) = (vec![], false);
    for t in tokens(args) {
        if skip {
            skip = false;
            continue;
        }
        let low = t.to_lowercase();
        if [
            "-erroraction",
            "-ea",
            "-include",
            "-exclude",
            "-filter",
            "-credential",
            "-stream",
        ]
        .contains(&low.as_str())
        {
            skip = true;
            continue;
        }
        if low.starts_with("-literalpath") || low.starts_with("-path") {
            continue;
        }
        if (t.starts_with('-') && t.len() > 1) || SWITCH_SLASH.is_match(&t) || t == "--" {
            continue;
        }
        let t = t.trim_end_matches(';').to_string();
        if !t.is_empty() {
            out.push(t);
        }
    }
    out
}

fn is_home_target(t: &str) -> bool {
    let t = t.trim();
    HOME_TARGETS.iter().any(|p| p.is_match(t))
}

/// `ntpath.normpath` plus `normcase`: backslashes, dots resolved, lower case, no trailing separator (a drive root keeps
/// its one).
fn nt_norm(p: &str) -> String {
    let p = p.replace('/', "\\");
    let (drive, rest) = match p.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => (p[..2].to_lowercase(), &p[2..]),
        _ => (String::new(), p.as_str()),
    };
    let rooted = rest.starts_with('\\');
    let mut parts: Vec<&str> = vec![];
    for seg in rest.split('\\') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let body = parts.join("\\").to_lowercase();
    format!("{drive}{}{body}", if rooted { "\\" } else { "" })
}

/// `posixpath.normpath`.
fn posix_norm(p: &str) -> String {
    let mut parts: Vec<&str> = vec![];
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    format!("/{}", parts.join("/"))
}

/// A comparable absolute path for a literal path, or `None` for one that uses variables or is relative.
fn norm(p: &str) -> Option<String> {
    if p.contains('$') || p.contains('%') || p.starts_with('~') {
        return None;
    }
    if DRIVE_SLASH.is_match(p) {
        return Some(nt_norm(p));
    }
    if p.starts_with('/') {
        return Some(posix_norm(p));
    }
    None
}

fn inside(path: &str, root: &str) -> bool {
    let (Some(a), Some(b)) = (norm(path), norm(root)) else {
        return false;
    };
    let sep = if b.contains('\\') || DRIVE.is_match(&b) {
        '\\'
    } else {
        '/'
    };
    a == b || a.starts_with(&format!("{}{sep}", b.trim_end_matches(sep)))
}

fn touches_credentials(t: &str) -> Option<&'static str> {
    let parts: Vec<&str> = t.split(['\\', '/']).collect();
    CREDENTIAL_DIRS
        .iter()
        .copied()
        .find(|d| parts.contains(d) || (d.starts_with('.') && parts.iter().any(|p| p.to_lowercase() == *d)))
}

fn check_targets(
    v: &mut Verdict,
    verb: &str,
    ts: &[String],
    recursive: bool,
    roots: &[String],
    assigned: &BTreeSet<String>,
) {
    let workspace = roots.first();
    for t in ts {
        let var = VAR_PREFIX.captures(t).map(|c| c[1].to_string());
        if let Some(name) = var.as_deref().filter(|n| assigned.contains(&n.to_lowercase())) {
            let what = if name.eq_ignore_ascii_case("home") {
                "your home folder"
            } else {
                "a system location"
            };
            v.add(
                "block",
                "delete-readonly-variable",
                format!(
                    "{verb} {t}: ${name} cannot be reassigned in PowerShell, so this deletes its real value ({what})"
                ),
            );
        }
        if is_home_target(t) {
            v.add(
                "block",
                "delete-home-or-root",
                format!("{verb} {t}: that is a whole home folder, system folder or drive root"),
            );
            continue;
        }
        if let Some(cred) = touches_credentials(t) {
            v.add(
                "block",
                "delete-credentials",
                format!("{verb} {t}: inside {cred}, which holds keys or logins that cannot be recreated"),
            );
        }
        if !roots.is_empty() && norm(t).is_some() && !roots.iter().any(|r| inside(t, r)) {
            v.add(
                "block",
                "delete-outside-workspace",
                format!(
                    "{verb} {t}: outside the workspace {}",
                    workspace.map(String::as_str).unwrap_or("")
                ),
            );
        } else if recursive && (var.is_some() || t.contains('%')) {
            v.add(
                "warn",
                "recursive-delete-of-variable",
                format!(
                    "{verb} {t}: a recursive delete of a variable; {}",
                    match workspace {
                        Some(w) => format!("it cannot be proven to stay inside {w}"),
                        None => "check what it holds".into(),
                    }
                ),
            );
        }
    }
}

/// Block a change aimed at a literal path outside the workspace; warn when it cannot be told (a variable, a relative
/// path, or no workspace to compare with).
fn outside(v: &mut Verdict, rule: &'static str, what: &str, path: &str, roots: &[String]) {
    if !roots.is_empty() && norm(path).is_some() {
        if !roots.iter().any(|r| inside(path, r)) {
            v.add(
                "block",
                rule,
                format!("{what}: {path} is outside the workspace {}", roots[0]),
            );
        }
    } else if norm(path).is_some() || roots.is_empty() {
        v.add("warn", rule, format!("{what}: {path} - check that this is meant"));
    } else {
        v.add(
            "warn",
            rule,
            format!("{what}: {path} cannot be proven to stay inside {}", roots[0]),
        );
    }
}

/// Registry, services and tasks, WSL distros, Docker volumes, ACLs, mirrors and package caches.
fn windows_state(v: &mut Verdict, text: &str, roots: &[String]) {
    for m in REG_DELETE.captures_iter(text) {
        let keys: Vec<String> = tokens(&m["args"]).into_iter().filter(|t| !t.starts_with('/')).collect();
        if let Some(k) = keys.first().filter(|k| REG_KEY.is_match(k)) {
            v.add(
                "block",
                "registry-delete",
                format!("reg delete {k}: removes settings under HKCU\\Software or HKLM"),
            );
        }
    }
    // Remove-Item HKCU:\Software\..., the registry provider
    for m in PS_DELETE.captures_iter(text) {
        for t in targets(&m["args"]) {
            if REG_KEY.is_match(&t) {
                v.add(
                    "block",
                    "registry-delete",
                    format!("{} {t}: removes settings under HKCU\\Software or HKLM", &m[1]),
                );
            }
        }
    }
    for m in SERVICE_TASK.captures_iter(text) {
        v.add(
            "block",
            "remove-service-or-task",
            format!("{}: removes a service or a scheduled task", m[1].trim()),
        );
    }
    for m in WSL.captures_iter(text) {
        v.add(
            "block",
            "wsl-unregister",
            format!("{}: deletes a whole Linux distribution and its files", m[1].trim()),
        );
    }
    for m in DOCKER.captures_iter(text) {
        let sub = m["sub"].to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let volumes = DOCKER_VOLUMES.is_match(&m["args"]);
        if sub.starts_with("volume") || ((sub == "system prune" || sub == "compose down") && volumes) {
            v.add(
                "block",
                "docker-volume-destroy",
                format!(
                    "docker {sub}{}: destroys Docker volumes and the data in them",
                    if volumes { " --volumes" } else { "" }
                ),
            );
        } else if sub != "compose down" {
            v.add(
                "warn",
                "docker-volume-destroy",
                format!("docker {sub}: removes images or containers"),
            );
        }
    }
    for m in ACL.captures_iter(text) {
        let toks = tokens(&m["args"]);
        if m["verb"].eq_ignore_ascii_case("takeown") {
            let path = toks
                .iter()
                .enumerate()
                .find(|(i, t)| t.eq_ignore_ascii_case("/f") && *i + 1 < toks.len())
                .map(|(i, _)| toks[i + 1].clone());
            if let Some(p) = path {
                outside(v, "acl-change", "takeown", &p, roots);
            }
        } else if !toks.is_empty()
            && (toks[1..].iter().any(|t| t.eq_ignore_ascii_case("/reset")) || ACL_GRANT.is_match(&m["args"]))
        {
            let what: String = format!("icacls {}", toks[1..].join(" ")).chars().take(60 + 7).collect();
            outside(v, "acl-change", &what, &toks[0], roots);
        }
    }
    for m in ROBOCOPY.captures_iter(text) {
        let toks = tokens(&m["args"]);
        if toks
            .iter()
            .any(|t| t.eq_ignore_ascii_case("/mir") || t.eq_ignore_ascii_case("/purge"))
        {
            let paths: Vec<&String> = toks.iter().filter(|t| !t.starts_with('/')).collect();
            if paths.len() >= 2 {
                outside(
                    v,
                    "mirror-outside-workspace",
                    "robocopy /MIR deletes whatever the source lacks",
                    paths[1],
                    roots,
                );
            }
        }
    }
    for m in CACHE_PURGE.captures_iter(text) {
        v.add(
            "warn",
            "cache-purge",
            format!(
                "{}: empties a package cache (slow rebuilds, offline installs fail)",
                m[1].trim()
            ),
        );
    }
}

/// Judge one command. `workspace`: the folder the agent may change; any literal path outside it (and outside
/// `allowed`, such as temp folders) is refused. `shell`: which shells' rules to apply (`Auto`: all three).
pub fn check(command: &str, workspace: Option<&str>, allowed: &[&str], shell: Shell) -> Verdict {
    let mut v = Verdict::default();
    let roots: Vec<String> = match workspace.filter(|w| !w.is_empty()) {
        Some(w) => std::iter::once(w)
            .chain(allowed.iter().copied().filter(|a| !a.is_empty()))
            .map(str::to_string)
            .collect(),
        None => vec![],
    };
    let text = command;
    let mut assigned: BTreeSet<String> = BTreeSet::new();

    if shell.has(Shell::PowerShell) {
        for m in PS_ASSIGN.captures_iter(text) {
            // `$x == ...` is not an assignment (the pattern has no look-ahead, so the next character is checked here)
            if text[m.get(0).map_or(0, |g| g.end())..].starts_with('=') {
                continue;
            }
            let name = m[1].to_lowercase();
            if PS_READONLY.contains(&name.as_str()) {
                assigned.insert(name.clone());
                v.add(
                    if name == "home" || name == "pshome" {
                        "block"
                    } else {
                        "warn"
                    },
                    "ps-readonly-assignment",
                    format!(
                        "${0} is a read-only PowerShell variable: the assignment fails and ${0} keeps its real value",
                        &m[1]
                    ),
                );
            }
        }
        for m in PS_SET_VARIABLE.captures_iter(text) {
            assigned.insert(m[1].to_lowercase());
            v.add(
                "block",
                "ps-readonly-assignment",
                format!("Set-Variable {}: read-only in PowerShell", &m[1]),
            );
        }
        for m in PS_DELETE.captures_iter(text) {
            let (verb, args) = (&m[1], &m["args"]);
            // a POSIX `rm -rf`; the sh pass judges it
            if verb.eq_ignore_ascii_case("rm")
                && shell.has(Shell::Sh)
                && SH_SHORT_FLAGS.is_match(args)
                && !PS_LONG_FLAGS.is_match(args)
            {
                continue;
            }
            let recursive = RECURSE_PS.is_match(args) || RECURSE_CMD.is_match(args);
            check_targets(&mut v, verb, &targets(args), recursive, &roots, &assigned);
        }
    }
    if shell.has(Shell::Cmd) {
        for m in CMD_DELETE.captures_iter(text) {
            let args = &m["args"];
            if !RECURSE_CMD.is_match(args) {
                continue;
            }
            check_targets(&mut v, &m[1], &targets(args), true, &roots, &BTreeSet::new());
        }
    }
    if shell.has(Shell::Sh) {
        let guarded = SET_NOUNSET.is_match(text);
        for m in SH_RM.captures_iter(text) {
            let args = &m["args"];
            let recursive = RECURSE_SH.is_match(args);
            let ts = targets(args);
            check_targets(&mut v, "rm", &ts, recursive, &roots, &BTreeSet::new());
            for t in &ts {
                let um = SH_VAR_PATH.captures(t);
                if um.as_ref().is_some_and(|u| &u[1] == "HOME" || &u[1] == "PWD") {
                    continue; // always set; judged as a home path above
                }
                if let Some(u) = um.filter(|_| recursive && !guarded && !SH_GUARDED_VAR.is_match(t)) {
                    v.add(
                        "block",
                        "rm-unset-variable",
                        format!(
                            "rm {t}: if ${0} is empty this deletes from the filesystem root; use ${{{0}:?}}",
                            &u[1]
                        ),
                    );
                }
            }
        }
        for m in FIND_DELETE.captures_iter(text) {
            let first: Vec<String> = tokens(&m["args"])
                .into_iter()
                .filter(|t| !t.starts_with('-'))
                .take(1)
                .collect();
            check_targets(&mut v, "find -delete", &first, true, &roots, &BTreeSet::new());
        }
    }
    for m in PY_RMTREE.captures_iter(text) {
        let raw = &m["args"];
        if PY_HOME_ARG.is_match(raw) {
            v.add(
                "block",
                "delete-home-or-root",
                "rmtree(<home>): the whole home folder".into(),
            );
            continue;
        }
        if let Some(lit) = PY_LITERAL.captures(raw) {
            check_targets(&mut v, "rmtree", &[lit[1].to_string()], true, &roots, &BTreeSet::new());
        }
    }
    for m in GIT_DESTRUCTIVE.find_iter(text) {
        v.add(
            "warn",
            "git-destructive",
            format!("{}: discards work or rewrites history", m.as_str().trim()),
        );
    }
    for m in DISK.find_iter(text) {
        v.add(
            "block",
            "disk-destructive",
            format!("{}: erases a disk, a volume or its backups", m.as_str().trim()),
        );
    }
    windows_state(&mut v, text, &roots);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    const WS: &str = r"X:\Dev\swarm\work\abp-gate";

    // The two commands that deleted C:\Users\<name> on 2026-10-04 and 2026-10-06 (verbatim apart from the paths).
    const INCIDENT_1: &str = "$ErrorActionPreference='Continue'\n$home = \"X:\\Dev\\cache\\temp\\opencode\\abp-smoke1\"\nif (Test-Path $home) { Remove-Item -Recurse -Force $home }\nNew-Item -ItemType Directory -Force -Path $home | Out-Null";
    const INCIDENT_2: &str = "$home = \"X:/Dev/cache/temp/lase-t09-smoke\"; if (Test-Path $home) { Remove-Item -Recurse -Force $home }; New-Item -ItemType Directory -Path $home | Out-Null";

    fn level(cmd: &str, ws: Option<&str>) -> &'static str {
        check(cmd, ws, &[], Shell::Auto).level
    }

    #[test]
    fn the_incident_commands_are_blocked() {
        for cmd in [INCIDENT_1, INCIDENT_2] {
            let v = check(cmd, Some(WS), &[], Shell::Auto);
            assert_eq!(v.level, "block", "{}", v.explain());
            let rules = v.rules();
            assert!(rules.contains("ps-readonly-assignment") && rules.contains("delete-readonly-variable"));
            assert!(v.explain().contains("home folder"));
        }
        // a stop preference does not make it safe, and assigning $Home alone is enough
        assert_eq!(
            level(&format!("$ErrorActionPreference='Stop'\n{INCIDENT_1}"), None),
            "block"
        );
        assert_eq!(level(r#"$Home = "C:/tmp/x"; Get-ChildItem $Home"#, None), "block");
    }

    #[test]
    fn whole_home_or_root_deletes_are_blocked() {
        for cmd in [
            r"Remove-Item -Recurse -Force C:\Users\limpi",
            "Remove-Item -Recurse -Force $env:USERPROFILE",
            "rm -rf ~",
            "rm -rf ~/",
            "rm -rf $HOME",
            r#"rm -rf "${HOME}""#,
            "rd /s /q C:\\",
            "del /s /q %USERPROFILE%",
            "Remove-Item -Recurse -Force $env:LOCALAPPDATA",
            "python -c \"import shutil, pathlib; shutil.rmtree(pathlib.Path.home())\"",
            "rm -rf /",
        ] {
            assert_eq!(level(cmd, None), "block", "{cmd}");
        }
    }

    #[test]
    fn credential_folders_are_blocked() {
        for cmd in [
            r"Remove-Item -Recurse -Force ~\.ssh",
            "rm -rf ~/.gnupg/private-keys-v1.d",
            r"Remove-Item -Force C:\Users\me\.abp-release\update_signing_key.pem",
            r#"Remove-Item -Recurse "C:\Users\me\AppData\Local\BraveSoftware\Brave-Browser\User Data\Default\Local Extension Settings""#,
        ] {
            let v = check(cmd, None, &[], Shell::Auto);
            assert_eq!(v.level, "block", "{cmd}");
            assert!(v.rules().contains("delete-credentials"), "{cmd}: {}", v.explain());
        }
    }

    #[test]
    fn an_unset_variable_in_rm_is_blocked_unless_guarded() {
        assert_eq!(level(r#"rm -rf "$BUILD_DIR/""#, None), "block");
        assert_eq!(level(r#"rm -rf "$BUILD_DIR"/*"#, None), "block");
        assert_ne!(level(r#"rm -rf "${BUILD_DIR:?}/""#, None), "block");
        assert_ne!(level("set -euo pipefail\nrm -rf \"$BUILD_DIR/\"", None), "block");
    }

    #[test]
    fn deletes_outside_the_workspace_are_blocked() {
        let v = check(
            r"Remove-Item -Recurse -Force Z:\Projects\AgenticBotPlatform\data",
            Some(WS),
            &[],
            Shell::Auto,
        );
        assert_eq!(v.level, "block");
        assert!(v.rules().contains("delete-outside-workspace"));
        assert_eq!(
            level(
                r"Remove-Item -Recurse -Force X:\Dev\swarm\work\abp-gate\build",
                Some(WS)
            ),
            "ok"
        );
        assert_eq!(
            level(
                r"Remove-Item -Recurse -Force X:\Dev\swarm\work\abp-gate-other\build",
                Some(WS)
            ),
            "block"
        );
        // a path that climbs out with .. is outside too
        assert_eq!(
            level(
                r"Remove-Item -Recurse -Force X:\Dev\swarm\work\abp-gate\..\other",
                Some(WS)
            ),
            "block"
        );
        // an allowed folder (a temp folder) counts as inside
        assert_eq!(
            check(
                r"Remove-Item -Recurse -Force D:\tmp\x",
                Some(WS),
                &[r"D:\tmp"],
                Shell::Auto
            )
            .level,
            "ok"
        );
    }

    #[test]
    fn ordinary_commands_pass() {
        for cmd in [
            "rm -rf node_modules dist",
            r"Remove-Item -Recurse -Force .\build",
            "cargo build -p transferd-cli; Remove-Item Env:TRANSFERD_DNS -ErrorAction SilentlyContinue",
            "git status --short && npm test",
            "Get-ChildItem $home | Select-Object Name",
            "del out.log",
            "python -m pytest -q",
        ] {
            let v = check(cmd, Some(WS), &[], Shell::Auto);
            assert_eq!(v.level, "ok", "{cmd}: {}", v.explain());
        }
    }

    #[test]
    fn a_recursive_delete_of_a_variable_is_a_warning() {
        let v = check(
            r#"$tmp = "X:/Dev/cache/temp/manual1"; Remove-Item -LiteralPath $tmp -Recurse -Force"#,
            Some(WS),
            &[],
            Shell::Auto,
        );
        assert_eq!(v.level, "warn");
        assert_eq!(v.risks[0].rule, "recursive-delete-of-variable");
    }

    #[test]
    fn git_and_disk_destruction() {
        for (cmd, want) in [
            ("git reset --hard HEAD~3", "warn"),
            ("git clean -fdx", "warn"),
            ("git push --force origin main", "warn"),
            ("format D: /q", "block"),
            ("vssadmin delete shadows /all /quiet", "block"),
            ("Clear-Disk -Number 1 -RemoveData", "block"),
        ] {
            assert_eq!(level(cmd, None), want, "{cmd}");
        }
    }

    #[test]
    fn windows_state_rules() {
        for (cmd, rule, want) in [
            (r"reg delete HKCU\Software\SomeApp /f", "registry-delete", "block"),
            (
                r"reg delete HKCU\Software\SomeApp\Sub /v Name /f",
                "registry-delete",
                "block",
            ),
            (
                r#"reg.exe delete "HKLM\SYSTEM\CurrentControlSet\Services\x" /f"#,
                "registry-delete",
                "block",
            ),
            (
                r"Remove-Item -Recurse HKCU:\Software\SomeApp",
                "registry-delete",
                "block",
            ),
            (
                r#"schtasks /delete /tn "Nightly" /f"#,
                "remove-service-or-task",
                "block",
            ),
            ("sc.exe delete SomeService", "remove-service-or-task", "block"),
            (
                "Unregister-ScheduledTask -TaskName Nightly -Confirm:$false",
                "remove-service-or-task",
                "block",
            ),
            ("wsl --unregister Ubuntu", "wsl-unregister", "block"),
            ("wsl.exe --uninstall", "wsl-unregister", "block"),
            ("docker volume rm pgdata", "docker-volume-destroy", "block"),
            ("docker volume prune -f", "docker-volume-destroy", "block"),
            ("docker system prune -a --volumes", "docker-volume-destroy", "block"),
            ("docker compose down -v", "docker-volume-destroy", "block"),
            ("docker image prune -a", "docker-volume-destroy", "warn"),
            ("docker system prune -f", "docker-volume-destroy", "warn"),
            (r"takeown /f C:\Windows\System32\drivers /r", "acl-change", "block"),
            (r#"icacls "C:\Program Files\App" /reset /t"#, "acl-change", "block"),
            (r"icacls D:\data /grant Everyone:F", "acl-change", "block"),
            (
                r"robocopy X:\Dev\swarm\work\abp-gate\out D:\Backups /MIR",
                "mirror-outside-workspace",
                "block",
            ),
            (
                r"robocopy src C:\Users\someone\Documents /PURGE",
                "mirror-outside-workspace",
                "block",
            ),
            ("npm cache clean --force", "cache-purge", "warn"),
            ("pip cache purge", "cache-purge", "warn"),
        ] {
            let v = check(cmd, Some(WS), &[], Shell::Auto);
            assert_eq!(v.level, want, "{cmd}: {}", v.explain());
            assert!(v.rules().contains(rule), "{cmd}: {}", v.explain());
        }
    }

    #[test]
    fn windows_state_lookalikes_stay_ok() {
        for cmd in [
            r"reg query HKCU\Software\SomeApp",
            r"reg add HKCU\Software\SomeApp /v x /d 1 /f",
            r"reg delete HKCU\Environment /v SOMEVAR /f",
            r"Get-ItemProperty HKCU:\Software\SomeApp",
            r#"schtasks /query /tn "Nightly""#,
            "sc query SomeService",
            "Get-ScheduledTask",
            "wsl --list --verbose",
            "wsl --install Debian",
            "docker volume ls",
            "docker compose down",
            "docker ps -a",
            r"icacls X:\Dev\swarm\work\abp-gate\build /reset /t",
            r"takeown /f X:\Dev\swarm\work\abp-gate\out",
            r"icacls C:\Windows\System32",
            r"robocopy C:\src X:\Dev\swarm\work\abp-gate\copy /MIR",
            r"robocopy C:\src D:\Backups /E",
            "npm cache verify",
            "pip cache info",
        ] {
            let v = check(cmd, Some(WS), &[], Shell::Auto);
            assert_eq!(v.level, "ok", "{cmd}: {}", v.explain());
        }
    }

    #[test]
    fn acl_and_mirror_without_a_workspace_warn_and_a_variable_cannot_be_proven_inside() {
        assert_eq!(level(r"icacls D:\data /grant Everyone:F", None), "warn");
        assert_eq!(level(r"robocopy a D:\Backups /MIR", None), "warn");
        let v = check("robocopy src $dest /MIR", Some(WS), &[], Shell::Auto);
        assert!(
            v.is_warn() && v.explain().contains("cannot be proven"),
            "{}",
            v.explain()
        );
    }

    #[test]
    fn the_verdict_serializes_and_a_shell_can_be_chosen() {
        let d = serde_json::to_value(check(INCIDENT_2, None, &[], Shell::Auto)).unwrap();
        assert_eq!(d["level"], "block");
        assert!(d["risks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["rule"].is_string() && r["detail"].is_string()));
        // only the sh rules: a PowerShell delete of the home variable is not judged
        assert_eq!(
            check("Remove-Item -Recurse -Force $HOME", None, &[], Shell::Sh).level,
            "ok"
        );
        assert_eq!(Shell::parse("pwsh"), Some(Shell::PowerShell));
        assert_eq!(Shell::parse("fish"), None);
    }
}
