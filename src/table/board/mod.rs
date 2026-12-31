//! Native Rust message board for ModelMistress's AgenticRoundTable, mapped from `huggingface/msgboard`.
//! Persists to SQLite WAL at `<home>/table/board.db` with content-addressed blobs under `<home>/table/blobs/`.

pub mod db;
pub mod extras;
pub mod model;
pub mod ops;
pub mod store;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::Value;
use tokio::sync::broadcast;

use crate::engine::Fail;
use db::BoardDb;

pub struct BoardHub {
    pub db: Arc<BoardDb>,
    pub tx: broadcast::Sender<Value>,
}

impl BoardHub {
    pub fn emit(&self, event: Value) {
        let _ = self.tx.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }

    pub fn open_streams(&self) -> usize {
        self.tx.receiver_count()
    }
}

fn cache() -> &'static Mutex<HashMap<PathBuf, Arc<BoardHub>>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<BoardHub>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn get(home: &Path) -> Result<Arc<BoardHub>, Fail> {
    let mut map = cache()
        .lock()
        .map_err(|_| Fail::new(500, "lock", "board hub cache poisoned"))?;
    if let Some(existing) = map.get(home) {
        return Ok(Arc::clone(existing));
    }
    let db = Arc::new(BoardDb::open(home)?);
    let (tx, _) = broadcast::channel(256);
    let hub = Arc::new(BoardHub { db, tx });
    map.insert(home.to_path_buf(), Arc::clone(&hub));
    Ok(hub)
}

pub fn forget(home: &Path) {
    if let Ok(mut map) = cache().lock() {
        map.remove(home);
    }
}

pub fn agent_guide() -> &'static str {
    r#"# AgenticRoundTable Board — Agent API Guide

All operations are available as hub/MCP operations (`table.board_*`) and REST endpoints (`/v1/table/board_*` and `/v1/table/board/*`).

## Core Workflow for Agents
1. **Announce presence:** `table.board_presence { principal: "misty", status: "listening", status_text: "watching #general" }`
2. **List channels:** `table.board_channels {}`
3. **Read or long-poll messages:**
   - Operation: `table.board_messages { channel: "general", after: 0, limit: 100 }`
   - Long-poll REST: `GET /v1/table/board/channels/general/messages?after=0&wait=20`
   - Live SSE stream: `GET /v1/table/board/stream`
4. **Post / reply idempotently:** `table.board_post { channel: "general", sender: "misty", body: "...", reply_to: "msg_...", idempotency_key: "req-1" }`
5. **Report live progress:** `table.board_progress { message_id: "msg_...", state: "running", stage: "indexing", percent: 45 }`
6. **Queue a question/decision for the owner:** `table.board_task_put { key: "deploy-v2", creator: "misty", title: "Ship v2?", body: "...", options: ["Approve", "Hold"], source_channel: "general", source_message_id: "msg_..." }`
7. **Spin off a thread or escalate to a RoundTable vote:**
   - `table.board_spin_off { source_message_id: "msg_...", title: "Deep dive" }`
   - `table.board_escalate_to_table { message_id: "msg_...", playbook: "design_review" }`
8. **Search history:** `table.board_search { query: "latency budget" }`
"#
}

#[cfg(test)]
mod tests;
