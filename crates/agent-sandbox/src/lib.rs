//! Confinement and launch for agent tasks (design 4.5). There is no unconfined fallback.

pub mod appcontainer;
pub mod limits;
pub mod linux;
pub mod probe;
pub mod qemu;
pub mod relay;
pub mod wsl;

use std::path::{Path, PathBuf};

use mm_agent_core::traits::{SandboxError, SandboxSpec};

pub use appcontainer::AppContainerSandbox;
pub use linux::LinuxSandbox;
pub use qemu::QemuSandbox;
pub use wsl::WslSandbox;

pub(crate) fn unavailable(why: impl std::fmt::Display) -> SandboxError {
    SandboxError::Unavailable(why.to_string())
}

/// The three folders of a spec, resolved.
pub(crate) struct Folders {
    pub workspace: PathBuf,
    pub scratch: PathBuf,
    pub output: PathBuf,
}

/// Refuses a spec that would hand a sandbox more than its own folders, or that sets no limit.
pub(crate) fn check_spec(spec: &SandboxSpec) -> Result<Folders, SandboxError> {
    if spec.argv.is_empty() {
        return Err(SandboxError::Failed("no program given".into()));
    }
    let bad_env = |(k, v): (&String, &String)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0');
    if spec.argv.iter().any(|a| a.contains('\0')) || spec.env.iter().any(bad_env) {
        return Err(SandboxError::Failed(
            "an argument or variable cannot be passed on".into(),
        ));
    }
    limits::check(&spec.limits)?;
    Ok(Folders {
        workspace: folder(&spec.workspace)?,
        scratch: folder(&spec.scratch)?,
        output: folder(&spec.output)?,
    })
}

/// `path` resolved, without the Windows `\\?\` prefix.
fn resolve(path: &Path) -> std::io::Result<PathBuf> {
    let real = path.canonicalize()?;
    Ok(match real.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => real,
    })
}

/// A folder that may be given to a sandbox: not a whole drive, not one holding the home or temporary folder or a system
/// folder, not inside a system or credential folder.
fn folder(path: &Path) -> Result<PathBuf, SandboxError> {
    let refuse = |why: &str| unavailable(format!("{} {why}", path.display()));
    if !path.is_absolute() {
        return Err(refuse("is not an absolute path"));
    }
    let real = resolve(path).map_err(|e| refuse(&format!("cannot be resolved: {e}")))?;
    if !real.is_dir() {
        return Err(refuse("is not a folder"));
    }
    if real.parent().is_none() {
        return Err(refuse("is a whole drive"));
    }
    let var = |name: &str| std::env::var_os(name).and_then(|v| resolve(Path::new(&v)).ok());
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let system: Vec<PathBuf> = if cfg!(windows) {
        ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"]
            .iter()
            .filter_map(|n| var(n))
            .collect()
    } else {
        [
            "/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/proc", "/sys", "/dev", "/run", "/var/run", "/boot",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    };
    let temp = resolve(&std::env::temp_dir()).ok();
    if system
        .iter()
        .chain(&home)
        .chain(&temp)
        .any(|kept| kept.starts_with(&real))
    {
        return Err(refuse("holds the home, temporary or a system folder"));
    }
    if system.iter().any(|kept| real.starts_with(kept)) {
        return Err(refuse("is inside a system folder"));
    }
    let secret = [".ssh", ".aws", ".azure", ".gnupg", ".kube", ".docker"];
    if home.is_some_and(|h| secret.iter().any(|s| real.starts_with(h.join(s)))) {
        return Err(refuse("is a credential folder"));
    }
    Ok(real)
}
