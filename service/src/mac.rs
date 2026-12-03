//! FerretLink service on macOS.
//!
//! - `ferretlink-service install [--url wss://host/agent/ws] [--ca FILE] [--enrol KEY]
//!   [--allow-insecure]` (as root) sets up the launchd jobs and starts them.
//!   Without `--url` it keeps the config.json already there (the installer
//!   package puts one in place first).
//! - `ferretlink-service uninstall [--purge]` stops and removes them.
//! - `ferretlink-service run`: the daemon (root, from launchd at boot). It
//!   runs the endpoint core: server connection, enrolment, chat, commands,
//!   tools and file transfer.
//! - `ferretlink-service agent`: the screen agent, started by launchd in every
//!   GUI session including the login window. It captures the screen and
//!   injects input for the daemon. It lives in its own app bundle,
//!   "FerretLink Agent", so macOS asks for Screen Recording and Accessibility
//!   for that name.
//!
//! The daemon listens on two local sockets: `ui.sock` for FerretLink Client
//! (only the user at the console) and `agent.sock` for screen agents (only
//! the installed agent binary, as the console user or, at the login window,
//! as root). Screen sessions run over a fresh agent connection each.
//!
//! "Shell" sessions (`ShareKind::Backstage` here) are a root terminal the
//! user doesn't see: the macOS stand-in for Windows backstage.

use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ferretlink_core::{BackstageBar, BoxFut, ScreenProvider, ShareKind, UserRun};
use ferretlink_proto::ui::{UiCommand, UiEvent};
use ferretlink_proto::{ToolKind, MAX_RUN_OUTPUT, RUN_TIMEOUT_SECS};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[path = "../../endpoint/src/mac_perms.rs"]
#[allow(dead_code)]
mod perms;
use crate::shell;
use crate::unix::user_name;

const APP_DIR: &str = "/Library/Application Support/FerretLink";
const AGENT_APP: &str = "/Library/Application Support/FerretLink/FerretLink Agent.app";
const AGENT_EXE: &str =
    "/Library/Application Support/FerretLink/FerretLink Agent.app/Contents/MacOS/ferretlink-service";
const SOCK_DIR: &str = "/var/run/ferretlink";
const UI_SOCK: &str = "/var/run/ferretlink/ui.sock";
const AGENT_SOCK: &str = "/var/run/ferretlink/agent.sock";
const LOG_DIR: &str = "/Library/Logs/FerretLink";
const DAEMON_LABEL: &str = "app.ferretlink.service";
const AGENT_LABEL: &str = "app.ferretlink.agent";
const CLIENT_LABEL: &str = "app.ferretlink.client";
const CLIENT_EXE: &str = "/Applications/FerretLink Client.app/Contents/MacOS/ferretlink-endpoint";

fn data_dir() -> PathBuf {
    Path::new(APP_DIR).join("Service")
}
fn plist(label: &str, daemon: bool) -> PathBuf {
    let dir = if daemon { "/Library/LaunchDaemons" } else { "/Library/LaunchAgents" };
    Path::new(dir).join(format!("{label}.plist"))
}

#[derive(Serialize, Deserialize, Default)]
struct Config {
    url: String,
    #[serde(default)]
    ca_file: Option<String>,
    #[serde(default)]
    allow_insecure: bool,
    /// Enrolment key, removed once the device has enrolled.
    #[serde(default)]
    enrol: Option<String>,
}

