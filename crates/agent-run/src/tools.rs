//! What a lane's harness may use that the provider runs for it. The answer is the broker's (`broker.lane.tools`,
//! changes/P2e.md); lane configuration is built from it, and anything unreadable means everything off.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneTools {
    pub hosted_web_search: bool,
    pub hosted_code_execution: bool,
    pub hosted_mcp: bool,
}

impl LaneTools {
    pub const OFF: Self = Self {
        hosted_web_search: false,
        hosted_code_execution: false,
        hosted_mcp: false,
    };

    /// From the operation's JSON. A missing or non-boolean field is off, and code execution and remote MCP are off
    /// whatever it says: a sandbox never gets them.
    pub fn from_broker(value: &Value) -> Self {
        let on = |name: &str| value.get(name).and_then(Value::as_bool).unwrap_or(false);
        Self {
            hosted_web_search: on("hosted_web_search"),
            hosted_code_execution: false,
            hosted_mcp: false,
        }
    }

    /// What the mode allows of it: safe mode uses no provider-hosted tool, and no mode allows code execution or remote MCP.
    pub fn for_mode(self, mode: crate::settings::Mode) -> Self {
        match mode {
            crate::settings::Mode::Safe => Self::OFF,
            _ => Self {
                hosted_code_execution: false,
                hosted_mcp: false,
                ..self
            },
        }
    }

    /// The configuration a harness reads: one environment value and the file it names, both the same JSON.
    pub fn config_json(&self) -> String {
        serde_json::to_string(self).expect("three booleans")
    }
}

/// Where the tool answer comes from: the hub's `broker.lane.tools` operation, or a file the hub wrote.
#[async_trait]
pub trait ToolsSource: Send + Sync {
    async fn tools(&self, project: &str, provider: &str, model: &str) -> anyhow::Result<LaneTools>;
}

/// The same answer for every lane.
pub struct FixedTools(pub LaneTools);

#[async_trait]
impl ToolsSource for FixedTools {
    async fn tools(&self, _: &str, _: &str, _: &str) -> anyhow::Result<LaneTools> {
        Ok(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Mode;

    #[test]
    fn only_web_search_can_come_on_and_only_when_the_broker_says_so() {
        let on = LaneTools::from_broker(&serde_json::json!({
            "hosted_web_search": true, "hosted_code_execution": true, "hosted_mcp": true
        }));
        assert_eq!(
            on,
            LaneTools {
                hosted_web_search: true,
                ..LaneTools::OFF
            }
        );
        for junk in [
            serde_json::json!({}),
            serde_json::json!("yes"),
            serde_json::json!({"hosted_web_search": "true"}),
        ] {
            assert_eq!(LaneTools::from_broker(&junk), LaneTools::OFF);
        }
    }

    #[test]
    fn safe_mode_turns_everything_off() {
        let on = LaneTools {
            hosted_web_search: true,
            ..LaneTools::OFF
        };
        assert_eq!(on.for_mode(Mode::Safe), LaneTools::OFF);
        assert_eq!(on.for_mode(Mode::Work), on);
        assert_eq!(on.for_mode(Mode::Audit), on);
        assert!(on.config_json().contains(r#""hosted_web_search":true"#));
    }
}
