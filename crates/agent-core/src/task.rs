//! A task and its states (design 4.6).

use serde::{Deserialize, Serialize};

/// How sensitive a project's data is, least first: a provider covers a class when its maximum is not below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    Public,
    Working,
    Confidential,
    Personal,
}

/// An ordered candidate list in the router. Not to be confused with a run class.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelClass {
    Frontier,
    Fast,
    Swarm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Plan,
    Build,
    Review,
    AttackReview,
    VerifyFinding,
    VerifyDone,
    /// Needs live web access.
    Research,
    Bulk,
    Read,
    /// Needs a local model.
    Private,
    FanOut,
    LongContext,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    #[default]
    Auto,
    Low,
    Medium,
    High,
    /// Only ever explicit.
    Xhigh,
}

/// What a run must leave behind, beyond a successful end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Expect {
    /// A file at this path, relative to the workspace.
    File { path: String },
    /// An answer that parses as JSON.
    Json,
    /// An answer that is JSON and fits this schema.
    Schema { schema: serde_json::Value },
}

/// Where a task is queued: this machine's hub, or a cluster job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    #[default]
    Local,
    Cluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Blocked,
    Leased,
    Running,
    Verifying,
    Publishing,
    Succeeded,
    Failed,
    Cancelled,
    NeedsOwner,
}

impl TaskState {
    /// Nothing more happens to a task in this state without somebody acting on it anew.
    pub fn is_final(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    pub id: String,
    pub idempotency_key: String,
    pub project: String,
    pub brief: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<ModelClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Effort,
    pub data_class: DataClass,
    /// Paths the task may write. Tasks whose scopes overlap do not run together.
    #[serde(default)]
    pub scope: Vec<String>,
    /// Ids of tasks that must succeed first.
    #[serde(default)]
    pub deps: Vec<String>,
    /// Commands run inside the sandbox after the agent ends.
    #[serde(default)]
    pub verify: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<Expect>,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: u32,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub target: Target,
}

fn default_max_attempts() -> u32 {
    3
}

fn default_timeout_secs() -> u64 {
    3600
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_task_gets_defaults() {
        let task: Task = serde_json::from_str(
            r#"{"id":"t1","idempotency_key":"k","project":"p","brief":"do it","data_class":"working"}"#,
        )
        .unwrap();
        assert_eq!(task.effort, Effort::Auto);
        assert_eq!(task.target, Target::Local);
        assert_eq!((task.max_attempts, task.timeout_secs), (3, 3600));
        assert!(task.scope.is_empty() && task.lane.is_none() && task.expect.is_none());
        let back: Task = serde_json::from_str(&serde_json::to_string(&task).unwrap()).unwrap();
        assert_eq!(back, task);
    }

    #[test]
    fn a_task_without_a_data_class_or_with_an_unknown_field_is_refused() {
        let base = r#""id":"t1","idempotency_key":"k","project":"p","brief":"b""#;
        assert!(serde_json::from_str::<Task>(&format!("{{{base}}}")).is_err());
        let extra = format!(r#"{{{base},"data_class":"public","verfy":[]}}"#);
        assert!(serde_json::from_str::<Task>(&extra).is_err());
    }

    #[test]
    fn data_classes_are_ordered_by_sensitivity() {
        assert!(DataClass::Public < DataClass::Working);
        assert!(DataClass::Working < DataClass::Confidential);
        assert!(DataClass::Confidential < DataClass::Personal);
    }

    #[test]
    fn names_and_final_states() {
        assert_eq!(
            serde_json::to_string(&Role::AttackReview).unwrap(),
            r#""attack_review""#
        );
        assert_eq!(
            serde_json::to_string(&TaskState::NeedsOwner).unwrap(),
            r#""needs_owner""#
        );
        let expect: Expect = serde_json::from_str(r#"{"kind":"file","path":"out.md"}"#).unwrap();
        assert_eq!(expect, Expect::File { path: "out.md".into() });
        assert!(TaskState::Cancelled.is_final());
        assert!(!TaskState::NeedsOwner.is_final() && !TaskState::Blocked.is_final());
    }
}
