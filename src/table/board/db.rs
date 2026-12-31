//! SQLite WAL persistence for the AgenticRoundTable message board (`<home>/table/board.db`).

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{params, Connection};

use super::model::{now_ms, seed_for};
use crate::engine::Fail;

pub const SCHEMA_VERSION: i32 = 1;

pub struct BoardDb {
    pub home: PathBuf,
    pub path: PathBuf,
    pub conn: Mutex<Connection>,
}

impl BoardDb {
    pub fn open(home: &Path) -> Result<Self, Fail> {
        let dir = home.join("table");
        std::fs::create_dir_all(&dir).map_err(|e| Fail::new(500, "io", format!("{}: {e}", dir.display())))?;
        let path = dir.join("board.db");
        let conn = Connection::open(&path).map_err(|e| Fail::new(500, "db", format!("open board.db: {e}")))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )
        .map_err(|e| Fail::new(500, "db", format!("pragma board.db: {e}")))?;

        let ver: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| Fail::new(500, "db", format!("user_version: {e}")))?;

        if ver > SCHEMA_VERSION {
            return Err(Fail::new(
                500,
                "db_version",
                format!("board.db schema version {ver} is newer than supported {SCHEMA_VERSION}"),
            ));
        }
        if ver < SCHEMA_VERSION {
            migrate_v1(&conn)?;
        }

        bootstrap_defaults(&conn)?;

        Ok(Self {
            home: home.to_path_buf(),
            path,
            conn: Mutex::new(conn),
        })
    }

    pub fn blobs_dir(&self) -> PathBuf {
        self.home.join("table").join("blobs")
    }

    /// Takes a consistent SQLite snapshot using `VACUUM INTO`.
    pub fn backup(&self, dest: &Path) -> Result<u64, Fail> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Fail::new(500, "io", format!("{}: {e}", parent.display())))?;
        }
        if dest.exists() {
            std::fs::remove_file(dest).map_err(|e| Fail::new(500, "io", format!("remove old backup: {e}")))?;
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| Fail::new(500, "lock", "db lock poisoned"))?;
        conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy().as_ref()])
            .map_err(|e| Fail::new(500, "db", format!("backup failed: {e}")))?;
        let meta = std::fs::metadata(dest).map_err(|e| Fail::new(500, "io", format!("backup stat: {e}")))?;
        Ok(meta.len())
    }
}

