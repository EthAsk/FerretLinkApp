//! FerretLink Console: the technician app.
//!
//! Technicians sign in with a username, password and authenticator code. The
//! session token is kept in the system keychain (macOS Keychain, Windows
//! Credential Manager); the server address and certificate path are kept in
//! the app's settings file. `ferretlink://connect?device=…&proto=…` links (from
//! the web admin) open a remote session after the technician confirms.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{collections::HashMap, sync::Mutex, time::Duration};

use ferretlink_client::Message;
use ferretlink_proto::{valid_device_id, Msg, Role, MAX_TEXT_LEN};
use futures_util::{SinkExt, StreamExt};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, watch};

mod files;
mod native;

struct Outbox(mpsc::UnboundedSender<Msg>);
/// Server URL and the signed-in technician's session token.
struct Config {
    url: Mutex<String>,
    token: watch::Sender<Option<String>>,
    settings: Mutex<Settings>,
    /// Who owns what, to pick the right tenant's VNC password. Never given to the UI.
    secrets: Mutex<TenantSecrets>,
}

#[derive(Default)]
struct TenantSecrets {
    /// tenant id -> VNC password
    vnc: HashMap<i64, String>,
    /// site id -> tenant id
    site_tenant: HashMap<i64, i64>,
    /// site id -> company id
    site_company: HashMap<i64, i64>,
    /// device id -> site id
    device_site: HashMap<String, i64>,
}

impl TenantSecrets {
    fn vnc_password(&self, device_id: &str) -> Option<String> {
        let site = self.device_site.get(device_id)?;
        let tenant = self.site_tenant.get(site)?;
        self.vnc.get(tenant).cloned()
    }
}
impl Config {
    fn url(&self) -> String {
        self.url.lock().unwrap().clone()
    }
    fn token(&self) -> Result<String, String> {
        self.token
            .borrow()
            .clone()
            .ok_or_else(|| "Not signed in".to_string())
    }
}

/// Saved between runs (no secrets).
#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct Settings {
    /// Server address as typed: host or host:port.
    #[serde(default)]
    server: String,
    /// Root certificate (PEM) for a server with a private CA.
    #[serde(default)]
    ca_file: String,
    #[serde(default)]
    username: String,
    /// "Remember this computer": who, and until when (the token is in the
    /// keychain).
    #[serde(default)]
    remembered_user: String,
    #[serde(default)]
    remembered_until: i64,
}

fn settings_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("settings.json"))
}

fn load_settings(app: &AppHandle) -> Settings {
    settings_path(app)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_settings(app: &AppHandle, s: &Settings) {
    if let Some(p) = settings_path(app) {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(j) = serde_json::to_vec_pretty(s) {
            let _ = std::fs::write(p, j);
        }
    }
}

/// The server's technician socket URL. `FERRETLINK_URL` overrides (for development).
fn ws_url(server: &str) -> Result<String, String> {
    if let Ok(u) = std::env::var("FERRETLINK_URL") {
        return Ok(u);
    }
    let s = server
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("wss://")
        .trim_end_matches('/');
    let host_ok = !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b));
    if !host_ok {
        return Err(
            "Enter the server's address, for example support.example.com.".into(),
        );
    }
    Ok(format!("wss://{s}/tech/ws"))
}

/// An http(s) URL on the same server as the socket URL.
fn http_url(ws: &str, path: &str) -> String {
    let base = ws
        .replacen("wss://", "https://", 1)
        .replacen("ws://", "http://", 1);
    base.replace("/tech/ws", path)
}

const KEYCHAIN_SERVICE: &str = "FerretLink";

fn keychain(server: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("session@{server}")).ok()
}

fn saved_token(server: &str) -> Option<String> {
    keychain(server)?
        .get_password()
        .ok()
        .filter(|t| t.len() >= 32)
}

/// The remember-this-computer token (lets a sign-in skip the password).
fn remember_keychain(server: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(KEYCHAIN_SERVICE, &format!("remember@{server}")).ok()
}

fn saved_remember(server: &str) -> Option<String> {
    remember_keychain(server)?
        .get_password()
        .ok()
        .filter(|t| t.len() >= 32)
}

