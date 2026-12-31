//! Tasks queue, shared summaries, attachments/storage, FTS5 search, transfer bundles and analytics.

use std::collections::HashMap;
use std::path::Path;

use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::db::BoardDb;
use super::model::*;
use super::store::{load_message_by_id, post_message, resolve_channel_id, resolve_principal_id, PostInput};
use crate::engine::Fail;

fn dbe(ctx: &str) -> impl FnOnce(rusqlite::Error) -> Fail + '_ {
    move |e| Fail::new(500, "db", format!("{ctx}: {e}"))
}

fn lock_err<T>(_: T) -> Fail {
    Fail::new(500, "lock", "board db lock poisoned")
}

// ---- Tasks (Agent Questions & Decisions Queue) -----------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn put_task(
    db: &BoardDb,
    key: Option<&str>,
    owner: &str,
    creator: &str,
    title: &str,
    body: &str,
    kind: &str,
    priority: &str,
    options: &[String],
    source_channel: Option<&str>,
    source_message_id: Option<&str>,
) -> Result<TaskItem, Fail> {
    reject_control_chars(title, "title")?;
    reject_control_chars(body, "body")?;
    let clean_title = title.trim();
    if clean_title.is_empty() || clean_title.len() > 200 {
        return Err(Fail::invalid("task title must be 1..=200 chars"));
    }
    let clean_kind = match kind.trim().to_lowercase().as_str() {
        "question" | "decision" | "approval" | "review" => kind.trim().to_lowercase(),
        "" => "question".to_string(),
        other => return Err(Fail::invalid(format!("unknown task kind {other:?}"))),
    };
    let clean_prio = match priority.trim().to_lowercase().as_str() {
        "low" | "normal" | "high" | "urgent" => priority.trim().to_lowercase(),
        "" => "normal".to_string(),
        other => return Err(Fail::invalid(format!("unknown priority {other:?}"))),
    };
    let opts_json = serde_json::to_string(options).unwrap_or_else(|_| "[]".to_string());
    let now = now_ms();

    let id = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let oid = resolve_principal_id(&conn, owner)?;
        let cid = resolve_principal_id(&conn, creator)?;
        let src_ch = match source_channel.filter(|s| !s.trim().is_empty()) {
            Some(ch) => Some(resolve_channel_id(&conn, ch)?),
            None => None,
        };
        if let Some(k) = key.filter(|s| !s.trim().is_empty()) {
            if let Some(existing_id) = conn
                .query_row("SELECT id FROM queue_items WHERE key = ?1", params![k], |r| {
                    r.get::<_, String>(0)
                })
                .optional()
                .map_err(dbe("lookup task key"))?
            {
                conn.execute(
                    "UPDATE queue_items SET title = ?1, body = ?2, kind = ?3, priority = ?4, options_json = ?5, updated_ms = ?6 WHERE id = ?7",
                    params![clean_title, body.trim(), clean_kind, clean_prio, opts_json, now, existing_id],
                )
                .map_err(dbe("update task by key"))?;
                return get_task(db, &existing_id);
            }
        }
        let pos: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM queue_items WHERE owner_id = ?1",
                params![oid],
                |r| r.get(0),
            )
            .unwrap_or(0);
        let id = new_id("tsk");
        conn.execute(
            "INSERT INTO queue_items (id, key, owner_id, creator_id, title, body, kind, priority, status, options_json, source_channel_id, source_message_id, position, read_flag, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open', ?9, ?10, ?11, ?12, 0, ?13, ?13)",
            params![
                id,
                key.filter(|s| !s.trim().is_empty()),
                oid,
                cid,
                clean_title,
                body.trim(),
                clean_kind,
                clean_prio,
                opts_json,
                src_ch,
                source_message_id.filter(|s| !s.trim().is_empty()),
                pos,
                now
            ],
        )
        .map_err(dbe("insert task"))?;
        id
    };
    get_task(db, &id)
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<TaskItem> {
    let opts_s: String = r.get(9)?;
    let options: Vec<String> = serde_json::from_str(&opts_s).unwrap_or_default();
    Ok(TaskItem {
        id: r.get(0)?,
        key: r.get(1)?,
        owner_id: r.get(2)?,
        creator_id: r.get(3)?,
        creator_name: r.get(4)?,
        title: r.get(5)?,
        body: r.get(6)?,
        kind: r.get(7)?,
        priority: r.get(8)?,
        options,
        status: r.get(10)?,
        source_channel_id: r.get(11)?,
        source_message_id: r.get(12)?,
        answer: r.get(13)?,
        answered_message_id: r.get(14)?,
        position: r.get(15)?,
        read: r.get::<_, i64>(16)? != 0,
        created_ms: r.get(17)?,
        updated_ms: r.get(18)?,
    })
}

