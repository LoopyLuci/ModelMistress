//! Append-only SQLite store. Each row's hash covers the previous hash, so a changed or deleted
//! middle row fails [`Store::verify`]. Retention drops a prefix and moves the anchor forward.
//! Rotation closes the file and starts a new one whose anchor is the old tip.

use std::fs::File;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::chain::{self, ChainInput, GENESIS};
use super::redact;

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA busy_timeout=5000;
CREATE TABLE IF NOT EXISTS events(
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  event_id TEXT NOT NULL,
  trace_id TEXT NOT NULL,
  span_id TEXT NOT NULL,
  parent_span_id TEXT,
  agent_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  name TEXT NOT NULL,
  status TEXT NOT NULL,
  ts_wall_ms INTEGER NOT NULL,
  ts_mono_ns INTEGER NOT NULL,
  duration_ms INTEGER,
  links TEXT NOT NULL,
  attrs TEXT NOT NULL,
  body TEXT NOT NULL,
  audit INTEGER NOT NULL DEFAULT 0,
  prev_hash TEXT NOT NULL,
  hash TEXT NOT NULL,
  hmac TEXT
);
CREATE INDEX IF NOT EXISTS events_trace ON events(trace_id, seq);
CREATE INDEX IF NOT EXISTS events_agent ON events(agent_id, ts_wall_ms);
CREATE INDEX IF NOT EXISTS events_kind ON events(kind, ts_wall_ms);
CREATE INDEX IF NOT EXISTS events_session ON events(session_id, ts_wall_ms);
CREATE INDEX IF NOT EXISTS events_wall ON events(ts_wall_ms);
CREATE TABLE IF NOT EXISTS chain_meta(
  id INTEGER PRIMARY KEY CHECK (id = 1),
  anchor TEXT NOT NULL,
  tip TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS settings(
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
";

const FTS: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS events_fts USING fts5(name, body, content='events', content_rowid='seq');
CREATE TRIGGER IF NOT EXISTS events_ai AFTER INSERT ON events BEGIN
  INSERT INTO events_fts(rowid, name, body) VALUES (new.seq, new.name, new.body);
END;
CREATE TRIGGER IF NOT EXISTS events_ad AFTER DELETE ON events BEGIN
  INSERT INTO events_fts(events_fts, rowid, name, body) VALUES('delete', old.seq, old.name, old.body);
END;
";

#[derive(Clone, Debug)]
pub struct Draft {
    pub event_id: String,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub agent_id: String,
    pub session_id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub ts_wall_ms: i64,
    pub ts_mono_ns: i64,
    pub duration_ms: Option<i64>,
    pub links: String,
    pub attrs: String,
    pub body: String,
    pub audit: bool,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub seq: i64,
    pub event_id: String,
    pub trace_id: String,
    pub span_id: String,
    pub parent_span_id: Option<String>,
    pub agent_id: String,
    pub session_id: String,
    pub kind: String,
    pub name: String,
    pub status: String,
    pub ts_wall_ms: i64,
    pub ts_mono_ns: i64,
    pub duration_ms: Option<i64>,
    pub links: Value,
    pub attrs: Value,
    pub body: String,
    pub audit: bool,
    pub prev_hash: String,
    pub hash: String,
    pub hmac: Option<String>,
}

impl Row {
    pub fn json(&self) -> Value {
        json!({
            "seq": self.seq,
            "event_id": self.event_id,
            "trace_id": self.trace_id,
            "span_id": self.span_id,
            "parent_span_id": self.parent_span_id,
            "agent_id": self.agent_id,
            "session_id": self.session_id,
            "kind": self.kind,
            "name": self.name,
            "status": self.status,
            "ts_wall_ms": self.ts_wall_ms,
            "ts_mono_ns": self.ts_mono_ns,
            "duration_ms": self.duration_ms,
            "links": self.links,
            "attrs": self.attrs,
            "body": self.body,
            "audit": self.audit,
            "prev_hash": self.prev_hash,
            "hash": self.hash,
            "hmac": self.hmac.is_some(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Search {
    pub kind: Option<String>,
    pub name: Option<String>,
    pub agent: Option<String>,
    pub session: Option<String>,
    pub trace_id: Option<String>,
    pub status: Option<String>,
    pub q: Option<String>,
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    pub limit: u64,
    pub offset: u64,
    pub include_audit: bool,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            kind: None,
            name: None,
            agent: None,
            session: None,
            trace_id: None,
            status: None,
            q: None,
            since_ms: None,
            until_ms: None,
            limit: 100,
            offset: 0,
            include_audit: false,
        }
    }
}

pub struct Store {
    conn: Mutex<Connection>,
    path: PathBuf,
    fts: bool,
}

fn e(err: impl ToString) -> String {
    err.to_string()
}

struct Verified {
    seq: i64,
    event_id: String,
    trace_id: String,
    span_id: String,
    parent_span_id: String,
    agent_id: String,
    session_id: String,
    kind: String,
    name: String,
    status: String,
    ts_wall_ms: i64,
    ts_mono_ns: i64,
    duration_ms: String,
    links: String,
    attrs: String,
    body: String,
    audit: i64,
    prev_hash: String,
    hash: String,
    hmac: Option<String>,
}

impl Store {
    pub fn open(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(e)?;
        let path = dir.join("events.sqlite");
        let conn = Connection::open(&path).map_err(e)?;
        conn.execute_batch(SCHEMA).map_err(e)?;
        let fts = conn.execute_batch(FTS).is_ok();
        conn.execute(
            "INSERT OR IGNORE INTO chain_meta(id, anchor, tip) VALUES (1, ?1, ?1)",
            [GENESIS],
        )
        .map_err(e)?;
        // settings that a fresh store should show
        for (k, v) in [("retain_days", "30"), ("rotate_mb", "64"), ("sample_s", "60")] {
            conn.execute(
                "INSERT OR IGNORE INTO settings(key, value) VALUES (?1, ?2)",
                params![k, v],
            )
            .map_err(e)?;
        }
        Ok(Self {
            conn: Mutex::new(conn),
            path,
            fts,
        })
    }

    pub fn setting(&self, key: &str) -> Result<Option<String>, String> {
        self.conn
            .lock()
            .query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0))
            .optional()
            .map_err(e)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.conn
            .lock()
            .execute(
                "INSERT INTO settings(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map(|_| ())
            .map_err(e)
    }

    pub fn append(&self, d: &Draft, hmac_key: Option<&[u8]>) -> Result<Row, String> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(e)?;
        let (anchor, tip): (String, String) = tx
            .query_row("SELECT anchor, tip FROM chain_meta WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(e)?;
        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(e)?;
        let prev = if count == 0 { anchor } else { tip };
        let parent = d.parent_span_id.clone().unwrap_or_default();
        let duration = d.duration_ms.map(|n| n.to_string()).unwrap_or_default();
        let input = ChainInput {
            prev_hash: &prev,
            event_id: &d.event_id,
            trace_id: &d.trace_id,
            span_id: &d.span_id,
            parent_span_id: &parent,
            agent_id: &d.agent_id,
            session_id: &d.session_id,
            kind: &d.kind,
            name: &d.name,
            status: &d.status,
            ts_wall_ms: d.ts_wall_ms,
            ts_mono_ns: d.ts_mono_ns,
            duration_ms: &duration,
            audit: i64::from(d.audit),
            links: &d.links,
            attrs: &d.attrs,
            body: &d.body,
        };
        let hash = chain::hash_event(&input);
        let mac = hmac_key.map(|k| chain::hmac_sha256_hex(k, hash.as_bytes()));
        tx.execute(
            "INSERT INTO events(event_id, trace_id, span_id, parent_span_id, agent_id, session_id,
               kind, name, status, ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body, audit,
               prev_hash, hash, hmac)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)",
            params![
                d.event_id,
                d.trace_id,
                d.span_id,
                d.parent_span_id,
                d.agent_id,
                d.session_id,
                d.kind,
                d.name,
                d.status,
                d.ts_wall_ms,
                d.ts_mono_ns,
                d.duration_ms,
                d.links,
                d.attrs,
                d.body,
                i64::from(d.audit),
                prev,
                hash,
                mac,
            ],
        )
        .map_err(e)?;
        let seq = tx.last_insert_rowid();
        tx.execute("UPDATE chain_meta SET tip = ?1 WHERE id = 1", [&hash])
            .map_err(e)?;
        tx.commit().map_err(e)?;
        drop(conn);
        self.row(seq)
    }

    fn row(&self, seq: i64) -> Result<Row, String> {
        self.conn
            .lock()
            .query_row(
                "SELECT seq, event_id, trace_id, span_id, parent_span_id, agent_id, session_id,
                        kind, name, status, ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body,
                        audit, prev_hash, hash, hmac
                 FROM events WHERE seq = ?1",
                [seq],
                row_of,
            )
            .map_err(e)
    }

    pub fn search(&self, q: &Search) -> Result<(i64, Vec<Row>), String> {
        let mut where_sql = String::from(" WHERE 1=1");
        let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if !q.include_audit {
            where_sql.push_str(" AND audit = 0");
        }
        if let Some(v) = &q.kind {
            where_sql.push_str(" AND kind = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = &q.name {
            where_sql.push_str(" AND name = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = &q.agent {
            where_sql.push_str(" AND agent_id = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = &q.session {
            where_sql.push_str(" AND session_id = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = &q.trace_id {
            where_sql.push_str(" AND trace_id = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = &q.status {
            where_sql.push_str(" AND status = ?");
            args.push(Box::new(v.clone()));
        }
        if let Some(v) = q.since_ms {
            where_sql.push_str(" AND ts_wall_ms >= ?");
            args.push(Box::new(v));
        }
        if let Some(v) = q.until_ms {
            where_sql.push_str(" AND ts_wall_ms <= ?");
            args.push(Box::new(v));
        }
        if let Some(text) = q.q.as_deref().filter(|s| !s.trim().is_empty()) {
            if self.fts {
                if let Some(match_q) = fts_query(text) {
                    where_sql.push_str(" AND seq IN (SELECT rowid FROM events_fts WHERE events_fts MATCH ?)");
                    args.push(Box::new(match_q));
                }
            } else {
                where_sql.push_str(" AND (body LIKE ? OR name LIKE ? OR kind LIKE ?)");
                let like = format!("%{}%", text.replace('%', ""));
                args.push(Box::new(like.clone()));
                args.push(Box::new(like.clone()));
                args.push(Box::new(like));
            }
        }
        let conn = self.conn.lock();
        let count_sql = format!("SELECT COUNT(*) FROM events{where_sql}");
        let count_args: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let total: i64 = conn
            .query_row(&count_sql, count_args.as_slice(), |r| r.get(0))
            .map_err(e)?;
        let limit = q.limit.clamp(1, 500);
        args.push(Box::new(limit as i64));
        args.push(Box::new(q.offset as i64));
        let list_sql = format!(
            "SELECT seq, event_id, trace_id, span_id, parent_span_id, agent_id, session_id, kind, name, status, \
             ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body, audit, prev_hash, hash, hmac \
             FROM events{where_sql} ORDER BY seq DESC LIMIT ? OFFSET ?"
        );
        let list_args: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|b| b.as_ref()).collect();
        let mut stmt = conn.prepare(&list_sql).map_err(e)?;
        let rows = stmt
            .query_map(list_args.as_slice(), row_of)
            .map_err(e)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(e)?;
        Ok((total, rows))
    }

    pub fn by_trace(&self, trace_id: &str) -> Result<Vec<Row>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT seq, event_id, trace_id, span_id, parent_span_id, agent_id, session_id,
                        kind, name, status, ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body,
                        audit, prev_hash, hash, hmac
                 FROM events WHERE trace_id = ?1 ORDER BY seq ASC",
            )
            .map_err(e)?;
        let rows = stmt
            .query_map([trace_id], row_of)
            .map_err(e)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(e)?;
        Ok(rows)
    }

    pub fn recent(&self, since_ms: i64, limit: u64) -> Result<Vec<Row>, String> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT seq, event_id, trace_id, span_id, parent_span_id, agent_id, session_id,
                        kind, name, status, ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body,
                        audit, prev_hash, hash, hmac
                 FROM events WHERE audit = 0 AND ts_wall_ms >= ?1 ORDER BY seq ASC LIMIT ?2",
            )
            .map_err(e)?;
        let rows = stmt
            .query_map(params![since_ms, limit as i64], row_of)
            .map_err(e)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(e)?;
        Ok(rows)
    }

    /// Walk the chain over the stored text, not a re-encoded copy. `Ok(n)` is how many events were checked.
    pub fn verify(&self, hmac_key: Option<&[u8]>) -> Result<u64, String> {
        let conn = self.conn.lock();
        let (anchor, tip): (String, String) = conn
            .query_row("SELECT anchor, tip FROM chain_meta WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(e)?;
        let mut stmt = conn
            .prepare(
                "SELECT seq, event_id, trace_id, span_id, parent_span_id, agent_id, session_id,
                        kind, name, status, ts_wall_ms, ts_mono_ns, duration_ms, links, attrs, body,
                        audit, prev_hash, hash, hmac
                 FROM events ORDER BY seq ASC",
            )
            .map_err(e)?;
        let raw = stmt
            .query_map([], |r| {
                Ok(Verified {
                    seq: r.get(0)?,
                    event_id: r.get(1)?,
                    trace_id: r.get(2)?,
                    span_id: r.get(3)?,
                    parent_span_id: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    agent_id: r.get(5)?,
                    session_id: r.get(6)?,
                    kind: r.get(7)?,
                    name: r.get(8)?,
                    status: r.get(9)?,
                    ts_wall_ms: r.get(10)?,
                    ts_mono_ns: r.get(11)?,
                    duration_ms: r.get::<_, Option<i64>>(12)?.map(|n| n.to_string()).unwrap_or_default(),
                    links: r.get(13)?,
                    attrs: r.get(14)?,
                    body: r.get(15)?,
                    audit: r.get(16)?,
                    prev_hash: r.get(17)?,
                    hash: r.get(18)?,
                    hmac: r.get(19)?,
                })
            })
            .map_err(e)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(e)?;
        if raw.is_empty() {
            if anchor != tip {
                return Err("the chain anchor and tip disagree on an empty store".into());
            }
            return Ok(0);
        }
        let mut prev = anchor;
        for row in &raw {
            if row.prev_hash != prev {
                return Err(format!("event {} does not follow the previous hash", row.seq));
            }
            let input = ChainInput {
                prev_hash: &prev,
                event_id: &row.event_id,
                trace_id: &row.trace_id,
                span_id: &row.span_id,
                parent_span_id: &row.parent_span_id,
                agent_id: &row.agent_id,
                session_id: &row.session_id,
                kind: &row.kind,
                name: &row.name,
                status: &row.status,
                ts_wall_ms: row.ts_wall_ms,
                ts_mono_ns: row.ts_mono_ns,
                duration_ms: &row.duration_ms,
                audit: row.audit,
                links: &row.links,
                attrs: &row.attrs,
                body: &row.body,
            };
            let expect = chain::hash_event(&input);
            if expect != row.hash {
                return Err(format!("event {} was changed after it was written", row.seq));
            }
            if let Some(key) = hmac_key {
                let mac = chain::hmac_sha256_hex(key, row.hash.as_bytes());
                match &row.hmac {
                    Some(stored) if stored == &mac => {}
                    Some(_) => {
                        return Err(format!("event {} has a signature that does not match the key", row.seq));
                    }
                    None => return Err(format!("event {} has no signature", row.seq)),
                }
            }
            prev.clone_from(&row.hash);
        }
        if prev != tip {
            return Err("the chain tip does not match the last event".into());
        }
        Ok(raw.len() as u64)
    }

    /// Delete events older than `days` and move the anchor to the last deleted hash.
    pub fn retain(&self, days: u64) -> Result<u64, String> {
        let cutoff = super::pipe::wall_ms() - (days as i64) * 24 * 60 * 60 * 1000;
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(e)?;
        let last: Option<(i64, String)> = tx
            .query_row(
                "SELECT seq, hash FROM events WHERE ts_wall_ms < ?1 ORDER BY seq DESC LIMIT 1",
                [cutoff],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(e)?;
        let Some((seq, hash)) = last else {
            return Ok(0);
        };
        let n = tx.execute("DELETE FROM events WHERE seq <= ?1", [seq]).map_err(e)? as u64;
        let remain: i64 = tx
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(e)?;
        if remain == 0 {
            tx.execute("UPDATE chain_meta SET anchor = ?1, tip = ?1 WHERE id = 1", [&hash])
                .map_err(e)?;
        } else {
            tx.execute("UPDATE chain_meta SET anchor = ?1 WHERE id = 1", [&hash])
                .map_err(e)?;
        }
        tx.commit().map_err(e)?;
        Ok(n)
    }

    /// Move this file aside and open a fresh chain whose anchor is the old tip.
    /// Returns the archive path. The caller must replace its connection with [`Store::open`].
    pub fn rotate(dir: &Path) -> Result<PathBuf, String> {
        let live = dir.join("events.sqlite");
        if !live.exists() {
            return Err("there is no event store to rotate".into());
        }
        // close is the caller's job: this function only renames after the connection is dropped
        let archive = dir.join("archive");
        std::fs::create_dir_all(&archive).map_err(e)?;
        let dest = archive.join(format!("events-{}.sqlite", super::pipe::wall_ms()));
        for (src, ext) in [
            (&live, ""),
            (&dir.join("events.sqlite-wal"), "-wal"),
            (&dir.join("events.sqlite-shm"), "-shm"),
        ] {
            if src.exists() {
                let to = if ext.is_empty() {
                    dest.clone()
                } else {
                    PathBuf::from(format!("{}{ext}", dest.display()))
                };
                std::fs::rename(src, &to).map_err(|err| format!("rotate {}: {err}", src.display()))?;
            }
        }
        Ok(dest)
    }

    pub fn file_len(&self) -> u64 {
        File::open(&self.path)
            .and_then(|f| f.metadata())
            .map(|m| m.len())
            .unwrap_or(0)
    }

    pub fn tip(&self) -> Result<String, String> {
        self.conn
            .lock()
            .query_row("SELECT tip FROM chain_meta WHERE id = 1", [], |r| r.get(0))
            .map_err(e)
    }

    pub fn count(&self) -> Result<i64, String> {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(e)
    }

    /// Point an empty store at the previous file's tip so the new chain continues it.
    pub fn reanchor(&self, anchor: &str) -> Result<(), String> {
        let conn = self.conn.lock();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(e)?;
        if n != 0 {
            return Err("a store that already has events cannot be reanchored".into());
        }
        conn.execute("UPDATE chain_meta SET anchor = ?1, tip = ?1 WHERE id = 1", [anchor])
            .map(|_| ())
            .map_err(e)
    }

    /// Break one stored attribute. Tests use this to prove [`Store::verify`] notices.
    #[cfg(test)]
    pub fn tamper_attrs(&self, seq: i64) -> Result<(), String> {
        self.conn
            .lock()
            .execute("UPDATE events SET attrs = '{\"tampered\":true}' WHERE seq = ?1", [seq])
            .map(|_| ())
            .map_err(e)
    }
}

fn row_of(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let links: String = r.get(13)?;
    let attrs: String = r.get(14)?;
    Ok(Row {
        seq: r.get(0)?,
        event_id: r.get(1)?,
        trace_id: r.get(2)?,
        span_id: r.get(3)?,
        parent_span_id: r.get(4)?,
        agent_id: r.get(5)?,
        session_id: r.get(6)?,
        kind: r.get(7)?,
        name: r.get(8)?,
        status: r.get(9)?,
        ts_wall_ms: r.get(10)?,
        ts_mono_ns: r.get(11)?,
        duration_ms: r.get(12)?,
        links: serde_json::from_str(&links).unwrap_or(Value::Array(vec![])),
        attrs: serde_json::from_str(&attrs).unwrap_or(json!({})),
        body: r.get(15)?,
        audit: r.get::<_, i64>(16)? != 0,
        prev_hash: r.get(17)?,
        hash: r.get(18)?,
        hmac: r.get(19)?,
    })
}

/// Quote each word so a person cannot change the FTS query.
fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .take(8)
        .map(|w| format!("\"{}\"", w.replace('"', "")))
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" AND "))
    }
}

/// Redact and cut a value, then the JSON text that will be stored.
pub fn stored_json(v: &Value) -> String {
    serde_json::to_string(&redact::value(v)).unwrap_or_else(|_| "{}".into())
}

pub fn stored_text(s: &str) -> String {
    redact::cut(&redact::text(s), 8_000)
}
