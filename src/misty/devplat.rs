//! The DevPlat tools: how Misty (and any client of the hub's tool API) works with the cluster's DevPlat, the
//! self-hosted source host. Ten tools, `devplat_*`, each a few REST calls under `/api/v1` with the owner's token.
//!
//! * **The token is a reference, never a value.** `<misty>/devplat.json` holds `{"url", "token", "repo"}` where `token`
//!   is `env:NAME` (a variable of the hub's process), `file:PATH` (the first line of a file) or `secret:NAME` (a sealed
//!   entry that `misty.devplat.set` wrote, see `src/secretbox.rs`). The token is read when a call is made, sent only to
//!   that URL in an `Authorization` header, and taken out of anything that is returned or logged. The model cannot
//!   choose the URL or see the token: its arguments are the only text a run's log records.
//! * **Reads run, writes ask.** A tool with an `action` is a read for `list`/`get`/`status`/..., a write for the rest
//!   ([`is_write`]); `agent::gate` takes a write for the `write` class, so the owner's policy for that class (default:
//!   ask) decides, and so does an environment's.
//! * **Answers are short.** A list is cut at 30 items (100 at most), a text at a few thousand characters; what was cut
//!   is said, with the call that gets the rest. An error says what to do next.
//! * Text from repositories, issues, pull requests and notes was written by someone else: it is data. The agent wraps a
//!   tool's result so the model is told so, and flags order-like wording in it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::toolbox::{Class, ToolSpec};

/// Skills that ship with the tools (`skill_find` lists them, `skill_load` reads one).
pub const SKILLS: &[(&str, &str)] = &[
    ("devplat-triage-ci", include_str!("skills/devplat-triage-ci.md")),
    ("devplat-review-pr", include_str!("skills/devplat-review-pr.md")),
    ("devplat-open-issue", include_str!("skills/devplat-open-issue.md")),
    ("devplat-cut-release", include_str!("skills/devplat-cut-release.md")),
    ("devplat-project-notes", include_str!("skills/devplat-project-notes.md")),
    ("devplat-find-code", include_str!("skills/devplat-find-code.md")),
    ("devplat-hand-over", include_str!("skills/devplat-hand-over.md")),
];

pub const TOOL_NAMES: &[&str] = &[
    "devplat_whoami",
    "devplat_repos",
    "devplat_read",
    "devplat_issue",
    "devplat_pr",
    "devplat_release",
    "devplat_pipeline",
    "devplat_notes",
    "devplat_journal",
    "devplat_search",
];

pub fn is_tool(name: &str) -> bool {
    name.starts_with("devplat_")
}

// ---- tool definitions ----------------------------------------------------------------------------------------------

fn spec(name: &'static str, description: &str, props: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name,
        description: description.to_string(),
        // a read until an action says otherwise: see `is_write`
        class: Class::Read,
        parameters: json!({"type": "object", "properties": props, "required": required}),
    }
}

pub fn specs() -> Vec<ToolSpec> {
    let s = |d: &str| json!({"type": "string", "description": d});
    let n = |d: &str| json!({"type": "integer", "description": d});
    let repo = s("owner/name; left out: the default repository from devplat_whoami");
    let act = |list: &str| json!({"type": "string", "description": format!("one of: {list}")});
    vec![
        spec(
            "devplat_whoami",
            "Who this agent is on DevPlat, which server, the default repository and what the token may do. Call first when unsure.",
            json!({}),
            &[],
        ),
        spec(
            "devplat_repos",
            "List the repositories you can see on DevPlat (owner/name, description, open issues and pull requests).",
            json!({"query": s("part of a name or description"), "owner": s("only this owner's"), "limit": n("at most 30")}),
            &[],
        ),
        spec(
            "devplat_read",
            "Read from a DevPlat repository: a file (path), a folder (path ending in /, or no path), a pull request's diff (pr), \
             a commit's diff (commit) or the changes between two branches (base and head).",
            json!({"repo": repo, "path": s("file or folder"), "ref": s("branch, tag or commit; default branch"),
                   "start_line": n("first line of a file"), "end_line": n("last line of a file"),
                   "pr": n("pull request number: its diff"), "commit": s("commit sha: its diff"),
                   "base": s("with head: compare"), "head": s("with base: compare")}),
            &[],
        ),
        spec(
            "devplat_issue",
            "Issues. action list (state open|closed|all, query), get (number: with comments), open (title, body), comment \
             (number, body), close or reopen (number). open, comment, close and reopen change DevPlat and ask the owner.",
            json!({"action": act("list, get, open, comment, close, reopen"), "repo": repo, "number": n("issue number"),
                   "title": s("one line: what is wrong or wanted"), "body": s("markdown"),
                   "state": s("for list: open, closed or all"), "query": s("for list: part of a title"), "limit": n("for list")}),
            &["action"],
        ),
        spec(
            "devplat_pr",
            "Pull requests. action list (state, query), get (number: description, files, reviews, checks, what blocks merging), \
             open (title, head, base, body), review (number, verdict approve|changes|comment, body), comment (number, body). \
             Opening, reviewing and commenting change DevPlat and ask the owner. Merging is the owner's.",
            json!({"action": act("list, get, open, review, comment"), "repo": repo, "number": n("pull request number"),
                   "title": s("for open"), "head": s("for open: the branch with the changes"), "base": s("for open: the branch to merge into"),
                   "body": s("markdown"), "verdict": s("for review: approve, changes or comment"),
                   "state": s("for list: open, closed or all"), "query": s("for list: part of a title"), "limit": n("for list")}),
            &["action"],
        ),
        spec(
            "devplat_release",
            "Releases. action list, get (tag), draft_notes (changes since the last release as a list of commit subjects, to \
             edit into notes), create (tag, title, notes, target, draft, prerelease: asks the owner).",
            json!({"action": act("list, get, draft_notes, create"), "repo": repo, "tag": s("for example v1.2.0"), "title": s("release title"),
                   "notes": s("markdown release notes"), "target": s("branch or commit to tag; default branch"),
                   "draft": {"type": "boolean"}, "prerelease": {"type": "boolean"}, "since": s("for draft_notes: a tag to start from; default the latest release")}),
            &["action"],
        ),
        spec(
            "devplat_pipeline",
            "Pipelines (CI). action status (the latest runs, or run N with its jobs and their ids), logs (run, job: the end of \
             the job's log, tail_chars default 6000).",
            json!({"action": act("status, logs"), "repo": repo, "run": n("run number"), "job": n("job id from status"),
                   "ref": s("for status: only this branch"), "tail_chars": n("for logs: how much of the end, at most 20000"), "limit": n("for status")}),
            &["action"],
        ),
        spec(
            "devplat_notes",
            "Project notes kept on DevPlat. action list, search (query), add (text, optional title, tags, scope), pin or unpin (id). \
             Scope: repo (default), issue or pull (with number), release (with tag), run (with number), standalone. add, pin and unpin ask the owner.",
            json!({"action": act("list, search, add, pin, unpin"), "repo": repo, "scope": s("repo, issue, pull, release, run or standalone"),
                   "number": n("issue, pull or run number for that scope"), "tag": s("release tag for the release scope, or a note tag to filter by"),
                   "text": s("the note, markdown"), "title": s("short title"), "tags": {"type": "array", "items": {"type": "string"}},
                   "query": s("for search"), "id": n("note id, for pin and unpin"), "limit": n("for list and search")}),
            &["action"],
        ),
        spec(
            "devplat_journal",
            "What changed on DevPlat since a time: counts by kind and who, then the newest entries (issues opened, pushes, merges, \
             releases, runs). since: 2h, 1d, a unix time, or #N (an entry id from last_id).",
            json!({"since": s("for example 6h, 2d, 2026-12-11T09:00:00Z or #340"), "repo": repo, "actor": s("only this user"),
                   "kind": s("for example issue. or pull.merge"), "limit": n("entries to show, at most 50")}),
            &["since"],
        ),
        spec(
            "devplat_search",
            "Search DevPlat: code (default; where something is implemented), issues, or all (repositories, issues, pull requests).",
            json!({"query": s("3 to 200 characters"), "kind": s("code, issues or all"), "repo": s("limit code search to owner/name"),
                   "limit": n("at most 30")}),
            &["query"],
        ),
    ]
}

/// True when a request names DevPlat. The router counts that as a tool request: without it, "show me all issues on
/// DevPlat" has none of the router's verbs and the model would answer from memory, with no tools offered.
pub fn mentions(lower: &str) -> bool {
    lower.contains("devplat") || lower.contains("dev plat")
}

/// Which tools a request is about, by its words. The definitions are prompt text a small model must read first, so
/// only the tools the words point at are offered (with the skills that say how to use them). A request that names
/// DevPlat or a repository without more gets the five a first look needs.
pub fn focus(lower: &str) -> Vec<&'static str> {
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    let mut names: Vec<&'static str> = vec![];
    let mut add = |n: &[&'static str]| {
        for x in n {
            if !names.contains(x) {
                names.push(x);
            }
        }
    };
    let named = has(&["devplat", "dev plat"]);
    let repo_words = has(&["repo ", "repos", "repository", "repositories", "source host", "owner/"]);
    if has(&["issue", "bug report", "ticket"])
        && (named || repo_words || has(&["open an issue", "read it back", "list the issues"]))
    {
        add(&["devplat_issue", "devplat_repos"]);
    }
    if has(&[
        "pull request",
        "pull-request",
        " pr ",
        " prs",
        "review the pr",
        "merge request",
    ]) {
        add(&["devplat_pr", "devplat_read"]);
    }
    if has(&["release", "changelog", "release notes"]) && (named || repo_words || has(&["cut a release"])) {
        add(&["devplat_release", "devplat_repos"]);
    }
    if has(&[
        "pipeline",
        "failing ci",
        "ci fail",
        "ci run",
        "build fail",
        "the ci ",
        "ci log",
    ]) && (named || repo_words || has(&["ci"]))
    {
        add(&["devplat_pipeline", "devplat_read"]);
    }
    if has(&["project note", "notes on", "devplat note", "pin a note", "pinned note"]) || (named && has(&["note"])) {
        add(&["devplat_notes"]);
    }
    if named
        && has(&[
            "changed since",
            "what changed",
            "journal",
            "since yesterday",
            "hand over",
            "handover",
            "hand-over",
        ])
        || has(&["devplat journal", "journal since"])
    {
        add(&["devplat_journal", "devplat_notes"]);
    }
    if named && has(&["search", "where is", "where in", "implemented", "find "]) {
        add(&["devplat_search", "devplat_read"]);
    }
    if named
        || repo_words
            && has(&["list", "show", "which", "what"])
            && has(&["on devplat", "my repos", "the repos", "repositories"])
    {
        add(&[
            "devplat_whoami",
            "devplat_repos",
            "devplat_read",
            "devplat_issue",
            "devplat_search",
        ]);
    }
    if !names.is_empty() {
        names.extend(["skill_find", "skill_load"]);
    }
    names
}

/// Whether this call changes DevPlat. Anything that is not a known read counts as a write.
pub fn is_write(name: &str, a: &Value) -> bool {
    let action = a["action"].as_str().unwrap_or("").trim().to_lowercase();
    let reads: &[&str] = match name {
        "devplat_issue" | "devplat_pr" => &["list", "get"],
        "devplat_release" => &["list", "get", "draft_notes"],
        "devplat_pipeline" => &["status", "logs"],
        "devplat_notes" => &["list", "search"],
        "devplat_whoami" | "devplat_repos" | "devplat_read" | "devplat_journal" | "devplat_search" => return false,
        _ => return false,
    };
    !reads.contains(&action.as_str())
}

/// The spec as the policy sees this call: a write action is a `write` tool.
pub fn for_call(mut spec: ToolSpec, a: &Value) -> ToolSpec {
    if is_tool(spec.name) && is_write(spec.name, a) {
        spec.class = Class::Write;
    }
    spec
}