fn forget_remember_local(server: &str) {
    if let Some(e) = remember_keychain(server) {
        let _ = e.delete_credential();
    }
}

fn forget_token(server: &str) {
    if let Some(e) = keychain(server) {
        let _ = e.delete_credential();
    }
}

struct LastStatus(Mutex<Status>);
/// The toolbox as the server last sent it (remote windows ask for it).
struct ToolCache(Mutex<Vec<ferretlink_proto::ToolInfo>>);

/// The toolbox; with `device_id`, only the tools meant for that device's
/// client (the server checks this too).
#[tauri::command]
fn cached_tools(
    cache: tauri::State<'_, ToolCache>,
    cfg: tauri::State<'_, Config>,
    device_id: Option<String>,
) -> Vec<ferretlink_proto::ToolInfo> {
    let tools = cache.0.lock().unwrap().clone();
    let Some(device_id) = device_id else { return tools };
    let sec = cfg.secrets.lock().unwrap();
    let site = sec.device_site.get(&device_id).copied();
    let company = site.and_then(|s| sec.site_company.get(&s).copied());
    let tenant = site.and_then(|s| sec.site_tenant.get(&s).copied());
    tools
        .into_iter()
        .filter(|t| {
            use ferretlink_proto::OrgKind;
            t.scopes.is_empty()
                || t.scopes.iter().any(|s| match s.kind {
                    OrgKind::Tenant => Some(s.id) == tenant,
                    OrgKind::Company => Some(s.id) == company,
                    OrgKind::Site => Some(s.id) == site,
                })
        })
        .collect()
}
/// Live remote desktop sessions, keyed by their window label.
struct Sessions(Mutex<HashMap<String, std::sync::mpsc::Sender<ferretlink_remote::Input>>>);

#[derive(Clone, serde::Serialize)]
struct Status {
    connected: bool,
    detail: String,
    /// Nobody is signed in: show the sign-in screen.
    signed_out: bool,
}

fn set_status(app: &AppHandle, connected: bool, detail: &str) {
    let signed_out = app
        .try_state::<Config>()
        .map(|c| c.token.borrow().is_none())
        .unwrap_or(true);
    let s = Status {
        connected,
        detail: detail.into(),
        signed_out,
    };
    if let Some(ls) = app.try_state::<LastStatus>() {
        *ls.0.lock().unwrap() = s.clone();
    }
    let _ = app.emit("status", s);
}

