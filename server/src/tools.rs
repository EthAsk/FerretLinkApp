//! Toolbox: files and typed commands that technicians run on devices.
//!
//! Files are uploaded over `/tech/tool` and kept in the database. A run gets a
//! one-time id; the device fetches the file over `/agent/tool` with that id and
//! checks its SHA-256, runs it, and sends back the exit code and output. Every
//! run is recorded and audited, and the tenant policy can turn runs off.

use std::{sync::Arc, time::Duration, time::Instant};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use ferretlink_proto::{
    valid_device_id, Msg, RunInfo, ToolInfo, ToolKind, ToolUpload, MAX_RUN_OUTPUT, MAX_SCRIPT_LEN,
    MAX_TOOL_SIZE, RUN_TIMEOUT_SECS,
};
use futures_util::StreamExt;
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::{auth::tech_auth, device_auth, header, now, org::clean_name, AppState};

/// A device has this long to fetch a file after a run is sent.
const FETCH_WINDOW: Duration = Duration::from_secs(600);
const CHUNK: usize = 256 * 1024;

fn kind_name(k: ToolKind) -> &'static str {
    match k {
        ToolKind::Powershell => "powershell",
        ToolKind::Batch => "batch",
        ToolKind::Shell => "shell",
        ToolKind::Program => "program",
    }
}

fn kind_from(s: &str) -> ToolKind {
    match s {
        "powershell" => ToolKind::Powershell,
        "batch" => ToolKind::Batch,
        "shell" => ToolKind::Shell,
        _ => ToolKind::Program,
    }
}

/// Whether `kind` can run on a device reporting `os`.
pub fn runs_on(kind: ToolKind, os: &str) -> bool {
    match kind {
        ToolKind::Powershell | ToolKind::Batch => os == "windows",
        ToolKind::Shell => os != "windows",
        ToolKind::Program => true,
    }
}

/// Cut `s` to at most `max` bytes on a character boundary.
fn cut(mut s: String, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    (s, true)
}

impl AppState {
    pub fn init_tools(db: &rusqlite::Connection) -> rusqlite::Result<()> {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS tool (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, kind TEXT NOT NULL,
                 size INTEGER NOT NULL, sha256 TEXT NOT NULL, data BLOB NOT NULL,
                 created INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS run (
                 id TEXT PRIMARY KEY, device_id TEXT NOT NULL, name TEXT NOT NULL,
                 script TEXT, tool_sha256 TEXT, started INTEGER NOT NULL,
                 finished INTEGER, exit_code INTEGER, output TEXT);
             CREATE INDEX IF NOT EXISTS run_device ON run(device_id, started);
             CREATE TABLE IF NOT EXISTS tool_scope (
                 tool_id INTEGER NOT NULL, kind TEXT NOT NULL, org_id INTEGER NOT NULL,
                 PRIMARY KEY (tool_id, kind, org_id));",
        )?;
        // Which session a run used (added after the first release of the table).
        let _ = db.execute(
            "ALTER TABLE run ADD COLUMN as_user INTEGER NOT NULL DEFAULT 0",
            [],
        );
        let _ = db.execute(
            "ALTER TABLE run ADD COLUMN backstage INTEGER NOT NULL DEFAULT 0",
            [],
        );
        Ok(())
    }

    pub fn tools(&self) -> Vec<ToolInfo> {
        let mut list = self.tools_only();
        for t in &mut list {
            t.scopes = self.scope_rows("tool_scope", "tool_id", t.id);
        }
        list
    }

    fn tools_only(&self) -> Vec<ToolInfo> {
        let db = self.db.lock().unwrap();
        db.prepare("SELECT id, name, kind, size, sha256, created FROM tool ORDER BY name")
            .and_then(|mut s| {
                s.query_map([], |r| {
                    Ok(ToolInfo {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        kind: kind_from(&r.get::<_, String>(2)?),
                        size: r.get::<_, i64>(3)? as u64,
                        sha256: r.get(4)?,
                        created: r.get(5)?,
                        scopes: vec![],
                    })
                })?
                .collect()
            })
            .unwrap_or_default()
    }

