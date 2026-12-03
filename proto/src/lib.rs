//! Wire protocol shared by the server, the agent and the technician viewer.

use serde::{Deserialize, Serialize};

pub const MAX_TEXT_LEN: usize = 4096;
pub const MAX_DEVICE_ID_LEN: usize = 64;
/// Port used for screen sharing (VNC).
pub const VNC_PORT: u16 = 5900;
/// Marker port for a backstage session (VNC on a hidden desktop).
pub const BACKSTAGE_PORT: u16 = 5901;
/// Marker port for a file transfer session (the agent serves [`files`]).
pub const FILES_PORT: u16 = 5902;
/// Marker port for native remote access to the user's screen.
pub const NATIVE_PORT: u16 = 5903;
/// Marker port for native remote access to the backstage desktop.
pub const NATIVE_BACKSTAGE_PORT: u16 = 5904;

/// RDP and VNC.
pub const DEFAULT_TUNNEL_PORTS: [u16; 2] = [3389, 5900];
pub const MAX_NAME_LEN: usize = 80;
/// Largest toolbox file.
pub const MAX_TOOL_SIZE: u64 = 64 * 1024 * 1024;
/// Longest ad-hoc command or script typed in the viewer.
pub const MAX_SCRIPT_LEN: usize = 32 * 1024;
/// Most output kept from a run (the rest is cut off).
pub const MAX_RUN_OUTPUT: usize = 32 * 1024;
/// Runs are stopped after this long.
pub const RUN_TIMEOUT_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Agent,
    Tech,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatLine {
    pub from: Role,
    pub text: String,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub device_id: String,
    pub hostname: String,
    pub os: String,
    pub online: bool,
    /// The site the device is enrolled in.
    #[serde(default)]
    pub site_id: i64,
    pub last_seen: i64,
    /// The device's native remote access identity key (hex), as first seen.
    #[serde(default)]
    pub identity: String,
    /// Ask the user first: this device's own setting (None: as its site).
    #[serde(default)]
    pub require_consent: Option<bool>,
    /// A one-time support session: the download removes itself when it ends.
    #[serde(default)]
    pub temporary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    /// First message an agent sends after connecting.
    Hello {
        device_id: String,
        hostname: String,
        os: String,
        /// Native remote access identity key (hex Ed25519 public key).
        #[serde(default)]
        identity: String,
    },
    /// A chat message. The server overwrites `from` and, for agents, `device_id`.
    Chat {
        device_id: String,
        from: Role,
        text: String,
        ts: i64,
    },
    /// Recent chat history for one device (to an agent on connect, or to a tech on request).
    History {
        device_id: String,
        messages: Vec<ChatLine>,
    },
    /// Tech -> server: ask for a device's history.
    GetHistory { device_id: String },
    /// Tech -> server: ask for the device list.
    ListDevices,
    /// Server -> tech: all known devices.
    Devices { devices: Vec<DeviceInfo> },
    /// Server -> techs: a device came online or went offline.
    Presence { device: DeviceInfo },
    /// Server -> agent: connect to 127.0.0.1:`port` and join tunnel `tunnel_id`.
    OpenTunnel { tunnel_id: String, port: u16 },
    /// Server -> agent: the technician asks to see the screen. The endpoint asks
    /// the user, and only on "Allow" serves its screen into tunnel `tunnel_id`,
    /// requiring the tenant's VNC `password`.
    ShareRequest {
        tunnel_id: String,
        password: String,
        /// Ask the user first (tenant policy). When false the session starts unattended.
        #[serde(default = "yes")]
        consent: bool,
        /// Show an always-on-top "session live" banner while sharing (tenant policy).
        #[serde(default = "yes")]
        banner: bool,
        /// A backstage session: a hidden desktop, not the user's screen.
        #[serde(default)]
        backstage: bool,
        /// Backstage: toolbox items for the launcher bar (none if the tenant
        /// doesn't allow tools).
        #[serde(default)]
        tools: Vec<ToolInfo>,
        /// Native remote access (end-to-end encrypted video) instead of VNC;
        /// `password` is then unused.
        #[serde(default)]
        native: bool,
        /// Native: a particular signed-in session (terminal servers) rather
        /// than the one at the console.
        #[serde(default)]
        session: Option<u32>,
        /// The technician asking (so a second window of theirs onto a screen
        /// already shared with them doesn't ask the user again).
        #[serde(default)]
        tech: String,
    },
    /// Agent -> server: the technician clicked a toolbox item on the
    /// backstage bar of session `tunnel_id`. The server checks that session
    /// is open and runs the tool on the backstage desktop, as that technician.
    BackstageRun { tunnel_id: String, tool_id: i64 },
    /// Server -> techs: the whole organisation tree.
    Org { tenants: Vec<TenantInfo> },
    /// Tech -> server: change a tenant's screen-sharing policy.
    SetPolicy { tenant_id: i64, policy: Policy },
    /// Tech -> server: create a tenant, company (`parent_id` = tenant) or site
    /// (`parent_id` = company).
    CreateOrg {
        kind: OrgKind,
        parent_id: i64,
        name: String,
    },
    /// Tech -> server: rename a tenant, company or site.
    RenameOrg {
        kind: OrgKind,
        id: i64,
        name: String,
    },
    /// Tech -> server: delete an empty tenant, company or site.
    DeleteOrg { kind: OrgKind, id: i64 },
    /// Tech -> server: move a device to another site.
    MoveDevice { device_id: String, site_id: i64 },
    /// Tech -> server: revoke a device's credentials and remove it.
    RemoveDevice { device_id: String },
    /// Tech -> server: create an enrolment key for a site.
    CreateEnrolKey {
        site_id: i64,
        hours: u32,
        uses: Option<u32>,
    },
    /// Server -> the requesting tech: the new key, shown once.
    EnrolKeyCreated {
        site_id: i64,
        key: String,
        expires: i64,
    },
    /// Tech -> server: list enrolment keys that still work.
    ListEnrolKeys,
    /// Server -> techs: enrolment keys that still work.
    EnrolKeys { keys: Vec<EnrolKeyInfo> },
    /// Tech -> server: stop an enrolment key working.
    RevokeEnrolKey { key_id: i64 },
    /// Server -> the requesting tech: a request was refused.
    Error { reason: String },
    /// Server -> agent: enrolment succeeded; keep these credentials.
    Enrolled { device_id: String, secret: String },
    /// Server -> agent: this device was removed; forget the credentials.
    Revoked,
    /// Server -> techs: a remote session couldn't start on a device.
    TunnelError {
        device_id: String,
        port: u16,
        reason: String,
    },
    /// Server -> techs: the toolbox (files are uploaded over /tech/tool).
    Tools { tools: Vec<ToolInfo> },
    /// Tech -> server: remove a tool from the toolbox.
    DeleteTool { tool_id: i64 },
    /// Tech -> server: whether to ask the user before screen sharing, for a
    /// company, site (`org`) or one device. `require`: None goes back to
    /// what the level above says. (Tenants use `SetPolicy`.)
    SetConsent {
        #[serde(default)]
        org: Option<ScopeRef>,
        #[serde(default)]
        device_id: Option<String>,
        require: Option<bool>,
    },
    /// Tech -> server: which clients a tool is for (empty: every client).
    SetToolScopes {
        tool_id: i64,
        scopes: Vec<ScopeRef>,
    },
    /// Tech -> server: run a toolbox item on a device. `as_user`: in the
    /// signed-in user's session, where they see it (otherwise silently as SYSTEM).
    RunTool {
        device_id: String,
        tool_id: i64,
        #[serde(default)]
        as_user: bool,
    },
    /// Tech -> server: run a typed command on a device (`as_user` as for RunTool).
    RunScript {
        device_id: String,
        kind: ToolKind,
        script: String,
        #[serde(default)]
        as_user: bool,
    },
    /// Server -> agent: run something. `script` is inline; otherwise fetch the
    /// file from /agent/tool and check it against `sha256`.
    Run {
        run_id: String,
        kind: ToolKind,
        name: String,
        #[serde(default)]
        script: Option<String>,
        #[serde(default)]
        sha256: String,
        #[serde(default)]
        size: u64,
        /// Run in the signed-in user's session and tell them; otherwise
        /// silently in the background (SYSTEM with the Windows service).
        #[serde(default)]
        as_user: bool,
        /// Run on the backstage desktop, in a window the technician sees there.
        #[serde(default)]
        backstage: bool,
    },
    /// Server -> techs: a run was sent to a device.
    RunStarted {
        run_id: String,
        device_id: String,
        name: String,
        ts: i64,
        #[serde(default)]
        as_user: bool,
        #[serde(default)]
        backstage: bool,
    },
    /// Agent -> server -> techs: a run finished. `exit_code` is `None` if it
    /// couldn't start, was stopped, or timed out (see `output`).
    RunResult {
        run_id: String,
        #[serde(default)]
        device_id: String,
        exit_code: Option<i32>,
        output: String,
        #[serde(default)]
        truncated: bool,
    },
    /// Agent -> server: something the device decided, for the audit log.
    AgentAudit { event: String },
    /// Tech -> server: recent runs on a device.
    GetRuns { device_id: String },
    /// Server -> tech: recent runs on a device, newest last.
    Runs {
        device_id: String,
        runs: Vec<RunInfo>,
    },
    /// Server -> tech, on connect: who is signed in.
    Me {
        username: String,
        admin: bool,
        /// Limited to `scopes`; false: the whole organisation.
        #[serde(default)]
        limited: bool,
        #[serde(default)]
        scopes: Vec<ScopeRef>,
    },
    /// Tech (admin) -> server: list technician accounts.
    ListTechs,
    /// Server -> admins: technician accounts.
    Techs { techs: Vec<TechInfo> },
    /// Tech (admin) -> server: add a technician. They finish setting up the
    /// account (password and authenticator) with the one-time setup code.
    CreateTech {
        username: String,
        admin: bool,
        /// Limit the account to these; empty: the whole organisation (only
        /// an unlimited admin may do that).
        #[serde(default)]
        scopes: Vec<ScopeRef>,
    },
    /// Tech (admin) -> server: change what a technician is limited to
    /// (empty: the whole organisation, unlimited admins only).
    SetTechScopes {
        tech_id: i64,
        scopes: Vec<ScopeRef>,
    },
    /// Tech (admin) -> server: clear a technician's password and
    /// authenticator and sign them out; they set up again with a new code.
    ResetTech { tech_id: i64 },
    /// Server -> the requesting admin: a setup code, shown once.
    TechSetupCode {
        username: String,
        code: String,
        expires: i64,
    },
    /// Tech (admin) -> server: stop or allow a technician signing in.
    SetTechDisabled { tech_id: i64, disabled: bool },
    /// Tech (admin) -> server: delete a technician account.
    DeleteTech { tech_id: i64 },
    /// Tech -> server: the newest audit log entries.
    GetAudit,
    /// Server -> tech: audit log entries, newest first.
    Audit { entries: Vec<AuditEntry> },
    /// Server -> techs: the licence (details for admins) and the branding in force.
    LicenceState {
        licence: LicenceInfo,
        branding: Branding,
    },
    /// Tech (admin, whole organisation) -> server: install a licence file
    /// (empty text removes it).
    SetLicence { text: String },
    /// Tech (admin, whole organisation) -> server: set the white-label
    /// branding (only applied while the licence is valid).
    SetBranding { branding: Branding },
    /// Tech -> server: make a one-time support code for a site. The user
    /// enters it on the support page and runs a download that removes itself.
    CreateOneTime { site_id: i64, label: String },
    /// Server -> the requesting tech: the new code, shown once.
    OneTimeCreated { code: String, expires: i64, label: String },
    /// Tech -> server: list one-time codes.
    ListOneTime,
    /// Server -> techs: one-time codes that are waiting or in use.
    OneTime { codes: Vec<OneTimeInfo> },
    /// Tech -> server: cancel a waiting code, or end a one-time session
    /// (the user's download removes itself).
    EndOneTime { id: i64 },
    /// Server -> agent, after Hello: the signed licence text (empty on a free
    /// server) and the branding the server wants shown.
    AgentInfo { licence: String, branding: Branding },
    /// Server -> agent, while enrolling: the signed licence text (empty on a
    /// free server) so signed builds can check it themselves.
    Licence { text: String },
}

