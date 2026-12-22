//! mm-agent run: one attempt of a task. The exit code is the run class's (design 4.6).
//!
//! The hub makes the run token and the lane's tool answer (`broker.lane.tools`) and hands them over: the token in an
//! environment variable, the tools as a file. The program never reaches the broker itself, and never starts a lane
//! when no sandbox backend proves itself.

use std::path::PathBuf;

use async_trait::async_trait;
use clap::Args;
use mm_agent_core::task::Task;
use mm_agent_run::{
    AttemptInput, ConfiguredLane, LaneTools, Mode, ModelPlan, RunSettings, RunToken, SandboxedLane, Services,
    TokenIssuer, TokenRequest, ToolsSource,
};

use crate::doctor::read_lanes;
use crate::sandbox::{self, Backends};

#[derive(Args)]
pub struct RunArgs {
    /// The task, as JSON.
    #[arg(long)]
    pub task: PathBuf,
    /// The repository to copy into the sandbox.
    #[arg(long, default_value = ".")]
    pub repo: PathBuf,
    /// The commit the repository is at (needed for a bundle).
    #[arg(long)]
    pub base_commit: Option<String>,
    /// A folder the attempt makes its own folders in and removes them from. It must exist.
    #[arg(long)]
    pub work_root: PathBuf,
    /// Where the bundle is put. It must exist.
    #[arg(long)]
    pub result_dir: PathBuf,
    /// work, audit (read-only) or safe (no hosted tools, no bundle).
    #[arg(long, default_value = "work")]
    pub mode: String,
    #[arg(long, default_value_t = 1)]
    pub attempt: u32,
    /// Lane settings: a JSON list; the task's lane (or --lane) picks one.
    #[arg(long)]
    pub lane_config: PathBuf,
    #[arg(long)]
    pub lane: Option<String>,
    #[arg(long)]
    pub provider: String,
    #[arg(long)]
    pub model: Option<String>,
    /// Where the broker listens on this machine; the sandbox's relay forwards to it.
    #[arg(long)]
    pub broker_addr: String,
    /// The answer of the hub's `broker.lane.tools` operation, as a file. Without it every hosted tool is off.
    #[arg(long)]
    pub tools_file: Option<PathBuf>,
    /// The environment variable that holds the run token the hub made.
    #[arg(long, default_value = "MM_RUN_TOKEN")]
    pub token_env: String,
    /// Run settings as a JSON file (see `RunSettings`).
    #[arg(long)]
    pub settings_file: Option<PathBuf>,
    /// Switch a setting on: scope-check, verify, bundle, audit-readonly-files, probe-cache. Repeatable.
    #[arg(long = "on")]
    pub on: Vec<String>,
    /// Switch a setting off (same names). Repeatable.
    #[arg(long = "off")]
    pub off: Vec<String>,
    #[command(flatten)]
    pub backends: Backends,
}

/// The token the hub already made: read from the environment, never printed. The hub revokes it.
struct EnvToken(String);

#[async_trait]
impl TokenIssuer for EnvToken {
    async fn issue(&self, _: &TokenRequest) -> Result<RunToken, String> {
        match std::env::var(&self.0) {
            Ok(secret) if !secret.trim().is_empty() => Ok(RunToken {
                id: "from-environment".into(),
                secret,
            }),
            _ => Err(format!("the run token is not in {}", self.0)),
        }
    }

    async fn revoke(&self, _: &str) {}
}

struct FileTools(Option<PathBuf>);

#[async_trait]
impl ToolsSource for FileTools {
    async fn tools(&self, _: &str, _: &str, _: &str) -> anyhow::Result<LaneTools> {
        let path = self
            .0
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no tools file was given"))?;
        let value: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path)?)?;
        Ok(LaneTools::from_broker(&value))
    }
}