const TASK_SELECT: &str = "
    SELECT q.id, q.key, q.owner_id, q.creator_id, p.name, q.title, q.body, q.kind, q.priority,
           q.options_json, q.status, q.source_channel_id, q.source_message_id, q.answer,
           q.answered_message_id, q.position, q.read_flag, q.created_ms, q.updated_ms
    FROM queue_items q
    JOIN principals p ON p.id = q.creator_id
";

pub fn get_task(db: &BoardDb, id: &str) -> Result<TaskItem, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let sql = format!("{TASK_SELECT} WHERE q.id = ?1 OR q.key = ?1");
    conn.query_row(&sql, params![id], row_to_task)
        .optional()
        .map_err(dbe("get task"))?
        .ok_or_else(|| Fail::not_found(format!("no such task {id:?}")))
}

pub fn list_tasks(db: &BoardDb, owner: &str, status: Option<&str>) -> Result<Vec<TaskItem>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let oid = resolve_principal_id(&conn, owner)?;
    let mut out = Vec::new();
    if let Some(st_filter) = status.filter(|s| !s.trim().is_empty() && *s != "all") {
        let sql =
            format!("{TASK_SELECT} WHERE q.owner_id = ?1 AND q.status = ?2 ORDER BY q.position ASC, q.created_ms DESC");
        let mut st = conn.prepare(&sql).map_err(dbe("list tasks status"))?;
        for r in st
            .query_map(params![oid, st_filter], row_to_task)
            .map_err(dbe("tasks map"))?
        {
            out.push(r.map_err(dbe("task row"))?);
        }
    } else {
        let sql = format!("{TASK_SELECT} WHERE q.owner_id = ?1 ORDER BY CASE q.status WHEN 'open' THEN 0 ELSE 1 END, q.position ASC, q.created_ms DESC");
        let mut st = conn.prepare(&sql).map_err(dbe("list tasks"))?;
        for r in st.query_map(params![oid], row_to_task).map_err(dbe("tasks map"))? {
            out.push(r.map_err(dbe("task row"))?);
        }
    }
    Ok(out)
}

pub fn task_unread_count(db: &BoardDb, owner: &str) -> Result<i64, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let oid = resolve_principal_id(&conn, owner)?;
    conn.query_row(
        "SELECT COUNT(*) FROM queue_items WHERE owner_id = ?1 AND status = 'open' AND read_flag = 0",
        params![oid],
        |r| r.get(0),
    )
    .map_err(dbe("task unread"))
}

pub fn mark_tasks_read(db: &BoardDb, owner: &str) -> Result<usize, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let oid = resolve_principal_id(&conn, owner)?;
    conn.execute(
        "UPDATE queue_items SET read_flag = 1 WHERE owner_id = ?1 AND read_flag = 0",
        params![oid],
    )
    .map_err(dbe("mark tasks read"))
}

