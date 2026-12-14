//! Route metrics: what the hooks record about turns and subagent dispatches, and the summary of it. There is no
//! field for prompt text, and the names that are kept are short single lines.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Longer than any id, agent or model name.
const MAX_NAME: usize = 128;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    Turn {
        at: DateTime<Utc>,
        session: String,
        model: Option<String>,
        /// The turn's answer started with the route marker.
        route_marker: bool,
    },
    DispatchStart {
        at: DateTime<Utc>,
        session: String,
        id: String,
        agent: String,
        model: Option<String>,
    },
    DispatchEnd {
        at: DateTime<Utc>,
        session: String,
        id: String,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
    },
}

impl Event {
    fn at(&self) -> DateTime<Utc> {
        match self {
            Self::Turn { at, .. } | Self::DispatchStart { at, .. } | Self::DispatchEnd { at, .. } => *at,
        }
    }

    fn is_clean(&self) -> bool {
        let names: [Option<&str>; 4] = match self {
            Self::Turn { session, model, .. } => [Some(session), model.as_deref(), None, None],
            Self::DispatchStart {
                session,
                id,
                agent,
                model,
                ..
            } => [Some(session), Some(id), Some(agent), model.as_deref()],
            Self::DispatchEnd { session, id, .. } => [Some(session), Some(id), None, None],
        };
        names
            .into_iter()
            .flatten()
            .all(|n| n.len() <= MAX_NAME && !n.chars().any(char::is_control))
    }
}

/// Where the previous generation goes when the log is full.
fn rotated(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    name.into()
}

/// Appends one line, moving a log that would pass `max_bytes` aside first (one older generation is kept).
pub fn append(path: &Path, event: &Event, max_bytes: u64) -> std::io::Result<()> {
    if !event.is_clean() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a metrics name is too long or holds a line break",
        ));
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut line = serde_json::to_string(event)?;
    line.push('\n');
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    if size > 0 && size + line.len() as u64 > max_bytes {
        std::fs::rename(path, rotated(path))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Summary {
    pub turns: u64,
    pub turns_with_route_marker: u64,
    pub dispatches: u64,
    pub finished: u64,
    /// Over the finished dispatches.
    pub dispatch_seconds: i64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub models: BTreeMap<String, u64>,
    /// Lines that are not an event.
    pub invalid: u64,
    pub first: Option<DateTime<Utc>>,
    pub last: Option<DateTime<Utc>>,
}

/// Everything at or after `since`, from the older generation and the current log. A missing log is empty.
pub fn summary(path: &Path, since: Option<DateTime<Utc>>) -> std::io::Result<Summary> {
    let mut sum = Summary::default();
    let mut open: HashMap<(String, String), DateTime<Utc>> = HashMap::new();
    for file in [rotated(path), path.to_path_buf()] {
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            if line.trim().is_empty() {
                continue;
            }
            let event = match serde_json::from_str::<Event>(line) {
                Ok(event) if event.is_clean() => event,
                _ => {
                    sum.invalid += 1;
                    continue;
                }
            };
            let at = event.at();
            if since.is_some_and(|since| at < since) {
                continue;
            }
            sum.first = Some(sum.first.map_or(at, |f| f.min(at)));
            sum.last = Some(sum.last.map_or(at, |l| l.max(at)));
            match event {
                Event::Turn {
                    model, route_marker, ..
                } => {
                    sum.turns += 1;
                    sum.turns_with_route_marker += u64::from(route_marker);
                    if let Some(model) = model {
                        *sum.models.entry(model).or_default() += 1;
                    }
                }
                Event::DispatchStart { session, id, model, .. } => {
                    sum.dispatches += 1;
                    open.insert((session, id), at);
                    if let Some(model) = model {
                        *sum.models.entry(model).or_default() += 1;
                    }
                }
                Event::DispatchEnd {
                    session,
                    id,
                    input_tokens,
                    output_tokens,
                    ..
                } => {
                    sum.input_tokens += input_tokens.unwrap_or(0);
                    sum.output_tokens += output_tokens.unwrap_or(0);
                    if let Some(started) = open.remove(&(session, id)) {
                        sum.finished += 1;
                        sum.dispatch_seconds += (at - started).num_seconds();
                    }
                }
            }
        }
    }
    Ok(sum)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).unwrap()
    }

    fn turn(secs: i64, marker: bool) -> Event {
        Event::Turn {
            at: at(secs),
            session: "s".into(),
            model: Some("big".into()),
            route_marker: marker,
        }
    }

    #[test]
    fn metrics_summary_counts_since_a_date_and_invalid_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m/route.jsonl");
        assert_eq!(summary(&path, None).unwrap(), Summary::default());
        let start = Event::DispatchStart {
            at: at(20),
            session: "s".into(),
            id: "d1".into(),
            agent: "reader".into(),
            model: Some("small".into()),
        };
        let end = Event::DispatchEnd {
            at: at(50),
            session: "s".into(),
            id: "d1".into(),
            input_tokens: Some(7),
            output_tokens: Some(3),
        };
        for event in [turn(1, false), turn(10, true), start, end] {
            append(&path, &event, 1 << 20).unwrap();
        }
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "garbage").unwrap();
        writeln!(
            file,
            r#"{{"event":"turn","at":"2026-01-01T00:00:00Z","session":"s","model":null,"route_marker":true,"prompt":"x"}}"#
        )
        .unwrap();
        let sum = summary(&path, Some(at(5))).unwrap();
        assert_eq!((sum.turns, sum.turns_with_route_marker), (1, 1));
        assert_eq!((sum.dispatches, sum.finished, sum.dispatch_seconds), (1, 1, 30));
        assert_eq!((sum.input_tokens, sum.output_tokens, sum.invalid), (7, 3, 2));
        assert_eq!(sum.models, [("big".into(), 1), ("small".into(), 1)].into());
        assert_eq!((sum.first, sum.last), (Some(at(10)), Some(at(50))));
    }

    #[test]
    fn metrics_rotate_and_keep_one_older_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("route.jsonl");
        let line = serde_json::to_string(&turn(1, true)).unwrap().len() as u64 + 1;
        for secs in 1..=5 {
            append(&path, &turn(secs, true), 2 * line).unwrap();
        }
        assert_eq!(std::fs::metadata(&path).unwrap().len(), line);
        let sum = summary(&path, None).unwrap();
        assert_eq!((sum.turns, sum.first), (3, Some(at(3))));
    }

    #[test]
    fn metrics_refuse_text_in_a_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("route.jsonl");
        for session in ["two\nlines".to_string(), "x".repeat(MAX_NAME + 1)] {
            let event = Event::Turn {
                at: at(1),
                session,
                model: None,
                route_marker: false,
            };
            assert!(append(&path, &event, 1 << 20).is_err());
        }
        assert!(!path.exists());
    }
}
