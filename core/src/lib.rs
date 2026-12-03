//! The endpoint's background part: enrolment, the server connection, chat,
//! remote-session tunnels and screen sharing. The tray app runs it in-process
//! on macOS and Linux; on Windows the FerretLink service runs it as SYSTEM and
//! the tray app is only its user interface.
//!
//! It talks to a UI through [`UiEvent`]s (broadcast) and [`UiCommand`]s.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ferretlink_client::{Credentials, Message};
use ferretlink_proto::{
    ui::{UiCommand, UiEvent},
    ChatLine, Msg, Role, ToolInfo, FILES_PORT, MAX_TEXT_LEN,
};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc, watch, Notify};

/// Shown when the endpoint has no server address configured.
pub const NO_SERVER: &str =
    "FerretLink Client doesn't know which server to use yet. Ask your IT support to set it up.";

/// How long the user has to answer a request.
const ANSWER_TIME: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    /// The user's screen.
    Screen,
    /// A hidden desktop the user doesn't see.
    Backstage,
}

pub type BoxFut<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// A backstage session's launcher bar: the toolbox items it offers, and where
/// the ids of the ones clicked go (on to the server, which runs them).
#[derive(Clone)]
pub struct BackstageBar {
    pub tools: Vec<ToolInfo>,
    pub run: mpsc::UnboundedSender<i64>,
}

/// Where screen sessions come from: in-process capture, or the Windows
/// service's helpers.
pub trait ScreenProvider: Send + Sync + 'static {
    /// Serve a session on `io` until it ends or `stop` becomes true: VNC, or
    /// with `native`, framed native messages ([`ferretlink_native::msg`],
    /// already decrypted). `bar` is set for backstage sessions.
    fn serve(
        &self,
        kind: ShareKind,
        io: tokio::io::DuplexStream,
        password: String,
        bar: Option<BackstageBar>,
        opts: ShareOpts,
        stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>>;
    fn supports(&self, kind: ShareKind) -> bool;
    /// Native remote access (video) is available here.
    fn supports_native(&self) -> bool {
        false
    }
    /// A signed-in Windows session by id (None: no such session, or not
    /// supported here).
    fn session_state(&self, _id: u32) -> Option<SessionState> {
        None
    }
    /// Nobody can answer a prompt: the computer is locked or nobody is signed in.
    fn nobody_present(&self) -> bool {
        false
    }
    /// Run a prepared toolbox file or command in the signed-in user's session,
    /// so any window it opens appears on their screen. `None` means this
    /// process already runs as that user, so the core runs it itself.
    fn run_as_user(
        &self,
        _dir: std::path::PathBuf,
        _kind: ferretlink_proto::ToolKind,
        _file: std::path::PathBuf,
    ) -> Option<BoxFut<Result<UserRun, String>>> {
        None
    }
    /// Start a prepared toolbox file on the backstage desktop, in a window
    /// the technician sees there, and wait for it to close. `None` means
    /// there's no backstage here.
    fn run_in_backstage(
        &self,
        _dir: std::path::PathBuf,
        _kind: ferretlink_proto::ToolKind,
        _file: std::path::PathBuf,
    ) -> Option<BoxFut<Result<UserRun, String>>> {
        None
    }
}

/// What a run in the user's session produced.
pub struct UserRun {
    pub exit_code: Option<i32>,
    /// Combined output, at most `MAX_RUN_OUTPUT` bytes.
    pub output: Vec<u8>,
    pub truncated: bool,
}

/// Screen sharing from this process (no backstage).
pub struct LocalScreen;