/// Answers or dismisses a task; when answered and linked to a source channel, posts the answer back to the thread.
pub fn act_on_task(
    db: &BoardDb,
    task_id: &str,
    action: &str,
    answer: Option<&str>,
    actor: &str,
) -> Result<TaskItem, Fail> {
    let item = get_task(db, task_id)?;
    let act = action.trim().to_lowercase();
    let new_status = match act.as_str() {
        "answer" | "approve" | "reject" | "decide" | "resolve" => "answered",
        "dismiss" => "dismissed",
        "reopen" => "open",
        other => return Err(Fail::invalid(format!("unknown task action {other:?}"))),
    };
    let ans_text = match answer.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => Some(a.to_string()),
        None if new_status == "answered" => Some(act.clone()),
        None => None,
    };

    // Post answer back to the original conversation if linked
    let mut posted_mid: Option<String> = item.answered_message_id.clone();
    if new_status == "answered" {
        if let (Some(ch), Some(ans)) = (&item.source_channel_id, &ans_text) {
            let reply_body = format!("**Task answered ({}):** {ans}", item.title);
            let posted = post_message(
                db,
                PostInput {
                    channel: ch,
                    sender: actor,
                    body: &reply_body,
                    reply_to: item.source_message_id.as_deref(),
                    idempotency_key: None,
                    attachment_ids: &[],
                    linked_table_id: None,
                    quiet_mentions: false,
                },
            )?;
            posted_mid = Some(posted.id);
        }
    }

    {
        let conn = db.conn.lock().map_err(lock_err)?;
        conn.execute(
            "UPDATE queue_items SET status = ?1, answer = ?2, answered_message_id = ?3, read_flag = 1, updated_ms = ?4 WHERE id = ?5",
            params![new_status, ans_text, posted_mid, now_ms(), item.id],
        )
        .map_err(dbe("update task action"))?;
    }
    get_task(db, &item.id)
}

pub fn move_task(db: &BoardDb, task_id: &str, position: i64) -> Result<TaskItem, Fail> {
    let item = get_task(db, task_id)?;
    {
        let conn = db.conn.lock().map_err(lock_err)?;
        conn.execute(
            "UPDATE queue_items SET position = ?1, updated_ms = ?2 WHERE id = ?3",
            params![position, now_ms(), item.id],
        )
        .map_err(dbe("move task"))?;
    }
    get_task(db, &item.id)
}

// ---- Shared Agent Summaries ------------------------------------------------------------------------------------------

pub fn request_summary(
    db: &BoardDb,
    channel: &str,
    thread_root_id: &str,
    through_id: Option<&str>,
    requested_by: &str,
    agent: &str,
) -> Result<SummaryRequest, Fail> {
    let id = new_id("sum");
    let now = now_ms();
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let req_id = resolve_principal_id(&conn, requested_by)?;
    let ag_id = resolve_principal_id(&conn, agent)?;
    conn.execute(
        "INSERT INTO summary_requests (id, channel_id, thread_root_id, through_id, requested_by, agent_id, status, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7, ?7)",
        params![id, cid, thread_root_id, through_id, req_id, ag_id, now],
    )
    .map_err(dbe("request summary"))?;
    Ok(SummaryRequest {
        id,
        channel_id: cid,
        thread_root_id: thread_root_id.to_string(),
        through_id: through_id.map(str::to_string),
        requested_by: req_id,
        agent_id: ag_id,
        status: "pending".to_string(),
        body: None,
        created_ms: now,
        updated_ms: now,
    })
}

pub fn list_summaries(db: &BoardDb, thread_root_id: &str) -> Result<Vec<SummaryRequest>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare(
            "SELECT id, channel_id, thread_root_id, through_id, requested_by, agent_id, status, body, created_ms, updated_ms
             FROM summary_requests WHERE thread_root_id = ?1 ORDER BY created_ms DESC LIMIT 20",
        )
        .map_err(dbe("list summaries"))?;
    let rows = st
        .query_map(params![thread_root_id], |r| {
            Ok(SummaryRequest {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                thread_root_id: r.get(2)?,
                through_id: r.get(3)?,
                requested_by: r.get(4)?,
                agent_id: r.get(5)?,
                status: r.get(6)?,
                body: r.get(7)?,
                created_ms: r.get(8)?,
                updated_ms: r.get(9)?,
            })
        })
        .map_err(dbe("sum map"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("sum row"))?);
    }
    Ok(out)
}