#[tauri::command]
fn send_chat(
    outbox: tauri::State<'_, Outbox>,
    device_id: String,
    text: String,
) -> Result<(), String> {
    let text = text.trim().to_string();
    if !valid_device_id(&device_id) || text.is_empty() || text.len() > MAX_TEXT_LEN {
        return Err("Message is empty or too long".into());
    }
    outbox
        .0
        .send(Msg::Chat {
            device_id,
            from: Role::Tech,
            text,
            ts: 0,
        })
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn get_history(outbox: tauri::State<'_, Outbox>, device_id: String) -> Result<(), String> {
    outbox
        .0
        .send(Msg::GetHistory { device_id })
        .map_err(|e| e.to_string())
}

/// Organisation and enrolment requests from the UI. Only these messages may be sent.
#[tauri::command]
fn admin(outbox: tauri::State<'_, Outbox>, msg: Msg) -> Result<(), String> {
    match msg {
        Msg::SetPolicy { .. }
        | Msg::SetConsent { .. }
        | Msg::CreateOrg { .. }
        | Msg::RenameOrg { .. }
        | Msg::DeleteOrg { .. }
        | Msg::MoveDevice { .. }
        | Msg::RemoveDevice { .. }
        | Msg::CreateEnrolKey { .. }
        | Msg::ListEnrolKeys
        | Msg::RevokeEnrolKey { .. }
        | Msg::DeleteTool { .. }
        | Msg::SetToolScopes { .. }
        | Msg::SetLicence { .. }
        | Msg::CreateOneTime { .. }
        | Msg::ListOneTime
        | Msg::EndOneTime { .. }
        | Msg::SetBranding { .. }
        | Msg::RunTool { .. }
        | Msg::RunScript { .. }
        | Msg::GetRuns { .. }
        | Msg::ListTechs
        | Msg::CreateTech { .. }
        | Msg::SetTechScopes { .. }
        | Msg::ResetTech { .. }
        | Msg::SetTechDisabled { .. }
        | Msg::DeleteTech { .. }
        | Msg::GetAudit => outbox.0.send(msg).map_err(|e| e.to_string()),
        _ => Err("Not allowed".into()),
    }
}

/// Decode a `encodeURIComponent` value from a request header.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Add a file to the toolbox. The file's bytes are the raw request body; the
/// name (URI-encoded) and kind come in headers.
#[tauri::command]
async fn upload_tool(
    cfg: tauri::State<'_, Config>,
    request: tauri::ipc::Request<'_>,
) -> Result<(), String> {
    let tauri::ipc::InvokeBody::Raw(data) = request.body() else {
        return Err("No file was sent.".into());
    };
    let get = |k: &str| request.headers().get(k).and_then(|v| v.to_str().ok());
    let name = get("x-tool-name")
        .and_then(percent_decode)
        .ok_or("Missing tool name")?;
    let kind: ferretlink_proto::ToolKind = serde_json::from_value(serde_json::Value::String(
        get("x-tool-kind").unwrap_or("").into(),
    ))
    .map_err(|_| "Unknown tool type".to_string())?;
    if data.is_empty() || data.len() as u64 > ferretlink_proto::MAX_TOOL_SIZE {
        return Err(format!(
            "Tools must be under {} MB.",
            ferretlink_proto::MAX_TOOL_SIZE / 1024 / 1024
        ));
    }
    let token = cfg.token()?;
    let meta = ferretlink_proto::ToolUpload {
        name,
        kind,
        size: data.len() as u64,
    };
    let data = data.clone();
    match ferretlink_client::upload_tool(&cfg.url(), &token, &meta, &data).await {
        Ok(Msg::Error { reason }) => Err(reason),
        Ok(_) => Ok(()),
        Err(e) => Err(format!("Upload failed: {e}")),
    }
}

#[tauri::command]
fn list_devices(outbox: tauri::State<'_, Outbox>) -> Result<(), String> {
    outbox.0.send(Msg::ListDevices).map_err(|e| e.to_string())
}

/// Percent-encode a value for a URL query string.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Open a FerretLink remote session window (RDP or VNC) for a device.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn open_remote_window(
    app: AppHandle,
    device_id: String,
    name: String,
    proto: String,
    identity: Option<String>,
    os: Option<String>,
    screen: Option<u8>,
    session: Option<u32>,
) -> Result<(), String> {
    if !valid_device_id(&device_id) {
        return Err("Invalid device".into());
    }
    let identity = identity.unwrap_or_default();
    if identity.len() > 64 || !identity.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid device key".into());
    }
    if !matches!(proto.as_str(), "rdp" | "vnc" | "native" | "backstage") {
        return Err("Unknown session type".into());
    }
    let label = format!("remote-{}", uuid_like());
    let url = format!(
        "remote.html?device={}&name={}&proto={}&identity={}&os={}&screen={}&session={}",
        enc(&device_id),
        enc(&name),
        proto,
        identity,
        enc(&os.unwrap_or_default()),
        screen.map(|s| s.to_string()).unwrap_or_default(),
        session.map(|s| s.to_string()).unwrap_or_default(),
    );
    tauri::WebviewWindowBuilder::new(&app, label, tauri::WebviewUrl::App(url.into()))
        .title(format!("{name} — FerretLink Console"))
        .inner_size(1280.0, 840.0)
        .min_inner_size(640.0, 480.0)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

#[derive(serde::Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum InputDto {
    Move {
        x: u16,
        y: u16,
    },
    Button {
        b: u8,
        down: bool,
    },
    Wheel {
        v: bool,
        u: i16,
    },
    Key {
        sc: u16,
        #[serde(default)]
        ks: u32,
        down: bool,
    },
    ReleaseAll,
}