    /// The last 50 runs on a device, oldest first.
    pub fn runs(&self, device_id: &str) -> Vec<RunInfo> {
        let lost_before = now() - RUN_TIMEOUT_SECS as i64 - 300;
        let db = self.db.lock().unwrap();
        let mut v: Vec<RunInfo> = db
            .prepare(
                "SELECT id, name, started, finished, exit_code, output, as_user, backstage FROM run
                  WHERE device_id = ?1 ORDER BY started DESC LIMIT 50",
            )
            .and_then(|mut s| {
                s.query_map([device_id], |r| {
                    let started: i64 = r.get(2)?;
                    let finished: Option<i64> = r.get(3)?;
                    let mut output: String = r.get::<_, Option<String>>(5)?.unwrap_or_default();
                    if finished.is_none() && started < lost_before {
                        output = "No result came back (the device may have restarted).".into();
                    }
                    Ok(RunInfo {
                        run_id: r.get(0)?,
                        name: r.get(1)?,
                        started,
                        finished,
                        exit_code: r.get(4)?,
                        output,
                        as_user: r.get(6)?,
                        backstage: r.get(7)?,
                    })
                })?
                .collect()
            })
            .unwrap_or_default();
        v.reverse();
        v
    }
}

/// RunTool, RunScript and DeleteTool from a technician.
pub fn tech_request(st: &AppState, who: &str, m: Msg) -> Option<Msg> {
    let result = match m {
        Msg::DeleteTool { tool_id } => {
            let name: Option<String> = {
                let db = st.db.lock().unwrap();
                let name = db
                    .query_row("SELECT name FROM tool WHERE id = ?1", [tool_id], |r| {
                        r.get(0)
                    })
                    .optional()
                    .ok()
                    .flatten();
                let _ = db.execute("DELETE FROM tool WHERE id = ?1", [tool_id]);
                let _ = db.execute("DELETE FROM tool_scope WHERE tool_id = ?1", [tool_id]);
                name
            };
            if let Some(n) = name {
                st.audit_as(who, "toolbox", &format!("removed tool {tool_id} ({n})"));
            }
            let _ = st.techs.send(Msg::Tools { tools: st.tools() });
            Ok(())
        }
        Msg::SetToolScopes { tool_id, scopes } => {
            if !scopes.is_empty() && !st.scopes_exist(&scopes) {
                Err("One of those tenants, companies or sites no longer exists.".to_string())
            } else {
                st.set_tool_scopes(tool_id, &scopes)
                    .map(|()| {
                        st.audit_as(
                            who,
                            "toolbox",
                            &format!("tool {tool_id} is for: {}", crate::describe_scopes(!scopes.is_empty(), &scopes)),
                        );
                        let _ = st.techs.send(Msg::Tools { tools: st.tools() });
                    })
            }
        }
        Msg::RunTool {
            device_id,
            tool_id,
            as_user,
        } => {
            // A tool meant for some clients only runs on their devices.
            let scopes = st.scope_rows("tool_scope", "tool_id", tool_id);
            if !scopes.is_empty()
                && !crate::scope::Access::new(true, scopes, &st.org()).device(st, &device_id)
            {
                return Some(Msg::Error {
                    reason: "That tool isn't available for this client.".into(),
                });
            }
            let tool = {
                let db = st.db.lock().unwrap();
                db.query_row(
                    "SELECT name, kind, size, sha256 FROM tool WHERE id = ?1",
                    [tool_id],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            kind_from(&r.get::<_, String>(1)?),
                            r.get::<_, i64>(2)? as u64,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
                .optional()
                .ok()
                .flatten()
            };
            match tool {
                None => Err("That tool is no longer in the toolbox.".to_string()),
                Some((name, kind, size, sha256)) => start_run(
                    st,
                    who,
                    &device_id,
                    kind,
                    name,
                    None,
                    Some((tool_id, sha256, size)),
                    as_user,
                    false,
                ),
            }
        }
        Msg::RunScript {
            device_id,
            kind,
            script,
            as_user,
        } => {
            let script = script.replace("\r\n", "\n");
            if script.trim().is_empty() || script.len() > MAX_SCRIPT_LEN {
                Err("The command is empty or too long.".to_string())
            } else if kind == ToolKind::Program {
                Err("Pick PowerShell, Command Prompt or shell for a command.".to_string())
            } else {
                let first: String = script
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim()
                    .chars()
                    .take(60)
                    .collect();
                start_run(
                    st,
                    who,
                    &device_id,
                    kind,
                    first,
                    Some(script),
                    None,
                    as_user,
                    false,
                )
            }
        }
        _ => Ok(()),
    };
    result.err().map(|reason| Msg::Error { reason })
}

#[allow(clippy::too_many_arguments)]
fn start_run(
    st: &AppState,
    who: &str,
    device_id: &str,
    kind: ToolKind,
    name: String,
    script: Option<String>,
    tool: Option<(i64, String, u64)>,
    as_user: bool,
    backstage: bool,
) -> Result<(), String> {
    if !valid_device_id(device_id) {
        return Err("Invalid device.".into());
    }
    let device = st
        .device(device_id)
        .ok_or("That device no longer exists.")?;
    let (policy, _) = st
        .device_tenant(device_id)
        .ok_or("Move this device into a site first.")?;
    if !policy.allow_tools {
        return Err(
            "Commands, tools and files are turned off for this tenant (Organisation › Settings)."
                .into(),
        );
    }
    if !runs_on(kind, &device.os) {
        return Err(format!(
            "A {} can't run on {}.",
            match kind {
                ToolKind::Powershell => "PowerShell script",
                ToolKind::Batch => "batch file",
                ToolKind::Shell => "shell script",
                ToolKind::Program => "program",
            },
            device.os
        ));
    }
    let agent = st
        .agents
        .lock()
        .unwrap()
        .get(device_id)
        .cloned()
        .ok_or("The device is offline.")?;
    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let ts = now();
    let (sha256, size) = match &tool {
        Some((tool_id, sha, size)) => {
            let mut fetch = st.tool_fetch.lock().unwrap();
            fetch.retain(|_, (_, _, t)| t.elapsed() < FETCH_WINDOW);
            fetch.insert(
                run_id.clone(),
                (device_id.to_string(), *tool_id, Instant::now()),
            );
            (sha.clone(), *size)
        }
        None => (String::new(), 0),
    };
    {
        let db = st.db.lock().unwrap();
        db.execute(
            "INSERT INTO run(id, device_id, name, script, tool_sha256, started, as_user, backstage)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                run_id,
                device_id,
                name,
                script,
                (!sha256.is_empty()).then_some(&sha256),
                ts,
                as_user,
                backstage
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    let what = match &tool {
        Some((id, sha, _)) => format!("tool {id} \"{name}\" sha256={sha}"),
        None => format!("{} command \"{name}\"", kind_name(kind)),
    };
    let session = if backstage {
        "backstage desktop, from the backstage bar"
    } else if as_user {
        "user session, visible to the user"
    } else {
        "system session, silent"
    };
    st.audit_as(
        who,
        device_id,
        &format!("run {run_id} started: {what} ({session})"),
    );
    agent
        .send(Msg::Run {
            run_id: run_id.clone(),
            kind,
            name: name.clone(),
            script,
            sha256,
            size,
            as_user,
            backstage,
        })
        .map_err(|_| "The device went offline.".to_string())?;
    let _ = st.techs.send(Msg::RunStarted {
        run_id,
        device_id: device_id.to_string(),
        name,
        ts,
        as_user,
        backstage,
    });
    Ok(())
}

/// A device asks to run a toolbox item from its backstage bar. Only while
/// that backstage session is open, and as the technician who opened it.
pub fn backstage_run(st: &AppState, device_id: &str, tunnel_id: &str, tool_id: i64) {
    let who = match st.backstage.lock().unwrap().get(device_id) {
        Some((t, who)) if t == tunnel_id => who.clone(),
        _ => {
            st.audit(
                device_id,
                &format!("backstage run of tool {tool_id} refused: no such backstage session"),
            );
            return;
        }
    };
    let tool = {
        let db = st.db.lock().unwrap();
        db.query_row(
            "SELECT name, kind, size, sha256 FROM tool WHERE id = ?1",
            [tool_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    kind_from(&r.get::<_, String>(1)?),
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, String>(3)?,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
    };
    let result = match tool {
        None => Err("That tool is no longer in the toolbox.".to_string()),
        Some((name, kind, size, sha256)) => start_run(
            st,
            &who,
            device_id,
            kind,
            name,
            None,
            Some((tool_id, sha256, size)),
            false,
            true,
        ),
    };
    if let Err(e) = result {
        st.audit_as(
            &who,
            device_id,
            &format!("backstage run of tool {tool_id} failed: {e}"),
        );
    }
}

/// A device reports a run's result.
pub fn run_finished(
    st: &AppState,
    device_id: &str,
    run_id: String,
    exit_code: Option<i32>,
    output: String,
    truncated: bool,
) {
    let (output, cut_here) = cut(output, MAX_RUN_OUTPUT);
    let truncated = truncated || cut_here;
    let changed = {
        let db = st.db.lock().unwrap();
        db.execute(
            "UPDATE run SET finished = ?1, exit_code = ?2, output = ?3
              WHERE id = ?4 AND device_id = ?5 AND finished IS NULL",
            params![now(), exit_code, output, run_id, device_id],
        )
        .unwrap_or(0)
    };
    if changed == 0 {
        return; // not this device's run, or already finished
    }
    let code = exit_code.map_or("none".to_string(), |c| c.to_string());
    st.audit(device_id, &format!("run {run_id} finished: exit {code}"));
    let _ = st.techs.send(Msg::RunResult {
        run_id,
        device_id: device_id.to_string(),
        exit_code,
        output,
        truncated,
    });
}

/// Technician uploads a toolbox file: a `ToolUpload` JSON message, then the
/// file as binary messages.
pub async fn tech_upload(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(session) = tech_auth(&st, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // The toolbox is shared by every tenant.
    if st.access_for(session.tech_id).limited {
        return StatusCode::FORBIDDEN.into_response();
    }
    ws.max_message_size(2 * CHUNK)
        .on_upgrade(move |mut sock| async move {
            let reply = match receive_tool(&st, &session.username, &mut sock).await {
                Ok(()) => Msg::Tools { tools: st.tools() },
                Err(reason) => Msg::Error { reason },
            };
            if let Ok(j) = serde_json::to_string(&reply) {
                let _ = sock.send(Message::Text(j)).await;
            }
            let _ = sock.close().await;
        })
        .into_response()
}

async fn receive_tool(st: &AppState, who: &str, sock: &mut WebSocket) -> Result<(), String> {
    let meta: ToolUpload = match sock.next().await {
        Some(Ok(Message::Text(t))) => serde_json::from_str(&t).map_err(|e| e.to_string())?,
        _ => return Err("Upload didn't start.".into()),
    };
    let name = clean_name(&meta.name).ok_or("Enter a name for the tool.")?;
    if meta.size == 0 || meta.size > MAX_TOOL_SIZE {
        return Err(format!(
            "Tools must be between 1 byte and {} MB.",
            MAX_TOOL_SIZE / 1024 / 1024
        ));
    }
    let mut data = Vec::with_capacity(meta.size as usize);
    while (data.len() as u64) < meta.size {
        match tokio::time::timeout(Duration::from_secs(60), sock.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                if data.len() as u64 + b.len() as u64 > meta.size {
                    return Err("The upload was bigger than announced.".into());
                }
                data.extend_from_slice(&b);
            }
            _ => return Err("The upload was interrupted.".into()),
        }
    }
    let sha: String = Sha256::digest(&data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    {
        let db = st.db.lock().unwrap();
        db.execute(
            "INSERT INTO tool(name, kind, size, sha256, data, created) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                name,
                kind_name(meta.kind),
                data.len() as i64,
                sha,
                data,
                now()
            ],
        )
        .map_err(|e| e.to_string())?;
    }
    st.audit_as(
        who,
        "toolbox",
        &format!(
            "added tool \"{name}\" ({}, {} bytes, sha256={sha})",
            kind_name(meta.kind),
            data.len()
        ),
    );
    let _ = st.techs.send(Msg::Tools { tools: st.tools() });
    Ok(())
}

/// A device fetches the file for a run it was sent (once, within ten minutes).
pub async fn agent_fetch(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(device) = device_auth(&st, &headers) else {
        tokio::time::sleep(Duration::from_millis(500)).await;
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let run_id = header(&headers, "x-ferretlink-run")
        .unwrap_or("")
        .to_string();
    let entry = {
        let mut fetch = st.tool_fetch.lock().unwrap();
        match fetch.get(&run_id) {
            Some((d, _, t)) if *d == device && t.elapsed() < FETCH_WINDOW => fetch.remove(&run_id),
            _ => None,
        }
    };
    let Some((_, tool_id, _)) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let data: Option<Vec<u8>> = {
        let db = st.db.lock().unwrap();
        db.query_row("SELECT data FROM tool WHERE id = ?1", [tool_id], |r| {
            r.get(0)
        })
        .optional()
        .ok()
        .flatten()
    };
    let Some(data) = data else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ws.max_message_size(4096)
        .on_upgrade(move |mut sock| async move {
            for chunk in data.chunks(CHUNK) {
                if sock.send(Message::Binary(chunk.to_vec())).await.is_err() {
                    return;
                }
            }
            let _ = sock.close().await;
        })
        .into_response()
}
