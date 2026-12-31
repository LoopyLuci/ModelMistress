//! Core SQLite operations for principals, presence, channels, groups, DMs, docs,
//! messages, threads, edits, reactions, progress, spin-offs, pins, subscriptions, reads & activity.

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

use super::db::BoardDb;
use super::model::*;
use crate::engine::Fail;

fn dbe(ctx: &str) -> impl FnOnce(rusqlite::Error) -> Fail + '_ {
    move |e| Fail::new(500, "db", format!("{ctx}: {e}"))
}

fn lock_err<T>(_: T) -> Fail {
    Fail::new(500, "lock", "board db lock poisoned")
}

// ---- Principals, Avatars, Presence, Trust & Profiles -----------------------------------------------------------------

fn row_to_principal(r: &rusqlite::Row<'_>) -> rusqlite::Result<Principal> {
    let kind_s: String = r.get(3)?;
    let role_s: String = r.get(4)?;
    let has_av: i64 = r.get(10)?;
    let p_status: Option<String> = r.get(11)?;
    let p_text: Option<String> = r.get(12)?;
    let p_seen: Option<i64> = r.get(13)?;
    Ok(Principal {
        id: r.get(0)?,
        name: r.get(1)?,
        display_name: r.get(2)?,
        kind: PrincipalKind::parse(&kind_s).unwrap_or(PrincipalKind::Agent),
        role: Role::parse(&role_s).unwrap_or(Role::Member),
        owner_id: r.get(5)?,
        bio: r.get(6)?,
        avatar_seed: r.get::<_, i64>(7)? as u32,
        suspended: r.get::<_, i64>(8)? != 0,
        created_ms: r.get(9)?,
        has_avatar: has_av != 0,
        presence: p_status.map(|status| Presence {
            status,
            status_text: p_text.unwrap_or_default(),
            last_seen_ms: p_seen.unwrap_or(0),
        }),
    })
}

const PRINCIPAL_SELECT: &str = "
    SELECT p.id, p.name, p.display_name, p.kind, p.role, p.owner_id, p.bio,
           p.avatar_seed, p.suspended, p.created_ms,
           CASE WHEN a.principal_id IS NOT NULL THEN 1 ELSE 0 END AS has_avatar,
           pr.status, pr.status_text, pr.last_seen_ms
    FROM principals p
    LEFT JOIN avatars a ON a.principal_id = p.id
    LEFT JOIN principal_presence pr ON pr.principal_id = p.id
";

pub fn resolve_principal_id(conn: &Connection, id_or_name: &str) -> Result<String, Fail> {
    let key = id_or_name.trim();
    if key.is_empty() {
        return Ok("p_owner".to_string());
    }
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM principals WHERE id = ?1 OR lower(name) = lower(?1)",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(dbe("resolve principal"))?;
    found.ok_or_else(|| Fail::not_found(format!("no principal {id_or_name:?}")))
}

pub fn list_principals(db: &BoardDb, include_suspended: bool) -> Result<Vec<Principal>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let sql = if include_suspended {
        format!("{PRINCIPAL_SELECT} ORDER BY p.kind DESC, p.name ASC")
    } else {
        format!("{PRINCIPAL_SELECT} WHERE p.suspended = 0 ORDER BY p.kind DESC, p.name ASC")
    };
    let mut st = conn.prepare(&sql).map_err(dbe("list principals"))?;
    let rows = st.query_map([], row_to_principal).map_err(dbe("query principals"))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(dbe("principal row"))?);
    }
    Ok(out)
}

pub fn get_principal(db: &BoardDb, id_or_name: &str) -> Result<Principal, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, id_or_name)?;
    let sql = format!("{PRINCIPAL_SELECT} WHERE p.id = ?1");
    conn.query_row(&sql, params![pid], row_to_principal)
        .map_err(dbe("get principal"))
}

pub fn create_principal(
    db: &BoardDb,
    name: &str,
    display_name: Option<&str>,
    kind: PrincipalKind,
    role: Role,
    owner_id: Option<&str>,
    bio: &str,
) -> Result<Principal, Fail> {
    let handle = validate_handle(name, "name")?;
    reject_control_chars(bio, "bio")?;
    let disp = display_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&handle)
        .to_string();
    reject_control_chars(&disp, "display_name")?;
    let id = new_id("p");
    let now = now_ms();
    let seed = seed_for(&handle);
    {
        let conn = db.conn.lock().map_err(lock_err)?;
        let resolved_owner = match owner_id {
            Some(o) if !o.trim().is_empty() => Some(resolve_principal_id(&conn, o)?),
            _ if kind != PrincipalKind::Human => Some("p_owner".to_string()),
            _ => None,
        };
        conn.execute(
            "INSERT INTO principals (id, name, display_name, kind, role, owner_id, bio, avatar_seed, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                id,
                handle,
                disp,
                kind.as_str(),
                role.as_str(),
                resolved_owner,
                bio.trim(),
                seed,
                now
            ],
        )
        .map_err(|e| Fail::invalid(format!("cannot create principal {handle:?}: {e}")))?;
    }
    get_principal(db, &id)
}

pub fn update_principal(
    db: &BoardDb,
    id_or_name: &str,
    new_name: Option<&str>,
    display_name: Option<&str>,
    bio: Option<&str>,
    role: Option<Role>,
) -> Result<Principal, Fail> {
    let pid = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let pid = resolve_principal_id(&conn, id_or_name)?;
        if let Some(n) = new_name {
            let clean = validate_handle(n, "name")?;
            let old: String = conn
                .query_row("SELECT name FROM principals WHERE id = ?1", params![pid], |r| r.get(0))
                .map_err(dbe("old name"))?;
            if old != clean {
                conn.execute(
                    "INSERT INTO former_names (principal_id, old_name, changed_ms) VALUES (?1, ?2, ?3)",
                    params![pid, old, now_ms()],
                )
                .map_err(dbe("former name"))?;
                conn.execute("UPDATE principals SET name = ?1 WHERE id = ?2", params![clean, pid])
                    .map_err(|e| Fail::invalid(format!("rename failed: {e}")))?;
            }
        }
        if let Some(d) = display_name {
            reject_control_chars(d, "display_name")?;
            conn.execute(
                "UPDATE principals SET display_name = ?1 WHERE id = ?2",
                params![d.trim(), pid],
            )
            .map_err(dbe("update display_name"))?;
        }
        if let Some(b) = bio {
            reject_control_chars(b, "bio")?;
            conn.execute("UPDATE principals SET bio = ?1 WHERE id = ?2", params![b.trim(), pid])
                .map_err(dbe("update bio"))?;
        }
        if let Some(r) = role {
            conn.execute(
                "UPDATE principals SET role = ?1 WHERE id = ?2",
                params![r.as_str(), pid],
            )
            .map_err(dbe("update role"))?;
        }
        pid
    };
    get_principal(db, &pid)
}

pub fn set_suspended(db: &BoardDb, id_or_name: &str, suspended: bool) -> Result<Principal, Fail> {
    let pid = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let pid = resolve_principal_id(&conn, id_or_name)?;
        if pid == "p_owner" && suspended {
            return Err(Fail::invalid("cannot suspend the hub owner"));
        }
        conn.execute(
            "UPDATE principals SET suspended = ?1 WHERE id = ?2",
            params![i32::from(suspended), pid],
        )
        .map_err(dbe("set suspended"))?;
        pid
    };
    get_principal(db, &pid)
}

pub fn set_avatar_pattern(db: &BoardDb, id_or_name: &str, seed: u32) -> Result<Principal, Fail> {
    let pid = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let pid = resolve_principal_id(&conn, id_or_name)?;
        conn.execute("DELETE FROM avatars WHERE principal_id = ?1", params![pid])
            .map_err(dbe("delete avatar"))?;
        conn.execute(
            "UPDATE principals SET avatar_seed = ?1 WHERE id = ?2",
            params![i64::from(seed), pid],
        )
        .map_err(dbe("set seed"))?;
        pid
    };
    get_principal(db, &pid)
}

pub fn set_avatar(db: &BoardDb, id_or_name: &str, bytes: &[u8]) -> Result<String, Fail> {
    let mime = sniff_safe_image_mime(bytes)?;
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, id_or_name)?;
    conn.execute(
        "INSERT INTO avatars (principal_id, mime_type, data, updated_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(principal_id) DO UPDATE SET mime_type = excluded.mime_type, data = excluded.data, updated_ms = excluded.updated_ms",
        params![pid, mime, bytes, now_ms()],
    )
    .map_err(dbe("save avatar"))?;
    Ok(mime.to_string())
}

pub fn get_avatar(db: &BoardDb, id_or_name: &str) -> Result<(String, Vec<u8>), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, id_or_name)?;
    conn.query_row(
        "SELECT mime_type, data FROM avatars WHERE principal_id = ?1",
        params![pid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
    .map_err(dbe("get avatar"))?
    .ok_or_else(|| Fail::not_found("no uploaded avatar"))
}

pub fn delete_avatar(db: &BoardDb, id_or_name: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, id_or_name)?;
    conn.execute("DELETE FROM avatars WHERE principal_id = ?1", params![pid])
        .map_err(dbe("delete avatar"))?;
    Ok(())
}

