//! The engine programs ModelMistress runs (llama-server, its siblings llama-bench, llama-quantize, llama-tts and sd-cli,
//! and rigel-server) and where they are looked for. Also the clean-up of other builds' built-in copies and the exporter
//! that writes the built-in programs into a sidecar folder.
//!
//! A program is looked for in this order (`Engine::llama_server_found`, `Engine::rigel_server_found`, `Engine::tool_found`):
//!
//! 1. the setting that names it (`llama_server`, `rigel_server`): when the setting is set, that is the answer, found or not;
//! 2. the environment variable (MM_LLAMA_SERVER, MM_RIGEL_SERVER, MM_SD_CLI), when it names a file;
//! 3. the **sidecar** folders beside the hub (the folder of the running program): `engines/llama.cpp/`, then the folder
//!    itself (rigel-server: `engines/rigel/`, then the folder itself). The installer ships the programs there, and
//!    `model-mistress engines install-sidecars` writes them there;
//! 4. the **built-in** copy, embedded in this binary (features `bundled-engine` and `rigel-engine`), written to
//!    `<home>/engines/bundled/<hash>/` (or `rigel-bundled/`) when the hub starts;
//! 5. the **home** folder: `<home>/engines/llama.cpp/` (`engines/rigel/`);
//! 6. the **path**: the PATH.
//!
//! Prism's programs (`prism_server`, `prism_gpu_server`) have no sidecar and no built-in copy: setting, environment, home.
//!
//! The sidecar folder is the point of the design: a copy that a build puts next to its own program cannot be taken away
//! by another build that shares the home folder, which is how `llama-server was not found` came about.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::engine::exe;

/// Where a program was found, in lookup order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Setting,
    Env,
    Sidecar,
    BuiltIn,
    Home,
    Path,
}

impl Source {
    /// The word `status` shows: `setting`, `env`, `sidecar`, `built-in`, `home` or `path`.
    pub fn name(self) -> &'static str {
        match self {
            Source::Setting => "setting",
            Source::Env => "env",
            Source::Sidecar => "sidecar",
            Source::BuiltIn => "built-in",
            Source::Home => "home",
            Source::Path => "path",
        }
    }
}

/// A program that was found, and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub source: Source,
}

/// The places one program is looked for, in the order of the module's list. Built by `Engine`.
pub struct Places<'a> {
    /// The path the owner set. When there is one it is the answer: found, or not found (nothing else is tried).
    pub setting: Option<PathBuf>,
    /// The file the environment variable names.
    pub env: Option<PathBuf>,
    /// The folders beside the hub, in order.
    pub sidecar: Vec<PathBuf>,
    /// The copy built into this binary, when it is on disk. Called only when nothing before it has the program, because
    /// the copy may be written again on the way (see `engine::bundled::install`).
    pub built_in: &'a dyn Fn() -> Option<PathBuf>,
    /// The folders in the hub's home, in order.
    pub home: Vec<PathBuf>,
    /// The PATH, searched last. None skips it.
    pub path: Option<OsString>,
}

/// Finds the program `name` (without `.exe`) in `places`, in the order above.
pub fn locate(name: &str, places: &Places<'_>) -> Option<Found> {
    if let Some(p) = &places.setting {
        return p.is_file().then(|| Found {
            path: p.clone(),
            source: Source::Setting,
        });
    }
    if let Some(p) = places.env.as_ref().filter(|p| p.is_file()) {
        return Some(Found {
            path: p.clone(),
            source: Source::Env,
        });
    }
    let file = exe(name);
    if let Some(path) = in_first_folder(&places.sidecar, &file) {
        return Some(Found {
            path,
            source: Source::Sidecar,
        });
    }
    if let Some(path) = (places.built_in)().filter(|p| p.is_file()) {
        return Some(Found {
            path,
            source: Source::BuiltIn,
        });
    }
    if let Some(path) = in_first_folder(&places.home, &file) {
        return Some(Found {
            path,
            source: Source::Home,
        });
    }
    let path_var = places.path.as_ref()?;
    std::env::split_paths(path_var)
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .map(|path| Found {
            path,
            source: Source::Path,
        })
}