pub fn submit_summary_result(db: &BoardDb, summary_id: &str, body: &str) -> Result<SummaryRequest, Fail> {
    reject_control_chars(body, "summary body")?;
    let now = now_ms();
    let conn = db.conn.lock().map_err(lock_err)?;
    let changed = conn
        .execute(
            "UPDATE summary_requests SET status = 'completed', body = ?1, updated_ms = ?2 WHERE id = ?3",
            params![body.trim(), now, summary_id],
        )
        .map_err(dbe("submit summary"))?;
    if changed == 0 {
        return Err(Fail::not_found(format!("no summary request {summary_id:?}")));
    }
    conn.query_row(
        "SELECT id, channel_id, thread_root_id, through_id, requested_by, agent_id, status, body, created_ms, updated_ms FROM summary_requests WHERE id = ?1",
        params![summary_id],
        |r| {
            Ok(SummaryRequest {
                id: r.get(0)?,
                channel_id: r.get(1)?,
                thread_root_id: r.get(2)?,
                through_id: r.get(3)?,
                requested_by: r.get(4)?,
                agent_id: r.get(5)?,
                status: r.get(6)?,
                body: r.get(7)?,
                created_ms: r.get(8)?,
                updated_ms: r.get(9)?,
            })
        },
    )
    .map_err(dbe("reload summary"))
}

pub fn cancel_summary(db: &BoardDb, summary_id: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let changed = conn
        .execute(
            "UPDATE summary_requests SET status = 'cancelled', updated_ms = ?1 WHERE id = ?2",
            params![now_ms(), summary_id],
        )
        .map_err(dbe("cancel summary"))?;
    if changed == 0 {
        return Err(Fail::not_found(format!("no summary request {summary_id:?}")));
    }
    Ok(())
}

// ---- Attachments & Per-Principal Workspace Storage -------------------------------------------------------------------

fn write_blob(blobs_dir: &Path, bytes: &[u8]) -> Result<String, Fail> {
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err(Fail::invalid(format!(
            "attachment exceeds {} MiB limit",
            MAX_ATTACHMENT_BYTES / (1024 * 1024)
        )));
    }
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let sha = format!("{:x}", hasher.finalize());
    std::fs::create_dir_all(blobs_dir).map_err(|e| Fail::new(500, "io", format!("create blobs dir: {e}")))?;
    let dest = blobs_dir.join(&sha);
    if !dest.exists() {
        let tmp = blobs_dir.join(format!("{sha}.tmp"));
        std::fs::write(&tmp, bytes).map_err(|e| Fail::new(500, "io", format!("write blob: {e}")))?;
        std::fs::rename(&tmp, &dest).map_err(|e| Fail::new(500, "io", format!("rename blob: {e}")))?;
    }
    Ok(sha)
}

