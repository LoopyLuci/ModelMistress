//! mm-agent: the shared orchestrator code as one program, JSON in and out (design 3).

// async-trait marks the methods it rewrites `#[must_use]`, on return types that already are.
#![allow(clippy::double_must_use)]

mod doctor;
mod export;
mod hook;
mod metrics;
mod project;
mod run;
mod sandbox;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "mm-agent", version, about = "The shared orchestrator code as one program")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Commands a coding host runs on its events (they fail open and print JSON for the host).
    Hook {
        #[arg(value_parser = hook::NAMES)]
        name: String,
    },
    /// Set a project up, update it, take it back, or check it.
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Write a plugin or skill-pack layout into a folder. It never publishes.
    Export {
        /// plugin or skills
        #[arg(long, default_value = "plugin")]
        format: String,
        #[arg(long)]
        out: PathBuf,
        #[arg(long, default_value = "mm-agent")]
        name: String,
        /// Leave out the marketplace file.
        #[arg(long)]
        no_marketplace: bool,
        /// Leave out the subagents.
        #[arg(long)]
        no_agents: bool,
        /// Leave out the hooks.
        #[arg(long)]
        no_hooks: bool,
        /// Overwrite files that exist.
        #[arg(long)]
        force: bool,
    },
    /// What the hooks recorded.
    #[command(subcommand)]
    Metrics(MetricsCommand),
    /// One attempt of a task in a sandbox; the exit code is the run class's. It refuses to start with no sandbox.
    Run(Box<run::RunArgs>),
    /// The confinement backends.
    #[command(subcommand)]
    Sandbox(sandbox::Command),
    /// Whether an attempt can start on this machine. It starts no agent.
    Doctor(doctor::DoctorArgs),
}

#[derive(Subcommand)]
enum MetricsCommand {
    /// Totals as JSON.
    Summary {
        /// The log (default: .mm-agent/metrics.jsonl, or MM_AGENT_METRICS).
        #[arg(long)]
        file: Option<PathBuf>,
        /// A date like 2026-01-31, or an RFC 3339 time.
        #[arg(long)]
        since: Option<String>,
    },
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// Show the plan, ask once, then install. The settings are set with --on and --off.
    Apply {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// docs, agents or full
        #[arg(long, default_value = "docs")]
        level: String,
        /// claude, agents or gemini (default: what the folder shows signs of). Repeatable.
        #[arg(long = "host")]
        hosts: Vec<String>,
        /// Switch a setting on: rules, protocols, agents, route-gate, session-start, subagent-context, metrics,
        /// always-on, codecalc, reliquary-tc, context7. Repeatable.
        #[arg(long = "on")]
        on: Vec<String>,
        /// Switch a setting off (same names). Repeatable.
        #[arg(long = "off")]
        off: Vec<String>,
        /// Show the plan and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Do not ask.
        #[arg(long, short = 'y')]
        yes: bool,
        #[arg(long)]
        json: bool,
    },
    /// Re-write the installed parts from the current texts.
    Update {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        /// docs, runtime or all
        #[arg(long, default_value = "all")]
        part: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Take back what was installed, except what you edited.
    Uninstall {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Health of an install, and what is left for you.
    Check {
        #[arg(long, default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// The text to paste into a chat app that has no files or tools.
    ChatBlock,
}

fn main() {
    // When started as the sandbox's init this becomes the confined program and does not return.
    mm_agent_sandbox::linux::init_if_requested();
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Hook { name } => hook::run(&name),
        other => match dispatch(other) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("mm-agent: {e:#}");
                1
            }
        },
    };
    std::process::exit(code);
}

fn dispatch(command: Command) -> anyhow::Result<i32> {
    match command {
        Command::Hook { .. } => Ok(0),
        Command::Project(p) => match p {
            ProjectCommand::Apply {
                path,
                level,
                hosts,
                on,
                off,
                dry_run,
                yes,
                json,
            } => {
                let a = project::Apply {
                    path,
                    level,
                    hosts,
                    on,
                    off,
                    dry_run,
                    yes,
                };
                project::apply(&a, &mut project::confirm_from_stdin, json)
            }
            ProjectCommand::Update {
                path,
                part,
                dry_run,
                json,
            } => project::update(&path, &part, dry_run, json),
            ProjectCommand::Uninstall { path, dry_run, json } => project::uninstall(&path, dry_run, json),
            ProjectCommand::Check { path, json } => project::check(&path, json),
            ProjectCommand::ChatBlock => {
                print!("{}", mm_agent_core::project::chat_block());
                Ok(0)
            }
        },
        Command::Export {
            format,
            out,
            name,
            no_marketplace,
            no_agents,
            no_hooks,
            force,
        } => {
            let format =
                export::parse_format(&format).ok_or_else(|| anyhow::anyhow!("format must be plugin or skills"))?;
            let mut opts = mm_agent_core::project::export::ExportOptions::new(format);
            opts.name = name;
            opts.marketplace = !no_marketplace;
            opts.agents = !no_agents;
            opts.hooks = !no_hooks;
            let written = export::write(&out, &opts, force)?;
            println!(
                "{}",
                serde_json::json!({ "out": out.display().to_string(), "files": written })
            );
            Ok(0)
        }
        Command::Run(args) => run::run(&args),
        Command::Sandbox(command) => sandbox::dispatch(command),
        Command::Doctor(args) => doctor::run(&args),
        Command::Metrics(MetricsCommand::Summary { file, since }) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&metrics::summary(file, since.as_deref())?)?
            );
            Ok(0)
        }
    }
}
