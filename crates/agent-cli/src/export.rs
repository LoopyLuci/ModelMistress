//! mm-agent export: writes a plugin or skill-pack layout into a folder. It never publishes; sharing it is the
//! owner's step.

use std::path::Path;

use mm_agent_core::project::export::{files, ExportOptions, Format};

pub fn parse_format(name: &str) -> Option<Format> {
    match name {
        "plugin" => Some(Format::Plugin),
        "skills" => Some(Format::Skills),
        _ => None,
    }
}

/// Writes the files below `out`. Without `force`, a file that already exists stops the export before anything is
/// written. Returns the relative paths written.
pub fn write(out: &Path, opts: &ExportOptions, force: bool) -> anyhow::Result<Vec<String>> {
    let all = files(opts);
    if !force {
        if let Some((rel, _)) = all.iter().find(|(rel, _)| out.join(rel).exists()) {
            anyhow::bail!("`{rel}` already exists in the target; use --force to overwrite");
        }
    }
    for (rel, text) in &all {
        let path = out.join(rel);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, text)?;
    }
    Ok(all.into_iter().map(|(rel, _)| rel).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_layout_and_refuses_to_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let opts = ExportOptions::new(Format::Plugin);
        let written = write(tmp.path(), &opts, false).unwrap();
        assert!(written.iter().any(|p| p == ".claude-plugin/plugin.json"));
        assert!(tmp.path().join("skills/build/SKILL.md").is_file());
        assert!(write(tmp.path(), &opts, false).is_err());
        assert!(write(tmp.path(), &opts, true).is_ok());
        assert_eq!(parse_format("skills"), Some(Format::Skills));
        assert_eq!(parse_format("zip"), None);
    }
}