pub fn put_attachment(
    db: &BoardDb,
    channel: &str,
    uploader: &str,
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<AttachmentInfo, Fail> {
    let clean_name = Path::new(filename)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin")
        .trim()
        .to_string();
    reject_control_chars(&clean_name, "filename")?;
    let sha = write_blob(&db.blobs_dir(), bytes)?;
    let id = new_id("att");
    let now = now_ms();
    let mime = if mime_type.trim().is_empty() {
        "application/octet-stream"
    } else {
        mime_type.trim()
    };
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let uid = resolve_principal_id(&conn, uploader)?;
    conn.execute(
        "INSERT INTO attachments (id, channel_id, uploader_id, filename, mime_type, size_bytes, sha256, created_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, cid, uid, clean_name, mime, bytes.len() as i64, sha, now],
    )
    .map_err(dbe("insert attachment"))?;
    Ok(AttachmentInfo {
        id,
        channel_id: cid,
        uploader_id: uid,
        filename: clean_name,
        mime_type: mime.to_string(),
        size_bytes: bytes.len() as i64,
        sha256: sha,
        created_ms: now,
    })
}

pub fn get_attachment(db: &BoardDb, att_id: &str) -> Result<(AttachmentInfo, Vec<u8>), Fail> {
    let info = {
        let conn = db.conn.lock().map_err(lock_err)?;
        conn.query_row(
            "SELECT id, channel_id, uploader_id, filename, mime_type, size_bytes, sha256, created_ms FROM attachments WHERE id = ?1",
            params![att_id],
            |r| {
                Ok(AttachmentInfo {
                    id: r.get(0)?,
                    channel_id: r.get(1)?,
                    uploader_id: r.get(2)?,
                    filename: r.get(3)?,
                    mime_type: r.get(4)?,
                    size_bytes: r.get(5)?,
                    sha256: r.get(6)?,
                    created_ms: r.get(7)?,
                })
            },
        )
        .optional()
        .map_err(dbe("get attachment"))?
        .ok_or_else(|| Fail::not_found(format!("no attachment {att_id:?}")))?
    };
    let bytes = std::fs::read(db.blobs_dir().join(&info.sha256))
        .map_err(|e| Fail::new(500, "io", format!("read blob: {e}")))?;
    Ok((info, bytes))
}

fn validate_storage_path(p: &str) -> Result<String, Fail> {
    let clean = p.trim().trim_start_matches('/');
    if clean.is_empty() || clean.len() > 240 || clean.contains("..") || clean.contains('\\') {
        return Err(Fail::invalid("invalid storage path"));
    }
    reject_control_chars(clean, "path")?;
    Ok(clean.to_string())
}

pub fn put_storage_file(
    db: &BoardDb,
    handle: &str,
    path: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<StorageFile, Fail> {
    let h = validate_handle(handle, "handle")?;
    let p = validate_storage_path(path)?;
    let sha = write_blob(&db.blobs_dir(), bytes)?;
    let now = now_ms();
    let mime = if mime_type.trim().is_empty() {
        "application/octet-stream"
    } else {
        mime_type.trim()
    };
    let conn = db.conn.lock().map_err(lock_err)?;
    conn.execute(
        "INSERT INTO storage_files (handle, path, mime_type, size_bytes, sha256, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(handle, path) DO UPDATE SET mime_type = excluded.mime_type, size_bytes = excluded.size_bytes, sha256 = excluded.sha256, updated_ms = excluded.updated_ms",
        params![h, p, mime, bytes.len() as i64, sha, now],
    )
    .map_err(dbe("put storage file"))?;
    Ok(StorageFile {
        handle: h,
        path: p,
        mime_type: mime.to_string(),
        size_bytes: bytes.len() as i64,
        sha256: sha,
        updated_ms: now,
    })
}

pub fn list_storage_files(db: &BoardDb, handle: &str) -> Result<Vec<StorageFile>, Fail> {
    let h = validate_handle(handle, "handle")?;
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare("SELECT handle, path, mime_type, size_bytes, sha256, updated_ms FROM storage_files WHERE handle = ?1 ORDER BY path ASC")
        .map_err(dbe("list storage"))?;
    let rows = st
        .query_map(params![h], |r| {
            Ok(StorageFile {
                handle: r.get(0)?,
                path: r.get(1)?,
                mime_type: r.get(2)?,
                size_bytes: r.get(3)?,
                sha256: r.get(4)?,
                updated_ms: r.get(5)?,
            })
        })
        .map_err(dbe("storage map"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("storage row"))?);
    }
    Ok(out)
}

// ---- Full-Text Search (FTS5) -----------------------------------------------------------------------------------------

fn sanitize_fts_query(q: &str) -> String {
    q.split_whitespace()
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"*", w.replace('"', "")))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn search_messages(
    db: &BoardDb,
    query: &str,
    channel: Option<&str>,
    sender: Option<&str>,
    has_attachments: bool,
    limit: usize,
) -> Result<Vec<SearchHit>, Fail> {
    let fts_q = sanitize_fts_query(query);
    if fts_q.is_empty() {
        return Ok(Vec::new());
    }
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid_filter = match channel.filter(|s| !s.trim().is_empty()) {
        Some(c) => Some(resolve_channel_id(&conn, c)?),
        None => None,
    };
    let sid_filter = match sender.filter(|s| !s.trim().is_empty()) {
        Some(s) => Some(resolve_principal_id(&conn, s)?),
        None => None,
    };
    let lim = limit.clamp(1, 100) as i64;
    let mut st = conn
        .prepare(
            "SELECT m.id, c.name, snippet(messages_fts, 2, '«', '»', '…', 18)
             FROM messages_fts
             JOIN messages m ON m.id = messages_fts.message_id
             JOIN channels c ON c.id = m.channel_id
             WHERE messages_fts MATCH ?1
               AND m.deleted = 0
               AND (?2 IS NULL OR m.channel_id = ?2)
               AND (?3 IS NULL OR m.sender_id = ?3)
               AND (?4 = 0 OR EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id))
             ORDER BY m.created_ms DESC
             LIMIT ?5",
        )
        .map_err(dbe("fts search"))?;
    let rows: Vec<(String, String, String)> = st
        .query_map(
            params![fts_q, cid_filter, sid_filter, i32::from(has_attachments), lim],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(dbe("fts map"))?
        .filter_map(Result::ok)
        .collect();

    let mut out = Vec::with_capacity(rows.len());
    for (mid, ch_name, snippet) in rows {
        if let Ok(message) = load_message_by_id(&conn, &mid, "p_owner") {
            out.push(SearchHit {
                message,
                channel_name: ch_name,
                snippet,
            });
        }
    }
    Ok(out)
}

