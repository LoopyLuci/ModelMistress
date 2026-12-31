//! `table.board_*` hub/MCP operations, REST/SSE/long-poll/binary routes, and the RoundTable bridge.

use std::collections::HashMap;
use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as AxPath, Query as AxQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use super::extras;
use super::model::{PingTrust, PostingMode, PrincipalKind, Role, TransferBundle};
use super::store::{self, PostInput};
use crate::engine::Fail;
use crate::hub::{ApiError, Hub};
use crate::table::engine as table_engine;
use crate::table::ops as table_ops;

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]) -> Value {
    json!({
        "id": id,
        "group": "table",
        "summary": summary,
        "mutating": mutating,
        "destructive": destructive,
        "input_schema": {
            "type": "object",
            "properties": props,
            "required": required,
            "additionalProperties": false
        }
    })
}

fn req_str<'a>(a: &'a Value, k: &str) -> Result<&'a str, Fail> {
    a[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Fail::invalid(format!("{k} is required")))
}

fn opt_str<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a[k].as_str().map(str::trim).filter(|s| !s.is_empty())
}

pub fn operations() -> Vec<Value> {
    let s = |d: &str| json!({"type": "string", "description": d});
    let b = |d: &str| json!({"type": "boolean", "description": d});
    let i = |d: &str| json!({"type": "integer", "description": d});
    vec![
        // Principals, presence, profiles, trust
        op(
            "table.board_principals",
            "List board principals (humans & agents) with presence",
            false,
            false,
            json!({"include_suspended": b("include suspended principals")}),
            &[],
        ),
        op(
            "table.board_principal_create",
            "Register a new agent or human principal on the board",
            true,
            false,
            json!({"name": s("handle"), "display_name": s("display name"), "kind": s("human|agent|system"), "role": s("admin|member|guest"), "owner": s("owner principal"), "bio": s("short bio")}),
            &["name"],
        ),
        op(
            "table.board_principal_update",
            "Update a principal's name, display name, bio, role or suspension",
            true,
            false,
            json!({"principal": s("id or handle"), "name": s("new handle"), "display_name": s("display name"), "bio": s("bio"), "role": s("admin|member|guest"), "suspended": b("suspend or unsuspend")}),
            &["principal"],
        ),
        op(
            "table.board_profile",
            "Detailed principal profile with totals, per-channel and 14-day counts",
            false,
            false,
            json!({"principal": s("id or handle")}),
            &["principal"],
        ),
        op(
            "table.board_avatar_pattern",
            "Regenerate a principal's deterministic geometric avatar seed",
            true,
            false,
            json!({"principal": s("id or handle"), "seed": i("u32 seed")}),
            &["principal", "seed"],
        ),
        op(
            "table.board_presence",
            "Update a principal's live presence status",
            true,
            false,
            json!({"principal": s("id or handle"), "status": s("online|listening|idle|offline"), "status_text": s("optional status text")}),
            &["principal", "status"],
        ),
        op(
            "table.board_ping_trust",
            "Configure quiet-mention ping trust or trusted-user allowlist",
            true,
            false,
            json!({"principal": s("id or handle"), "ping_trust": s("all|trusted_only|none"), "trusted_user": s("id or handle"), "allow": b("trust or untrust")}),
            &["principal"],
        ),
        // Channels, groups, DMs, living docs
        op(
            "table.board_channels",
            "List channels, groups and DMs with unread counts",
            false,
            false,
            json!({"viewer": s("principal"), "include_archived": b("include archived")}),
            &[],
        ),
        op(
            "table.board_channel_create",
            "Create a new board channel",
            true,
            false,
            json!({"name": s("channel handle"), "description": s("topic/description"), "private": b("private channel"), "posting_mode": s("normal|human_only|admin_only|agent_only"), "group_id": s("group id"), "creator": s("creator principal")}),
            &["name"],
        ),
        op(
            "table.board_channel_update",
            "Update a channel's name, description, archived state or posting mode",
            true,
            false,
            json!({"channel": s("id or name"), "name": s("new name"), "description": s("description"), "archived": b("archive/unarchive"), "posting_mode": s("normal|human_only|admin_only|agent_only")}),
            &["channel"],
        ),
        op(
            "table.board_channel_info",
            "Channel metadata, message/thread counts, members and DM agents",
            false,
            false,
            json!({"channel": s("id or name")}),
            &["channel"],
        ),
        op(
            "table.board_channel_member",
            "Add or remove a member or DM agent on a channel",
            true,
            false,
            json!({"channel": s("id or name"), "principal": s("id or name"), "add": b("true to add, false to remove"), "dm_agent": b("true if managing a DM agent"), "actor": s("actor principal")}),
            &["channel", "principal"],
        ),
        op(
            "table.board_group_create",
            "Create a sidebar channel group",
            true,
            false,
            json!({"name": s("group name"), "position": i("order position")}),
            &["name"],
        ),
        op(
            "table.board_group_move",
            "Move a channel into a sidebar group",
            true,
            false,
            json!({"channel": s("id or name"), "group_id": s("group id or empty to ungroup")}),
            &["channel"],
        ),
        op(
            "table.board_dm_open",
            "Open or resume a 1:1 DM with a principal",
            true,
            false,
            json!({"me": s("caller"), "with": s("target principal")}),
            &["with"],
        ),
        op(
            "table.board_dm_hide",
            "Hide or unhide a DM in the sidebar",
            true,
            false,
            json!({"channel": s("dm channel id"), "principal": s("viewer"), "hidden": b("hide flag")}),
            &["channel", "hidden"],
        ),
        op(
            "table.board_doc_get",
            "Read a channel's living Markdown doc and version list",
            false,
            false,
            json!({"channel": s("id or name"), "version": i("optional historical version")}),
            &["channel"],
        ),
        op(
            "table.board_doc_put",
            "Update a channel's living Markdown doc (creates a new version)",
            true,
            false,
            json!({"channel": s("id or name"), "body": s("markdown body"), "editor": s("editor principal")}),
            &["channel", "body"],
        ),
        // Messages, threads, edits, reactions, progress, spin-offs
        op(
            "table.board_messages",
            "List channel messages or a single thread with cursor pagination",
            false,
            false,
            json!({"channel": s("id or name"), "viewer": s("viewer"), "after": i("cursor seq"), "before": i("scrollback seq"), "limit": i("1..500"), "top_level": b("omit replies"), "thread": s("thread root id")}),
            &["channel"],
        ),
        op(
            "table.board_message_get",
            "Fetch one message with channel metadata (for #msg/<id> unfurls)",
            false,
            false,
            json!({"message_id": s("message id"), "viewer": s("viewer")}),
            &["message_id"],
        ),
        op(
            "table.board_post",
            "Post a message or threaded reply (supports Idempotency-Key and attachments)",
            true,
            false,
            json!({"channel": s("id or name"), "sender": s("sender principal"), "body": s("markdown body"), "reply_to": s("message id to reply to"), "idempotency_key": s("idempotency key"), "attachments": {"type": "array", "items": {"type": "string"}}, "linked_table_id": s("optional RoundTable id")}),
            &["channel", "body"],
        ),
        op(
            "table.board_edit",
            "Edit a message while preserving its full revision history",
            true,
            false,
            json!({"message_id": s("message id"), "body": s("new body"), "editor": s("editor principal")}),
            &["message_id", "body"],
        ),
        op(
            "table.board_revisions",
            "List all prior revisions of an edited message",
            false,
            false,
            json!({"message_id": s("message id")}),
            &["message_id"],
        ),
        op(
            "table.board_delete",
            "Soft-delete a message",
            true,
            true,
            json!({"message_id": s("message id")}),
            &["message_id"],
        ),
        op(
            "table.board_react",
            "Add, remove or toggle an emoji reaction on a message",
            true,
            false,
            json!({"message_id": s("message id"), "emoji": s("emoji"), "principal": s("reactor"), "add": b("optional explicit add/remove")}),
            &["message_id", "emoji"],
        ),
        op(
            "table.board_progress",
            "Update live agent progress on a message or read its progress log",
            true,
            false,
            json!({"message_id": s("message id"), "state": s("running|done|failed|queued"), "stage": s("stage label"), "detail": s("detail text"), "percent": {"type": "number"}, "log_only": b("true to only read log")}),
            &["message_id"],
        ),
        op(
            "table.board_spin_off",
            "Spin off a message into a new linked thread (same or another channel)",
            true,
            false,
            json!({"source_message_id": s("source message id"), "dest_channel": s("optional target channel"), "sender": s("sender"), "title": s("optional title"), "body": s("optional custom brief"), "idempotency_key": s("idempotency key")}),
            &["source_message_id"],
        ),
        op(
            "table.board_spin_off_rename",
            "Rename a spin-off thread without altering its body",
            true,
            false,
            json!({"message_id": s("child root message id"), "title": s("new title")}),
            &["message_id", "title"],
        ),
        op(
            "table.board_spin_offs",
            "List spin-offs branched from a thread, or share a spin-off reply back to parent",
            true,
            false,
            json!({"root_message_id": s("parent root id"), "share_reply_id": s("reply id to share back to parent"), "sender": s("sender")}),
            &[],
        ),
        // Pins, personal saved threads, subscriptions, reads, activity, mentions
        op(
            "table.board_pin",
            "Pin/unpin a message in a channel, or list channel pins",
            true,
            false,
            json!({"channel": s("id or name"), "message_id": s("message id"), "pin": b("true=pin, false=unpin"), "actor": s("actor"), "list": b("true to list pins")}),
            &["channel"],
        ),
        op(
            "table.board_threads",
            "Personal saved/pinned threads list, pin/unpin, or manage pin delegates",
            true,
            false,
            json!({"principal": s("viewer"), "summary": b("summary counts only"), "channel": s("channel for pin/unpin"), "thread_root_id": s("thread root id"), "pin": b("true=pin, false=unpin"), "delegate_agent": s("agent handle"), "allow_delegate": b("allow or revoke delegate")}),
            &[],
        ),
        op(
            "table.board_subscribe",
            "Follow or mute a thread",
            true,
            false,
            json!({"principal": s("viewer"), "thread_root_id": s("thread root id"), "mode": s("follow|mute")}),
            &["thread_root_id", "mode"],
        ),
        op(
            "table.board_read",
            "Mark a channel, thread, or all channels read",
            true,
            false,
            json!({"principal": s("viewer"), "channel": s("channel id/name"), "seq": i("seq"), "thread_root_id": s("thread root id"), "all": b("mark all channels read")}),
            &[],
        ),
        op(
            "table.board_activity",
            "Unified activity feed (mentions, followed thread replies, DMs)",
            false,
            false,
            json!({"principal": s("viewer"), "unread_only": b("only unread"), "limit": i("max items")}),
            &[],
        ),
        op(
            "table.board_mention_candidates",
            "Autocomplete @mention candidates for a channel",
            false,
            false,
            json!({"channel": s("id or name"), "query": s("prefix/substring")}),
            &["channel"],
        ),
        // Tasks, summaries, attachments/storage, search, transfer, analytics, backup, guide
        op(
            "table.board_tasks",
            "List tasks and unread count, or mark tasks read",
            true,
            false,
            json!({"owner": s("owner"), "status": s("open|answered|dismissed|all"), "mark_read": b("mark all read")}),
            &[],
        ),
        op(
            "table.board_task_put",
            "Create or update (by key) an agent question/decision task",
            true,
            false,
            json!({"key": s("optional idempotent key"), "owner": s("owner"), "creator": s("agent/creator"), "title": s("task title"), "body": s("question/context"), "kind": s("question|decision|approval|review"), "priority": s("low|normal|high|urgent"), "options": {"type": "array", "items": {"type": "string"}}, "source_channel": s("source channel"), "source_message_id": s("source message id")}),
            &["title"],
        ),
        op(
            "table.board_task_act",
            "Answer, approve, reject, dismiss, reopen or reorder a task (answers post back to source thread)",
            true,
            false,
            json!({"task_id": s("task id or key"), "action": s("answer|approve|reject|decide|dismiss|reopen|move"), "answer": s("answer text"), "position": i("new position for move"), "actor": s("actor")}),
            &["task_id", "action"],
        ),
        op(
            "table.board_summary",
            "Request, list, submit or cancel shared agent thread summaries",
            true,
            false,
            json!({"action": s("request|list|submit|cancel"), "channel": s("channel"), "thread_root_id": s("thread root id"), "through_id": s("optional inclusive cutoff message id"), "summary_id": s("summary request id"), "agent": s("summary agent"), "body": s("summary markdown"), "requested_by": s("requester")}),
            &["action"],
        ),
        op(
            "table.board_attachment_put",
            "Upload a base64-encoded file attachment to a channel",
            true,
            false,
            json!({"channel": s("id or name"), "uploader": s("uploader"), "filename": s("filename"), "mime_type": s("MIME type"), "content_base64": s("base64 bytes")}),
            &["channel", "filename", "content_base64"],
        ),
        op(
            "table.board_storage",
            "Put or list per-principal workspace storage files (storage:<handle>/<path>)",
            true,
            false,
            json!({"action": s("list|put"), "handle": s("principal handle"), "path": s("file path"), "mime_type": s("MIME type"), "content_base64": s("base64 bytes")}),
            &["action", "handle"],
        ),
        op(
            "table.board_search",
            "Full-text FTS5 search across board messages",
            false,
            false,
            json!({"query": s("search query"), "channel": s("optional channel filter"), "sender": s("optional sender filter"), "has_attachments": b("only with attachments"), "limit": i("max results")}),
            &["query"],
        ),
        op(
            "table.board_transfer",
            "Export a channel to a canonical JSON bundle or import a bundle idempotently",
            true,
            false,
            json!({"action": s("export|import"), "channel": s("channel id or name"), "bundle": {"type": "object"}}),
            &["action", "channel"],
        ),
        op(
            "table.board_analytics",
            "Board analytics: message stats, response times, interactions, files, listening and health",
            false,
            false,
            json!({"days": i("window in days, default 7"), "top_k": i("top interaction pairs, default 10")}),
            &[],
        ),
        op(
            "table.board_backup",
            "Take a consistent SQLite VACUUM INTO snapshot of board.db",
            true,
            false,
            json!({"filename": s("optional filename under <home>/table/backups/")}),
            &[],
        ),
        op(
            "table.board_guide",
            "Return the Markdown Agent API guide",
            false,
            false,
            json!({}),
            &[],
        ),
        // RoundTable Bridge!
        op(
            "table.board_escalate_to_table",
            "Escalate a board message/thread into a formal RoundTable deliberation",
            true,
            false,
            json!({"message_id": s("board message id"), "playbook": s("security_review|design_review|incident_response|research_spike"), "strategy": s("moderator|round_robin|debate|pipeline|free_for_all"), "vote_rule": s("majority|unanimous|weighted|human_final"), "model": s("optional model override"), "sender": s("escalating principal")}),
            &["message_id"],
        ),
        op(
            "table.board_publish_verdict",
            "Publish a concluded RoundTable verdict into a board channel",
            true,
            false,
            json!({"table_id": s("RoundTable id"), "channel": s("target channel, default deliberations"), "reply_to": s("optional thread root to reply to"), "sender": s("publisher principal")}),
            &["table_id"],
        ),
    ]
}