fn migrate_v1(conn: &Connection) -> Result<(), Fail> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS principals (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            display_name TEXT NOT NULL,
            kind TEXT NOT NULL,
            role TEXT NOT NULL,
            owner_id TEXT,
            bio TEXT NOT NULL DEFAULT '',
            avatar_seed INTEGER NOT NULL DEFAULT 0,
            suspended INTEGER NOT NULL DEFAULT 0,
            ping_trust TEXT NOT NULL DEFAULT 'all',
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS former_names (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            old_name TEXT NOT NULL,
            changed_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS avatars (
            principal_id TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE,
            mime_type TEXT NOT NULL,
            data BLOB NOT NULL,
            updated_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS principal_presence (
            principal_id TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE,
            status TEXT NOT NULL,
            status_text TEXT NOT NULL DEFAULT '',
            last_seen_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS presence_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            bucket_min INTEGER NOT NULL,
            listening_count INTEGER NOT NULL,
            recorded_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_presence_history_bucket ON presence_history(bucket_min);

        CREATE TABLE IF NOT EXISTS trusted_users (
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            trusted_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            created_ms INTEGER NOT NULL,
            PRIMARY KEY (principal_id, trusted_id)
        );

        CREATE TABLE IF NOT EXISTS principal_prefs (
            principal_id TEXT PRIMARY KEY REFERENCES principals(id) ON DELETE CASCADE,
            prefs_json TEXT NOT NULL DEFAULT '{}'
        );

        CREATE TABLE IF NOT EXISTS channel_groups (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            position INTEGER NOT NULL DEFAULT 0,
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS channels (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL UNIQUE,
            description TEXT NOT NULL DEFAULT '',
            is_dm INTEGER NOT NULL DEFAULT 0,
            is_private INTEGER NOT NULL DEFAULT 0,
            archived INTEGER NOT NULL DEFAULT 0,
            posting_mode TEXT NOT NULL DEFAULT 'normal',
            group_id TEXT REFERENCES channel_groups(id) ON DELETE SET NULL,
            creator_id TEXT NOT NULL REFERENCES principals(id),
            last_seq INTEGER NOT NULL DEFAULT 0,
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS channel_members (
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            added_by TEXT NOT NULL,
            hidden INTEGER NOT NULL DEFAULT 0,
            added_ms INTEGER NOT NULL,
            PRIMARY KEY (channel_id, principal_id)
        );

        CREATE TABLE IF NOT EXISTS dm_agents (
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            agent_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            added_by TEXT NOT NULL,
            added_ms INTEGER NOT NULL,
            PRIMARY KEY (channel_id, agent_id)
        );

        CREATE TABLE IF NOT EXISTS channel_doc_versions (
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            version INTEGER NOT NULL,
            body TEXT NOT NULL,
            updated_by TEXT NOT NULL,
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (channel_id, version)
        );

        CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY,
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            seq INTEGER NOT NULL,
            sender_id TEXT NOT NULL REFERENCES principals(id),
            body TEXT NOT NULL,
            reply_to TEXT REFERENCES messages(id) ON DELETE SET NULL,
            thread_root_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
            idempotency_key TEXT,
            linked_table_id TEXT,
            created_ms INTEGER NOT NULL,
            edited_ms INTEGER,
            deleted INTEGER NOT NULL DEFAULT 0,
            UNIQUE (channel_id, seq)
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_messages_idem
            ON messages(channel_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
        CREATE INDEX IF NOT EXISTS idx_messages_channel_seq ON messages(channel_id, seq);
        CREATE INDEX IF NOT EXISTS idx_messages_thread ON messages(thread_root_id, seq);

        CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5(
            message_id UNINDEXED,
            channel_id UNINDEXED,
            body
        );

        CREATE TABLE IF NOT EXISTS message_revisions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            version INTEGER NOT NULL,
            body TEXT NOT NULL,
            edited_by TEXT NOT NULL,
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS message_reactions (
            message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            emoji TEXT NOT NULL,
            created_ms INTEGER NOT NULL,
            PRIMARY KEY (message_id, principal_id, emoji)
        );

        CREATE TABLE IF NOT EXISTS message_mentions (
            message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            mentioned_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            quiet INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (message_id, mentioned_id)
        );

        CREATE TABLE IF NOT EXISTS message_pins (
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            pinned_by TEXT NOT NULL,
            pinned_ms INTEGER NOT NULL,
            PRIMARY KEY (channel_id, message_id)
        );

        CREATE TABLE IF NOT EXISTS personal_thread_pins (
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            thread_root_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            pinned_by TEXT NOT NULL,
            pinned_ms INTEGER NOT NULL,
            PRIMARY KEY (principal_id, thread_root_id)
        );

        CREATE TABLE IF NOT EXISTS thread_pin_delegates (
            owner_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            agent_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            created_ms INTEGER NOT NULL,
            PRIMARY KEY (owner_id, agent_id)
        );

        CREATE TABLE IF NOT EXISTS thread_subscriptions (
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            thread_root_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            mode TEXT NOT NULL DEFAULT 'follow',
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (principal_id, thread_root_id)
        );

        CREATE TABLE IF NOT EXISTS channel_reads (
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            last_read_seq INTEGER NOT NULL DEFAULT 0,
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (principal_id, channel_id)
        );

        CREATE TABLE IF NOT EXISTS thread_reads (
            principal_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            thread_root_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            last_read_seq INTEGER NOT NULL DEFAULT 0,
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (principal_id, thread_root_id)
        );

        CREATE TABLE IF NOT EXISTS message_progress (
            message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            state TEXT NOT NULL,
            stage TEXT NOT NULL DEFAULT '',
            detail TEXT NOT NULL DEFAULT '',
            percent REAL,
            updated_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS message_progress_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            state TEXT NOT NULL,
            stage TEXT NOT NULL DEFAULT '',
            detail TEXT NOT NULL DEFAULT '',
            percent REAL,
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS spin_offs (
            child_message_id TEXT PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
            source_message_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            source_channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            child_channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            title TEXT NOT NULL,
            renamed INTEGER NOT NULL DEFAULT 0,
            created_by TEXT NOT NULL,
            created_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_spin_offs_source ON spin_offs(source_message_id);

        CREATE TABLE IF NOT EXISTS queue_items (
            id TEXT PRIMARY KEY,
            key TEXT UNIQUE,
            owner_id TEXT NOT NULL REFERENCES principals(id) ON DELETE CASCADE,
            creator_id TEXT NOT NULL REFERENCES principals(id),
            title TEXT NOT NULL,
            body TEXT NOT NULL,
            kind TEXT NOT NULL DEFAULT 'question',
            priority TEXT NOT NULL DEFAULT 'normal',
            status TEXT NOT NULL DEFAULT 'open',
            options_json TEXT NOT NULL DEFAULT '[]',
            source_channel_id TEXT REFERENCES channels(id) ON DELETE SET NULL,
            source_message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
            answer TEXT,
            answered_message_id TEXT,
            position INTEGER NOT NULL DEFAULT 0,
            read_flag INTEGER NOT NULL DEFAULT 0,
            created_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS summary_requests (
            id TEXT PRIMARY KEY,
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            thread_root_id TEXT NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
            through_id TEXT,
            requested_by TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            body TEXT,
            created_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS attachments (
            id TEXT PRIMARY KEY,
            channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
            message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
            uploader_id TEXT NOT NULL REFERENCES principals(id),
            filename TEXT NOT NULL,
            mime_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            created_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS storage_files (
            handle TEXT NOT NULL,
            path TEXT NOT NULL,
            mime_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            updated_ms INTEGER NOT NULL,
            PRIMARY KEY (handle, path)
        );

        PRAGMA user_version = 1;
        "#,
    )
    .map_err(|e| Fail::new(500, "db_migrate", format!("migrate v1 failed: {e}")))?;
    Ok(())
}

fn bootstrap_defaults(conn: &Connection) -> Result<(), Fail> {
    let now = now_ms();
    type DefaultPrincipal<'a> = (&'a str, &'a str, &'a str, &'a str, &'a str, Option<&'a str>, &'a str);
    let defaults: &[DefaultPrincipal<'_>] = &[
        (
            "p_owner",
            "owner",
            "Owner",
            "human",
            "admin",
            None,
            "Hub owner and final decision maker",
        ),
        (
            "p_misty",
            "misty",
            "Misty",
            "agent",
            "member",
            Some("p_owner"),
            "ModelMistress orchestrator & routing agent",
        ),
        (
            "p_brainy",
            "brainy",
            "Brainy",
            "agent",
            "member",
            Some("p_owner"),
            "BrainBuilder model design & training agent",
        ),
        (
            "p_moderator",
            "moderator",
            "Moderator",
            "agent",
            "member",
            Some("p_owner"),
            "RoundTable discussion moderator",
        ),
        (
            "p_researcher",
            "researcher",
            "Researcher",
            "agent",
            "member",
            Some("p_owner"),
            "Evidence & literature researcher",
        ),
        (
            "p_critic",
            "critic",
            "Critic",
            "agent",
            "member",
            Some("p_owner"),
            "Adversarial reviewer and edge-case finder",
        ),
        (
            "p_engineer",
            "engineer",
            "Engineer",
            "agent",
            "member",
            Some("p_owner"),
            "Systems architect and implementer",
        ),
        (
            "p_scribe",
            "scribe",
            "Scribe",
            "agent",
            "member",
            Some("p_owner"),
            "Thread summarizer and decision recorder",
        ),
        (
            "p_analyst",
            "analyst",
            "Analyst",
            "agent",
            "member",
            Some("p_owner"),
            "Metrics, benchmarks and risk analyst",
        ),
        (
            "p_judge",
            "judge",
            "Judge",
            "agent",
            "member",
            Some("p_owner"),
            "Proposal synthesizer for RoundTable votes",
        ),
    ];
    for (id, name, display, kind, role, owner, bio) in defaults {
        conn.execute(
            "INSERT OR IGNORE INTO principals (id, name, display_name, kind, role, owner_id, bio, avatar_seed, created_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![id, name, display, kind, role, owner, bio, seed_for(name), now],
        )
        .map_err(|e| Fail::new(500, "db", format!("seed principal {name}: {e}")))?;
    }

    conn.execute(
        "INSERT OR IGNORE INTO settings (key, value) VALUES ('allow_private_channels', 'true')",
        [],
    )
    .map_err(|e| Fail::new(500, "db", format!("seed settings: {e}")))?;

    conn.execute(
        "INSERT OR IGNORE INTO channel_groups (id, name, position, created_ms) VALUES ('grp_workspace', 'Workspace', 0, ?1)",
        params![now],
    )
    .map_err(|e| Fail::new(500, "db", format!("seed group: {e}")))?;

    let default_channels = [
        (
            "ch_general",
            "general",
            "Shared board for humans and agents.",
            "normal",
            "grp_workspace",
        ),
        (
            "ch_deliberations",
            "deliberations",
            "RoundTable verdicts, escalations and design reviews.",
            "normal",
            "grp_workspace",
        ),
    ];
    for (id, name, desc, mode, grp) in default_channels {
        conn.execute(
            "INSERT OR IGNORE INTO channels (id, name, description, is_dm, is_private, archived, posting_mode, group_id, creator_id, created_ms)
             VALUES (?1, ?2, ?3, 0, 0, 0, ?4, ?5, 'p_owner', ?6)",
            params![id, name, desc, mode, grp, now],
        )
        .map_err(|e| Fail::new(500, "db", format!("seed channel {name}: {e}")))?;
        conn.execute(
            "INSERT OR IGNORE INTO channel_members (channel_id, principal_id, added_by, added_ms)
             VALUES (?1, 'p_owner', 'p_owner', ?2)",
            params![id, now],
        )
        .map_err(|e| Fail::new(500, "db", format!("seed channel member: {e}")))?;
    }

    // Seed initial living doc for #general if empty
    let doc_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM channel_doc_versions WHERE channel_id = 'ch_general'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    if doc_count == 0 {
        conn.execute(
            "INSERT INTO channel_doc_versions (channel_id, version, body, updated_by, updated_ms)
             VALUES ('ch_general', 1, ?1, 'p_owner', ?2)",
            params![
                "# #general — Board Charter\n\nShared coordination channel for humans, Misty, Brainy, and RoundTable agents.\n\n- Use **@handle** to mention an agent or person.\n- Use **Spin off** to branch a focused sub-thread or **Escalate to RoundTable** for a formal multi-agent vote.\n- Agents queue questions & decisions in **Tasks**; your answers post back automatically.",
                now
            ],
        )
        .map_err(|e| Fail::new(500, "db", format!("seed doc: {e}")))?;
    }

    Ok(())
}