fn load_config() -> Result<Config, String> {
    let text = std::fs::read_to_string(data_dir().join("config.json"))
        .map_err(|e| format!("can't read config.json: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("bad config.json: {e}"))
}

fn save_config(c: &Config) -> Result<(), String> {
    let text = serde_json::to_string_pretty(c).map_err(|e| e.to_string())?;
    let path = data_dir().join("config.json");
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    Ok(())
}

fn log(msg: &str) {
    eprintln!("{} {msg}", now());
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let result = match args.get(1).map(String::as_str) {
        Some("install") => install(
            arg("--url"),
            arg("--ca"),
            arg("--enrol"),
            args.iter().any(|a| a == "--allow-insecure"),
        ),
        Some("uninstall") => uninstall(args.iter().any(|a| a == "--purge")),
        Some("run") => runtime().block_on(run_daemon()),
        Some("agent") => runtime().block_on(run_agent()),
        Some("native-selftest") => {
            let out = args.get(2).cloned().unwrap_or_else(|| "native-test.h264".into());
            ferretlink_screen::native_selftest(Path::new(&out), 6).map(|r| println!("{r}"))
        }
        _ => Err("usage: ferretlink-service install [--url wss://HOST/agent/ws] [--ca FILE] [--enrol KEY] | uninstall [--purge]".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

// ---------------------------------------------------------------------------
// Users and sessions

/// Who is at the screen: the owner of /dev/console (root at the login window).
fn console_uid() -> u32 {
    std::fs::metadata("/dev/console").map(|m| m.uid()).unwrap_or(0)
}

/// The program at the other end of a local socket.
fn peer_exe(pid: i32) -> Option<PathBuf> {
    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    (n > 0).then(|| PathBuf::from(String::from_utf8_lossy(&buf[..n as usize]).into_owned()))
}

fn random_hex(n: usize) -> Result<String, String> {
    let mut b = vec![0u8; n];
    getrandom::getrandom(&mut b).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

// ---------------------------------------------------------------------------
// Install / uninstall

fn launchctl(args: &[&str]) -> bool {
    std::process::Command::new("/bin/launchctl")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn write_plist(path: &Path, body: &str) -> Result<(), String> {
    std::fs::write(path, body).map_err(|e| format!("can't write {}: {e}", path.display()))?;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644));
    let _ = std::os::unix::fs::chown(path, Some(0), Some(0));
    Ok(())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn install(
    url: Option<String>,
    ca: Option<String>,
    enrol: Option<String>,
    allow_insecure: bool,
) -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("Run this as root (sudo).".into());
    }
    if !Path::new(AGENT_EXE).exists() {
        return Err(format!("{AGENT_APP} is missing: install the package, or build it with scripts/install-mac-service.sh"));
    }
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Only root can read the data folder (credentials live here).
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(LOG_DIR).map_err(|e| e.to_string())?;

    let mut cfg = load_config().unwrap_or_default();
    if let Some(u) = url {
        cfg.url = u;
    }
    if let Some(ca) = ca {
        // Keep our own copy, so the installer's temporary file can go.
        let dest = dir.join("server-ca.pem");
        std::fs::copy(&ca, &dest).map_err(|e| format!("can't copy {ca}: {e}"))?;
        cfg.ca_file = Some(dest.display().to_string());
    }
    if enrol.is_some() {
        cfg.enrol = enrol;
    }
    cfg.allow_insecure |= allow_insecure;
    if cfg.url.is_empty() {
        return Err("No server: give --url wss://HOST/agent/ws.".into());
    }
    save_config(&cfg)?;

    // This Mac may already be enrolled by FerretLink Client running on its
    // own: keep its identity, so it stays the same device for the server and
    // the technicians' apps.
    let creds = dir.join("credentials.json");
    if !creds.exists() {
        if let Some((_, home, _)) = user_name(console_uid()).filter(|_| console_uid() != 0) {
            let old = home.join(".ferretlink");
            for f in ["credentials.json", "identity.key"] {
                let (from, to) = (old.join(f), dir.join(f));
                if from.exists() && std::fs::copy(&from, &to).is_ok() {
                    let _ = std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600));
                    println!("kept this Mac's existing {f}");
                }
            }
        }
    }

    let exe = xml(AGENT_EXE);
    write_plist(
        &plist(DAEMON_LABEL, true),
        &format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{DAEMON_LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key><string>{LOG_DIR}/service.log</string>
</dict></plist>
"#
        ),
    )?;
    write_plist(
        &plist(AGENT_LABEL, false),
        &format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{AGENT_LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>agent</string></array>
  <key>LimitLoadToSessionType</key><array><string>Aqua</string><string>LoginWindow</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#
        ),
    )?;
    if Path::new(CLIENT_EXE).exists() {
        write_plist(
            &plist(CLIENT_LABEL, false),
            &format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{CLIENT_LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string></array>
  <key>LimitLoadToSessionType</key><array><string>Aqua</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
</dict></plist>
"#,
                xml(CLIENT_EXE)
            ),
        )?;
    }

    // (Re)start everything: the daemon, and the agent and Client in the
    // session of whoever is signed in now (later sessions start them at login).
    let daemon = plist(DAEMON_LABEL, true).display().to_string();
    launchctl(&["bootout", &format!("system/{DAEMON_LABEL}")]);
    if !launchctl(&["bootstrap", "system", &daemon]) {
        return Err("launchctl couldn't start the service".into());
    }
    let uid = console_uid();
    if uid != 0 {
        // A Client that ran on its own switches over to the service.
        let _ = std::process::Command::new("/usr/bin/pkill").args(["-x", "ferretlink-endpoint"]).status();
        for label in [AGENT_LABEL, CLIENT_LABEL] {
            let p = plist(label, false);
            if p.exists() {
                launchctl(&["bootout", &format!("gui/{uid}/{label}")]);
                launchctl(&["bootstrap", &format!("gui/{uid}"), &p.display().to_string()]);
            }
        }
    } else {
        launchctl(&["bootout", &format!("loginwindow/{AGENT_LABEL}")]);
        launchctl(&["bootstrap", "loginwindow", &plist(AGENT_LABEL, false).display().to_string()]);
    }
    println!("FerretLink service installed and started.");
    println!("Allow \"FerretLink Agent\" in System Settings > Privacy & Security > Screen Recording and Accessibility.");
    Ok(())
}

fn uninstall(purge: bool) -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("Run this as root (sudo).".into());
    }
    let uid = console_uid();
    for label in [CLIENT_LABEL, AGENT_LABEL] {
        launchctl(&["bootout", &format!("gui/{uid}/{label}")]);
        launchctl(&["bootout", &format!("loginwindow/{label}")]);
        let _ = std::fs::remove_file(plist(label, false));
    }
    launchctl(&["bootout", &format!("system/{DAEMON_LABEL}")]);
    let _ = std::fs::remove_file(plist(DAEMON_LABEL, true));
    let _ = std::fs::remove_dir_all(SOCK_DIR);
    if purge {
        let _ = std::fs::remove_dir_all(data_dir());
        let _ = std::fs::remove_dir_all(AGENT_APP);
    }
    println!("FerretLink service removed.");
    Ok(())
}