/// A one-time support code.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OneTimeInfo {
    pub id: i64,
    pub site_id: i64,
    pub label: String,
    pub created_by: String,
    pub expires: i64,
    /// The computer that used the code (None: still waiting).
    pub device_id: Option<String>,
}

/// What the licence says, for the console's Licence page.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LicenceInfo {
    /// free, valid, grace, expired or invalid.
    pub state: String,
    pub problem: String,
    pub id: String,
    pub customer: String,
    /// technician or session.
    pub model: String,
    pub seats: u32,
    pub expires: i64,
    pub custom_build: bool,
    /// Technician accounts that can sign in (technician model) or the most
    /// sessions open at once in the last 30 days (session model).
    pub used: u32,
}

/// White-label branding. Empty fields mean Ferret Link's own.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Branding {
    pub name: String,
    /// Accent colour as #rrggbb.
    pub colour: String,
    /// A small png, jpeg or webp as a data: URL.
    pub logo: String,
    /// Shown on the support page (contact details, opening hours).
    pub support: String,
}

pub const MAX_LOGO_LEN: usize = 150 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TechInfo {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    pub disabled: bool,
    /// The account has a password and authenticator.
    pub set_up: bool,
    pub created: i64,
    pub last_sign_in: Option<i64>,
    /// Limited to part of the organisation (`scopes`); false: everything.
    #[serde(default)]
    pub limited: bool,
    #[serde(default)]
    pub scopes: Vec<ScopeRef>,
}

