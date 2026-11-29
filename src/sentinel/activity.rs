//! The activity log: an append-only record of what agents did on this hub, so a person can ask afterwards "what ran,
//! who allowed it, what was refused". It ports the core of AgentSentinel's operations-plane event log (and the
//! approvals trail) to a SQLite file under `<home>/sentinel/activity.db`.
//!
//! What goes in: Misty's tool calls with their outcome, approval requests and the answers to them, the guard's
//! refusals, round-table state changes, quarantine keeps and restores. Large values are cut (an `fs_write` body is not
//! copied into the log). Writing never fails a request: a log that cannot be written is reported once on stderr.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use parking_lot::Mutex as PlMutex;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Value};

pub struct Store {
    conn: PlMutex<Connection>,
}

static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Arc<Store>>>> = OnceLock::new();

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn e(x: rusqlite::Error) -> String {
    x.to_string()
}

impl Store {
    fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|x| x.to_string())?;
        let conn = Connection::open(dir.join("activity.db")).map_err(e)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS activity(
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               ts_ms INTEGER NOT NULL,
               actor TEXT NOT NULL,
               kind TEXT NOT NULL,
               subject TEXT NOT NULL DEFAULT '',
               status TEXT NOT NULL DEFAULT '',
               run TEXT,
               detail TEXT NOT NULL DEFAULT '{}');
             CREATE INDEX IF NOT EXISTS activity_ts ON activity(ts_ms);
             CREATE INDEX IF NOT EXISTS activity_kind ON activity(kind, ts_ms);",
        )
        .map_err(e)?;
        Ok(Self {
            conn: PlMutex::new(conn),
        })
    }
}

/// The store of a home folder (one per folder in the process); opened on first use.
fn store(home: &Path) -> Result<Arc<Store>, String> {
    let reg = REGISTRY.get_or_init(Default::default);
    let mut m = reg
        .lock()
        .map_err(|_| "the activity registry is poisoned".to_string())?;
    if let Some(s) = m.get(home) {
        return Ok(s.clone());
    }
    let s = Arc::new(Store::open(&super::dir(home))?);
    m.insert(home.to_path_buf(), s.clone());
    Ok(s)
}

pub fn forget(home: &Path) {
    if let Some(r) = REGISTRY.get() {
        if let Ok(mut m) = r.lock() {
            m.remove(home);
        }
    }
}

/// Cut long strings anywhere in a value, so the log keeps what a call was about and not what it carried.
pub fn shorten(v: &Value, max: usize) -> Value {
    match v {
        Value::String(s) if s.chars().count() > max => {
            let head: String = s.chars().take(max).collect();
            json!(format!("{head}... ({} characters)", s.chars().count()))
        }
        Value::Array(a) => Value::Array(a.iter().take(40).map(|x| shorten(x, max)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), shorten(x, max))).collect()),
        other => other.clone(),
    }
}

static WARNED: OnceLock<()> = OnceLock::new();

/// Record one thing. Best effort: a failure is reported once and never reaches the caller.
pub fn log(home: &Path, actor: &str, kind: &str, subject: &str, status: &str, run: Option<&str>, detail: Value) {
    let r = store(home).and_then(|s| {
        let detail = serde_json::to_string(&shorten(&detail, 400)).unwrap_or_else(|_| "{}".into());
        s.conn
            .lock()
            .execute(
                "INSERT INTO activity(ts_ms, actor, kind, subject, status, run, detail) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                rusqlite::params![now_ms(), actor, kind, subject, status, run, detail],
            )
            .map(|_| ())
            .map_err(e)
    });
    if let Err(m) = r {
        if WARNED.set(()).is_ok() {
            eprintln!("model-mistress: the activity log could not be written: {m}");
        }
    }
}

/// A Misty run event, if it is one worth keeping.
pub fn from_run_event(home: &Path, run: &str, ev: &Value) {
    let s = |k: &str| ev[k].as_str().unwrap_or("");
    match ev["type"].as_str() {
        Some("tool") => log(
            home,
            "misty",
            "tool",
            s("name"),
            s("status"),
            Some(run),
            json!({"class": ev["class"], "args": ev["args"], "note": ev["note"], "ms": ev["ms"]}),
        ),
        Some("approval") => log(
            home,
            "misty",
            "approval.request",
            s("tool"),
            "waiting",
            Some(run),
            json!({"approval": ev["approval"], "class": ev["class"], "args": ev["args"]}),
        ),
        Some("approval_result") => log(
            home,
            "owner",
            "approval.answer",
            s("approval"),
            if ev["allowed"].as_bool().unwrap_or(false) {
                "allowed"
            } else {
                "refused"
            },
            Some(run),
            json!({"why": ev["why"]}),
        ),
        _ => {}
    }
}

