//! Ready-to-run installers for a site. The operator puts the plain programs in
//! `FERRETLINK_DOWNLOAD_DIR` (see scripts/publish-installers.sh); when a
//! technician asks for an installer, the server makes an enrolment key for the
//! site and puts the server address and that key inside the installer, so
//! running it is all that's needed. The key's lifetime is the technician's
//! choice, including "never expires" for RMM, Group Policy and Intune rollouts.

use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::Engine;
use serde::Deserialize;

use crate::auth::{error, no_store, tech_auth};
use crate::AppState;

fn dir() -> PathBuf {
    std::env::var_os("FERRETLINK_DOWNLOAD_DIR")
        .map_or_else(|| "/usr/share/ferretlink/downloads".into(), Into::into)
}

/// What each platform's installer is made from, in the download folder.
const PLATFORMS: &[(&str, &str)] = &[
    ("windows-x86_64", "ferretlink-endpoint-windows-x86_64.zip"),
    ("windows-aarch64", "ferretlink-endpoint-windows-aarch64.zip"),
    ("macos", "FerretLink-macos.pkg"),
    ("linux-x86_64", "ferretlink-service-linux-x86_64"),
    ("linux-aarch64", "ferretlink-service-linux-aarch64"),
];

fn base_file(platform: &str) -> Option<PathBuf> {
    let name = PLATFORMS.iter().find(|(p, _)| *p == platform)?.1;
    let path = dir().join(name);
    path.is_file().then_some(path)
}

/// GET /tech/installers: the platforms this server has programs for.
pub async fn list(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if tech_auth(&st, &headers).is_none() {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    }
    let have: Vec<&str> = PLATFORMS
        .iter()
        .filter(|(p, _)| base_file(p).is_some())
        .map(|(p, _)| *p)
        .collect();
    no_store(Json(have).into_response())
}

#[derive(Deserialize)]
pub struct Request {
    platform: String,
    /// Key lifetime in hours; 0 or missing means it never expires.
    #[serde(default)]
    hours: u32,
    /// How many computers can enrol with it; missing means any number.
    #[serde(default)]
    uses: Option<u32>,
}

/// A finished installer: its bytes, file name and content type.
struct Built {
    body: Vec<u8>,
    name: &'static str,
    ctype: &'static str,
    key_hint: String,
    expires: i64,
}

/// Make the installer for one platform: a new enrolment key for the site, put
/// inside the plain program with the server's address.
fn build(
    st: &AppState,
    headers: &HeaderMap,
    site_id: i64,
    platform: &str,
    hours: u32,
    uses: Option<u32>,
) -> Result<Built, Response> {
    let Some(path) = base_file(platform) else {
        return Err(error(StatusCode::NOT_FOUND, "That installer isn't available on this server."));
    };
    let url = crate::onetime::agent_url(headers);
    if !safe_text(&url, true) {
        return Err(error(StatusCode::INTERNAL_SERVER_ERROR, "The server's address can't go in an installer."));
    }
    let mut base = Vec::new();
    if std::fs::File::open(&path)
        .and_then(|f| f.take(512 * 1024 * 1024).read_to_end(&mut base))
        .is_err()
    {
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let (key, expires) = st
        .create_enrol_key(site_id, hours, uses)
        .map_err(|e| error(StatusCode::BAD_REQUEST, &e))?;
    if !safe_text(&key, false) {
        return Err(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let windows_pkg = platform.starts_with("windows-");
    let body = if windows_pkg {
        windows(&base, &url, &key).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())?
    } else if platform == "macos" {
        unix_script(MAC_HEAD, &base, &url, &key).into_bytes()
    } else {
        unix_script(LINUX_HEAD, &base, &url, &key).into_bytes()
    };
    let (name, ctype) = if windows_pkg {
        ("FerretLink-Windows.zip", "application/zip")
    } else if platform == "macos" {
        ("install-ferretlink-macos.sh", "application/x-sh")
    } else {
        ("install-ferretlink-linux.sh", "application/x-sh")
    };
    Ok(Built { body, name, ctype, key_hint: key[..5].to_string(), expires })
}

fn file_response(b: Built) -> Response {
    let mut r = b.body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(b.ctype));
    h.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", b.name)).unwrap(),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    r
}

fn life(expires: i64) -> String {
    if expires >= crate::org::NEVER { "no expiry".into() } else { format!("expires {expires}") }
}

/// POST /tech/site/:id/installer
pub async fn make(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(site_id): Path<i64>,
    Json(req): Json<Request>,
) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    if !st.access_for(s.tech_id).site(site_id) {
        return error(StatusCode::FORBIDDEN, "You don't have access to that site.");
    }
    let b = match build(&st, &headers, site_id, &req.platform, req.hours, req.uses) {
        Ok(b) => b,
        Err(r) => return r,
    };
    st.audit_as(
        &s.username,
        "installers",
        &format!("installer for site {site_id} downloaded ({}, key {}, {})", req.platform, b.key_hint, life(b.expires)),
    );
    file_response(b)
}

