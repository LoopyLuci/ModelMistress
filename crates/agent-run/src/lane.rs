//! Starting a lane. `LaneAttempt` is the seam the attempt calls (tests stand in for it); `SandboxedLane` is the real
//! one: the lane's launch plan, run in the sandbox, judged from its output.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use mm_agent_core::class::RunClass;
use mm_agent_core::record::Usage;
use mm_agent_core::task::{Effort, Task};
use mm_agent_core::traits::{Judgement, Lane, LaneRequest, LaunchPlan, ModelRoute, Sandbox, SandboxError, SandboxSpec};
use serde::{Deserialize, Serialize};

use crate::tools::LaneTools;

/// What a lane gets: its sandbox and folders, the route to its model, and the tools the broker allows.
pub struct LaneContext<'a> {
    pub sandbox: &'a dyn Sandbox,
    pub task: &'a Task,
    pub attempt: u32,
    pub effort: Effort,
    pub model: Option<String>,
    pub route: ModelRoute,
    pub tools: LaneTools,
    /// The brief, in the scratch folder.
    pub brief: PathBuf,
    /// The folders, the network and the limits; `argv` and `env` are empty.
    pub base: SandboxSpec,
}

/// The lane's own half of an attempt. An error is the sandbox's: it ran nothing, or could not.
#[async_trait]
pub trait LaneAttempt: Send + Sync {
    fn id(&self) -> &str;
    async fn run(&self, ctx: &LaneContext<'_>) -> Result<Judgement, SandboxError>;
}

/// A [`Lane`] (launch plan and judge) run in the sandbox.
pub struct SandboxedLane<L: Lane>(pub L);

#[async_trait]
impl<L: Lane> LaneAttempt for SandboxedLane<L> {
    fn id(&self) -> &str {
        self.0.id()
    }

    async fn run(&self, ctx: &LaneContext<'_>) -> Result<Judgement, SandboxError> {
        let request = LaneRequest {
            brief: ctx.brief.clone(),
            model: ctx.model.clone(),
            effort: ctx.effort,
            route: ctx.route.clone(),
        };
        let plan = match self.0.launch(&request) {
            Ok(plan) => plan,
            Err(e) => return Ok(refused_to_start(&e.to_string())),
        };
        let mut spec = ctx.base.clone();
        spec.argv = plan.argv;
        // The whole environment: what the lane asked for, and its tool configuration. Nothing of the host's.
        spec.env = plan.env;
        spec.env.insert("MM_LANE_TOOLS".into(), ctx.tools.config_json());
        spec.stdin = plan.stdin;
        let exit = ctx.sandbox.run(&spec).await?;
        Ok(self.0.judge(&exit))
    }
}

fn refused_to_start(why: &str) -> Judgement {
    Judgement {
        class: RunClass::Usage,
        report: format!("the lane could not be started: {why}"),
        usage: Usage::default(),
        denied_tool_calls: 0,
        warnings: Vec::new(),
        retry_after_secs: None,
    }
}

/// A lane described by a settings file: the program, its arguments and where it reads its route. `{model}`,
/// `{effort}` and `{brief}` in an argument are filled in. The judge is the shared one for `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LaneConfig {
    pub id: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub binary: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// The variable the harness reads its model endpoint from.
    #[serde(default)]
    pub base_url_env: Option<String>,
    /// The variable the harness reads its key from; it is given the run token.
    #[serde(default)]
    pub token_env: Option<String>,
    /// Fixed environment (a `PATH` inside the sandbox, say).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The brief goes on stdin (default); otherwise `{brief}` has to be in the arguments.
    #[serde(default = "yes")]
    pub brief_on_stdin: bool,
}

fn yes() -> bool {
    true
}

pub struct ConfiguredLane(pub LaneConfig);

fn effort_name(effort: Effort) -> &'static str {
    match effort {
        Effort::Auto => "auto",
        Effort::Low => "low",
        Effort::Medium => "medium",
        Effort::High => "high",
        Effort::Xhigh => "xhigh",
    }
}

impl Lane for ConfiguredLane {
    fn id(&self) -> &str {
        &self.0.id
    }

    fn launch(&self, request: &LaneRequest) -> anyhow::Result<LaunchPlan> {
        let c = &self.0;
        let ModelRoute::Broker { base_url, token } = &request.route else {
            anyhow::bail!("only a route through the broker is supported; the lane's own sign-in is not");
        };
        let brief = request.brief.display().to_string();
        let mut argv = vec![c.binary.clone()];
        for arg in &c.args {
            if arg.contains("{model}") && request.model.is_none() {
                anyhow::bail!("the lane needs a model and none was chosen");
            }
            argv.push(
                arg.replace("{model}", request.model.as_deref().unwrap_or_default())
                    .replace("{effort}", effort_name(request.effort))
                    .replace("{brief}", &brief),
            );
        }
        if !c.brief_on_stdin && !c.args.iter().any(|a| a.contains("{brief}")) {
            anyhow::bail!("the brief goes by file but no argument says where");
        }
        let mut env = c.env.clone();
        if let Some(name) = &c.base_url_env {
            env.insert(name.clone(), base_url.clone());
        }
        if let Some(name) = &c.token_env {
            env.insert(name.clone(), token.clone());
        }
        Ok(LaunchPlan {
            argv,
            env,
            stdin: c.brief_on_stdin.then(|| request.brief.clone()),
        })
    }

    fn judge(&self, exit: &mm_agent_core::traits::SandboxExit) -> Judgement {
        mm_agent_core::judge::judge(&self.0.id, exit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(model: Option<&str>, route: ModelRoute) -> LaneRequest {
        LaneRequest {
            brief: "/scratch/brief.md".into(),
            model: model.map(String::from),
            effort: Effort::High,
            route,
        }
    }

    fn broker() -> ModelRoute {
        ModelRoute::Broker {
            base_url: "http://127.0.0.1:8800".into(),
            token: "mmr_secret".into(),
        }
    }

    fn config() -> LaneConfig {
        serde_json::from_str(
            r#"{"id":"claude","binary":"/usr/bin/claude","args":["-p","--model","{model}","--effort","{effort}"],
                "base_url_env":"ANTHROPIC_BASE_URL","token_env":"ANTHROPIC_AUTH_TOKEN"}"#,
        )
        .unwrap()
    }

    #[test]
    fn a_configured_lane_gets_its_route_model_and_brief() {
        let lane = ConfiguredLane(config());
        let plan = lane.launch(&request(Some("m1"), broker())).unwrap();
        assert_eq!(
            plan.argv,
            ["/usr/bin/claude", "-p", "--model", "m1", "--effort", "high"]
        );
        assert_eq!(plan.env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:8800");
        assert_eq!(plan.env["ANTHROPIC_AUTH_TOKEN"], "mmr_secret");
        assert_eq!(plan.stdin, Some("/scratch/brief.md".into()));
        assert!(!format!("{plan:?}").contains("mmr_secret"));
    }

    #[test]
    fn a_lane_that_cannot_be_started_says_why() {
        let lane = ConfiguredLane(config());
        assert!(lane.launch(&request(None, broker())).is_err());
        let own = ModelRoute::OwnLogin {
            config_dir: "/x".into(),
        };
        assert!(lane.launch(&request(Some("m"), own)).is_err());
        let mut by_file = config();
        by_file.brief_on_stdin = false;
        assert!(ConfiguredLane(by_file).launch(&request(Some("m"), broker())).is_err());
        assert!(serde_json::from_str::<LaneConfig>(r#"{"id":"a","binary":"b","unknown":1}"#).is_err());
    }
}
