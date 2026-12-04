//! Runs a program to the end with a time and output limit (the same helper the media module has on the integration
//! branch; it lives here so Nemotron does not depend on that branch).

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What a finished child process left.
#[derive(Debug)]
pub struct Out {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    /// The last of stderr (at most [`STDERR_KEPT`] bytes).
    pub stderr: String,
}

/// How much of a child's stderr is kept.
pub const STDERR_KEPT: usize = 16 * 1024;

/// A child process must not open a console window on Windows.
pub fn quiet(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Runs `cmd` to the end, or kills it when it takes longer than `timeout` or writes more than `max_stdout` bytes.
/// Standard input is closed. Blocking: call it from `spawn_blocking`.
pub fn run(mut cmd: Command, timeout: Duration, max_stdout: usize) -> Result<Out, String> {
    quiet(&mut cmd);
    let name = cmd.get_program().to_string_lossy().to_string();
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot run {name}: {e}"))?;
    let over = Arc::new(AtomicBool::new(false));
    let mut so = child.stdout.take().ok_or("no standard output")?;
    let mut se = child.stderr.take().ok_or("no standard error")?;
    let flag = over.clone();
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            match so.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if buf.len() + n > max_stdout {
                        flag.store(true, Ordering::Release);
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
            }
        }
        buf
    });
    let errs = std::thread::spawn(move || {
        let mut keep: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 8 * 1024];
        loop {
            match se.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    keep.extend_from_slice(&chunk[..n]);
                    if keep.len() > STDERR_KEPT {
                        let cut = keep.len() - STDERR_KEPT;
                        keep.drain(..cut);
                    }
                }
            }
        }
        String::from_utf8_lossy(&keep).to_string()
    });
    let begun = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) => {}
            Err(e) => break Err(format!("{name}: {e}")),
        }
        if over.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = errs.join();
            return Err(format!("{name} wrote more than {max_stdout} bytes; stopped"));
        }
        if begun.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = errs.join();
            return Err(format!("{name} took longer than {} s; stopped", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }?;
    let stdout = reader.join().unwrap_or_default();
    let stderr = errs.join().unwrap_or_default();
    if over.load(Ordering::Acquire) {
        return Err(format!("{name} wrote more than {max_stdout} bytes; stopped"));
    }
    Ok(Out {
        ok: status.success(),
        code: status.code(),
        stdout,
        stderr,
    })
}
