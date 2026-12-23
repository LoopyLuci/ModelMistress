//! `mm-overlay`: publishes this desktop's ModelMistress hub through the Transferd overlay, so a paired phone can reach it
//! from any network. The hub itself stays on loopback; this tool is the only thing that carries it out.
//!
//! ```text
//! mm-overlay id    --home <dir>
//! mm-overlay serve --home <dir> --hub <127.0.0.1:port> [--name <name>] [--listen <127.0.0.1:port>]
//!                  [--direct <host:port>]... [--relay <host:port>]... [--invite-ttl <seconds>]
//! ```
//!
//! In `serve`, `pair [name]` pairs a phone in one step: it makes a hub key for the phone (`model-mistress keys create`), shows a
//! pairing phrase and the text of a QR code, and sends the phone an invite and that key through a wormhole. The phone has
//! nothing to paste. `--mailbox` names the mailbox to use; without it this desktop serves one over TLS on the local network.
//!
//! `serve` runs until Ctrl-C. `--hub` is the hub's address from its `control.json`. `--invite-ttl` makes a pairing
//! invite for the phone, printed at start. While it runs, `serve` reads commands from stdin: `invite [seconds]` prints
//! another invite, and `status` shows the node. An invite pairs one device, then it is spent; it is only good while this
//! process runs.

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

use mm_overlay::{Overlay, Settings, ALLOW_PAIRED, HUB_SERVICE};
use tokio::io::{AsyncBufReadExt, BufReader};

/// The lifetime of an invite made with `invite` and no number, when `serve` was started without `--invite-ttl`.
const DEFAULT_INVITE_TTL: u64 = 900;

const USAGE: &str = "usage:
  mm-overlay id    --home <dir>
  mm-overlay serve --home <dir> --hub <127.0.0.1:port> [--name <name>] [--listen <127.0.0.1:port>]
                   [--direct <host:port>]... [--relay <host:port>]... [--invite-ttl <seconds>]
                   [--cli <model-mistress>] [--hub-home <dir>] [--mailbox <wss://host:port#fingerprint>] [--pair-host <ip>] [--pair-port <port>]";

#[derive(Default)]
struct Args {
    command: String,
    home: Option<PathBuf>,
    hub: Option<SocketAddr>,
    name: Option<String>,
    listen: Option<SocketAddr>,
    direct: Vec<String>,
    relays: Vec<String>,
    invite_ttl: u64,
    /// `model-mistress` program that makes the phone's hub key, and the hub's home folder it works on.
    cli: Option<String>,
    hub_home: Option<PathBuf>,
    /// The mailbox the phone uses to pair: a `wss://host:port#fingerprint` line, or none to serve one here.
    mailbox: Option<String>,
    /// The address this desktop is reached at on the network, when it is not found by itself.
    pair_host: Option<String>,
    /// The port the pairing mailbox listens on (default: any free port).
    pair_port: u16,
}

fn parse(mut raw: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut args = Args {
        command: raw.next().ok_or_else(|| USAGE.to_string())?,
        ..Args::default()
    };
    while let Some(flag) = raw.next() {
        let mut value = || raw.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--home" => args.home = Some(PathBuf::from(value()?)),
            "--hub" => args.hub = Some(parse_addr(&flag, &value()?)?),
            "--listen" => args.listen = Some(parse_addr(&flag, &value()?)?),
            "--name" => args.name = Some(value()?),
            "--direct" => args.direct.push(value()?),
            "--relay" => args.relays.push(value()?),
            "--cli" => args.cli = Some(value()?),
            "--hub-home" => args.hub_home = Some(PathBuf::from(value()?)),
            "--mailbox" => args.mailbox = Some(value()?),
            "--pair-host" => args.pair_host = Some(value()?),
            "--pair-port" => {
                let text = value()?;
                args.pair_port = text.parse().map_err(|_| format!("--pair-port takes a port number, not {text:?}"))?;
            }
            "--invite-ttl" => {
                let text = value()?;
                args.invite_ttl = text
                    .parse()
                    .map_err(|_| format!("--invite-ttl takes whole seconds, not {text:?}"))?;
            }
            other => return Err(format!("unknown option {other:?}\n{USAGE}")),
        }
    }
    Ok(args)
}

