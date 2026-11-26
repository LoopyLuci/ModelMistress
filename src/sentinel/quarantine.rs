//! Restorable overwrite. AgentSentinel's operations plane never lets an agent delete for good: a deletion goes to a
//! quarantine first, with a manifest, and a person can restore it. Misty has no delete tool, but `fs_write` with
//! `overwrite` destroys a file's old content just as surely, so that is what is kept here: before the write, the old
//! file is copied to `<home>/sentinel/quarantine/<id>/data` with a manifest (`meta.json`: where it came from, its size
//! and SHA-256, when and why).
//!
//! A file larger than [`MAX_BYTES`] is not kept and the overwrite is refused, so nothing is lost without a copy.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The largest file that is kept (64 MiB).
pub const MAX_BYTES: u64 = 64 * 1024 * 1024;

fn root(home: &Path) -> PathBuf {
    super::dir(home).join("quarantine")
}

fn sha_hex(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut h, mut buf) = (Sha256::new(), vec![0u8; 1 << 16]);
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn write_json(p: &Path, v: &Value) -> Result<(), String> {
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v).unwrap_or_default()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, p).map_err(|e| e.to_string())
}

/// `path` as people write it: the `\\?\` prefix Windows puts on a canonical path is dropped when a drive letter follows
/// (both forms name the same file, and restore works with either).
fn plain(path: &Path) -> String {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        _ => s.to_string(),
    }
}

