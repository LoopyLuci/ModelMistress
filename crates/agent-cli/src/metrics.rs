//! mm-agent metrics: the summary of what the hooks recorded.

use std::path::PathBuf;

use chrono::{DateTime, NaiveDate, Utc};
use mm_agent_core::metrics;

/// A date (`2026-01-31`) or a time (RFC 3339).
pub fn parse_since(text: &str) -> anyhow::Result<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(text) {
        return Ok(t.with_timezone(&Utc));
    }
    let day = NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|_| anyhow::anyhow!("`{text}` is not a date like 2026-01-31 or an RFC 3339 time"))?;
    Ok(day.and_hms_opt(0, 0, 0).expect("midnight").and_utc())
}

/// The summary as JSON. The log defaults to the project's own.
pub fn summary(file: Option<PathBuf>, since: Option<&str>) -> anyhow::Result<serde_json::Value> {
    let path = file
        .or_else(|| std::env::var_os("MM_AGENT_METRICS").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(".mm-agent/metrics.jsonl"));
    let since = since.map(parse_since).transpose()?;
    Ok(serde_json::to_value(metrics::summary(&path, since)?)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_and_times_parse() {
        assert_eq!(
            parse_since("2026-01-31").unwrap().to_rfc3339(),
            "2026-01-31T00:00:00+00:00"
        );
        assert!(parse_since("2026-01-31T10:00:00Z").is_ok());
        assert!(parse_since("yesterday").is_err());
    }

    #[test]
    fn a_missing_log_is_an_empty_summary() {
        let tmp = tempfile::tempdir().unwrap();
        let v = summary(Some(tmp.path().join("none.jsonl")), None).unwrap();
        assert_eq!(v["turns"], 0);
    }
}
