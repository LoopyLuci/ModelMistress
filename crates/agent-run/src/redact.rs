//! Takes keys and tokens out of what a lane printed, and the control characters a hostile one could use against a
//! terminal, before anything is stored or shown.

use std::sync::LazyLock;

use regex::Regex;

static SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"mmr_[0-9a-f]{16,}",
        r"sk-[A-Za-z0-9_-]{16,}",
        r"(?i)bearer\s+[A-Za-z0-9._~+/=-]{12,}",
        r"(?i)\b(token|secret|password|api[_-]?key)\b\s*[=:]\s*\S+",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("fixed pattern"))
    .collect()
});

#[derive(Debug, Clone, Default)]
pub struct Redactor {
    /// Values to remove wherever they appear (the run token).
    exact: Vec<String>,
}

impl Redactor {
    pub fn new(exact: impl IntoIterator<Item = String>) -> Self {
        Self {
            exact: exact.into_iter().filter(|s| s.len() >= 8).collect(),
        }
    }

    pub fn redact(&self, text: &str) -> String {
        let mut out: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        for secret in &self.exact {
            out = out.replace(secret, "[redacted]");
        }
        for pattern in SECRETS.iter() {
            out = pattern.replace_all(&out, "[redacted]").into_owned();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_the_run_token_and_escape_codes_do_not_survive() {
        let r = Redactor::new(["plainsecretvalue".to_string(), "x".to_string()]);
        let text = "\u{1b}[31mred\u{1b}[0m key sk\x2dabcdefghijklmnop1234 and plainsecretvalue \
                    Authorization: Bearer abcdefghijklmnop mmr_0123456789abcdef0123 password=hunter2 ok x";
        let out = r.redact(text);
        for gone in [
            "\u{1b}",
            "sk-abc",
            "plainsecretvalue",
            "abcdefghijklmnop",
            "mmr_0123",
            "hunter2",
        ] {
            assert!(!out.contains(gone), "{gone} in {out}");
        }
        // A one-character "secret" would eat everything.
        assert!(out.ends_with("ok x"));
        assert!(out.contains("red") && out.contains('\u{5b}'));
    }
}
