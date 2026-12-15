//! The copy of the repository an attempt works in, and the proof of what it changed. The host reads files here but
//! never runs git (or anything else) inside the copy.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use mm_agent_core::runlog::sha256_hex;

/// Relative path (with `/`) to what the file was: its size and hash, or the target of a link.
pub type Snapshot = BTreeMap<String, (u64, String)>;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct CopyStats {
    pub files: usize,
    /// Links are not copied: a link in the copy could point at the host.
    pub links_skipped: usize,
}

fn excluded(rel: &str, exclude: &[String]) -> bool {
    // Git hooks never come along: nothing in the copy may run on the host.
    rel == ".git/hooks" || exclude.iter().any(|e| rel.split('/').any(|part| part == e))
}

/// Copies `src` into the existing folder `dst`: plain files and folders only.
pub fn copy_tree(src: &Path, dst: &Path, exclude: &[String]) -> io::Result<CopyStats> {
    let mut stats = CopyStats::default();
    copy_into(src, dst, "", exclude, &mut stats)?;
    Ok(stats)
}

fn copy_into(src: &Path, dst: &Path, rel: &str, exclude: &[String], stats: &mut CopyStats) -> io::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if excluded(&rel, exclude) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            stats.links_skipped += 1;
        } else if kind.is_dir() {
            let to = dst.join(&name);
            fs::create_dir(&to)?;
            copy_into(&entry.path(), &to, &rel, exclude, stats)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), dst.join(&name))?;
            stats.files += 1;
        }
    }
    Ok(())
}

/// What is in the folder now, git's own folder left out.
pub fn snapshot(root: &Path) -> io::Result<Snapshot> {
    let mut out = Snapshot::new();
    walk(root, "", &mut out)?;
    Ok(out)
}

fn walk(dir: &Path, rel: &str, out: &mut Snapshot) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if rel.is_empty() && name == ".git" {
            continue;
        }
        let rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let target = fs::read_link(entry.path())?;
            out.insert(rel, (0, format!("link:{}", target.display())));
        } else if kind.is_dir() {
            walk(&entry.path(), &rel, out)?;
            // An empty folder is a change too.
            out.entry(format!("{rel}/")).or_insert((0, "dir".into()));
        } else {
            let bytes = fs::read(entry.path())?;
            out.insert(rel, (bytes.len() as u64, sha256_hex(&bytes)));
        }
    }
    Ok(())
}