/// The first of `folders` that holds the file `file`.
pub fn in_first_folder(folders: &[PathBuf], file: &str) -> Option<PathBuf> {
    folders.iter().map(|d| d.join(file)).find(|p| p.is_file())
}

/// The folder of the running hub program: `model-mistress` itself, or the desktop app's program when the hub runs
/// inside it. None when the program's own path cannot be read.
pub fn hub_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The sidecar folders a llama.cpp program is looked for in: `<dir>/engines/llama.cpp/`, then `<dir>/`.
pub fn llama_sidecar_dirs(dir: Option<&Path>) -> Vec<PathBuf> {
    match dir {
        Some(d) => vec![d.join("engines").join("llama.cpp"), d.to_path_buf()],
        None => vec![],
    }
}

/// The sidecar folders rigel-server is looked for in: `<dir>/engines/rigel/`, then `<dir>/`.
pub fn rigel_sidecar_dirs(dir: Option<&Path>) -> Vec<PathBuf> {
    match dir {
        Some(d) => vec![d.join("engines").join("rigel"), d.to_path_buf()],
        None => vec![],
    }
}

/// How long another build's built-in copy may go unused before it is removed. "Used" is the modification time of its
/// program: a start of that build sets it (`mark_used`), and nothing else does.
pub const PRUNE_AFTER: Duration = Duration::from_secs(14 * 24 * 60 * 60);

/// Removes the folders under `root`, other than `keep`, that are stale: every file in them was last modified `after` or
/// more before `now`, and none of them is in use (`in_use`). Any other folder is kept: one with a subfolder, with no
/// file, with a file that cannot be read, or whose files cannot be checked. Returns the folders removed.
pub fn prune_stale(
    root: &Path,
    keep: &str,
    now: SystemTime,
    after: Duration,
    in_use: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return vec![];
    };
    let mut removed = vec![];
    for entry in entries.flatten() {
        let dir = entry.path();
        if entry.file_name() == keep || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if is_stale(&dir, now, after, in_use) && fs::remove_dir_all(&dir).is_ok() {
            removed.push(dir);
        }
    }
    removed
}

fn is_stale(dir: &Path, now: SystemTime, after: Duration, in_use: &dyn Fn(&Path) -> bool) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut newest: Option<SystemTime> = None;
    for entry in entries {
        let Ok(entry) = entry else {
            return false;
        };
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            return false;
        };
        let Ok(modified) = meta.modified() else {
            return false;
        };
        if !meta.is_file() || in_use(&path) {
            return false;
        }
        newest = Some(newest.map_or(modified, |n| n.max(modified)));
    }
    newest.is_some_and(|m| now.duration_since(m).is_ok_and(|age| age >= after))
}

/// Whether a program file is in use. A running program cannot be opened for writing (Windows refuses it with a sharing
/// violation, Linux with "text file busy"). A file that cannot be opened for any other reason counts as in use as well,
/// so that a folder is kept when it cannot be checked.
pub fn is_in_use(path: &Path) -> bool {
    OpenOptions::new().write(true).open(path).is_err()
}

/// Records that a program was used now, by setting its modification time (`prune_stale` reads it). A program that is
/// running cannot be written, so its time is then left as it is.
pub fn mark_used(path: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

/// One built-in program to export: its folder under `engines/`, its name without `.exe`, and its bytes.
pub struct Program {
    pub folder: &'static str,
    pub name: &'static str,
    pub bytes: &'static [u8],
}

/// What `export_sidecars` did with one program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub path: PathBuf,
    /// `written` (the copy was missing or different) or `unchanged` (the same bytes were there already).
    pub status: &'static str,
    pub bytes: u64,
    /// The blake3 hash of the program, in hex.
    pub blake3: String,
}

/// Writes each program to `<dir>/engines/<folder>/<name>[.exe]` unless the copy there already has the same bytes, and checks
/// the copy afterwards (size and blake3 hash). Running it again with the same programs changes nothing. Fails with the
/// file's name when a copy cannot be written, for example because a running program holds it.
pub fn export_sidecars(dir: &Path, programs: &[Program]) -> Result<Vec<Exported>, String> {
    programs.iter().map(|p| export_one(dir, p)).collect()
}

