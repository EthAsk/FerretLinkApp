//! One-time support sessions: someone with no FerretLink installed gets a short
//! code and runs a small program that removes itself afterwards.
//!
//! A technician makes a 6-digit code for a site. The user opens the support
//! page, enters it and downloads a zip holding the support tool and a small
//! settings file with the code. The tool redeems the code for a temporary
//! device in that site, asks the user to allow screen sharing as usual, and
//! when the session ends (the technician ends it, the user quits, or it's
//! been offline a couple of minutes) the device is deleted and the tool
//! removes itself.
//!
//! A code works once and for 30 minutes. Codes are stored only as hashes and
//! guessing is limited per address and across the whole server.

use std::io::{Cursor, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{ws::Message, State, WebSocketUpgrade},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Form, Json,
};
use ferretlink_proto::{valid_device_id, Msg, OneTimeInfo};
use rusqlite::{params, OptionalExtension};
use sha2::{Digest, Sha256};

use crate::auth::{client_ip, error, no_store};
use crate::{header as hdr, now, AppState};

const CODE_SECS: i64 = 30 * 60;
/// A temporary device offline this long (or older than the cap) is removed.
const OFFLINE_SECS: i64 = 180;
const MAX_AGE_SECS: i64 = 12 * 3600;
/// Wrong codes tolerated across the whole server per window.
const GLOBAL_FAILS: u32 = 30;
const IP_FAILS: u32 = 8;
const WINDOW: Duration = Duration::from_secs(10 * 60);

/// Failed code attempts: (count, window start), globally and per address.
#[derive(Default)]
pub struct Guesses {
    global: Mutex<Option<(u32, Instant)>>,
    per_ip: Mutex<std::collections::HashMap<String, (u32, Instant)>>,
}

impl Guesses {
    pub(crate) fn blocked(&self, ip: &str) -> bool {
        let mut g = self.global.lock().unwrap();
        if g.is_some_and(|(_, t)| t.elapsed() > WINDOW) {
            *g = None;
        }
        if g.is_some_and(|(n, _)| n >= GLOBAL_FAILS) {
            return true;
        }
        let mut m = self.per_ip.lock().unwrap();
        m.retain(|_, (_, t)| t.elapsed() < WINDOW);
        m.get(ip).is_some_and(|(n, _)| *n >= IP_FAILS)
    }

    pub(crate) fn fail(&self, ip: &str) {
        let mut g = self.global.lock().unwrap();
        let e = g.get_or_insert((0, Instant::now()));
        e.0 += 1;
        let mut m = self.per_ip.lock().unwrap();
        m.entry(ip.to_string()).or_insert((0, Instant::now())).0 += 1;
    }
}

pub fn init(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS onetime (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             code_hash TEXT NOT NULL,
             site_id INTEGER NOT NULL,
             label TEXT NOT NULL,
             created_by TEXT NOT NULL,
             created INTEGER NOT NULL,
             expires INTEGER NOT NULL,
             device_id TEXT,
             ended INTEGER NOT NULL DEFAULT 0);",
    )
}