#[derive(Default, Debug, Clone)]
pub struct Query {
    pub kind: Option<String>,
    pub actor: Option<String>,
    pub status: Option<String>,
    pub run: Option<String>,
    pub q: Option<String>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub limit: usize,
    pub offset: usize,
}

impl Query {
    pub fn from_json(a: &Value) -> Self {
        let s = |k: &str| a[k].as_str().filter(|v| !v.is_empty()).map(str::to_string);
        Self {
            kind: s("kind"),
            actor: s("actor"),
            status: s("status"),
            run: s("run"),
            q: s("q"),
            since_ms: a["since_ms"].as_i64(),
            until_ms: a["until_ms"].as_i64(),
            limit: a["limit"].as_u64().unwrap_or(50).clamp(1, 500) as usize,
            offset: a["offset"].as_u64().unwrap_or(0) as usize,
        }
    }
}

/// The matching records, newest first, and how many match in all.
pub fn query(home: &Path, q: &Query) -> Result<(i64, Vec<Value>), String> {
    let s = store(home)?;
    let (mut clauses, mut args): (Vec<String>, Vec<String>) = (vec![], vec![]);
    let mut add = |c: &str, v: String| {
        args.push(v);
        clauses.push(c.replace('?', &format!("?{}", args.len())));
    };
    if let Some(v) = &q.kind {
        // `approval` finds `approval.request` and `approval.answer`
        add("(kind = ? OR kind LIKE ? || '.%')", v.clone());
    }
    if let Some(v) = &q.actor {
        add("actor = ?", v.clone());
    }
    if let Some(v) = &q.status {
        add("status = ?", v.clone());
    }
    if let Some(v) = &q.run {
        add("run = ?", v.clone());
    }
    if let Some(v) = &q.q {
        add(
            "(subject LIKE '%' || ? || '%' OR detail LIKE '%' || ? || '%')",
            v.clone(),
        );
    }
    if let Some(v) = q.since_ms {
        add("ts_ms >= ?", v.to_string());
    }
    if let Some(v) = q.until_ms {
        add("ts_ms <= ?", v.to_string());
    }
    let w = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let c = s.conn.lock();
    let total: i64 = c
        .query_row(
            &format!("SELECT COUNT(*) FROM activity{w}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )
        .map_err(e)?;
    let mut st = c
        .prepare(&format!(
            "SELECT id, ts_ms, actor, kind, subject, status, run, detail FROM activity{w} ORDER BY id DESC LIMIT {} OFFSET {}",
            q.limit, q.offset
        ))
        .map_err(e)?;
    let rows = st
        .query_map(params_from_iter(args.iter()), |r| {
            let detail: String = r.get(7)?;
            Ok(json!({"id": r.get::<_, i64>(0)?, "ts_ms": r.get::<_, i64>(1)?, "actor": r.get::<_, String>(2)?,
                      "kind": r.get::<_, String>(3)?, "subject": r.get::<_, String>(4)?, "status": r.get::<_, String>(5)?,
                      "run": r.get::<_, Option<String>>(6)?,
                      "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null)}))
        })
        .map_err(e)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(e)?;
    Ok((total, rows))
}

/// Delete records older than `days`; returns how many. `days = 0` deletes nothing (keep everything).
pub fn prune(home: &Path, days: u64) -> Result<usize, String> {
    if days == 0 {
        return Ok(0);
    }
    let cutoff = now_ms() - (days as i64) * 86_400_000;
    store(home)?
        .conn
        .lock()
        .execute("DELETE FROM activity WHERE ts_ms < ?1", [cutoff])
        .map_err(e)
}

/// Counts by kind and by status, for the page and for `sentinel.activity`.
pub fn summary(home: &Path) -> Result<Value, String> {
    let s = store(home)?;
    let c = s.conn.lock();
    let by = |col: &str| -> Result<Value, String> {
        let mut st = c
            .prepare(&format!(
                "SELECT {col}, COUNT(*) FROM activity GROUP BY {col} ORDER BY 2 DESC"
            ))
            .map_err(e)?;
        let rows = st
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(e)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(e)?;
        Ok(Value::Object(rows.into_iter().map(|(k, n)| (k, json!(n))).collect()))
    };
    Ok(json!({"by_kind": by("kind")?, "by_status": by("status")?}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestDir;

    #[test]
    fn records_come_back_newest_first_with_filters_and_long_values_are_cut() {
        let d = TestDir::new("sent-act");
        log(
            &d,
            "misty",
            "tool",
            "fs_read",
            "ok",
            Some("r1"),
            json!({"args": {"path": "a.txt"}}),
        );
        log(
            &d,
            "misty",
            "approval.request",
            "shell_run",
            "waiting",
            Some("r1"),
            json!({"approval": "x1"}),
        );
        log(
            &d,
            "owner",
            "approval.answer",
            "x1",
            "refused",
            Some("r1"),
            json!({"why": "the owner said no"}),
        );
        log(
            &d,
            "misty",
            "tool",
            "fs_write",
            "ok",
            Some("r2"),
            json!({"args": {"content": "z".repeat(5000)}}),
        );

        let (total, rows) = query(&d, &Query::from_json(&json!({}))).unwrap();
        assert_eq!(total, 4);
        assert_eq!(rows[0]["subject"], "fs_write");
        let body = rows[0]["detail"]["args"]["content"].as_str().unwrap();
        assert!(body.len() < 500 && body.contains("5000 characters"), "{body}");

        let (n, rows) = query(&d, &Query::from_json(&json!({"kind": "approval"}))).unwrap();
        assert_eq!((n, rows.len()), (2, 2), "the family of kinds");
        let (n, _) = query(&d, &Query::from_json(&json!({"kind": "tool", "run": "r1"}))).unwrap();
        assert_eq!(n, 1);
        let (n, rows) = query(&d, &Query::from_json(&json!({"q": "the owner said"}))).unwrap();
        assert_eq!((n, rows[0]["status"].as_str()), (1, Some("refused")));
        let (n, rows) = query(&d, &Query::from_json(&json!({"limit": 1, "offset": 1}))).unwrap();
        assert_eq!((n, rows.len()), (4, 1));
        let s = summary(&d).unwrap();
        assert_eq!(s["by_kind"]["tool"], 2);
        forget(&d);
    }

    #[test]
    fn run_events_become_records_and_other_events_are_ignored() {
        let d = TestDir::new("sent-run");
        from_run_event(
            &d,
            "run1",
            &json!({"type": "tool", "name": "calc", "class": "read", "args": {"expression": "1+1"}, "status": "ok", "note": "2", "ms": 3}),
        );
        from_run_event(
            &d,
            "run1",
            &json!({"type": "approval", "approval": "ab", "tool": "shell_run", "class": "exec", "args": {"command": "dir"}}),
        );
        from_run_event(
            &d,
            "run1",
            &json!({"type": "approval_result", "approval": "ab", "allowed": true}),
        );
        from_run_event(&d, "run1", &json!({"type": "text", "text": "hello"}));
        let (n, rows) = query(&d, &Query::from_json(&json!({"run": "run1", "limit": 10}))).unwrap();
        assert_eq!(n, 3);
        let kinds: Vec<&str> = rows.iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["approval.answer", "approval.request", "tool"]);
        assert_eq!(rows[0]["status"], "allowed");
        forget(&d);
    }

    #[test]
    fn prune_removes_old_records_only() {
        let d = TestDir::new("sent-prune");
        log(&d, "misty", "tool", "old", "ok", None, json!({}));
        // age the record by hand
        store(&d)
            .unwrap()
            .conn
            .lock()
            .execute("UPDATE activity SET ts_ms = ts_ms - 10 * 86400000", [])
            .unwrap();
        log(&d, "misty", "tool", "new", "ok", None, json!({}));
        assert_eq!(prune(&d, 0).unwrap(), 0, "0 days keeps everything");
        assert_eq!(prune(&d, 5).unwrap(), 1);
        let (n, rows) = query(&d, &Query::from_json(&json!({}))).unwrap();
        assert_eq!((n, rows[0]["subject"].as_str()), (1, Some("new")));
        forget(&d);
    }
}