/// A tenant, company or site a technician is limited to (with everything
/// under it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ScopeRef {
    pub kind: OrgKind,
    pub id: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub ts: i64,
    /// The technician who did it, if one did.
    pub actor: String,
    /// The device it concerns, or an area such as "org" or "sign-in".
    pub subject: String,
    pub event: String,
}

/// Technician sign-in, sent as JSON to POST /tech/login.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    /// Six-digit authenticator code.
    pub code: String,
    /// "app" (token in the reply) or "web" (cookie).
    #[serde(default)]
    pub client: String,
    /// Remember this computer for 30 days: later sign-ins need only the
    /// authenticator code (plus the remember token this returns).
    #[serde(default)]
    pub remember: bool,
    /// The app's remember token, sent instead of the password (the web
    /// admin's is a cookie).
    #[serde(default)]
    pub remember_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginReply {
    /// Session token for the app; empty for the web (it gets a cookie).
    #[serde(default)]
    pub token: String,
    pub expires: i64,
    pub username: String,
    /// New remember token for the app (empty for the web, which gets a
    /// cookie, or when not asked to remember).
    #[serde(default)]
    pub remember_token: String,
    /// When this computer stops being remembered (0: not remembered).
    #[serde(default)]
    pub remember_expires: i64,
}