// ---------------------------------------------------------------------------
// Daemon

/// Agent -> daemon: the first line on a connection, then status lines.
#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
enum FromAgent {
    /// A session's long-lived connection.
    Control,
    /// A new connection for one screen session.
    Data { token: String },
    Status {
        screen: bool,
        accessibility: bool,
        locked: bool,
    },
}

/// Daemon -> agent, on the control connection.
#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "t", rename_all = "snake_case")]
enum ToAgent {
    /// Open a data connection with `token` and serve a session on it.
    Serve {
        token: String,
        native: bool,
        password: String,
    },
    /// Ask for a permission, or "restart".
    Ask { kind: String },
}

#[derive(Clone, Copy, Default, PartialEq)]
struct AgentStatus {
    screen: bool,
    accessibility: bool,
    locked: bool,
}

struct AgentConn {
    uid: u32,
    seq: u64,
    tx: mpsc::UnboundedSender<ToAgent>,
    status: AgentStatus,
}

#[derive(Default)]
struct Agents {
    next: u64,
    control: HashMap<u64, AgentConn>,
    /// Screen sessions waiting for their data connection.
    waiting: HashMap<String, oneshot::Sender<UnixStream>>,
}

fn agents() -> &'static Mutex<Agents> {
    static A: OnceLock<Mutex<Agents>> = OnceLock::new();
    A.get_or_init(Default::default)
}

/// Events to the UI (set once the daemon starts).
fn ui_events() -> &'static OnceLock<broadcast::Sender<UiEvent>> {
    static E: OnceLock<broadcast::Sender<UiEvent>> = OnceLock::new();
    &E
}

/// The newest agent in the console session.
fn console_agent() -> Option<(u64, mpsc::UnboundedSender<ToAgent>, AgentStatus)> {
    let uid = console_uid();
    let a = agents().lock().unwrap();
    a.control
        .iter()
        .filter(|(_, c)| c.uid == uid)
        .max_by_key(|(_, c)| c.seq)
        .map(|(id, c)| (*id, c.tx.clone(), c.status))
}

fn permissions_event() -> UiEvent {
    match console_agent() {
        Some((_, _, s)) => UiEvent::Permissions {
            applies: true,
            screen: s.screen,
            accessibility: s.accessibility,
        },
        None => UiEvent::Permissions {
            applies: false,
            screen: true,
            accessibility: true,
        },
    }
}