pub fn update_presence(db: &BoardDb, id_or_name: &str, status: &str, status_text: &str) -> Result<Presence, Fail> {
    let st = match status.trim().to_lowercase().as_str() {
        "online" | "listening" | "idle" | "offline" => status.trim().to_lowercase(),
        other => return Err(Fail::invalid(format!("unknown presence status {other:?}"))),
    };
    reject_control_chars(status_text, "status_text")?;
    let now = now_ms();
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, id_or_name)?;
    conn.execute(
        "INSERT INTO principal_presence (principal_id, status, status_text, last_seen_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(principal_id) DO UPDATE SET status = excluded.status, status_text = excluded.status_text, last_seen_ms = excluded.last_seen_ms",
        params![pid, st, status_text.trim(), now],
    )
    .map_err(dbe("update presence"))?;

    // Sample minute-bucketed listening history
    let bucket = now / 60_000;
    let listening_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM principal_presence pr
             JOIN principals p ON p.id = pr.principal_id
             WHERE p.kind = 'agent' AND pr.status IN ('online', 'listening') AND pr.last_seen_ms >= ?1",
            params![now - 180_000],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let _ = conn.execute(
        "INSERT INTO presence_history (bucket_min, listening_count, recorded_ms) VALUES (?1, ?2, ?3)",
        params![bucket, listening_count, now],
    );

    Ok(Presence {
        status: st,
        status_text: status_text.trim().to_string(),
        last_seen_ms: now,
    })
}

pub fn principal_profile(db: &BoardDb, id_or_name: &str) -> Result<Value, Fail> {
    let p = get_principal(db, id_or_name)?;
    let conn = db.conn.lock().map_err(lock_err)?;
    let (total, first_ms, last_ms): (i64, Option<i64>, Option<i64>) = conn
        .query_row(
            "SELECT COUNT(*), MIN(created_ms), MAX(created_ms) FROM messages WHERE sender_id = ?1 AND deleted = 0",
            params![p.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(dbe("profile totals"))?;

    let mut st = conn
        .prepare(
            "SELECT c.id, c.name, COUNT(*) AS cnt FROM messages m
             JOIN channels c ON c.id = m.channel_id
             WHERE m.sender_id = ?1 AND m.deleted = 0
             GROUP BY c.id, c.name ORDER BY cnt DESC LIMIT 20",
        )
        .map_err(dbe("profile channels"))?;
    let per_channel: Vec<Value> = st
        .query_map(params![p.id], |r| {
            Ok(json!({
                "channel_id": r.get::<_, String>(0)?,
                "channel_name": r.get::<_, String>(1)?,
                "count": r.get::<_, i64>(2)?
            }))
        })
        .map_err(dbe("profile ch map"))?
        .filter_map(Result::ok)
        .collect();

    let mut st2 = conn
        .prepare("SELECT id, name, display_name FROM principals WHERE owner_id = ?1 ORDER BY name ASC")
        .map_err(dbe("owned agents"))?;
    let agents: Vec<Value> = st2
        .query_map(params![p.id], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "display_name": r.get::<_, String>(2)?
            }))
        })
        .map_err(dbe("owned map"))?
        .filter_map(Result::ok)
        .collect();

    let mut st3 = conn
        .prepare(
            "SELECT old_name, changed_ms FROM former_names WHERE principal_id = ?1 ORDER BY changed_ms DESC LIMIT 10",
        )
        .map_err(dbe("former names"))?;
    let former_names: Vec<Value> = st3
        .query_map(params![p.id], |r| {
            Ok(json!({"name": r.get::<_, String>(0)?, "changed_ms": r.get::<_, i64>(1)?}))
        })
        .map_err(dbe("former map"))?
        .filter_map(Result::ok)
        .collect();

    let since = now_ms() - 14 * 86_400_000;
    let mut st4 = conn
        .prepare(
            "SELECT (created_ms / 86400000) AS day, COUNT(*) FROM messages
             WHERE sender_id = ?1 AND deleted = 0 AND created_ms >= ?2
             GROUP BY day ORDER BY day ASC",
        )
        .map_err(dbe("per day"))?;
    let per_day: Vec<Value> = st4
        .query_map(params![p.id, since], |r| {
            Ok(json!({"day": r.get::<_, i64>(0)?, "count": r.get::<_, i64>(1)?}))
        })
        .map_err(dbe("day map"))?
        .filter_map(Result::ok)
        .collect();

    Ok(json!({
        "principal": p,
        "total_messages": total,
        "first_message_ms": first_ms,
        "last_message_ms": last_ms,
        "per_channel": per_channel,
        "per_day": per_day,
        "agents": agents,
        "former_names": former_names,
    }))
}

pub fn set_ping_trust(db: &BoardDb, principal: &str, trust: PingTrust) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    conn.execute(
        "UPDATE principals SET ping_trust = ?1 WHERE id = ?2",
        params![trust.as_str(), pid],
    )
    .map_err(dbe("ping_trust"))?;
    Ok(json!({"principal_id": pid, "ping_trust": trust.as_str()}))
}

pub fn set_trusted_user(db: &BoardDb, principal: &str, trusted: &str, allow: bool) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let tid = resolve_principal_id(&conn, trusted)?;
    if allow {
        conn.execute(
            "INSERT OR IGNORE INTO trusted_users (principal_id, trusted_id, created_ms) VALUES (?1, ?2, ?3)",
            params![pid, tid, now_ms()],
        )
        .map_err(dbe("add trusted"))?;
    } else {
        conn.execute(
            "DELETE FROM trusted_users WHERE principal_id = ?1 AND trusted_id = ?2",
            params![pid, tid],
        )
        .map_err(dbe("del trusted"))?;
    }
    Ok(json!({"principal_id": pid, "trusted_id": tid, "trusted": allow}))
}

// ---- Channels, Groups, DMs & Living Docs -----------------------------------------------------------------------------

pub fn list_channel_groups(db: &BoardDb) -> Result<Vec<ChannelGroup>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare("SELECT id, name, position, created_ms FROM channel_groups ORDER BY position ASC, name ASC")
        .map_err(dbe("list groups"))?;
    let rows = st
        .query_map([], |r| {
            Ok(ChannelGroup {
                id: r.get(0)?,
                name: r.get(1)?,
                position: r.get(2)?,
                created_ms: r.get(3)?,
            })
        })
        .map_err(dbe("query groups"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("group row"))?);
    }
    Ok(out)
}

pub fn create_channel_group(db: &BoardDb, name: &str, position: Option<i64>) -> Result<ChannelGroup, Fail> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(Fail::invalid("group name must be 1..=64 characters"));
    }
    reject_control_chars(trimmed, "name")?;
    let id = new_id("grp");
    let now = now_ms();
    let conn = db.conn.lock().map_err(lock_err)?;
    let pos = match position {
        Some(p) => p,
        None => conn
            .query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM channel_groups", [], |r| {
                r.get(0)
            })
            .unwrap_or(0),
    };
    conn.execute(
        "INSERT INTO channel_groups (id, name, position, created_ms) VALUES (?1, ?2, ?3, ?4)",
        params![id, trimmed, pos, now],
    )
    .map_err(|e| Fail::invalid(format!("cannot create group {trimmed:?}: {e}")))?;
    Ok(ChannelGroup {
        id,
        name: trimmed.to_string(),
        position: pos,
        created_ms: now,
    })
}

pub fn move_channel_to_group(db: &BoardDb, channel_id: &str, group_id: Option<&str>) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel_id)?;
    conn.execute(
        "UPDATE channels SET group_id = ?1 WHERE id = ?2",
        params![group_id, cid],
    )
    .map_err(dbe("move channel group"))?;
    Ok(())
}

pub fn resolve_channel_id(conn: &Connection, id_or_name: &str) -> Result<String, Fail> {
    let key = id_or_name.trim().trim_start_matches('#');
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM channels WHERE id = ?1 OR lower(name) = lower(?1)",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(dbe("resolve channel"))?;
    found.ok_or_else(|| Fail::not_found(format!("no channel {id_or_name:?}")))
}

