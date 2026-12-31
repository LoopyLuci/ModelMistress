//! `model-mistress agent`: Hermes Agent and OpenCode from a terminal. Every command asks the running hub, so the runs,
//! their folders and their keys stay with the hub.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

pub const HELP: &str = "\
model-mistress agent <command>

  status                                 whether hermes and opencode are installed, and their versions
  start <hermes|opencode> <prompt...>    start a run (prompt words are joined with spaces). Options:
        --cwd DIR                          the folder the agent works in (required; absolute)
        --served-model NAME                use a model this hub serves (loaded first if needed)
        --model NAME                       the agent's own model (instead of --served-model)
        --approval ask|deny|allow          permission requests: wait for you (default), refuse, or allow once
        --max-minutes N                    stop the run after N minutes (default 30)
        --set ID=VALUE                     an option the agent offers, set before the prompt (repeatable), such as
                                           --set reasoning_effort=none for Hermes; the agent refuses a value it lacks
        --follow                           then follow it until it ends
  list [active|finished|all]             the runs, newest first
  show RUN                               the run's state, its answer so far, and any approval it waits on
  output RUN [--from N]                  the run's events from sequence number N (default 0)
  follow RUN                             print the answer as it arrives; asks y/n at each permission request
  respond RUN allow|deny                 answer the permission request it waits on
  respond RUN --option ID                ... or pick one of the options it offered
  stop RUN                               ask the agent to stop (its process ends after 15 seconds if it does not)
  delete RUN                             delete a finished run's folder

The agent's own settings are not changed. A run with --served-model gets a peer key that allows only that model;
the key is revoked when the run ends.
";

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .rposition(|a| a == &format!("--{name}"))
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Every value given with `--name`, in order: `--set a=1 --set b=2` gives `a=1` and `b=2`.
fn flags<'a>(args: &'a [String], name: &str) -> Vec<&'a str> {
    let key = format!("--{name}");
    args.windows(2).filter(|w| w[0] == key).map(|w| w[1].as_str()).collect()
}

fn on(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == &format!("--{name}"))
}

/// The arguments that are neither flags nor the values of the flags named in `value_flags`.
fn positional<'a>(args: &'a [String], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
        } else if let Some(f) = a.strip_prefix("--") {
            skip = value_flags.contains(&f);
        } else {
            out.push(a.as_str());
        }
    }
    out
}

fn show(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

pub async fn run(home: &Path, args: Vec<String>) -> anyhow::Result<()> {
    let cmd = args.first().map(String::as_str).unwrap_or("help");
    let rest = &args[args.len().min(1)..];
    if matches!(cmd, "help" | "-h" | "--help") {
        print!("{HELP}");
        return Ok(());
    }
    let c = crate::client::Client::find(Some(home.to_path_buf())).await?;
    match cmd {
        "status" => show(&c.call("agent.status", json!({})).await?),
        "start" => {
            let words = positional(
                rest,
                &["cwd", "served-model", "model", "approval", "max-minutes", "set"],
            );
            let (agent, prompt) = match words.split_first() {
                Some((a, p)) if !p.is_empty() => (*a, p.join(" ")),
                _ => anyhow::bail!("agent start needs the agent (hermes or opencode) and a prompt\n\n{HELP}"),
            };
            let mut a = json!({"agent": agent, "prompt": prompt, "cwd": flag(rest, "cwd").unwrap_or("")});
            if let Some(m) = flag(rest, "served-model") {
                a["served_model"] = json!(m);
            }
            if let Some(m) = flag(rest, "model") {
                a["model"] = json!(m);
            }
            if let Some(p) = flag(rest, "approval") {
                a["approval"] = json!(p);
            }
            if let Some(n) = flag(rest, "max-minutes") {
                a["max_minutes"] = json!(n
                    .parse::<u64>()
                    .map_err(|_| anyhow::anyhow!("--max-minutes is a whole number"))?);
            }
            let mut config = serde_json::Map::new();
            for pair in flags(rest, "set") {
                let (id, value) = pair
                    .split_once('=')
                    .ok_or_else(|| anyhow::anyhow!("--set takes ID=VALUE, such as --set reasoning_effort=none"))?;
                config.insert(id.to_string(), json!(value));
            }
            if !config.is_empty() {
                a["config"] = Value::Object(config);
            }
            let run = c.call("agent.start", a).await?;
            let id = run["id"].as_str().unwrap_or("").to_string();
            if on(rest, "follow") {
                println!("started {id}");
                follow(&c, &id).await?;
            } else {
                show(&run);
            }
        }
        "list" => {
            let state = rest.first().map(String::as_str).unwrap_or("all");
            let v = c.call("agent.list", json!({"state": state})).await?;
            for r in v["runs"].as_array().into_iter().flatten() {
                println!(
                    "{}  {:<9} {:<8} {}  {}",
                    r["id"].as_str().unwrap_or("?"),
                    r["state"].as_str().unwrap_or("?"),
                    r["agent"].as_str().unwrap_or("?"),
                    r["stop_reason"].as_str().unwrap_or(""),
                    r["prompt"].as_str().unwrap_or("").chars().take(60).collect::<String>()
                );
            }
        }
        "show" => show(&c.call("agent.get", json!({"id": one(rest, "show")?})).await?),
        "output" => {
            let id = one(rest, "output")?;
            let from = flag(rest, "from").map(|n| n.parse::<u64>()).transpose()?.unwrap_or(0);
            show(
                &c.call("agent.output", json!({"id": id, "from": from, "limit": 1000}))
                    .await?,
            );
        }
        "follow" => follow(&c, one(rest, "follow")?).await?,
        "respond" => {
            let id = one(rest, "respond")?;
            let a = match (flag(rest, "option"), positional(rest, &["option"]).get(1).copied()) {
                (Some(opt), _) => json!({"id": id, "option_id": opt}),
                (None, Some(d)) => json!({"id": id, "decision": d}),
                (None, None) => anyhow::bail!("respond needs allow, deny, or --option ID"),
            };
            show(&c.call("agent.respond", a).await?);
        }
        "stop" => show(&c.call("agent.stop", json!({"id": one(rest, "stop")?})).await?),
        "delete" => show(&c.call("agent.delete", json!({"id": one(rest, "delete")?})).await?),
        other => anyhow::bail!("no agent command {other:?}; `model-mistress agent help` lists them"),
    }
    Ok(())
}

fn one<'a>(rest: &'a [String], command: &str) -> anyhow::Result<&'a str> {
    positional(rest, &["from", "option"])
        .first()
        .copied()
        .ok_or_else(|| anyhow::anyhow!("{command} needs a run id (agent list shows them)"))
}