fn prepare_sockets() -> Result<(UnixListener, UnixListener), String> {
    std::fs::create_dir_all(SOCK_DIR).map_err(|e| e.to_string())?;
    std::fs::set_permissions(SOCK_DIR, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    let bind = |p: &str| -> Result<UnixListener, String> {
        let _ = std::fs::remove_file(p);
        let l = UnixListener::bind(p).map_err(|e| format!("{p}: {e}"))?;
        // Anyone may connect; who they are is checked on every connection.
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o666)).map_err(|e| e.to_string())?;
        Ok(l)
    };
    Ok((bind(UI_SOCK)?, bind(AGENT_SOCK)?))
}

async fn run_daemon() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("The service runs as root (from launchd).".into());
    }
    let mut cfg = load_config()?;
    // SAFETY: set before any other threads read the environment.
    unsafe {
        std::env::set_var("FERRETLINK_CREDENTIALS_FILE", data_dir().join("credentials.json"));
        if cfg.allow_insecure {
            std::env::set_var("FERRETLINK_ALLOW_INSECURE", "1");
        }
    }
    ferretlink_client::set_ca_file(cfg.ca_file.clone());
    if ferretlink_client::load_credentials().is_some() && cfg.enrol.is_some() {
        cfg.enrol = None;
        let _ = save_config(&cfg);
    }
    // Signed auto-update (only with a licensed server): the new program has
    // been checked against the signed update list. Replace this one and exit;
    // launchd (KeepAlive) starts the new one.
    ferretlink_core::set_updater(ferretlink_core::Updater {
        kind: "service",
        apply: Box::new(|bytes| {
            use std::os::unix::fs::OpenOptionsExt;
            let new = format!("{AGENT_EXE}.new");
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o755)
                .open(&new)
                .map_err(|e| format!("can't write {new}: {e}"))?;
            std::io::Write::write_all(&mut f, &bytes).map_err(|e| e.to_string())?;
            drop(f);
            std::fs::rename(&new, AGENT_EXE).map_err(|e| format!("can't replace {AGENT_EXE}: {e}"))?;
            log("updated; restarting");
            std::process::exit(0);
        }),
    });
    let (ui, agent) = prepare_sockets()?;
    let (events, _) = broadcast::channel::<UiEvent>(256);
    let _ = ui_events().set(events.clone());
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<UiCommand>();
    tokio::spawn(ui_server(ui, events.clone(), cmd_tx));
    tokio::spawn(agent_server(agent));
    tokio::spawn(forget_key_after_enrol(events.subscribe()));
    log("FerretLink service started");
    ferretlink_core::run(
        ferretlink_core::Config {
            url: cfg.url.clone(),
            launch_key: cfg.enrol.clone(),
            screen: Arc::new(MacScreen),
        },
        events,
        cmd_rx,
    )
    .await;
    Ok(())
}

async fn forget_key_after_enrol(mut events: broadcast::Receiver<UiEvent>) {
    while let Ok(e) = events.recv().await {
        if let UiEvent::Status { enrolled: true, .. } = e {
            if let Ok(mut cfg) = load_config() {
                if cfg.enrol.take().is_some() {
                    let _ = save_config(&cfg);
                }
            }
            return;
        }
    }
}

async fn ui_server(l: UnixListener, events: broadcast::Sender<UiEvent>, commands: mpsc::UnboundedSender<UiCommand>) {
    loop {
        let Ok((s, _)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        // Only the person at the computer may chat and answer requests.
        let ok = s.peer_cred().is_ok_and(|c| c.uid() == console_uid() && c.uid() != 0);
        if !ok {
            continue;
        }
        tokio::spawn(ui_client(s, events.subscribe(), commands.clone()));
    }
}

async fn ui_client(s: UnixStream, mut events: broadcast::Receiver<UiEvent>, commands: mpsc::UnboundedSender<UiCommand>) {
    let (rd, mut wr) = s.into_split();
    let mut lines = BufReader::new(rd.take(16 * 1024 * 1024)).lines();
    let send = |e: &UiEvent| serde_json::to_string(e).map(|j| j + "\n").unwrap_or_default();
    if wr.write_all(send(&permissions_event()).as_bytes()).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(l)) if l.len() <= 64 * 1024 => match serde_json::from_str::<UiCommand>(&l) {
                    Ok(UiCommand::AskPermission { kind }) => {
                        if let Some((_, tx, _)) = console_agent() {
                            let _ = tx.send(ToAgent::Ask { kind });
                        }
                    }
                    Ok(c) => {
                        let _ = commands.send(c);
                    }
                    Err(_) => {}
                },
                _ => return,
            },
            e = events.recv() => match e {
                Ok(e) => {
                    if wr.write_all(send(&e).as_bytes()).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            },
        }
    }
}

