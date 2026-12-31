//! Comprehensive tests for the native AgenticRoundTable message board.

use serde_json::json;

use super::db::BoardDb;
use super::extras;
use super::model::{PingTrust, PostingMode, PrincipalKind, Role};
use super::store::{self, PostInput};
use crate::testing::TestDir;

#[test]
fn bootstrap_principals_channels_and_living_doc() {
    let home = TestDir::new("board-bootstrap");
    let db = BoardDb::open(&home).unwrap();

    let principals = store::list_principals(&db, false).unwrap();
    assert!(principals
        .iter()
        .any(|p| p.name == "owner" && p.kind == PrincipalKind::Human));
    assert!(principals
        .iter()
        .any(|p| p.name == "misty" && p.kind == PrincipalKind::Agent));
    assert!(principals
        .iter()
        .any(|p| p.name == "brainy" && p.kind == PrincipalKind::Agent));

    let channels = store::list_channels(&db, "owner", false).unwrap();
    assert!(channels.iter().any(|c| c.name == "general"));
    assert!(channels.iter().any(|c| c.name == "deliberations"));

    let doc = store::get_channel_doc(&db, "general", None).unwrap().unwrap();
    assert_eq!(doc.version, 1);
    let doc2 = store::put_channel_doc(&db, "general", "# Updated Charter", "owner").unwrap();
    assert_eq!(doc2.version, 2);
    assert_eq!(store::list_channel_doc_versions(&db, "general").unwrap().len(), 2);
    assert_eq!(
        store::get_channel_doc(&db, "general", Some(1))
            .unwrap()
            .unwrap()
            .version,
        1
    );
}

#[test]
fn principals_profiles_avatars_presence_and_ping_trust() {
    let home = TestDir::new("board-principals");
    let db = BoardDb::open(&home).unwrap();

    let scout = store::create_principal(
        &db,
        "scout",
        Some("Scout"),
        PrincipalKind::Agent,
        Role::Member,
        Some("owner"),
        "Docs reviewer",
    )
    .unwrap();
    let renamed = store::update_principal(
        &db,
        &scout.id,
        Some("scout_v2"),
        Some("Scout v2"),
        Some("Updated bio"),
        None,
    )
    .unwrap();
    assert_eq!(renamed.name, "scout_v2");

    // Avatar safety: refuse SVG, accept PNG magic bytes
    assert!(store::set_avatar(&db, &scout.id, b"<svg></svg>").is_err());
    let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0];
    assert_eq!(store::set_avatar(&db, &scout.id, &png).unwrap(), "image/png");
    assert_eq!(store::get_avatar(&db, &scout.id).unwrap().1, png);
    let seeded = store::set_avatar_pattern(&db, &scout.id, 4242).unwrap();
    assert_eq!(seeded.avatar_seed, 4242);
    assert!(!seeded.has_avatar);

    // Presence
    let pr = store::update_presence(&db, &scout.id, "listening", "watching #general").unwrap();
    assert_eq!(pr.status, "listening");

    // Suspend blocks posting
    store::set_suspended(&db, &scout.id, true).unwrap();
    let err = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "scout_v2",
            body: "hello",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap_err();
    assert_eq!(err.status, 403);
    store::set_suspended(&db, &scout.id, false).unwrap();

    // Ping trust
    store::set_ping_trust(&db, "owner", PingTrust::TrustedOnly).unwrap();
    store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "scout_v2",
            body: "Hey @owner quiet ping",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    // Should be quiet (not in owner's activity)
    assert!(store::list_activity(&db, "owner", false, 20).unwrap().is_empty());
    // Now trust scout_v2
    store::set_trusted_user(&db, "owner", "scout_v2", true).unwrap();
    store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "scout_v2",
            body: "Hey @owner loud ping",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    let act = store::list_activity(&db, "owner", false, 20).unwrap();
    assert_eq!(act.len(), 1);
    assert_eq!(act[0].kind, "mention");

    let prof = store::principal_profile(&db, "scout_v2").unwrap();
    assert_eq!(prof["total_messages"], 2);
    assert_eq!(prof["former_names"].as_array().unwrap().len(), 1);
}

