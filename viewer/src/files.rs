//! File transfer with a device, over a FILES_PORT tunnel through the server
//! (see `ferretlink_proto::files`). Browsing keeps one session open; each
//! download and upload has its own, so browsing carries on meanwhile.
//! Downloads are saved to the Downloads folder.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ferretlink_client::{Message, Ws, HDR_DEVICE, HDR_PORT};
use ferretlink_proto::files::{Reply, Request, CHUNK, MAX_UPLOAD};
use ferretlink_proto::{valid_device_id, FILES_PORT};
use futures_util::{SinkExt, StreamExt};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::AsyncWriteExt;

use crate::{percent_decode, Config};

/// The browsing session: (device id, socket).
pub struct Browse(pub tokio::sync::Mutex<Option<(String, Ws)>>);

async fn open(cfg: &Config, device_id: &str) -> Result<Ws, String> {
    if !valid_device_id(device_id) {
        return Err("Invalid device".into());
    }
    let token = cfg.token()?;
    let url = cfg.url().replace("/tech/ws", "/tech/tunnel");
    ferretlink_client::connect_with(
        &url,
        &token,
        &[
            (HDR_DEVICE, device_id.to_string()),
            (HDR_PORT, FILES_PORT.to_string()),
        ],
    )
    .await
    .map_err(|e| e.to_string())
}

async fn send(ws: &mut Ws, r: &Request) -> Result<(), String> {
    let j = serde_json::to_vec(r).map_err(|e| e.to_string())?;
    ws.send(Message::Binary(j))
        .await
        .map_err(|_| "The connection to the device was lost.".to_string())
}

/// The next message: a reply, or a chunk of data.
async fn next(ws: &mut Ws, wait: Duration) -> Result<Vec<u8>, String> {
    loop {
        match tokio::time::timeout(wait, ws.next()).await {
            Err(_) => return Err("The device didn't answer.".into()),
            Ok(None) => return Err("The connection to the device was lost.".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(Message::Binary(b)))) => return Ok(b),
            Ok(Some(Ok(Message::Close(f)))) => {
                // The server closes with the reason when the device can't help.
                let reason = f.map(|f| f.reason.to_string()).unwrap_or_default();
                return Err(if reason.is_empty() {
                    "The device closed the connection.".into()
                } else {
                    reason
                });
            }
            Ok(Some(Ok(_))) => {}
        }
    }
}

async fn reply(ws: &mut Ws) -> Result<Reply, String> {
    let b = next(ws, Duration::from_secs(30)).await?;
    serde_json::from_slice(&b).map_err(|_| "The device sent something unexpected.".to_string())
}

/// List, make a folder, delete or rename, on the browsing session.
#[tauri::command]
pub async fn files_request(
    cfg: tauri::State<'_, Config>,
    browse: tauri::State<'_, Browse>,
    device_id: String,
    req: Request,
) -> Result<Reply, String> {
    if matches!(req, Request::Get { .. } | Request::Put { .. }) {
        return Err("Use download or upload for that.".into());
    }
    let mut slot = browse.0.lock().await;
    // A session left over from another device, or one that died, is replaced.
    let mut reused = false;
    let mut ws = match slot.take() {
        Some((d, ws)) if d == device_id => {
            reused = true;
            ws
        }
        _ => open(&cfg, &device_id).await?,
    };
    let mut result = async {
        send(&mut ws, &req).await?;
        reply(&mut ws).await
    }
    .await;
    if result.is_err() && reused {
        ws = open(&cfg, &device_id).await?;
        result = async {
            send(&mut ws, &req).await?;
            reply(&mut ws).await
        }
        .await;
    }
    let r = result?;
    *slot = Some((device_id, ws));
    match r.error {
        Some(e) => Err(e),
        None => Ok(r),
    }
}

/// Close the browsing session (another device was picked, or the tab closed).
#[tauri::command]
pub async fn files_close(browse: tauri::State<'_, Browse>) -> Result<(), String> {
    if let Some((_, mut ws)) = browse.0.lock().await.take() {
        let _ = ws.close(None).await;
    }
    Ok(())
}

/// A name that's safe to use on this computer.
fn local_name(remote: &str) -> String {
    let base = remote
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("download")
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect::<String>();
    let base = base.trim_start_matches('.').trim().to_string();
    if base.is_empty() {
        "download".into()
    } else {
        base
    }
}