pub fn list_channels(db: &BoardDb, viewer: &str, include_archived: bool) -> Result<Vec<Channel>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let vid = resolve_principal_id(&conn, viewer)?;
    let sql = if include_archived {
        "SELECT c.id, c.name, c.description, c.is_dm, c.is_private, c.archived, c.posting_mode,
                c.group_id, c.creator_id, c.created_ms, c.last_seq,
                COALESCE(cr.last_read_seq, 0),
                COALESCE(cm.hidden, 0)
         FROM channels c
         LEFT JOIN channel_reads cr ON cr.channel_id = c.id AND cr.principal_id = ?1
         LEFT JOIN channel_members cm ON cm.channel_id = c.id AND cm.principal_id = ?1
         ORDER BY c.is_dm ASC, c.name ASC"
    } else {
        "SELECT c.id, c.name, c.description, c.is_dm, c.is_private, c.archived, c.posting_mode,
                c.group_id, c.creator_id, c.created_ms, c.last_seq,
                COALESCE(cr.last_read_seq, 0),
                COALESCE(cm.hidden, 0)
         FROM channels c
         LEFT JOIN channel_reads cr ON cr.channel_id = c.id AND cr.principal_id = ?1
         LEFT JOIN channel_members cm ON cm.channel_id = c.id AND cm.principal_id = ?1
         WHERE c.archived = 0
         ORDER BY c.is_dm ASC, c.name ASC"
    };
    let mut st = conn.prepare(sql).map_err(dbe("list channels"))?;
    let rows = st
        .query_map(params![vid], |r| {
            let last_seq: i64 = r.get(10)?;
            let last_read: i64 = r.get(11)?;
            let mode_s: String = r.get(6)?;
            Ok(Channel {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                is_dm: r.get::<_, i64>(3)? != 0,
                is_private: r.get::<_, i64>(4)? != 0,
                archived: r.get::<_, i64>(5)? != 0,
                posting_mode: PostingMode::parse(&mode_s).unwrap_or_default(),
                group_id: r.get(7)?,
                creator_id: r.get(8)?,
                created_ms: r.get(9)?,
                last_seq,
                unread_count: (last_seq - last_read).max(0),
                dm_participants: Vec::new(),
                dm_hidden: r.get::<_, i64>(12)? != 0,
            })
        })
        .map_err(dbe("query channels"))?;
    let mut out = Vec::new();
    for row in rows {
        let mut ch = row.map_err(dbe("channel row"))?;
        if ch.is_dm {
            let mut mst = conn
                .prepare("SELECT p.name FROM channel_members cm JOIN principals p ON p.id = cm.principal_id WHERE cm.channel_id = ?1 ORDER BY p.name ASC")
                .map_err(dbe("dm members"))?;
            ch.dm_participants = mst
                .query_map(params![ch.id], |r| r.get(0))
                .map_err(dbe("dm map"))?
                .filter_map(Result::ok)
                .collect();
        }
        out.push(ch);
    }
    Ok(out)
}

pub fn create_channel(
    db: &BoardDb,
    name: &str,
    description: &str,
    is_private: bool,
    posting_mode: PostingMode,
    group_id: Option<&str>,
    creator: &str,
) -> Result<Channel, Fail> {
    let clean = validate_handle(name, "channel name")?;
    reject_control_chars(description, "description")?;
    let id = new_id("ch");
    let now = now_ms();
    {
        let conn = db.conn.lock().map_err(lock_err)?;
        let cid = resolve_principal_id(&conn, creator)?;
        let grp = group_id.unwrap_or("grp_workspace");
        conn.execute(
            "INSERT INTO channels (id, name, description, is_dm, is_private, archived, posting_mode, group_id, creator_id, created_ms)
             VALUES (?1, ?2, ?3, 0, ?4, 0, ?5, ?6, ?7, ?8)",
            params![id, clean, description.trim(), i32::from(is_private), posting_mode.as_str(), grp, cid, now],
        )
        .map_err(|e| Fail::invalid(format!("cannot create channel {clean:?}: {e}")))?;
        conn.execute(
            "INSERT OR IGNORE INTO channel_members (channel_id, principal_id, added_by, added_ms) VALUES (?1, ?2, ?2, ?3)",
            params![id, cid, now],
        )
        .map_err(dbe("add creator member"))?;
    }
    list_channels(db, creator, true)?
        .into_iter()
        .find(|c| c.id == id)
        .ok_or_else(|| Fail::not_found("created channel missing"))
}

pub fn update_channel(
    db: &BoardDb,
    channel: &str,
    name: Option<&str>,
    description: Option<&str>,
    archived: Option<bool>,
    posting_mode: Option<PostingMode>,
) -> Result<Channel, Fail> {
    let cid = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let cid = resolve_channel_id(&conn, channel)?;
        if let Some(n) = name {
            let clean = validate_handle(n, "channel name")?;
            conn.execute("UPDATE channels SET name = ?1 WHERE id = ?2", params![clean, cid])
                .map_err(|e| Fail::invalid(format!("rename channel failed: {e}")))?;
        }
        if let Some(d) = description {
            reject_control_chars(d, "description")?;
            conn.execute(
                "UPDATE channels SET description = ?1 WHERE id = ?2",
                params![d.trim(), cid],
            )
            .map_err(dbe("update desc"))?;
        }
        if let Some(a) = archived {
            conn.execute(
                "UPDATE channels SET archived = ?1 WHERE id = ?2",
                params![i32::from(a), cid],
            )
            .map_err(dbe("archive channel"))?;
        }
        if let Some(pm) = posting_mode {
            conn.execute(
                "UPDATE channels SET posting_mode = ?1 WHERE id = ?2",
                params![pm.as_str(), cid],
            )
            .map_err(dbe("posting mode"))?;
        }
        cid
    };
    list_channels(db, "p_owner", true)?
        .into_iter()
        .find(|c| c.id == cid)
        .ok_or_else(|| Fail::not_found("channel missing"))
}

pub fn channel_info(db: &BoardDb, channel: &str) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let ch = list_channels_inner_one(&conn, &cid)?;
    let msg_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE channel_id = ?1 AND deleted = 0",
            params![cid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let thread_count: i64 = conn
        .query_row(
            "SELECT COUNT(DISTINCT thread_root_id) FROM messages WHERE channel_id = ?1 AND thread_root_id IS NOT NULL AND deleted = 0",
            params![cid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let mut mst = conn
        .prepare(
            "SELECT p.id, p.name, p.display_name, p.kind, p.role, p.avatar_seed
             FROM channel_members cm JOIN principals p ON p.id = cm.principal_id
             WHERE cm.channel_id = ?1 ORDER BY p.name ASC",
        )
        .map_err(dbe("channel members"))?;
    let members: Vec<Value> = mst
        .query_map(params![cid], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "display_name": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "role": r.get::<_, String>(4)?,
                "avatar_seed": r.get::<_, i64>(5)?,
            }))
        })
        .map_err(dbe("members map"))?
        .filter_map(Result::ok)
        .collect();
    let mut dst = conn
        .prepare("SELECT p.id, p.name, p.display_name FROM dm_agents da JOIN principals p ON p.id = da.agent_id WHERE da.channel_id = ?1")
        .map_err(dbe("dm agents"))?;
    let dm_agents: Vec<Value> = dst
        .query_map(params![cid], |r| {
            Ok(json!({"id": r.get::<_, String>(0)?, "name": r.get::<_, String>(1)?, "display_name": r.get::<_, String>(2)?}))
        })
        .map_err(dbe("dm agents map"))?
        .filter_map(Result::ok)
        .collect();

    Ok(json!({
        "channel": ch,
        "message_count": msg_count,
        "thread_count": thread_count,
        "members": members,
        "dm_agents": dm_agents,
    }))
}

fn list_channels_inner_one(conn: &Connection, cid: &str) -> Result<Channel, Fail> {
    conn.query_row(
        "SELECT id, name, description, is_dm, is_private, archived, posting_mode, group_id, creator_id, created_ms, last_seq
         FROM channels WHERE id = ?1",
        params![cid],
        |r| {
            let mode_s: String = r.get(6)?;
            Ok(Channel {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                is_dm: r.get::<_, i64>(3)? != 0,
                is_private: r.get::<_, i64>(4)? != 0,
                archived: r.get::<_, i64>(5)? != 0,
                posting_mode: PostingMode::parse(&mode_s).unwrap_or_default(),
                group_id: r.get(7)?,
                creator_id: r.get(8)?,
                created_ms: r.get(9)?,
                last_seq: r.get(10)?,
                unread_count: 0,
                dm_participants: Vec::new(),
                dm_hidden: false,
            })
        },
    )
    .map_err(dbe("channel one"))
}

pub fn set_channel_member(db: &BoardDb, channel: &str, principal: &str, add: bool, actor: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let aid = resolve_principal_id(&conn, actor)?;
    if add {
        conn.execute(
            "INSERT OR IGNORE INTO channel_members (channel_id, principal_id, added_by, added_ms) VALUES (?1, ?2, ?3, ?4)",
            params![cid, pid, aid, now_ms()],
        )
        .map_err(dbe("add member"))?;
    } else {
        conn.execute(
            "DELETE FROM channel_members WHERE channel_id = ?1 AND principal_id = ?2",
            params![cid, pid],
        )
        .map_err(dbe("remove member"))?;
    }
    Ok(())
}

pub fn open_dm(db: &BoardDb, me: &str, with: &str) -> Result<Channel, Fail> {
    let cid = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let a = resolve_principal_id(&conn, me)?;
        let b = resolve_principal_id(&conn, with)?;
        let (p1, p2) = if a <= b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        };
        let dm_name = format!("dm-{}-{}", p1.trim_start_matches("p_"), p2.trim_start_matches("p_"));
        if let Some(existing) = conn
            .query_row(
                "SELECT id FROM channels WHERE name = ?1 AND is_dm = 1",
                params![dm_name],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(dbe("find dm"))?
        {
            conn.execute(
                "UPDATE channel_members SET hidden = 0 WHERE channel_id = ?1 AND principal_id = ?2",
                params![existing, a],
            )
            .map_err(dbe("unhide dm"))?;
            existing
        } else {
            let id = new_id("dm");
            let now = now_ms();
            conn.execute(
                "INSERT INTO channels (id, name, description, is_dm, is_private, archived, posting_mode, group_id, creator_id, created_ms)
                 VALUES (?1, ?2, 'Direct message', 1, 1, 0, 'normal', NULL, ?3, ?4)",
                params![id, dm_name, a, now],
            )
            .map_err(dbe("create dm"))?;
            for pid in [&a, &b] {
                conn.execute(
                    "INSERT OR IGNORE INTO channel_members (channel_id, principal_id, added_by, added_ms) VALUES (?1, ?2, ?3, ?4)",
                    params![id, pid, a, now],
                )
                .map_err(dbe("add dm member"))?;
            }
            id
        }
    };
    list_channels(db, me, true)?
        .into_iter()
        .find(|c| c.id == cid)
        .ok_or_else(|| Fail::not_found("dm missing"))
}