fn parse_addr(flag: &str, text: &str) -> Result<SocketAddr, String> {
    text.parse()
        .map_err(|_| format!("{flag} takes an address such as 127.0.0.1:8000, not {text:?}"))
}

fn default_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "desktop".to_string())
}

#[tokio::main]
async fn main() {
    if let Err(message) = run().await {
        eprintln!("mm-overlay: {message}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args = parse(std::env::args().skip(1))?;
    let home = args
        .home
        .clone()
        .ok_or_else(|| format!("--home is required\n{USAGE}"))?;
    match args.command.as_str() {
        "id" => {
            let overlay = start(&home, &args, None).await?;
            println!("{}", overlay.node_id());
            Ok(())
        }
        "serve" => serve(&home, args).await,
        other => Err(format!("unknown command {other:?}\n{USAGE}")),
    }
}

async fn start(home: &std::path::Path, args: &Args, listen: Option<SocketAddr>) -> Result<Overlay, String> {
    let settings = Settings {
        name: args.name.clone().unwrap_or_else(default_name),
        relays: args.relays.clone(),
        direct: args.direct.clone(),
        listen,
    };
    Overlay::start(home, settings).await
}

async fn serve(home: &std::path::Path, args: Args) -> Result<(), String> {
    let hub = args
        .hub
        .ok_or_else(|| format!("--hub is required: the hub's address from its control.json\n{USAGE}"))?;
    if !is_loopback(hub.ip()) {
        return Err(format!(
            "--hub {hub} is not a loopback address; the hub stays on loopback and the overlay is the only way out"
        ));
    }
    let overlay = start(home, &args, args.listen).await?;
    overlay
        .expose(HUB_SERVICE, hub, &[ALLOW_PAIRED], "ModelMistress hub")
        .map_err(|e| format!("cannot publish the hub: {e}"))?;

    println!("node:    {}", overlay.node_id());
    println!("service: {HUB_SERVICE} -> {hub} (paired nodes only)");
    match overlay.listener() {
        Some(addr) => println!("listen:  {addr} (direct, loopback only unless you set otherwise)"),
        None => println!("listen:  none (outbound only)"),
    }
    let relays = overlay.relays();
    println!(
        "relays:  {}",
        if relays.is_empty() { "none".to_string() } else { relays.join(", ") }
    );
    if args.invite_ttl > 0 {
        print_invite(&overlay, args.invite_ttl);
    }
    println!("running; type `pair [name]` to pair a phone, `invite [seconds]` for a bare invite, `status`, or press Ctrl-C to stop");

    // Commands arrive on stdin while it is open. When stdin closes (a service, say), the node keeps serving until Ctrl-C.
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut reading = true;
    let mut mailbox: Option<mm_overlay::pairing::DesktopMailbox> = None;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            line = lines.next_line(), if reading => match line {
                Ok(Some(text)) => command(&overlay, text.trim(), &args, &mut mailbox).await,
                _ => reading = false,
            },
        }
    }
    println!("stopping");
    Ok(())
}

/// Prints a fresh invite. An invite pairs one node: the desktop forgets it once a node has used it.
fn print_invite(overlay: &Overlay, ttl_s: u64) {
    println!("invite (valid {ttl_s} s, pairs one device): {}", overlay.invite(ttl_s));
}

async fn command(
    overlay: &Overlay,
    text: &str,
    args: &Args,
    mailbox: &mut Option<mm_overlay::pairing::DesktopMailbox>,
) {
    let mut words = text.split_whitespace();
    match words.next() {
        None => {}
        Some("invite") => {
            let ttl = match words.next() {
                None if args.invite_ttl > 0 => args.invite_ttl,
                None => DEFAULT_INVITE_TTL,
                Some(seconds) => match seconds.parse::<u64>() {
                    Ok(seconds) if seconds > 0 => seconds,
                    _ => {
                        println!("invite takes a number of seconds, for example `invite 900`");
                        return;
                    }
                },
            };
            print_invite(overlay, ttl);
        }
        Some("pair") => {
            let name = words.next().unwrap_or("phone").to_string();
            if let Err(e) = pair(overlay, args, mailbox, &name).await {
                println!("pairing failed: {e}");
            }
        }
        Some("status") => {
            println!("node:  {}", overlay.node_id());
            println!("peers: {}", overlay.peers().len());
            println!("relays: {}", overlay.relays().len());
        }
        Some(other) => println!("unknown command {other:?}; try `pair [name]`, `invite [seconds]` or `status`"),
    }
}