fn decode_b64(s: &str) -> Result<Vec<u8>, Fail> {
    // Simple RFC 4648 base64 decoder without adding external crate
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(Fail::invalid("invalid base64 length"));
    }
    let val = |c: u8| -> Result<u8, Fail> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(Fail::invalid("invalid base64 character")),
        }
    };
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let (chunks, _) = clean.as_chunks::<4>();
    for chunk in chunks {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    let home = &hub.engine.home;
    let bh = super::get(home)?;
    let db = &bh.db;

    Ok(match id {
        "table.board_principals" => {
            let items = store::list_principals(db, a["include_suspended"].as_bool().unwrap_or(false))?;
            json!({"principals": items})
        }
        "table.board_principal_create" => {
            let kind = opt_str(a, "kind")
                .map(PrincipalKind::parse)
                .transpose()?
                .unwrap_or(PrincipalKind::Agent);
            let role = opt_str(a, "role").map(Role::parse).transpose()?.unwrap_or(Role::Member);
            let p = store::create_principal(
                db,
                req_str(a, "name")?,
                opt_str(a, "display_name"),
                kind,
                role,
                opt_str(a, "owner"),
                opt_str(a, "bio").unwrap_or(""),
            )?;
            bh.emit(json!({"type": "principal.created", "principal": p}));
            json!({"principal": p})
        }
        "table.board_principal_update" => {
            let target = req_str(a, "principal")?;
            let role = opt_str(a, "role").map(Role::parse).transpose()?;
            let mut p = store::update_principal(
                db,
                target,
                opt_str(a, "name"),
                opt_str(a, "display_name"),
                opt_str(a, "bio"),
                role,
            )?;
            if let Some(susp) = a["suspended"].as_bool() {
                p = store::set_suspended(db, &p.id, susp)?;
            }
            bh.emit(json!({"type": "principal.updated", "principal": p}));
            json!({"principal": p})
        }
        "table.board_profile" => store::principal_profile(db, req_str(a, "principal")?)?,
        "table.board_avatar_pattern" => {
            let seed = a["seed"]
                .as_u64()
                .ok_or_else(|| Fail::invalid("seed integer required"))? as u32;
            let p = store::set_avatar_pattern(db, req_str(a, "principal")?, seed)?;
            json!({"principal": p})
        }
        "table.board_presence" => {
            let pr = store::update_presence(
                db,
                req_str(a, "principal")?,
                req_str(a, "status")?,
                opt_str(a, "status_text").unwrap_or(""),
            )?;
            bh.emit(json!({"type": "presence.updated", "principal": req_str(a, "principal")?, "presence": pr}));
            json!({"presence": pr})
        }
        "table.board_ping_trust" => {
            let target = req_str(a, "principal")?;
            if let Some(tu) = opt_str(a, "trusted_user") {
                store::set_trusted_user(db, target, tu, a["allow"].as_bool().unwrap_or(true))?
            } else {
                let trust = PingTrust::parse(req_str(a, "ping_trust")?)?;
                store::set_ping_trust(db, target, trust)?
            }
        }

        "table.board_channels" => {
            let viewer = opt_str(a, "viewer").unwrap_or("owner");
            let channels = store::list_channels(db, viewer, a["include_archived"].as_bool().unwrap_or(false))?;
            let groups = store::list_channel_groups(db)?;
            json!({"channels": channels, "groups": groups})
        }
        "table.board_channel_create" => {
            let pm = opt_str(a, "posting_mode")
                .map(PostingMode::parse)
                .transpose()?
                .unwrap_or_default();
            let ch = store::create_channel(
                db,
                req_str(a, "name")?,
                opt_str(a, "description").unwrap_or(""),
                a["private"].as_bool().unwrap_or(false),
                pm,
                opt_str(a, "group_id"),
                opt_str(a, "creator").unwrap_or("owner"),
            )?;
            bh.emit(json!({"type": "channel.created", "channel": ch}));
            json!({"channel": ch})
        }
        "table.board_channel_update" => {
            let pm = opt_str(a, "posting_mode").map(PostingMode::parse).transpose()?;
            let ch = store::update_channel(
                db,
                req_str(a, "channel")?,
                opt_str(a, "name"),
                opt_str(a, "description"),
                a["archived"].as_bool(),
                pm,
            )?;
            bh.emit(json!({"type": "channel.updated", "channel": ch}));
            json!({"channel": ch})
        }
        "table.board_channel_info" => store::channel_info(db, req_str(a, "channel")?)?,
        "table.board_channel_member" => {
            let add = a["add"].as_bool().unwrap_or(true);
            let actor = opt_str(a, "actor").unwrap_or("owner");
            if a["dm_agent"].as_bool().unwrap_or(false) {
                store::set_dm_agent(db, req_str(a, "channel")?, req_str(a, "principal")?, add, actor)?;
            } else {
                store::set_channel_member(db, req_str(a, "channel")?, req_str(a, "principal")?, add, actor)?;
            }
            json!({"ok": true})
        }
        "table.board_group_create" => {
            let g = store::create_channel_group(db, req_str(a, "name")?, a["position"].as_i64())?;
            json!({"group": g})
        }
        "table.board_group_move" => {
            store::move_channel_to_group(db, req_str(a, "channel")?, opt_str(a, "group_id"))?;
            json!({"ok": true})
        }
        "table.board_dm_open" => {
            let dm = store::open_dm(db, opt_str(a, "me").unwrap_or("owner"), req_str(a, "with")?)?;
            json!({"channel": dm})
        }
        "table.board_dm_hide" => {
            store::set_dm_hidden(
                db,
                req_str(a, "channel")?,
                opt_str(a, "principal").unwrap_or("owner"),
                a["hidden"].as_bool().unwrap_or(true),
            )?;
            json!({"ok": true})
        }
        "table.board_doc_get" => {
            let ch = req_str(a, "channel")?;
            let doc = store::get_channel_doc(db, ch, a["version"].as_i64())?;
            let versions = store::list_channel_doc_versions(db, ch)?;
            json!({"doc": doc, "versions": versions})
        }
        "table.board_doc_put" => {
            let doc = store::put_channel_doc(
                db,
                req_str(a, "channel")?,
                req_str(a, "body")?,
                opt_str(a, "editor").unwrap_or("owner"),
            )?;
            bh.emit(json!({"type": "doc.updated", "doc": doc}));
            json!({"doc": doc})
        }

        "table.board_messages" => store::list_messages(
            db,
            req_str(a, "channel")?,
            opt_str(a, "viewer").unwrap_or("owner"),
            a["after"].as_i64(),
            a["before"].as_i64(),
            a["limit"].as_u64().unwrap_or(100) as usize,
            a["top_level"].as_bool().unwrap_or(false),
            opt_str(a, "thread"),
        )?,
        "table.board_message_get" => {
            store::get_message(db, req_str(a, "message_id")?, opt_str(a, "viewer").unwrap_or("owner"))?
        }
        "table.board_post" => {
            let atts: Vec<String> = a["attachments"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let msg = store::post_message(
                db,
                PostInput {
                    channel: req_str(a, "channel")?,
                    sender: opt_str(a, "sender").unwrap_or("owner"),
                    body: req_str(a, "body")?,
                    reply_to: opt_str(a, "reply_to"),
                    idempotency_key: opt_str(a, "idempotency_key"),
                    attachment_ids: &atts,
                    linked_table_id: opt_str(a, "linked_table_id"),
                    quiet_mentions: false,
                },
            )?;
            bh.emit(json!({"type": "message.created", "message": msg}));
            json!({"message": msg})
        }
        "table.board_edit" => {
            let msg = store::edit_message(
                db,
                req_str(a, "message_id")?,
                req_str(a, "body")?,
                opt_str(a, "editor").unwrap_or("owner"),
            )?;
            bh.emit(json!({"type": "message.edited", "message": msg}));
            json!({"message": msg})
        }
        "table.board_revisions" => {
            let revs = store::list_revisions(db, req_str(a, "message_id")?)?;
            json!({"revisions": revs})
        }
        "table.board_delete" => {
            let mid = req_str(a, "message_id")?;
            store::delete_message(db, mid)?;
            bh.emit(json!({"type": "message.deleted", "message_id": mid}));
            json!({"deleted": mid})
        }
        "table.board_react" => {
            let msg = store::toggle_reaction(
                db,
                req_str(a, "message_id")?,
                opt_str(a, "principal").unwrap_or("owner"),
                req_str(a, "emoji")?,
                a["add"].as_bool(),
            )?;
            bh.emit(json!({"type": "reaction.updated", "message": msg}));
            json!({"message": msg})
        }
        "table.board_progress" => {
            let mid = req_str(a, "message_id")?;
            if a["log_only"].as_bool().unwrap_or(false) {
                let log = store::get_progress_log(db, mid)?;
                json!({"log": log})
            } else {
                let pr = store::set_progress(
                    db,
                    mid,
                    opt_str(a, "state").unwrap_or("running"),
                    opt_str(a, "stage").unwrap_or(""),
                    opt_str(a, "detail").unwrap_or(""),
                    a["percent"].as_f64(),
                )?;
                bh.emit(json!({"type": "progress.updated", "message_id": mid, "progress": pr}));
                json!({"progress": pr})
            }
        }
        "table.board_spin_off" => {
            let msg = store::create_spin_off(
                db,
                req_str(a, "source_message_id")?,
                opt_str(a, "dest_channel"),
                opt_str(a, "sender").unwrap_or("owner"),
                opt_str(a, "title"),
                opt_str(a, "body"),
                opt_str(a, "idempotency_key"),
            )?;
            bh.emit(json!({"type": "message.created", "message": msg}));
            json!({"message": msg})
        }
        "table.board_spin_off_rename" => store::rename_spin_off(db, req_str(a, "message_id")?, req_str(a, "title")?)?,
        "table.board_spin_offs" => {
            if let Some(rep) = opt_str(a, "share_reply_id") {
                let msg = store::share_spin_off_to_parent(db, rep, opt_str(a, "sender").unwrap_or("owner"))?;
                bh.emit(json!({"type": "message.created", "message": msg}));
                json!({"message": msg})
            } else {
                let links = store::list_spin_offs(db, req_str(a, "root_message_id")?)?;
                json!({"spin_offs": links})
            }
        }

        "table.board_pin" => {
            let ch = req_str(a, "channel")?;
            if a["list"].as_bool().unwrap_or(false) || opt_str(a, "message_id").is_none() {
                let pins = store::list_channel_pins(db, ch, opt_str(a, "actor").unwrap_or("owner"))?;
                json!({"pins": pins})
            } else {
                store::set_channel_pin(
                    db,
                    ch,
                    req_str(a, "message_id")?,
                    a["pin"].as_bool().unwrap_or(true),
                    opt_str(a, "actor").unwrap_or("owner"),
                )?;
                json!({"ok": true})
            }
        }
        "table.board_threads" => {
            let principal = opt_str(a, "principal").unwrap_or("owner");
            if let Some(ag) = opt_str(a, "delegate_agent") {
                store::set_pin_delegate(db, principal, ag, a["allow_delegate"].as_bool().unwrap_or(true))?;
                json!({"ok": true})
            } else if let Some(tid) = opt_str(a, "thread_root_id") {
                let ch = req_str(a, "channel")?;
                store::set_personal_thread_pin(db, principal, ch, tid, a["pin"].as_bool().unwrap_or(true), principal)?;
                json!({"ok": true})
            } else {
                store::list_personal_threads(db, principal, a["summary"].as_bool().unwrap_or(false))?
            }
        }
        "table.board_subscribe" => store::set_thread_subscription(
            db,
            opt_str(a, "principal").unwrap_or("owner"),
            req_str(a, "thread_root_id")?,
            req_str(a, "mode")?,
        )?,
        "table.board_read" => {
            let principal = opt_str(a, "principal").unwrap_or("owner");
            if a["all"].as_bool().unwrap_or(false) {
                let n = store::mark_all_read(db, principal)?;
                json!({"marked_channels": n})
            } else if let Some(tid) = opt_str(a, "thread_root_id") {
                let s = store::mark_thread_read(db, principal, tid)?;
                json!({"last_read_seq": s})
            } else {
                let s = store::mark_channel_read(db, principal, req_str(a, "channel")?, a["seq"].as_i64())?;
                json!({"last_read_seq": s})
            }
        }
        "table.board_activity" => {
            let items = store::list_activity(
                db,
                opt_str(a, "principal").unwrap_or("owner"),
                a["unread_only"].as_bool().unwrap_or(false),
                a["limit"].as_u64().unwrap_or(50) as usize,
            )?;
            json!({"items": items})
        }
        "table.board_mention_candidates" => {
            let items = store::mention_candidates(db, req_str(a, "channel")?, opt_str(a, "query").unwrap_or(""))?;
            json!({"candidates": items})
        }

        "table.board_tasks" => {
            let owner = opt_str(a, "owner").unwrap_or("owner");
            if a["mark_read"].as_bool().unwrap_or(false) {
                let n = extras::mark_tasks_read(db, owner)?;
                json!({"marked": n})
            } else {
                let items = extras::list_tasks(db, owner, opt_str(a, "status"))?;
                let unread = extras::task_unread_count(db, owner)?;
                json!({"tasks": items, "unread": unread})
            }
        }
        "table.board_task_put" => {
            let opts: Vec<String> = a["options"]
                .as_array()
                .map(|arr| arr.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            let item = extras::put_task(
                db,
                opt_str(a, "key"),
                opt_str(a, "owner").unwrap_or("owner"),
                opt_str(a, "creator").unwrap_or("misty"),
                req_str(a, "title")?,
                opt_str(a, "body").unwrap_or(""),
                opt_str(a, "kind").unwrap_or("question"),
                opt_str(a, "priority").unwrap_or("normal"),
                &opts,
                opt_str(a, "source_channel"),
                opt_str(a, "source_message_id"),
            )?;
            bh.emit(json!({"type": "task.updated", "task": item}));
            json!({"task": item})
        }
        "table.board_task_act" => {
            let tid = req_str(a, "task_id")?;
            let action = req_str(a, "action")?;
            let item = if action == "move" {
                let pos = a["position"]
                    .as_i64()
                    .ok_or_else(|| Fail::invalid("position integer required"))?;
                extras::move_task(db, tid, pos)?
            } else {
                extras::act_on_task(
                    db,
                    tid,
                    action,
                    opt_str(a, "answer"),
                    opt_str(a, "actor").unwrap_or("owner"),
                )?
            };
            bh.emit(json!({"type": "task.updated", "task": item}));
            json!({"task": item})
        }
        "table.board_summary" => match req_str(a, "action")? {
            "request" => {
                let sr = extras::request_summary(
                    db,
                    req_str(a, "channel")?,
                    req_str(a, "thread_root_id")?,
                    opt_str(a, "through_id"),
                    opt_str(a, "requested_by").unwrap_or("owner"),
                    opt_str(a, "agent").unwrap_or("scribe"),
                )?;
                bh.emit(json!({"type": "summary.requested", "summary": sr}));
                json!({"summary": sr})
            }
            "list" => {
                let items = extras::list_summaries(db, req_str(a, "thread_root_id")?)?;
                json!({"summaries": items})
            }
            "submit" => {
                let sr = extras::submit_summary_result(db, req_str(a, "summary_id")?, req_str(a, "body")?)?;
                bh.emit(json!({"type": "summary.completed", "summary": sr}));
                json!({"summary": sr})
            }
            "cancel" => {
                extras::cancel_summary(db, req_str(a, "summary_id")?)?;
                json!({"ok": true})
            }
            other => return Err(Fail::invalid(format!("unknown summary action {other:?}"))),
        },
        "table.board_attachment_put" => {
            let bytes = decode_b64(req_str(a, "content_base64")?)?;
            let info = extras::put_attachment(
                db,
                req_str(a, "channel")?,
                opt_str(a, "uploader").unwrap_or("owner"),
                req_str(a, "filename")?,
                opt_str(a, "mime_type").unwrap_or("application/octet-stream"),
                &bytes,
            )?;
            json!({"attachment": info})
        }
        "table.board_storage" => match req_str(a, "action")? {
            "list" => {
                let files = extras::list_storage_files(db, req_str(a, "handle")?)?;
                json!({"files": files})
            }
            "put" => {
                let bytes = decode_b64(req_str(a, "content_base64")?)?;
                let file = extras::put_storage_file(
                    db,
                    req_str(a, "handle")?,
                    req_str(a, "path")?,
                    opt_str(a, "mime_type").unwrap_or("application/octet-stream"),
                    &bytes,
                )?;
                json!({"file": file})
            }
            other => return Err(Fail::invalid(format!("unknown storage action {other:?}"))),
        },
        "table.board_search" => {
            let hits = extras::search_messages(
                db,
                req_str(a, "query")?,
                opt_str(a, "channel"),
                opt_str(a, "sender"),
                a["has_attachments"].as_bool().unwrap_or(false),
                a["limit"].as_u64().unwrap_or(40) as usize,
            )?;
            json!({"hits": hits})
        }
        "table.board_transfer" => match req_str(a, "action")? {
            "export" => {
                let bundle = extras::export_channel(db, req_str(a, "channel")?)?;
                json!({"bundle": bundle})
            }
            "import" => {
                let bundle: TransferBundle = serde_json::from_value(a["bundle"].clone())
                    .map_err(|e| Fail::invalid(format!("invalid bundle JSON: {e}")))?;
                extras::import_channel(db, req_str(a, "channel")?, &bundle)?
            }
            other => return Err(Fail::invalid(format!("unknown transfer action {other:?}"))),
        },
        "table.board_analytics" => extras::analytics(
            db,
            a["days"].as_i64().unwrap_or(7),
            a["top_k"].as_u64().unwrap_or(10) as usize,
            bh.open_streams(),
        )?,
        "table.board_backup" => {
            let fname = opt_str(a, "filename")
                .map(|s| s.replace(['/', '\\'], "_"))
                .unwrap_or_else(|| format!("board-{}.db", super::model::now_ms()));
            let dest = home.join("table").join("backups").join(&fname);
            let bytes = db.backup(&dest)?;
            json!({"path": dest.to_string_lossy(), "bytes": bytes})
        }
        "table.board_guide" => json!({"markdown": super::agent_guide()}),

        // ---- RoundTable Bridge ----
        "table.board_escalate_to_table" => {
            let mid = req_str(a, "message_id")?;
            let got = store::get_message(db, mid, "p_owner")?;
            let src_body = got["message"]["body"].as_str().unwrap_or("");
            let src_ch = got["message"]["channel_id"].as_str().unwrap_or("ch_general");
            let root_id = got["message"]["thread_root_id"].as_str().unwrap_or(mid);

            let goal = format!(
                "Board escalation ({mid}): {}",
                src_body.chars().take(600).collect::<String>()
            );
            let title: String = src_body
                .lines()
                .next()
                .unwrap_or("Board escalation")
                .chars()
                .take(80)
                .collect();
            let mut build_args = json!({"goal": goal, "title": title});
            if let Some(pb) = opt_str(a, "playbook") {
                build_args["playbook"] = json!(pb);
            } else {
                build_args["agents"] = json!(["moderator", "critic", "engineer"]);
            }
            if let Some(st) = opt_str(a, "strategy") {
                build_args["strategy"] = json!(st);
            }
            if let Some(vr) = opt_str(a, "vote_rule") {
                build_args["vote_rule"] = json!(vr);
            }
            if let Some(m) = opt_str(a, "model") {
                build_args["model"] = json!(m);
            }
            let t = table_ops::build(&build_args)?;
            let strategy_name = t.strategy.name();
            let rule_name = t.vote_rule.name();
            let live = table_engine::adopt(home, t)?;
            let tid = live.snapshot().id.clone();

            let notice = store::post_message(
                db,
                PostInput {
                    channel: src_ch,
                    sender: opt_str(a, "sender").unwrap_or("owner"),
                    body: &format!(
                        "Escalated this thread to RoundTable deliberation `{tid}` ({strategy_name} / {rule_name})."
                    ),
                    reply_to: Some(root_id),
                    idempotency_key: None,
                    attachment_ids: &[],
                    linked_table_id: Some(&tid),
                    quiet_mentions: false,
                },
            )?;
            bh.emit(json!({"type": "message.created", "message": notice}));
            json!({"table_id": tid, "notice": notice})
        }
        "table.board_publish_verdict" => {
            let tid = req_str(a, "table_id")?;
            let live = table_engine::live(home, tid)?;
            let snap = live.snapshot();
            let target_ch = opt_str(a, "channel").unwrap_or("deliberations");
            let verdict_line = match &snap.verdict {
                Some(v) => format!(
                    "**Verdict: {}** (approve {}, reject {}, abstain {}, decided by {})

{}",
                    v.outcome, v.approve, v.reject, v.abstain, v.decided_by, v.summary
                ),
                None => format!("RoundTable `{tid}` is currently in state `{:?}`.", snap.state),
            };
            let body = format!(
                "### RoundTable: {}

{verdict_line}",
                snap.title
            );
            let posted = store::post_message(
                db,
                PostInput {
                    channel: target_ch,
                    sender: opt_str(a, "sender").unwrap_or("judge"),
                    body: &body,
                    reply_to: opt_str(a, "reply_to"),
                    idempotency_key: None,
                    attachment_ids: &[],
                    linked_table_id: Some(tid),
                    quiet_mentions: false,
                },
            )?;
            bh.emit(json!({"type": "message.created", "message": posted}));
            json!({"message": posted})
        }
        _ => return Err(Fail::not_found(format!("no board operation {id}"))),
    })
}

// ---- Dedicated REST, SSE, Long-Poll and Binary Routes ----------------------------------------------------------------

async fn board_stream(State(hub): State<Hub>) -> Result<Response, ApiError> {
    let bh = super::get(&hub.engine.home)?;
    let mut rx = bh.subscribe();
    let events = async_stream::stream! {
        yield Ok::<_, Infallible>(Event::default().event("hello").data(json!({"type": "hello", "board": true}).to_string()));
        loop {
            match rx.recv().await {
                Ok(v) => {
                    let kind = v["type"].as_str().unwrap_or("event").to_string();
                    yield Ok(Event::default().event(kind).data(v.to_string()));
                }
                Err(RecvError::Lagged(n)) => {
                    yield Ok(Event::default().event("lagged").data(json!({"type": "lagged", "missed": n}).to_string()));
                }
                Err(RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(events).keep_alive(KeepAlive::default()).into_response())
}

async fn long_poll_messages(
    State(hub): State<Hub>,
    AxPath(channel): AxPath<String>,
    AxQuery(q): AxQuery<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let bh = super::get(&hub.engine.home)?;
    let after = q.get("after").and_then(|v| v.parse::<i64>().ok());
    let before = q.get("before").and_then(|v| v.parse::<i64>().ok());
    let limit = q.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(100);
    let top_level = q.get("top_level").is_some_and(|v| v == "true" || v == "1");
    let thread = q.get("thread").map(String::as_str);
    let wait_secs = q.get("wait").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0).min(30);
    let viewer = q.get("viewer").map(String::as_str).unwrap_or("owner");

    let mut rx = if wait_secs > 0 { Some(bh.subscribe()) } else { None };
    let res = store::list_messages(&bh.db, &channel, viewer, after, before, limit, top_level, thread)?;
    let empty = res["messages"].as_array().is_some_and(|a| a.is_empty());
    if !empty || wait_secs == 0 {
        return Ok(axum::Json(res).into_response());
    }

    if let Some(ref mut receiver) = rx {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(wait_secs);
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline - now, receiver.recv()).await {
                Ok(Ok(ev)) if ev["type"] == "message.created" => {
                    let fresh =
                        store::list_messages(&bh.db, &channel, viewer, after, before, limit, top_level, thread)?;
                    if !fresh["messages"].as_array().is_some_and(|a| a.is_empty()) {
                        return Ok(axum::Json(fresh).into_response());
                    }
                }
                Ok(Ok(_)) => continue,
                _ => break,
            }
        }
    }
    Ok(axum::Json(res).into_response())
}

async fn download_attachment(State(hub): State<Hub>, AxPath(att_id): AxPath<String>) -> Result<Response, ApiError> {
    let bh = super::get(&hub.engine.home)?;
    let (info, bytes) = extras::get_attachment(&bh.db, &att_id)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        info.mime_type
            .parse()
            .unwrap_or_else(|_| "application/octet-stream".parse().unwrap()),
    );
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    let disp = format!("inline; filename=\"{}\"", info.filename.replace('"', "_"));
    if let Ok(v) = disp.parse() {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn put_avatar_raw(
    State(hub): State<Hub>,
    AxPath(principal): AxPath<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let bh = super::get(&hub.engine.home)?;
    let mime = store::set_avatar(&bh.db, &principal, &body)?;
    Ok(axum::Json(json!({"ok": true, "mime_type": mime})).into_response())
}

async fn get_avatar_raw(State(hub): State<Hub>, AxPath(principal): AxPath<String>) -> Result<Response, ApiError> {
    let bh = super::get(&hub.engine.home)?;
    let (mime, bytes) = store::get_avatar(&bh.db, &principal)?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        mime.parse().unwrap_or_else(|_| "image/png".parse().unwrap()),
    );
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    Ok((StatusCode::OK, headers, bytes).into_response())
}

async fn get_guide() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        super::agent_guide(),
    )
}

pub fn routes() -> Router<Hub> {
    Router::new()
        .route("/v1/table/board/stream", get(board_stream))
        .route("/v1/table/board/channels/:id/messages", get(long_poll_messages))
        .route("/v1/table/board/attachments/:id", get(download_attachment))
        .route(
            "/v1/table/board/principals/:id/avatar",
            get(get_avatar_raw).put(put_avatar_raw),
        )
        .route("/v1/table/board/guide", get(get_guide))
}
