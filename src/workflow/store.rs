//! SQLite durability for workflows. Every step's checkpoint and every finished tool call is committed
//! before the executor moves on, in WAL mode, so a crash loses at most the attempt that was in flight.
//! A finished idempotent attempt is a row in `step_executions`. Resume reads that row and does not call
//! the tool again.

use std::path::Path;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::types::{WorkflowGraph, WorkflowState};
use super::{now_ms, WorkflowError};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS workflows (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    definition TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
    id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    status TEXT NOT NULL,
    state_json TEXT NOT NULL,
    current_node TEXT NOT NULL DEFAULT '',
    error TEXT NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    parent_run_id TEXT NOT NULL DEFAULT '',
    parent_checkpoint_id TEXT NOT NULL DEFAULT '',
    tokens INTEGER NOT NULL DEFAULT 0,
    cost_micros INTEGER NOT NULL DEFAULT 0,
    steps INTEGER NOT NULL DEFAULT 0,
    tool_calls INTEGER NOT NULL DEFAULT 0,
    active_ms INTEGER NOT NULL DEFAULT 0,
    definition_json TEXT NOT NULL,
    input_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runs_status ON runs(status);
CREATE TABLE IF NOT EXISTS checkpoints (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    node_id TEXT NOT NULL,
    phase TEXT NOT NULL,
    body_json TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    UNIQUE(run_id, seq)
);
CREATE INDEX IF NOT EXISTS checkpoints_run ON checkpoints(run_id, node_id, phase);
CREATE TABLE IF NOT EXISTS step_executions (
    idempotency_key TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    iteration INTEGER NOT NULL,
    status TEXT NOT NULL,
    result_json TEXT NOT NULL,
    accounted INTEGER NOT NULL DEFAULT 0,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    iteration INTEGER NOT NULL,
    prompt TEXT NOT NULL,
    status TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL,
    decided_ms INTEGER NOT NULL DEFAULT 0,
    UNIQUE(run_id, node_id, iteration)
);
CREATE TABLE IF NOT EXISTS audit_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL DEFAULT '',
    ts_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    message TEXT NOT NULL,
    detail_json TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    spec_json TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    next_fire_ms INTEGER NOT NULL DEFAULT 0,
    last_fire_ms INTEGER NOT NULL DEFAULT 0,
    input_json TEXT NOT NULL,
    token TEXT NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS schedules_due ON schedules(enabled, next_fire_ms);
CREATE TABLE IF NOT EXISTS run_memory (
    run_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value_json TEXT NOT NULL,
    updated_ms INTEGER NOT NULL,
    PRIMARY KEY (run_id, key)
);
CREATE TABLE IF NOT EXISTS events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL,
    ts_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_run ON events(run_id, id);
";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunSummary {
    pub id: String,
    pub workflow_id: String,
    pub status: String,
    pub current_node: String,
    pub error: String,
    pub steps: u64,
    pub tokens: u64,
    pub tool_calls: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredRun {
    pub id: String,
    pub workflow_id: String,
    pub status: String,
    pub state: WorkflowState,
    pub current_node: String,
    pub error: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub parent_run_id: String,
    pub parent_checkpoint_id: String,
    pub tokens: u64,
    pub cost_micros: u64,
    pub steps: u64,
    pub tool_calls: u64,
    pub active_ms: u64,
    pub definition: WorkflowGraph,
    pub input: Value,
}

/// One frame of a nested execution. The last frame is the node the checkpoint is about.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Frame {
    pub prefix: String,
    pub node_id: String,
    pub state: WorkflowState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub run_id: String,
    pub seq: i64,
    pub node_id: String,
    pub phase: String,
    pub created_ms: i64,
    pub stack: Vec<Frame>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepRow {
    pub key: String,
    pub run_id: String,
    pub node_id: String,
    pub iteration: u64,
    pub status: String,
    pub result: Value,
    pub accounted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub run_id: String,
    pub node_id: String,
    pub iteration: u64,
    pub prompt: String,
    pub status: String,
    pub note: String,
    pub created_ms: i64,
    pub decided_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRow {
    pub id: i64,
    pub run_id: String,
    pub ts_ms: i64,
    pub kind: String,
    pub message: String,
    pub detail: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub id: String,
    pub workflow_id: String,
    pub kind: String,
    pub spec: Value,
    pub enabled: bool,
    pub next_fire_ms: i64,
    pub last_fire_ms: i64,
    pub input: Value,
    pub token: String,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEvent {
    pub id: i64,
    pub run_id: String,
    pub ts_ms: i64,
    pub kind: String,
    pub data: Value,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self, WorkflowError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA busy_timeout=5000;",
        )?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn upsert_workflow(&self, graph: &WorkflowGraph) -> Result<(), WorkflowError> {
        let now = now_ms();
        let definition = serde_json::to_string(graph)?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO workflows (id, name, description, definition, created_ms, updated_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, description=excluded.description,
               definition=excluded.definition, updated_ms=excluded.updated_ms",
            params![graph.id, graph.name, graph.description, definition, now],
        )?;
        Ok(())
    }

    pub fn get_workflow(&self, id: &str) -> Result<Option<WorkflowGraph>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT definition FROM workflows WHERE id=?1")?;
        let row = stmt.query_row(params![id], |r| r.get::<_, String>(0)).optional()?;
        match row {
            Some(text) => Ok(Some(serde_json::from_str(&text)?)),
            None => Ok(None),
        }
    }

    pub fn list_workflows(&self) -> Result<Vec<WorkflowSummary>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, name, description, updated_ms FROM workflows ORDER BY updated_ms DESC")?;
        let rows = stmt.query_map([], |r| {
            Ok(WorkflowSummary {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                updated_ms: r.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(WorkflowError::from)
    }

    pub fn delete_workflow(&self, id: &str) -> Result<bool, WorkflowError> {
        let conn = self.conn.lock();
        Ok(conn.execute("DELETE FROM workflows WHERE id=?1", params![id])? > 0)
    }

    pub fn insert_run(&self, run: &StoredRun) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO runs (id, workflow_id, status, state_json, current_node, error, created_ms, updated_ms,
               parent_run_id, parent_checkpoint_id, tokens, cost_micros, steps, tool_calls, active_ms,
               definition_json, input_json)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                run.id,
                run.workflow_id,
                run.status,
                serde_json::to_string(&run.state)?,
                run.current_node,
                run.error,
                run.created_ms,
                run.updated_ms,
                run.parent_run_id,
                run.parent_checkpoint_id,
                run.tokens as i64,
                run.cost_micros as i64,
                run.steps as i64,
                run.tool_calls as i64,
                run.active_ms as i64,
                serde_json::to_string(&run.definition)?,
                serde_json::to_string(&run.input)?,
            ],
        )?;
        Ok(())
    }

    pub fn get_run(&self, id: &str) -> Result<Option<StoredRun>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, workflow_id, status, state_json, current_node, error, created_ms, updated_ms,
                    parent_run_id, parent_checkpoint_id, tokens, cost_micros, steps, tool_calls, active_ms,
                    definition_json, input_json
             FROM runs WHERE id=?1",
        )?;
        let row = stmt.query_row(params![id], read_run).optional()?;
        match row {
            Some(run) => Ok(Some(run?)),
            None => Ok(None),
        }
    }

    pub fn list_runs(&self, limit: i64) -> Result<Vec<RunSummary>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, workflow_id, status, current_node, error, steps, tokens, tool_calls, created_ms, updated_ms
             FROM runs ORDER BY created_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(RunSummary {
                id: r.get(0)?,
                workflow_id: r.get(1)?,
                status: r.get(2)?,
                current_node: r.get(3)?,
                error: r.get(4)?,
                steps: r.get::<_, i64>(5)? as u64,
                tokens: r.get::<_, i64>(6)? as u64,
                tool_calls: r.get::<_, i64>(7)? as u64,
                created_ms: r.get(8)?,
                updated_ms: r.get(9)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(WorkflowError::from)
    }

    pub fn update_run(&self, run: &StoredRun) -> Result<(), WorkflowError> {
        let now = now_ms();
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE runs SET status=?2, state_json=?3, current_node=?4, error=?5, updated_ms=?6,
               tokens=?7, cost_micros=?8, steps=?9, tool_calls=?10, active_ms=?11
             WHERE id=?1",
            params![
                run.id,
                run.status,
                serde_json::to_string(&run.state)?,
                run.current_node,
                run.error,
                now,
                run.tokens as i64,
                run.cost_micros as i64,
                run.steps as i64,
                run.tool_calls as i64,
                run.active_ms as i64,
            ],
        )?;
        Ok(())
    }

    pub fn runs_with_status(&self, status: &str) -> Result<Vec<String>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id FROM runs WHERE status=?1 ORDER BY created_ms")?;
        let rows = stmt.query_map(params![status], |r| r.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>().map_err(WorkflowError::from)
    }

    pub fn add_checkpoint(
        &self,
        run_id: &str,
        node_id: &str,
        phase: &str,
        stack: &[Frame],
    ) -> Result<Checkpoint, WorkflowError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM checkpoints WHERE run_id=?1",
            params![run_id],
            |r| r.get(0),
        )?;
        let id = uuid::Uuid::new_v4().to_string();
        let created = now_ms();
        let body = serde_json::to_string(stack)?;
        tx.execute(
            "INSERT INTO checkpoints (id, run_id, seq, node_id, phase, body_json, created_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![id, run_id, seq, node_id, phase, body, created],
        )?;
        tx.commit()?;
        Ok(Checkpoint {
            id,
            run_id: run_id.to_string(),
            seq,
            node_id: node_id.to_string(),
            phase: phase.to_string(),
            created_ms: created,
            stack: stack.to_vec(),
        })
    }

    pub fn last_checkpoint(&self, run_id: &str) -> Result<Option<Checkpoint>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, seq, node_id, phase, body_json, created_ms
             FROM checkpoints WHERE run_id=?1 ORDER BY seq DESC LIMIT 1",
        )?;
        let row = stmt.query_row(params![run_id], read_checkpoint).optional()?;
        match row {
            Some(cp) => Ok(Some(cp?)),
            None => Ok(None),
        }
    }

    pub fn list_checkpoints(&self, run_id: &str) -> Result<Vec<Checkpoint>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, seq, node_id, phase, body_json, created_ms
             FROM checkpoints WHERE run_id=?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![run_id], read_checkpoint)?;
        rows.collect::<Result<Vec<_>, _>>()?.into_iter().collect()
    }

    pub fn get_checkpoint(&self, id: &str) -> Result<Option<Checkpoint>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt =
            conn.prepare("SELECT id, run_id, seq, node_id, phase, body_json, created_ms FROM checkpoints WHERE id=?1")?;
        let row = stmt.query_row(params![id], read_checkpoint).optional()?;
        match row {
            Some(cp) => Ok(Some(cp?)),
            None => Ok(None),
        }
    }

    pub fn after_count(&self, run_id: &str, node_id: &str) -> Result<u64, WorkflowError> {
        let conn = self.conn.lock();
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM checkpoints WHERE run_id=?1 AND node_id=?2 AND phase='after'",
            params![run_id, node_id],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn step_rows(&self, run_id: &str) -> Result<Vec<StepRow>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT idempotency_key, run_id, node_id, iteration, status, result_json, accounted
             FROM step_executions WHERE run_id=?1 ORDER BY created_ms",
        )?;
        let rows = stmt.query_map(params![run_id], read_step)?;
        rows.collect::<Result<Vec<_>, _>>()?.into_iter().collect()
    }

    pub fn get_step(&self, key: &str) -> Result<Option<StepRow>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT idempotency_key, run_id, node_id, iteration, status, result_json, accounted
             FROM step_executions WHERE idempotency_key=?1",
        )?;
        let row = stmt.query_row(params![key], read_step).optional()?;
        match row {
            Some(step) => Ok(Some(step?)),
            None => Ok(None),
        }
    }

    pub fn put_step(&self, step: &StepRow) -> Result<(), WorkflowError> {
        let now = now_ms();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO step_executions (idempotency_key, run_id, node_id, iteration, status, result_json, accounted, created_ms, updated_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?8)
             ON CONFLICT(idempotency_key) DO UPDATE SET status=excluded.status, result_json=excluded.result_json,
               accounted=excluded.accounted, updated_ms=excluded.updated_ms",
            params![
                step.key,
                step.run_id,
                step.node_id,
                step.iteration as i64,
                step.status,
                serde_json::to_string(&step.result)?,
                step.accounted as i64,
                now,
            ],
        )?;
        Ok(())
    }

    pub fn approval_for(&self, run_id: &str, node_id: &str, iteration: u64) -> Result<Option<Approval>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, node_id, iteration, prompt, status, note, created_ms, decided_ms
             FROM approvals WHERE run_id=?1 AND node_id=?2 AND iteration=?3",
        )?;
        let row = stmt
            .query_row(params![run_id, node_id, iteration as i64], read_approval)
            .optional()?;
        match row {
            Some(a) => Ok(Some(a?)),
            None => Ok(None),
        }
    }

    pub fn insert_approval(&self, approval: &Approval) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO approvals (id, run_id, node_id, iteration, prompt, status, note, created_ms, decided_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                approval.id,
                approval.run_id,
                approval.node_id,
                approval.iteration as i64,
                approval.prompt,
                approval.status,
                approval.note,
                approval.created_ms,
                approval.decided_ms,
            ],
        )?;
        Ok(())
    }

    pub fn get_approval(&self, id: &str) -> Result<Option<Approval>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, node_id, iteration, prompt, status, note, created_ms, decided_ms FROM approvals WHERE id=?1",
        )?;
        let row = stmt.query_row(params![id], read_approval).optional()?;
        match row {
            Some(a) => Ok(Some(a?)),
            None => Ok(None),
        }
    }

    pub fn list_approvals(&self, status: Option<&str>) -> Result<Vec<Approval>, WorkflowError> {
        let conn = self.conn.lock();
        let sql = if status.is_some() {
            "SELECT id, run_id, node_id, iteration, prompt, status, note, created_ms, decided_ms
             FROM approvals WHERE status=?1 ORDER BY created_ms"
        } else {
            "SELECT id, run_id, node_id, iteration, prompt, status, note, created_ms, decided_ms
             FROM approvals ORDER BY created_ms DESC LIMIT 200"
        };
        let mut stmt = conn.prepare(sql)?;
        let map = |r: &rusqlite::Row<'_>| read_approval(r);
        let collected = if let Some(status) = status {
            stmt.query_map(params![status], map)?.collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map([], map)?.collect::<Result<Vec<_>, _>>()?
        };
        collected.into_iter().collect()
    }

    pub fn decide_approval(&self, id: &str, status: &str, note: &str) -> Result<Option<Approval>, WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE approvals SET status=?2, note=?3, decided_ms=?4 WHERE id=?1 AND status='pending'",
            params![id, status, note, now_ms()],
        )?;
        drop(conn);
        self.get_approval(id)
    }

    pub fn audit(&self, run_id: &str, kind: &str, message: &str, detail: &Value) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO audit_log (run_id, ts_ms, kind, message, detail_json) VALUES (?1,?2,?3,?4,?5)",
            params![run_id, now_ms(), kind, message, serde_json::to_string(detail)?],
        )?;
        Ok(())
    }

    pub fn list_audit(&self, run_id: &str) -> Result<Vec<AuditRow>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, ts_ms, kind, message, detail_json FROM audit_log WHERE run_id=?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            let detail: String = r.get(5)?;
            Ok(AuditRow {
                id: r.get(0)?,
                run_id: r.get(1)?,
                ts_ms: r.get(2)?,
                kind: r.get(3)?,
                message: r.get(4)?,
                detail: serde_json::from_str(&detail).unwrap_or(Value::Null),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(WorkflowError::from)
    }

    pub fn memory_get(&self, run_id: &str, key: &str) -> Result<Option<Value>, WorkflowError> {
        let conn = self.conn.lock();
        let text: Option<String> = conn
            .query_row(
                "SELECT value_json FROM run_memory WHERE run_id=?1 AND key=?2",
                params![run_id, key],
                |r| r.get(0),
            )
            .optional()?;
        match text {
            Some(text) => Ok(Some(serde_json::from_str(&text)?)),
            None => Ok(None),
        }
    }

    pub fn memory_set(&self, run_id: &str, key: &str, value: &Value) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO run_memory (run_id, key, value_json, updated_ms) VALUES (?1,?2,?3,?4)
             ON CONFLICT(run_id, key) DO UPDATE SET value_json=excluded.value_json, updated_ms=excluded.updated_ms",
            params![run_id, key, serde_json::to_string(value)?, now_ms()],
        )?;
        Ok(())
    }

    pub fn add_event(&self, run_id: &str, kind: &str, data: &Value) -> Result<RunEvent, WorkflowError> {
        let ts = now_ms();
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO events (run_id, ts_ms, kind, payload_json) VALUES (?1,?2,?3,?4)",
            params![run_id, ts, kind, serde_json::to_string(data)?],
        )?;
        let id = conn.last_insert_rowid();
        Ok(RunEvent {
            id,
            run_id: run_id.to_string(),
            ts_ms: ts,
            kind: kind.to_string(),
            data: data.clone(),
        })
    }

    pub fn events_after(&self, run_id: &str, after: i64) -> Result<Vec<RunEvent>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, run_id, ts_ms, kind, payload_json FROM events WHERE run_id=?1 AND id>?2 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![run_id, after], |r| {
            let payload: String = r.get(4)?;
            Ok(RunEvent {
                id: r.get(0)?,
                run_id: r.get(1)?,
                ts_ms: r.get(2)?,
                kind: r.get(3)?,
                data: serde_json::from_str(&payload).unwrap_or(Value::Null),
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(WorkflowError::from)
    }

    pub fn upsert_schedule(&self, schedule: &Schedule) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO schedules (id, workflow_id, kind, spec_json, enabled, next_fire_ms, last_fire_ms, input_json, token, created_ms)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(id) DO UPDATE SET workflow_id=excluded.workflow_id, kind=excluded.kind, spec_json=excluded.spec_json,
               enabled=excluded.enabled, next_fire_ms=excluded.next_fire_ms, input_json=excluded.input_json, token=excluded.token",
            params![
                schedule.id,
                schedule.workflow_id,
                schedule.kind,
                serde_json::to_string(&schedule.spec)?,
                schedule.enabled as i64,
                schedule.next_fire_ms,
                schedule.last_fire_ms,
                serde_json::to_string(&schedule.input)?,
                schedule.token,
                schedule.created_ms,
            ],
        )?;
        Ok(())
    }

    pub fn list_schedules(&self) -> Result<Vec<Schedule>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, workflow_id, kind, spec_json, enabled, next_fire_ms, last_fire_ms, input_json, token, created_ms
             FROM schedules ORDER BY created_ms",
        )?;
        let rows = stmt.query_map([], read_schedule)?;
        rows.collect::<Result<Vec<_>, _>>()?.into_iter().collect()
    }

    pub fn get_schedule(&self, id: &str) -> Result<Option<Schedule>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, workflow_id, kind, spec_json, enabled, next_fire_ms, last_fire_ms, input_json, token, created_ms
             FROM schedules WHERE id=?1",
        )?;
        let row = stmt.query_row(params![id], read_schedule).optional()?;
        match row {
            Some(s) => Ok(Some(s?)),
            None => Ok(None),
        }
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool, WorkflowError> {
        let conn = self.conn.lock();
        Ok(conn.execute("DELETE FROM schedules WHERE id=?1", params![id])? > 0)
    }

    pub fn due_schedules(&self, now: i64) -> Result<Vec<Schedule>, WorkflowError> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, workflow_id, kind, spec_json, enabled, next_fire_ms, last_fire_ms, input_json, token, created_ms
             FROM schedules WHERE enabled=1 AND kind!='webhook' AND next_fire_ms>0 AND next_fire_ms<=?1",
        )?;
        let rows = stmt.query_map(params![now], read_schedule)?;
        rows.collect::<Result<Vec<_>, _>>()?.into_iter().collect()
    }

    pub fn mark_schedule_fired(&self, id: &str, next_fire_ms: i64, enabled: bool) -> Result<(), WorkflowError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE schedules SET last_fire_ms=?2, next_fire_ms=?3, enabled=?4 WHERE id=?1",
            params![id, now_ms(), next_fire_ms, enabled as i64],
        )?;
        Ok(())
    }
}