// ---- Channel Export / Import Transfer Bundles ------------------------------------------------------------------------

pub fn export_channel(db: &BoardDb, channel: &str) -> Result<TransferBundle, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let ch_val: Value = conn
        .query_row(
            "SELECT id, name, description, is_private, archived, posting_mode, created_ms FROM channels WHERE id = ?1",
            params![cid],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "description": r.get::<_, String>(2)?,
                    "is_private": r.get::<_, i64>(3)? != 0,
                    "archived": r.get::<_, i64>(4)? != 0,
                    "posting_mode": r.get::<_, String>(5)?,
                    "created_ms": r.get::<_, i64>(6)?,
                }))
            },
        )
        .map_err(dbe("export channel"))?;

    let mut mst = conn
        .prepare(
            "SELECT m.id, m.seq, p.name, m.body, m.reply_to, m.thread_root_id, m.created_ms, m.edited_ms, m.deleted
             FROM messages m JOIN principals p ON p.id = m.sender_id
             WHERE m.channel_id = ?1 ORDER BY m.seq ASC",
        )
        .map_err(dbe("export messages"))?;
    let messages: Vec<Value> = mst
        .query_map(params![cid], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "seq": r.get::<_, i64>(1)?,
                "sender": r.get::<_, String>(2)?,
                "body": r.get::<_, String>(3)?,
                "reply_to": r.get::<_, Option<String>>(4)?,
                "thread_root_id": r.get::<_, Option<String>>(5)?,
                "created_ms": r.get::<_, i64>(6)?,
                "edited_ms": r.get::<_, Option<i64>>(7)?,
                "deleted": r.get::<_, i64>(8)? != 0,
            }))
        })
        .map_err(dbe("export msgs map"))?
        .filter_map(Result::ok)
        .collect();

    let mut rst = conn
        .prepare(
            "SELECT mr.message_id, p.name, mr.emoji, mr.created_ms
             FROM message_reactions mr
             JOIN messages m ON m.id = mr.message_id
             JOIN principals p ON p.id = mr.principal_id
             WHERE m.channel_id = ?1",
        )
        .map_err(dbe("export reactions"))?;
    let reactions: Vec<Value> = rst
        .query_map(params![cid], |r| {
            Ok(json!({
                "message_id": r.get::<_, String>(0)?,
                "principal": r.get::<_, String>(1)?,
                "emoji": r.get::<_, String>(2)?,
                "created_ms": r.get::<_, i64>(3)?,
            }))
        })
        .map_err(dbe("export react map"))?
        .filter_map(Result::ok)
        .collect();

    let mut pst = conn
        .prepare("SELECT message_id FROM message_pins WHERE channel_id = ?1")
        .map_err(dbe("export pins"))?;
    let pins: Vec<String> = pst
        .query_map(params![cid], |r| r.get(0))
        .map_err(dbe("export pins map"))?
        .filter_map(Result::ok)
        .collect();

    let mut dst = conn
        .prepare("SELECT version, body, updated_by, updated_ms FROM channel_doc_versions WHERE channel_id = ?1 ORDER BY version ASC")
        .map_err(dbe("export docs"))?;
    let doc_versions: Vec<Value> = dst
        .query_map(params![cid], |r| {
            Ok(json!({
                "version": r.get::<_, i64>(0)?,
                "body": r.get::<_, String>(1)?,
                "updated_by": r.get::<_, String>(2)?,
                "updated_ms": r.get::<_, i64>(3)?,
            }))
        })
        .map_err(dbe("export docs map"))?
        .filter_map(Result::ok)
        .collect();

    Ok(TransferBundle {
        schema_version: 1,
        exported_ms: now_ms(),
        channel: ch_val,
        messages,
        reactions,
        pins,
        doc_versions,
    })
}