/// Text that goes inside a script: only plain characters, so nothing in it
/// can be read as a command.
fn safe_text(s: &str, url: bool) -> bool {
    !s.is_empty()
        && s.len() <= 300
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b == b'-' || (url && matches!(b, b'.' | b':' | b'/' | b'_' | b'[' | b']'))
        })
}

// ---- Windows: the package zip plus the files that make it one step

fn windows(base: &[u8], url: &str, key: &str) -> Result<Vec<u8>, String> {
    let mut src = zip::ZipArchive::new(Cursor::new(base)).map_err(|e| e.to_string())?;
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let ours = ["Install FerretLink.cmd", "Deploy.ps1", "README.txt"];
    for i in 0..src.len() {
        let f = src.by_index_raw(i).map_err(|e| e.to_string())?;
        if f.name().as_deref().map_or(false, |n| ours.contains(&n)) {
            continue;
        }
        out.raw_copy_file(f).map_err(|e| e.to_string())?;
    }
    let opts = zip::write::SimpleFileOptions::default();
    let mut add = |name: &str, text: String| -> Result<(), String> {
        out.start_file(name, opts).map_err(|e| e.to_string())?;
        out.write_all(text.as_bytes()).map_err(|e| e.to_string())
    };
    add("Install FerretLink.cmd", WIN_CMD.replace('\n', "\r\n"))?;
    add(
        "Deploy.ps1",
        format!(
            "# Installs FerretLink on this computer and enrols it. Silent: for RMM, Group Policy and Intune.\r\n\
             # Run as Administrator or SYSTEM. Exit code 0 means success.\r\n\
             & \"$PSScriptRoot\\install.ps1\" -Url '{url}' -Enrol '{key}'\r\n\
             exit $LASTEXITCODE\r\n"
        ),
    )?;
    add("README.txt", WIN_README.replace('\n', "\r\n"))?;
    Ok(out.finish().map_err(|e| e.to_string())?.into_inner())
}

const WIN_CMD: &str = "@echo off
rem Installs FerretLink on this computer. Unzip the folder first, then double-click this file.
cd /d \"%~dp0\"
if not exist \"%~dp0Deploy.ps1\" (
  echo Unzip the whole folder first, then run this file again.
  pause
  exit /b 1
)
net session >nul 2>&1
if errorlevel 1 (
  powershell -NoProfile -Command \"Start-Process -FilePath '%~f0' -Verb RunAs\"
  exit /b
)
powershell -NoProfile -ExecutionPolicy Bypass -File \"%~dp0Deploy.ps1\"
echo.
pause
";

const WIN_README: &str = "FerretLink for Windows

One computer: unzip this folder, then double-click \"Install FerretLink.cmd\".
It asks for administrator permission, installs, and the computer appears in
your Console within a minute.

Many computers (RMM, Group Policy, Intune): keep the folder together and run
Deploy.ps1 as SYSTEM or Administrator. It is silent and returns exit code 0 on
success.

  Install:    powershell.exe -NoProfile -ExecutionPolicy Bypass -File Deploy.ps1
  Uninstall:  powershell.exe -NoProfile -ExecutionPolicy Bypass -File install.ps1 -Uninstall
  Detect:     file exists  C:\\Program Files\\FerretLink\\ferretlink-service.exe
              (or the service named FerretLink is running)

Intune: package this folder as a Win32 app (IntuneWinAppUtil), use the install
and uninstall commands above, and the detection rule above.
Group Policy: put the folder on a share and run Deploy.ps1 from a computer
startup script.

