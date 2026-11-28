//! File transfer for a technician, over a FILES_PORT tunnel (see
//! [`ferretlink_proto::files`]). Runs with the agent's rights (SYSTEM with the
//! Windows service). Listing isn't logged; every download, upload, new
//! folder, delete and rename is sent to the server's audit log.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use ferretlink_client::{Message, Ws};
use ferretlink_proto::files::{valid_name, Entry, Reply, Request, CHUNK, MAX_UPLOAD};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Most entries listed in one folder (keeps replies under the relay's limit).
const MAX_ENTRIES: usize = 4000;
/// Longest wait for the next piece of an upload.
const IDLE: Duration = Duration::from_secs(60);

fn fail(msg: impl Into<String>) -> Reply {
    Reply {
        error: Some(msg.into()),
        ..Default::default()
    }
}

fn why(e: std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "It isn't there any more.".into(),
        std::io::ErrorKind::PermissionDenied => "Access denied.".into(),
        std::io::ErrorKind::AlreadyExists => "Something with that name is already there.".into(),
        _ => e.to_string(),
    }
}

async fn send(ws: &mut Ws, r: &Reply) -> bool {
    match serde_json::to_vec(r) {
        Ok(j) => ws.send(Message::Binary(j)).await.is_ok(),
        Err(_) => false,
    }
}

/// An absolute path, or an error to send back.
fn absolute(p: &str) -> Result<PathBuf, Reply> {
    let path = PathBuf::from(p);
    if p.is_empty() || !path.is_absolute() {
        return Err(fail("Use a full path."));
    }
    Ok(path)
}