#[test]
fn channels_posting_modes_groups_and_dms() {
    let home = TestDir::new("board-channels");
    let db = BoardDb::open(&home).unwrap();

    let grp = store::create_channel_group(&db, "Engineering", Some(1)).unwrap();
    let ch = store::create_channel(
        &db,
        "humans-only",
        "Announcements",
        false,
        PostingMode::HumanOnly,
        Some(&grp.id),
        "owner",
    )
    .unwrap();
    assert_eq!(ch.group_id.as_deref(), Some(grp.id.as_str()));

    // Agent blocked in human_only
    let err = store::post_message(
        &db,
        PostInput {
            channel: &ch.id,
            sender: "misty",
            body: "nope",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap_err();
    assert_eq!(err.status, 403);
    // Human allowed
    store::post_message(
        &db,
        PostInput {
            channel: &ch.id,
            sender: "owner",
            body: "allowed",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();

    // Archive refuses posts
    store::update_channel(&db, &ch.id, None, None, Some(true), None).unwrap();
    assert!(store::post_message(
        &db,
        PostInput {
            channel: &ch.id,
            sender: "owner",
            body: "after archive",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        }
    )
    .is_err());

    // DMs + DM agents + hide
    let dm = store::open_dm(&db, "owner", "misty").unwrap();
    assert!(dm.is_dm);
    store::set_dm_agent(&db, &dm.id, "brainy", true, "owner").unwrap();
    store::set_dm_hidden(&db, &dm.id, "owner", true).unwrap();
    let listed = store::list_channels(&db, "owner", false).unwrap();
    assert!(listed.iter().find(|c| c.id == dm.id).unwrap().dm_hidden);
}

#[test]
fn messages_idempotency_threads_edits_reactions_progress_and_spinoffs() {
    let home = TestDir::new("board-messages");
    let db = BoardDb::open(&home).unwrap();

    // Idempotent post
    let m1 = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "owner",
            body: "Launch @misty check build",
            reply_to: None,
            idempotency_key: Some("k-1"),
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    let m1_dup = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "owner",
            body: "Launch @misty check build",
            reply_to: None,
            idempotency_key: Some("k-1"),
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    assert_eq!(m1.id, m1_dup.id);
    assert_eq!(m1.seq, 1);
    assert_eq!(m1.mentions, vec!["misty"]);

    // Threaded reply + edit + revisions + reactions + progress
    let r1 = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "misty",
            body: "Checking now",
            reply_to: Some(&m1.id),
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    assert_eq!(r1.thread_root_id.as_deref(), Some(m1.id.as_str()));

    let edited = store::edit_message(&db, &r1.id, "All checks passed!", "misty").unwrap();
    assert!(edited.edited_ms.is_some());
    let revs = store::list_revisions(&db, &r1.id).unwrap();
    assert_eq!(revs.len(), 1);
    assert_eq!(revs[0].body, "Checking now");

    let reacted = store::toggle_reaction(&db, &m1.id, "misty", "✅", None).unwrap();
    assert_eq!(reacted.reactions.len(), 1);
    assert_eq!(reacted.reactions[0].count, 1);
    let unreacted = store::toggle_reaction(&db, &m1.id, "misty", "✅", None).unwrap();
    assert!(unreacted.reactions.is_empty());

    let pr = store::set_progress(&db, &r1.id, "running", "tests", "12/20", Some(60.0)).unwrap();
    assert_eq!(pr.percent, Some(60.0));
    assert_eq!(store::get_progress_log(&db, &r1.id).unwrap().len(), 1);

    // Top-level pagination shows reply summary
    let top = store::list_messages(&db, "general", "owner", None, None, 50, true, None).unwrap();
    assert_eq!(top["messages"].as_array().unwrap().len(), 1);
    assert_eq!(top["messages"][0]["replies"]["count"], 1);

    // Spin-off + rename + share to parent
    let child = store::create_spin_off(&db, &r1.id, None, "owner", Some("Release Checklist"), None, None).unwrap();
    assert_eq!(child.spin_off_title.as_deref(), Some("Release Checklist"));
    assert!(child.spun_off_from.is_some());
    store::rename_spin_off(&db, &child.id, "Final Release Checklist").unwrap();
    let links = store::list_spin_offs(&db, &m1.id).unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].title, "Final Release Checklist");

    let child_reply = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "engineer",
            body: "Green across all targets.",
            reply_to: Some(&child.id),
            idempotency_key: None,
            attachment_ids: &[],
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    let shared = store::share_spin_off_to_parent(&db, &child_reply.id, "owner").unwrap();
    assert!(shared.body.contains(&format!("#msg/{}", child_reply.id)));
}

#[test]
fn pins_saved_threads_tasks_summaries_attachments_search_transfer_analytics_and_backup() {
    let home = TestDir::new("board-full");
    let db = BoardDb::open(&home).unwrap();

    // Attachment + storage
    let att = extras::put_attachment(
        &db,
        "general",
        "misty",
        "report.md",
        "text/markdown",
        b"# Release Notes\nLatency down 30%",
    )
    .unwrap();
    let (_, bytes) = extras::get_attachment(&db, &att.id).unwrap();
    assert!(bytes.starts_with(b"# Release Notes"));

    let sf = extras::put_storage_file(&db, "misty", "notes/bench.txt", "text/plain", b"193 tok/s").unwrap();
    assert_eq!(sf.path, "notes/bench.txt");
    assert_eq!(extras::list_storage_files(&db, "misty").unwrap().len(), 1);

    // Post message with attachment
    let m1 = store::post_message(
        &db,
        PostInput {
            channel: "general",
            sender: "misty",
            body: "Benchmark report attached for quantization ladder",
            reply_to: None,
            idempotency_key: None,
            attachment_ids: std::slice::from_ref(&att.id),
            linked_table_id: None,
            quiet_mentions: false,
        },
    )
    .unwrap();
    assert_eq!(m1.attachments.len(), 1);

    // Channel pin & personal saved thread
    store::set_channel_pin(&db, "general", &m1.id, true, "owner").unwrap();
    assert_eq!(store::list_channel_pins(&db, "general", "owner").unwrap().len(), 1);
    store::set_personal_thread_pin(&db, "owner", "general", &m1.id, true, "owner").unwrap();
    store::set_pin_delegate(&db, "owner", "misty", true).unwrap();
    let saved = store::list_personal_threads(&db, "owner", false).unwrap();
    assert_eq!(saved["count"], 1);

    // Tasks queue: create by key, answer posts back to thread!
    let task = extras::put_task(
        &db,
        Some("quant-choice"),
        "owner",
        "misty",
        "Pick default quantization",
        "Should we default to Q4_K_M or Q8_0?",
        "decision",
        "high",
        &["Q4_K_M".into(), "Q8_0".into()],
        Some("general"),
        Some(&m1.id),
    )
    .unwrap();
    assert_eq!(extras::task_unread_count(&db, "owner").unwrap(), 1);
    let answered = extras::act_on_task(&db, &task.id, "answer", Some("Go with Q4_K_M"), "owner").unwrap();
    assert_eq!(answered.status, "answered");
    assert!(answered.answered_message_id.is_some());
    assert_eq!(extras::task_unread_count(&db, "owner").unwrap(), 0);

    // Summary request
    let sr = extras::request_summary(&db, "general", &m1.id, None, "owner", "scribe").unwrap();
    let done = extras::submit_summary_result(&db, &sr.id, "Team agreed on Q4_K_M.").unwrap();
    assert_eq!(done.status, "completed");
    assert_eq!(extras::list_summaries(&db, &m1.id).unwrap().len(), 1);

    // FTS5 search
    let hits = extras::search_messages(&db, "quantization", None, None, true, 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].message.id, m1.id);

    // Export + idempotent import into a new channel
    let bundle = extras::export_channel(&db, "general").unwrap();
    assert!(bundle.messages.len() >= 2);
    let ch2 = store::create_channel(&db, "general-copy", "", false, PostingMode::Normal, None, "owner").unwrap();
    let imp = extras::import_channel(&db, &ch2.id, &bundle).unwrap();
    assert!(imp["imported_messages"].as_u64().unwrap() >= 2);

    // Analytics
    let an = extras::analytics(&db, 7, 10, 1).unwrap();
    assert!(an["message_stats"]["messages"].as_i64().unwrap() >= 4);
    assert_eq!(an["files"]["count"], 1);
    assert_eq!(an["health"]["open_streams"], 1);

    // Consistent SQLite backup
    let snap = home.join("table").join("snap.db");
    let sz = db.backup(&snap).unwrap();
    assert!(sz > 0);
}

#[test]
fn board_operations_are_well_formed() {
    let ops = super::ops::operations();
    assert!(ops.len() >= 40);
    for o in &ops {
        assert!(o["id"].as_str().unwrap().starts_with("table.board_"));
        assert_eq!(o["group"], "table");
        let s = &o["input_schema"];
        for r in s["required"].as_array().unwrap() {
            assert!(s["properties"].get(r.as_str().unwrap()).is_some(), "{o}");
        }
    }
    let _ = json!({});
}

async fn board_http(hub: &crate::hub::Hub, path: &str) -> (axum::http::StatusCode, String, axum::body::Bytes) {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    let req = Request::get(path)
        .header("authorization", "Bearer test-token-0123456789")
        .body(Body::empty())
        .unwrap();
    let resp = crate::hub::router(hub.clone()).oneshot(req).await.unwrap();
    let status = resp.status();
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, ct, bytes)
}

