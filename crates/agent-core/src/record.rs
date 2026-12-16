//! The record of one attempt. It holds no prompt text and no key or token.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::class::RunClass;
use crate::task::Effort;

/// What the attempt used; `None` where the harness or provider did not say.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub task_id: String,
    /// Counted from 1.
    pub attempt: u32,
    pub lane: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub effort: Effort,
    /// The sandbox backend that confined the attempt; `None` when none was started.
    pub sandbox: Option<String>,
    pub class: RunClass,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
    #[serde(default)]
    pub usage: Usage,
    #[serde(default)]
    pub denied_tool_calls: u32,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_survives_a_round_trip() {
        let record = RunRecord {
            task_id: "t1".into(),
            attempt: 1,
            lane: "text".into(),
            provider: Some("local".into()),
            model: None,
            effort: Effort::Medium,
            sandbox: None,
            class: RunClass::CutShort,
            started_at: DateTime::from_timestamp(1_000, 0).unwrap(),
            ended_at: DateTime::from_timestamp(1_060, 0).unwrap(),
            usage: Usage {
                input_tokens: Some(10),
                ..Usage::default()
            },
            denied_tool_calls: 2,
            warnings: vec!["denied tool calls".into()],
        };
        let json = serde_json::to_string(&record).unwrap();
        assert!(json.contains(r#""class":"cut_short""#));
        assert_eq!(serde_json::from_str::<RunRecord>(&json).unwrap(), record);
    }
}
