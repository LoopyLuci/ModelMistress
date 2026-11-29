//! What a shell command will actually do, worked out before the owner is asked to approve it.
//!
//! Every `shell_run` waits for approval, so without this `git push --force` reads exactly like `git status`, and
//! approving quickly on the fifth question of a run is approving whatever it was. Nothing here blocks anything: the
//! approval request (and its event) carries a `risk` so a person or a client can show it, and a client may refuse
//! `danger` outright.
//!
//!   danger   `git reset --hard`, `git clean -f`, `rm -r`, a force push or `git push --all`, SQL `DROP`/`TRUNCATE`/
//!            `DELETE` without `WHERE`, `dropdb`, `docker compose down -v`, `docker volume rm`/`prune`
//!   push     any other `git push`
//!
//! The commands and the two levels come from octopus-router's `server/risk.js` (see `docs/octopus-router-mapping.md`);
//! it also asked git which branch is the remote's default and listed the commits a push would publish, which needs a
//! process per question and is left out here. The match is on the words of the command with its quotes honoured, so
//! `echo 'rm -r x'` and `git commit -m 'drop table of contents'` are not labelled, while `bash -c 'rm -r x'` (and `sh`,
//! `cmd /c`, `powershell -Command`) is, and SQL is only looked for in a command that runs a SQL client such as `psql`.
//! What it cannot see (a script file, a variable, `eval`) is not labelled: the label informs the person, the approval
//! is still theirs.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Risk {
    /// `danger` or `push`.
    pub level: &'static str,
    /// One line for the approval prompt.
    pub label: String,
    /// The other things the command does, when it does several.
    pub details: Vec<String>,
}

/// Splits a command into the words of each simple command (on `&&`, `||`, `;`, `|`, `&` and newlines), quotes
/// honoured and removed.
fn simple_commands(cmd: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![];
    let mut words: Vec<String> = vec![];
    let mut cur = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let end_word = |cur: &mut String, in_word: &mut bool, words: &mut Vec<String>| {
        if *in_word {
            words.push(std::mem::take(cur));
            *in_word = false;
        }
    };
    for c in cmd.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, ';' | '|' | '&' | '\n') => {
                end_word(&mut cur, &mut in_word, &mut words);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            (None, c) if c.is_whitespace() => end_word(&mut cur, &mut in_word, &mut words),
            (None, c) => {
                cur.push(c);
                in_word = true;
            }
        }
    }
    end_word(&mut cur, &mut in_word, &mut words);
    if !words.is_empty() {
        out.push(words);
    }
    out
}

fn is_flag(w: &str) -> bool {
    w.starts_with('-') && w.len() > 1
}

/// A short-flag cluster such as `-rf` or `-xdf` has the letter in it (not `--long`).
fn short_has(w: &str, letters: &str) -> bool {
    w.starts_with('-') && !w.starts_with("--") && w[1..].chars().any(|c| letters.contains(c))
}

/// The words after `git`, its own options (`-C dir`, `-c k=v`, `--no-pager`) skipped: the subcommand and its arguments.
fn git_args(words: &[String]) -> Option<&[String]> {
    let at = words
        .iter()
        .position(|w| w == "git" || w.ends_with("/git") || w.ends_with("\\git") || w == "git.exe")?;
    let mut i = at + 1;
    while i < words.len() && is_flag(&words[i]) {
        i += if words[i] == "-C" || words[i] == "-c" { 2 } else { 1 };
    }
    words.get(i..)
}

fn lower(words: &[String]) -> Vec<String> {
    words.iter().map(|w| w.to_lowercase()).collect()
}