#[cfg(feature = "screen")]
impl ScreenProvider for LocalScreen {
    fn serve(
        &self,
        kind: ShareKind,
        io: tokio::io::DuplexStream,
        password: String,
        _bar: Option<BackstageBar>,
        opts: ShareOpts,
        stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>> {
        Box::pin(async move {
            if kind != ShareKind::Screen {
                return Err("backstage isn't available on this computer".into());
            }
            if opts.native {
                if !cfg!(target_os = "macos") {
                    return Err(
                        "FerretLink remote access isn't available on this computer yet".into(),
                    );
                }
                return ferretlink_screen::serve_native(io, stop, None).await;
            }
            ferretlink_screen::serve(io, password, stop).await
        })
    }
    fn supports(&self, kind: ShareKind) -> bool {
        kind == ShareKind::Screen
    }
    /// macOS has its own video engine (ScreenCaptureKit + VideoToolbox).
    fn supports_native(&self) -> bool {
        cfg!(target_os = "macos")
    }
}

/// Built without screen support (headless).
#[cfg(not(feature = "screen"))]
impl ScreenProvider for LocalScreen {
    fn serve(
        &self,
        _kind: ShareKind,
        _io: tokio::io::DuplexStream,
        _password: String,
        _bar: Option<BackstageBar>,
        _opts: ShareOpts,
        _stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>> {
        Box::pin(async { Err("this build has no screen sharing".into()) })
    }
    fn supports(&self, _kind: ShareKind) -> bool {
        false
    }
}

pub struct Config {
    /// Agent WebSocket URL (`wss://…/agent/ws`).
    pub url: String,
    /// Enrolment key given at install time, used once if not yet enrolled.
    pub launch_key: Option<String>,
    pub screen: Arc<dyn ScreenProvider>,
}

struct Pending {
    password: String,
    banner: bool,
    kind: ShareKind,
    tools: Vec<ToolInfo>,
    native: bool,
    session: Option<u32>,
    tech: String,
}

/// How a session is served.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShareOpts {
    /// Native video (already decrypted frames) instead of VNC.
    pub native: bool,
    /// A particular Windows session instead of the console's.
    pub session: Option<u32>,
}

/// A signed-in session on this computer, as the provider sees it.
#[derive(Clone, Copy, Debug)]
pub struct SessionState {
    pub console: bool,
    /// Someone is connected to it.
    pub active: bool,
}

struct Active {
    id: u64,
    tech: String,
    session: Option<u32>,
    stop: watch::Sender<bool>,
    banner: bool,
    kind: ShareKind,
}

struct State {
    status: (bool, String),
    log: Vec<ChatLine>,
    pending: HashMap<String, Pending>,
    active: Vec<Active>,
    /// (url, secret, device id) while connected.
    conn: Option<(String, String, String)>,
}

struct Core {
    cfg: Config,
    /// This device's key for native remote access.
    identity: Option<Arc<ferretlink_native::Identity>>,
    events: broadcast::Sender<UiEvent>,
    st: Mutex<State>,
    enrolled: Notify,
    /// Messages to the server, sent once connected (queued while offline).
    outbox: mpsc::UnboundedSender<Msg>,
    /// The server's valid licence was seen (checked here, not taken on trust).
    licensed: std::sync::atomic::AtomicBool,
    /// Branding in force, for UIs that connect later.
    branding: Mutex<ferretlink_proto::Branding>,
}

/// How this platform installs a new build of its service, for signed
/// auto-update. The service registers it at start; `kind` names the
/// artifact in the update list (service, console, client).
pub struct Updater {
    pub kind: &'static str,
    /// Called with the verified new program; it installs it and may restart.
    pub apply: Box<dyn Fn(Vec<u8>) -> Result<(), String> + Send + Sync>,
}

static UPDATER: std::sync::OnceLock<Updater> = std::sync::OnceLock::new();

/// Turn on signed auto-update (paid edition) for this process.
pub fn set_updater(u: Updater) {
    let _ = UPDATER.set(u);
}

/// `FERRETLINK_UPDATE_URL` overrides where the signed update list is.
fn update_url() -> String {
    std::env::var("FERRETLINK_UPDATE_URL").unwrap_or_else(|_| ferretlink_client::update::DEFAULT_URL.into())
}

async fn update_loop(core: Arc<Core>) {
    let Some(up) = UPDATER.get() else { return };
    tokio::time::sleep(Duration::from_secs(120)).await;
    loop {
        // Only servers with a valid licence get automatic updates.
        if core.licensed.load(std::sync::atomic::Ordering::Relaxed) {
            match ferretlink_client::update::check(&update_url(), env!("CARGO_PKG_VERSION"), up.kind).await {
                Ok(Some((version, artifact))) => match ferretlink_client::update::download(&artifact).await {
                    Ok(bytes) => {
                        let _ = core.outbox.send(Msg::AgentAudit { event: format!("updating to {version}") });
                        if let Err(e) = (up.apply)(bytes) {
                            let _ = core.outbox.send(Msg::AgentAudit { event: format!("update to {version} failed: {e}") });
                        }
                    }
                    Err(e) => {
                        let _ = core.outbox.send(Msg::AgentAudit { event: format!("update to {version} not installed: {e}") });
                    }
                },
                Ok(None) => {}
                Err(_) => {}
            }
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
}

mod files;
mod run;

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn session_name(port: u16) -> &'static str {
    match port {
        3389 => "Remote Desktop",
        5900 => "VNC",
        _ => "remote access",
    }
}

impl Core {
    fn emit(&self, e: UiEvent) {
        let _ = self.events.send(e);
    }
    fn notice(&self, text: impl Into<String>) {
        self.emit(UiEvent::Notice { text: text.into() });
    }
    fn set_status(&self, connected: bool, detail: &str) {
        self.st.lock().unwrap().status = (connected, detail.to_string());
        self.emit(self.status_event());
    }
    fn status_event(&self) -> UiEvent {
        let (connected, detail) = self.st.lock().unwrap().status.clone();
        UiEvent::Status {
            connected,
            detail,
            enrolled: ferretlink_client::load_credentials().is_some(),
        }
    }
    /// What the user is told about live sessions. Backstage is private: it
    /// never shows a banner, a "being shared" card or a note in the chat.
    fn sharing_event(&self) -> UiEvent {
        let st = self.st.lock().unwrap();
        let screen = || st.active.iter().filter(|a| a.kind == ShareKind::Screen);
        UiEvent::Sharing {
            active: screen().next().is_some(),
            banner: screen().any(|a| a.banner),
            backstage: false,
        }
    }

    async fn command(self: &Arc<Self>, c: UiCommand) {
        match c {
            UiCommand::Hello => {
                self.emit(self.status_event());
                let b = self.branding.lock().unwrap().clone();
                self.emit(UiEvent::Branding { branding: b });
                let log = self.st.lock().unwrap().log.clone();
                self.emit(UiEvent::History { messages: log });
                self.emit(self.sharing_event());
                let pending: Vec<(String, bool)> = self
                    .st
                    .lock()
                    .unwrap()
                    .pending
                    .iter()
                    .map(|(id, p)| (id.clone(), p.kind == ShareKind::Backstage))
                    .collect();
                for (id, backstage) in pending {
                    self.emit(UiEvent::ShareRequest { id, backstage });
                }
            }
            UiCommand::SendChat { text } => {
                let text = text.trim().to_string();
                if text.is_empty() || text.len() > MAX_TEXT_LEN {
                    return;
                }
                let m = Msg::Chat {
                    device_id: String::new(),
                    from: Role::Agent,
                    text: text.clone(),
                    ts: 0,
                };
                if self.outbox.send(m).is_ok() {
                    let line = ChatLine {
                        from: Role::Agent,
                        text,
                        ts: now(),
                    };
                    self.st.lock().unwrap().log.push(line.clone());
                    self.emit(UiEvent::Chat { line });
                }
            }
            UiCommand::AnswerShare { id, allow } => self.answer(id, allow),
            UiCommand::StopSharing => {
                // The user can stop what they can see: screen sharing.
                for a in &self.st.lock().unwrap().active {
                    if a.kind == ShareKind::Screen {
                        let _ = a.stop.send(true);
                    }
                }
            }
            UiCommand::Enrol { key } => {
                if self.cfg.url.is_empty() {
                    self.emit(UiEvent::EnrolResult {
                        error: Some(NO_SERVER.into()),
                    });
                    return;
                }
                let result = ferretlink_client::enrol(&self.cfg.url, &key).await;
                let error = result.err().map(|e| e.to_string());
                if error.is_none() {
                    self.set_status(false, "Enrolled. Connecting…");
                    self.enrolled.notify_one();
                }
                self.emit(UiEvent::EnrolResult { error });
            }
            // Handled by the macOS service before it gets here.
            UiCommand::AskPermission { .. } => {}
        }
    }

    fn answer(self: &Arc<Self>, id: String, allow: bool) {
        let (pending, conn) = {
            let mut st = self.st.lock().unwrap();
            (st.pending.remove(&id), st.conn.clone())
        };
        let (Some(p), Some(conn)) = (pending, conn) else {
            return;
        };
        self.emit(UiEvent::ShareClosed { id: id.clone() });
        if allow {
            self.start_share(conn, id, p, true);
        } else {
            self.notice(match p.kind {
                ShareKind::Screen => "You declined to share your screen.",
                ShareKind::Backstage => "You declined the background session.",
            });
            let (url, token, dev) = conn;
            tokio::spawn(async move {
                ferretlink_client::agent_tunnel_refuse(
                    &url,
                    &token,
                    &dev,
                    &id,
                    "the user declined",
                )
                .await;
            });
        }
    }

    fn start_share(
        self: &Arc<Self>,
        (url, token, dev): (String, String, String),
        tunnel_id: String,
        p: Pending,
        asked: bool,
    ) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let active_id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (stop_tx, stop_rx) = watch::channel(false);
        self.st.lock().unwrap().active.push(Active {
            id: active_id,
            tech: p.tech.clone(),
            session: p.session,
            stop: stop_tx,
            banner: p.banner,
            kind: p.kind,
        });
        match (p.kind, asked) {
            (ShareKind::Screen, true) => self.notice(
                "You're sharing your screen with your support technician. Use \"Stop sharing\" at any time.",
            ),
            (ShareKind::Screen, false) => {
                self.notice("Your support technician started viewing your screen.")
            }
            (ShareKind::Backstage, _) => {}
        }
        self.emit(self.sharing_event());
        // Backstage bar clicks go to the server, which checks and runs them.
        let bar = (p.kind == ShareKind::Backstage).then(|| {
            let (run, mut clicks) = mpsc::unbounded_channel::<i64>();
            let (outbox, tunnel) = (self.outbox.clone(), tunnel_id.clone());
            tokio::spawn(async move {
                while let Some(tool_id) = clicks.recv().await {
                    let _ = outbox.send(Msg::BackstageRun {
                        tunnel_id: tunnel.clone(),
                        tool_id,
                    });
                }
            });
            BackstageBar {
                tools: p.tools.clone(),
                run,
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            let result =
                match ferretlink_client::agent_tunnel_join(&url, &token, &dev, &tunnel_id).await {
                    Ok(ws) => {
                        let (ours, theirs) = tokio::io::duplex(1 << 20);
                        tokio::select! {
                            r = me.cfg.screen.serve(p.kind, ours, p.password, bar, ShareOpts { native: p.native, session: p.session }, stop_rx) => r,
                            r = async {
                                if p.native {
                                    let id = me.identity.clone().ok_or("this device has no identity key")?;
                                    native_bridge(ws, theirs, id).await
                                } else {
                                    ferretlink_client::pipe_io(ws, theirs).await;
                                    Ok(())
                                }
                            } => r,
                        }
                    }
                    Err(e) => Err(e.to_string()),
                };
            me.st.lock().unwrap().active.retain(|a| a.id != active_id);
            me.emit(me.sharing_event());
            if p.kind == ShareKind::Screen {
                me.notice(match result {
                    Ok(()) => "Screen sharing has ended.".to_string(),
                    Err(e) => format!("Screen sharing ended: {e}"),
                });
            }
        });
    }

    fn share_request(self: &Arc<Self>, tunnel_id: String, p: Pending, consent: bool) {
        let Some(conn) = self.st.lock().unwrap().conn.clone() else {
            return;
        };
        let unsupported = if !self.cfg.screen.supports(p.kind) {
            Some(match p.kind {
                ShareKind::Backstage => "this computer doesn't support background sessions (needs the FerretLink service)",
                ShareKind::Screen => "this computer has no desktop screen sharing",
            })
        } else if p.native && (!self.cfg.screen.supports_native() || self.identity.is_none()) {
            Some("FerretLink remote access isn't available on this computer yet (use VNC)")
        } else {
            None
        };
        if let Some(reason) = unsupported {
            let (url, token, dev) = conn;
            tokio::spawn(async move {
                ferretlink_client::agent_tunnel_refuse(
                    &url,
                    &token,
                    &dev,
                    &tunnel_id,
                    reason,
                )
                .await;
            });
            return;
        }
        if p.kind == ShareKind::Backstage {
            // Backstage never touches the user's screen, so it never asks.
            self.start_share(conn, tunnel_id, p, false);
            return;
        }
        if !consent {
            // Tenant policy: unattended access, no prompt.
            self.start_share(conn, tunnel_id, p, false);
            return;
        }
        // Another window from the same technician onto a screen the user is
        // already sharing with them (another display, say): no second prompt.
        let joining = !p.tech.is_empty()
            && self.st.lock().unwrap().active.iter().any(|a| {
                a.kind == ShareKind::Screen
                    && a.tech == p.tech
                    && a.session == p.session
                    && !a.stop.is_closed()
            });
        if joining {
            let _ = self.outbox.send(Msg::AgentAudit {
                event: format!(
                    "share {tunnel_id}: another window for {} on a session already shared with them, not asked again",
                    p.tech
                ),
            });
            self.start_share(conn, tunnel_id, p, false);
            return;
        }
        if let Some(id) = p.session {
            // Someone else's session on a terminal server. Their tray app
            // can't be asked yet, so only when there's nobody to ask.
            let state = self.cfg.screen.session_state(id);
            let refuse = match state {
                None => Some("that session isn't signed in any more"),
                Some(s) if s.console => None,
                Some(s) if s.active => Some(
                    "the user in that session can't be asked yet; it works when they're disconnected, or with \"Ask the user first\" off for this tenant",
                ),
                Some(_) => None,
            };
            if let Some(reason) = refuse {
                let (url, token, dev) = conn;
                tokio::spawn(async move {
                    ferretlink_client::agent_tunnel_refuse(&url, &token, &dev, &tunnel_id, reason)
                        .await;
                });
                return;
            }
            if state.is_some_and(|s| !s.console) {
                let _ = self.outbox.send(Msg::AgentAudit {
                    event: format!(
                        "share {tunnel_id}: session {id} is disconnected, started without asking"
                    ),
                });
                self.start_share(conn, tunnel_id, p, false);
                return;
            }
        }
        if self.cfg.screen.nobody_present() {
            // Locked or signed out: nobody could click Allow, so don't ask.
            let _ = self.outbox.send(Msg::AgentAudit {
                event: format!(
                    "share {tunnel_id}: computer locked or nobody signed in, started without asking"
                ),
            });
            self.start_share(conn, tunnel_id, p, false);
            return;
        }
        let backstage = p.kind == ShareKind::Backstage;
        self.st.lock().unwrap().pending.insert(tunnel_id.clone(), p);
        self.emit(UiEvent::ShareRequest {
            id: tunnel_id.clone(),
            backstage,
        });
        self.emit(UiEvent::Show);
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(ANSWER_TIME).await;
            let expired = me.st.lock().unwrap().pending.remove(&tunnel_id).is_some();
            if expired {
                me.emit(UiEvent::ShareClosed {
                    id: tunnel_id.clone(),
                });
                me.notice("A request from your support technician expired without an answer.");
                let (url, token, dev) = conn;
                ferretlink_client::agent_tunnel_refuse(
                    &url,
                    &token,
                    &dev,
                    &tunnel_id,
                    "the user didn't respond",
                )
                .await;
            }
        });
    }