/// Makes the phone's hub key by running the `model-mistress` CLI, which prints the key once on stdout.
async fn make_peer_key(args: &Args, name: &str) -> Result<String, String> {
    let mut command = tokio::process::Command::new(args.cli.as_deref().unwrap_or("model-mistress"));
    if let Some(home) = &args.hub_home {
        command.arg("--home").arg(home);
    }
    let output = command
        .args(["keys", "create", name])
        .output()
        .await
        .map_err(|e| format!("cannot run model-mistress to make a key for the phone: {e} (see --cli)"))?;
    let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() || key.is_empty() {
        return Err(format!("model-mistress keys create failed: {}", String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(key)
}

async fn pair(
    overlay: &Overlay,
    args: &Args,
    mailbox: &mut Option<mm_overlay::pairing::DesktopMailbox>,
    name: &str,
) -> Result<(), String> {
    let share = match (&args.mailbox, &*mailbox) {
        (Some(line), _) => line.clone(),
        (None, Some(own)) => own.share.clone(),
        (None, None) => {
            let host = match &args.pair_host {
                Some(host) => host.clone(),
                None => mm_overlay::pairing::lan_address()
                    .ok_or("cannot find this computer's network address; pass --pair-host <ip>")?
                    .to_string(),
            };
            let own = mm_overlay::pairing::serve_mailbox(&host, std::net::SocketAddr::from(([0, 0, 0, 0], args.pair_port))).await?;
            let share = own.share.clone();
            println!("mailbox: serving {share} (the phone must be on this network)");
            *mailbox = Some(own);
            share
        }
    };
    let key = make_peer_key(args, name).await?;
    let session = mm_overlay::pairing::PairingSession::start(overlay, &share, &overlay.invite(300), &key).await?;
    println!("pairing phrase: {}", session.phrase);
    println!("QR text:        {}", session.qr_text);
    println!("Enter the phrase on the phone (Desktops > Pair), or scan the QR code. Waiting up to 5 minutes...");
    match session.wait(std::time::Duration::from_secs(300)).await? {
        true => println!("paired: the phone took the pairing; its hub key is {name:?} (revoke it with `model-mistress keys revoke`)"),
        false => println!("the phone declined the pairing; the hub key made for it is still active, revoke it if unused"),
    }
    Ok(())
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.is_loopback()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> impl Iterator<Item = String> + '_ {
        line.split_whitespace().map(str::to_string)
    }

    #[test]
    fn serve_takes_its_options() {
        let args = parse(words(
            "serve --home D:/h --hub 127.0.0.1:8123 --listen 127.0.0.1:7000 --direct 127.0.0.1:7000 --invite-ttl 900",
        ))
        .unwrap();
        assert_eq!(args.command, "serve");
        assert_eq!(args.hub, Some("127.0.0.1:8123".parse().unwrap()));
        assert_eq!(args.listen, Some("127.0.0.1:7000".parse().unwrap()));
        assert_eq!(args.direct, vec!["127.0.0.1:7000".to_string()]);
        assert_eq!(args.invite_ttl, 900);
    }

    #[test]
    fn a_bad_address_or_an_unknown_option_is_reported() {
        assert!(parse(words("serve --hub not-an-address")).is_err());
        assert!(parse(words("serve --bogus 1")).is_err());
        assert!(parse(words("serve --invite-ttl soon")).is_err());
    }

    #[test]
    fn only_loopback_counts_as_loopback() {
        assert!(is_loopback("127.0.0.1".parse().unwrap()));
        assert!(is_loopback("::1".parse().unwrap()));
        assert!(!is_loopback("192.168.1.20".parse().unwrap()));
        assert!(!is_loopback("0.0.0.0".parse().unwrap()));
    }
}