/// First-time account setup, sent as JSON to POST /tech/setup. With only
/// `username` and `setup_code`, the server replies with the authenticator
/// secret to scan; with `password` and `code` as well, it finishes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupRequest {
    pub username: String,
    pub setup_code: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupReply {
    /// Base32 secret for typing into an authenticator app.
    #[serde(default)]
    pub secret: String,
    /// otpauth:// link (what the QR code holds).
    #[serde(default)]
    pub uri: String,
    /// QR code as an SVG document.
    #[serde(default)]
    pub qr_svg: String,
    pub done: bool,
}

/// Shortest password a technician may choose.
pub const MIN_PASSWORD_LEN: usize = 12;

/// Usernames: 2-32 lower-case letters, digits, dots, dashes, underscores.
pub fn valid_username(u: &str) -> bool {
    (2..=32).contains(&u.len())
        && u.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// How a toolbox item or command is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    /// Windows PowerShell script (.ps1).
    Powershell,
    /// Windows batch file (.cmd/.bat).
    Batch,
    /// Shell script for macOS and Linux (/bin/sh).
    Shell,
    /// A program (.exe, or an executable on macOS/Linux).
    Program,
}

impl ToolKind {
    pub fn extension(self) -> &'static str {
        match self {
            ToolKind::Powershell => "ps1",
            ToolKind::Batch => "cmd",
            ToolKind::Shell => "sh",
            ToolKind::Program => {
                if cfg!(windows) {
                    "exe"
                } else {
                    "bin"
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolInfo {
    pub id: i64,
    pub name: String,
    pub kind: ToolKind,
    pub size: u64,
    pub sha256: String,
    pub created: i64,
    /// Only for devices under these tenants, companies or sites; empty:
    /// every client.
    #[serde(default)]
    pub scopes: Vec<ScopeRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunInfo {
    pub run_id: String,
    pub name: String,
    pub started: i64,
    pub finished: Option<i64>,
    pub exit_code: Option<i32>,
    pub output: String,
    #[serde(default)]
    pub as_user: bool,
    #[serde(default)]
    pub backstage: bool,
}

/// First message on a /tech/tool upload socket, followed by binary chunks.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolUpload {
    pub name: String,
    pub kind: ToolKind,
    pub size: u64,
}

/// Levels of the organisation tree: tenant (firm) > company > site > devices.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrgKind {
    Tenant,
    Company,
    Site,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteInfo {
    pub id: i64,
    pub name: String,
    /// Ask the user first: this site's own setting (None: as its company).
    #[serde(default)]
    pub require_consent: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompanyInfo {
    pub id: i64,
    pub name: String,
    pub sites: Vec<SiteInfo>,
    /// Ask the user first: this company's own setting (None: as its tenant).
    #[serde(default)]
    pub require_consent: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TenantInfo {
    pub id: i64,
    pub name: String,
    pub policy: Policy,
    /// Sent to technicians' apps only; the viewer keeps it out of its UI.
    #[serde(default)]
    pub vnc_password: String,
    pub companies: Vec<CompanyInfo>,
}

/// An enrolment key as listed (the key itself is only shown once, when created).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrolKeyInfo {
    pub id: i64,
    pub site_id: i64,
    /// First characters of the key, to tell keys apart.
    pub hint: String,
    pub created: i64,
    pub expires: i64,
    /// Remaining enrolments; `None` means unlimited until it expires.
    pub uses_left: Option<i64>,
}

/// Tenant screen-sharing policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    /// Ask the user to allow each screen-sharing session.
    pub require_consent: bool,
    /// Show the user a banner while a session is live.
    pub session_banner: bool,
    /// Technicians may run toolbox items and commands on these devices.
    #[serde(default = "yes")]
    pub allow_tools: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            require_consent: true,
            session_banner: true,
            allow_tools: true,
        }
    }
}

fn yes() -> bool {
    true
}

/// Device IDs are used as keys, so keep them to a safe character set.
pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_DEVICE_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// File transfer, spoken over a [`FILES_PORT`] tunnel. Each WebSocket binary
/// message is one JSON [`files::Request`] or [`files::Reply`], or a chunk of
/// file data where the exchange says so:
///
/// - `get`: reply (with `size`), then `size` bytes of data messages.
/// - `put`: reply (ready or error); if ready, `size` bytes of data messages,
///   then a final reply.
/// - everything else: one reply.
pub mod files {
    use serde::{Deserialize, Serialize};

    /// Largest data message.
    pub const CHUNK: usize = 256 * 1024;
    /// Largest upload.
    pub const MAX_UPLOAD: u64 = 4 * 1024 * 1024 * 1024;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case")]
    pub enum Request {
        /// List a folder; an empty path lists the drives (Windows) or `/`
        /// and the home folder.
        List {
            path: String,
        },
        Get {
            path: String,
        },
        Put {
            dir: String,
            name: String,
            size: u64,
            #[serde(default)]
            overwrite: bool,
        },
        Mkdir {
            dir: String,
            name: String,
        },
        /// A file, or an empty folder.
        Delete {
            path: String,
        },
        Rename {
            path: String,
            name: String,
        },
    }

    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct Reply {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
        /// The folder listed (or the file written).
        #[serde(default)]
        pub path: String,
        /// The folder above it; `None` at the top.
        #[serde(default)]
        pub parent: Option<String>,
        #[serde(default)]
        pub entries: Vec<Entry>,
        /// `get`: bytes that follow.
        #[serde(default)]
        pub size: u64,
        /// `put`: a file with that name is already there.
        #[serde(default)]
        pub exists: bool,
        /// `list`: the folder has more entries than were sent.
        #[serde(default)]
        pub more: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Entry {
        pub name: String,
        pub path: String,
        pub dir: bool,
        pub size: u64,
        /// Unix seconds, 0 if unknown.
        pub modified: i64,
    }

    /// A plain file or folder name: no separators, not `.` or `..`.
    pub fn valid_name(n: &str) -> bool {
        !n.is_empty()
            && n.len() <= 255
            && n != "."
            && n != ".."
            && !n
                .chars()
                .any(|c| matches!(c, '/' | '\\' | '\0') || c.is_control())
            && !(cfg!(windows)
                && n.chars()
                    .any(|c| matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')))
    }
}

/// Messages between the endpoint's background part (the agent core, or the
/// Windows service) and its user interface (the tray app).
pub mod ui {
    use super::ChatLine;
    use serde::{Deserialize, Serialize};

    /// Core -> UI.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum UiEvent {
        Status {
            connected: bool,
            detail: String,
            enrolled: bool,
        },
        History {
            messages: Vec<ChatLine>,
        },
        Chat {
            line: ChatLine,
        },
        Notice {
            text: String,
        },
        /// Ask the user to allow a session.
        ShareRequest {
            id: String,
            backstage: bool,
        },
        /// A request was answered or expired.
        ShareClosed {
            id: String,
        },
        /// Whether anything is shared, and whether to show the banner.
        Sharing {
            active: bool,
            banner: bool,
            backstage: bool,
        },
        /// Bring the chat window forward.
        Show,
        EnrolResult {
            error: Option<String>,
        },
        /// The branding in force (empty: Ferret Link's own).
        Branding {
            branding: super::Branding,
        },
        /// macOS service: the privacy permissions the screen agent in this
        /// user's session has (`applies`: false when there's no agent yet).
        Permissions {
            applies: bool,
            screen: bool,
            accessibility: bool,
        },
    }

    /// UI -> core.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    pub enum UiCommand {
        /// Send the current state (status, history, pending requests).
        Hello,
        SendChat {
            text: String,
        },
        AnswerShare {
            id: String,
            allow: bool,
        },
        StopSharing,
        Enrol {
            key: String,
        },
        /// macOS service: have the screen agent ask for a permission
        /// ("screen", "accessibility"), or "restart" it so a new Screen
        /// Recording permission takes effect.
        AskPermission {
            kind: String,
        },
    }
}
