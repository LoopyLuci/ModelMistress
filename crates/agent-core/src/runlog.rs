//! The run log: what was asked for, where the choice came from, and hashes of the texts. No text is ever written.

use std::io::Write;
use std::path::Path;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::class::RunClass;
use crate::record::{RunRecord, Usage};
use crate::task::Effort;

/// Where a requested model or effort came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The task named it.
    Task,
    /// The lane's setting.
    Lane,
    /// The router or the `auto` rule chose it.
    #[default]
    Routed,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Lane => "lane",
            Self::Routed => "routed",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Requested<'a> {
    pub model: Option<&'a str>,
    pub model_source: Source,
    pub effort_source: Source,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub at: DateTime<Utc>,
    pub task_id: String,
    pub attempt: u32,
    pub lane: String,
    pub requested_model: Option<String>,
    pub model_source: Source,
    pub effort: Effort,
    pub effort_source: Source,
    /// The model that answered, where it was said.
    pub model: Option<String>,
    pub class: RunClass,
    pub exit_code: i32,
    pub seconds: i64,
    pub usage: Usage,
    pub denied_tool_calls: u32,
    pub brief_sha256: String,
    pub report_sha256: String,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// The record's warnings are left out: they can quote a provider's words.
pub fn entry(record: &RunRecord, requested: Requested<'_>, brief: &str, report: &str) -> LogEntry {
    LogEntry {
        at: record.ended_at,
        task_id: record.task_id.clone(),
        attempt: record.attempt,
        lane: record.lane.clone(),
        requested_model: requested.model.map(str::to_string),
        model_source: requested.model_source,
        effort: record.effort,
        effort_source: requested.effort_source,
        model: record.model.clone(),
        class: record.class,
        exit_code: record.class.exit_code(),
        seconds: (record.ended_at - record.started_at).num_seconds(),
        usage: record.usage.clone(),
        denied_tool_calls: record.denied_tool_calls,
        brief_sha256: sha256_hex(brief.as_bytes()),
        report_sha256: sha256_hex(report.as_bytes()),
    }
}

/// The one line that says where a run went; `None` when the caller asked for quiet.
pub fn route_line(entry: &LogEntry, quiet: bool) -> Option<String> {
    if quiet {
        return None;
    }
    let model = entry
        .model
        .as_deref()
        .or(entry.requested_model.as_deref())
        .unwrap_or("default");
    let effort = serde_json::to_value(entry.effort).ok()?;
    Some(format!(
        "route: lane={} model={model} ({}) effort={} ({}) class={}",
        entry.lane,
        entry.model_source.as_str(),
        effort.as_str()?,
        entry.effort_source.as_str(),
        entry.class.as_str()
    ))
}

/// One JSON line. The folder is made if it is missing.
pub fn append(path: &Path, entry: &LogEntry) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> RunRecord {
        RunRecord {
            task_id: "t1".into(),
            attempt: 2,
            lane: "codex".into(),
            provider: None,
            model: None,
            effort: Effort::High,
            sandbox: None,
            class: RunClass::Ok,
            started_at: DateTime::from_timestamp(100, 0).unwrap(),
            ended_at: DateTime::from_timestamp(160, 0).unwrap(),
            usage: Usage::default(),
            denied_tool_calls: 1,
            warnings: vec!["canary-warning".into()],
        }
    }

    #[test]
    fn runlog_holds_hashes_and_no_text() {
        let requested = Requested {
            model: Some("m1"),
            model_source: Source::Task,
            effort_source: Source::Routed,
        };
        let logged = entry(&record(), requested, "canary-brief", "abc");
        assert_eq!((logged.seconds, logged.exit_code), (60, 0));
        assert_eq!(
            logged.report_sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("logs/runs.jsonl");
        append(&path, &logged).unwrap();
        append(&path, &logged).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(!written.contains("canary"));
        let lines: Vec<LogEntry> = written.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines, [logged.clone(), logged]);
    }

    #[test]
    fn runlog_route_line_and_quiet() {
        let logged = entry(&record(), Requested::default(), "b", "r");
        assert_eq!(
            route_line(&logged, false).unwrap(),
            "route: lane=codex model=default (routed) effort=high (routed) class=ok"
        );
        assert_eq!(route_line(&logged, true), None);
    }
}