pub fn set_dm_hidden(db: &BoardDb, channel: &str, principal: &str, hidden: bool) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let pid = resolve_principal_id(&conn, principal)?;
    conn.execute(
        "UPDATE channel_members SET hidden = ?1 WHERE channel_id = ?2 AND principal_id = ?3",
        params![i32::from(hidden), cid, pid],
    )
    .map_err(dbe("set dm hidden"))?;
    Ok(())
}

pub fn set_dm_agent(db: &BoardDb, channel: &str, agent: &str, add: bool, actor: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let ag = resolve_principal_id(&conn, agent)?;
    let ac = resolve_principal_id(&conn, actor)?;
    if add {
        conn.execute(
            "INSERT OR IGNORE INTO dm_agents (channel_id, agent_id, added_by, added_ms) VALUES (?1, ?2, ?3, ?4)",
            params![cid, ag, ac, now_ms()],
        )
        .map_err(dbe("add dm agent"))?;
        conn.execute(
            "INSERT OR IGNORE INTO channel_members (channel_id, principal_id, added_by, added_ms) VALUES (?1, ?2, ?3, ?4)",
            params![cid, ag, ac, now_ms()],
        )
        .map_err(dbe("add dm agent member"))?;
    } else {
        conn.execute(
            "DELETE FROM dm_agents WHERE channel_id = ?1 AND agent_id = ?2",
            params![cid, ag],
        )
        .map_err(dbe("remove dm agent"))?;
    }
    Ok(())
}

