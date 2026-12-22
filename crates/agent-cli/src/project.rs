//! mm-agent project: set a project up, update it, take it back, check it.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use mm_agent_core::project::{self, Host, Level, Options, Part, Report};

/// What `apply` was asked for, as the command line gives it.
pub struct Apply {
    pub path: PathBuf,
    pub level: String,
    pub hosts: Vec<String>,
    pub on: Vec<String>,
    pub off: Vec<String>,
    pub dry_run: bool,
    pub yes: bool,
}

pub fn options(a: &Apply) -> anyhow::Result<Options> {
    let level = Level::parse(&a.level).ok_or_else(|| anyhow::anyhow!("level must be docs, agents or full"))?;
    let mut o = Options::new(&a.path, level);
    for h in &a.hosts {
        o.hosts
            .push(Host::parse(h).ok_or_else(|| anyhow::anyhow!("host must be claude, agents or gemini"))?);
    }
    for name in &a.on {
        o.settings.set(name, true)?;
    }
    for name in &a.off {
        o.settings.set(name, false)?;
    }
    Ok(o)
}

/// The plan as lines a person reads.
pub fn describe(r: &Report) -> String {
    let mut out = format!("Project: {}\n", r.root);
    for s in &r.steps {
        let verb = format!("{:?}", s.action);
        let detail = if s.detail.is_empty() {
            String::new()
        } else {
            format!(" ({})", s.detail)
        };
        out.push_str(&format!("  {verb:<12} {}{detail}\n", s.path));
    }
    if let Some(h) = &r.health {
        out.push_str("Health:\n");
        for c in &h.checks {
            out.push_str(&format!(
                "  {} {} {}\n",
                if c.ok { "ok  " } else { "FAIL" },
                c.name,
                c.detail
            ));
        }
        out.push_str("Left for you:\n");
        for l in &h.left_for_you {
            out.push_str(&format!("  - {l}\n"));
        }
    }
    out
}

/// Plans, asks once (unless `--yes` or a dry run), then applies. Returns the exit code.
pub fn apply(a: &Apply, ask: &mut dyn FnMut() -> bool, json: bool) -> anyhow::Result<i32> {
    let mut o = options(a)?;
    let plan = {
        o.dry_run = true;
        project::install(&o)?
    };
    if a.dry_run {
        print_report(&plan, json);
        return Ok(0);
    }
    if !json {
        print!("{}", describe(&plan));
    }
    if !a.yes && !ask() {
        eprintln!("Nothing was changed.");
        return Ok(2);
    }
    o.dry_run = false;
    let done = project::install(&o)?;
    print_report(&done, json);
    Ok(i32::from(done.health.as_ref().is_some_and(|h| !h.ok())))
}

fn print_report(r: &Report, json: bool) {
    if json {
        println!("{}", serde_json::to_string_pretty(r).unwrap_or_default());
    } else {
        print!("{}", describe(r));
    }
}

/// One confirmation from standard input: only `y` or `yes` is a yes.
pub fn confirm_from_stdin() -> bool {
    eprint!("Apply these changes? [y/N] ");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).is_ok() && matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
}

pub fn update(path: &Path, part: &str, dry_run: bool, json: bool) -> anyhow::Result<i32> {
    let part = Part::parse(part).ok_or_else(|| anyhow::anyhow!("part must be docs, runtime or all"))?;
    print_report(&project::update(path, part, dry_run, None)?, json);
    Ok(0)
}

pub fn uninstall(path: &Path, dry_run: bool, json: bool) -> anyhow::Result<i32> {
    print_report(&project::uninstall(path, dry_run, None)?, json);
    Ok(0)
}

pub fn check(path: &Path, json: bool) -> anyhow::Result<i32> {
    let Some(h) = project::check(path) else {
        anyhow::bail!("nothing is installed here");
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&h)?);
    } else {
        for c in &h.checks {
            println!("{} {} {}", if c.ok { "ok  " } else { "FAIL" }, c.name, c.detail);
        }
        for l in &h.left_for_you {
            println!("- {l}");
        }
    }
    Ok(i32::from(!h.ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &Path) -> Apply {
        Apply {
            path: dir.to_path_buf(),
            level: "docs".into(),
            hosts: vec![],
            on: vec![],
            off: vec![],
            dry_run: false,
            yes: false,
        }
    }

    #[test]
    fn nothing_is_written_without_a_yes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut a = args(tmp.path());
        assert_eq!(apply(&a, &mut || false, true).unwrap(), 2);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
        let mut asked = 0;
        assert_eq!(
            apply(
                &a,
                &mut || {
                    asked += 1;
                    true
                },
                true
            )
            .unwrap(),
            0
        );
        assert_eq!(asked, 1);
        assert!(tmp.path().join(".mm-agent/manifest.json").is_file());
        // `--yes` never asks.
        a.yes = true;
        assert_eq!(apply(&a, &mut || panic!("asked"), true).unwrap(), 0);
    }

    #[test]
    fn flags_turn_settings_on_and_off() {
        let tmp = tempfile::tempdir().unwrap();
        let mut a = args(tmp.path());
        a.level = "full".into();
        a.on = vec!["codecalc".into()];
        a.off = vec!["metrics".into(), "agents".into()];
        let o = options(&a).unwrap();
        assert!(o.settings.codecalc && !o.settings.metrics && !o.settings.agents && o.settings.route_gate);
        a.on = vec!["bogus".into()];
        assert!(options(&a).is_err());
        a.on = vec![];
        a.level = "huge".into();
        assert!(options(&a).is_err());
    }

    #[test]
    fn update_check_and_uninstall_run_from_the_command_layer() {
        let tmp = tempfile::tempdir().unwrap();
        let mut a = args(tmp.path());
        a.yes = true;
        a.level = "agents".into();
        apply(&a, &mut || true, true).unwrap();
        assert_eq!(update(tmp.path(), "all", false, true).unwrap(), 0);
        assert!(update(tmp.path(), "everything", false, true).is_err());
        assert_eq!(check(tmp.path(), true).unwrap(), 0);
        uninstall(tmp.path(), false, true).unwrap();
        assert!(check(tmp.path(), true).is_err());
    }
}