    async fn wait_for_credentials(&self, launch_key: &mut Option<String>) -> Credentials {
        loop {
            if let Some(c) = ferretlink_client::load_credentials() {
                return c;
            }
            if let Some(key) = launch_key.take() {
                self.set_status(false, "Enrolling…");
                match ferretlink_client::enrol(&self.cfg.url, &key).await {
                    Ok(_) => continue,
                    Err(e) => self.set_status(false, &format!("Enrolment failed: {e}")),
                }
            } else if self.cfg.url.is_empty() {
                self.set_status(false, NO_SERVER);
            } else {
                self.set_status(
                    false,
                    "This computer isn't set up yet. Enter the enrolment key from your IT support.",
                );
                self.emit(UiEvent::Show);
            }
            self.enrolled.notified().await;
        }
    }
}

/// Run the endpoint core until the process exits.
pub async fn run(
    cfg: Config,
    events: broadcast::Sender<UiEvent>,
    mut commands: mpsc::UnboundedReceiver<UiCommand>,
) {
    let (otx, mut outbox) = mpsc::unbounded_channel::<Msg>();
    let mut launch_key = cfg.launch_key.clone();
    // Next to the credentials (SYSTEM and admins only with the service).
    let identity = ferretlink_native::Identity::load_or_create(
        &ferretlink_client::credentials_path().with_file_name("identity.key"),
    )
    .ok()
    .map(Arc::new);
    let core = Arc::new(Core {
        cfg,
        identity,
        events,
        st: Mutex::new(State {
            status: (false, "Connecting…".into()),
            log: vec![],
            pending: HashMap::new(),
            active: vec![],
            conn: None,
        }),
        enrolled: Notify::new(),
        outbox: otx,
        licensed: Default::default(),
        branding: Default::default(),
    });
    tokio::spawn(update_loop(core.clone()));

    // UI commands are handled independently of the connection.
    {
        let core = core.clone();
        tokio::spawn(async move {
            while let Some(c) = commands.recv().await {
                let core = core.clone();
                tokio::spawn(async move { core.command(c).await });
            }
        });
    }

    let url = core.cfg.url.clone();
    let mut delay = 1u64;
    loop {
        let creds = core.wait_for_credentials(&mut launch_key).await;
        let (token, id) = (creds.secret.clone(), creds.device_id.clone());
        match ferretlink_client::connect_device(&url, &creds).await {
            Ok(ws) => {
                let (mut tx, mut rx) = ws.split();
                let hello = Msg::Hello {
                    device_id: id.clone(),
                    hostname: ferretlink_client::hostname(),
                    os: std::env::consts::OS.into(),
                    identity: core
                        .identity
                        .as_ref()
                        .map(|i| i.public_hex())
                        .unwrap_or_default(),
                };
                let sent = match serde_json::to_string(&hello) {
                    Ok(j) => tx.send(Message::Text(j)).await.is_ok(),
                    Err(_) => false,
                };
                if sent {
                    core.st.lock().unwrap().conn = Some((url.clone(), token.clone(), id.clone()));
                    delay = 1;
                    core.set_status(true, "Connected to your support team");
                    loop {
                        tokio::select! {
                            m = rx.next() => match m {
                                Some(Ok(Message::Text(t))) => {
                                    let Ok(msg) = serde_json::from_str::<Msg>(&t) else { continue };
                                    if !handle(&core, msg, &url, &token, &id) {
                                        break;
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                                _ => {}
                            },
                            Some(mut m) = outbox.recv() => {
                                if let Msg::Chat { device_id, .. } = &mut m {
                                    device_id.clone_from(&id);
                                }
                                let Ok(j) = serde_json::to_string(&m) else { continue };
                                if tx.send(Message::Text(j)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    core.st.lock().unwrap().conn = None;
                }
                core.set_status(false, "Reconnecting…");
            }
            Err(e) => core.set_status(false, &format!("Can't reach the support server: {e}")),
        }
        tokio::time::sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

/// Handle one server message. Returns false to drop the connection.
fn handle(core: &Arc<Core>, msg: Msg, url: &str, token: &str, id: &str) -> bool {
    match msg {
        Msg::Chat {
            from: Role::Tech,
            text,
            ts,
            ..
        } => {
            let line = ChatLine {
                from: Role::Tech,
                text,
                ts,
            };
            core.st.lock().unwrap().log.push(line.clone());
            core.emit(UiEvent::Chat { line });
            core.emit(UiEvent::Show);
        }
        Msg::History { messages, .. } => {
            core.st.lock().unwrap().log = messages.clone();
            core.emit(UiEvent::History { messages });
        }
        Msg::AgentInfo { licence, branding } => {
            let status = ferretlink_licence::status(Some(&licence), Some(url), now());
            let paid = status.state.paid();
            core.licensed.store(paid, std::sync::atomic::Ordering::Relaxed);
            // Branding only counts with a licence this app checked itself.
            let branding = if paid { branding } else { Default::default() };
            *core.branding.lock().unwrap() = branding.clone();
            core.emit(UiEvent::Branding { branding });
        }
        Msg::Revoked => {
            ferretlink_client::forget_credentials();
            core.notice("Your IT support removed this computer from FerretLink.");
            return false;
        }
        Msg::ShareRequest {
            tunnel_id,
            password,
            consent,
            banner,
            backstage,
            tools,
            native,
            session,
            tech,
        } => {
            let kind = if backstage {
                ShareKind::Backstage
            } else {
                ShareKind::Screen
            };
            core.share_request(
                tunnel_id,
                Pending {
                    password,
                    banner,
                    kind,
                    tools,
                    native,
                    session: if native { session } else { None },
                    tech,
                },
                consent,
            );
        }
        Msg::Run {
            run_id,
            kind,
            name,
            script,
            sha256,
            size,
            as_user,
            backstage,
        } => {
            let job = run::Job {
                run_id,
                kind,
                name,
                script,
                sha256,
                size,
                as_user,
                backstage,
            };
            let (core, url, token, id) = (
                core.clone(),
                url.to_string(),
                token.to_string(),
                id.to_string(),
            );
            tokio::spawn(async move {
                // Background runs are silent; the user is told about runs in
                // their own session, which they'll see anyway.
                if job.as_user {
                    core.notice(format!(
                        "Your IT support is running \"{}\" on this computer.",
                        job.name
                    ));
                }
                let run_id = job.run_id.clone();
                let provider = core.cfg.screen.clone();
                let r = run::execute(job, &url, &token, &id, provider).await;
                let _ = core.outbox.send(Msg::RunResult {
                    run_id,
                    device_id: String::new(),
                    exit_code: r.exit_code,
                    output: r.output,
                    truncated: r.truncated,
                });
            });
        }
        Msg::OpenTunnel {
            tunnel_id,
            port: FILES_PORT,
        } => {
            // File transfer: served here, silently (the server audits it).
            let (core, url, token, id) = (
                core.clone(),
                url.to_string(),
                token.to_string(),
                id.to_string(),
            );
            tokio::spawn(async move {
                match ferretlink_client::agent_tunnel_join(&url, &token, &id, &tunnel_id).await {
                    Ok(ws) => {
                        let outbox = core.outbox.clone();
                        files::serve(ws, move |event| {
                            let _ = outbox.send(Msg::AgentAudit { event });
                        })
                        .await
                    }
                    Err(e) => {
                        let _ = core.outbox.send(Msg::AgentAudit {
                            event: format!("files {tunnel_id}: couldn't join: {e}"),
                        });
                    }
                }
            });
        }
        Msg::OpenTunnel { tunnel_id, port } => {
            let what = session_name(port);
            core.notice(format!(
                "Your support technician started a remote session ({what})."
            ));
            core.emit(UiEvent::Show);
            let (core, url, token, id) = (
                core.clone(),
                url.to_string(),
                token.to_string(),
                id.to_string(),
            );
            tokio::spawn(async move {
                let msg = match ferretlink_client::agent_tunnel(&url, &token, &id, &tunnel_id, port)
                    .await
                {
                    Ok(()) => format!("The remote session ({what}) has ended."),
                    Err(e) => format!("The remote session ({what}) could not start: {e}"),
                };
                core.notice(msg);
            });
        }
        _ => {}
    }
    true
}

/// Native remote access, device side: answer the app's handshake on the
/// tunnel, then decrypt what the app sends into framed messages for the
/// screen engine on `io`, and encrypt what it produces back.
async fn native_bridge(
    ws: ferretlink_client::Ws,
    io: tokio::io::DuplexStream,
    id: Arc<ferretlink_native::Identity>,
) -> Result<(), String> {
    use ferretlink_native::msg::{read_frame, write_frame};
    let (mut wtx, mut wrx) = ws.split();
    let hello = loop {
        match wrx.next().await {
            Some(Ok(Message::Binary(b))) => break b,
            Some(Ok(Message::Close(_))) | None => return Ok(()),
            Some(Err(e)) => return Err(e.to_string()),
            _ => {}
        }
    };
    let (session, reply) = ferretlink_native::device_respond(&id, &hello)?;
    wtx.send(Message::Binary(reply))
        .await
        .map_err(|e| e.to_string())?;
    let (mut sealer, mut opener) = session.split();
    let (mut r, mut w) = tokio::io::split(io);
    let up = async {
        loop {
            let f = read_frame(&mut r).await.map_err(|e| e.to_string())?;
            wtx.send(Message::Binary(sealer.seal(&f)))
                .await
                .map_err(|e| e.to_string())?;
        }
    };
    let down = async {
        while let Some(m) = wrx.next().await {
            match m.map_err(|e| e.to_string())? {
                Message::Binary(b) => {
                    let plain = opener.open(&b)?;
                    write_frame(&mut w, &plain)
                        .await
                        .map_err(|e| e.to_string())?;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        Ok::<(), String>(())
    };
    tokio::select! {
        r = up => r,
        r = down => r,
    }
}

/// An enrolment key from `--enrol KEY` or `FERRETLINK_ENROL`, for scripted installs.
pub fn enrol_key_from_launch() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--enrol" {
            return args.next();
        }
        if let Some(k) = a.strip_prefix("--enrol=") {
            return Some(k.to_string());
        }
    }
    std::env::var("FERRETLINK_ENROL")
        .ok()
        .filter(|k| !k.trim().is_empty())
}