// ---- settings and the token ----------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Settings {
    /// DevPlat's address, for example `http://127.0.0.1:7900`.
    #[serde(default)]
    pub url: String,
    /// A reference to the token, never the token: `env:NAME`, `file:PATH` or `secret:NAME`.
    #[serde(default)]
    pub token: String,
    /// The repository used when a call names none (`owner/name`).
    #[serde(default)]
    pub repo: String,
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("devplat.json")
}

fn secrets_path(dir: &Path) -> PathBuf {
    dir.join("secrets.sealed")
}

const SECRETS_NAME: &str = "misty-secrets";

pub fn load(dir: &Path) -> Result<Settings, String> {
    match std::fs::read(settings_path(dir)) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", settings_path(dir).display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("{}: {e}", settings_path(dir).display())),
    }
}

pub fn save(dir: &Path, s: &Settings) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let text = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    std::fs::write(settings_path(dir), text).map_err(|e| format!("{}: {e}", settings_path(dir).display()))
}

fn read_secrets(dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let bytes = match std::fs::read(secrets_path(dir)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("secrets: {e}")),
    };
    let plain = crate::secretbox::open(dir, SECRETS_NAME, &bytes).map_err(|e| e.message)?;
    serde_json::from_slice(&plain).map_err(|e| format!("secrets: {e}"))
}

/// Keeps a secret under a name, sealed on disk. The value is never returned.
pub fn put_secret(dir: &Path, name: &str, value: &str) -> Result<(), String> {
    if !valid_secret_name(name) {
        return Err("a secret's name is letters, digits, - and _ (up to 40)".into());
    }
    let mut all = read_secrets(dir)?;
    all.insert(name.to_string(), value.to_string());
    let plain = serde_json::to_vec(&all).map_err(|e| e.to_string())?;
    let sealed = crate::secretbox::seal(dir, SECRETS_NAME, &plain).map_err(|e| e.message)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(secrets_path(dir), sealed).map_err(|e| format!("secrets: {e}"))
}

fn valid_secret_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 40 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What a reference points at. The only place a token value is read.
fn resolve_token(dir: &Path, reference: &str) -> Result<String, String> {
    let r = reference.trim();
    let missing = "DevPlat has no token yet: the owner sets one with misty.devplat.set (token_ref env:NAME, file:PATH or a token to keep sealed)";
    if r.is_empty() {
        return Err(missing.into());
    }
    let value = if let Some(name) = r.strip_prefix("env:") {
        std::env::var(name.trim()).map_err(|_| format!("the environment variable {} is not set in the hub's process (the owner sets it and restarts the hub, or picks another reference with misty.devplat.set)", name.trim()))?
    } else if let Some(path) = r.strip_prefix("file:") {
        let text = std::fs::read_to_string(path.trim())
            .map_err(|e| format!("the token file {} cannot be read: {e}", path.trim()))?;
        text.lines().next().unwrap_or("").to_string()
    } else if let Some(name) = r.strip_prefix("secret:") {
        read_secrets(dir)?.get(name.trim()).cloned().ok_or_else(|| {
            format!(
                "no secret named {} (the owner sets one with misty.devplat.set)",
                name.trim()
            )
        })?
    } else {
        return Err("the token setting must be a reference: env:NAME, file:PATH or secret:NAME, not the token itself (the owner fixes it with misty.devplat.set)".into());
    };
    let value = value.trim().to_string();
    if value.is_empty() {
        return Err(format!("the token {r} is empty"));
    }
    Ok(value)
}

// ---- the client ----------------------------------------------------------------------------------------------------

/// A failed call: what DevPlat said, and what it was.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    /// DevPlat's own advice (`hint`, `next`), when it gave any.
    pub advice: String,
}

type Api = Result<Value, ApiError>;

struct Client {
    base: String,
    token: String,
    http: reqwest::Client,
}

fn local_error(message: impl Into<String>) -> ApiError {
    ApiError {
        status: 0,
        code: "local".into(),
        message: message.into(),
        advice: String::new(),
    }
}

impl Client {
    fn open(dir: &Path) -> Result<(Client, Settings), String> {
        let st = load(dir)?;
        let url = st.url.trim().trim_end_matches('/').to_string();
        if url.is_empty() {
            return Err("DevPlat is not set up: the owner sets its address and token with misty.devplat.set".into());
        }
        let parsed = reqwest::Url::parse(&url).map_err(|e| format!("the DevPlat address {url} is not a URL: {e}"))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err("the DevPlat address must be http or https".into());
        }
        let token = resolve_token(dir, &st.token)?;
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            // the token goes to the configured server and nowhere else
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("ModelMistress-Misty/1")
            .build()
            .map_err(|e| e.to_string())?;
        Ok((Client { base: url, token, http }, st))
    }

    /// Token (and anything shaped like a DevPlat token) out of a text.
    fn scrub(&self, text: &str) -> String {
        scrub_tokens(&text.replace(&self.token, "[token]"))
    }

    async fn call(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, String)],
        body: Option<&Value>,
        key: Option<&str>,
    ) -> Api {
        let mut url = reqwest::Url::parse(&format!("{}/api/v1", self.base)).map_err(|e| local_error(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| local_error("the DevPlat address cannot take a path"))?
            .pop_if_empty()
            .extend(segments);
        let mut req = self
            .http
            .request(method, url)
            .bearer_auth(&self.token)
            .header("Accept", "application/json");
        let query: Vec<(&str, &String)> = query
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (*k, v))
            .collect();
        if !query.is_empty() {
            req = req.query(&query);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        if let Some(k) = key {
            req = req.header("Idempotency-Key", k);
        }
        let resp = req.send().await.map_err(|e| {
            let why = self.scrub(&e.to_string());
            ApiError {
                status: 0,
                code: "unreachable".into(),
                message: format!("cannot reach DevPlat at {}: {why}", self.base),
                advice: "is it running? The owner can check with misty.devplat.status".into(),
            }
        })?;
        let status = resp.status().as_u16();
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| local_error(self.scrub(&e.to_string())))?;
        if bytes.len() > 8_000_000 {
            return Err(local_error(
                "DevPlat's answer is too large; ask for less (a path, a shorter range)",
            ));
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let value: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({"text": text}));
        if (200..300).contains(&status) {
            return Ok(value);
        }
        let e = &value["error"];
        let message = e["message"].as_str().or(value["text"].as_str()).unwrap_or("").trim();
        let advice = [e["hint"].as_str(), e["next"].as_str()]
            .iter()
            .flatten()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        Err(ApiError {
            status,
            code: e["code"].as_str().unwrap_or("").to_string(),
            message: self.scrub(&short(message, 300)),
            advice: self.scrub(&short(&advice, 300)),
        })
    }

    async fn get(&self, segments: &[&str], query: &[(&str, String)]) -> Api {
        self.call(reqwest::Method::GET, segments, query, None, None).await
    }

    async fn send(&self, method: reqwest::Method, segments: &[&str], body: &Value, key: Option<&str>) -> Api {
        self.call(method, segments, &[], Some(body), key).await
    }
}

/// Anything shaped like a DevPlat token (`dpt_` and hex) becomes `[token]`.
pub fn scrub_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("dpt_") {
        let tail = &rest[i + 4..];
        let n = tail.bytes().take_while(|b| b.is_ascii_alphanumeric()).count();
        if n >= 16 {
            out.push_str(&rest[..i]);
            out.push_str("[token]");
            rest = &tail[n..];
        } else {
            out.push_str(&rest[..i + 4]);
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// What the model is told when a call failed: DevPlat's words, then what to do.
pub fn explain(e: &ApiError, what: &str) -> String {
    let said = if e.message.is_empty() {
        format!("DevPlat answered {}", e.status)
    } else {
        e.message.clone()
    };
    let next = match (e.status, e.code.as_str()) {
        (0, "unreachable") => return format!("{said}. {}", e.advice),
        (0, _) => String::new(),
        (401, _) => "The token was refused (wrong, expired or revoked). Tell the owner to make a new one and save it with misty.devplat.set; do not retry.".into(),
        (403, "scope_missing") => "The token lacks a scope for this. Tell the owner which one the message names; do not retry.".into(),
        (403, "repo_not_allowed") => "The token is limited to other repositories. Use devplat_repos to see which ones it may use.".into(),
        (403, _) => "You may not do this with this account. Tell the owner; do not retry.".into(),
        (404, _) => format!("Check the names: devplat_repos lists repositories, and the list action of {what} shows the numbers."),
        (409, _) => "The state changed under you. Read it again (get) before trying once more.".into(),
        (413, _) | (400, _) | (422, _) => "Fix the argument the message names and call again.".into(),
        (429, _) => "DevPlat asks for a pause: wait a little and call once more.".into(),
        (s, _) if s >= 500 => "DevPlat failed on its side; try once more, then tell the owner.".into(),
        _ => String::new(),
    };
    let advice = if e.advice.is_empty() {
        String::new()
    } else {
        format!(" DevPlat suggests: {}.", e.advice.trim_end_matches('.'))
    };
    format!(
        "{}{advice}{}",
        said.trim_end_matches('.').to_string() + ".",
        if next.is_empty() {
            String::new()
        } else {
            format!(" {next}")
        }
    )
}

// ---- small helpers -------------------------------------------------------------------------------------------------

fn short(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max).collect();
    format!("{}…", cut.trim_end())
}

/// A text cut to `max` characters, and whether it was.
fn cut(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        (s.to_string(), false)
    } else {
        (s.chars().take(max).collect(), true)
    }
}

fn text<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn need<'a>(a: &'a Value, k: &str, hint: &str) -> Result<&'a str, String> {
    text(a, k).ok_or_else(|| format!("{k} is required{hint}"))
}

/// A whole number the model may have written as text (`"12"`, `"#12"`).
fn int(a: &Value, k: &str) -> Option<i64> {
    match a.get(k)? {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().trim_start_matches('#').parse().ok(),
        _ => None,
    }
}

fn need_int(a: &Value, k: &str, what: &str) -> Result<i64, String> {
    int(a, k).filter(|n| *n > 0).ok_or_else(|| {
        format!("{k} is required: the {what} number, a positive whole number (the list action shows them)")
    })
}

fn limit(a: &Value, default: usize) -> usize {
    int(a, "limit")
        .map(|n| n.clamp(1, 100) as usize)
        .unwrap_or(default)
        .min(30.max(default))
}

