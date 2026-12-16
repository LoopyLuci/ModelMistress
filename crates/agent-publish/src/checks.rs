//! Pure checks on a path or on content. The bundle is hostile input: these never touch the file system.

use regex::Regex;
use std::sync::OnceLock;

/// A path that is safe to appear in a tree we write: relative, no `..`, no `.git` part (in any spelling git or
/// Windows treats alike), no backslash, colon or control character.
pub fn path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() || path.starts_with('/') {
        return Some("empty or absolute path");
    }
    if path.chars().any(|c| c == '\\' || c == ':' || c.is_control()) {
        return Some("backslash, colon or control character in path");
    }
    for part in path.split('/') {
        let low = part.to_ascii_lowercase();
        let trimmed = low.trim_end_matches(['.', ' ']);
        if part.is_empty() || part == "." || part == ".." {
            return Some("empty, . or .. path component");
        }
        if trimmed == ".git" || trimmed.starts_with("git~") {
            return Some("path inside .git");
        }
    }
    None
}

fn clean_entry(entry: &str) -> Option<String> {
    let mut e = entry.trim().replace('\\', "/");
    while let Some(r) = e.strip_prefix("./") {
        e = r.to_string();
    }
    if let Some(r) = e.strip_suffix("/**") {
        e = r.to_string();
    }
    let e = e.trim_end_matches('/').to_string();
    if e == "." {
        return Some(String::new());
    }
    if e.is_empty()
        || e.starts_with('/')
        || e.split('/').any(|p| p == ".." || p == "." || p.is_empty())
        || e.contains(':')
    {
        return None;
    }
    Some(e)
}

/// Whether `path` is a scope entry or inside one. `.` is the whole tree; an unusable entry covers nothing.
pub fn in_scope(path: &str, scope: &[String]) -> bool {
    scope
        .iter()
        .filter_map(|s| clean_entry(s))
        .any(|e| e.is_empty() || path == e || path.starts_with(&format!("{e}/")))
}

/// Why a path needs the owner's yes: CI, hooks, agent rules, pipeline scripts.
pub fn flag_reason(path: &str) -> Option<&'static str> {
    let low = path.to_ascii_lowercase();
    let base = low.rsplit('/').next().unwrap_or("");
    let top = low.split('/').next().unwrap_or("");
    if matches!(
        top,
        ".github" | ".gitlab" | ".circleci" | ".buildkite" | ".azure-pipelines" | ".drone"
    ) {
        return Some("CI workflow");
    }
    if matches!(
        base,
        ".gitlab-ci.yml"
            | "jenkinsfile"
            | "azure-pipelines.yml"
            | ".travis.yml"
            | "appveyor.yml"
            | "bitbucket-pipelines.yml"
            | ".drone.yml"
    ) {
        return Some("CI workflow");
    }
    if matches!(top, ".githooks" | ".husky" | ".git-hooks")
        || base == ".pre-commit-config.yaml"
        || low.contains("/hooks/")
        || top == "hooks"
    {
        return Some("git hook");
    }
    if matches!(base, ".gitmodules" | ".gitattributes" | ".gitconfig") {
        return Some("git configuration");
    }
    if matches!(
        base,
        "agents.md" | "claude.md" | "gemini.md" | ".cursorrules" | "copilot-instructions.md"
    ) || matches!(top, ".claude" | ".cursor" | ".agents" | ".codex" | ".aider")
    {
        return Some("agent rules");
    }
    if matches!(top, "scripts" | "ci" | ".ci") {
        return Some("pipeline script");
    }
    None
}

fn secret_rules() -> &'static [(&'static str, Regex)] {
    static RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    RULES.get_or_init(|| {
        let r = |name, re: &str| (name, Regex::new(re).unwrap());
        vec![
            r("private key", r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY-----"),
            r("AWS access key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
            r("GitHub token", r"\bgh[pousr]_[A-Za-z0-9]{30,}\b"),
            r("GitHub token", r"\bgithub_pat\x5f[A-Za-z0-9_]{20,}\b"),
            r("API key", r"\bsk-[A-Za-z0-9_-]{20,}"),
            r("Slack token", r"\bxox[baprs]-[A-Za-z0-9-]{10,}"),
            r("Google API key", r"\bAIza[0-9A-Za-z_-]{35}\b"),
            r(
                "bearer token",
                r#"(?i)\bauthorization\s*[:=]\s*["']?bearer\s+[A-Za-z0-9._~+/=-]{20,}"#,
            ),
            r(
                "assigned secret",
                r#"(?i)(?:api[_-]?key|secret|token|passw(?:or)?d)["']?\s*[:=]\s*["'][A-Za-z0-9/+_=.-]{16,}["']"#,
            ),
            r(
                "URL credentials",
                r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/:@]+:[^\s/@]{4,}@[^\s/]+",
            ),
        ]
    })
}

/// The names of the credential rules the text matches. Never the matched text itself.
pub fn secret_hits(text: &str) -> Vec<&'static str> {
    let mut v: Vec<&'static str> = secret_rules()
        .iter()
        .filter(|(_, re)| re.is_match(text))
        .map(|(n, _)| *n)
        .collect();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_paths_are_refused() {
        for bad in [
            "",
            "/etc/x",
            "a/../b",
            "a//b",
            "./a",
            ".git/hooks/pre-commit",
            "x/.GIT/config",
            "GIT~1/x",
            ".git./x",
            "a\\b",
            "c:x",
            "a/\u{1}b",
        ] {
            assert!(path_problem(bad).is_some(), "{bad:?}");
        }
        for ok in ["src/a.rs", ".github/x.yml", "docs/.gitkeep", "a b/c"] {
            assert!(path_problem(ok).is_none(), "{ok:?}");
        }
    }

    #[test]
    fn scope_is_exact_prefix_by_component() {
        let s = |e: &[&str]| e.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let sc = s(&["src", "docs/", "./n/**", "one.txt"]);
        for ok in ["src/a.rs", "docs/x/y", "n/z", "one.txt"] {
            assert!(in_scope(ok, &sc), "{ok}");
        }
        for bad in ["srcx/a", "one.txt2", "other"] {
            assert!(!in_scope(bad, &sc), "{bad}");
        }
        assert!(in_scope("docs", &sc));
        assert!(in_scope("any/thing", &s(&["."])));
        assert!(!in_scope("a", &s(&["/abs", "../up", "a/../b"])));
        assert!(!in_scope("a", &[]));
    }

    #[test]
    fn flagged_paths() {
        for f in [
            ".github/workflows/ci.yml",
            ".gitlab-ci.yml",
            ".husky/pre-commit",
            "AGENTS.md",
            "sub/CLAUDE.md",
            ".claude/settings.json",
            "scripts/deploy.sh",
            ".gitmodules",
            "ci/run.py",
        ] {
            assert!(flag_reason(f).is_some(), "{f}");
        }
        for f in ["src/main.rs", "docs/a.md", "README.md"] {
            assert!(flag_reason(f).is_none(), "{f}");
        }
    }

    #[test]
    fn secrets_are_found_by_rule_name() {
        let aws = format!("key = {}{}", "AKIA", "ABCDEFGHIJKLMNOP");
        assert_eq!(secret_hits(&aws), ["AWS access key"]);
        let pk = format!("-----BEGIN {} KEY-----", "RSA PRIVATE");
        assert!(secret_hits(&pk).contains(&"private key"));
        assert!(!secret_hits("let token = compute_token(user);").iter().any(|_| true));
        assert!(secret_hits("db = postgres://user:hunter22@host/db").contains(&"URL credentials"));
        assert!(secret_hits("fn main() {}").is_empty());
    }
}