pub fn import_channel(db: &BoardDb, dest_channel: &str, bundle: &TransferBundle) -> Result<Value, Fail> {
    if bundle.schema_version != 1 {
        return Err(Fail::invalid(format!(
            "unsupported transfer bundle schema_version {}",
            bundle.schema_version
        )));
    }
    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut imported = 0usize;
    let mut skipped = 0usize;

    for m in &bundle.messages {
        if m["deleted"].as_bool().unwrap_or(false) {
            skipped += 1;
            continue;
        }
        let orig_id = m["id"].as_str().unwrap_or("");
        let sender = m["sender"].as_str().unwrap_or("owner");
        let body = m["body"].as_str().unwrap_or("");
        let mapped_reply = m["reply_to"].as_str().and_then(|r| id_map.get(r)).map(String::as_str);
        let idem = format!("import:{orig_id}");
        match post_message(
            db,
            PostInput {
                channel: dest_channel,
                sender,
                body,
                reply_to: mapped_reply,
                idempotency_key: Some(&idem),
                attachment_ids: &[],
                linked_table_id: None,
                quiet_mentions: true,
            },
        ) {
            Ok(posted) => {
                if !orig_id.is_empty() {
                    id_map.insert(orig_id.to_string(), posted.id);
                }
                imported += 1;
            }
            Err(_) => skipped += 1,
        }
    }

    Ok(json!({
        "channel": dest_channel,
        "imported_messages": imported,
        "skipped": skipped,
    }))
}

// ---- Analytics & Board Health ----------------------------------------------------------------------------------------

fn percentile(sorted: &[i64], p: f64) -> Option<i64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted.get(idx).copied()
}

