//! A client for ModelDownloader: the quota-first, resumable Hugging Face downloader that runs beside the hub.
//!
//! ModelDownloader serves a REST API on 127.0.0.1 with an ephemeral port, no authentication. This module finds that
//! port, reads its dashboard into a short summary (jobs, progress, rate, time left, free disk, the folders models land
//! in), and starts, pauses, resumes and cancels jobs. The hub never downloads for it and never touches its files.
//!
//! Finding it, in order: the `MM_DOWNLOADER_URL` variable (`http://127.0.0.1:PORT`), then the localhost port a
//! ModelDownloader process listens on (read from `netstat` or `ss`), each checked with `GET /api/health`.

use std::collections::BTreeSet;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use sysinfo::System;

use crate::engine::{Fail, Result};

/// The variable that names the downloader's address, for a downloader the hub cannot find by itself.
pub const URL_ENV: &str = "MM_DOWNLOADER_URL";

/// A running job that has written nothing for this long is reported as stalled (a large file being verified can take a while).
pub const STALL_SECS: u64 = 1800;

/// States of a job that still moves or can move.
const LIVE: &[&str] = &[
    "queued",
    "planning",
    "running",
    "paused_quota",
    "paused_user",
    "paused_network",
    "retrying",
];

fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .no_proxy()
        .build()
        .map_err(|e| Fail::new(500, "internal", e.to_string()).into())
}

fn unavailable(why: impl Into<String>) -> Fail {
    Fail::new(
        503,
        "downloader_unavailable",
        format!(
            "ModelDownloader is not reachable: {}. Start it, or set {URL_ENV} to its address.",
            why.into()
        ),
    )
}

/// Only a loopback address is ever called: the downloader has no authentication and the hub must not carry a request
/// anywhere else.
pub fn check_url(url: &str) -> std::result::Result<String, String> {
    let u = url.trim().trim_end_matches('/');
    let rest = u.strip_prefix("http://").ok_or("the address must start with http://")?;
    let host_port = rest.split('/').next().unwrap_or("");
    let host = host_port.rsplit_once(':').map(|(h, _)| h).unwrap_or(host_port);
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        return Err(format!("{host} is not this machine: only 127.0.0.1 is allowed"));
    }
    if rest.contains('@') {
        return Err("the address must not carry a login".into());
    }
    Ok(format!("http://{host_port}"))
}

/// The ports a process listens on, from `netstat -ano` output (Windows): (port, pid) for loopback or wildcard rows.
pub fn parse_netstat(text: &str) -> Vec<(u16, u32)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 || !cols[0].eq_ignore_ascii_case("tcp") || !cols[3].eq_ignore_ascii_case("listening") {
            continue;
        }
        let Some((host, port)) = cols[1].rsplit_once(':') else {
            continue;
        };
        if !matches!(host, "127.0.0.1" | "[::1]" | "0.0.0.0" | "[::]") {
            continue;
        }
        if let (Ok(port), Ok(pid)) = (port.parse(), cols[4].parse()) {
            out.push((port, pid));
        }
    }
    out
}

/// The same from `ss -ltnpH` output (Linux): `LISTEN 0 128 127.0.0.1:8769 0.0.0.0:* users:(("name",pid=12,fd=3))`.
pub fn parse_ss(text: &str) -> Vec<(u16, u32)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 || cols[0] != "LISTEN" {
            continue;
        }
        let Some((host, port)) = cols[3].rsplit_once(':') else {
            continue;
        };
        if !matches!(host, "127.0.0.1" | "[::1]" | "0.0.0.0" | "[::]" | "*") {
            continue;
        }
        let pid = line
            .split("pid=")
            .nth(1)
            .and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|p| p.parse().ok());
        if let (Ok(port), Some(pid)) = (port.parse(), pid) {
            out.push((port, pid));
        }
    }
    out
}

/// Ports to try, most likely first: those of processes whose name says ModelDownloader.
pub fn candidate_ports(listening: &[(u16, u32)], downloader_pids: &BTreeSet<u32>) -> Vec<u16> {
    let mut ports: Vec<u16> = Vec::new();
    for (port, pid) in listening {
        if downloader_pids.contains(pid) && !ports.contains(port) {
            ports.push(*port);
        }
    }
    ports
}