/// Prints the answer as it arrives and returns when the run ends. At a permission request, a terminal asks; a pipe
/// only reports it, and the owner answers with `agent respond`.
async fn follow(c: &crate::client::Client, id: &str) -> anyhow::Result<()> {
    let mut from = 0u64;
    let mut asked: Option<String> = None;
    loop {
        let page = c
            .call("agent.output", json!({"id": id, "from": from, "limit": 1000}))
            .await?;
        for e in page["events"].as_array().into_iter().flatten() {
            match e["type"].as_str().unwrap_or("") {
                "agent_message_chunk" => {
                    print!("{}", e["text"].as_str().unwrap_or(""));
                    let _ = std::io::stdout().flush();
                }
                "tool_call" => eprintln!("\n[tool] {}", e["text"].as_str().unwrap_or("")),
                "approval_request" => eprintln!("\n[asks] {}", e["text"].as_str().unwrap_or("")),
                "approval_auto" => eprintln!("\n[answered by policy] {}", e["text"].as_str().unwrap_or("")),
                _ => {}
            }
        }
        from = page["next"].as_u64().unwrap_or(from);
        if let Some(p) = page["pending_approval"].as_object() {
            let title = p
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("a tool call")
                .to_string();
            if asked.as_deref() != Some(title.as_str()) {
                asked = Some(title.clone());
                if std::io::stdin().is_terminal() {
                    eprint!("\nallow \"{title}\"? [y/N] ");
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    let decision = if line.trim().to_ascii_lowercase().starts_with('y') {
                        "allow"
                    } else {
                        "deny"
                    };
                    if let Err(e) = c.call("agent.respond", json!({"id": id, "decision": decision})).await {
                        eprintln!("[respond] {e}");
                    }
                } else {
                    eprintln!("\n[waiting] approve or refuse with: model-mistress agent respond {id} allow|deny");
                }
            }
        } else {
            asked = None;
        }
        if page["done"].as_bool() == Some(true) && page["more"].as_bool() != Some(true) {
            let rec = c.call("agent.get", json!({"id": id})).await?;
            println!();
            eprintln!(
                "[{}] {}{}",
                rec["state"].as_str().unwrap_or("?"),
                rec["stop_reason"]
                    .as_str()
                    .map(|s| format!("stop reason {s}"))
                    .unwrap_or_default(),
                rec["error"].as_str().map(|e| format!(" — {e}")).unwrap_or_default()
            );
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
}
