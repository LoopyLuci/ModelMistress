//! Running git on the host against the publisher's own repositories, never against the agent's folder.
//! Hooks, fsmonitor and `ext::` transports are switched off on every call and prompts are off.

use crate::PublishError;
use std::path::Path;
use std::process::{Command, Stdio};

/// A git runner that points `core.hooksPath` at an empty folder.
pub struct Git<'a> {
    pub dir: &'a Path,
    pub no_hooks: &'a Path,
    /// Strings to blank out of every message (for example a token inside a remote address).
    pub secrets: &'a [String],
}

impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new("git");
        c.arg("-c")
            .arg(format!("core.hooksPath={}", self.no_hooks.display()))
            .args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "protocol.ext.allow=never",
                "-c",
                "transfer.fsckObjects=true",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
                "-c",
                "credential.interactive=never",
            ])
            .args(args)
            .current_dir(self.dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null());
        c
    }

    /// Standard output as bytes.
    pub fn raw(&self, args: &[&str]) -> Result<Vec<u8>, PublishError> {
        let out = self
            .command(args)
            .output()
            .map_err(|e| PublishError::Git(format!("git did not start: {e}")))?;
        if !out.status.success() {
            let what = args.iter().find(|a| !a.starts_with('-')).copied().unwrap_or("git");
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(PublishError::Git(format!(
                "git {what} failed: {}",
                self.scrub(err.trim())
            )));
        }
        Ok(out.stdout)
    }

    pub fn run(&self, args: &[&str]) -> Result<String, PublishError> {
        Ok(String::from_utf8_lossy(&self.raw(args)?).trim().to_string())
    }

    /// Success or not, without an error message.
    pub fn ok(&self, args: &[&str]) -> bool {
        self.command(args).output().map(|o| o.status.success()).unwrap_or(false)
    }

    pub fn scrub(&self, text: &str) -> String {
        scrub_secrets(&scrub_url_credentials(text), self.secrets)
    }
}

pub fn scrub_secrets(text: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|s| !s.is_empty())
        .fold(text.to_string(), |t, s| t.replace(s.as_str(), "***"))
}

/// `https://user:pass@host` becomes `https://***@host`.
pub fn scrub_url_credentials(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        let end = rest.find(|c: char| c == '/' || c.is_whitespace()).unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            out.push_str("***");
            rest = &rest[at..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_in_addresses_are_blanked() {
        assert_eq!(
            scrub_url_credentials("fatal: https://bob:pw@host/x.git failed"),
            "fatal: https://***@host/x.git failed"
        );
        assert_eq!(scrub_url_credentials("no url here, a@b"), "no url here, a@b");
        assert_eq!(scrub_secrets("a tok b", &["tok".into(), "".into()]), "a *** b");
    }
}