/// Connect the calling remote window to RDP or VNC on the device. Frames stream back
/// over `on_event`: raw bytes are `[x, y, w, h]` (u16 LE) followed by RGBA.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn remote_connect(
    window: tauri::WebviewWindow,
    cfg: tauri::State<'_, Config>,
    sessions: tauri::State<'_, Sessions>,
    device_id: String,
    proto: String,
    username: String,
    password: String,
    domain: Option<String>,
    width: u16,
    height: u16,
    on_event: tauri::ipc::Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<(), String> {
    use tauri::ipc::InvokeResponseBody;
    if !valid_device_id(&device_id) {
        return Err("Invalid device".into());
    }
    let port = match proto.as_str() {
        "rdp" => 3389,
        "vnc" => 5900,
        "backstage" => 5901,
        _ => return Err("Unknown session type".into()),
    };
    let token = cfg.token()?;
    // VNC sessions are screen shares: the user approves them on their side and
    // the tenant's VNC password authenticates; the technician enters nothing.
    let (username, password) = if port == 5900 || port == 5901 {
        let pw = cfg.secrets.lock().unwrap().vnc_password(&device_id);
        (
            String::new(),
            pw.ok_or("This device isn't in a site yet, or the server is still connecting.")?,
        )
    } else {
        (username, password)
    };
    let (local, tunnel) =
        ferretlink_client::serve_local_tunnel(&cfg.url(), &token, &device_id, port)
            .await
            .map_err(|e| e.to_string())?;

    let (tx, rx) = std::sync::mpsc::channel();
    let label = window.label().to_string();
    sessions.0.lock().unwrap().insert(label.clone(), tx);

    let params = ferretlink_remote::Params {
        local_port: local,
        username,
        password,
        domain: domain.filter(|d| !d.trim().is_empty()),
        width: width.clamp(640, 3840) & !3,
        height: height.clamp(480, 2160),
    };
    let app = window.app_handle().clone();
    std::thread::spawn(move || {
        let ch = on_event.clone();
        let on = move |ev: ferretlink_remote::Event| match ev {
            ferretlink_remote::Event::Connected { width, height } => {
                let _ = ch.send(InvokeResponseBody::Json(
                    serde_json::json!({ "type": "connected", "width": width, "height": height })
                        .to_string(),
                ));
            }
            ferretlink_remote::Event::Frame { x, y, w, h, rgba } => {
                let mut buf = Vec::with_capacity(8 + rgba.len());
                for v in [x, y, w, h] {
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                buf.extend_from_slice(&rgba);
                let _ = ch.send(InvokeResponseBody::Raw(buf));
            }
        };
        let result = if proto == "vnc" || proto == "backstage" {
            ferretlink_remote::vnc::run(params, rx, on)
        } else {
            ferretlink_remote::rdp::run(params, rx, on)
        };
        tunnel.abort();
        if let Some(s) = app.try_state::<Sessions>() {
            s.0.lock().unwrap().remove(&label);
        }
        let reason = match result {
            Ok(()) => "Disconnected.".to_string(),
            Err(e) => e,
        };
        let _ = on_event.send(InvokeResponseBody::Json(
            serde_json::json!({ "type": "closed", "reason": reason }).to_string(),
        ));
    });
    Ok(())
}

#[tauri::command]
fn remote_input(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, Sessions>,
    native: tauri::State<'_, native::NativeSessions>,
    events: Vec<InputDto>,
) {
    use ferretlink_remote::Input;
    let map = sessions.0.lock().unwrap();
    let nmap = native.0.lock().unwrap();
    let ntx = nmap.get(window.label());
    let tx = map.get(window.label());
    if tx.is_none() && ntx.is_none() {
        return;
    }
    for e in events {
        let input = match e {
            InputDto::Move { x, y } => Input::MouseMove { x, y },
            InputDto::Button { b, down } => Input::MouseButton { button: b, down },
            InputDto::Wheel { v, u } => Input::Wheel {
                vertical: v,
                units: u,
            },
            InputDto::Key { sc, ks, down } => Input::Key {
                scancode: sc,
                keysym: ks,
                down,
            },
            InputDto::ReleaseAll => Input::ReleaseAll,
        };
        if let Some(n) = ntx {
            let _ = n.send(native::NativeIn::Input(input));
        } else if let Some(tx) = tx {
            let _ = tx.send(input);
        }
    }
}

#[tauri::command]
fn remote_disconnect(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, Sessions>,
    native: tauri::State<'_, native::NativeSessions>,
) {
    if let Some(tx) = sessions.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(ferretlink_remote::Input::Disconnect);
    }
    if let Some(tx) = native.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(native::NativeIn::Input(ferretlink_remote::Input::Disconnect));
    }
}