/// Paths added, removed or different, sorted. A folder shows as `name/`.
pub fn changed(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    let mut paths: Vec<String> = after
        .iter()
        .filter(|(path, now)| before.get(*path) != Some(*now))
        .map(|(path, _)| path.clone())
        .chain(before.keys().filter(|p| !after.contains_key(*p)).cloned())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Whether `path` is one of the scope entries or inside one. `.` allows the whole workspace; an entry that is
/// absolute or climbs out allows nothing.
pub fn in_scope(path: &str, scope: &[String]) -> bool {
    let path = path.trim_end_matches('/');
    scope.iter().any(|entry| {
        let e = entry.trim().trim_start_matches("./");
        let e = e.trim_end_matches("/**").trim_end_matches("/*").trim_end_matches('/');
        if e.starts_with('/') || e.contains('\\') || e.split('/').any(|p| p == "..") {
            return false;
        }
        e == "." || e == "**" || path == e || path.starts_with(&format!("{e}/"))
    })
}

/// The changed paths no scope entry covers.
pub fn out_of_scope(changed: &[String], scope: &[String]) -> Vec<String> {
    changed.iter().filter(|p| !in_scope(p, scope)).cloned().collect()
}

/// Marks every file under `root` read-only (not git's folder). A guard, not the proof: the proof is the snapshot.
pub fn make_readonly(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            make_readonly(&entry.path())?;
        } else if kind.is_file() {
            let mut perms = fs::metadata(entry.path())?.permissions();
            perms.set_readonly(true);
            fs::set_permissions(entry.path(), perms)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        fs::create_dir_all(p.join("src/deep")).unwrap();
        fs::create_dir_all(p.join(".git/hooks")).unwrap();
        fs::write(p.join("src/a.rs"), "a").unwrap();
        fs::write(p.join("src/deep/b.rs"), "b").unwrap();
        fs::write(p.join("README.md"), "r").unwrap();
        fs::write(p.join(".git/HEAD"), "ref").unwrap();
        fs::write(p.join(".git/hooks/pre-commit"), "evil").unwrap();
        dir
    }

    #[test]
    fn the_copy_has_no_hooks_and_the_snapshot_ignores_git() {
        let src = tree();
        let dst = tempfile::tempdir().unwrap();
        let stats = copy_tree(src.path(), dst.path(), &[]).unwrap();
        assert_eq!(stats.files, 4);
        assert!(dst.path().join(".git/HEAD").is_file());
        assert!(!dst.path().join(".git/hooks").exists());
        let snap = snapshot(dst.path()).unwrap();
        assert!(snap.keys().all(|p| !p.starts_with(".git")));
        assert_eq!(snap["src/a.rs"].0, 1);
        let again = copy_tree(src.path(), tempfile::tempdir().unwrap().path(), &["deep".into()]).unwrap();
        assert_eq!(again.files, 3);
    }

    #[test]
    fn changes_are_adds_edits_deletes_and_empty_folders() {
        let ws = tree();
        let before = snapshot(ws.path()).unwrap();
        fs::write(ws.path().join("src/a.rs"), "changed").unwrap();
        fs::write(ws.path().join("new.txt"), "n").unwrap();
        fs::remove_file(ws.path().join("README.md")).unwrap();
        fs::create_dir(ws.path().join("empty")).unwrap();
        fs::write(ws.path().join(".git/HEAD"), "moved").unwrap();
        let after = snapshot(ws.path()).unwrap();
        assert_eq!(changed(&before, &after), ["README.md", "empty/", "new.txt", "src/a.rs"]);
        assert!(changed(&before, &before).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_copied_and_a_new_link_is_a_change() {
        let src = tree();
        std::os::unix::fs::symlink("/etc/passwd", src.path().join("evil")).unwrap();
        let dst = tempfile::tempdir().unwrap();
        assert_eq!(copy_tree(src.path(), dst.path(), &[]).unwrap().links_skipped, 1);
        let before = snapshot(dst.path()).unwrap();
        std::os::unix::fs::symlink("/etc", dst.path().join("etc")).unwrap();
        assert_eq!(changed(&before, &snapshot(dst.path()).unwrap()), ["etc"]);
    }

    #[test]
    fn scope_covers_the_entry_and_what_is_under_it_and_nothing_else() {
        let scope = |e: &[&str]| e.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let s = scope(&["src", "docs/", "./notes/**", "one.txt"]);
        for ok in [
            "src",
            "src/a.rs",
            "src/deep/b.rs",
            "docs/x.md",
            "notes/n",
            "one.txt",
            "src/",
        ] {
            assert!(in_scope(ok, &s), "{ok}");
        }
        for bad in [
            "srcs/a.rs",
            "other/src/a.rs",
            "one.txt.bak",
            ".github/workflows/ci.yml",
            "../src/a",
        ] {
            assert!(!in_scope(bad, &s), "{bad}");
        }
        assert!(!in_scope("src/a.rs", &scope(&[])));
        assert!(!in_scope("a", &scope(&["/abs", "../up", "a/../../b"])));
        assert!(in_scope("anything/at/all", &scope(&["."])));
        assert_eq!(out_of_scope(&["src/a.rs".into(), "ci.yml".into()], &s), ["ci.yml"]);
    }

    #[test]
    fn readonly_marks_files() {
        let ws = tree();
        make_readonly(ws.path()).unwrap();
        assert!(fs::metadata(ws.path().join("src/a.rs"))
            .unwrap()
            .permissions()
            .readonly());
        // So the temporary folder can be removed on Windows.
        let mut perms = fs::metadata(ws.path().join("src/a.rs")).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
    }
}