The enrolment key inside this folder enrols computers into one site. Treat the
folder like a password. If it was made to never expire, revoke the key in the
Console (Enrol devices) when the rollout is finished or if the folder goes
astray; computers already installed keep working.
";

// ---- macOS and Linux: one script with the program inside it

const MAC_HEAD: &str = "#!/bin/sh
# Installs FerretLink on this Mac and enrols it. Run:  sudo sh install-ferretlink-macos.sh
# Also suitable for MDM and RMM tools that run a script as root.
set -eu
[ \"$(id -u)\" = 0 ] || { echo \"Run this with sudo: sudo sh $0\" >&2; exit 1; }
T=$(mktemp -d)
trap 'rm -rf \"$T\"' EXIT
sed '1,/^__PAYLOAD__$/d' \"$0\" | base64 -D > \"$T/FerretLink.pkg\"
installer -pkg \"$T/FerretLink.pkg\" -target /
\"/Library/Application Support/FerretLink/FerretLink Agent.app/Contents/MacOS/ferretlink-service\" install --url 'URL' --enrol 'KEY'
echo \"FerretLink installed. macOS will ask for Screen Recording and Accessibility permission the first time someone connects.\"
exit 0
";

const LINUX_HEAD: &str = "#!/bin/sh
# Installs FerretLink on this Linux computer and enrols it. Run:  sudo sh install-ferretlink-linux.sh
# Also suitable for configuration-management and RMM tools that run a script as root.
set -eu
[ \"$(id -u)\" = 0 ] || { echo \"Run this with sudo: sudo sh $0\" >&2; exit 1; }
T=$(mktemp -d)
trap 'rm -rf \"$T\"' EXIT
sed '1,/^__PAYLOAD__$/d' \"$0\" | base64 -d > \"$T/ferretlink-service\"
chmod 755 \"$T/ferretlink-service\"
\"$T/ferretlink-service\" install --url 'URL' --enrol 'KEY'
exit 0
";

/// The script, then the program as base64 after a marker line.
fn unix_script(head: &str, payload: &[u8], url: &str, key: &str) -> String {
    let mut s = head.replace("'URL'", &format!("'{url}'")).replace("'KEY'", &format!("'{key}'"));
    s.push_str("__PAYLOAD__\n");
    let b64 = base64::engine::general_purpose::STANDARD.encode(payload);
    for chunk in b64.as_bytes().chunks(76) {
        s.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        s.push('\n');
    }
    s
}

// ---- Share links: a web address a client can open to get the installer

pub fn init(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS install_link (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             site_id INTEGER NOT NULL,
             token_hash TEXT NOT NULL,
             hint TEXT NOT NULL,
             label TEXT NOT NULL,
             created INTEGER NOT NULL,
             expires INTEGER NOT NULL,
             uses_left INTEGER,
             key_hours INTEGER NOT NULL,
             key_uses INTEGER,
             created_by TEXT NOT NULL,
             revoked INTEGER NOT NULL DEFAULT 0);",
    )
}

fn token_hash(t: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(format!("ferretlink-install-link:{t}").as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[derive(Deserialize)]
pub struct LinkRequest {
    #[serde(default)]
    label: String,
    /// Days the link works; 0 or missing means it never expires.
    #[serde(default)]
    days: u32,
    /// How many downloads the link allows; missing means any number.
    #[serde(default)]
    uses: Option<u32>,
    /// Lifetime of the key inside each download, in hours; 0 means never expires.
    #[serde(default)]
    key_hours: u32,
    /// How many computers each download's key can enrol; missing means any number.
    #[serde(default)]
    key_uses: Option<u32>,
    /// Email the link to this address.
    #[serde(default)]
    email_to: Option<String>,
}

/// GET /tech/mail: whether the server can send email.
pub async fn mail_status(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if tech_auth(&st, &headers).is_none() {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    }
    no_store(Json(serde_json::json!({ "enabled": crate::mail::enabled() })).into_response())
}

/// POST /tech/site/:id/link
pub async fn make_link(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(site_id): Path<i64>,
    Json(req): Json<LinkRequest>,
) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    if !st.access_for(s.tech_id).site(site_id) {
        return error(StatusCode::FORBIDDEN, "You don't have access to that site.");
    }
    if st.site_tenant(site_id).is_none() {
        return error(StatusCode::BAD_REQUEST, "That site no longer exists.");
    }
    let label: String = req.label.chars().filter(|c| !c.is_control()).take(80).collect();
    let email_to = req.email_to.as_deref().map(str::trim).filter(|e| !e.is_empty()).map(str::to_string);
    if let Some(to) = &email_to {
        if !crate::mail::enabled() {
            return error(StatusCode::BAD_REQUEST, "Email isn't set up on this server.");
        }
        if !crate::mail::valid_address(to) {
            return error(StatusCode::BAD_REQUEST, "That doesn't look like an email address.");
        }
        if !st.mail_limit.allow(&s.username) {
            return error(StatusCode::TOO_MANY_REQUESTS, "That's a lot of emails; try again later.");
        }
    }
    let token = crate::org::random_from(b"abcdefghijkmnpqrstuvwxyz23456789", 28);
    let expires = if req.days == 0 {
        crate::org::NEVER
    } else {
        crate::now() + i64::from(req.days.min(3650)) * 86400
    };
    let key_hours = req.key_hours.min(24 * 3650);
    let inserted = {
        let db = st.db.lock().unwrap();
        db.execute(
            "INSERT INTO install_link(site_id, token_hash, hint, label, created, expires, uses_left, key_hours, key_uses, created_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                site_id,
                token_hash(&token),
                &token[..4],
                label,
                crate::now(),
                expires,
                req.uses.map(|u| i64::from(u.max(1))),
                i64::from(key_hours),
                req.key_uses.map(|u| i64::from(u.max(1))),
                s.username,
            ],
        )
    };
    if inserted.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let host = ferretlink_licence::host_of(&crate::licence::console_url().unwrap_or_default());
    let host = if host.is_empty() { crate::header(&headers, "host").unwrap_or("localhost").to_string() } else { host };
    let url = format!("https://{host}/install/{token}");
    st.audit_as(&s.username, "installers", &format!("share link {}… made for site {site_id} ({})", &token[..4], life(expires)));
    let mut emailed = serde_json::Value::Null;
    if let Some(to) = email_to {
        let brand = st.branding();
        let who = if brand.name.is_empty() { "Ferret Link".to_string() } else { brand.name };
        let until = if expires >= crate::org::NEVER { String::new() } else { "\n\nThis link stops working after a while, so please do it soon.".into() };
        let for_line = if label.is_empty() { String::new() } else { format!("For: {label}\n\n") };
        let body = format!(
            "Hello,\n\n{who} support asked you to install some software on your computer so they can look after it.\n\n{for_line}Open this link on that computer and follow the steps:\n{url}{until}\n\nIf you weren't expecting this, don't open the link; contact your IT support.\n",
        );
        let subject = format!("{who}: install support software");
        let to2 = to.clone();
        let sent = tokio::task::spawn_blocking(move || crate::mail::send_blocking(&to2, &subject, &body))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
        match sent {
            Ok(()) => {
                st.audit_as(&s.username, "installers", &format!("share link emailed to {to}"));
                emailed = serde_json::json!({ "to": to });
            }
            Err(e) => {
                st.audit_as(&s.username, "installers", &format!("share link email to {to} failed: {e}"));
                emailed = serde_json::json!({ "error": e });
            }
        }
    }
    no_store(Json(serde_json::json!({ "url": url, "expires": expires, "emailed": emailed })).into_response())
}

/// GET /tech/links
pub async fn list_links(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let access = st.access_for(s.tech_id);
    let rows: Vec<serde_json::Value> = {
        let db = st.db.lock().unwrap();
        db.prepare(
            "SELECT id, site_id, hint, label, created, expires, uses_left, created_by FROM install_link
              WHERE revoked = 0 AND expires > ?1 AND (uses_left IS NULL OR uses_left > 0) ORDER BY created DESC",
        )
        .and_then(|mut q| {
            q.query_map([crate::now()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, serde_json::json!({
                    "id": r.get::<_, i64>(0)?, "site_id": r.get::<_, i64>(1)?, "hint": r.get::<_, String>(2)?,
                    "label": r.get::<_, String>(3)?, "created": r.get::<_, i64>(4)?, "expires": r.get::<_, i64>(5)?,
                    "uses_left": r.get::<_, Option<i64>>(6)?, "created_by": r.get::<_, String>(7)?,
                })))
            })
            .map(|it| it.filter_map(Result::ok).filter(|(_, site, _)| access.site(*site)).map(|(_, _, v)| v).collect())
        })
        .unwrap_or_default()
    };
    no_store(Json(rows).into_response())
}