/// `dir/name`, or `dir/name (2).ext` and so on if that's taken.
fn unique(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

fn progress(app: &AppHandle, id: &str, done: u64, total: u64) {
    let _ = app.emit(
        "file_progress",
        serde_json::json!({ "id": id, "done": done, "total": total }),
    );
}

/// Download a file to the Downloads folder. Returns where it was saved.
#[tauri::command]
pub async fn files_download(
    app: AppHandle,
    cfg: tauri::State<'_, Config>,
    device_id: String,
    path: String,
    id: String,
) -> Result<String, String> {
    let dir = app
        .path()
        .download_dir()
        .map_err(|_| "Can't find your Downloads folder.".to_string())?;
    let mut ws = open(&cfg, &device_id).await?;
    send(&mut ws, &Request::Get { path: path.clone() }).await?;
    let head = reply(&mut ws).await?;
    if let Some(e) = head.error {
        return Err(e);
    }
    let dest = unique(&dir, &local_name(&path));
    let part = dest.with_file_name(format!(
        ".{}.part",
        dest.file_name().unwrap_or_default().to_string_lossy()
    ));
    let mut f = tokio::fs::File::create(&part)
        .await
        .map_err(|e| format!("Can't save it: {e}"))?;
    let (total, mut got, mut shown) = (head.size, 0u64, 0u64);
    progress(&app, &id, 0, total);
    let result: Result<(), String> = async {
        while got < total {
            let b = next(&mut ws, Duration::from_secs(60)).await?;
            if got + b.len() as u64 > total {
                return Err("The device sent more than expected.".into());
            }
            f.write_all(&b)
                .await
                .map_err(|e| format!("Can't save it: {e}"))?;
            got += b.len() as u64;
            if got - shown >= 1 << 20 || got == total {
                shown = got;
                progress(&app, &id, got, total);
            }
        }
        f.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }
    .await;
    drop(f);
    let _ = ws.close(None).await;
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(if got < total {
            format!("The download stopped part way ({e}).")
        } else {
            e
        });
    }
    tokio::fs::rename(&part, &dest)
        .await
        .map_err(|e| format!("Can't save it: {e}"))?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Upload a file into a folder on the device. The bytes are the raw request
/// body; the device, folder and name (URI-encoded) come in headers. If the
/// name is taken and `x-overwrite` isn't set, the reply has `exists`.
#[tauri::command]
pub async fn files_upload(
    app: AppHandle,
    cfg: tauri::State<'_, Config>,
    request: tauri::ipc::Request<'_>,
) -> Result<Reply, String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("No file was sent.".into());
    };
    let get = |k: &str| {
        request
            .headers()
            .get(k)
            .and_then(|v| v.to_str().ok())
            .and_then(percent_decode)
    };
    let device_id = get("x-device").ok_or("Missing device")?;
    let dir = get("x-dir").ok_or("Missing folder")?;
    let name = get("x-name").ok_or("Missing file name")?;
    let id = get("x-id").unwrap_or_default();
    let overwrite = get("x-overwrite").as_deref() == Some("1");
    if data.len() as u64 > MAX_UPLOAD {
        return Err("That file is too large.".into());
    }
    let data = data.clone();
    let mut ws = open(&cfg, &device_id).await?;
    send(
        &mut ws,
        &Request::Put {
            dir,
            name,
            size: data.len() as u64,
            overwrite,
        },
    )
    .await?;
    let ready = reply(&mut ws).await?;
    if ready.error.is_some() {
        let _ = ws.close(None).await;
        return if ready.exists {
            Ok(ready)
        } else {
            Err(ready.error.unwrap_or_default())
        };
    }
    let total = data.len() as u64;
    progress(&app, &id, 0, total);
    let mut sent = 0u64;
    for chunk in data.chunks(CHUNK) {
        ws.send(Message::Binary(chunk.to_vec()))
            .await
            .map_err(|_| "The upload stopped part way (connection lost).".to_string())?;
        sent += chunk.len() as u64;
        progress(&app, &id, sent, total);
    }
    let done = reply(&mut ws).await?;
    let _ = ws.close(None).await;
    match done.error {
        Some(e) => Err(e),
        None => Ok(done),
    }
}

/// Show a downloaded file in Finder / Explorer.
#[tauri::command]
pub fn files_reveal(app: AppHandle, path: String) -> Result<(), String> {
    // Only things in Downloads (where downloads go).
    let dir = app.path().download_dir().map_err(|e| e.to_string())?;
    let p = PathBuf::from(&path);
    if !p.starts_with(&dir) || !p.exists() {
        return Err("That file isn't in Downloads any more.".into());
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("open").arg("-R").arg(&p).spawn();
    #[cfg(windows)]
    let r = std::process::Command::new("explorer")
        .arg(format!("/select,{}", p.display()))
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let r = std::process::Command::new("xdg-open").arg(&dir).spawn();
    r.map(|_| ()).map_err(|e| e.to_string())
}