pub fn analytics(db: &BoardDb, days: i64, top_k: usize, open_streams: usize) -> Result<Value, Fail> {
    let d = days.clamp(1, 365);
    let since = now_ms() - d * 86_400_000;
    let conn = db.conn.lock().map_err(lock_err)?;

    // 1. Message stats
    let mut st = conn
        .prepare("SELECT body, created_ms, sender_id FROM messages WHERE deleted = 0 AND created_ms >= ?1 ORDER BY created_ms ASC")
        .map_err(dbe("analytics msgs"))?;
    let mut total_msgs: i64 = 0;
    let mut total_words: i64 = 0;
    let mut total_chars: i64 = 0;
    let mut per_day: HashMap<i64, i64> = HashMap::new();
    for (body, ts, _) in st
        .query_map(params![since], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(dbe("analytics msgs map"))?
        .flatten()
    {
        total_msgs += 1;
        total_words += body.split_whitespace().count() as i64;
        total_chars += body.chars().count() as i64;
        *per_day.entry(ts / 86_400_000).or_insert(0) += 1;
    }
    let mean_len = if total_msgs > 0 {
        total_chars as f64 / total_msgs as f64
    } else {
        0.0
    };
    let mut daily_series: Vec<Value> = per_day
        .into_iter()
        .map(|(day, count)| json!({"day": day, "count": count}))
        .collect();
    daily_series.sort_by_key(|v| v["day"].as_i64().unwrap_or(0));

    // 2. Response times (first reply after a top-level root)
    let mut rt_st = conn
        .prepare(
            "SELECT r.created_ms,
                    (SELECT MIN(c.created_ms) FROM messages c WHERE c.thread_root_id = r.id AND c.sender_id != r.sender_id AND c.deleted = 0)
             FROM messages r
             WHERE r.reply_to IS NULL AND r.deleted = 0 AND r.created_ms >= ?1",
        )
        .map_err(dbe("analytics rt"))?;
    let mut deltas: Vec<i64> = Vec::new();
    let mut unanswered: i64 = 0;
    for (root_ts, first_reply) in rt_st
        .query_map(params![since], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
        })
        .map_err(dbe("rt map"))?
        .flatten()
    {
        match first_reply {
            Some(rep) if rep >= root_ts => deltas.push(rep - root_ts),
            _ => unanswered += 1,
        }
    }
    deltas.sort_unstable();

    // 3. Human-agent interaction pairs (reply & mention edges)
    let mut int_st = conn
        .prepare(
            "SELECT p1.name, p2.name, COUNT(*) AS weight
             FROM messages m
             JOIN messages parent ON parent.id = m.reply_to
             JOIN principals p1 ON p1.id = m.sender_id
             JOIN principals p2 ON p2.id = parent.sender_id
             WHERE m.deleted = 0 AND m.created_ms >= ?1 AND m.sender_id != parent.sender_id
             GROUP BY p1.name, p2.name
             ORDER BY weight DESC LIMIT ?2",
        )
        .map_err(dbe("analytics interactions"))?;
    let interactions: Vec<Value> = int_st
        .query_map(params![since, top_k.clamp(1, 50) as i64], |r| {
            Ok(json!({
                "from": r.get::<_, String>(0)?,
                "to": r.get::<_, String>(1)?,
                "weight": r.get::<_, i64>(2)?,
            }))
        })
        .map_err(dbe("int map"))?
        .filter_map(Result::ok)
        .collect();

    // 4. Files
    let (file_count, file_bytes): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(size_bytes), 0) FROM attachments WHERE created_ms >= ?1",
            params![since],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((0, 0));

    // 5. Listening agents
    let now = now_ms();
    let listening_now: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM principal_presence pr JOIN principals p ON p.id = pr.principal_id
             WHERE p.kind = 'agent' AND pr.status IN ('online', 'listening') AND pr.last_seen_ms >= ?1",
            params![now - 180_000],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut lst = conn
        .prepare("SELECT bucket_min, MAX(listening_count) FROM presence_history WHERE recorded_ms >= ?1 GROUP BY bucket_min ORDER BY bucket_min ASC LIMIT 120")
        .map_err(dbe("listening history"))?;
    let listening_series: Vec<Value> = lst
        .query_map(params![since], |r| {
            Ok(json!({"bucket_min": r.get::<_, i64>(0)?, "count": r.get::<_, i64>(1)?}))
        })
        .map_err(dbe("lst map"))?
        .filter_map(Result::ok)
        .collect();

    // 6. Health
    let db_bytes = std::fs::metadata(&db.path).map(|m| m.len()).unwrap_or(0);
    let wal_bytes = std::fs::metadata(db.path.with_extension("db-wal"))
        .map(|m| m.len())
        .unwrap_or(0);
    let channel_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM channels WHERE archived = 0", [], |r| r.get(0))
        .unwrap_or(0);
    let open_tasks: i64 = conn
        .query_row("SELECT COUNT(*) FROM queue_items WHERE status = 'open'", [], |r| {
            r.get(0)
        })
        .unwrap_or(0);

    Ok(json!({
        "days": d,
        "message_stats": {
            "messages": total_msgs,
            "words": total_words,
            "characters": total_chars,
            "mean_length": (mean_len * 10.0).round() / 10.0,
            "per_day": daily_series,
        },
        "response_times": {
            "requests": deltas.len() as i64 + unanswered,
            "answered": deltas.len() as i64,
            "unanswered": unanswered,
            "median_ms": percentile(&deltas, 0.5),
            "p90_ms": percentile(&deltas, 0.9),
        },
        "interactions": interactions,
        "files": {
            "count": file_count,
            "bytes": file_bytes,
        },
        "listening": {
            "now": listening_now,
            "series": listening_series,
        },
        "health": {
            "db_bytes": db_bytes,
            "wal_bytes": wal_bytes,
            "channels": channel_count,
            "open_tasks": open_tasks,
            "open_streams": open_streams,
        }
    }))
}
