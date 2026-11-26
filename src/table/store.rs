//! Tables on disk: one JSON file per table under `<home>/table/`, rewritten after every entry, so a table survives the
//! hub stopping and can be read without the hub.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::model::{State, Table};
use crate::engine::Fail;

pub fn dir(home: &Path) -> PathBuf {
    home.join("table")
}

/// A table id is what the hub made: `t` and ten hex digits. Anything else is not a file name this module will build.
pub fn valid_id(id: &str) -> bool {
    (2..=32).contains(&id.len()) && id.starts_with('t') && id[1..].chars().all(|c| c.is_ascii_hexdigit())
}

pub fn new_id() -> String {
    format!("t{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

fn path(home: &Path, id: &str) -> PathBuf {
    dir(home).join(format!("{id}.json"))
}

/// Writes the table (to a temporary file first, then renamed over the old one, so a crash never leaves half a file).
pub fn save(home: &Path, t: &Table) -> Result<(), String> {
    if !valid_id(&t.id) {
        return Err(format!("{:?} is not a table id", t.id));
    }
    let d = dir(home);
    std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
    let p = path(home, &t.id);
    let tmp = p.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(t).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn load(home: &Path, id: &str) -> Result<Table, Fail> {
    if !valid_id(id) {
        return Err(Fail::invalid(format!(
            "{id:?} is not a table id (table.list shows them)"
        )));
    }
    let p = path(home, id);
    let bytes = std::fs::read(&p).map_err(|_| Fail::not_found(format!("no table {id} (table.list shows them)")))?;
    serde_json::from_slice(&bytes).map_err(|e| Fail::new(500, "corrupt", format!("table {id} cannot be read: {e}")))
}

pub fn delete(home: &Path, id: &str) -> Result<bool, Fail> {
    if !valid_id(id) {
        return Err(Fail::invalid(format!("{id:?} is not a table id")));
    }
    match std::fs::remove_file(path(home, id)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Fail::new(500, "io", e.to_string())),
    }
}

/// The ids of the tables on disk, oldest file name first.
pub fn ids(home: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.strip_suffix(".json").filter(|id| valid_id(id)).map(str::to_string)
        })
        .collect();
    v.sort();
    v
}

/// Every concluded table as JSON, for the AgentSentinel bridge (its decisions feed). Tables that cannot be read are
/// left out.
pub fn concluded(home: &Path) -> Vec<Value> {
    ids(home)
        .iter()
        .filter_map(|id| load(home, id).ok())
        .filter(|t| t.state == State::Concluded && t.verdict.is_some())
        .filter_map(|t| serde_json::to_value(&t).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::model::fixtures::table;
    use crate::table::model::{Choice, Entry, Strategy, Verdict, VoteRule};
    use crate::testing::TestDir;

    fn t(id: &str) -> Table {
        let mut t = table(Strategy::RoundRobin, &["a", "b"]);
        t.id = id.into();
        t
    }

    #[test]
    fn ids_are_the_hubs_own_and_never_a_path() {
        assert!(valid_id("t0123456789"));
        assert!(valid_id(&new_id()));
        let long = format!("t{}", "a".repeat(40));
        for bad in [
            "",
            "t",
            "x123",
            "t12 34",
            "../t123",
            "t/12",
            "t12\\34",
            "t..",
            "tzz",
            long.as_str(),
        ] {
            assert!(!valid_id(bad), "{bad:?}");
        }
        let home = TestDir::new("table-store");
        assert!(load(&home, "../../etc").is_err());
        let mut x = t("../escape");
        x.id = "../escape".into();
        assert!(save(&home, &x).is_err());
    }

    #[test]
    fn a_table_is_saved_and_read_back_whole() {
        let home = TestDir::new("table-store");
        let mut x = t("t00000000aa");
        x.push(Entry {
            kind: "turn".into(),
            agent: "a".into(),
            round: 1,
            text: "héllo \u{1F600}".into(),
            tokens: 7,
            flags: vec!["injection".into()],
            vote: Some(Choice::Approve),
            ..Default::default()
        });
        save(&home, &x).unwrap();
        let y = load(&home, "t00000000aa").unwrap();
        assert_eq!(y.entries, x.entries);
        assert_eq!(
            (y.tokens, y.goal.as_str(), y.strategy),
            (7, "decide", Strategy::RoundRobin)
        );
        assert!(std::fs::read_dir(dir(&home)).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        assert_eq!(load(&home, "t00000000bb").unwrap_err().status, 404);
        assert_eq!(ids(&home), ["t00000000aa"]);
        assert!(delete(&home, "t00000000aa").unwrap());
        assert!(!delete(&home, "t00000000aa").unwrap());
        assert!(ids(&home).is_empty());
    }

    #[test]
    fn a_file_that_is_not_a_table_is_reported_not_trusted() {
        let home = TestDir::new("table-store");
        std::fs::create_dir_all(dir(&home)).unwrap();
        std::fs::write(dir(&home).join("t00000000cc.json"), "{ not json").unwrap();
        std::fs::write(dir(&home).join("notes.json"), "{}").unwrap();
        assert_eq!(load(&home, "t00000000cc").unwrap_err().code, "corrupt");
        assert_eq!(ids(&home), ["t00000000cc"], "other files are not tables");
        assert!(concluded(&home).is_empty());
    }

    #[test]
    fn only_concluded_tables_with_a_verdict_are_listed_for_the_bridge() {
        let home = TestDir::new("table-store");
        let mut done = t("t00000000d1");
        done.state = State::Concluded;
        done.verdict = Some(Verdict {
            outcome: "approved".into(),
            rule: VoteRule::Majority,
            approve: 2.0,
            reject: 0.0,
            abstain: 0.0,
            approve_share: 1.0,
            decided_by: "vote".into(),
            summary: "Do it.".into(),
            note: None,
            ts_ms: 1,
        });
        save(&home, &done).unwrap();
        let mut running = t("t00000000d2");
        running.state = State::Running;
        save(&home, &running).unwrap();
        let mut no_verdict = t("t00000000d3");
        no_verdict.state = State::Concluded;
        save(&home, &no_verdict).unwrap();
        let c = concluded(&home);
        assert_eq!(c.len(), 1);
        assert_eq!(
            (
                c[0]["id"].as_str(),
                c[0]["verdict"]["outcome"].as_str(),
                c[0]["strategy"].as_str()
            ),
            (Some("t00000000d1"), Some("approved"), Some("round_robin"))
        );
    }
}