async fn agent_server(l: UnixListener) {
    let ours = std::fs::canonicalize(AGENT_EXE).ok();
    loop {
        let Ok((s, _)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        // Only our own agent binary, in the console session (as the user,
        // or as root at the login window).
        let Ok(cred) = s.peer_cred() else { continue };
        let exe = cred.pid().and_then(peer_exe).and_then(|p| std::fs::canonicalize(p).ok());
        if exe.is_none() || exe != ours {
            log(&format!("refused an agent connection from {exe:?}"));
            continue;
        }
        let uid = cred.uid();
        tokio::spawn(agent_conn(s, uid));
    }
}

/// The first line, a byte at a time: whatever follows belongs to the session.
async fn first_line(s: &mut UnixStream) -> Option<String> {
    let mut v = Vec::new();
    loop {
        let b = s.read_u8().await.ok()?;
        if b == b'\n' {
            return String::from_utf8(v).ok();
        }
        if v.len() >= 4096 {
            return None;
        }
        v.push(b);
    }
}

async fn agent_conn(mut s: UnixStream, uid: u32) {
    let Ok(Some(first)) = tokio::time::timeout(Duration::from_secs(10), first_line(&mut s)).await else {
        return;
    };
    match serde_json::from_str::<FromAgent>(first.trim()) {
        Ok(FromAgent::Data { token }) => {
            let waiter = agents().lock().unwrap().waiting.remove(&token);
            if let Some(w) = waiter {
                let _ = w.send(s);
            }
        }
        Ok(FromAgent::Control) => {
            let (tx, mut rx) = mpsc::unbounded_channel::<ToAgent>();
            let id = {
                let mut a = agents().lock().unwrap();
                a.next += 1;
                let seq = a.next;
                a.control.insert(seq, AgentConn { uid, seq, tx, status: AgentStatus::default() });
                seq
            };
            let (rd, mut wr) = s.into_split();
            let mut lines = BufReader::new(rd.take(1 << 20)).lines();
            loop {
                tokio::select! {
                    line = lines.next_line() => match line {
                        Ok(Some(l)) => {
                            if let Ok(FromAgent::Status { screen, accessibility, locked }) = serde_json::from_str(&l) {
                                let st = AgentStatus { screen, accessibility, locked };
                                let changed = {
                                    let mut a = agents().lock().unwrap();
                                    a.control.get_mut(&id).map(|c| std::mem::replace(&mut c.status, st) != st).unwrap_or(false)
                                };
                                if changed {
                                    if let Some(ev) = ui_events().get() {
                                        let _ = ev.send(permissions_event());
                                    }
                                }
                            }
                        }
                        _ => break,
                    },
                    Some(m) = rx.recv() => {
                        let Ok(j) = serde_json::to_string(&m) else { continue };
                        if wr.write_all((j + "\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                }
            }
            agents().lock().unwrap().control.remove(&id);
            if let Some(ev) = ui_events().get() {
                let _ = ev.send(permissions_event());
            }
        }
        _ => {}
    }
}

/// Wait for an agent in the console session (sessions change at sign-in).
async fn wait_for_agent(secs: u64) -> Option<mpsc::UnboundedSender<ToAgent>> {
    for _ in 0..secs * 4 {
        if let Some((_, tx, _)) = console_agent() {
            return Some(tx);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    None
}

enum Side {
    Viewer,
    Agent,
}

/// Times a followed screen session may move to a new agent (sign-in, sign-out).
const MAX_AGENT_SWITCHES: u32 = 6;

struct MacScreen;

impl ScreenProvider for MacScreen {
    fn serve(
        &self,
        kind: ShareKind,
        io: tokio::io::DuplexStream,
        password: String,
        _bar: Option<BackstageBar>,
        opts: ferretlink_core::ShareOpts,
        mut stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>> {
        Box::pin(async move {
            if kind == ShareKind::Backstage {
                return shell::serve(io, stop).await;
            }
            // A FerretLink session carries on across the login window and
            // signing in: each session has its own agent.
            let follow = opts.native;
            let (mut viewer_rd, mut viewer_wr) = tokio::io::split(io);
            let mut switches = 0u32;
            loop {
                let Some(agent) = wait_for_agent(if switches == 0 { 5 } else { 20 }).await else {
                    return Err(if switches == 0 {
                        "the screen isn't available: FerretLink Agent isn't running in this Mac's session".into()
                    } else {
                        "the screen didn't come back after signing in or out".into()
                    });
                };
                let token = random_hex(16)?;
                let (tx, rx) = oneshot::channel();
                agents().lock().unwrap().waiting.insert(token.clone(), tx);
                let _ = agent.send(ToAgent::Serve {
                    token: token.clone(),
                    native: opts.native,
                    password: password.clone(),
                });
                let conn = tokio::time::timeout(Duration::from_secs(15), rx).await;
                agents().lock().unwrap().waiting.remove(&token);
                let Ok(Ok(conn)) = conn else {
                    if follow && switches > 0 && switches < MAX_AGENT_SWITCHES {
                        switches += 1;
                        continue;
                    }
                    return Err("FerretLink Agent didn't answer".into());
                };
                let (mut agent_rd, mut agent_wr) = conn.into_split();
                let up = async {
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        match viewer_rd.read(&mut buf).await {
                            Ok(0) | Err(_) => return Side::Viewer,
                            Ok(n) => {
                                if agent_wr.write_all(&buf[..n]).await.is_err() {
                                    return Side::Agent;
                                }
                            }
                        }
                    }
                };
                let down = async {
                    let mut buf = [0u8; 64 * 1024];
                    loop {
                        match agent_rd.read(&mut buf).await {
                            Ok(0) | Err(_) => return Side::Agent,
                            Ok(n) => {
                                if viewer_wr.write_all(&buf[..n]).await.is_err() {
                                    return Side::Viewer;
                                }
                            }
                        }
                    }
                };
                let ended = tokio::select! {
                    s = up => Some(s),
                    s = down => Some(s),
                    _ = stop.changed() => None,
                };
                match ended {
                    Some(Side::Agent) if follow && !*stop.borrow() && switches < MAX_AGENT_SWITCHES => {
                        switches += 1;
                        log("the screen agent went away during a session (sign-in or sign-out); waiting for the next one");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    _ => return Ok(()),
                }
            }
        })
    }
    fn supports(&self, _kind: ShareKind) -> bool {
        true
    }
    fn supports_native(&self) -> bool {
        true
    }
    fn nobody_present(&self) -> bool {
        console_uid() == 0 || console_agent().is_none_or(|(_, _, s)| s.locked)
    }
    fn run_as_user(
        &self,
        dir: PathBuf,
        kind: ToolKind,
        file: PathBuf,
    ) -> Option<BoxFut<Result<UserRun, String>>> {
        Some(Box::pin(run_as_user(dir, kind, file)))
    }
}

/// Run a toolbox file as the signed-in user, in their GUI session.
async fn run_as_user(dir: PathBuf, kind: ToolKind, file: PathBuf) -> Result<UserRun, String> {
    let uid = console_uid();
    if uid == 0 {
        return Err("Nobody is signed in.".into());
    }
    let (_name, home, gid) = user_name(uid).ok_or("Couldn't look up the signed-in user.")?;
    for p in [&dir, &file] {
        std::os::unix::fs::chown(p, Some(uid), Some(gid)).map_err(|e| e.to_string())?;
    }
    let mut cmd = tokio::process::Command::new("/bin/launchctl");
    cmd.arg("asuser").arg(uid.to_string()).arg("/usr/bin/sudo").arg("-u").arg(format!("#{uid}")).arg("-H").arg("--");
    match kind {
        ToolKind::Shell => {
            cmd.arg("/bin/sh").arg(&file);
        }
        ToolKind::Program => {
            cmd.arg(&file);
        }
        _ => return Err("That's a Windows script.".into()),
    }
    cmd.current_dir(&dir)
        .env("HOME", &home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|e| format!("Couldn't start it: {e}"))?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    async fn capped<R: tokio::io::AsyncRead + Unpin>(r: Option<R>) -> (Vec<u8>, bool) {
        let Some(mut r) = r else { return (vec![], false) };
        let mut v = Vec::new();
        let mut buf = [0u8; 8192];
        let mut cut = false;
        while let Ok(n) = r.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let room = MAX_RUN_OUTPUT.saturating_sub(v.len());
            v.extend_from_slice(&buf[..n.min(room)]);
            cut |= n > room;
        }
        (v, cut)
    }
    let collect = async {
        let ((mut o, oc), (e, ec)) = tokio::join!(capped(out), capped(err));
        let status = child.wait().await;
        o.extend_from_slice(&e);
        o.truncate(MAX_RUN_OUTPUT);
        (o, oc || ec, status)
    };
    let (output, truncated, status) = tokio::time::timeout(Duration::from_secs(RUN_TIMEOUT_SECS), collect)
        .await
        .map_err(|_| format!("Stopped after {} minutes without finishing.", RUN_TIMEOUT_SECS / 60))?;
    Ok(UserRun {
        exit_code: status.ok().and_then(|s| s.code()),
        output,
        truncated,
    })
}

// ---------------------------------------------------------------------------
// Screen agent (in a GUI session)

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGSessionCopyCurrentDictionary() -> *const std::ffi::c_void;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(d: *const std::ffi::c_void, key: *const std::ffi::c_void) -> *const std::ffi::c_void;
    fn CFStringCreateWithCString(a: *const std::ffi::c_void, s: *const libc::c_char, enc: u32) -> *const std::ffi::c_void;
    fn CFBooleanGetValue(b: *const std::ffi::c_void) -> bool;
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// The screen is locked (or this is the login window).
fn screen_locked() -> bool {
    unsafe {
        let d = CGSessionCopyCurrentDictionary();
        if d.is_null() {
            return true;
        }
        let key = CFStringCreateWithCString(std::ptr::null(), c"CGSSessionScreenIsLocked".as_ptr(), 0x0800_0100);
        let v = CFDictionaryGetValue(d, key);
        let locked = !v.is_null() && CFBooleanGetValue(v);
        CFRelease(key);
        CFRelease(d);
        locked
    }
}

fn agent_status() -> FromAgent {
    let p = perms::check();
    FromAgent::Status {
        screen: p.screen,
        accessibility: p.accessibility,
        locked: unsafe { libc::getuid() } == 0 || screen_locked(),
    }
}

/// Missing permissions are reported to the service; FerretLink Client then
/// opens and asks the user (never a System Settings window at every login).
async fn run_agent() -> Result<(), String> {
    loop {
        if let Err(e) = agent_session().await {
            eprintln!("agent: {e}");
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn agent_session() -> Result<(), String> {
    let s = UnixStream::connect(AGENT_SOCK).await.map_err(|e| e.to_string())?;
    let (rd, mut wr) = s.into_split();
    let line = |m: &FromAgent| serde_json::to_string(m).map(|j| j + "\n").unwrap_or_default();
    wr.write_all(line(&FromAgent::Control).as_bytes()).await.map_err(|e| e.to_string())?;
    let mut lines = BufReader::new(rd).lines();
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                let st = tokio::task::spawn_blocking(agent_status).await.map_err(|e| e.to_string())?;
                wr.write_all(line(&st).as_bytes()).await.map_err(|e| e.to_string())?;
            }
            l = lines.next_line() => match l {
                Ok(Some(l)) => match serde_json::from_str::<ToAgent>(&l) {
                    Ok(ToAgent::Serve { token, native, password }) => {
                        tokio::spawn(async move {
                            if let Err(e) = agent_serve(token, native, password).await {
                                eprintln!("agent session: {e}");
                            }
                        });
                    }
                    Ok(ToAgent::Ask { kind }) => {
                        if kind == "restart" {
                            // launchd starts it again, now with any new permission.
                            std::process::exit(0);
                        }
                        perms::ask(&kind);
                    }
                    Err(_) => {}
                },
                _ => return Err("the service closed the connection".into()),
            },
        }
    }
}

async fn agent_serve(token: String, native: bool, password: String) -> Result<(), String> {
    let mut s = UnixStream::connect(AGENT_SOCK).await.map_err(|e| e.to_string())?;
    let hello = serde_json::to_string(&FromAgent::Data { token }).map_err(|e| e.to_string())? + "\n";
    s.write_all(hello.as_bytes()).await.map_err(|e| e.to_string())?;
    let (_stop_tx, stop_rx) = watch::channel(false);
    if native {
        ferretlink_screen::serve_native(s, stop_rx, None).await
    } else {
        ferretlink_screen::serve_with(s, password, stop_rx, None).await
    }
}