fn bool_arg(a: &Value, k: &str) -> bool {
    match a.get(k) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// `owner/name` from the call, or the default; a pasted address of the repository is accepted too.
fn repo_of(a: &Value, st: &Settings) -> Result<(String, String), String> {
    let given = text(a, "repo").or_else(|| text(a, "repository")).map(str::to_string);
    let raw = given.clone().unwrap_or_else(|| st.repo.trim().to_string());
    if raw.is_empty() {
        return Err("repo is required (owner/name): devplat_repos lists them".into());
    }
    let mut r = raw.trim().trim_end_matches('/').trim_end_matches(".git").to_string();
    if r.starts_with("http://") || r.starts_with("https://") {
        let parts: Vec<&str> = r
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .split('/')
            .skip(1)
            .take(2)
            .collect();
        r = parts.join("/");
    }
    let ok_part = |p: &str| {
        !p.is_empty()
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            && p != ".."
            && p != "."
    };
    match r.split_once('/') {
        Some((o, n)) if ok_part(o) && ok_part(n) => Ok((o.to_string(), n.to_string())),
        _ => Err(format!(
            "repo must look like owner/name, not {:?}: devplat_repos lists them",
            short(&raw, 60)
        )),
    }
}

fn who_wrote(v: &Value) -> Value {
    json!(v["author"].as_str().or(v["actor"].as_str()).unwrap_or(""))
}

fn day(t: i64) -> String {
    chrono::DateTime::from_timestamp(t, 0)
        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

/// Items of a list answer: DevPlat's `{items}` shape or a bare array.
fn items(v: &Value) -> Vec<Value> {
    v["items"]
        .as_array()
        .or_else(|| v.as_array())
        .cloned()
        .unwrap_or_default()
}

fn listing(all: Vec<Value>, max: usize, shape: impl Fn(&Value) -> Value, more: &str) -> Value {
    let total = all.len();
    let shown: Vec<Value> = all.iter().take(max).map(&shape).collect();
    let mut out = json!({"count": shown.len(), "items": shown});
    if total > max {
        out["more"] = json!(format!("{} more not shown; {more}", total - max));
    }
    out
}

// ---- running -------------------------------------------------------------------------------------------------------

/// Runs one DevPlat tool. The policy decision (and any approval) was made by the caller.
pub async fn run(dir: &Path, name: &str, a: &Value) -> Result<Value, String> {
    let (c, st) = Client::open(dir)?;
    let result = match name {
        "devplat_whoami" => whoami(&c, &st).await,
        "devplat_repos" => repos(&c, a).await,
        "devplat_read" => read(&c, &st, a).await,
        "devplat_issue" => issue(&c, &st, a).await,
        "devplat_pr" => pr(&c, &st, a).await,
        "devplat_release" => release(&c, &st, a).await,
        "devplat_pipeline" => pipeline(&c, &st, a).await,
        "devplat_notes" => notes(&c, &st, a).await,
        "devplat_journal" => journal(&c, &st, a).await,
        "devplat_search" => search(&c, &st, a).await,
        other => return Err(format!("no tool named {other}")),
    };
    match result {
        Ok(v) => Ok(v),
        Err(Failure::Plain(m)) => Err(c.scrub(&m)),
        Err(Failure::Api(e)) => Err(explain(&e, name)),
    }
}

enum Failure {
    Plain(String),
    Api(ApiError),
}

impl From<String> for Failure {
    fn from(s: String) -> Self {
        Failure::Plain(s)
    }
}
impl From<&str> for Failure {
    fn from(s: &str) -> Self {
        Failure::Plain(s.to_string())
    }
}
impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Failure::Api(e)
    }
}

type Out = Result<Value, Failure>;

/// A small model sometimes writes both arguments into one: `Crash on start', body': 'It crashes.'` as the title.
/// When there is no body and the title carries a `body` key, they are told apart again.
fn unmerge(title: &str, body: &str) -> (String, String) {
    if !body.is_empty() {
        return (title.to_string(), body.to_string());
    }
    let lower = title.to_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("body") {
        let at = from + i;
        let before = title[..at].trim_end();
        let after = title[at + 4..].trim_start_matches(['\'', '"']).trim_start();
        if before.ends_with(['\'', '"', ',']) && after.starts_with(':') {
            let head = before.trim_end_matches(|c: char| c == '\'' || c == '"' || c == ',' || c.is_whitespace());
            let rest = after[1..].trim().trim_matches(|c: char| c == '\'' || c == '"').trim();
            if !head.is_empty() && !rest.is_empty() {
                return (head.to_string(), rest.to_string());
            }
        }
        from = at + 4;
    }
    (title.to_string(), String::new())
}

/// A key that makes a repeated create (a model that retries) do nothing the second time.
fn key_of(tool: &str, a: &Value) -> String {
    let mut h = Sha256::new();
    h.update(tool.as_bytes());
    h.update(a.to_string().as_bytes());
    let d = h.finalize();
    format!(
        "mm-{}",
        d.iter().take(12).map(|b| format!("{b:02x}")).collect::<String>()
    )
}

async fn whoami(c: &Client, st: &Settings) -> Out {
    let mut out = match c.get(&["whoami"], &[]).await {
        Ok(v) => {
            let token = &v["token"];
            json!({"user": v["user"], "admin": v["admin"], "token": {"label": token["label"], "scopes": token["scopes"],
                   "repositories": token["repositories"], "expires": token["expires"]},
                   "tools": v["tools"], "features": v["features"], "server": v["server"]})
        }
        // an older DevPlat has no /whoami: /me says who, /meta which server
        Err(e) if e.status == 404 => {
            let me = c.get(&["me"], &[]).await?;
            let meta = c.get(&["meta"], &[]).await.unwrap_or(Value::Null);
            json!({"user": me["name"], "admin": me["is_admin"] == 1,
                   "server": {"name": meta["name"], "version": meta["version"], "base_url": meta["base_url"]}})
        }
        Err(e) => return Err(e.into()),
    };
    out["url"] = json!(c.base);
    out["default_repo"] = json!(if st.repo.is_empty() {
        Value::Null
    } else {
        json!(st.repo)
    });
    Ok(out)
}

async fn repos(c: &Client, a: &Value) -> Out {
    let max = limit(a, 30);
    let q = vec![
        ("q", text(a, "query").unwrap_or("").to_string()),
        ("owner", text(a, "owner").unwrap_or("").to_string()),
    ];
    let v = c.get(&["repos"], &q).await?;
    Ok(listing(
        items(&v),
        max,
        |r| {
            json!({"repo": format!("{}/{}", r["owner"].as_str().unwrap_or(""), r["name"].as_str().unwrap_or("")),
                   "description": short(r["description"].as_str().unwrap_or(""), 120),
                   "default_branch": r["default_branch"], "visibility": r["visibility"],
                   "open_issues": r["open_issues"], "open_pulls": r["open_pulls"]})
        },
        "narrow with query or owner",
    ))
}

const FILE_CHARS: usize = 12_000;
const DIFF_CHARS: usize = 16_000;

/// A diff as text: a header per file, then its hunks with the signs. Cut at `budget` characters, saying so.
fn render_diff(files: &[Value], budget: usize) -> (String, bool) {
    let mut out = String::new();
    let mut cut_off = false;
    'files: for f in files {
        let path = f["path"].as_str().unwrap_or("?");
        let old = f["old_path"]
            .as_str()
            .filter(|o| *o != path)
            .map(|o| format!(" (was {o})"))
            .unwrap_or_default();
        out.push_str(&format!(
            "=== {path}{old} [{}, +{} -{}]\n",
            f["status"].as_str().unwrap_or("modified"),
            f["additions"].as_u64().unwrap_or(0),
            f["deletions"].as_u64().unwrap_or(0)
        ));
        if f["binary"] == true {
            out.push_str("(binary file)\n");
            continue;
        }
        for h in f["hunks"].as_array().into_iter().flatten() {
            out.push_str(h["header"].as_str().unwrap_or("@@"));
            out.push('\n');
            for l in h["lines"].as_array().into_iter().flatten() {
                out.push_str(l["t"].as_str().unwrap_or(" "));
                out.push_str(l["s"].as_str().unwrap_or(""));
                out.push('\n');
                if out.len() > budget {
                    cut_off = true;
                    break 'files;
                }
            }
        }
        if f["truncated"] == true {
            out.push_str("(DevPlat cut this file's diff)\n");
        }
    }
    let (t, c2) = cut(&out, budget);
    (t, cut_off || c2)
}

fn file_summary(files: &[Value]) -> Vec<Value> {
    files
        .iter()
        .take(60)
        .map(|f| json!({"path": f["path"], "status": f["status"], "additions": f["additions"], "deletions": f["deletions"]}))
        .collect()
}

async fn read(c: &Client, st: &Settings, a: &Value) -> Out {
    let (o, n) = repo_of(a, st)?;
    let rf = text(a, "ref").unwrap_or("").to_string();
    // a pull request's diff
    if int(a, "pr").is_some() {
        let num = need_int(a, "pr", "pull request")?;
        let v = c.get(&["repos", &o, &n, "pulls", &num.to_string()], &[]).await?;
        let files = v["files"].as_array().cloned().unwrap_or_default();
        let (diff, cut_off) = render_diff(&files, DIFF_CHARS);
        return Ok(
            json!({"repo": format!("{o}/{n}"), "pr": num, "title": short(v["title"].as_str().unwrap_or(""), 200),
            "head": v["head_branch"], "base": v["base_branch"], "files": file_summary(&files), "diff": diff,
            "truncated": cut_off, "next": if cut_off { "the diff was cut: read the files that matter one at a time with path and ref set to the head branch" } else { "" }}),
        );
    }
    if let Some(sha) = text(a, "commit") {
        let v = c.get(&["repos", &o, &n, "commits", sha], &[]).await?;
        let files = v["files"].as_array().cloned().unwrap_or_default();
        let (diff, cut_off) = render_diff(&files, DIFF_CHARS);
        return Ok(
            json!({"repo": format!("{o}/{n}"), "commit": v["sha"], "subject": short(v["subject"].as_str().unwrap_or(""), 200),
            "author": v["author"], "files": file_summary(&files), "diff": diff, "truncated": cut_off}),
        );
    }
    if let (Some(base), Some(head)) = (text(a, "base"), text(a, "head")) {
        let v = c
            .get(
                &["repos", &o, &n, "compare"],
                &[("base", base.to_string()), ("head", head.to_string())],
            )
            .await?;
        let files = v["files"].as_array().cloned().unwrap_or_default();
        let (diff, cut_off) = render_diff(&files, DIFF_CHARS);
        let commits: Vec<Value> = v["commits"].as_array().into_iter().flatten().take(30).map(|x| json!({"sha": short(x["sha"].as_str().unwrap_or(""), 10), "subject": short(x["subject"].as_str().unwrap_or(""), 120)})).collect();
        return Ok(
            json!({"repo": format!("{o}/{n}"), "base": base, "head": head, "commits": commits, "files": file_summary(&files), "diff": diff, "truncated": cut_off}),
        );
    }
    if text(a, "base").is_some() || text(a, "head").is_some() {
        return Err("base and head go together: name both branches to compare".into());
    }
    let path = text(a, "path").unwrap_or("").to_string();
    let folder = path.is_empty() || path.ends_with('/');
    let path = path.trim_end_matches('/').to_string();
    let q = vec![("path", path.clone()), ("ref", rf.clone())];
    if !folder {
        match c.get(&["repos", &o, &n, "blob"], &q).await {
            Ok(v) => {
                if v["binary"] == true {
                    return Ok(
                        json!({"repo": format!("{o}/{n}"), "path": path, "binary": true, "size": v["size"], "note": "a binary file: not shown"}),
                    );
                }
                let body = v["text"].as_str().unwrap_or("");
                let lines: Vec<&str> = body.lines().collect();
                let from = int(a, "start_line").unwrap_or(1).max(1) as usize;
                let to = int(a, "end_line")
                    .map(|x| x.max(0) as usize)
                    .unwrap_or(lines.len())
                    .min(lines.len());
                let slice = if from > to {
                    String::new()
                } else {
                    lines[from - 1..to].join("\n")
                };
                let (t, cut_off) = cut(&slice, FILE_CHARS);
                return Ok(
                    json!({"repo": format!("{o}/{n}"), "path": path, "ref": v["ref"], "start_line": from, "end_line": to,
                    "total_lines": lines.len(), "text": t, "truncated": cut_off,
                    "next": if cut_off { "cut: ask for a smaller range with start_line and end_line" } else { "" }}),
                );
            }
            // a folder named without the trailing slash
            Err(e) if e.status == 400 || e.status == 404 => {
                if let Ok(v) = c.get(&["repos", &o, &n, "tree"], &q).await {
                    return Ok(tree_out(&o, &n, &path, &v));
                }
                return Err(e.into());
            }
            Err(e) => return Err(e.into()),
        }
    }
    let v = c.get(&["repos", &o, &n, "tree"], &q).await?;
    Ok(tree_out(&o, &n, &path, &v))
}