fn export_one(dir: &Path, p: &Program) -> Result<Exported, String> {
    let path = dir.join("engines").join(p.folder).join(exe(p.name));
    let bytes = p.bytes.len() as u64;
    let want = blake3::hash(p.bytes).to_hex().to_string();
    let status = if same_copy(&path, bytes, &want) {
        "unchanged"
    } else {
        write_copy(&path, p.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        "written"
    };
    if !same_copy(&path, bytes, &want) {
        return Err(format!(
            "{}: the copy does not match the built-in program after it was written (is it running? stop it and run again)",
            path.display()
        ));
    }
    Ok(Exported {
        path,
        status,
        bytes,
        blake3: want,
    })
}

/// Whether `path` is a file of `len` bytes whose hash is `want`.
fn same_copy(path: &Path, len: u64, want: &str) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() || meta.len() != len {
        return false;
    }
    hash_file(path).is_ok_and(|h| h == want)
}

fn hash_file(path: &Path) -> io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(File::open(path)?)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Writes `bytes` to a temporary file beside `path` and renames it over `path`.
fn write_copy(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().unwrap_or(Path::new(".")))?;
    let tmp = path.with_extension("part");
    let written = fs::write(&tmp, bytes).and_then(|_| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        }
        fs::rename(&tmp, path)
    });
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDir;

    fn file_at(path: &Path, bytes: &[u8]) -> PathBuf {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        path.to_path_buf()
    }

    fn age(path: &Path, when: SystemTime) {
        OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    #[test]
    fn the_places_are_tried_in_order_and_a_setting_is_the_answer() {
        let d = TestDir::new("mm-order");
        let name = exe("llama-server");
        let setting = file_at(&d.join("custom").join(&name), b"s");
        let env = file_at(&d.join("env").join(&name), b"e");
        let side = file_at(&d.join("hub").join("engines").join("llama.cpp").join(&name), b"side");
        let root = file_at(&d.join("hub").join(&name), b"root");
        let built = file_at(&d.join("built").join(&name), b"b");
        let home = file_at(&d.join("home").join("engines").join("llama.cpp").join(&name), b"h");
        let on_path = file_at(&d.join("path").join(&name), b"p");
        let sidecar = llama_sidecar_dirs(Some(&d.join("hub")));
        let home_dirs = vec![d.join("home").join("engines").join("llama.cpp")];
        let path_var = std::env::join_paths([d.join("path")]).unwrap();
        let built_in = || Some(built.clone());
        let nothing = || None::<PathBuf>;
        let at = |setting: Option<PathBuf>,
                  env: Option<PathBuf>,
                  sidecar: &[PathBuf],
                  built_in: &dyn Fn() -> Option<PathBuf>,
                  path: bool| {
            locate(
                "llama-server",
                &Places {
                    setting,
                    env,
                    sidecar: sidecar.to_vec(),
                    built_in,
                    home: home_dirs.clone(),
                    path: path.then(|| path_var.clone()),
                },
            )
        };
        let found = |p: &PathBuf, s: Source| {
            Some(Found {
                path: p.clone(),
                source: s,
            })
        };

        assert_eq!(
            at(Some(setting.clone()), Some(env.clone()), &sidecar, &built_in, true),
            found(&setting, Source::Setting)
        );
        // a setting that names a missing file is the answer: nothing after it is tried
        assert_eq!(
            at(Some(d.join("missing")), Some(env.clone()), &sidecar, &built_in, true),
            None
        );
        assert_eq!(
            at(None, Some(env.clone()), &sidecar, &built_in, true),
            found(&env, Source::Env)
        );
        // the env value that names no file is skipped
        assert_eq!(
            at(None, Some(d.join("missing")), &sidecar, &built_in, true),
            found(&side, Source::Sidecar)
        );
        // the engines folder beside the hub wins over the folder itself, and the folder itself over the built-in copy
        assert_eq!(at(None, None, &sidecar, &built_in, true), found(&side, Source::Sidecar));
        fs::remove_file(&side).unwrap();
        assert_eq!(at(None, None, &sidecar, &built_in, true), found(&root, Source::Sidecar));
        fs::remove_file(&root).unwrap();
        assert_eq!(
            at(None, None, &sidecar, &built_in, true),
            found(&built, Source::BuiltIn)
        );
        // the built-in copy is not asked for once the sidecar answers
        let asked = std::cell::Cell::new(0);
        let counting = || {
            asked.set(asked.get() + 1);
            Some(built.clone())
        };
        assert_eq!(at(None, None, &[], &counting, true), found(&built, Source::BuiltIn));
        assert_eq!(asked.get(), 1);
        // the home folder before PATH
        assert_eq!(at(None, None, &sidecar, &nothing, true), found(&home, Source::Home));
        fs::remove_file(&home).unwrap();
        assert_eq!(at(None, None, &sidecar, &nothing, true), found(&on_path, Source::Path));
        // PATH is not searched when the caller says so
        assert_eq!(at(None, None, &sidecar, &nothing, false), None);
    }

    #[test]
    fn the_sidecar_folders_are_the_engines_folder_then_the_folder_itself() {
        let hub = Path::new("hub-folder");
        assert_eq!(
            llama_sidecar_dirs(Some(hub)),
            [hub.join("engines").join("llama.cpp"), hub.to_path_buf()]
        );
        assert_eq!(
            rigel_sidecar_dirs(Some(hub)),
            [hub.join("engines").join("rigel"), hub.to_path_buf()]
        );
        assert!(llama_sidecar_dirs(None).is_empty() && rigel_sidecar_dirs(None).is_empty());
    }

    #[test]
    fn the_names_the_status_shows() {
        let names: Vec<&str> = [
            Source::Setting,
            Source::Env,
            Source::Sidecar,
            Source::BuiltIn,
            Source::Home,
            Source::Path,
        ]
        .iter()
        .map(|s| s.name())
        .collect();
        assert_eq!(names, ["setting", "env", "sidecar", "built-in", "home", "path"]);
    }

    #[test]
    fn stale_folders_are_removed_only_when_nothing_in_them_runs_and_nothing_is_new() {
        let d = TestDir::new("mm-prune");
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 3600);
        let old = now - 30 * day;
        let prog = |folder: &str| d.join(folder).join(exe("llama-server"));
        for (folder, when) in [("stale", old), ("fresh", now - day), ("running", old), ("keep", old)] {
            age(&file_at(&prog(folder), b"x"), when);
        }
        // a folder with no file, and one with a folder in it, are kept whatever their age
        fs::create_dir_all(d.join("empty")).unwrap();
        age(&file_at(&d.join("nested").join("file"), b"x"), old);
        fs::create_dir_all(d.join("nested").join("sub")).unwrap();
        // a file of the root (not a folder) is never removed
        let loose = file_at(&d.join("loose.txt"), b"x");
        age(&loose, old);

        let in_use = |p: &Path| p.components().any(|c| c.as_os_str() == "running");
        let removed = prune_stale(&d, "keep", now, PRUNE_AFTER, &in_use);

        assert_eq!(removed, [d.join("stale")]);
        assert!(!d.join("stale").exists());
        for kept in ["fresh", "running", "keep", "empty", "nested"] {
            assert!(d.join(kept).exists(), "{kept} is kept");
        }
        assert!(loose.is_file());
        // a missing root is nothing to prune
        assert!(prune_stale(&d.join("no-such-root"), "keep", now, PRUNE_AFTER, &in_use).is_empty());
    }

    #[test]
    fn a_folder_is_removed_at_fourteen_days_and_not_a_moment_before() {
        let d = TestDir::new("mm-prune-edge");
        let now = SystemTime::now();
        let at_limit = d.join("at-limit").join(exe("llama-server"));
        let just_under = d.join("just-under").join(exe("llama-server"));
        age(&file_at(&at_limit, b"x"), now - PRUNE_AFTER);
        age(
            &file_at(&just_under, b"x"),
            now - PRUNE_AFTER + Duration::from_secs(3600),
        );
        let removed = prune_stale(&d, "keep", now, PRUNE_AFTER, &|_: &Path| false);
        assert_eq!(removed, [d.join("at-limit")]);
        assert!(d.join("just-under").is_dir());
    }

    #[test]
    fn a_file_in_a_folder_that_is_in_use_keeps_the_folder() {
        let d = TestDir::new("mm-prune-use");
        let now = SystemTime::now();
        let old = now - 30 * Duration::from_secs(24 * 3600);
        let server = file_at(&d.join("other").join(exe("llama-server")), b"x");
        let tool = file_at(&d.join("other").join(exe("llama-bench")), b"x");
        age(&server, old);
        age(&tool, old);
        // one file of the folder is in use: the whole folder is kept
        let in_use = |p: &Path| p.file_name().is_some_and(|n| n == exe("llama-bench").as_str());
        assert!(prune_stale(&d, "keep", now, PRUNE_AFTER, &in_use).is_empty());
        assert!(d.join("other").is_dir());
    }

    #[test]
    fn a_copy_that_is_marked_used_is_fresh_for_the_prune() {
        let d = TestDir::new("mm-mark");
        let p = file_at(&d.join("llama-server"), b"x");
        let long_ago = SystemTime::now() - 60 * Duration::from_secs(24 * 3600);
        age(&p, long_ago);
        mark_used(&p);
        let modified = fs::metadata(&p).unwrap().modified().unwrap();
        assert!(modified > long_ago);
        assert!(SystemTime::now().duration_since(modified).unwrap() < Duration::from_secs(60));
    }

    #[test]
    fn a_missing_program_counts_as_in_use() {
        let d = TestDir::new("mm-probe");
        assert!(is_in_use(&d.join("no-such-program")));
        let p = file_at(&d.join("program"), b"x");
        assert!(!is_in_use(&p), "a program nothing runs is free to replace");
    }

    /// A program that a process holds open without sharing it is what a running program looks like to the probe.
    #[cfg(windows)]
    #[test]
    fn a_file_held_open_without_sharing_reads_as_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = TestDir::new("mm-probe-held");
        let p = file_at(&d.join("program"), b"x");
        let held = OpenOptions::new().read(true).share_mode(0).open(&p).unwrap();
        assert!(is_in_use(&p));
        drop(held);
        assert!(!is_in_use(&p));
    }

    fn programs() -> Vec<Program> {
        vec![
            Program {
                folder: "llama.cpp",
                name: "llama-server",
                bytes: b"server-bytes",
            },
            Program {
                folder: "llama.cpp",
                name: "sd-cli",
                bytes: b"sd-bytes-are-longer",
            },
            Program {
                folder: "rigel",
                name: "rigel-server",
                bytes: b"rigel",
            },
        ]
    }

    #[test]
    fn the_exporter_lays_the_programs_out_and_is_idempotent() {
        let d = TestDir::new("mm-export");
        let server = d.join("engines").join("llama.cpp").join(exe("llama-server"));
        let first = export_sidecars(&d, &programs()).unwrap();
        assert_eq!(first.iter().map(|e| e.status).collect::<Vec<_>>(), ["written"; 3]);
        assert_eq!(fs::read(&server).unwrap(), b"server-bytes");
        assert_eq!(first[2].path, d.join("engines").join("rigel").join(exe("rigel-server")));
        assert_eq!(first[0].blake3, blake3::hash(b"server-bytes").to_hex().to_string());
        assert_eq!(first[0].bytes, 12);
        // the same programs again: nothing is written
        let again = export_sidecars(&d, &programs()).unwrap();
        assert_eq!(again.iter().map(|e| e.status).collect::<Vec<_>>(), ["unchanged"; 3]);
        // a copy of the same size with other bytes is written again
        fs::write(&server, b"server-bytXs").unwrap();
        let repaired = export_sidecars(&d, &programs()).unwrap();
        assert_eq!(repaired[0].status, "written");
        assert_eq!(fs::read(&server).unwrap(), b"server-bytes");
        // a copy of another size is replaced too, and the temporary file is gone
        fs::write(&server, b"old").unwrap();
        assert_eq!(export_sidecars(&d, &programs()).unwrap()[0].status, "written");
        assert!(!server.with_extension("part").exists());
        assert_eq!(fs::read(&server).unwrap(), b"server-bytes");
    }

    #[test]
    fn the_exporter_writes_nothing_outside_the_engines_folders() {
        let d = TestDir::new("mm-export-only");
        export_sidecars(&d, &programs()).unwrap();
        let mut names: Vec<String> = fs::read_dir(&*d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["engines"]);
    }
}