/// POST /tech/link/:id/revoke
pub async fn revoke_link(State(st): State<Arc<AppState>>, headers: HeaderMap, Path(id): Path<i64>) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let access = st.access_for(s.tech_id);
    let site: Option<i64> = {
        let db = st.db.lock().unwrap();
        db.query_row("SELECT site_id FROM install_link WHERE id = ?1", [id], |r| r.get(0)).ok()
    };
    match site {
        Some(site) if access.site(site) => {
            let db = st.db.lock().unwrap();
            let _ = db.execute("UPDATE install_link SET revoked = 1 WHERE id = ?1", [id]);
            drop(db);
            st.audit_as(&s.username, "installers", &format!("share link {id} revoked"));
            StatusCode::NO_CONTENT.into_response()
        }
        _ => error(StatusCode::NOT_FOUND, "That link doesn't exist."),
    }
}

struct Link {
    id: i64,
    site_id: i64,
    label: String,
    key_hours: u32,
    key_uses: Option<u32>,
}

/// The link, if the token is good (not revoked, expired or used up).
fn find_link(st: &AppState, token: &str) -> Option<Link> {
    if token.len() != 28 || !token.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        return None;
    }
    let db = st.db.lock().unwrap();
    rusqlite::OptionalExtension::optional(db.query_row(
        "SELECT id, site_id, label, key_hours, key_uses FROM install_link
          WHERE token_hash = ?1 AND revoked = 0 AND expires > ?2 AND (uses_left IS NULL OR uses_left > 0)",
        rusqlite::params![token_hash(token), crate::now()],
        |r| {
            Ok(Link {
                id: r.get(0)?,
                site_id: r.get(1)?,
                label: r.get(2)?,
                key_hours: r.get::<_, i64>(3)?.clamp(0, 24 * 3650) as u32,
                key_uses: r.get::<_, Option<i64>>(4)?.map(|u| u.clamp(1, 1_000_000) as u32),
            })
        },
    ))
    .ok()
    .flatten()
}

