//! Running toolbox items and typed commands for a technician.
//!
//! Files are fetched for one run only, checked against the SHA-256 the server
//! announced, written to a private folder next to the credentials, and deleted
//! afterwards. Background runs have no window and the user isn't told; user
//! session runs go through [`ScreenProvider::run_as_user`] (the Windows
//! service starts them as the signed-in user). Output is capped and runs are
//! stopped after [`RUN_TIMEOUT_SECS`].

use std::sync::Arc;

use crate::ScreenProvider;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ferretlink_proto::{ToolKind, MAX_RUN_OUTPUT, MAX_TOOL_SIZE, RUN_TIMEOUT_SECS};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};

pub struct Job {
    pub run_id: String,
    pub kind: ToolKind,
    pub name: String,
    pub script: Option<String>,
    pub sha256: String,
    pub size: u64,
    pub as_user: bool,
    pub backstage: bool,
}

pub struct Outcome {
    pub exit_code: Option<i32>,
    pub output: String,
    pub truncated: bool,
}

impl Outcome {
    fn failed(msg: impl Into<String>) -> Self {
        Self {
            exit_code: None,
            output: msg.into(),
            truncated: false,
        }
    }
}

/// A private folder for this run, removed on drop.
struct RunDir(PathBuf);
impl Drop for RunDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_dir(run_id: &str) -> Result<RunDir, String> {
    if run_id.is_empty() || !run_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("bad run id".into());
    }
    // Next to the credentials: ProgramData\FerretLink (SYSTEM and admins only)
    // for the Windows service, ~/.ferretlink otherwise.
    let base = ferretlink_client::credentials_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir)
        .join("runs");
    std::fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let dir = base.join(run_id);
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(RunDir(dir))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub async fn execute(
    job: Job,
    url: &str,
    token: &str,
    device_id: &str,
    provider: Arc<dyn ScreenProvider>,
) -> Outcome {
    match prepare_and_run(job, url, token, device_id, provider).await {
        Ok(o) => o,
        Err(e) => Outcome::failed(e),
    }
}

async fn prepare_and_run(
    job: Job,
    url: &str,
    token: &str,
    device_id: &str,
    provider: Arc<dyn ScreenProvider>,
) -> Result<Outcome, String> {
    let dir = run_dir(&job.run_id)?;
    let body: Vec<u8> = match &job.script {
        Some(s) => script_bytes(job.kind, s),
        None => {
            if job.size == 0 || job.size > MAX_TOOL_SIZE {
                return Err("The tool is too large.".into());
            }
            let data = ferretlink_client::fetch_tool(url, token, device_id, &job.run_id, job.size)
                .await
                .map_err(|e| format!("Couldn't download the tool: {e}"))?;
            if hex(&Sha256::digest(&data)) != job.sha256 {
                return Err(
                    "The downloaded tool didn't match its checksum, so it wasn't run.".into(),
                );
            }
            data
        }
    };
    let file = dir.0.join(format!("run.{}", job.kind.extension()));
    std::fs::write(&file, &body).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700));
    }
    if job.backstage {
        let run = provider
            .run_in_backstage(dir.0.clone(), job.kind, file.clone())
            .ok_or("There's no backstage on this computer.")?;
        // No time limit: it lasts until the technician closes its window
        // or backstage ends.
        let r = run.await?;
        return Ok(finish(r.exit_code, &r.output, &[], r.truncated));
    }
    if job.as_user {
        if let Some(run) = provider.run_as_user(dir.0.clone(), job.kind, file.clone()) {
            let limit = Duration::from_secs(RUN_TIMEOUT_SECS + 60);
            let r = tokio::time::timeout(limit, run)
                .await
                .map_err(|_| "No result from the user's session.".to_string())??;
            return Ok(finish(r.exit_code, &r.output, &[], r.truncated));
        }
    }
    let mut cmd = command(job.kind, &file)?;
    cmd.current_dir(&dir.0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start it: {e}"))?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let collect = async {
        let (a, b) = tokio::join!(read_capped(out), read_capped(err));
        let status = child.wait().await;
        (a, b, status)
    };
    let timeout = Duration::from_secs(RUN_TIMEOUT_SECS);
    let Ok(((o, o_cut), (e, e_cut), status)) = tokio::time::timeout(timeout, collect).await else {
        // Dropping the child kills it.
        return Ok(Outcome::failed(format!(
            "Stopped after {} minutes without finishing.",
            RUN_TIMEOUT_SECS / 60
        )));
    };
    Ok(finish(
        status.ok().and_then(|s| s.code()),
        &o,
        &e,
        o_cut || e_cut,
    ))
}

/// Combine stdout and stderr into the reported output, capped.
fn finish(exit_code: Option<i32>, o: &[u8], e: &[u8], mut truncated: bool) -> Outcome {
    let mut output = decode(o);
    if !e.is_empty() {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&decode(e));
    }
    if output.len() > MAX_RUN_OUTPUT {
        let mut end = MAX_RUN_OUTPUT;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        truncated = true;
    }
    Outcome {
        exit_code,
        output,
        truncated,
    }
}

/// Typed commands: PowerShell gets a UTF-8 BOM (so non-ASCII survives),
/// batch files get CRLF line endings.
fn script_bytes(kind: ToolKind, s: &str) -> Vec<u8> {
    match kind {
        ToolKind::Powershell => {
            let mut v = vec![0xEF, 0xBB, 0xBF];
            v.extend_from_slice(s.replace('\n', "\r\n").as_bytes());
            v
        }
        ToolKind::Batch => format!("@echo off\r\n{}\r\n", s.replace('\n', "\r\n")).into_bytes(),
        _ => s.as_bytes().to_vec(),
    }
}

fn command(kind: ToolKind, file: &Path) -> Result<tokio::process::Command, String> {
    let cmd = match kind {
        ToolKind::Powershell => {
            let mut c = tokio::process::Command::new("powershell.exe");
            c.args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(file);
            c
        }
        ToolKind::Batch => {
            let mut c = tokio::process::Command::new("cmd.exe");
            c.arg("/d").arg("/c").arg(file);
            c
        }
        ToolKind::Shell => {
            let mut c = tokio::process::Command::new("/bin/sh");
            c.arg(file);
            c
        }
        ToolKind::Program => tokio::process::Command::new(file),
    };
    Ok(cmd)
}

/// Read a stream, keeping at most MAX_RUN_OUTPUT bytes but draining the rest
/// so the program doesn't block on a full pipe.
async fn read_capped<R: AsyncRead + Unpin>(r: Option<R>) -> (Vec<u8>, bool) {
    let Some(mut r) = r else {
        return (Vec::new(), false);
    };
    let mut kept = Vec::new();
    let mut cut = false;
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = MAX_RUN_OUTPUT.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
                if n > room {
                    cut = true;
                }
            }
        }
    }
    (kept, cut)
}

/// Program output: UTF-8, or UTF-16LE (some Windows tools), or lossy.
fn decode(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.replace("\r\n", "\n");
    }
    if b.len() >= 2
        && b.len().is_multiple_of(2)
        && b.iter().skip(1).step_by(2).filter(|&&x| x == 0).count() > b.len() / 4
    {
        let units: Vec<u16> = b
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units).replace("\r\n", "\n");
    }
    String::from_utf8_lossy(b).replace("\r\n", "\n")
}