#[tauri::command]
fn current_status(st: tauri::State<'_, LastStatus>) -> Status {
    st.0.lock().unwrap().clone()
}

#[derive(serde::Serialize)]
struct AppInfo {
    web: bool,
    server: String,
    ca_file: String,
    username: String,
    /// A certificate that's probably the right one, for a first sign-in.
    suggested_ca: String,
    /// The server address is fixed by FERRETLINK_URL.
    fixed_server: bool,
    /// This computer is remembered for this user until then (sign-in asks
    /// only for the authenticator code).
    remembered_user: String,
    remembered_until: i64,
}

#[tauri::command]
fn app_info(cfg: tauri::State<'_, Config>) -> AppInfo {
    let s = cfg.settings.lock().unwrap().clone();
    let suggested_ca = std::env::var("HOME")
        .map(|h| std::path::Path::new(&h).join(".config/ferretlink/ca.crt"))
        .ok()
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let remembered = !s.remembered_user.is_empty()
        && s.remembered_until > now
        && saved_remember(&s.server).is_some();
    AppInfo {
        web: false,
        remembered_user: if remembered { s.remembered_user.clone() } else { String::new() },
        remembered_until: if remembered { s.remembered_until } else { 0 },
        server: s.server,
        ca_file: s.ca_file,
        username: s.username,
        suggested_ca,
        fixed_server: std::env::var("FERRETLINK_URL").is_ok(),
    }
}

/// Point the app at a server (and its certificate) before signing in or setting up.
fn use_server(cfg: &Config, server: &str, ca_file: &str) -> Result<String, String> {
    let url = ws_url(server)?;
    let ca = ca_file.trim();
    if !ca.is_empty() && !std::path::Path::new(ca).is_file() {
        return Err(format!("There's no certificate file at {ca}."));
    }
    ferretlink_client::set_ca_file(Some(ca.to_string()));
    *cfg.url.lock().unwrap() = url.clone();
    Ok(url)
}