fn tree_out(o: &str, n: &str, path: &str, v: &Value) -> Value {
    let entries = v["entries"].as_array().cloned().unwrap_or_default();
    let mut out = listing(
        entries,
        100,
        |e| json!({"name": e["name"], "type": e["type"], "size": e["size"]}),
        "read a sub-folder with path",
    );
    out["repo"] = json!(format!("{o}/{n}"));
    out["path"] = json!(path);
    out["ref"] = v["ref"].clone();
    if path.is_empty() {
        if let Some(r) = v["readme"].as_str() {
            out["readme"] = json!(cut(r, 1500).0);
        }
    }
    out
}

/// The comments of an issue or a pull request, newest few.
fn timeline(v: &Value) -> Value {
    let all = v["timeline"].as_array().cloned().unwrap_or_default();
    let skip = all.len().saturating_sub(15);
    json!(all
        .iter()
        .skip(skip)
        .map(
            |c| json!({"author": c["author"], "at": day(c["created"].as_i64().unwrap_or(0)),
        "body": short(c["body"].as_str().unwrap_or(""), 800), "on": c["path"].as_str().filter(|p| !p.is_empty())})
        )
        .collect::<Vec<_>>())
}

fn issue_row(i: &Value) -> Value {
    json!({"number": i["number"], "title": short(i["title"].as_str().unwrap_or(""), 160), "state": i["state"], "author": i["author"],
           "labels": i["labels"], "assignees": i["assignees"], "comments": i["comments"], "updated": day(i["updated"].as_i64().unwrap_or(0))})
}

/// The `state` filter of a list. DevPlat knows `open` and `closed`; it has no `all`: it answers an empty list to
/// `state=all`, and every state when the filter is left out. So `all` (or `any`) sends nothing.
fn list_state(a: &Value) -> String {
    match text(a, "state").unwrap_or("open").to_lowercase().as_str() {
        "all" | "any" | "" => String::new(),
        s => s.to_string(),
    }
}

async fn issue(c: &Client, st: &Settings, a: &Value) -> Out {
    let action = need(a, "action", " (list, get, open, comment, close or reopen)")?.to_lowercase();
    let (o, n) = repo_of(a, st)?;
    let full = format!("{o}/{n}");
    match action.as_str() {
        "list" => {
            let v = c
                .get(
                    &["repos", &o, &n, "issues"],
                    &[
                        ("state", list_state(a)),
                        ("q", text(a, "query").unwrap_or("").to_string()),
                    ],
                )
                .await?;
            let rows: Vec<Value> = items(&v).into_iter().filter(|i| i["is_pull"] != 1).collect();
            let mut out = listing(rows, limit(a, 20), issue_row, "narrow with query or state");
            out["repo"] = json!(full);
            Ok(out)
        }
        "get" => {
            let num = need_int(a, "number", "issue")?;
            let v = c.get(&["repos", &o, &n, "issues", &num.to_string()], &[]).await?;
            Ok(
                json!({"repo": full, "number": v["number"], "title": short(v["title"].as_str().unwrap_or(""), 300), "state": v["state"],
                "author": v["author"], "labels": v["labels"], "assignees": v["assignees"], "created": day(v["created"].as_i64().unwrap_or(0)),
                "body": cut(v["body"].as_str().unwrap_or(""), 4000).0, "comments": timeline(&v)}),
            )
        }
        "open" => {
            let (title, body) = unmerge(
                need(a, "title", ": one line saying what is wrong or wanted")?,
                text(a, "body").unwrap_or(""),
            );
            let (title, body) = (title.as_str(), body.as_str());
            if title.chars().count() > 200 {
                return Err("title is one line of at most 200 characters; put the detail in body".into());
            }
            let mut payload = json!({"title": title, "body": body});
            if let Some(l) = a.get("labels").filter(|l| l.is_array()) {
                payload["labels"] = l.clone();
            }
            let v = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "issues"],
                    &payload,
                    Some(&key_of("issue.open", &json!([full, title, body]))),
                )
                .await?;
            // read it back from DevPlat, so the answer says what was stored, not what was sent
            let number = v["number"].as_i64().unwrap_or(0).to_string();
            let stored = c.get(&["repos", &o, &n, "issues", &number], &[]).await.ok();
            let read_back = stored.as_ref().map(|s| {
                json!({"title": short(s["title"].as_str().unwrap_or(""), 200), "state": s["state"], "author": s["author"],
                       "body": short(s["body"].as_str().unwrap_or(""), 300)})
            });
            Ok(
                json!({"opened": true, "repo": full, "number": v["number"], "title": short(v["title"].as_str().unwrap_or(title), 200),
                "url": format!("{}/{}/issues/{}", c.base, full, v["number"]), "read_back": read_back,
                "next": if read_back.is_some() { "read back from DevPlat: tell the owner the number, title and url" } else { "could not read it back: call devplat_issue with action get and this number" }}),
            )
        }
        "comment" => {
            let num = need_int(a, "number", "issue")?;
            let body = need(a, "body", ": the comment, markdown")?;
            let v = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "issues", &num.to_string(), "comments"],
                    &json!({"body": body}),
                    Some(&key_of("issue.comment", &json!([full, num, body]))),
                )
                .await?;
            Ok(json!({"commented": true, "repo": full, "number": num, "comment_id": v["id"]}))
        }
        "close" | "reopen" => {
            let num = need_int(a, "number", "issue")?;
            let state = if action == "close" { "closed" } else { "open" };
            if let Some(why) = text(a, "body") {
                c.send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "issues", &num.to_string(), "comments"],
                    &json!({"body": why}),
                    None,
                )
                .await?;
            }
            let v = c
                .send(
                    reqwest::Method::PATCH,
                    &["repos", &o, &n, "issues", &num.to_string()],
                    &json!({"state": state}),
                    None,
                )
                .await?;
            Ok(json!({"repo": full, "number": num, "state": v["state"]}))
        }
        other => Err(format!("action {other:?} is not one of list, get, open, comment, close, reopen").into()),
    }
}

fn pr_row(p: &Value) -> Value {
    let state = if p["merged_at"].is_null() {
        p["state"].clone()
    } else {
        json!("merged")
    };
    json!({"number": p["number"], "title": short(p["title"].as_str().unwrap_or(""), 160), "state": state, "author": p["author"],
           "head": p["head_branch"], "base": p["base_branch"], "draft": p["draft"] == 1 || p["draft"] == true,
           "updated": day(p["updated"].as_i64().unwrap_or(0))})
}

async fn pr(c: &Client, st: &Settings, a: &Value) -> Out {
    let action = need(a, "action", " (list, get, open, review or comment)")?.to_lowercase();
    let (o, n) = repo_of(a, st)?;
    let full = format!("{o}/{n}");
    match action.as_str() {
        "list" => {
            let v = c
                .get(
                    &["repos", &o, &n, "pulls"],
                    &[
                        ("state", list_state(a)),
                        ("q", text(a, "query").unwrap_or("").to_string()),
                    ],
                )
                .await?;
            let mut out = listing(items(&v), limit(a, 20), pr_row, "narrow with query or state");
            out["repo"] = json!(full);
            Ok(out)
        }
        "get" => {
            let num = need_int(a, "number", "pull request")?;
            let v = c.get(&["repos", &o, &n, "pulls", &num.to_string()], &[]).await?;
            let files = v["files"].as_array().cloned().unwrap_or_default();
            let reviews: Vec<Value> = v["reviews"].as_array().into_iter().flatten().take(20)
                .map(|r| json!({"by": r["author"].as_str().or(r["reviewer"].as_str()), "state": r["state"], "body": short(r["body"].as_str().unwrap_or(""), 400)})).collect();
            let m = &v["merge"];
            let mut out = pr_row(&v);
            out["repo"] = json!(full);
            out["body"] = json!(cut(v["body"].as_str().unwrap_or(""), 3000).0);
            out["commits"] = json!(v["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .take(20)
                .map(|x| short(x["subject"].as_str().unwrap_or(""), 120))
                .collect::<Vec<_>>());
            out["files"] = json!(file_summary(&files));
            out["reviews"] = json!(reviews);
            out["checks"] = m["checks"].clone();
            out["merge"] = json!({"may_merge": m["may_merge"], "blockers": m["blockers"], "conflicts": m["conflicts"]});
            out["comments"] = timeline(&v);
            out["next"] = json!("read the changes with devplat_read and pr set to this number");
            Ok(out)
        }
        "open" => {
            let title = need(a, "title", "")?;
            let head = need(a, "head", ": the branch that has the changes")?;
            let base = need(a, "base", ": the branch to merge into")?;
            let body = text(a, "body").unwrap_or("");
            let v = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "pulls"],
                    &json!({"title": title, "head": head, "base": base, "body": body}),
                    Some(&key_of("pr.open", &json!([full, title, head, base]))),
                )
                .await?;
            Ok(
                json!({"opened": true, "repo": full, "number": v["number"], "title": short(title, 200), "head": head, "base": base,
                "url": format!("{}/{}/pulls/{}", c.base, full, v["number"])}),
            )
        }
        "comment" => {
            let num = need_int(a, "number", "pull request")?;
            let body = need(a, "body", ": the comment, markdown")?;
            let v = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "issues", &num.to_string(), "comments"],
                    &json!({"body": body}),
                    Some(&key_of("pr.comment", &json!([full, num, body]))),
                )
                .await?;
            Ok(json!({"commented": true, "repo": full, "number": num, "comment_id": v["id"]}))
        }
        "review" => {
            let num = need_int(a, "number", "pull request")?;
            let verdict = need(a, "verdict", ": approve, changes or comment")?.to_lowercase();
            let (old, new) = match verdict.as_str() {
                "approve" | "approved" => ("approved", "approve"),
                "changes" | "request_changes" | "changes_requested" => ("changes", "request_changes"),
                "comment" | "commented" => ("commented", "comment"),
                other => return Err(format!("verdict {other:?} is not one of approve, changes, comment").into()),
            };
            let body = text(a, "body").unwrap_or("");
            if old == "changes" && body.is_empty() {
                return Err("asking for changes needs a body that says what to change".into());
            }
            let seg = num.to_string();
            let key = key_of("pr.review", &json!([full, num, old, body]));
            let first = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "pulls", &seg, "reviews"],
                    &json!({"state": old, "body": body}),
                    Some(&key),
                )
                .await;
            // a newer DevPlat names the verdicts approve, request_changes, comment
            let done = match first {
                Err(e) if e.status == 400 && e.message.contains("approves, requests changes or comments") => {
                    c.send(
                        reqwest::Method::POST,
                        &["repos", &o, &n, "pulls", &seg, "reviews"],
                        &json!({"state": new, "body": body}),
                        Some(&key),
                    )
                    .await?
                }
                other => other?,
            };
            let _ = done;
            Ok(json!({"reviewed": true, "repo": full, "number": num, "verdict": old}))
        }
        other => Err(format!("action {other:?} is not one of list, get, open, review, comment").into()),
    }
}