fn read_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StoredRun, WorkflowError>> {
    let state: String = r.get(3)?;
    let definition: String = r.get(15)?;
    let input: String = r.get(16)?;
    Ok(StoredRun::parse(r, &state, &definition, &input))
}

impl StoredRun {
    fn parse(r: &rusqlite::Row<'_>, state: &str, definition: &str, input: &str) -> Result<Self, WorkflowError> {
        Ok(Self {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            status: r.get(2)?,
            state: serde_json::from_str(state)?,
            current_node: r.get(4)?,
            error: r.get(5)?,
            created_ms: r.get(6)?,
            updated_ms: r.get(7)?,
            parent_run_id: r.get(8)?,
            parent_checkpoint_id: r.get(9)?,
            tokens: r.get::<_, i64>(10)? as u64,
            cost_micros: r.get::<_, i64>(11)? as u64,
            steps: r.get::<_, i64>(12)? as u64,
            tool_calls: r.get::<_, i64>(13)? as u64,
            active_ms: r.get::<_, i64>(14)? as u64,
            definition: serde_json::from_str(definition)?,
            input: serde_json::from_str(input)?,
        })
    }
}

fn read_checkpoint(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Checkpoint, WorkflowError>> {
    let body: String = r.get(5)?;
    Ok((|| {
        Ok(Checkpoint {
            id: r.get(0)?,
            run_id: r.get(1)?,
            seq: r.get(2)?,
            node_id: r.get(3)?,
            phase: r.get(4)?,
            created_ms: r.get(6)?,
            stack: serde_json::from_str(&body)?,
        })
    })())
}

fn read_step(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<StepRow, WorkflowError>> {
    let result: String = r.get(5)?;
    Ok((|| {
        Ok(StepRow {
            key: r.get(0)?,
            run_id: r.get(1)?,
            node_id: r.get(2)?,
            iteration: r.get::<_, i64>(3)? as u64,
            status: r.get(4)?,
            result: serde_json::from_str(&result)?,
            accounted: r.get::<_, i64>(6)? != 0,
        })
    })())
}

fn read_approval(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Approval, WorkflowError>> {
    Ok((|| {
        Ok(Approval {
            id: r.get(0)?,
            run_id: r.get(1)?,
            node_id: r.get(2)?,
            iteration: r.get::<_, i64>(3)? as u64,
            prompt: r.get(4)?,
            status: r.get(5)?,
            note: r.get(6)?,
            created_ms: r.get(7)?,
            decided_ms: r.get(8)?,
        })
    })())
}

fn read_schedule(r: &rusqlite::Row<'_>) -> rusqlite::Result<Result<Schedule, WorkflowError>> {
    let spec: String = r.get(3)?;
    let input: String = r.get(7)?;
    Ok((|| {
        Ok(Schedule {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            kind: r.get(2)?,
            spec: serde_json::from_str(&spec)?,
            enabled: r.get::<_, i64>(4)? != 0,
            next_fire_ms: r.get(5)?,
            last_fire_ms: r.get(6)?,
            input: serde_json::from_str(&input)?,
            token: r.get(8)?,
            created_ms: r.get(9)?,
        })
    })())
}