fn hash(code: &str) -> String {
    Sha256::digest(format!("ferretlink-onetime:{code}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn digits(code: &str) -> String {
    code.chars().filter(char::is_ascii_digit).take(6).collect()
}

fn random_code() -> String {
    loop {
        let mut b = [0u8; 4];
        getrandom::getrandom(&mut b).expect("system random number generator");
        let n = u32::from_le_bytes(b);
        // Rejection sampling: every code equally likely.
        if n < u32::MAX - u32::MAX % 1_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

impl AppState {
    pub fn create_onetime(&self, site_id: i64, label: &str, who: &str) -> Result<(String, i64), String> {
        let label: String = label.trim().chars().filter(|c| !c.is_control()).take(80).collect();
        let db = self.db.lock().unwrap();
        let site_ok: bool = db
            .query_row("SELECT 1 FROM site WHERE id = ?1", [site_id], |_| Ok(true))
            .optional()
            .ok()
            .flatten()
            .unwrap_or(false);
        if !site_ok {
            return Err("That site no longer exists.".into());
        }
        let expires = now() + CODE_SECS;
        for _ in 0..20 {
            let code = random_code();
            let h = hash(&code);
            let clash: bool = db
                .query_row(
                    "SELECT 1 FROM onetime WHERE code_hash = ?1 AND device_id IS NULL AND ended = 0 AND expires > ?2",
                    params![h, now()],
                    |_| Ok(true),
                )
                .optional()
                .ok()
                .flatten()
                .unwrap_or(false);
            if clash {
                continue;
            }
            db.execute(
                "INSERT INTO onetime(code_hash, site_id, label, created_by, created, expires)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![h, site_id, label, who, now(), expires],
            )
            .map_err(|e| e.to_string())?;
            return Ok((code, expires));
        }
        Err("Couldn't make a code. Try again.".into())
    }

    /// The label of a waiting code, without using it.
    fn onetime_peek(&self, code: &str) -> Option<String> {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT label FROM onetime
                  WHERE code_hash = ?1 AND device_id IS NULL AND ended = 0 AND expires > ?2",
                params![hash(code), now()],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// Use a code: a temporary device in its site. (device ID, secret, site ID)
    fn redeem(&self, code: &str, hostname: &str, os: &str) -> Option<(String, String, i64, String)> {
        let mut db = self.db.lock().unwrap();
        let tx = db.transaction().ok()?;
        let (id, site_id, label): (i64, i64, String) = tx
            .query_row(
                "SELECT id, site_id, label FROM onetime
                  WHERE code_hash = ?1 AND device_id IS NULL AND ended = 0 AND expires > ?2",
                params![hash(code), now()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .ok()??;
        let device_id = uuid::Uuid::new_v4().to_string();
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).ok()?;
        let secret: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let secret_hash: String = Sha256::digest(secret.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        tx.execute(
            "INSERT INTO devices(device_id, hostname, os, last_seen, site_id, secret_hash, temporary)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1)",
            params![device_id, hostname, os, now(), site_id, secret_hash],
        )
        .ok()?;
        tx.execute("UPDATE onetime SET device_id = ?2 WHERE id = ?1", params![id, device_id])
            .ok()?;
        tx.commit().ok()?;
        Some((device_id, secret, site_id, label))
    }

    pub fn onetime_list(&self) -> Vec<OneTimeInfo> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) = db.prepare(
            "SELECT id, site_id, label, created_by, expires, device_id FROM onetime
              WHERE ended = 0 AND (device_id IS NOT NULL OR expires > ?1) ORDER BY id DESC",
        ) else {
            return vec![];
        };
        stmt.query_map([now()], |r| {
            Ok(OneTimeInfo {
                id: r.get(0)?,
                site_id: r.get(1)?,
                label: r.get(2)?,
                created_by: r.get(3)?,
                expires: r.get(4)?,
                device_id: r.get(5)?,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn onetime_site(&self, id: i64) -> Option<i64> {
        self.db
            .lock()
            .unwrap()
            .query_row("SELECT site_id FROM onetime WHERE id = ?1", [id], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    /// Cancel a waiting code or end a session: the device is removed and, if
    /// connected, told to remove itself. Returns the device that was ended.
    pub fn end_onetime(&self, id: i64) -> Result<Option<String>, String> {
        let device: Option<String> = {
            let db = self.db.lock().unwrap();
            let row: Option<Option<String>> = db
                .query_row("SELECT device_id FROM onetime WHERE id = ?1 AND ended = 0", [id], |r| r.get(0))
                .optional()
                .map_err(|e| e.to_string())?;
            let Some(device) = row else {
                return Err("That session has already ended.".into());
            };
            let _ = db.execute("UPDATE onetime SET ended = 1 WHERE id = ?1", [id]);
            device
        };
        if let Some(d) = &device {
            self.remove_device(d);
            if let Some(a) = self.agents.lock().unwrap().remove(d) {
                let _ = a.send(Msg::Revoked);
            }
        }
        Ok(device)
    }

    /// Remove one-time devices that finished (offline a while, or too old),
    /// and tidy old rows. Returns whether any device was removed.
    pub fn sweep_onetime(&self) -> bool {
        let online: std::collections::HashSet<String> =
            self.agents.lock().unwrap().keys().cloned().collect();
        let stale: Vec<(i64, String)> = {
            let db = self.db.lock().unwrap();
            let Ok(mut stmt) = db.prepare(
                "SELECT o.id, d.device_id, d.last_seen, o.created FROM onetime o
                   JOIN devices d ON d.device_id = o.device_id WHERE o.ended = 0 AND d.temporary = 1",
            ) else {
                return false;
            };
            stmt.query_map((), |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
            })
            .map(|it| {
                it.filter_map(Result::ok)
                    .filter(|(_, d, seen, created)| {
                        !online.contains(d) && (now() - seen > OFFLINE_SECS || now() - created > MAX_AGE_SECS)
                    })
                    .map(|(id, d, _, _)| (id, d))
                    .collect()
            })
            .unwrap_or_default()
        };
        {
            let db = self.db.lock().unwrap();
            let _ = db.execute(
                "UPDATE onetime SET ended = 1 WHERE device_id IS NULL AND expires < ?1",
                [now()],
            );
            // Removed by a technician from the device's Manage window.
            let _ = db.execute(
                "UPDATE onetime SET ended = 1 WHERE device_id IS NOT NULL AND ended = 0
                   AND device_id NOT IN (SELECT device_id FROM devices)",
                (),
            );
            let _ = db.execute("DELETE FROM onetime WHERE ended = 1 AND created < ?1", [now() - 30 * 86400]);
        }
        for (id, d) in &stale {
            let _ = self.end_onetime(*id);
            self.audit(d, "one-time session ended; temporary device removed");
        }
        !stale.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Public endpoints

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'";

pub(crate) fn page(body: &'static [u8], mime: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

pub async fn support_page() -> Response {
    page(include_bytes!("../support/support.html"), "text/html; charset=utf-8")
}
pub async fn support_js() -> Response {
    page(include_bytes!("../support/support.js"), "text/javascript; charset=utf-8")
}
pub async fn support_css() -> Response {
    page(include_bytes!("../support/support.css"), "text/css; charset=utf-8")
}

/// Zips of the support tool per platform, made at release time.
fn runner_dir() -> std::path::PathBuf {
    std::env::var_os("FERRETLINK_RUNNER_DIR")
        .map_or_else(|| "/opt/ferretlink/runners".into(), Into::into)
}

fn valid_platform(p: &str) -> bool {
    !p.is_empty() && p.len() <= 32 && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn platforms() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(runner_dir())
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".zip").map(String::from))
        .filter(|p| valid_platform(p))
        .collect();
    v.sort();
    v
}

#[derive(serde::Deserialize)]
pub struct CodeRequest {
    code: String,
}

/// The server's address as the user's tool should reach it: the public URL
/// if set, else the host they're using.
pub(crate) fn agent_url(headers: &HeaderMap) -> String {
    if let Some(u) = crate::licence::console_url() {
        let host = ferretlink_licence::host_of(&u);
        if !host.is_empty() {
            return format!("wss://{host}/agent/ws");
        }
    }
    let host = hdr(headers, "host").unwrap_or("localhost");
    let scheme = if hdr(headers, "x-forwarded-proto") == Some("http") { "ws" } else { "wss" };
    format!("{scheme}://{host}/agent/ws")
}

async fn check_code(st: &Arc<AppState>, headers: &HeaderMap, code: &str) -> Result<(String, String), Response> {
    let ip = client_ip(headers);
    if st.guesses.blocked(&ip) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "Too many wrong codes. Wait a few minutes and try again."));
    }
    let code = digits(code);
    match (code.len() == 6).then(|| st.onetime_peek(&code)).flatten() {
        Some(label) => Ok((code, label)),
        None => {
            st.guesses.fail(&ip);
            tokio::time::sleep(Duration::from_millis(500)).await;
            Err(error(StatusCode::NOT_FOUND, "That code isn't valid. It may have been used or expired. Ask your technician for a new one."))
        }
    }
}

/// POST /support/check
pub async fn support_check(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CodeRequest>,
) -> Response {
    match check_code(&st, &headers, &req.code).await {
        Err(r) => r,
        Ok((_, label)) => {
            let ps: Vec<_> = platforms().into_iter().map(|p| serde_json::json!({ "platform": p })).collect();
            no_store(Json(serde_json::json!({ "label": label, "platforms": ps })).into_response())
        }
    }
}

#[derive(serde::Deserialize)]
pub struct DownloadForm {
    code: String,
    platform: String,
}

/// Copy the base zip and add `ferretlink-run.json` beside the program.
fn with_settings(base: &[u8], settings: &str) -> Result<Vec<u8>, String> {
    let mut src = zip::ZipArchive::new(Cursor::new(base)).map_err(|e| e.to_string())?;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| e.to_string())?;
        if matches!(f.name().as_deref(), Ok("ferretlink-run.json")) {
            continue;
        }
        out.raw_copy_file(f).map_err(|e| e.to_string())?;
    }
    out.start_file("ferretlink-run.json", zip::write::SimpleFileOptions::default())
        .map_err(|e| e.to_string())?;
    out.write_all(settings.as_bytes()).map_err(|e| e.to_string())?;
    Ok(out.finish().map_err(|e| e.to_string())?.into_inner())
}

/// POST /support/download
pub async fn support_download(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(f): Form<DownloadForm>,
) -> Response {
    let (code, label) = match check_code(&st, &headers, &f.code).await {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !valid_platform(&f.platform) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(mut file) = std::fs::File::open(runner_dir().join(format!("{}.zip", f.platform))) else {
        return error(StatusCode::NOT_FOUND, "That download isn't available.");
    };
    let mut base = Vec::new();
    if (&mut file).take(256 * 1024 * 1024).read_to_end(&mut base).is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let settings = serde_json::json!({ "url": agent_url(&headers), "code": code, "label": label }).to_string();
    let Ok(zip) = with_settings(&base, &settings) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    st.audit("one-time", &format!("support tool downloaded ({})", f.platform));
    let mut r = zip.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/zip"));
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"FerretLink-Support.zip\""),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

/// GET /agent/redeem (WebSocket): the support tool trades its code for
/// temporary credentials, sent once over the socket like enrolment.
pub async fn agent_redeem(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let ip = client_ip(&headers);
    if st.guesses.blocked(&ip) {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let code = digits(hdr(&headers, "x-ferretlink-code").unwrap_or(""));
    let hostname: String = hdr(&headers, "x-ferretlink-hostname").unwrap_or("unknown").chars().take(255).collect();
    let os: String = hdr(&headers, "x-ferretlink-os").unwrap_or("").chars().take(64).collect();
    if hdr(&headers, "x-ferretlink-licensed-only").is_some() && !st.licence_status().state.paid() {
        return (StatusCode::PAYMENT_REQUIRED, "licence").into_response();
    }
    let redeemed = (code.len() == 6).then(|| st.redeem(&code, &hostname, &os)).flatten();
    let Some((device_id, secret, site_id, label)) = redeemed else {
        st.guesses.fail(&ip);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        return StatusCode::UNAUTHORIZED.into_response();
    };
    debug_assert!(valid_device_id(&device_id));
    st.audit(
        &device_id,
        &format!("one-time session started in site {site_id} as {hostname} ({os}){}", if label.is_empty() { String::new() } else { format!(" for \"{label}\"") }),
    );
    let _ = st.techs.send(Msg::Devices { devices: st.devices() });
    let _ = st.techs.send(Msg::OneTime { codes: st.onetime_list() });
    let licence = st.licence_text();
    ws.max_message_size(4096)
        .on_upgrade(move |mut sock| async move {
            if let Ok(j) = serde_json::to_string(&Msg::Licence { text: licence }) {
                let _ = sock.send(Message::Text(j)).await;
            }
            if let Ok(j) = serde_json::to_string(&Msg::Enrolled { device_id, secret }) {
                let _ = sock.send(Message::Text(j)).await;
            }
            let _ = sock.close().await;
        })
        .into_response()
}

/// Keep temporary devices tidy.
pub async fn sweeper(st: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tick.tick().await;
        let st2 = st.clone();
        let removed = tokio::task::spawn_blocking(move || st2.sweep_onetime()).await.unwrap_or(false);
        if removed {
            let _ = st.techs.send(Msg::Devices { devices: st.devices() });
            let _ = st.techs.send(Msg::OneTime { codes: st.onetime_list() });
        }
    }
}