async fn release(c: &Client, st: &Settings, a: &Value) -> Out {
    let action = need(a, "action", " (list, get, draft_notes or create)")?.to_lowercase();
    let (o, n) = repo_of(a, st)?;
    let full = format!("{o}/{n}");
    let rel_row = |r: &Value| {
        json!({"tag": r["tag"], "title": short(r["title"].as_str().or(r["name"].as_str()).unwrap_or(""), 120),
        "draft": r["draft"] == 1 || r["draft"] == true, "prerelease": r["prerelease"] == 1 || r["prerelease"] == true,
        "created": day(r["created"].as_i64().unwrap_or(0))})
    };
    match action.as_str() {
        "list" => {
            let v = c.get(&["repos", &o, &n, "releases"], &[]).await?;
            let mut out = listing(items(&v), limit(a, 15), rel_row, "ask for fewer");
            out["repo"] = json!(full);
            Ok(out)
        }
        "get" => {
            let tag = need(a, "tag", ": a release tag from the list action")?;
            let v = c.get(&["repos", &o, &n, "releases"], &[]).await?;
            let found = items(&v).into_iter().find(|r| r["tag"].as_str() == Some(tag));
            match found {
                Some(r) => {
                    let mut out = rel_row(&r);
                    out["repo"] = json!(full);
                    out["notes"] = json!(cut(r["notes"].as_str().or(r["body"].as_str()).unwrap_or(""), 4000).0);
                    out["assets"] = json!(r["assets"].as_array().map(|x| x.len()).unwrap_or(0));
                    Ok(out)
                }
                None => {
                    Err(format!("no release with the tag {tag:?} in {full}: the list action shows the tags").into())
                }
            }
        }
        "draft_notes" => {
            let rels = items(&c.get(&["repos", &o, &n, "releases"], &[]).await?);
            let since = text(a, "since").map(str::to_string).or_else(|| {
                rels.iter()
                    .find(|r| r["draft"] != 1 && r["draft"] != true)
                    .and_then(|r| r["tag"].as_str().map(str::to_string))
            });
            let target = text(a, "target").unwrap_or("");
            let head = if target.is_empty() {
                "HEAD".to_string()
            } else {
                target.to_string()
            };
            let Some(base) = since else {
                // no earlier release: the newest commits are the notes
                let v = c
                    .get(
                        &["repos", &o, &n, "commits"],
                        &[("ref", if target.is_empty() { String::new() } else { head })],
                    )
                    .await?;
                let subjects: Vec<String> = items(&v)
                    .iter()
                    .take(30)
                    .map(|x| short(x["subject"].as_str().unwrap_or(""), 120))
                    .collect();
                return Ok(
                    json!({"repo": full, "since": Value::Null, "commits": subjects, "note": "no earlier release: these are the newest commits",
                    "next": "write the notes from these subjects, then create the release with devplat_release action create"}),
                );
            };
            let v = c
                .get(
                    &["repos", &o, &n, "compare"],
                    &[
                        ("base", base.clone()),
                        (
                            "head",
                            if head == "HEAD" {
                                default_branch(c, &o, &n).await
                            } else {
                                head
                            },
                        ),
                    ],
                )
                .await?;
            let commits: Vec<Value> = v["commits"].as_array().cloned().unwrap_or_default();
            let subjects: Vec<String> = commits
                .iter()
                .rev()
                .take(60)
                .map(|x| short(x["subject"].as_str().unwrap_or(""), 120))
                .collect();
            let files: Vec<Value> = v["files"].as_array().cloned().unwrap_or_default();
            Ok(
                json!({"repo": full, "since": base, "commit_count": commits.len(), "commits": subjects, "files_changed": files.len(),
                "next": "write the notes from these subjects (group them: added, fixed, changed), then create the release with devplat_release action create"}),
            )
        }
        "create" => {
            let tag = need(a, "tag", ": for example v1.2.0")?;
            let title = text(a, "title").unwrap_or(tag);
            let notes = need(
                a,
                "notes",
                ": the release notes, markdown (devplat_release action draft_notes lists the changes)",
            )?;
            let mut payload = json!({"tag": tag, "title": title, "name": title, "notes": notes, "body": notes,
                "draft": bool_arg(a, "draft"), "prerelease": bool_arg(a, "prerelease")});
            if let Some(t) = text(a, "target") {
                payload["target"] = json!(t);
            }
            let v = c
                .send(
                    reqwest::Method::POST,
                    &["repos", &o, &n, "releases"],
                    &payload,
                    Some(&key_of("release.create", &json!([full, tag]))),
                )
                .await?;
            Ok(
                json!({"created": true, "repo": full, "tag": v["tag"], "draft": payload["draft"], "url": format!("{}/{}/releases", c.base, full)}),
            )
        }
        other => Err(format!("action {other:?} is not one of list, get, draft_notes, create").into()),
    }
}

async fn default_branch(c: &Client, o: &str, n: &str) -> String {
    match c.get(&["repos", o, n], &[]).await {
        Ok(v) => v["default_branch"].as_str().unwrap_or("main").to_string(),
        Err(_) => "main".into(),
    }
}

async fn pipeline(c: &Client, st: &Settings, a: &Value) -> Out {
    let action = need(a, "action", " (status or logs)")?.to_lowercase();
    let (o, n) = repo_of(a, st)?;
    let full = format!("{o}/{n}");
    match action.as_str() {
        "status" => {
            if int(a, "run").is_some() {
                let num = need_int(a, "run", "run")?;
                let v = c.get(&["repos", &o, &n, "runs", &num.to_string()], &[]).await?;
                let jobs: Vec<Value> = v["jobs"].as_array().into_iter().flatten().take(40)
                    .map(|j| json!({"job": j["id"], "name": short(j["name"].as_str().unwrap_or(""), 80), "status": j["status"]})).collect();
                return Ok(
                    json!({"repo": full, "run": v["number"], "status": v["status"], "ref": v["ref"].as_str().or(v["branch"].as_str()),
                    "sha": v["sha"].as_str().map(|s| short(s, 10)), "jobs": jobs,
                    "next": "read a failed job's log with action logs, run and job"}),
                );
            }
            let v = c
                .get(
                    &["repos", &o, &n, "runs"],
                    &[("ref", text(a, "ref").unwrap_or("").to_string())],
                )
                .await?;
            let mut out = listing(
                items(&v),
                limit(a, 10),
                |r| {
                    json!({"run": r["number"], "status": r["status"], "ref": r["ref"].as_str().or(r["branch"].as_str()),
                "sha": r["sha"].as_str().map(|s| short(s, 10)), "started": day(r["created"].as_i64().or(r["started"].as_i64()).unwrap_or(0))})
                },
                "narrow with ref",
            );
            out["repo"] = json!(full);
            if out["count"] == 0 {
                out["note"] = json!("no runs yet (or CI is off for this repository)");
            }
            Ok(out)
        }
        "logs" => {
            let run = need_int(a, "run", "run")?;
            let job = need_int(a, "job", "job id")?;
            let tail = int(a, "tail_chars").map(|t| t.clamp(200, 20_000)).unwrap_or(6000) as usize;
            let v = c
                .get(
                    &[
                        "repos",
                        &o,
                        &n,
                        "runs",
                        &run.to_string(),
                        "jobs",
                        &job.to_string(),
                        "log",
                    ],
                    &[("tail_bytes", (tail * 2).to_string())],
                )
                .await?;
            let log = v["text"].as_str().unwrap_or("");
            let total = log.chars().count();
            let shown: String = if total > tail {
                log.chars().skip(total - tail).collect()
            } else {
                log.to_string()
            };
            Ok(
                json!({"repo": full, "run": run, "job": job, "status": v["status"], "text": shown, "cut_at_start": total > tail,
                "next": "find the first error in the text; if it is cut, ask for more with tail_chars (at most 20000)"}),
            )
        }
        other => Err(format!("action {other:?} is not one of status, logs").into()),
    }
}

fn note_row(n: &Value) -> Value {
    json!({"id": n["id"], "title": short(n["title"].as_str().unwrap_or(""), 120), "body": short(n["body"].as_str().or(n["excerpt"].as_str()).unwrap_or(""), 500),
        "via": n["author_label"],
           "pinned": n["pinned"] == 1 || n["pinned"] == true, "tags": n["tags"], "author": who_wrote(n),
           "scope": n["scope"], "edited": day(n["updated"].as_i64().or(n["edited"].as_i64()).or(n["created"].as_i64()).unwrap_or(0))})
}

/// The path segments of the list/add endpoint for a notes scope.
fn note_path(o: &str, n: &str, a: &Value) -> Result<(Vec<String>, String), String> {
    let scope = text(a, "scope").unwrap_or("repo").to_lowercase();
    let r = |rest: &[&str]| {
        ["repos", o, n]
            .iter()
            .chain(rest)
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
    };
    Ok(match scope.as_str() {
        "repo" | "repository" => (r(&["notes"]), "repo".into()),
        "issue" => (
            r(&["issues", &need_int(a, "number", "issue")?.to_string(), "notes"]),
            "issue".into(),
        ),
        "pull" | "pr" => (
            r(&["pulls", &need_int(a, "number", "pull request")?.to_string(), "notes"]),
            "pull".into(),
        ),
        "run" => (
            r(&["runs", &need_int(a, "number", "run")?.to_string(), "notes"]),
            "run".into(),
        ),
        "release" => (
            r(&["releases", need(a, "tag", " for the release scope")?, "notes"]),
            "release".into(),
        ),
        "standalone" => (vec!["notes".into()], "standalone".into()),
        other => {
            return Err(format!(
                "scope {other:?} is not one of repo, issue, pull, release, run, standalone"
            ))
        }
    })
}

fn no_notes(e: ApiError) -> Failure {
    if e.status == 404
        && (e.code == "not_found" || e.code.is_empty() || e.code == "disabled")
        && e.message.to_lowercase().contains("endpoint")
    {
        Failure::Plain("this DevPlat has no notes yet (it is older than the notes feature): tell the owner; keep the text in an issue comment meanwhile".into())
    } else {
        Failure::Api(e)
    }
}

async fn notes(c: &Client, st: &Settings, a: &Value) -> Out {
    let action = need(a, "action", " (list, search, add, pin or unpin)")?.to_lowercase();
    match action.as_str() {
        "list" | "search" => {
            let search = action == "search";
            let query = if search {
                need(a, "query", " for search")?.to_string()
            } else {
                text(a, "query").unwrap_or("").to_string()
            };
            let (o, n) = repo_of(a, st).unwrap_or_default();
            let scoped = a.get("scope").is_some() || !(o.is_empty());
            let (path, _) = if scoped && !o.is_empty() {
                note_path(&o, &n, a)?
            } else {
                (vec!["notes".to_string()], "all".into())
            };
            let segs: Vec<&str> = path.iter().map(String::as_str).collect();
            let tag = if a.get("scope").is_some() && text(a, "scope") == Some("release") {
                String::new()
            } else {
                text(a, "tag").unwrap_or("").to_string()
            };
            let v = c
                .get(
                    &segs,
                    &[("query", query), ("tag", tag), ("limit", limit(a, 20).to_string())],
                )
                .await
                .map_err(no_notes)?;
            let mut out = listing(items(&v), limit(a, 20), note_row, "search with query or tag");
            if !o.is_empty() {
                out["repo"] = json!(format!("{o}/{n}"));
            }
            Ok(out)
        }
        "add" => {
            let body = need(a, "text", ": the note, markdown")?;
            if body.chars().count() > 20_000 {
                return Err("a note is at most 20000 characters; split it".into());
            }
            let (o, n) = if text(a, "scope") == Some("standalone") {
                (String::new(), String::new())
            } else {
                repo_of(a, st)?
            };
            let (path, scope) = note_path(&o, &n, a)?;
            let segs: Vec<&str> = path.iter().map(String::as_str).collect();
            let mut payload = json!({"scope": scope, "body": body});
            if let Some(t) = text(a, "title") {
                payload["title"] = json!(t);
            }
            if let Some(tags) = a.get("tags").filter(|t| t.is_array()) {
                payload["tags"] = tags.clone();
            }
            if bool_arg(a, "pinned") {
                payload["pinned"] = json!(true);
            }
            let v = c
                .send(
                    reqwest::Method::POST,
                    &segs,
                    &payload,
                    Some(&key_of("note.add", &json!([path, body]))),
                )
                .await
                .map_err(no_notes)?;
            Ok(
                json!({"added": true, "id": v["id"], "scope": scope, "repo": if o.is_empty() { Value::Null } else { json!(format!("{o}/{n}")) }}),
            )
        }
        "pin" | "unpin" => {
            let id = need_int(a, "id", "note id")?;
            let seg = id.to_string();
            // `rev` makes a concurrent edit a conflict; read the note first when we can
            let current = c.get(&["notes", &seg], &[]).await.map_err(no_notes)?;
            let mut payload = json!({"pinned": action == "pin"});
            if let Some(rev) = current.get("rev").filter(|r| !r.is_null()) {
                payload["rev"] = rev.clone();
            }
            c.send(reqwest::Method::PATCH, &["notes", &seg], &payload, None)
                .await
                .map_err(no_notes)?;
            Ok(json!({"id": id, "pinned": action == "pin"}))
        }
        other => Err(format!("action {other:?} is not one of list, search, add, pin, unpin").into()),
    }
}