fn link_or_block(st: &AppState, headers: &HeaderMap, token: &str) -> Result<Link, Response> {
    let ip = crate::auth::client_ip(headers);
    if st.link_guesses.blocked(&ip) {
        return Err(error(StatusCode::TOO_MANY_REQUESTS, "Too many tries. Wait a few minutes."));
    }
    find_link(st, token).ok_or_else(|| {
        st.link_guesses.fail(&ip);
        error(StatusCode::NOT_FOUND, "This link isn't valid any more. Ask your IT support for a new one.")
    })
}

/// GET /install/:token/info
pub async fn link_info(State(st): State<Arc<AppState>>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    let link = match link_or_block(&st, &headers, &token) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let have: Vec<&str> = PLATFORMS.iter().filter(|(p, _)| base_file(p).is_some()).map(|(p, _)| *p).collect();
    no_store(Json(serde_json::json!({ "label": link.label, "platforms": have })).into_response())
}

/// GET /install/:token/dl/:platform: counts as one use of the link.
pub async fn link_download(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((token, platform)): Path<(String, String)>,
) -> Response {
    let link = match link_or_block(&st, &headers, &token) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let b = match build(&st, &headers, link.site_id, &platform, link.key_hours, link.key_uses) {
        Ok(b) => b,
        Err(r) => return r,
    };
    {
        let db = st.db.lock().unwrap();
        let _ = db.execute("UPDATE install_link SET uses_left = uses_left - 1 WHERE id = ?1 AND uses_left IS NOT NULL", [link.id]);
    }
    st.audit(
        "installers",
        &format!("installer downloaded through share link {} for site {} ({platform}, key {})", link.id, link.site_id, b.key_hint),
    );
    file_response(b)
}

pub async fn link_page() -> Response {
    crate::onetime::page(include_bytes!("../support/install.html"), "text/html; charset=utf-8")
}
pub async fn link_js() -> Response {
    crate::onetime::page(include_bytes!("../support/install.js"), "text/javascript; charset=utf-8")
}