/// The reason in a server error reply, or a general message.
fn reason_of(status: u16, body: &str) -> String {
    match serde_json::from_str::<Msg>(body) {
        Ok(Msg::Error { reason }) => reason,
        _ => format!("The server refused (HTTP {status})."),
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
async fn sign_in(
    app: AppHandle,
    cfg: tauri::State<'_, Config>,
    server: String,
    ca_file: String,
    username: String,
    password: String,
    code: String,
    remember: bool,
) -> Result<serde_json::Value, String> {
    let url = use_server(&cfg, &server, &ca_file)?;
    let server = server.trim().to_string();
    let username = username.trim().to_lowercase();
    let old = cfg.settings.lock().unwrap().clone();
    // No password: sign in as a remembered computer (the code is still needed).
    let remember_token = if password.is_empty() && old.remembered_user == username {
        saved_remember(&server).unwrap_or_default()
    } else {
        String::new()
    };
    let body = serde_json::to_string(&ferretlink_proto::LoginRequest {
        username: username.clone(),
        password,
        code,
        client: "app".into(),
        remember,
        remember_token,
    })
    .map_err(|e| e.to_string())?;
    let (status, reply) = ferretlink_client::post_json(&http_url(&url, "/tech/login"), &body, None)
        .await
        .map_err(|e| format!("Can't reach the server: {e}"))?;
    if status != 200 {
        let reason = reason_of(status, &reply);
        if reason.contains("isn't remembered") {
            forget_remember_local(&server);
            let mut s = cfg.settings.lock().unwrap();
            s.remembered_user.clear();
            s.remembered_until = 0;
            save_settings(&app, &s);
        }
        return Err(reason);
    }
    let login: ferretlink_proto::LoginReply = serde_json::from_str(&reply)
        .map_err(|_| "Unexpected reply from the server.".to_string())?;
    let mut settings = Settings {
        server: server.clone(),
        ca_file: ca_file.trim().to_string(),
        username: login.username.clone(),
        remembered_user: old.remembered_user,
        remembered_until: old.remembered_until,
    };
    if !login.remember_token.is_empty() {
        if let Some(e) = remember_keychain(&server) {
            let _ = e.set_password(&login.remember_token);
        }
        settings.remembered_user = login.username.clone();
        settings.remembered_until = login.remember_expires;
    }
    if let Some(e) = keychain(&settings.server) {
        let _ = e.set_password(&login.token);
    }
    save_settings(&app, &settings);
    *cfg.settings.lock().unwrap() = settings;
    let _ = cfg.token.send(Some(login.token));
    set_status(&app, false, "Connecting…");
    Ok(serde_json::json!({ "remember_expires": login.remember_expires }))
}

/// Stop remembering this computer (here and on the server).
#[tauri::command]
async fn forget_computer(app: AppHandle, cfg: tauri::State<'_, Config>) -> Result<(), String> {
    let server = cfg.settings.lock().unwrap().server.clone();
    if let Some(t) = saved_remember(&server) {
        let body = serde_json::json!({ "remember_token": t }).to_string();
        if let Ok(url) = ws_url(&server) {
            let _ = ferretlink_client::post_json(&http_url(&url, "/tech/forget"), &body, None).await;
        }
    }
    forget_remember_local(&server);
    let mut s = cfg.settings.lock().unwrap();
    s.remembered_user.clear();
    s.remembered_until = 0;
    save_settings(&app, &s);
    Ok(())
}

#[tauri::command]
async fn setup_account(
    cfg: tauri::State<'_, Config>,
    server: String,
    ca_file: String,
    username: String,
    setup_code: String,
    password: String,
    code: String,
) -> Result<ferretlink_proto::SetupReply, String> {
    let url = use_server(&cfg, &server, &ca_file)?;
    let body = serde_json::to_string(&ferretlink_proto::SetupRequest {
        username: username.trim().to_lowercase(),
        setup_code,
        password,
        code,
    })
    .map_err(|e| e.to_string())?;
    let (status, reply) = ferretlink_client::post_json(&http_url(&url, "/tech/setup"), &body, None)
        .await
        .map_err(|e| format!("Can't reach the server: {e}"))?;
    if status != 200 {
        return Err(reason_of(status, &reply));
    }
    serde_json::from_str(&reply).map_err(|_| "Unexpected reply from the server.".to_string())
}

#[tauri::command]
async fn change_password(
    cfg: tauri::State<'_, Config>,
    current: String,
    code: String,
    new: String,
) -> Result<(), String> {
    let token = cfg.token()?;
    let body = serde_json::json!({ "current": current, "code": code, "new": new }).to_string();
    let (status, reply) =
        ferretlink_client::post_json(&http_url(&cfg.url(), "/tech/password"), &body, Some(&token))
            .await
            .map_err(|e| format!("Can't reach the server: {e}"))?;
    if status == 200 {
        Ok(())
    } else {
        Err(reason_of(status, &reply))
    }
}

#[tauri::command]
async fn sign_out(app: AppHandle, cfg: tauri::State<'_, Config>) -> Result<(), String> {
    if let Ok(token) = cfg.token() {
        let _ =
            ferretlink_client::post_json(&http_url(&cfg.url(), "/tech/logout"), "{}", Some(&token))
                .await;
    }
    let server = cfg.settings.lock().unwrap().server.clone();
    forget_token(&server);
    let _ = cfg.token.send(None);
    set_status(&app, false, "Signed out");
    Ok(())
}

/// A remote session asked for by a ferretlink:// link.
#[derive(Clone, serde::Serialize)]
struct DeepLink {
    device_id: String,
    name: String,
    proto: String,
}

fn parse_link(url: &str) -> Option<DeepLink> {
    let rest = url.strip_prefix("ferretlink://connect")?;
    let query = rest.trim_start_matches('/').strip_prefix('?')?;
    let mut link = DeepLink {
        device_id: String::new(),
        name: String::new(),
        proto: String::new(),
    };
    for kv in query.split('&') {
        let (k, v) = kv.split_once('=')?;
        let v = percent_decode(&v.replace('+', " "))?;
        match k {
            "device" => link.device_id = v,
            "name" => link.name = v.chars().filter(|c| !c.is_control()).take(80).collect(),
            "proto" => link.proto = v,
            _ => {}
        }
    }
    (valid_device_id(&link.device_id)
        && matches!(link.proto.as_str(), "rdp" | "vnc" | "native" | "backstage" | "files"))
    .then_some(link)
}

/// Show the main window and ask the technician to confirm the session.
fn on_links(app: &AppHandle, urls: Vec<String>) {
    for u in urls {
        let Some(link) = parse_link(&u) else { continue };
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.show();
            let _ = w.unminimize();
            let _ = w.set_focus();
        }
        let _ = app.emit("deep_link", link);
    }
}

async fn run(app: AppHandle, mut outbox: mpsc::UnboundedReceiver<Msg>) {
    let mut token_rx = app.state::<Config>().token.subscribe();
    let mut delay = 1u64;
    loop {
        // Wait until someone is signed in.
        let token = loop {
            if let Some(t) = token_rx.borrow_and_update().clone() {
                break t;
            }
            set_status(&app, false, "Sign in to continue");
            if token_rx.changed().await.is_err() {
                return;
            }
        };
        let url = app.state::<Config>().url();
        match ferretlink_client::connect(&url, &token).await {
            Ok(ws) => {
                delay = 1;
                set_status(&app, true, "Connected");
                let (mut tx, mut rx) = ws.split();
                loop {
                    tokio::select! {
                        _ = token_rx.changed() => break,
                        m = rx.next() => match m {
                            Some(Ok(Message::Text(t))) => {
                                match serde_json::from_str::<Msg>(&t) {
                                    Ok(Msg::Org { mut tenants }) => {
                                        {
                                            let cfg = app.state::<Config>();
                                            let mut sec = cfg.secrets.lock().unwrap();
                                            sec.vnc.clear();
                                            sec.site_tenant.clear();
                                            sec.site_company.clear();
                                            for t in &mut tenants {
                                                // The UI gets the tree, never the passwords.
                                                sec.vnc.insert(t.id, std::mem::take(&mut t.vnc_password));
                                                for c in &t.companies {
                                                    for site in &c.sites {
                                                        sec.site_tenant.insert(site.id, t.id);
                                                        sec.site_company.insert(site.id, c.id);
                                                    }
                                                }
                                            }
                                        }
                                        let _ = app.emit("msg", Msg::Org { tenants });
                                    }
                                    Ok(msg) => {
                                        {
                                            let cfg = app.state::<Config>();
                                            let mut sec = cfg.secrets.lock().unwrap();
                                            match &msg {
                                                Msg::Devices { devices } => {
                                                    sec.device_site = devices.iter().map(|d| (d.device_id.clone(), d.site_id)).collect();
                                                }
                                                Msg::Presence { device } => {
                                                    sec.device_site.insert(device.device_id.clone(), device.site_id);
                                                }
                                                Msg::Tools { tools } => {
                                                    *app.state::<ToolCache>().0.lock().unwrap() = tools.clone();
                                                }
                                                _ => {}
                                            }
                                        }
                                        let _ = app.emit("msg", msg);
                                    }
                                    Err(_) => {}
                                }
                            }
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            _ => {}
                        },
                        Some(out) = outbox.recv() => {
                            let Ok(j) = serde_json::to_string(&out) else { continue };
                            if tx.send(Message::Text(j)).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                if token_rx.borrow().is_none() {
                    continue;
                }
                set_status(&app, false, "Disconnected, reconnecting…");
            }
            Err(e) if ferretlink_client::is_unauthorised(&e) => {
                // Signed out elsewhere, expired, or the account was disabled.
                let cfg = app.state::<Config>();
                let server = cfg.settings.lock().unwrap().server.clone();
                forget_token(&server);
                let _ = cfg.token.send(None);
                set_status(&app, false, "Your session has ended. Sign in again.");
                continue;
            }
            Err(e) => {
                let detail = format!("Can't reach server: {e}");
                set_status(&app, false, &detail);
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            _ = token_rx.changed() => {}
        }
        delay = (delay * 2).min(30);
    }
}

fn main() {
    let (otx, orx) = mpsc::unbounded_channel();
    let (token_tx, _) = watch::channel(None);
    tauri::Builder::default()
        .plugin(tauri_plugin_deep_link::init())
        .manage(Outbox(otx))
        .manage(Sessions(Mutex::new(HashMap::new())))
        .manage(files::Browse(tokio::sync::Mutex::new(None)))
        .manage(native::NativeSessions(Mutex::new(HashMap::new())))
        .manage(ToolCache(Mutex::new(Vec::new())))
        .on_window_event(|w, e| {
            // Closing a remote window ends its session.
            if let tauri::WindowEvent::Destroyed = e {
                if let Some(s) = w.app_handle().try_state::<Sessions>() {
                    if let Some(tx) = s.0.lock().unwrap().get(w.label()) {
                        let _ = tx.send(ferretlink_remote::Input::Disconnect);
                    }
                }
                if let Some(s) = w.app_handle().try_state::<native::NativeSessions>() {
                    if let Some(tx) = s.0.lock().unwrap().remove(w.label()) {
                        let _ = tx.send(native::NativeIn::Input(ferretlink_remote::Input::Disconnect));
                    }
                }
            }
        })
        .manage(Config {
            url: Mutex::new(String::new()),
            token: token_tx,
            settings: Mutex::new(Settings::default()),
            secrets: Mutex::new(TenantSecrets::default()),
        })
        .manage(LastStatus(Mutex::new(Status {
            connected: false,
            detail: "Connecting…".into(),
            signed_out: true,
        })))
        .invoke_handler(tauri::generate_handler![
            send_chat,
            get_history,
            list_devices,
            open_remote_window,
            admin,
            upload_tool,
            remote_connect,
            remote_input,
            remote_disconnect,
            current_status,
            app_info,
            sign_in,
            change_password,
            forget_computer,
            setup_account,
            sign_out,
            files::files_request,
            files::files_close,
            files::files_download,
            files::files_upload,
            files::files_reveal,
            native::native_connect,
            native::native_select_screen,
            native::native_term_input,
            native::native_term_size,
            cached_tools,
            native::native_keyframe,
            native::native_quality,
            native::native_clipboard_send,
            native::native_clipboard_get,
            native::native_forget_key,
            native::native_trusted
        ])
        .setup(move |app| {
            use tauri_plugin_deep_link::DeepLinkExt;
            let handle = app.handle().clone();
            // Pick up where we left off: saved server, certificate and session.
            let settings = load_settings(&handle);
            {
                let cfg = handle.state::<Config>();
                if let Ok(url) = ws_url(&settings.server) {
                    *cfg.url.lock().unwrap() = url;
                }
                ferretlink_client::set_ca_file(Some(settings.ca_file.clone()));
                if !settings.server.is_empty() || std::env::var("FERRETLINK_URL").is_ok() {
                    if let Some(t) = saved_token(&settings.server) {
                        let _ = cfg.token.send(Some(t));
                    }
                }
                *cfg.settings.lock().unwrap() = settings;
            }
            let h = handle.clone();
            app.deep_link().on_open_url(move |event| {
                on_links(&h, event.urls().iter().map(|u| u.to_string()).collect());
            });
            if let Ok(Some(urls)) = app.deep_link().get_current() {
                let h = handle.clone();
                let urls: Vec<String> = urls.iter().map(|u| u.to_string()).collect();
                // Give the page a moment to start listening.
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                    on_links(&h, urls);
                });
            }
            tauri::async_runtime::spawn(run(handle, orx));
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running FerretLink");
}