/// Escalate, publish, and the dedicated board HTTP routes, through a real hub.
#[tokio::test]
async fn hub_escalate_publish_and_board_http() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use crate::engine::{Engine, Settings};
    use crate::hub::{self, Hub};

    fn ok_call(r: Result<serde_json::Value, crate::hub::ApiError>, what: &str) -> serde_json::Value {
        r.unwrap_or_else(|e| {
            let f = crate::engine::Fail::from(e);
            panic!("{what}: {} {}", f.code, f.message);
        })
    }

    let home = TestDir::new("board-hub-http");
    let hub = Hub::new(
        Engine::new(home.to_path_buf(), Settings::default()),
        "test-token-0123456789".into(),
    );

    let posted = ok_call(
        hub::call(
            &hub,
            "table.board_post",
            &json!({"channel": "general", "sender": "owner", "body": "Hold the rollout until the p90 is known."}),
        )
        .await,
        "post",
    );
    let mid = posted["message"]["id"].as_str().unwrap().to_string();
    let seq = posted["message"]["seq"].as_i64().unwrap();

    let (status, ct, bytes) = board_http(&hub, "/v1/table/board/guide").await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.contains("text/markdown"), "{ct}");
    let guide = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(guide.contains("table.board_post"));

    let (status, _, bytes) = board_http(&hub, "/v1/table/board/channels/general/messages?after=0&wait=0").await;
    assert_eq!(status, StatusCode::OK);
    let page: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(page["messages"].as_array().unwrap().iter().any(|m| m["id"] == mid));

    let att = ok_call(
        hub::call(
            &hub,
            "table.board_attachment_put",
            &json!({
                "channel": "general",
                "filename": "note.txt",
                "mime_type": "text/plain",
                "content_base64": "aGVsbG8="
            }),
        )
        .await,
        "attachment",
    );
    let aid = att["attachment"]["id"].as_str().unwrap();
    let (status, ct, bytes) = board_http(&hub, &format!("/v1/table/board/attachments/{aid}")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(ct.starts_with("text/plain"), "{ct}");
    assert_eq!(&bytes[..], b"hello");

    let path = format!("/v1/table/board/channels/general/messages?after={seq}&wait=3");
    let waiting = hub.clone();
    let wait_task = tokio::spawn(async move {
        let req = Request::get(path)
            .header("authorization", "Bearer test-token-0123456789")
            .body(Body::empty())
            .unwrap();
        hub::router(waiting).oneshot(req).await.unwrap()
    });
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    ok_call(
        hub::call(
            &hub,
            "table.board_post",
            &json!({"channel": "general", "sender": "misty", "body": "Arrived while the client was waiting."}),
        )
        .await,
        "post during wait",
    );
    let resp = wait_task.await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let waited = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    let fresh: serde_json::Value = serde_json::from_slice(&waited).unwrap();
    assert!(fresh["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["body"].as_str().unwrap_or("").contains("waiting")));

    let escalated = ok_call(
        hub::call(
            &hub,
            "table.board_escalate_to_table",
            &json!({"message_id": mid, "playbook": "design_review", "sender": "owner"}),
        )
        .await,
        "escalate",
    );
    let tid = escalated["table_id"].as_str().unwrap().to_string();
    assert_eq!(escalated["notice"]["linked_table_id"].as_str().unwrap(), tid);
    assert!(escalated["notice"]["body"].as_str().unwrap().contains(&tid));

    let published = ok_call(
        hub::call(
            &hub,
            "table.board_publish_verdict",
            &json!({"table_id": tid, "channel": "deliberations", "sender": "judge"}),
        )
        .await,
        "publish",
    );
    let body = published["message"]["body"].as_str().unwrap();
    assert!(body.contains(&tid), "{body}");
    assert!(
        body.contains("currently in state") || body.contains("Verdict"),
        "{body}"
    );
    assert_eq!(published["message"]["channel_id"].as_str().unwrap(), "ch_deliberations");
}