/// The first danger of one simple command, as a sentence.
fn danger_of(words: &[String]) -> Option<&'static str> {
    if let Some(g) = git_args(words) {
        match g.first().map(String::as_str) {
            Some("reset") if g.iter().any(|w| w == "--hard") => {
                return Some("git reset --hard: discards uncommitted work")
            }
            Some("clean") if g.iter().any(|w| short_has(w, "f") || w == "--force") => {
                return Some("git clean -f: deletes untracked files")
            }
            _ => {}
        }
    }
    let name = program(words)?;
    let first = words
        .iter()
        .find(|w| *w != "sudo" && *w != "command" && !w.contains('='))?;
    let rest: Vec<&String> = words.iter().skip_while(|w| *w != first).skip(1).collect();
    let l = lower(words);
    let has = |w: &str| l.iter().any(|x| x == w);
    match name.as_str() {
        "rm" if rest.iter().any(|w| short_has(w, "rR") || *w == "--recursive") => {
            Some("rm -r: deletes a directory tree")
        }
        "dropdb" => Some("dropdb: deletes a database"),
        "docker" | "docker-compose" => {
            let down_v = has("down") && (l.iter().any(|x| x == "-v" || x == "--volumes"));
            if down_v {
                Some("compose down -v: deletes the volumes (data)")
            } else if has("volume") && (has("rm") || has("prune") || has("remove")) {
                Some("docker volume rm: deletes data")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The program of a simple command: the first word that is not `sudo`, `command` or a `VAR=value`, without its folder
/// or `.exe`, in lower case.
fn program(words: &[String]) -> Option<String> {
    let first = words
        .iter()
        .find(|w| *w != "sudo" && *w != "command" && !w.contains('='))?;
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first).to_lowercase();
    Some(name.strip_suffix(".exe").map(str::to_string).unwrap_or(name))
}

/// What a shell is asked to run (`bash -c "..."`, `cmd /c ...`, `powershell -Command ...`), so the command inside is
/// looked at too.
fn shell_payload(words: &[String]) -> Option<String> {
    if !matches!(
        program(words)?.as_str(),
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "cmd" | "powershell" | "pwsh"
    ) {
        return None;
    }
    let at = words.iter().position(|w| {
        matches!(
            w.to_lowercase().as_str(),
            "-c" | "-lc" | "-ic" | "/c" | "/k" | "-command"
        )
    })?;
    let rest = words.get(at + 1..)?.join(" ");
    (!rest.is_empty()).then_some(rest)
}

/// Every simple command of a command line, and of the command lines a shell is asked to run inside it (to a depth of 3).
fn all_commands(command: &str) -> Vec<Vec<String>> {
    let mut out = vec![];
    let mut work = vec![(command.to_string(), 0u8)];
    while let Some((cmd, depth)) = work.pop() {
        for words in simple_commands(&cmd) {
            if depth < 3 {
                if let Some(inner) = shell_payload(&words) {
                    work.push((inner, depth + 1));
                }
            }
            out.push(words);
        }
    }
    out
}

/// Programs that run SQL given on the command line.
const SQL_CLIENTS: &[&str] = &[
    "psql",
    "mysql",
    "mariadb",
    "sqlite3",
    "sqlcmd",
    "usql",
    "duckdb",
    "clickhouse-client",
    "cockroach",
    "mycli",
    "pgcli",
];

/// SQL that destroys data, in a command that runs a SQL client (`psql -c "DROP TABLE x"`, `echo "DROP TABLE x" |
/// psql`; `mysql < file` is not seen). Without a client in the command the words are only text: a commit message that
/// says "drop table" is not one.
fn sql_danger(cmd: &str, commands: &[Vec<String>]) -> Option<&'static str> {
    let has_client = commands.iter().any(|words| {
        words.iter().any(|w| {
            let base = w.rsplit(['/', '\\']).next().unwrap_or(w).to_lowercase();
            SQL_CLIENTS.contains(&base.strip_suffix(".exe").unwrap_or(&base))
        })
    });
    if !has_client {
        return None;
    }
    let s = cmd.to_lowercase();
    let words: Vec<&str> = s
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    for (i, w) in words.iter().enumerate() {
        match *w {
            "drop" if matches!(words.get(i + 1), Some(&"table" | &"database" | &"schema" | &"index")) => {
                return Some("SQL DROP: removes a table or database")
            }
            "truncate" if words.get(i + 1).is_some() => return Some("SQL TRUNCATE: empties a table"),
            "delete" if words.get(i + 1) == Some(&"from") => {
                // up to the end of the statement: is there a WHERE?
                let at = s.find("delete").unwrap_or(0);
                let stmt = s[at..].split(';').next().unwrap_or("");
                if !stmt.split(|c: char| !c.is_alphanumeric()).any(|x| x == "where") {
                    return Some("SQL DELETE without WHERE: empties a table");
                }
            }
            _ => {}
        }
    }
    None
}

/// What a `git push` in this command does, if there is one: (force, all).
fn push_of(words: &[String]) -> Option<(bool, bool)> {
    let g = git_args(words)?;
    if g.first().map(String::as_str) != Some("push") {
        return None;
    }
    let args = &g[1..];
    let force = args.iter().any(|a| {
        a == "--force"
            || a.starts_with("--force-with-lease")
            || short_has(a, "f")
            || (!is_flag(a) && a.starts_with('+'))
    });
    let all = args.iter().any(|a| a == "--all" || a == "--mirror");
    Some((force, all))
}

/// The risk of a shell command, or None for an ordinary one.
pub fn classify(command: &str) -> Option<Risk> {
    let mut dangers: Vec<String> = vec![];
    let mut push: Option<(bool, bool)> = None;
    let commands = all_commands(command);
    for words in &commands {
        if let Some(d) = danger_of(words) {
            dangers.push(d.to_string());
        }
        if push.is_none() {
            push = push_of(words);
        }
    }
    if let Some(d) = sql_danger(command, &commands) {
        dangers.push(d.to_string());
    }
    match push {
        Some((force, all)) if force || all => {
            let label = if all {
                "git push --all/--mirror: pushes every branch".to_string()
            } else {
                "force push: rewrites the remote's history".to_string()
            };
            Some(Risk {
                level: "danger",
                label,
                details: dangers,
            })
        }
        Some(_) if dangers.is_empty() => Some(Risk {
            level: "push",
            label: "git push: publishes commits to a remote".into(),
            details: vec![],
        }),
        _ if !dangers.is_empty() => {
            let label = dangers.remove(0);
            Some(Risk {
                level: "danger",
                label,
                details: dangers,
            })
        }
        // no push and nothing dangerous
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(c: &str) -> Option<&'static str> {
        classify(c).map(|r| r.level)
    }

    #[test]
    fn ordinary_commands_have_no_risk() {
        for c in [
            "git status",
            "git log --oneline -n 5",
            "ls -la",
            "cargo test --lib",
            "rm notes.txt",
            "rm -f build.log",
            "git reset --soft HEAD~1",
            "git clean -n",
            "git commit -m 'fix: drop table of contents'",
            "echo hello && cat a.txt | grep x",
            "docker compose up -d",
            "docker volume ls",
            "select * from t where id = 1",
            "",
        ] {
            assert_eq!(classify(c), None, "{c}");
        }
    }

    #[test]
    fn destructive_commands_are_danger_with_a_sentence() {
        for (c, part) in [
            ("git reset --hard HEAD~3", "reset --hard"),
            ("git -C repo reset --hard", "reset --hard"),
            ("git clean -fd", "clean -f"),
            ("git clean -xdf", "clean -f"),
            ("git clean --force", "clean -f"),
            ("rm -rf build", "rm -r"),
            ("sudo rm -r /tmp/x", "rm -r"),
            ("rm -R dir", "rm -r"),
            ("rm --recursive dir", "rm -r"),
            ("psql -c \"DROP TABLE users\"", "DROP"),
            ("mysql -e 'truncate table logs'", "TRUNCATE"),
            ("sqlite3 db 'DELETE FROM users;'", "DELETE without WHERE"),
            ("dropdb prod", "dropdb"),
            ("docker compose down -v", "down -v"),
            ("docker-compose down --volumes", "down -v"),
            ("docker volume prune", "volume rm"),
        ] {
            let r = classify(c).unwrap_or_else(|| panic!("{c} has no risk"));
            assert_eq!(r.level, "danger", "{c}");
            assert!(r.label.contains(part), "{c}: {}", r.label);
        }
    }

    #[test]
    fn a_delete_with_a_where_is_not_flagged() {
        assert_eq!(classify("psql -c \"DELETE FROM users WHERE id = 3\""), None);
        // the WHERE belongs to the next statement, not this one
        assert_eq!(
            level("psql -c \"DELETE FROM users; SELECT 1 WHERE true\""),
            Some("danger")
        );
    }

    #[test]
    fn pushes_are_labelled_and_force_is_danger() {
        assert_eq!(level("git push"), Some("push"));
        assert_eq!(level("git push origin feat/x"), Some("push"));
        assert_eq!(level("git -C ../repo push -u origin HEAD"), Some("push"));
        for c in [
            "git push --force",
            "git push -f origin main",
            "git push --force-with-lease origin main",
            "git push origin +main",
            "git push -uf origin x",
            "git push --all",
            "git push --mirror backup",
        ] {
            assert_eq!(level(c), Some("danger"), "{c}");
        }
        let r = classify("git push --all").unwrap();
        assert!(r.label.contains("every branch"));
    }

    #[test]
    fn several_commands_report_the_worst_and_list_the_rest() {
        let r = classify("cd build && rm -rf out; git push --force origin x").unwrap();
        assert_eq!(r.level, "danger");
        assert!(r.label.contains("force push"));
        assert_eq!(r.details, vec!["rm -r: deletes a directory tree".to_string()]);
        let r = classify("git reset --hard && git clean -fd").unwrap();
        assert!(r.label.contains("reset --hard") && r.details.len() == 1);
        // a push alongside harmless commands is only a push
        assert_eq!(level("cargo test && git push"), Some("push"));
    }

    #[test]
    fn quotes_group_words_and_a_pipe_splits_commands() {
        let c = simple_commands("echo 'a && b' | grep \"x y\" ; ls");
        assert_eq!(c, vec![vec!["echo", "a && b"], vec!["grep", "x y"], vec!["ls"]]);
        // `-C` takes the next word as its directory, not as the subcommand
        assert_eq!(level("git -C reset push"), Some("push"));
    }

    #[test]
    fn a_shell_wrapper_is_looked_into_and_text_that_only_mentions_a_command_is_not() {
        for c in [
            "bash -c 'rm -rf build'",
            "sh -c \"git reset --hard\"",
            "cmd /c rm -r x",
            "powershell -Command rm -r x",
            "sudo bash -lc 'git push --force'",
            "bash -c \"sh -c 'rm -r x'\"",
        ] {
            assert_eq!(level(c), Some("danger"), "{c}");
        }
        for c in [
            "echo 'rm -r x'",
            "echo \"git reset --hard\"",
            "git commit -m 'drop table of contents'",
            "grep -r 'DROP TABLE' src",
            "bash -c 'ls -la'",
        ] {
            assert_eq!(classify(c), None, "{c}");
        }
        // SQL is only SQL when a client runs it
        assert_eq!(level("echo 'drop table users' | psql app"), Some("danger"));
        assert_eq!(level("docker exec db psql -c 'truncate logs'"), Some("danger"));
        assert_eq!(level("C:\\tools\\sqlite3.exe db \"drop table t\""), Some("danger"));
    }
}