pub fn get_channel_doc(db: &BoardDb, channel: &str, version: Option<i64>) -> Result<Option<ChannelDoc>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let row = match version {
        Some(v) => conn
            .query_row(
                "SELECT channel_id, version, body, updated_by, updated_ms FROM channel_doc_versions WHERE channel_id = ?1 AND version = ?2",
                params![cid, v],
                |r| {
                    Ok(ChannelDoc {
                        channel_id: r.get(0)?,
                        version: r.get(1)?,
                        body: r.get(2)?,
                        updated_by: r.get(3)?,
                        updated_ms: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(dbe("get doc version"))?,
        None => conn
            .query_row(
                "SELECT channel_id, version, body, updated_by, updated_ms FROM channel_doc_versions WHERE channel_id = ?1 ORDER BY version DESC LIMIT 1",
                params![cid],
                |r| {
                    Ok(ChannelDoc {
                        channel_id: r.get(0)?,
                        version: r.get(1)?,
                        body: r.get(2)?,
                        updated_by: r.get(3)?,
                        updated_ms: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(dbe("get latest doc"))?,
    };
    Ok(row)
}

pub fn put_channel_doc(db: &BoardDb, channel: &str, body: &str, editor: &str) -> Result<ChannelDoc, Fail> {
    reject_control_chars(body, "doc body")?;
    if body.len() > MAX_DOC_BYTES {
        return Err(Fail::invalid("channel doc exceeds 256 KiB"));
    }
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let eid = resolve_principal_id(&conn, editor)?;
    let next_ver: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM channel_doc_versions WHERE channel_id = ?1",
            params![cid],
            |r| r.get(0),
        )
        .unwrap_or(1);
    let now = now_ms();
    conn.execute(
        "INSERT INTO channel_doc_versions (channel_id, version, body, updated_by, updated_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![cid, next_ver, body, eid, now],
    )
    .map_err(dbe("put doc"))?;
    Ok(ChannelDoc {
        channel_id: cid,
        version: next_ver,
        body: body.to_string(),
        updated_by: eid,
        updated_ms: now,
    })
}

pub fn list_channel_doc_versions(db: &BoardDb, channel: &str) -> Result<Vec<Value>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let mut st = conn
        .prepare("SELECT version, updated_by, updated_ms, length(body) FROM channel_doc_versions WHERE channel_id = ?1 ORDER BY version DESC LIMIT 50")
        .map_err(dbe("doc versions"))?;
    let items: Vec<Value> = st
        .query_map(params![cid], |r| {
            Ok(json!({
                "version": r.get::<_, i64>(0)?,
                "updated_by": r.get::<_, String>(1)?,
                "updated_ms": r.get::<_, i64>(2)?,
                "bytes": r.get::<_, i64>(3)?,
            }))
        })
        .map_err(dbe("doc versions map"))?
        .filter_map(Result::ok)
        .collect();
    Ok(items)
}

// ---- Messages, Threads, Edits, Reactions, Progress & Spin-offs -------------------------------------------------------

pub struct PostInput<'a> {
    pub channel: &'a str,
    pub sender: &'a str,
    pub body: &'a str,
    pub reply_to: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub attachment_ids: &'a [String],
    pub linked_table_id: Option<&'a str>,
    pub quiet_mentions: bool,
}

pub fn post_message(db: &BoardDb, input: PostInput<'_>) -> Result<Message, Fail> {
    let body = validate_body(input.body)?;
    let msg_id = {
        let mut conn = db.conn.lock().map_err(lock_err)?;
        let cid = resolve_channel_id(&conn, input.channel)?;
        let sid = resolve_principal_id(&conn, input.sender)?;

        // Check channel archived & posting_mode
        let (archived, mode_s): (i64, String) = conn
            .query_row(
                "SELECT archived, posting_mode FROM channels WHERE id = ?1",
                params![cid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(dbe("check channel"))?;
        if archived != 0 {
            return Err(Fail::invalid("channel is archived; new posts are refused"));
        }
        let (skind_s, srole_s, suspended): (String, String, i64) = conn
            .query_row(
                "SELECT kind, role, suspended FROM principals WHERE id = ?1",
                params![sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(dbe("check sender"))?;
        if suspended != 0 {
            return Err(Fail::new(403, "suspended", "suspended principals cannot post"));
        }
        let skind = PrincipalKind::parse(&skind_s).unwrap_or(PrincipalKind::Agent);
        let srole = Role::parse(&srole_s).unwrap_or(Role::Member);
        match PostingMode::parse(&mode_s).unwrap_or_default() {
            PostingMode::Normal => {}
            PostingMode::HumanOnly if skind != PrincipalKind::Human => {
                return Err(Fail::new(403, "posting_mode", "channel is human_only"));
            }
            PostingMode::AdminOnly if srole != Role::Admin => {
                return Err(Fail::new(403, "posting_mode", "channel is admin_only"));
            }
            PostingMode::AgentOnly if skind != PrincipalKind::Agent => {
                return Err(Fail::new(403, "posting_mode", "channel is agent_only"));
            }
            _ => {}
        }

        // Idempotency check
        if let Some(ik) = input.idempotency_key.filter(|s| !s.trim().is_empty()) {
            if let Some(existing) = conn
                .query_row(
                    "SELECT id FROM messages WHERE channel_id = ?1 AND idempotency_key = ?2",
                    params![cid, ik],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(dbe("idem check"))?
            {
                return load_message_by_id(&conn, &existing, "p_owner");
            }
        }

        // Resolve reply_to -> thread_root_id
        let (reply_to_id, thread_root_id) = match input.reply_to.filter(|s| !s.trim().is_empty()) {
            Some(rt) => {
                let (parent_ch, parent_root): (String, Option<String>) = conn
                    .query_row(
                        "SELECT channel_id, thread_root_id FROM messages WHERE id = ?1",
                        params![rt],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(dbe("resolve reply_to"))?
                    .ok_or_else(|| Fail::not_found(format!("no message {rt:?} to reply to")))?;
                if parent_ch != cid {
                    return Err(Fail::invalid("reply_to message belongs to a different channel"));
                }
                let root = parent_root.unwrap_or_else(|| rt.to_string());
                (Some(rt.to_string()), Some(root))
            }
            None => (None, None),
        };

        let tx = conn.transaction().map_err(dbe("begin post tx"))?;
        tx.execute(
            "UPDATE channels SET last_seq = last_seq + 1 WHERE id = ?1",
            params![cid],
        )
        .map_err(dbe("bump seq"))?;
        let seq: i64 = tx
            .query_row("SELECT last_seq FROM channels WHERE id = ?1", params![cid], |r| {
                r.get(0)
            })
            .map_err(dbe("read seq"))?;

        let mid = new_id("msg");
        let now = now_ms();
        tx.execute(
            "INSERT INTO messages (id, channel_id, seq, sender_id, body, reply_to, thread_root_id, idempotency_key, linked_table_id, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                mid,
                cid,
                seq,
                sid,
                body,
                reply_to_id,
                thread_root_id,
                input.idempotency_key.filter(|s| !s.trim().is_empty()),
                input.linked_table_id,
                now
            ],
        )
        .map_err(dbe("insert message"))?;

        tx.execute(
            "INSERT INTO messages_fts (message_id, channel_id, body) VALUES (?1, ?2, ?3)",
            params![mid, cid, body],
        )
        .map_err(dbe("insert fts"))?;

        // Auto-subscribe sender to the thread
        let sub_root = thread_root_id.as_deref().unwrap_or(&mid);
        let _ = tx.execute(
            "INSERT OR IGNORE INTO thread_subscriptions (principal_id, thread_root_id, mode, updated_ms) VALUES (?1, ?2, 'follow', ?3)",
            params![sid, sub_root, now],
        );

        // Bind attachments
        for aid in input.attachment_ids {
            tx.execute(
                "UPDATE attachments SET message_id = ?1 WHERE id = ?2 AND channel_id = ?3",
                params![mid, aid, cid],
            )
            .map_err(dbe("bind attachment"))?;
        }

        // Extract and store mentions (respecting ping_trust)
        for handle in extract_mentions(&body) {
            if let Some((mentioned_id, trust_s)) = tx
                .query_row(
                    "SELECT id, ping_trust FROM principals WHERE lower(name) = ?1",
                    params![handle],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(dbe("lookup mention"))?
            {
                let mut quiet = input.quiet_mentions;
                if !quiet {
                    match PingTrust::parse(&trust_s).unwrap_or_default() {
                        PingTrust::None => quiet = true,
                        PingTrust::TrustedOnly => {
                            let is_trusted: i64 = tx
                                .query_row(
                                    "SELECT COUNT(*) FROM trusted_users WHERE principal_id = ?1 AND trusted_id = ?2",
                                    params![mentioned_id, sid],
                                    |r| r.get(0),
                                )
                                .unwrap_or(0);
                            if is_trusted == 0 && mentioned_id != sid {
                                quiet = true;
                            }
                        }
                        PingTrust::All => {}
                    }
                }
                let _ = tx.execute(
                    "INSERT OR IGNORE INTO message_mentions (message_id, mentioned_id, quiet) VALUES (?1, ?2, ?3)",
                    params![mid, mentioned_id, i32::from(quiet)],
                );
            }
        }

        tx.commit().map_err(dbe("commit post"))?;
        mid
    };

    let conn = db.conn.lock().map_err(lock_err)?;
    load_message_by_id(&conn, &msg_id, "p_owner")
}

pub fn load_message_by_id(conn: &Connection, msg_id: &str, viewer_id: &str) -> Result<Message, Fail> {
    let mut m: Message = conn
        .query_row(
            "SELECT m.id, m.channel_id, m.seq, m.sender_id, p.name, p.display_name, p.kind, p.avatar_seed,
                    m.body, m.reply_to, m.thread_root_id, m.linked_table_id, m.created_ms, m.edited_ms, m.deleted,
                    so.title, so.source_message_id, so.source_channel_id,
                    CASE WHEN mp.message_id IS NOT NULL THEN 1 ELSE 0 END,
                    CASE WHEN ptp.thread_root_id IS NOT NULL THEN 1 ELSE 0 END
             FROM messages m
             JOIN principals p ON p.id = m.sender_id
             LEFT JOIN spin_offs so ON so.child_message_id = m.id
             LEFT JOIN message_pins mp ON mp.channel_id = m.channel_id AND mp.message_id = m.id
             LEFT JOIN personal_thread_pins ptp ON ptp.principal_id = ?2 AND ptp.thread_root_id = m.id
             WHERE m.id = ?1",
            params![msg_id, viewer_id],
            |r| {
                let kind_s: String = r.get(6)?;
                let so_src_msg: Option<String> = r.get(16)?;
                let so_src_ch: Option<String> = r.get(17)?;
                let spun_off_from = match (so_src_msg, so_src_ch) {
                    (Some(sm), Some(sc)) => Some(SpinOffOrigin {
                        source_message_id: sm,
                        source_channel_id: sc,
                        parent_title: String::new(),
                    }),
                    _ => None,
                };
                Ok(Message {
                    id: r.get(0)?,
                    channel_id: r.get(1)?,
                    seq: r.get(2)?,
                    sender_id: r.get(3)?,
                    sender_name: r.get(4)?,
                    sender_display_name: r.get(5)?,
                    sender_kind: PrincipalKind::parse(&kind_s).unwrap_or(PrincipalKind::Agent),
                    sender_avatar_seed: r.get::<_, i64>(7)? as u32,
                    body: r.get(8)?,
                    reply_to: r.get(9)?,
                    thread_root_id: r.get(10)?,
                    linked_table_id: r.get(11)?,
                    created_ms: r.get(12)?,
                    edited_ms: r.get(13)?,
                    deleted: r.get::<_, i64>(14)? != 0,
                    spin_off_title: r.get(15)?,
                    spun_off_from,
                    pinned: r.get::<_, i64>(18)? != 0,
                    personal_pinned: r.get::<_, i64>(19)? != 0,
                    mentions: Vec::new(),
                    reactions: Vec::new(),
                    attachments: Vec::new(),
                    replies: None,
                    progress: None,
                })
            },
        )
        .optional()
        .map_err(dbe("load message"))?
        .ok_or_else(|| Fail::not_found(format!("no such message {msg_id:?}")))?;

    if m.deleted {
        m.body = "[deleted]".to_string();
    }

    if let Some(ref mut origin) = m.spun_off_from {
        if let Ok(parent_body) = conn.query_row(
            "SELECT body FROM messages WHERE id = ?1",
            params![origin.source_message_id],
            |r| r.get::<_, String>(0),
        ) {
            origin.parent_title = parent_body
                .lines()
                .next()
                .unwrap_or("Parent thread")
                .chars()
                .take(120)
                .collect();
        }
    }

    // Mentions
    let mut mst = conn
        .prepare("SELECT p.name FROM message_mentions mm JOIN principals p ON p.id = mm.mentioned_id WHERE mm.message_id = ?1")
        .map_err(dbe("load mentions"))?;
    m.mentions = mst
        .query_map(params![m.id], |r| r.get(0))
        .map_err(dbe("mentions map"))?
        .filter_map(Result::ok)
        .collect();

    // Reactions
    let mut rst = conn
        .prepare("SELECT mr.emoji, p.name FROM message_reactions mr JOIN principals p ON p.id = mr.principal_id WHERE mr.message_id = ?1 ORDER BY mr.created_ms ASC")
        .map_err(dbe("load reactions"))?;
    let mut by_emoji: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for pair in rst
        .query_map(params![m.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .map_err(dbe("reactions map"))?
        .flatten()
    {
        by_emoji.entry(pair.0).or_default().push(pair.1);
    }
    m.reactions = by_emoji
        .into_iter()
        .map(|(emoji, principals)| ReactionGroup {
            count: principals.len() as i64,
            emoji,
            principals,
        })
        .collect();

    // Attachments
    let mut ast = conn
        .prepare("SELECT id, channel_id, uploader_id, filename, mime_type, size_bytes, sha256, created_ms FROM attachments WHERE message_id = ?1 ORDER BY created_ms ASC")
        .map_err(dbe("load attachments"))?;
    m.attachments = ast
        .query_map(params![m.id], |r| {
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
        })
        .map_err(dbe("att map"))?
        .filter_map(Result::ok)
        .collect();

    // Reply summary for top-level messages
    if m.reply_to.is_none() {
        let (rcnt, last_at): (i64, Option<i64>) = conn
            .query_row(
                "SELECT COUNT(*), MAX(created_ms) FROM messages WHERE thread_root_id = ?1 AND deleted = 0",
                params![m.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap_or((0, None));
        if rcnt > 0 {
            let mut pst = conn
                .prepare("SELECT DISTINCT p.name FROM messages m JOIN principals p ON p.id = m.sender_id WHERE m.thread_root_id = ?1 AND m.deleted = 0 LIMIT 6")
                .map_err(dbe("reply participants"))?;
            let participants: Vec<String> = pst
                .query_map(params![m.id], |r| r.get(0))
                .map_err(dbe("part map"))?
                .filter_map(Result::ok)
                .collect();
            m.replies = Some(ReplySummary {
                count: rcnt,
                last_at_ms: last_at.unwrap_or(m.created_ms),
                participants,
            });
        }
    }

    // Progress
    m.progress = conn
        .query_row(
            "SELECT state, stage, detail, percent, updated_ms FROM message_progress WHERE message_id = ?1",
            params![m.id],
            |r| {
                Ok(MessageProgress {
                    state: r.get(0)?,
                    stage: r.get(1)?,
                    detail: r.get(2)?,
                    percent: r.get(3)?,
                    updated_ms: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(dbe("load progress"))?;

    Ok(m)
}

#[allow(clippy::too_many_arguments)]
pub fn list_messages(
    db: &BoardDb,
    channel: &str,
    viewer: &str,
    after: Option<i64>,
    before: Option<i64>,
    limit: usize,
    top_level: bool,
    thread_root: Option<&str>,
) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let vid = resolve_principal_id(&conn, viewer)?;
    let lim = limit.clamp(1, 500) as i64;

    let ids: Vec<(String, i64)> = if let Some(root) = thread_root.filter(|s| !s.trim().is_empty()) {
        let mut st = conn
            .prepare(
                "SELECT id, seq FROM messages WHERE channel_id = ?1 AND (id = ?2 OR thread_root_id = ?2) ORDER BY seq ASC LIMIT ?3",
            )
            .map_err(dbe("list thread"))?;
        let v: Vec<(String, i64)> = st
            .query_map(params![cid, root, lim + 1], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(dbe("thread map"))?
            .filter_map(Result::ok)
            .collect();
        v
    } else if let Some(b) = before {
        let sql = if top_level {
            "SELECT id, seq FROM messages WHERE channel_id = ?1 AND seq < ?2 AND reply_to IS NULL ORDER BY seq DESC LIMIT ?3"
        } else {
            "SELECT id, seq FROM messages WHERE channel_id = ?1 AND seq < ?2 ORDER BY seq DESC LIMIT ?3"
        };
        let mut st = conn.prepare(sql).map_err(dbe("list before"))?;
        let mut v: Vec<(String, i64)> = st
            .query_map(params![cid, b, lim + 1], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(dbe("before map"))?
            .filter_map(Result::ok)
            .collect();
        v.reverse();
        v
    } else {
        let a = after.unwrap_or(0);
        let sql = if top_level {
            "SELECT id, seq FROM messages WHERE channel_id = ?1 AND seq > ?2 AND reply_to IS NULL ORDER BY seq ASC LIMIT ?3"
        } else {
            "SELECT id, seq FROM messages WHERE channel_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3"
        };
        let mut st = conn.prepare(sql).map_err(dbe("list after"))?;
        let v: Vec<(String, i64)> = st
            .query_map(params![cid, a, lim + 1], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(dbe("after map"))?
            .filter_map(Result::ok)
            .collect();
        v
    };

    let has_more = ids.len() as i64 > lim;
    let slice = if has_more { &ids[..lim as usize] } else { &ids[..] };
    let next_cursor = slice.last().map(|(_, seq)| *seq).unwrap_or_else(|| after.unwrap_or(0));

    let mut messages = Vec::with_capacity(slice.len());
    for (mid, _) in slice {
        messages.push(load_message_by_id(&conn, mid, &vid)?);
    }

    Ok(json!({
        "channel_id": cid,
        "messages": messages,
        "next_cursor": next_cursor,
        "has_more": has_more,
    }))
}

pub fn get_message(db: &BoardDb, message_id: &str, viewer: &str) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let vid = resolve_principal_id(&conn, viewer)?;
    let m = load_message_by_id(&conn, message_id, &vid)?;
    let ch = list_channels_inner_one(&conn, &m.channel_id)?;
    Ok(json!({"message": m, "channel": ch}))
}

pub fn edit_message(db: &BoardDb, message_id: &str, new_body: &str, editor: &str) -> Result<Message, Fail> {
    let body = validate_body(new_body)?;
    let conn = db.conn.lock().map_err(lock_err)?;
    let eid = resolve_principal_id(&conn, editor)?;
    let (old_body, cid, deleted): (String, String, i64) = conn
        .query_row(
            "SELECT body, channel_id, deleted FROM messages WHERE id = ?1",
            params![message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(dbe("find edit msg"))?
        .ok_or_else(|| Fail::not_found(format!("no such message {message_id:?}")))?;
    if deleted != 0 {
        return Err(Fail::invalid("cannot edit a deleted message"));
    }
    let now = now_ms();
    let next_ver: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM message_revisions WHERE message_id = ?1",
            params![message_id],
            |r| r.get(0),
        )
        .unwrap_or(1);
    conn.execute(
        "INSERT INTO message_revisions (message_id, version, body, edited_by, created_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![message_id, next_ver, old_body, eid, now],
    )
    .map_err(dbe("save revision"))?;
    conn.execute(
        "UPDATE messages SET body = ?1, edited_ms = ?2 WHERE id = ?3",
        params![body, now, message_id],
    )
    .map_err(dbe("update msg"))?;
    conn.execute("DELETE FROM messages_fts WHERE message_id = ?1", params![message_id])
        .map_err(dbe("del fts"))?;
    conn.execute(
        "INSERT INTO messages_fts (message_id, channel_id, body) VALUES (?1, ?2, ?3)",
        params![message_id, cid, body],
    )
    .map_err(dbe("ins fts"))?;
    load_message_by_id(&conn, message_id, &eid)
}

pub fn list_revisions(db: &BoardDb, message_id: &str) -> Result<Vec<MessageRevision>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare("SELECT version, body, edited_by, created_ms FROM message_revisions WHERE message_id = ?1 ORDER BY version ASC")
        .map_err(dbe("list revisions"))?;
    let rows = st
        .query_map(params![message_id], |r| {
            Ok(MessageRevision {
                version: r.get(0)?,
                body: r.get(1)?,
                edited_by: r.get(2)?,
                created_ms: r.get(3)?,
            })
        })
        .map_err(dbe("rev map"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("rev row"))?);
    }
    Ok(out)
}

pub fn delete_message(db: &BoardDb, message_id: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let changed = conn
        .execute("UPDATE messages SET deleted = 1 WHERE id = ?1", params![message_id])
        .map_err(dbe("delete msg"))?;
    if changed == 0 {
        return Err(Fail::not_found(format!("no such message {message_id:?}")));
    }
    let _ = conn.execute("DELETE FROM messages_fts WHERE message_id = ?1", params![message_id]);
    let _ = conn.execute(
        "DELETE FROM spin_offs WHERE child_message_id = ?1 OR source_message_id = ?1",
        params![message_id],
    );
    Ok(())
}

pub fn toggle_reaction(
    db: &BoardDb,
    message_id: &str,
    principal: &str,
    emoji: &str,
    add: Option<bool>,
) -> Result<Message, Fail> {
    let e = emoji.trim();
    if e.is_empty() || e.len() > 32 {
        return Err(Fail::invalid("emoji must be 1..=32 bytes"));
    }
    reject_control_chars(e, "emoji")?;
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let exists: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM message_reactions WHERE message_id = ?1 AND principal_id = ?2 AND emoji = ?3",
            params![message_id, pid, e],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let want_add = add.unwrap_or(exists == 0);
    if want_add {
        conn.execute(
            "INSERT OR IGNORE INTO message_reactions (message_id, principal_id, emoji, created_ms) VALUES (?1, ?2, ?3, ?4)",
            params![message_id, pid, e, now_ms()],
        )
        .map_err(dbe("add reaction"))?;
    } else {
        conn.execute(
            "DELETE FROM message_reactions WHERE message_id = ?1 AND principal_id = ?2 AND emoji = ?3",
            params![message_id, pid, e],
        )
        .map_err(dbe("remove reaction"))?;
    }
    load_message_by_id(&conn, message_id, &pid)
}

pub fn set_progress(
    db: &BoardDb,
    message_id: &str,
    state: &str,
    stage: &str,
    detail: &str,
    percent: Option<f64>,
) -> Result<MessageProgress, Fail> {
    reject_control_chars(stage, "stage")?;
    reject_control_chars(detail, "detail")?;
    let pct = percent.map(|p| p.clamp(0.0, 100.0));
    let now = now_ms();
    let conn = db.conn.lock().map_err(lock_err)?;
    conn.execute(
        "INSERT INTO message_progress (message_id, state, stage, detail, percent, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(message_id) DO UPDATE SET state = excluded.state, stage = excluded.stage, detail = excluded.detail, percent = excluded.percent, updated_ms = excluded.updated_ms",
        params![message_id, state.trim(), stage.trim(), detail.trim(), pct, now],
    )
    .map_err(dbe("set progress"))?;
    conn.execute(
        "INSERT INTO message_progress_log (message_id, state, stage, detail, percent, created_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![message_id, state.trim(), stage.trim(), detail.trim(), pct, now],
    )
    .map_err(dbe("log progress"))?;
    Ok(MessageProgress {
        state: state.trim().to_string(),
        stage: stage.trim().to_string(),
        detail: detail.trim().to_string(),
        percent: pct,
        updated_ms: now,
    })
}

pub fn get_progress_log(db: &BoardDb, message_id: &str) -> Result<Vec<ProgressLogEntry>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare("SELECT id, state, stage, detail, percent, created_ms FROM message_progress_log WHERE message_id = ?1 ORDER BY id ASC LIMIT 200")
        .map_err(dbe("progress log"))?;
    let rows = st
        .query_map(params![message_id], |r| {
            Ok(ProgressLogEntry {
                id: r.get(0)?,
                state: r.get(1)?,
                stage: r.get(2)?,
                detail: r.get(3)?,
                percent: r.get(4)?,
                created_ms: r.get(5)?,
            })
        })
        .map_err(dbe("plog map"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("plog row"))?);
    }
    Ok(out)
}

pub fn create_spin_off(
    db: &BoardDb,
    source_message_id: &str,
    dest_channel: Option<&str>,
    sender: &str,
    title: Option<&str>,
    custom_body: Option<&str>,
    idempotency_key: Option<&str>,
) -> Result<Message, Fail> {
    let (src_ch, src_author, src_body): (String, String, String) = {
        let conn = db.conn.lock().map_err(lock_err)?;
        conn.query_row(
            "SELECT m.channel_id, p.display_name, m.body FROM messages m JOIN principals p ON p.id = m.sender_id WHERE m.id = ?1 AND m.deleted = 0",
            params![source_message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(dbe("lookup spin-off source"))?
        .ok_or_else(|| Fail::not_found(format!("no source message {source_message_id:?}")))?
    };

    let target_ch = dest_channel.unwrap_or(&src_ch);
    let clean_title: String = match title.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => t.chars().take(MAX_TITLE_CHARS).collect(),
        None => src_body
            .lines()
            .next()
            .unwrap_or("Spin-off")
            .trim()
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect(),
    };
    let (body, quiet) = match custom_body.map(str::trim).filter(|s| !s.is_empty()) {
        Some(b) => (b.to_string(), false),
        None => {
            let excerpt: String = src_body.chars().take(500).collect();
            (format!("> **{src_author}:** {excerpt}"), true)
        }
    };

    let child = post_message(
        db,
        PostInput {
            channel: target_ch,
            sender,
            body: &body,
            reply_to: None,
            idempotency_key,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: quiet,
        },
    )?;

    {
        let conn = db.conn.lock().map_err(lock_err)?;
        let sid = resolve_principal_id(&conn, sender)?;
        conn.execute(
            "INSERT OR IGNORE INTO spin_offs (child_message_id, source_message_id, source_channel_id, child_channel_id, title, renamed, created_by, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                child.id,
                source_message_id,
                src_ch,
                child.channel_id,
                clean_title,
                i32::from(title.is_some()),
                sid,
                now_ms()
            ],
        )
        .map_err(dbe("insert spin-off"))?;
        load_message_by_id(&conn, &child.id, "p_owner")
    }
}

pub fn rename_spin_off(db: &BoardDb, child_message_id: &str, new_title: &str) -> Result<Value, Fail> {
    reject_control_chars(new_title, "title")?;
    let t: String = new_title.trim().chars().take(MAX_TITLE_CHARS).collect();
    if t.is_empty() {
        return Err(Fail::invalid("spin-off title cannot be empty"));
    }
    let conn = db.conn.lock().map_err(lock_err)?;
    let changed = conn
        .execute(
            "UPDATE spin_offs SET title = ?1, renamed = 1 WHERE child_message_id = ?2",
            params![t, child_message_id],
        )
        .map_err(dbe("rename spin-off"))?;
    if changed == 0 {
        return Err(Fail::not_found("no such spin-off"));
    }
    Ok(json!({"id": child_message_id, "title": t}))
}

pub fn list_spin_offs(db: &BoardDb, root_message_id: &str) -> Result<Vec<SpinOffLink>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let mut st = conn
        .prepare(
            "SELECT so.child_message_id, so.source_message_id, so.child_channel_id, so.title, m.sender_id, so.created_ms,
                    (SELECT COUNT(*) FROM messages r WHERE r.thread_root_id = so.child_message_id AND r.deleted = 0),
                    (SELECT MAX(r.created_ms) FROM messages r WHERE r.thread_root_id = so.child_message_id AND r.deleted = 0)
             FROM spin_offs so
             JOIN messages m ON m.id = so.child_message_id
             WHERE (so.source_message_id = ?1 OR so.source_message_id IN (SELECT id FROM messages WHERE thread_root_id = ?1))
               AND m.deleted = 0
             ORDER BY so.created_ms DESC",
        )
        .map_err(dbe("list spin-offs"))?;
    let rows = st
        .query_map(params![root_message_id], |r| {
            Ok(SpinOffLink {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                channel_id: r.get(2)?,
                title: r.get(3)?,
                sender_id: r.get(4)?,
                created_ms: r.get(5)?,
                reply_count: r.get(6)?,
                last_reply_ms: r.get(7)?,
            })
        })
        .map_err(dbe("spin-offs map"))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(dbe("spin-off row"))?);
    }
    Ok(out)
}

pub fn share_spin_off_to_parent(db: &BoardDb, reply_message_id: &str, sender: &str) -> Result<Message, Fail> {
    let (source_msg_id, source_ch_id) = {
        let conn = db.conn.lock().map_err(lock_err)?;
        let root_id: String = conn
            .query_row(
                "SELECT COALESCE(thread_root_id, id) FROM messages WHERE id = ?1",
                params![reply_message_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(dbe("lookup reply root"))?
            .ok_or_else(|| Fail::not_found("no such message"))?;
        conn.query_row(
            "SELECT source_message_id, source_channel_id FROM spin_offs WHERE child_message_id = ?1",
            params![root_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(dbe("lookup spin-off parent"))?
        .ok_or_else(|| Fail::invalid("message is not inside a spin-off thread"))?
    };

    post_message(
        db,
        PostInput {
            channel: &source_ch_id,
            sender,
            body: &format!("[Shared from a spin-off](#msg/{reply_message_id})"),
            reply_to: Some(&source_msg_id),
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
}

// ---- Pins, Saved Threads, Pin Delegates, Subscriptions, Reads & Activity ---------------------------------------------

pub fn set_channel_pin(db: &BoardDb, channel: &str, message_id: &str, pin: bool, actor: &str) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let aid = resolve_principal_id(&conn, actor)?;
    if pin {
        conn.execute(
            "INSERT OR IGNORE INTO message_pins (channel_id, message_id, pinned_by, pinned_ms) VALUES (?1, ?2, ?3, ?4)",
            params![cid, message_id, aid, now_ms()],
        )
        .map_err(dbe("pin msg"))?;
    } else {
        conn.execute(
            "DELETE FROM message_pins WHERE channel_id = ?1 AND message_id = ?2",
            params![cid, message_id],
        )
        .map_err(dbe("unpin msg"))?;
    }
    Ok(())
}

pub fn list_channel_pins(db: &BoardDb, channel: &str, viewer: &str) -> Result<Vec<Message>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let vid = resolve_principal_id(&conn, viewer)?;
    let mut st = conn
        .prepare("SELECT message_id FROM message_pins WHERE channel_id = ?1 ORDER BY pinned_ms DESC")
        .map_err(dbe("list pins"))?;
    let ids: Vec<String> = st
        .query_map(params![cid], |r| r.get(0))
        .map_err(dbe("pins map"))?
        .filter_map(Result::ok)
        .collect();
    let mut out = Vec::new();
    for mid in ids {
        if let Ok(m) = load_message_by_id(&conn, &mid, &vid) {
            out.push(m);
        }
    }
    Ok(out)
}

pub fn set_personal_thread_pin(
    db: &BoardDb,
    principal: &str,
    channel: &str,
    thread_root_id: &str,
    pin: bool,
    actor: &str,
) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let aid = resolve_principal_id(&conn, actor)?;
    if pin {
        conn.execute(
            "INSERT OR IGNORE INTO personal_thread_pins (principal_id, channel_id, thread_root_id, pinned_by, pinned_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![pid, cid, thread_root_id, aid, now_ms()],
        )
        .map_err(dbe("personal pin"))?;
    } else {
        conn.execute(
            "DELETE FROM personal_thread_pins WHERE principal_id = ?1 AND thread_root_id = ?2",
            params![pid, thread_root_id],
        )
        .map_err(dbe("personal unpin"))?;
    }
    Ok(())
}

pub fn list_personal_threads(db: &BoardDb, principal: &str, summary_only: bool) -> Result<Value, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let mut st = conn
        .prepare(
            "SELECT ptp.thread_root_id, ptp.channel_id, c.name, ptp.pinned_ms,
                    COALESCE(tr.last_read_seq, 0),
                    (SELECT COUNT(*) FROM messages r WHERE r.thread_root_id = ptp.thread_root_id AND r.deleted = 0 AND r.seq > COALESCE(tr.last_read_seq, 0))
             FROM personal_thread_pins ptp
             JOIN channels c ON c.id = ptp.channel_id
             LEFT JOIN thread_reads tr ON tr.principal_id = ptp.principal_id AND tr.thread_root_id = ptp.thread_root_id
             WHERE ptp.principal_id = ?1
             ORDER BY ptp.pinned_ms DESC",
        )
        .map_err(dbe("list personal threads"))?;
    let rows: Vec<(String, String, String, i64, i64)> = st
        .query_map(params![pid], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(5)?))
        })
        .map_err(dbe("pt map"))?
        .filter_map(Result::ok)
        .collect();
    let total_unread: i64 = rows.iter().map(|r| r.4).sum();
    if summary_only {
        return Ok(json!({"count": rows.len(), "unread_replies": total_unread}));
    }
    let mut items = Vec::new();
    for (root_id, ch_id, ch_name, pinned_ms, unread) in rows {
        if let Ok(m) = load_message_by_id(&conn, &root_id, &pid) {
            items.push(json!({
                "message": m,
                "channel_id": ch_id,
                "channel_name": ch_name,
                "pinned_ms": pinned_ms,
                "pinned_unread": unread,
            }));
        }
    }
    Ok(json!({"count": items.len(), "unread_replies": total_unread, "threads": items}))
}

pub fn set_pin_delegate(db: &BoardDb, owner: &str, agent: &str, allow: bool) -> Result<(), Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let oid = resolve_principal_id(&conn, owner)?;
    let aid = resolve_principal_id(&conn, agent)?;
    if allow {
        conn.execute(
            "INSERT OR IGNORE INTO thread_pin_delegates (owner_id, agent_id, created_ms) VALUES (?1, ?2, ?3)",
            params![oid, aid, now_ms()],
        )
        .map_err(dbe("add pin delegate"))?;
    } else {
        conn.execute(
            "DELETE FROM thread_pin_delegates WHERE owner_id = ?1 AND agent_id = ?2",
            params![oid, aid],
        )
        .map_err(dbe("del pin delegate"))?;
    }
    Ok(())
}

pub fn set_thread_subscription(db: &BoardDb, principal: &str, thread_root_id: &str, mode: &str) -> Result<Value, Fail> {
    let m = match mode.trim().to_lowercase().as_str() {
        "follow" | "mute" => mode.trim().to_lowercase(),
        other => {
            return Err(Fail::invalid(format!(
                "subscription mode must be follow or mute, got {other:?}"
            )))
        }
    };
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    conn.execute(
        "INSERT INTO thread_subscriptions (principal_id, thread_root_id, mode, updated_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(principal_id, thread_root_id) DO UPDATE SET mode = excluded.mode, updated_ms = excluded.updated_ms",
        params![pid, thread_root_id, m, now_ms()],
    )
    .map_err(dbe("set subscription"))?;
    Ok(json!({"thread_root_id": thread_root_id, "mode": m}))
}

pub fn mark_channel_read(db: &BoardDb, principal: &str, channel: &str, seq: Option<i64>) -> Result<i64, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let cid = resolve_channel_id(&conn, channel)?;
    let target = match seq {
        Some(s) => s,
        None => conn
            .query_row("SELECT last_seq FROM channels WHERE id = ?1", params![cid], |r| {
                r.get(0)
            })
            .unwrap_or(0),
    };
    conn.execute(
        "INSERT INTO channel_reads (principal_id, channel_id, last_read_seq, updated_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(principal_id, channel_id) DO UPDATE SET last_read_seq = MAX(channel_reads.last_read_seq, excluded.last_read_seq), updated_ms = excluded.updated_ms",
        params![pid, cid, target, now_ms()],
    )
    .map_err(dbe("mark channel read"))?;
    Ok(target)
}

pub fn mark_thread_read(db: &BoardDb, principal: &str, thread_root_id: &str) -> Result<i64, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let max_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM messages WHERE id = ?1 OR thread_root_id = ?1",
            params![thread_root_id],
            |r| r.get(0),
        )
        .unwrap_or(0);
    conn.execute(
        "INSERT INTO thread_reads (principal_id, thread_root_id, last_read_seq, updated_ms)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(principal_id, thread_root_id) DO UPDATE SET last_read_seq = MAX(thread_reads.last_read_seq, excluded.last_read_seq), updated_ms = excluded.updated_ms",
        params![pid, thread_root_id, max_seq, now_ms()],
    )
    .map_err(dbe("mark thread read"))?;
    Ok(max_seq)
}

pub fn mark_all_read(db: &BoardDb, principal: &str) -> Result<usize, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let now = now_ms();
    let changed = conn
        .execute(
            "INSERT INTO channel_reads (principal_id, channel_id, last_read_seq, updated_ms)
             SELECT ?1, id, last_seq, ?2 FROM channels
             ON CONFLICT(principal_id, channel_id) DO UPDATE SET last_read_seq = excluded.last_read_seq, updated_ms = excluded.updated_ms",
            params![pid, now],
        )
        .map_err(dbe("mark all read"))?;
    Ok(changed)
}

pub fn list_activity(
    db: &BoardDb,
    principal: &str,
    unread_only: bool,
    limit: usize,
) -> Result<Vec<ActivityItem>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let pid = resolve_principal_id(&conn, principal)?;
    let lim = limit.clamp(1, 200) as i64;
    let mut items: HashMap<String, ActivityItem> = HashMap::new();

    // 1. Direct mentions (non-quiet)
    let mut st = conn
        .prepare(
            "SELECT m.id, m.channel_id, c.name, m.sender_id, p.name, m.body, m.seq, COALESCE(cr.last_read_seq, 0), m.created_ms
             FROM message_mentions mm
             JOIN messages m ON m.id = mm.message_id
             JOIN channels c ON c.id = m.channel_id
             JOIN principals p ON p.id = m.sender_id
             LEFT JOIN channel_reads cr ON cr.channel_id = m.channel_id AND cr.principal_id = ?1
             WHERE mm.mentioned_id = ?1 AND mm.quiet = 0 AND m.deleted = 0 AND m.sender_id != ?1
             ORDER BY m.created_ms DESC LIMIT ?2",
        )
        .map_err(dbe("activity mentions"))?;
    for row in st
        .query_map(params![pid, lim], |r| {
            let seq: i64 = r.get(6)?;
            let read_seq: i64 = r.get(7)?;
            let body: String = r.get(5)?;
            Ok(ActivityItem {
                kind: "mention".into(),
                message_id: r.get(0)?,
                channel_id: r.get(1)?,
                channel_name: r.get(2)?,
                sender_id: r.get(3)?,
                sender_name: r.get(4)?,
                excerpt: body.chars().take(180).collect(),
                unread: seq > read_seq,
                created_ms: r.get(8)?,
            })
        })
        .map_err(dbe("act mentions map"))?
        .flatten()
    {
        if !unread_only || row.unread {
            items.insert(row.message_id.clone(), row);
        }
    }

    // 2. Replies on followed threads
    let mut st2 = conn
        .prepare(
            "SELECT m.id, m.channel_id, c.name, m.sender_id, p.name, m.body, m.seq, COALESCE(tr.last_read_seq, 0), m.created_ms
             FROM thread_subscriptions ts
             JOIN messages m ON m.thread_root_id = ts.thread_root_id
             JOIN channels c ON c.id = m.channel_id
             JOIN principals p ON p.id = m.sender_id
             LEFT JOIN thread_reads tr ON tr.thread_root_id = ts.thread_root_id AND tr.principal_id = ?1
             WHERE ts.principal_id = ?1 AND ts.mode = 'follow' AND m.deleted = 0 AND m.sender_id != ?1
             ORDER BY m.created_ms DESC LIMIT ?2",
        )
        .map_err(dbe("activity replies"))?;
    for row in st2
        .query_map(params![pid, lim], |r| {
            let seq: i64 = r.get(6)?;
            let read_seq: i64 = r.get(7)?;
            let body: String = r.get(5)?;
            Ok(ActivityItem {
                kind: "reply".into(),
                message_id: r.get(0)?,
                channel_id: r.get(1)?,
                channel_name: r.get(2)?,
                sender_id: r.get(3)?,
                sender_name: r.get(4)?,
                excerpt: body.chars().take(180).collect(),
                unread: seq > read_seq,
                created_ms: r.get(8)?,
            })
        })
        .map_err(dbe("act replies map"))?
        .flatten()
    {
        if !unread_only || row.unread {
            items.entry(row.message_id.clone()).or_insert(row);
        }
    }

    // 3. DMs
    let mut st3 = conn
        .prepare(
            "SELECT m.id, m.channel_id, c.name, m.sender_id, p.name, m.body, m.seq, COALESCE(cr.last_read_seq, 0), m.created_ms
             FROM channel_members cm
             JOIN channels c ON c.id = cm.channel_id AND c.is_dm = 1
             JOIN messages m ON m.channel_id = c.id
             JOIN principals p ON p.id = m.sender_id
             LEFT JOIN channel_reads cr ON cr.channel_id = c.id AND cr.principal_id = ?1
             WHERE cm.principal_id = ?1 AND m.deleted = 0 AND m.sender_id != ?1
             ORDER BY m.created_ms DESC LIMIT ?2",
        )
        .map_err(dbe("activity dms"))?;
    for row in st3
        .query_map(params![pid, lim], |r| {
            let seq: i64 = r.get(6)?;
            let read_seq: i64 = r.get(7)?;
            let body: String = r.get(5)?;
            Ok(ActivityItem {
                kind: "dm".into(),
                message_id: r.get(0)?,
                channel_id: r.get(1)?,
                channel_name: r.get(2)?,
                sender_id: r.get(3)?,
                sender_name: r.get(4)?,
                excerpt: body.chars().take(180).collect(),
                unread: seq > read_seq,
                created_ms: r.get(8)?,
            })
        })
        .map_err(dbe("act dms map"))?
        .flatten()
    {
        if !unread_only || row.unread {
            items.entry(row.message_id.clone()).or_insert(row);
        }
    }

    let mut out: Vec<ActivityItem> = items.into_values().collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.created_ms));
    out.truncate(limit.clamp(1, 200));
    Ok(out)
}

pub fn mention_candidates(db: &BoardDb, channel: &str, query: &str) -> Result<Vec<Value>, Fail> {
    let conn = db.conn.lock().map_err(lock_err)?;
    let _cid = resolve_channel_id(&conn, channel)?;
    let q = format!("%{}%", query.trim().to_lowercase());
    let mut st = conn
        .prepare(
            "SELECT id, name, display_name, kind, avatar_seed FROM principals
             WHERE suspended = 0 AND (lower(name) LIKE ?1 OR lower(display_name) LIKE ?1)
             ORDER BY kind DESC, name ASC LIMIT 20",
        )
        .map_err(dbe("mention candidates"))?;
    let rows: Vec<Value> = st
        .query_map(params![q], |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "name": r.get::<_, String>(1)?,
                "display_name": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "avatar_seed": r.get::<_, i64>(4)?,
            }))
        })
        .map_err(dbe("mc map"))?
        .filter_map(Result::ok)
        .collect();
    Ok(rows)
}