fn downloader_pids() -> BTreeSet<u32> {
    let mut sys = System::new();
    sys.refresh_processes();
    sys.processes()
        .iter()
        .filter(|(_, p)| {
            let n = p.name().to_lowercase().replace('-', "").replace('_', "");
            n.contains("modeldownloader")
        })
        .map(|(pid, _)| pid.as_u32())
        .collect()
}

fn listening_ports() -> Vec<(u16, u32)> {
    if cfg!(windows) {
        Command::new("netstat")
            .args(["-ano", "-p", "tcp"])
            .output()
            .map(|o| parse_netstat(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    } else {
        Command::new("ss")
            .args(["-ltnpH"])
            .output()
            .map(|o| parse_ss(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    }
}

/// True when `body` is ModelDownloader's answer to `GET /api/health`.
pub fn is_health(body: &Value) -> bool {
    body["ok"] == json!(true) && body["version"].is_string() && body["schema"].is_number()
}

/// A connection to the running downloader.
pub struct Downloader {
    base: String,
    http: reqwest::Client,
    pub version: String,
}

impl Downloader {
    /// Finds the running downloader, or says why it could not.
    pub async fn connect() -> Result<Self> {
        let http = http()?;
        let mut bases: Vec<String> = Vec::new();
        if let Ok(url) = std::env::var(URL_ENV) {
            bases.push(check_url(&url).map_err(|e| Fail::new(400, "bad_downloader_url", format!("{URL_ENV}: {e}")))?);
        } else {
            let pids = tokio::task::spawn_blocking(downloader_pids).await.unwrap_or_default();
            if pids.is_empty() {
                return Err(unavailable("no ModelDownloader process is running").into());
            }
            let listening = tokio::task::spawn_blocking(listening_ports).await.unwrap_or_default();
            bases.extend(
                candidate_ports(&listening, &pids)
                    .into_iter()
                    .map(|p| format!("http://127.0.0.1:{p}")),
            );
        }
        for base in bases {
            if let Ok(r) = http.get(format!("{base}/api/health")).send().await {
                if let Ok(body) = r.json::<Value>().await {
                    if is_health(&body) {
                        let version = body["version"].as_str().unwrap_or("").to_string();
                        return Ok(Self { base, http, version });
                    }
                }
            }
        }
        Err(unavailable("no address answered /api/health").into())
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value> {
        let r = req.send().await.map_err(|e| unavailable(e.to_string()))?;
        let status = r.status();
        let body: Value = r.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let detail = body["detail"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| body["detail"].to_string());
        let code = match status.as_u16() {
            404 => "not_found",
            409 => "conflict",
            422 => "invalid",
            _ => "downloader_error",
        };
        Err(Fail::new(
            if status.as_u16() == 404 { 404 } else { 502 },
            code,
            format!("ModelDownloader answered {status}: {detail}"),
        )
        .into())
    }

    pub async fn get(&self, path: &str) -> Result<Value> {
        self.send(self.http.get(format!("{}{path}", self.base))).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(self.http.post(format!("{}{path}", self.base)).json(body))
            .await
    }
}

/// Bytes a path is safe to show: the job's own JSON, cut down to what the hub reports.
pub fn summarize_job(job: &Value, now: f64) -> Value {
    let t = &job["totals"];
    let total = t["total_bytes"].as_u64().unwrap_or(0);
    let done = t["bytes_done"].as_u64().unwrap_or(0);
    let rate = job["stats"]["rate_bps"].as_f64().unwrap_or(0.0);
    let state = job["state"].as_str().unwrap_or("unknown");
    let eta = if state == "running" && rate > 1.0 && total > done {
        json!(((total - done) as f64 / rate) as u64)
    } else {
        Value::Null
    };
    // seconds since the downloader last wrote anything for this job
    let idle = job["updated_at"].as_f64().map(|t| (now - t).max(0.0) as u64);
    json!({
        "id": job["id"],
        "name": job["name"],
        "repo": job["repo_id"],
        "state": state,
        "live": LIVE.contains(&state),
        "error": job["error"].as_str().filter(|e| !e.is_empty()),
        "total_bytes": total,
        "bytes_done": done,
        "progress": t["progress"],
        "files_total": t["files_total"],
        "files_done": t["files_done"],
        "files_failed": t["files_failed"],
        "rate_bps": rate,
        "idle_secs": idle,
        "eta_secs": eta,
        "folder": job["destination"].as_str().or(job["options"]["dest_dir"].as_str()).or(job["download_root"].as_str()),
    })
}

/// Free bytes on the drive that holds `path`: the mount point that is the longest prefix of it. The downloader's own
/// `disk_free` is for its default folder, which is not always the drive a job writes to.
pub fn free_on(path: &str, mounts: &[(String, u64)]) -> Option<u64> {
    let norm = |p: &str| p.replace('/', "\\").to_lowercase();
    let path = norm(path);
    mounts
        .iter()
        .filter(|(m, _)| {
            let m = norm(m);
            let m = m.trim_end_matches('\\');
            path == m || path.starts_with(&format!("{m}\\"))
        })
        .max_by_key(|(m, _)| m.len())
        .map(|(_, free)| *free)
}

fn mounts() -> Vec<(String, u64)> {
    sysinfo::Disks::new_with_refreshed_list()
        .iter()
        .map(|d| (d.mount_point().to_string_lossy().into_owned(), d.available_space()))
        .collect()
}

/// What the hub tells about the downloader: the jobs, the drive, the month's allowance, and warnings worth acting on.
/// `mounts` are (mount point, free bytes) pairs, from the machine's disks.
pub fn summarize(version: &str, dashboard: &Value, jobs: &[Value], mounts: &[(String, u64)], now: f64) -> Value {
    let jobs: Vec<Value> = jobs
        .iter()
        .map(|j| {
            let mut v = summarize_job(j, now);
            v["dest_free"] = json!(v["folder"].as_str().and_then(|f| free_on(f, mounts)));
            v
        })
        .collect();
    let mut warnings: Vec<String> = Vec::new();
    let mut free_of_live: Option<u64> = None;
    for j in &jobs {
        let free = j["folder"].as_str().and_then(|f| free_on(f, mounts));
        if j["live"] == json!(true) {
            free_of_live = match (free_of_live, free) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        }
        let live = j["live"] == json!(true);
        if j["state"] == json!("failed") {
            warnings.push(format!(
                "{} failed: {}",
                j["name"].as_str().unwrap_or("a job"),
                j["error"].as_str().unwrap_or("no reason given")
            ));
        }
        if live && j["files_failed"].as_u64().unwrap_or(0) > 0 {
            warnings.push(format!(
                "{} has {} failed file(s)",
                j["name"].as_str().unwrap_or("a job"),
                j["files_failed"]
            ));
        }
        let left = j["total_bytes"]
            .as_u64()
            .unwrap_or(0)
            .saturating_sub(j["bytes_done"].as_u64().unwrap_or(0));
        if live && free.is_some_and(|f| left > f) {
            warnings.push(format!(
                "{} still needs {:.0} GB but the download drive has {:.0} GB free",
                j["name"].as_str().unwrap_or("a job"),
                left as f64 / 1e9,
                free.unwrap_or(0) as f64 / 1e9
            ));
        }
        if j["state"] == json!("running") && j["idle_secs"].as_u64().is_some_and(|i| i > STALL_SECS) {
            warnings.push(format!(
                "{} says it is running but has recorded nothing for {} minutes",
                j["name"].as_str().unwrap_or("a job"),
                j["idle_secs"].as_u64().unwrap_or(0) / 60
            ));
        }
        if j["state"] == json!("paused_quota") {
            warnings.push(format!(
                "{} is paused at the monthly allowance",
                j["name"].as_str().unwrap_or("a job")
            ));
        }
    }
    let mut folders: Vec<String> = jobs
        .iter()
        .filter_map(|j| j["folder"].as_str().map(str::to_string))
        .collect();
    if let Some(root) = dashboard["download_root"].as_str() {
        folders.push(root.to_string());
    }
    folders.sort();
    folders.dedup();
    json!({
        "reachable": true,
        "version": version,
        "jobs": jobs,
        "active": dashboard["active_job_count"],
        "rate_bps": dashboard["stats"]["rate_bps"],
        "disk_free_bytes": free_of_live.or_else(|| dashboard["disk_free"].as_u64()),
        "quota": {
            "month": dashboard["quota"]["month"],
            "used_bytes": dashboard["quota"]["used"],
            "cap_bytes": dashboard["quota"]["cap"],
            "unlimited": dashboard["quota"]["unlimited"],
        },
        "folders": folders,
        "warnings": warnings,
    })
}

/// The jobs of a dashboard, each read in full (the dashboard's own entries carry no byte totals).
async fn full_jobs(d: &Downloader, dashboard: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for j in dashboard["jobs"].as_array().into_iter().flatten() {
        let Some(id) = j["id"].as_str() else { continue };
        out.push(d.get(&format!("/api/jobs/{id}")).await.unwrap_or_else(|_| j.clone()));
    }
    out
}

pub fn operations() -> Vec<Value> {
    let op = |id: &str, summary: &str, mutating: bool, destructive: bool, props: Value, required: &[&str]| {
        json!({"id": id, "group": "download", "summary": summary, "mutating": mutating, "destructive": destructive,
               "input_schema": {"type": "object", "properties": props, "required": required,
                                "additionalProperties": false}})
    };
    let job = json!({"job": {"type": "string", "description": "the job id from download.status"}});
    vec![
        op(
            "download.status",
            "ModelDownloader's jobs with progress, speed and time left, its monthly allowance, free disk and the folders \
             its models land in; warns about a failed job or a full drive",
            false,
            false,
            json!({}),
            &[],
        ),
        op(
            "download.add",
            "Start a Hugging Face download in ModelDownloader (quota-aware, resumable): a link such as \
             https://huggingface.co/org/repo, optionally one size (variant, e.g. gguf:Q4_K_M) and a folder",
            true,
            false,
            json!({
                "link": {"type": "string", "description": "a huggingface.co model link"},
                "variant": {"type": "string", "description": "a size id such as gguf:Q4_K_M; omit for the recommended one"},
                "dest": {"type": "string", "description": "the folder to put the model in"}
            }),
            &["link"],
        ),
        op("download.pause", "Pause a ModelDownloader job", true, false, job.clone(), &["job"]),
        op("download.resume", "Resume a paused ModelDownloader job", true, false, job.clone(), &["job"]),
        op(
            "download.cancel",
            "Cancel a ModelDownloader job",
            true,
            true,
            job,
            &["job"],
        ),
    ]
}

fn s<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Fail::new(400, "bad_request", format!("{k} is required")).into())
}

/// A Hugging Face model link and nothing else: the downloader is asked for it, so a bad address stops here.
pub fn check_link(link: &str) -> std::result::Result<(), String> {
    let rest = link
        .trim()
        .strip_prefix("https://huggingface.co/")
        .or_else(|| link.trim().strip_prefix("https://hf.co/"))
        .ok_or("the link must be a https://huggingface.co/<org>/<repo> address")?;
    let mut parts = rest.split('/').filter(|p| !p.is_empty());
    let (org, repo) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let ok = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
    if ok(org) && ok(repo) {
        Ok(())
    } else {
        Err("the link must name an organisation and a repository".into())
    }
}

pub async fn call(id: &str, a: &Value) -> Result<Value> {
    let d = Downloader::connect().await;
    if id == "download.status" {
        return match d {
            Ok(d) => {
                let dash = d.get("/api/dashboard").await?;
                let jobs = full_jobs(&d, &dash).await;
                let m = tokio::task::spawn_blocking(mounts).await.unwrap_or_default();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|t| t.as_secs_f64())
                    .unwrap_or(0.0);
                Ok(summarize(&d.version, &dash, &jobs, &m, now))
            }
            Err(f) if f.code == "downloader_unavailable" => {
                Ok(json!({"reachable": false, "message": f.message, "jobs": [], "warnings": []}))
            }
            Err(f) => Err(f),
        };
    }
    let d = d?;
    match id {
        "download.add" => {
            let link = s(a, "link")?;
            check_link(link).map_err(|m| Fail::new(400, "bad_link", m))?;
            let mut body = json!({"link": link});
            if let Some(v) = a["variant"].as_str().filter(|v| !v.is_empty()) {
                body["variant"] = json!(v);
            }
            if let Some(v) = a["dest"].as_str().filter(|v| !v.is_empty()) {
                body["dest"] = json!(v);
            }
            let r = d.post("/api/link/start", &body).await?;
            Ok(json!({"started": true, "job": summarize_job(r.get("job").unwrap_or(&r), 0.0)}))
        }
        "download.pause" | "download.resume" | "download.cancel" => {
            let job = s(a, "job")?;
            if !job.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(Fail::new(400, "bad_request", "job must be an id from download.status").into());
            }
            let action = id.trim_start_matches("download.");
            let r = d.post(&format!("/api/jobs/{job}/{action}"), &json!({})).await?;
            Ok(json!({"job": job, "action": action, "state": r["state"]}))
        }
        _ => Err(Fail::not_found(format!("no operation {id}")).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NETSTAT: &str = "
  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:7871           0.0.0.0:0              LISTENING       10676
  TCP    127.0.0.1:36051        0.0.0.0:0              LISTENING       45076
  TCP    100.101.98.77:7652     0.0.0.0:0              LISTENING       10124
  TCP    127.0.0.1:36051        127.0.0.1:50210        ESTABLISHED     45076
  TCP    [::1]:9000             [::]:0                 LISTENING       45232
";

    #[test]
    fn netstat_rows_are_read_and_only_local_listeners_kept() {
        let rows = parse_netstat(NETSTAT);
        assert_eq!(rows, vec![(7871, 10676), (36051, 45076), (9000, 45232)]);
    }

    #[test]
    fn ss_rows_are_read() {
        let text = "LISTEN 0 128 127.0.0.1:8769 0.0.0.0:* users:((\"ModelDownloader\",pid=321,fd=5))\n\
                    LISTEN 0 128 10.0.0.5:22 0.0.0.0:* users:((\"sshd\",pid=9,fd=3))\n";
        assert_eq!(parse_ss(text), vec![(8769, 321)]);
    }

    #[test]
    fn only_a_downloader_process_gives_candidates() {
        let pids: BTreeSet<u32> = [45076, 45232].into();
        let rows = parse_netstat(NETSTAT);
        assert_eq!(candidate_ports(&rows, &pids), vec![36051, 9000]);
        assert!(candidate_ports(&rows, &BTreeSet::new()).is_empty());
    }

    #[test]
    fn health_must_have_the_downloaders_shape() {
        assert!(is_health(&json!({"ok": true, "version": "1.2.3", "schema": 1})));
        assert!(!is_health(&json!({"ok": true})));
        assert!(!is_health(&json!({"ok": false, "version": "1", "schema": 1})));
    }

    #[test]
    fn only_loopback_addresses_are_called() {
        assert_eq!(check_url("http://127.0.0.1:36051/").unwrap(), "http://127.0.0.1:36051");
        assert_eq!(check_url("http://localhost:1").unwrap(), "http://localhost:1");
        assert!(check_url("http://192.168.1.5:80").is_err());
        assert!(check_url("https://127.0.0.1:1").is_err());
        assert!(check_url("http://127.0.0.1@evil.example:80").is_err());
        assert!(check_url("http://evil.example:80").is_err());
    }

    #[test]
    fn links_must_be_huggingface_models() {
        assert!(check_link("https://huggingface.co/unsloth/Mistral-Large-4-1T-A52B-GGUF").is_ok());
        assert!(check_link("https://hf.co/org/repo/tree/main").is_ok());
        assert!(check_link("http://huggingface.co/org/repo").is_err());
        assert!(check_link("https://evil.example/huggingface.co/org/repo").is_err());
        assert!(check_link("https://huggingface.co/org").is_err());
        assert!(check_link("https://huggingface.co/org/re po").is_err());
    }

    fn job(state: &str, total: u64, done: u64, rate: f64) -> Value {
        json!({
            "id": "job1", "name": "org/repo - GGUF", "repo_id": "org/repo", "state": state, "error": "",
            "download_root": "C:\\Models", "options": {"dest_dir": "F:\\Models\\org\\repo"},
            "totals": {"total_bytes": total, "bytes_done": done, "progress": done as f64 / total as f64,
                       "files_total": 4, "files_done": 1, "files_failed": 0},
            "stats": {"rate_bps": rate}, "updated_at": 900.0
        })
    }

    #[test]
    fn a_running_job_that_records_nothing_is_reported() {
        let dash = json!({"active_job_count": 1});
        let roomy = vec![("F:\\".to_string(), 10_u64.pow(12))];
        let j = job("running", 1_000, 400, 10.0);
        let fresh = summarize("1.2.3", &dash, &[j.clone()], &roomy, 1000.0);
        assert!(fresh["warnings"].as_array().unwrap().is_empty());
        let stale = summarize("1.2.3", &dash, &[j], &roomy, 900.0 + STALL_SECS as f64 + 120.0);
        let w = stale["warnings"].to_string();
        assert!(w.contains("recorded nothing for 32 minutes"), "{w}");
        // a paused job is meant to be quiet
        let paused = summarize("1.2.3", &dash, &[job("paused_user", 10, 1, 0.0)], &roomy, 99_999.0);
        assert!(paused["warnings"].as_array().unwrap().is_empty());
    }

    #[test]
    fn free_space_is_that_of_the_drive_the_folder_is_on() {
        let m = vec![
            ("C:\\".to_string(), 85),
            ("F:\\".to_string(), 2105),
            ("F:\\Models".to_string(), 7),
        ];
        assert_eq!(free_on("F:\\Other\\x", &m), Some(2105));
        assert_eq!(free_on("f:/models/unsloth/x", &m), Some(7));
        assert_eq!(free_on("C:\\Users\\x", &m), Some(85));
        assert_eq!(free_on("D:\\x", &m), None);
        assert_eq!(free_on("F:\\ModelsExtra", &m), Some(2105));
    }

    #[test]
    fn a_running_job_gets_progress_and_time_left() {
        let j = summarize_job(&job("running", 1_000, 400, 10.0), 1000.0);
        assert_eq!(j["eta_secs"], json!(60));
        assert_eq!(j["live"], json!(true));
        assert_eq!(j["folder"], json!("F:\\Models\\org\\repo"));
        let paused = summarize_job(&job("paused_user", 1_000, 400, 0.0), 1000.0);
        assert!(paused["eta_secs"].is_null());
        assert_eq!(paused["live"], json!(true));
        assert_eq!(
            summarize_job(&job("completed", 10, 10, 0.0), 1000.0)["live"],
            json!(false)
        );
    }

    #[test]
    fn warnings_name_a_failure_a_quota_pause_and_a_drive_too_small() {
        let dash = json!({"disk_free": 100, "download_root": "C:\\Models", "active_job_count": 1,
                          "quota": {"month": "2026-12", "used": 5, "cap": null, "unlimited": true},
                          "stats": {"rate_bps": 5.0}});
        let big = job("running", 1_000, 400, 10.0);
        let mounts = vec![("C:\\".to_string(), 5_000), ("F:\\".to_string(), 100)];
        let out = summarize("1.2.3", &dash, &[big], &mounts, 1000.0);
        let w = out["warnings"].to_string();
        assert!(w.contains("still needs") && w.contains("drive"), "{w}");

        let mut failed = job("failed", 10, 1, 0.0);
        failed["error"] = json!("disk full");
        let out = summarize("1.2.3", &dash, &[failed], &mounts, 1000.0);
        assert!(out["warnings"].to_string().contains("disk full"));

        let out = summarize("1.2.3", &dash, &[job("paused_quota", 10, 1, 0.0)], &mounts, 1000.0);
        assert!(out["warnings"].to_string().contains("allowance"));

        let roomy = vec![("F:\\".to_string(), 10_u64.pow(12))];
        let ok = summarize("1.2.3", &dash, &[job("running", 1_000, 400, 10.0)], &roomy, 1000.0);
        assert!(ok["warnings"].as_array().unwrap().is_empty());
        assert_eq!(ok["folders"], json!(["C:\\Models", "F:\\Models\\org\\repo"]));
    }

    /// Needs a running ModelDownloader: `cargo test downloader::tests::live -- --ignored --nocapture`. Reads only.
    #[tokio::test]
    #[ignore]
    async fn live() {
        let d = Downloader::connect().await.expect("a running ModelDownloader");
        let dash = d.get("/api/dashboard").await.unwrap();
        let jobs = full_jobs(&d, &dash).await;
        let out = summarize(&d.version, &dash, &jobs, &mounts(), 1797049399.0);
        println!("{}", serde_json::to_string_pretty(&out).unwrap());
        assert_eq!(out["reachable"], json!(true));
    }
}