/// Keep a copy of `path` before it is replaced. `Ok(None)` when there is no such file (nothing to lose).
pub fn keep(home: &Path, path: &Path, reason: &str) -> Result<Option<String>, String> {
    let md = match std::fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Err(format!("{} is not a file", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if md.len() > MAX_BYTES {
        return Err(format!(
            "{} is {} MiB, more than the {} MiB that can be kept before an overwrite; move it aside first",
            path.display(),
            md.len() >> 20,
            MAX_BYTES >> 20
        ));
    }
    let id = format!(
        "{}-{}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        &uuid::Uuid::new_v4().simple().to_string()[..6]
    );
    let dir = root(home).join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    std::fs::copy(path, dir.join("data")).map_err(|e| format!("{}: {e}", path.display()))?;
    let shown = plain(path);
    let meta = json!({"id": id, "original_path": shown, "bytes": md.len(), "sha256": sha_hex(&dir.join("data"))?,
                      "ts_ms": super::activity::now_ms(), "reason": reason});
    write_json(&dir.join("meta.json"), &meta)?;
    super::activity::log(home, "misty", "quarantine.keep", &shown, "kept", None, meta);
    Ok(Some(id))
}

pub fn list(home: &Path) -> Vec<Value> {
    let mut out: Vec<Value> = std::fs::read_dir(root(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read(e.path().join("meta.json")).ok())
        .filter_map(|b| serde_json::from_slice::<Value>(&b).ok())
        .collect();
    out.sort_by_key(|m| std::cmp::Reverse(m["ts_ms"].as_i64().unwrap_or(0)));
    out
}

fn entry(home: &Path, id: &str) -> Result<(PathBuf, Value), String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err("a quarantine id looks like 20261125-101500-ab12cd (sentinel.quarantine.list shows them)".into());
    }
    let dir = root(home).join(id);
    let meta = std::fs::read(dir.join("meta.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .ok_or_else(|| format!("nothing is quarantined under {id}"))?;
    Ok((dir, meta))
}

/// Put a kept file back: at `to` if given, else where it came from. A file that is there now is refused unless
/// `overwrite`, and then it is kept first, so a restore cannot lose anything either.
pub fn restore(home: &Path, id: &str, to: Option<&Path>, overwrite: bool) -> Result<Value, String> {
    let (dir, meta) = entry(home, id)?;
    let target = match to {
        Some(p) => p.to_path_buf(),
        None => PathBuf::from(
            meta["original_path"]
                .as_str()
                .ok_or("the manifest has no original path")?,
        ),
    };
    if target.exists() && !overwrite {
        return Err(format!(
            "{} exists; pass overwrite: true (its present content is kept first) or choose another place with `to`",
            target.display()
        ));
    }
    let data = dir.join("data");
    let want = meta["sha256"].as_str().unwrap_or("");
    if !want.is_empty() && sha_hex(&data)? != want {
        return Err(format!(
            "the kept copy under {id} no longer matches its checksum; it was not restored"
        ));
    }
    let now_kept = if target.exists() {
        keep(home, &target, &format!("replaced by the restore of {id}"))?
    } else {
        None
    };
    if let Some(d) = target.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::copy(&data, &target).map_err(|e| format!("{}: {e}", target.display()))?;
    super::activity::log(
        home,
        "owner",
        "quarantine.restore",
        id,
        "restored",
        None,
        json!({"to": target}),
    );
    Ok(json!({"id": id, "restored_to": target, "replaced_copy": now_kept}))
}

/// Remove one kept copy for good, or every copy older than `older_than_days`. Returns how many went.
pub fn purge(home: &Path, id: Option<&str>, older_than_days: Option<u64>) -> Result<usize, String> {
    let mut gone = 0;
    match (id, older_than_days) {
        (Some(id), _) => {
            let (dir, _) = entry(home, id)?;
            std::fs::remove_dir_all(dir).map_err(|e| e.to_string())?;
            gone = 1;
        }
        (None, Some(days)) => {
            let cutoff = super::activity::now_ms() - (days as i64) * 86_400_000;
            for m in list(home) {
                if m["ts_ms"].as_i64().unwrap_or(i64::MAX) < cutoff {
                    if let Some(id) = m["id"].as_str() {
                        if std::fs::remove_dir_all(root(home).join(id)).is_ok() {
                            gone += 1;
                        }
                    }
                }
            }
        }
        (None, None) => return Err("give an id, or older_than_days".into()),
    }
    super::activity::log(
        home,
        "owner",
        "quarantine.purge",
        id.unwrap_or("old"),
        "purged",
        None,
        json!({"count": gone}),
    );
    Ok(gone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDir;

    #[test]
    fn the_verbatim_prefix_is_dropped_only_before_a_drive_letter() {
        assert_eq!(plain(Path::new(r"\\?\D:\work\a.txt")), r"D:\work\a.txt");
        assert_eq!(plain(Path::new(r"D:\work\a.txt")), r"D:\work\a.txt");
        assert_eq!(plain(Path::new("/tmp/a.txt")), "/tmp/a.txt");
        assert_eq!(
            plain(Path::new(r"\\?\UNC\server\share\a.txt")),
            r"\\?\UNC\server\share\a.txt",
            "a network path keeps its prefix"
        );
    }

    #[test]
    fn an_overwritten_file_can_be_restored_and_nothing_is_lost_on_the_way() {
        let d = TestDir::new("sent-q");
        let f = d.join("notes.txt");
        std::fs::write(&f, "first draft").unwrap();
        let id = keep(&d, &f, "fs_write overwrite").unwrap().expect("kept");
        std::fs::write(&f, "second draft").unwrap();

        let all = list(&d);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["id"], id.as_str());
        assert_eq!(all[0]["bytes"], 11);
        assert_eq!(all[0]["sha256"].as_str().unwrap().len(), 64);

        // the file is there now: refused without overwrite
        let e = restore(&d, &id, None, false).unwrap_err();
        assert!(e.contains("overwrite"), "{e}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "second draft");
        // with overwrite the present text is kept first
        let r = restore(&d, &id, None, true).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "first draft");
        let second = r["replaced_copy"].as_str().expect("the second draft was kept too");
        assert_eq!(list(&d).len(), 2);
        // restore somewhere else
        let elsewhere = d.join("sub").join("copy.txt");
        restore(&d, second, Some(&elsewhere), false).unwrap();
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "second draft");

        // a missing file has nothing to keep; a bad id is refused before any path is built from it
        assert_eq!(keep(&d, &d.join("none.txt"), "x").unwrap(), None);
        assert!(entry(&d, "../../x").is_err());
        assert!(restore(&d, "20200101-000000-aaaaaa", None, false)
            .unwrap_err()
            .contains("nothing is quarantined"));

        // a tampered copy is not restored
        std::fs::write(root(&d).join(&id).join("data"), "tampered").unwrap();
        assert!(restore(&d, &id, None, true).unwrap_err().contains("checksum"));

        assert_eq!(purge(&d, Some(&id), None).unwrap(), 1);
        assert_eq!(list(&d).len(), 1);
        assert_eq!(
            purge(&d, None, Some(1)).unwrap(),
            0,
            "a copy from today is not older than a day"
        );
        assert!(purge(&d, None, None).is_err());
        super::super::forget(&d);
    }

    #[test]
    fn a_file_too_large_to_keep_refuses_the_overwrite() {
        let d = TestDir::new("sent-q-big");
        let f = d.join("big.bin");
        let file = std::fs::File::create(&f).unwrap();
        file.set_len(MAX_BYTES + 1).unwrap();
        let e = keep(&d, &f, "x").unwrap_err();
        assert!(e.contains("move it aside"), "{e}");
        assert!(list(&d).is_empty());
        super::super::forget(&d);
    }
}