/// A time as the journal wants it, or as seconds: `2h`, `-2h`, `3d`, `90m`, unix seconds, RFC 3339.
pub fn parse_since(s: &str, now: i64) -> Option<i64> {
    let s = s.trim();
    if let Ok(n) = s.parse::<i64>() {
        return Some(n);
    }
    let rel = s.trim_start_matches('-');
    if let Some(unit) = rel.chars().last().filter(|c| matches!(c, 's' | 'm' | 'h' | 'd' | 'w')) {
        if let Ok(n) = rel[..rel.len() - 1].parse::<i64>() {
            let secs = match unit {
                's' => 1,
                'm' => 60,
                'h' => 3600,
                'd' => 86_400,
                _ => 604_800,
            };
            return Some(now - n * secs);
        }
    }
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp())
}

/// DevPlat takes `-2h`; make a bare `2h` that.
fn since_param(s: &str) -> String {
    let t = s.trim();
    let rel = t
        .chars()
        .last()
        .is_some_and(|c| matches!(c, 's' | 'm' | 'h' | 'd' | 'w'))
        && t[..t.len() - 1].chars().all(|c| c.is_ascii_digit())
        && t.len() > 1;
    if rel {
        format!("-{t}")
    } else {
        t.to_string()
    }
}

fn entry_row(e: &Value) -> Value {
    json!({"id": e["id"], "at": day(e["time"].as_i64().or(e["created"].as_i64()).unwrap_or(0)), "actor": e["actor"],
           "via": e["token_label"], "kind": e["kind"], "repo": e["repository"].as_str().or(e["repo"].as_str()),
           "target": e["target"], "what": short(&e["summary"].to_string().replace("null", ""), 160), "outcome": e["outcome"]})
}

async fn journal(c: &Client, st: &Settings, a: &Value) -> Out {
    let since = need(a, "since", ": for example 6h, 2d, a date or #340")?;
    let max = int(a, "limit").map(|n| n.clamp(1, 50) as usize).unwrap_or(20);
    let repo = if text(a, "repo").is_some() {
        Some(repo_of(a, st)?)
    } else {
        None
    };
    let mut q = vec![
        ("since", since_param(since)),
        ("limit", "100".to_string()),
        ("actor", text(a, "actor").unwrap_or("").to_string()),
        ("kind", text(a, "kind").unwrap_or("").to_string()),
    ];
    if let Some((o, n)) = &repo {
        q.push(("repo", format!("{o}/{n}")));
    }
    match c.get(&["journal", "changes"], &q).await {
        Ok(v) => {
            let entries: Vec<Value> = v["entries"].as_array().cloned().unwrap_or_default();
            let shown: Vec<Value> = entries.iter().take(max).map(entry_row).collect();
            let mut out = json!({"since": v["since"], "total": v["total"], "by_kind": v["by_kind"], "by_actor": v["by_actor"], "entries": shown,
                "last_id": v["last_id"], "next": "next time ask with since #<last_id> to see only what is new"});
            if entries.len() > max {
                out["more"] = json!(format!("{} more entries not shown; narrow with repo, actor or kind", entries.len() - max));
            }
            Ok(out)
        }
        // an older DevPlat: the repository's activity, cut by time here
        Err(e) if e.status == 404 && repo.is_some() => {
            let (o, n) = repo.unwrap();
            let now = chrono::Utc::now().timestamp();
            let t = parse_since(since, now).ok_or("since is a time like 6h or 2d, a unix time or an RFC 3339 time")?;
            let v = c.get(&["repos", &o, &n, "activity"], &[]).await?;
            let rows: Vec<Value> = items(&v).into_iter().filter(|e| e["created"].as_i64().unwrap_or(0) >= t).collect();
            let mut by_kind: BTreeMap<String, u64> = BTreeMap::new();
            for r in &rows {
                *by_kind.entry(r["kind"].as_str().unwrap_or("").to_string()).or_default() += 1;
            }
            let shown: Vec<Value> = rows.iter().take(max).map(|r| json!({"at": day(r["created"].as_i64().unwrap_or(0)), "actor": r["actor"], "kind": r["kind"],
                "what": short(&r["data"].to_string(), 160)})).collect();
            Ok(json!({"repo": format!("{o}/{n}"), "total": rows.len(), "by_kind": by_kind, "entries": shown,
                "note": "this DevPlat has no journal yet: this is the repository's recent activity (50 newest)"}))
        }
        Err(e) if e.status == 404 => Err(Failure::Plain("this DevPlat has no journal yet (it is older than the journal feature); name a repo and ask again to see its recent activity".into())),
        Err(e) => Err(e.into()),
    }
}

async fn search(c: &Client, st: &Settings, a: &Value) -> Out {
    let query = need(a, "query", ": 3 to 200 characters")?;
    if query.chars().count() < 3 || query.chars().count() > 200 {
        return Err("query is 3 to 200 characters".into());
    }
    let kind = text(a, "kind").unwrap_or("code").to_lowercase();
    let max = limit(a, 20);
    let mut out = json!({"query": query});
    if kind == "code" || kind == "all" {
        let repo = match text(a, "repo") {
            Some(_) => {
                let (o, n) = repo_of(a, st)?;
                format!("{o}/{n}")
            }
            None => String::new(),
        };
        let v = c
            .get(&["search", "code"], &[("q", query.to_string()), ("repo", repo)])
            .await?;
        let rows = items(&v);
        let hits = listing(
            rows,
            max,
            |h| {
                let lines: Vec<Value> = h["matches"].as_array().or(h["lines"].as_array()).into_iter().flatten().take(3)
                .map(|m| json!({"line": m["line"].as_i64().or(m["n"].as_i64()), "text": short(m["text"].as_str().or(m["s"].as_str()).unwrap_or(""), 160)})).collect();
                json!({"repo": h["repo"].as_str().map(str::to_string).or_else(|| h["repository"].as_str().map(str::to_string)), "path": h["path"], "matches": lines})
            },
            "narrow with repo or a longer query",
        );
        out["code"] = hits;
    }
    if kind == "issues" || kind == "all" {
        let v = c.get(&["search"], &[("q", query.to_string())]).await?;
        let issues: Vec<Value> = v["issues"].as_array().cloned().unwrap_or_default();
        out["issues"] = listing(
            issues,
            max,
            |i| json!({"repo": i["repo"], "kind": i["kind"], "number": i["number"], "title": short(i["title"].as_str().unwrap_or(""), 140), "state": i["state"]}),
            "narrow the query",
        );
        if kind == "all" {
            let repos: Vec<Value> = v["repos"].as_array().cloned().unwrap_or_default();
            out["repos"] = listing(
                repos,
                10,
                |r| json!({"repo": format!("{}/{}", r["owner"].as_str().unwrap_or(""), r["name"].as_str().unwrap_or("")), "description": short(r["description"].as_str().unwrap_or(""), 100)}),
                "narrow the query",
            );
        }
    }
    if out.get("code").is_none() && out.get("issues").is_none() {
        return Err("kind is code, issues or all".into());
    }
    Ok(out)
}