pub fn settings(file: Option<&PathBuf>, on: &[String], off: &[String]) -> anyhow::Result<RunSettings> {
    let mut s = match file {
        Some(p) => serde_json::from_str(&std::fs::read_to_string(p)?).map_err(|e| anyhow::anyhow!("settings: {e}"))?,
        None => RunSettings::default(),
    };
    for name in on {
        s.set(name, true)?;
    }
    for name in off {
        s.set(name, false)?;
    }
    Ok(s)
}

pub fn run(args: &RunArgs) -> anyhow::Result<i32> {
    let task: Task =
        serde_json::from_str(&std::fs::read_to_string(&args.task)?).map_err(|e| anyhow::anyhow!("task: {e}"))?;
    let mode = Mode::parse(&args.mode).ok_or_else(|| anyhow::anyhow!("mode must be work, audit or safe"))?;
    let settings = settings(args.settings_file.as_ref(), &args.on, &args.off)?;
    let lanes = read_lanes(Some(&args.lane_config))?;
    let want = args.lane.as_deref().or(task.lane.as_deref());
    let config = match want {
        Some(id) => lanes.into_iter().find(|l| l.id == id),
        None => (lanes.len() == 1).then(|| lanes.into_iter().next()).flatten(),
    }
    .ok_or_else(|| anyhow::anyhow!("no such lane in the lane settings (name one with --lane)"))?;
    anyhow::ensure!(config.enabled, "the lane {:?} is switched off", config.id);

    let selector = sandbox::selector(&args.backends)?;
    let lane = SandboxedLane(ConfiguredLane(config));
    let tokens = EnvToken(args.token_env.clone());
    let tools = FileTools(args.tools_file.clone());
    let input = AttemptInput {
        task: &task,
        attempt: args.attempt,
        mode,
        source: &args.repo,
        base_commit: args.base_commit.as_deref(),
        work_root: &args.work_root,
        result_dir: &args.result_dir,
        model: ModelPlan {
            provider: args.provider.clone(),
            model: args.model.clone(),
            broker_addr: args.broker_addr.clone(),
        },
        settings: &settings,
    };
    let services = Services {
        sandboxes: &selector,
        lane: &lane,
        tokens: &tokens,
        tools: &tools,
        admission: None,
    };
    let result = sandbox::runtime()?.block_on(mm_agent_run::run_attempt(&input, &services));
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "class": result.record.class.as_str(),
            "record": result.record,
            "report": result.report,
            "verify_log": result.verify_log,
            "bundle": result.bundle.as_ref().map(|p| p.display().to_string()),
            "changed": result.changed,
            "out_of_scope": result.out_of_scope,
        }))?
    );
    Ok(result.record.class.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_from_a_file_then_the_switches() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("s.json");
        std::fs::write(&file, r#"{"verify":false,"memory_mib":512}"#).unwrap();
        let s = settings(Some(&file), &["verify".into()], &["bundle".into()]).unwrap();
        assert!(s.verify && !s.bundle && s.memory_mib == 512);
        assert!(settings(None, &["nope".into()], &[]).is_err());
        std::fs::write(&file, r#"{"verfy":false}"#).unwrap();
        assert!(settings(Some(&file), &[], &[]).is_err());
    }

    #[tokio::test]
    async fn a_missing_token_or_tools_file_is_an_error_not_a_default() {
        assert!(EnvToken("MM_NO_SUCH_TOKEN_VARIABLE".into())
            .issue(&TokenRequest {
                task_id: "t".into(),
                project: "p".into(),
                provider: "x".into(),
                model: "m".into(),
                ttl_secs: 1,
            })
            .await
            .is_err());
        assert!(FileTools(None).tools("p", "x", "m").await.is_err());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tools.json");
        std::fs::write(&file, r#"{"hosted_web_search":true,"hosted_mcp":true}"#).unwrap();
        let t = FileTools(Some(file)).tools("p", "x", "m").await.unwrap();
        assert!(t.hosted_web_search && !t.hosted_mcp);
    }
}