fn modified(m: &std::fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn roots() -> Vec<Entry> {
    let root = |p: String| Entry {
        name: p.clone(),
        path: p,
        dir: true,
        size: 0,
        modified: 0,
    };
    if cfg!(windows) {
        (b'A'..=b'Z')
            .map(|c| format!("{}:\\", c as char))
            .filter(|p| Path::new(p).exists())
            .map(root)
            .collect()
    } else {
        let mut v = vec![root("/".into())];
        if let Ok(home) = std::env::var("HOME") {
            v.push(root(home));
        }
        v
    }
}

async fn list(p: &str) -> Reply {
    if p.is_empty() {
        return Reply {
            entries: roots(),
            ..Default::default()
        };
    }
    let path = match absolute(p) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let mut rd = match tokio::fs::read_dir(&path).await {
        Ok(rd) => rd,
        Err(e) => return fail(why(e)),
    };
    let mut entries = Vec::new();
    let mut more = false;
    while let Ok(Some(e)) = rd.next_entry().await {
        if entries.len() >= MAX_ENTRIES {
            more = true;
            break;
        }
        let full = e.path();
        // Follow links, so a linked folder opens like a folder.
        let meta = match tokio::fs::metadata(&full).await {
            Ok(m) => m,
            Err(_) => match e.metadata().await {
                Ok(m) => m,
                Err(_) => continue,
            },
        };
        entries.push(Entry {
            name: e.file_name().to_string_lossy().into_owned(),
            path: full.to_string_lossy().into_owned(),
            dir: meta.is_dir(),
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: modified(&meta),
        });
    }
    entries.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Reply {
        path: path.to_string_lossy().into_owned(),
        // At a drive or `/`, "up" goes to the list of drives.
        parent: Some(
            path.parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        entries,
        more,
        ..Default::default()
    }
}

/// Send a file. Returns false if the connection should end.
async fn get(ws: &mut Ws, p: &str, audit: &impl Fn(String)) -> bool {
    let path = match absolute(p) {
        Ok(p) => p,
        Err(r) => return send(ws, &r).await,
    };
    let opened = async {
        let f = tokio::fs::File::open(&path).await?;
        let m = f.metadata().await?;
        Ok::<_, std::io::Error>((f, m))
    }
    .await;
    let (mut f, meta) = match opened {
        Ok(x) => x,
        Err(e) => return send(ws, &fail(why(e))).await,
    };
    if meta.is_dir() {
        return send(ws, &fail("That's a folder.")).await;
    }
    let size = meta.len();
    let head = Reply {
        path: p.to_string(),
        size,
        ..Default::default()
    };
    if !send(ws, &head).await {
        return false;
    }
    let mut sent = 0u64;
    let mut buf = vec![0u8; CHUNK];
    while sent < size {
        let want = ((size - sent) as usize).min(CHUNK);
        match f.read(&mut buf[..want]).await {
            Ok(0) | Err(_) => {
                audit(format!("files: download of {p} failed after {sent} bytes"));
                return false; // the technician sees it was cut short
            }
            Ok(n) => {
                if ws.send(Message::Binary(buf[..n].to_vec())).await.is_err() {
                    return false;
                }
                sent += n as u64;
            }
        }
    }
    audit(format!("files: technician downloaded {p} ({size} bytes)"));
    true
}

/// Receive a file. Returns false if the connection should end.
async fn put(
    ws: &mut Ws,
    dir: &str,
    name: &str,
    size: u64,
    overwrite: bool,
    audit: &impl Fn(String),
) -> bool {
    let dir_path = match absolute(dir) {
        Ok(p) => p,
        Err(r) => return send(ws, &r).await,
    };
    if !valid_name(name) {
        return send(ws, &fail("That isn't a valid file name.")).await;
    }
    if size > MAX_UPLOAD {
        return send(ws, &fail("That file is too large.")).await;
    }
    if !dir_path.is_dir() {
        return send(ws, &fail("That folder isn't there any more.")).await;
    }
    let target = dir_path.join(name);
    if target.is_dir() {
        return send(ws, &fail("There's a folder with that name.")).await;
    }
    if target.exists() && !overwrite {
        let r = Reply {
            exists: true,
            error: Some(format!("{name} is already there.")),
            ..Default::default()
        };
        return send(ws, &r).await;
    }
    // Write next to it, then swap in, so a broken upload leaves nothing half-written.
    let part = dir_path.join(format!(".{name}.ferretlink-part"));
    let mut f = match tokio::fs::File::create(&part).await {
        Ok(f) => f,
        Err(e) => return send(ws, &fail(why(e))).await,
    };
    let ready = Reply {
        path: target.to_string_lossy().into_owned(),
        ..Default::default()
    };
    if !send(ws, &ready).await {
        let _ = tokio::fs::remove_file(&part).await;
        return false;
    }
    let mut got = 0u64;
    let mut ok = true;
    while got < size {
        match tokio::time::timeout(IDLE, ws.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                if got + b.len() as u64 > size || f.write_all(&b).await.is_err() {
                    ok = false;
                    break;
                }
                got += b.len() as u64;
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            _ => {
                ok = false;
                break;
            }
        }
    }
    let flushed = ok && f.flush().await.is_ok() && f.sync_all().await.is_ok();
    drop(f);
    if !flushed {
        let _ = tokio::fs::remove_file(&part).await;
        audit(format!(
            "files: upload of {} stopped after {got} bytes",
            target.display()
        ));
        return false;
    }
    if let Err(e) = tokio::fs::rename(&part, &target).await {
        let _ = tokio::fs::remove_file(&part).await;
        return send(ws, &fail(why(e))).await;
    }
    audit(format!(
        "files: technician uploaded {} ({size} bytes{})",
        target.display(),
        if overwrite { ", replacing" } else { "" }
    ));
    send(ws, &ready).await
}

async fn mkdir(dir: &str, name: &str, audit: &impl Fn(String)) -> Reply {
    let dir = match absolute(dir) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !valid_name(name) {
        return fail("That isn't a valid folder name.");
    }
    let path = dir.join(name);
    match tokio::fs::create_dir(&path).await {
        Ok(()) => {
            audit(format!("files: technician made folder {}", path.display()));
            Reply::default()
        }
        Err(e) => fail(why(e)),
    }
}

async fn delete(p: &str, audit: &impl Fn(String)) -> Reply {
    let path = match absolute(p) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let meta = match tokio::fs::symlink_metadata(&path).await {
        Ok(m) => m,
        Err(e) => return fail(why(e)),
    };
    let r = if meta.is_dir() {
        tokio::fs::remove_dir(&path).await.map_err(|e| {
            if path.read_dir().is_ok_and(|mut d| d.next().is_some()) {
                "Only empty folders can be deleted here.".to_string()
            } else {
                why(e)
            }
        })
    } else {
        tokio::fs::remove_file(&path).await.map_err(why)
    };
    match r {
        Ok(()) => {
            audit(format!("files: technician deleted {p}"));
            Reply::default()
        }
        Err(e) => fail(e),
    }
}

async fn rename(p: &str, name: &str, audit: &impl Fn(String)) -> Reply {
    let path = match absolute(p) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !valid_name(name) {
        return fail("That isn't a valid name.");
    }
    let Some(parent) = path.parent() else {
        return fail("That can't be renamed.");
    };
    let to = parent.join(name);
    if to.exists() {
        return fail(format!("{name} is already there."));
    }
    match tokio::fs::rename(&path, &to).await {
        Ok(()) => {
            audit(format!("files: technician renamed {p} to {name}"));
            Reply::default()
        }
        Err(e) => fail(why(e)),
    }
}

/// Answer requests until the technician closes the session.
pub async fn serve(mut ws: Ws, audit: impl Fn(String)) {
    while let Some(Ok(m)) = ws.next().await {
        let data = match m {
            Message::Binary(b) => b,
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(req) = serde_json::from_slice::<Request>(&data) else {
            if !send(&mut ws, &fail("Unknown request.")).await {
                break;
            }
            continue;
        };
        let alive = match req {
            Request::List { path } => send(&mut ws, &list(&path).await).await,
            Request::Get { path } => get(&mut ws, &path, &audit).await,
            Request::Put {
                dir,
                name,
                size,
                overwrite,
            } => put(&mut ws, &dir, &name, size, overwrite, &audit).await,
            Request::Mkdir { dir, name } => send(&mut ws, &mkdir(&dir, &name, &audit).await).await,
            Request::Delete { path } => send(&mut ws, &delete(&path, &audit).await).await,
            Request::Rename { path, name } => {
                send(&mut ws, &rename(&path, &name, &audit).await).await
            }
        };
        if !alive {
            break;
        }
    }
    let _ = ws.close(None).await;
}