/// What `misty.devplat.status` says: the settings (without the token), whether the token resolves, and whether
/// DevPlat answers to it.
pub async fn status(dir: &Path) -> Value {
    let st = match load(dir) {
        Ok(s) => s,
        Err(e) => return json!({"configured": false, "error": e}),
    };
    let reference_ok = st.token.starts_with("env:") || st.token.starts_with("file:") || st.token.starts_with("secret:");
    let mut out = json!({"configured": !st.url.is_empty(), "url": st.url, "token_ref": if st.token.is_empty() { Value::Null } else if reference_ok { json!(st.token) } else { json!("(not a reference)") },
        "repo": st.repo, "config_file": settings_path(dir)});
    if st.url.is_empty() {
        out["next"] = json!("set it: misty.devplat.set {url, token_ref or token, repo}");
        return out;
    }
    match run(dir, "devplat_whoami", &json!({})).await {
        Ok(v) => {
            out["reachable"] = json!(true);
            out["whoami"] = v;
        }
        Err(e) => {
            out["reachable"] = json!(false);
            out["problem"] = json!(e);
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A DevPlat that answers from a table and remembers what it was asked.
    /// One request the fake saw: method, path and query, idempotency key, body.
    type Seen = (String, String, Option<String>, String);

    pub(crate) struct Fake {
        seen: Mutex<Vec<Seen>>,
        routes: Mutex<Vec<(String, String, u16, Value)>>,
    }

    impl Fake {
        pub(crate) fn on(&self, method: &str, path: &str, status: u16, body: Value) {
            self.routes
                .lock()
                .unwrap()
                .push((method.into(), path.into(), status, body));
        }
        pub(crate) fn calls(&self) -> Vec<(String, String)> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .map(|(m, p, _, _)| (m.clone(), p.clone()))
                .collect()
        }
        fn body_of(&self, method: &str, prefix: &str) -> Value {
            let seen = self.seen.lock().unwrap();
            let (_, _, _, b) = seen
                .iter()
                .rev()
                .find(|(m, p, _, _)| m == method && p.starts_with(prefix))
                .expect("no such call");
            serde_json::from_str(b).unwrap_or(Value::Null)
        }
        fn key_of(&self, method: &str, prefix: &str) -> Option<String> {
            self.seen
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(m, p, _, _)| m == method && p.starts_with(prefix))
                .and_then(|(_, _, k, _)| k.clone())
        }
    }

    pub(crate) const TOKEN: &str = concat!("dpt", "_0123456789abcdef0123456789abcdef0123456789abcdef");

    /// Points the settings in `dir` at a fake DevPlat, with the token sealed there.
    pub(crate) fn configure(dir: &Path, url: &str) {
        save(
            dir,
            &Settings {
                url: url.to_string(),
                token: "secret:devplat".into(),
                repo: "ada/demo".into(),
            },
        )
        .unwrap();
        put_secret(dir, "devplat", TOKEN).unwrap();
    }

    async fn serve() -> (Arc<Fake>, String, crate::testing::TestDir) {
        let (fake, url) = fake_server().await;
        let dir = crate::testing::TestDir::new("mm-devplat");
        configure(&dir, &url);
        (fake, url, dir)
    }

    pub(crate) async fn fake_server() -> (Arc<Fake>, String) {
        use axum::extract::{Request, State};
        use axum::response::IntoResponse;
        let fake = Arc::new(Fake {
            seen: Mutex::new(vec![]),
            routes: Mutex::new(vec![]),
        });
        async fn handle(State(f): State<Arc<Fake>>, req: Request) -> axum::response::Response {
            let method = req.method().to_string();
            let path = req.uri().path().to_string();
            let full = match req.uri().query() {
                Some(q) => format!("{path}?{q}"),
                None => path.clone(),
            };
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let key = req
                .headers()
                .get("idempotency-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap_or_default();
            f.seen
                .lock()
                .unwrap()
                .push((method.clone(), full, key, String::from_utf8_lossy(&bytes).into_owned()));
            if auth != format!("Bearer {TOKEN}") {
                return (
                    axum::http::StatusCode::UNAUTHORIZED,
                    axum::Json(json!({"error": {"code": "unauthorized", "message": "that token is not valid"}})),
                )
                    .into_response();
            }
            let hit = f
                .routes
                .lock()
                .unwrap()
                .iter()
                .rev()
                .find(|(m, p, _, _)| *m == method && *p == path)
                .cloned();
            match hit {
                Some((_, _, status, body)) => {
                    (axum::http::StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
                }
                None => (
                    axum::http::StatusCode::NOT_FOUND,
                    axum::Json(json!({"error": {"code": "not_found", "message": "that endpoint was not found"}})),
                )
                    .into_response(),
            }
        }
        let app = axum::Router::new().fallback(handle).with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        (fake, url)
    }

    fn issue_json(n: i64, title: &str) -> Value {
        json!({"number": n, "title": title, "state": "open", "author": "ada", "is_pull": 0, "labels": [], "assignees": [], "comments": 1,
               "updated": 1797049322, "created": 1797049322, "body": "hello",
               "timeline": [{"id": 1, "body": "a comment", "author": "ada", "created": 1797049322, "path": ""}]})
    }

    #[tokio::test]
    async fn three_step_job_lists_repos_opens_an_issue_and_reads_it_back() {
        let (fake, url, dir) = serve().await;
        fake.on("GET", "/api/v1/repos", 200, json!([{"owner": "ada", "name": "demo", "description": "Demo", "default_branch": "main", "visibility": "private", "open_issues": 0, "open_pulls": 0}]));
        fake.on(
            "POST",
            "/api/v1/repos/ada/demo/issues",
            200,
            issue_json(1, "Crash on start"),
        );
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/issues/1",
            200,
            issue_json(1, "Crash on start"),
        );
        let r = run(&dir, "devplat_repos", &json!({})).await.unwrap();
        assert_eq!(r["items"][0]["repo"], "ada/demo");
        let o = run(
            &dir,
            "devplat_issue",
            &json!({"action": "open", "title": "Crash on start", "body": "It crashes."}),
        )
        .await
        .unwrap();
        assert_eq!(o["number"], 1);
        assert_eq!(o["url"], format!("{url}/ada/demo/issues/1"));
        assert_eq!(
            o["read_back"]["title"], "Crash on start",
            "the issue is read back from DevPlat after it is opened"
        );
        let g = run(&dir, "devplat_issue", &json!({"action": "get", "number": "#1"}))
            .await
            .unwrap();
        assert_eq!(g["title"], "Crash on start");
        assert_eq!(g["comments"][0]["body"], "a comment");
        assert_eq!(
            fake.body_of("POST", "/api/v1/repos/ada/demo/issues")["title"],
            "Crash on start"
        );
        // a create carries an idempotency key, so a model that retries does not open a second issue
        assert!(fake
            .key_of("POST", "/api/v1/repos/ada/demo/issues")
            .unwrap()
            .starts_with("mm-"));
    }

    #[tokio::test]
    async fn the_token_is_sent_but_never_returned_or_written_into_the_settings() {
        let (fake, _url, dir) = serve().await;
        fake.on("GET", "/api/v1/whoami", 200, json!({"user": "misty-bot", "admin": false, "token": {"label": "misty", "scopes": ["api"]}, "server": {"name": "DevPlat"}}));
        let w = run(&dir, "devplat_whoami", &json!({})).await.unwrap();
        assert_eq!(w["user"], "misty-bot");
        assert!(!w.to_string().contains(TOKEN));
        let on_disk = std::fs::read_to_string(settings_path(&dir)).unwrap();
        assert!(!on_disk.contains(TOKEN) && on_disk.contains("secret:devplat"));
        let sealed = std::fs::read(secrets_path(&dir)).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("dpt_"));
        // an error that echoes the token does not carry it to the model
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/issues/9",
            400,
            json!({"error": {"code": "invalid", "message": format!("bad request from {TOKEN}")}}),
        );
        let e = run(&dir, "devplat_issue", &json!({"action": "get", "number": 9}))
            .await
            .unwrap_err();
        assert!(!e.contains(TOKEN) && !e.contains("dpt_0123"), "{e}");
        let status = status(&dir).await;
        assert!(!status.to_string().contains(TOKEN));
    }

    #[tokio::test]
    async fn a_token_value_in_the_settings_is_refused_and_a_missing_one_says_what_to_do() {
        let dir = crate::testing::TestDir::new("mm-devplat");
        let e = run(&dir, "devplat_repos", &json!({})).await.unwrap_err();
        assert!(e.contains("misty.devplat.set"), "{e}");
        save(
            &dir,
            &Settings {
                url: "http://127.0.0.1:1".into(),
                token: TOKEN.into(),
                repo: String::new(),
            },
        )
        .unwrap();
        let e = run(&dir, "devplat_repos", &json!({})).await.unwrap_err();
        assert!(e.contains("reference") && !e.contains(TOKEN), "{e}");
        save(
            &dir,
            &Settings {
                url: "http://127.0.0.1:1".into(),
                token: "env:MM_TEST_NO_SUCH_VARIABLE".into(),
                repo: String::new(),
            },
        )
        .unwrap();
        let e = run(&dir, "devplat_repos", &json!({})).await.unwrap_err();
        assert!(e.contains("MM_TEST_NO_SUCH_VARIABLE"), "{e}");
        let f = dir.join("token.txt");
        std::fs::write(&f, format!("{TOKEN}\nnot this line\n")).unwrap();
        assert_eq!(resolve_token(&dir, &format!("file:{}", f.display())).unwrap(), TOKEN);
    }

    #[tokio::test]
    async fn errors_say_what_to_do_next() {
        let (fake, _url, dir) = serve().await;
        // nothing is listening: the owner is told to check DevPlat
        let gone = crate::testing::TestDir::new("mm-devplat");
        save(
            &gone,
            &Settings {
                url: "http://127.0.0.1:1".into(),
                token: "secret:devplat".into(),
                repo: String::new(),
            },
        )
        .unwrap();
        put_secret(&gone, "devplat", TOKEN).unwrap();
        let e = run(&gone, "devplat_repos", &json!({})).await.unwrap_err();
        assert!(
            e.contains("cannot reach DevPlat") && e.contains("misty.devplat.status"),
            "{e}"
        );
        // a missing issue points at the list action
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/issues/99",
            404,
            json!({"error": {"code": "not_found", "message": "#99 was not found"}}),
        );
        let e = run(&dir, "devplat_issue", &json!({"action": "get", "number": 99}))
            .await
            .unwrap_err();
        assert!(e.contains("#99 was not found") && e.contains("devplat_repos"), "{e}");
        // a refused token says not to retry
        save(
            &dir,
            &Settings {
                url: load(&dir).unwrap().url,
                token: "secret:other".into(),
                repo: "ada/demo".into(),
            },
        )
        .unwrap();
        put_secret(
            &dir,
            "other",
            concat!("dpt", "_ffffffffffffffffffffffffffffffffffffffffffffffff"),
        )
        .unwrap();
        let e = run(&dir, "devplat_repos", &json!({})).await.unwrap_err();
        assert!(e.contains("new one") && e.contains("do not retry"), "{e}");
        // bad arguments are caught before any call
        save(
            &dir,
            &Settings {
                url: load(&dir).unwrap().url,
                token: "secret:devplat".into(),
                repo: "ada/demo".into(),
            },
        )
        .unwrap();
        let before = fake.calls().len();
        assert!(run(&dir, "devplat_issue", &json!({"action": "open"}))
            .await
            .unwrap_err()
            .contains("title is required"));
        assert!(run(&dir, "devplat_issue", &json!({"action": "get"}))
            .await
            .unwrap_err()
            .contains("number is required"));
        assert!(run(
            &dir,
            "devplat_issue",
            &json!({"action": "get", "number": 1, "repo": "../etc"})
        )
        .await
        .unwrap_err()
        .contains("owner/name"));
        assert!(run(&dir, "devplat_issue", &json!({"action": "explode"}))
            .await
            .unwrap_err()
            .contains("not one of"));
        assert_eq!(fake.calls().len(), before);
    }

    #[tokio::test]
    async fn lists_and_files_are_cut_and_say_so() {
        let (fake, _url, dir) = serve().await;
        let many: Vec<Value> = (1..=45).map(|n| issue_json(n, &format!("Issue {n}"))).collect();
        fake.on("GET", "/api/v1/repos/ada/demo/issues", 200, json!(many));
        let r = run(&dir, "devplat_issue", &json!({"action": "list", "limit": 500}))
            .await
            .unwrap();
        assert_eq!(r["count"], 30);
        assert!(r["more"].as_str().unwrap().contains("15 more"));
        let big = "x".repeat(40_000);
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/blob",
            200,
            json!({"ref": "main", "path": "big.txt", "text": big, "binary": false}),
        );
        let f = run(&dir, "devplat_read", &json!({"path": "big.txt"})).await.unwrap();
        assert_eq!(f["truncated"], true);
        assert!(f["text"].as_str().unwrap().len() <= FILE_CHARS);
        // a line range
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/blob",
            200,
            json!({"ref": "main", "path": "a.txt", "text": "one\ntwo\nthree\nfour\n", "binary": false}),
        );
        let g = run(
            &dir,
            "devplat_read",
            &json!({"path": "a.txt", "start_line": 2, "end_line": "3"}),
        )
        .await
        .unwrap();
        assert_eq!(g["text"], "two\nthree");
        assert_eq!(g["total_lines"], 4);
    }

    #[tokio::test]
    async fn a_pull_request_is_read_reviewed_and_commented_on() {
        let (fake, _url, dir) = serve().await;
        let files = json!([{"path": "src/main.rs", "old_path": "src/main.rs", "status": "added", "binary": false, "additions": 2, "deletions": 0, "truncated": false,
            "hunks": [{"header": "@@ -0,0 +1,2 @@", "lines": [{"t": "+", "o": null, "n": 1, "s": "fn main() {"}, {"t": "+", "o": null, "n": 2, "s": "}"}]}]}]);
        fake.on("GET", "/api/v1/repos/ada/demo/pulls/2", 200, json!({"number": 2, "title": "Add main", "state": "open", "author": "ada", "head_branch": "feat", "base_branch": "main",
            "body": "Adds main.", "merged_at": null, "draft": 0, "files": files, "reviews": [], "commits": [{"subject": "add main"}],
            "merge": {"may_merge": true, "blockers": [], "conflicts": [], "checks": []}, "timeline": []}));
        let d = run(&dir, "devplat_read", &json!({"pr": 2})).await.unwrap();
        assert!(d["diff"].as_str().unwrap().contains("=== src/main.rs [added, +2 -0]"));
        assert!(d["diff"].as_str().unwrap().contains("+fn main() {"));
        let p = run(&dir, "devplat_pr", &json!({"action": "get", "number": 2}))
            .await
            .unwrap();
        assert_eq!(p["merge"]["may_merge"], true);
        assert_eq!(p["files"][0]["path"], "src/main.rs");
        // review: DevPlat's verdict words changed once, so both are tried
        fake.on(
            "POST",
            "/api/v1/repos/ada/demo/pulls/2/reviews",
            400,
            json!({"error": {"code": "invalid", "message": "a review approves, requests changes or comments"}}),
        );
        assert!(run(
            &dir,
            "devplat_pr",
            &json!({"action": "review", "number": 2, "verdict": "changes"})
        )
        .await
        .unwrap_err()
        .contains("body that says"));
        let _ = run(
            &dir,
            "devplat_pr",
            &json!({"action": "review", "number": 2, "verdict": "approve", "body": "ok"}),
        )
        .await;
        let sent = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, p, _, _)| m == "POST" && p.ends_with("/reviews"))
            .map(|(_, _, _, b)| b.clone())
            .collect::<Vec<_>>();
        assert!(
            sent[0].contains("\"approved\"") && sent[1].contains("\"approve\""),
            "{sent:?}"
        );
        fake.on(
            "POST",
            "/api/v1/repos/ada/demo/issues/2/comments",
            200,
            json!({"id": 7}),
        );
        let c = run(
            &dir,
            "devplat_pr",
            &json!({"action": "comment", "number": 2, "body": "Looks right."}),
        )
        .await
        .unwrap();
        assert_eq!(c["comment_id"], 7);
        // merge is not an action
        assert!(run(&dir, "devplat_pr", &json!({"action": "merge", "number": 2}))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn pipeline_status_and_log_tail() {
        let (fake, _url, dir) = serve().await;
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/runs",
            200,
            json!([{"number": 5, "status": "failed", "ref": "main", "sha": "0123456789abcdef", "created": 1797049322}]),
        );
        fake.on("GET", "/api/v1/repos/ada/demo/runs/5", 200, json!({"number": 5, "status": "failed", "ref": "main", "jobs": [{"id": 11, "name": "test", "status": "failed"}]}));
        let log = format!("{}\nerror[E0432]: unresolved import `foo`\n", "line\n".repeat(5000));
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/runs/5/jobs/11/log",
            200,
            json!({"text": log, "next": 99, "status": "failed"}),
        );
        let s = run(&dir, "devplat_pipeline", &json!({"action": "status"}))
            .await
            .unwrap();
        assert_eq!(s["items"][0]["status"], "failed");
        let r = run(&dir, "devplat_pipeline", &json!({"action": "status", "run": 5}))
            .await
            .unwrap();
        assert_eq!(r["jobs"][0]["job"], 11);
        let l = run(
            &dir,
            "devplat_pipeline",
            &json!({"action": "logs", "run": 5, "job": 11, "tail_chars": 300}),
        )
        .await
        .unwrap();
        let t = l["text"].as_str().unwrap();
        assert!(t.chars().count() <= 300 && t.contains("unresolved import"), "{t}");
        assert_eq!(l["cut_at_start"], true);
    }

    #[tokio::test]
    async fn releases_notes_journal_and_search() {
        let (fake, _url, dir) = serve().await;
        fake.on("GET", "/api/v1/repos/ada/demo/releases", 200, json!([{"tag": "v0.1.0", "title": "First", "notes": "n", "draft": 0, "prerelease": 0, "created": 1797049322}]));
        fake.on(
            "GET",
            "/api/v1/repos/ada/demo/compare",
            200,
            json!({"commits": [{"subject": "fix: crash"}, {"subject": "add: main"}], "files": [{"path": "a"}]}),
        );
        fake.on("GET", "/api/v1/repos/ada/demo", 200, json!({"default_branch": "main"}));
        let d = run(&dir, "devplat_release", &json!({"action": "draft_notes"}))
            .await
            .unwrap();
        assert_eq!(d["since"], "v0.1.0");
        assert_eq!(d["commits"][0], "add: main");
        let q = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|(_, p, _, _)| p.contains("/compare"))
            .map(|(_, p, _, _)| p.clone())
            .unwrap();
        assert!(q.contains("base=v0.1.0") && q.contains("head=main"), "{q}");
        fake.on("POST", "/api/v1/repos/ada/demo/releases", 200, json!({"tag": "v0.2.0"}));
        let c = run(
            &dir,
            "devplat_release",
            &json!({"action": "create", "tag": "v0.2.0", "notes": "## Fixed\n- crash"}),
        )
        .await
        .unwrap();
        assert_eq!(c["created"], true);
        assert_eq!(
            fake.body_of("POST", "/api/v1/repos/ada/demo/releases")["notes"],
            "## Fixed\n- crash"
        );
        assert!(
            run(&dir, "devplat_release", &json!({"action": "create", "tag": "v0.3.0"}))
                .await
                .unwrap_err()
                .contains("notes is required")
        );
        // journal
        fake.on("GET", "/api/v1/journal/changes", 200, json!({"since": 1, "total": 2, "by_kind": {"issue.create": 2}, "by_actor": {"ada": 2}, "last_id": 12,
            "entries": [{"id": 12, "time": 1797049322, "actor": "ada", "token_label": "misty", "kind": "issue.create", "repository": "ada/demo", "target": "issue#1", "summary": {"title": "x"}, "outcome": "ok"}]}));
        let j = run(&dir, "devplat_journal", &json!({"since": "6h"})).await.unwrap();
        assert_eq!(j["last_id"], 12);
        assert_eq!(j["entries"][0]["kind"], "issue.create");
        let asked = fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|(_, p, _, _)| p.contains("/journal/changes"))
            .map(|(_, p, _, _)| p.clone())
            .unwrap();
        assert!(asked.contains("since=-6h"), "{asked}");
        // notes on a DevPlat that has none
        let e = run(&dir, "devplat_notes", &json!({"action": "list"}))
            .await
            .unwrap_err();
        assert!(e.contains("no notes yet"), "{e}");
        fake.on("POST", "/api/v1/repos/ada/demo/notes", 200, json!({"id": 3}));
        let n = run(
            &dir,
            "devplat_notes",
            &json!({"action": "add", "text": "Deploys go through CI.", "tags": ["ops"]}),
        )
        .await
        .unwrap();
        assert_eq!(n["id"], 3);
        fake.on("GET", "/api/v1/repos/ada/demo/notes", 200, json!({"items": [{"id": 3, "title": "", "body": "Deploys go through CI.", "pinned": true, "tags": ["ops"], "author": "ada", "updated": 1797049322}], "next_cursor": null}));
        let l = run(&dir, "devplat_notes", &json!({"action": "search", "query": "deploy"}))
            .await
            .unwrap();
        assert_eq!(l["items"][0]["pinned"], true);
        // search
        fake.on(
            "GET",
            "/api/v1/search/code",
            200,
            json!([{"repo": "ada/demo", "path": "src/main.rs", "matches": [{"line": 3, "text": "fn main() {"}]}]),
        );
        let s = run(&dir, "devplat_search", &json!({"query": "fn main"})).await.unwrap();
        assert_eq!(s["code"]["items"][0]["path"], "src/main.rs");
        assert!(run(&dir, "devplat_search", &json!({"query": "ab"})).await.is_err());
    }

    #[test]
    fn writes_are_told_from_reads_by_action() {
        let w = |t: &str, a: Value| is_write(t, &a);
        for read in ["list", "get"] {
            assert!(!w("devplat_issue", json!({"action": read})) && !w("devplat_pr", json!({"action": read})));
        }
        for write in ["open", "comment", "close", "reopen", "review", "anything else"] {
            assert!(w("devplat_issue", json!({"action": write})), "{write}");
        }
        assert!(w("devplat_issue", json!({})), "no action is not a read");
        assert!(
            !w("devplat_release", json!({"action": "draft_notes"}))
                && w("devplat_release", json!({"action": "create"}))
        );
        assert!(!w("devplat_pipeline", json!({"action": "logs"})));
        assert!(
            !w("devplat_notes", json!({"action": "search"}))
                && w("devplat_notes", json!({"action": "pin"}))
                && w("devplat_notes", json!({"action": "add"}))
        );
        for always_read in [
            "devplat_whoami",
            "devplat_repos",
            "devplat_read",
            "devplat_journal",
            "devplat_search",
        ] {
            assert!(!w(always_read, json!({"action": "open"})));
        }
        let s = for_call(
            specs().into_iter().find(|s| s.name == "devplat_issue").unwrap(),
            &json!({"action": "open"}),
        );
        assert_eq!(s.class, Class::Write);
        let s = for_call(
            specs().into_iter().find(|s| s.name == "devplat_issue").unwrap(),
            &json!({"action": "list"}),
        );
        assert_eq!(s.class, Class::Read);
    }

    #[test]
    fn every_tool_is_defined_once_with_a_short_description() {
        let all = specs();
        let names: Vec<&str> = all.iter().map(|s| s.name).collect();
        assert_eq!(names, TOOL_NAMES);
        for s in &all {
            assert!(s.description.len() < 420, "{} is {} bytes", s.name, s.description.len());
            assert_eq!(s.parameters["type"], "object");
        }
        // all ten definitions together stay small enough for a small model to read
        let total: usize = all.iter().map(|s| s.openai().to_string().len()).sum();
        assert!(total < 9500, "{total} bytes of definitions");
    }

    #[test]
    fn requests_about_devplat_are_offered_only_the_tools_they_need() {
        let f = |t: &str| focus(&t.to_lowercase());
        let issue = f("On DevPlat, list the repos, open an issue about the crash and read it back");
        assert!(issue.contains(&"devplat_issue") && issue.contains(&"devplat_repos") && issue.contains(&"skill_load"));
        assert!(!issue.contains(&"devplat_release") && !issue.contains(&"devplat_journal"));
        assert!(f("review the pull request 4 in ada/demo on devplat").contains(&"devplat_pr"));
        assert!(f("why is the pipeline failing on devplat").contains(&"devplat_pipeline"));
        assert!(f("what changed on devplat since yesterday").contains(&"devplat_journal"));
        assert!(f("cut a release of ada/demo").contains(&"devplat_release"));
        // an ordinary request gets none of them
        assert!(f("what time is it").is_empty());
        assert!(f("open the file notes.txt and read it").is_empty());
        assert!(f("summarize this issue of the newspaper").is_empty());
    }

    #[test]
    fn a_title_that_swallowed_the_body_is_split_again() {
        assert_eq!(
            unmerge(
                "Crash on start', body': 'The app crashes when the config file is empty.'",
                ""
            ),
            (
                "Crash on start".to_string(),
                "The app crashes when the config file is empty.".to_string()
            )
        );
        assert_eq!(
            unmerge("Crash\", \"body\": \"It crashes\"", ""),
            ("Crash".to_string(), "It crashes".to_string())
        );
        // a body that was given, or a title that only mentions the word, is left alone
        assert_eq!(
            unmerge("Fix body parsing", ""),
            ("Fix body parsing".to_string(), String::new())
        );
        assert_eq!(
            unmerge("Title, body: x", "real"),
            ("Title, body: x".to_string(), "real".to_string())
        );
    }

    #[test]
    fn times_and_tokens() {
        assert_eq!(parse_since("2h", 10_000), Some(10_000 - 7200));
        assert_eq!(parse_since("-90m", 10_000), Some(10_000 - 5400));
        assert_eq!(parse_since("1797049322", 0), Some(1797049322));
        assert_eq!(parse_since("2026-12-11T09:30:00Z", 0), Some(1_796_981_400));
        assert_eq!(parse_since("yesterday", 0), None);
        assert_eq!(since_param("6h"), "-6h");
        assert_eq!(since_param("#340"), "#340");
        assert_eq!(since_param("-2d"), "-2d");
        assert_eq!(
            scrub_tokens(&format!("a {TOKEN} b dpt_short c")),
            "a [token] b dpt_short c"
        );
    }

    #[test]
    fn repository_names_are_checked_and_pasted_addresses_accepted() {
        let st = Settings {
            url: String::new(),
            token: String::new(),
            repo: "ada/demo".into(),
        };
        assert_eq!(repo_of(&json!({}), &st).unwrap(), ("ada".into(), "demo".into()));
        assert_eq!(
            repo_of(&json!({"repo": "bob/app.git"}), &st).unwrap(),
            ("bob".into(), "app".into())
        );
        assert_eq!(
            repo_of(&json!({"repo": "http://127.0.0.1:7900/bob/app/"}), &st).unwrap(),
            ("bob".into(), "app".into())
        );
        assert!(repo_of(&json!({"repo": "bob"}), &st).is_err());
        assert!(repo_of(&json!({"repo": "bob/../x"}), &st).is_err());
        assert!(repo_of(&json!({}), &Settings::default()).is_err());
    }

    #[test]
    fn a_request_that_names_devplat_is_a_tool_request() {
        assert!(mentions("show me all issues on devplat"));
        assert!(!mentions("what is the capital of france"));
        let f = crate::misty::router::Features::of("on devplat: show me all issues");
        assert!(f.tool_hint > 0.0);
    }

    #[test]
    fn the_all_filter_sends_no_state_because_devplat_has_no_all() {
        assert_eq!(list_state(&json!({})), "open");
        assert_eq!(list_state(&json!({"state": "Closed"})), "closed");
        assert_eq!(list_state(&json!({"state": "all"})), "");
        assert_eq!(list_state(&json!({"state": "any"})), "");
    }
}
