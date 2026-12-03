use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Router,
};
use ferretlink_proto::{
    valid_device_id, ChatLine, DeviceInfo, Msg, Role, BACKSTAGE_PORT, FILES_PORT, NATIVE_BACKSTAGE_PORT, NATIVE_PORT, MAX_TEXT_LEN,
    VNC_PORT,
};

mod auth;
mod downloads;
mod first_run;
mod installers;
mod licence;
mod mail;
mod onetime;
mod passkey;
mod backup;
mod org;
mod scope;
mod tools;
mod web;
use auth::{tech_auth, Session};
use scope::Access;
use futures_util::{stream::SplitSink, SinkExt, StreamExt};
use tokio::sync::{broadcast, mpsc, oneshot};

/// (device id, hand-off of the agent's socket or the reason it failed).
type PendingTunnel = (String, oneshot::Sender<Result<WebSocket, String>>);

struct AppState {
    db: Mutex<rusqlite::Connection>,
    agents: Mutex<HashMap<String, mpsc::UnboundedSender<Msg>>>,
    techs: broadcast::Sender<Msg>,
    /// Tunnels waiting for the agent to connect: tunnel id -> (device id, hand-off).
    pending: Mutex<HashMap<String, PendingTunnel>>,
    /// Toolbox files a device may fetch once: run id -> (device id, tool id).
    tool_fetch: Mutex<HashMap<String, (String, i64, std::time::Instant)>>,
    /// Failed sign-ins per client address.
    throttle: auth::Throttle,
    /// Open backstage sessions: device id -> (tunnel id, technician).
    backstage: Mutex<HashMap<String, (String, String)>>,
    /// Remote sessions open now (for the per-session licence).
    open_sessions: std::sync::atomic::AtomicU32,
    /// Wrong one-time codes tried.
    guesses: onetime::Guesses,
    link_guesses: onetime::Guesses,
    mail_limit: mail::Limit,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// A random 8-character VNC password (VNC passwords are limited to 8 characters).
fn vnc_password() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut out = String::new();
    while out.len() < 8 {
        let mut b = [0u8; 32];
        getrandom::getrandom(&mut b).expect("system random number generator");
        for v in b {
            // Rejection sampling keeps every character equally likely.
            if usize::from(v) < 256 - 256 % ALPHABET.len() && out.len() < 8 {
                out.push(char::from(ALPHABET[usize::from(v) % ALPHABET.len()]));
            }
        }
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

impl AppState {
    fn init_db(db: &rusqlite::Connection) -> rusqlite::Result<()> {
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS devices (
                 device_id TEXT PRIMARY KEY, hostname TEXT, os TEXT, last_seen INTEGER);
             CREATE TABLE IF NOT EXISTS chat (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, device_id TEXT NOT NULL,
                 sender TEXT NOT NULL, text TEXT NOT NULL, ts INTEGER NOT NULL);
             CREATE INDEX IF NOT EXISTS chat_device ON chat(device_id, id);
             CREATE TABLE IF NOT EXISTS audit (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL,
                 device_id TEXT NOT NULL, event TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS tenant (
                 id INTEGER PRIMARY KEY, name TEXT NOT NULL, vnc_password TEXT NOT NULL);",
        )?;
        // A first tenant so there's somewhere to start; each has its own VNC password.
        db.execute(
            "INSERT OR IGNORE INTO tenant(id, name, vnc_password) VALUES (1, 'Default', ?1)",
            [vnc_password()],
        )?;
        // Policy columns (added after the first release of the table).
        for col in ["require_consent", "session_banner", "allow_tools"] {
            let _ = db.execute(
                &format!("ALTER TABLE tenant ADD COLUMN {col} INTEGER NOT NULL DEFAULT 1"),
                [],
            );
        }
        // Native remote access identity, as first reported.
        let _ = db.execute("ALTER TABLE devices ADD COLUMN identity TEXT", []);
        let _ = db.execute("ALTER TABLE devices ADD COLUMN temporary INTEGER NOT NULL DEFAULT 0", []);
        Self::init_org(db)?;
        Self::init_tools(db)?;
        auth::init(db)?;
        licence::init(db)?;
        onetime::init(db)?;
        installers::init(db)?;
        scope::init(db)
    }

    fn update_device(&self, id: &str, hostname: &str, os: &str, identity: &str) {
        let changed = {
            let db = self.db.lock().unwrap();
            let _ = db.execute(
                "UPDATE devices SET hostname=?2, os=?3, last_seen=?4 WHERE device_id=?1",
                rusqlite::params![id, hostname, os, now()],
            );
            // The identity key is kept as first seen: a different one later is
            // suspicious (the device's own key doesn't change), so it isn't
            // taken, and the app refuses native sessions until it's resolved.
            let valid = identity.len() == 64 && identity.bytes().all(|b| b.is_ascii_hexdigit());
            let stored: Option<String> = db
                .query_row(
                    "SELECT identity FROM devices WHERE device_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .ok()
                .flatten();
            match stored {
                None if valid => {
                    let _ = db.execute(
                        "UPDATE devices SET identity=?2 WHERE device_id=?1",
                        rusqlite::params![id, identity],
                    );
                    false
                }
                Some(s) if valid && s != identity => true,
                _ => false,
            }
        };
        if changed {
            self.audit(
                id,
                &format!("device reported a different native identity key ({identity}); kept the first one"),
            );
        }
    }

    fn audit(&self, device_id: &str, event: &str) {
        self.audit_as("", device_id, event);
    }

    /// Record something a technician (`actor`) did.
    fn audit_as(&self, actor: &str, subject: &str, event: &str) {
        if actor.is_empty() {
            eprintln!("audit {subject}: {event}");
        } else {
            eprintln!("audit {subject}: {event} (by {actor})");
        }
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO audit(ts, device_id, event, actor) VALUES (?1,?2,?3,?4)",
            rusqlite::params![now(), subject, event, actor],
        );
    }

    fn audit_log(&self) -> Vec<ferretlink_proto::AuditEntry> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) =
            db.prepare("SELECT ts, actor, device_id, event FROM audit ORDER BY id DESC LIMIT 500")
        else {
            return vec![];
        };
        stmt.query_map((), |r| {
            Ok(ferretlink_proto::AuditEntry {
                ts: r.get(0)?,
                actor: r.get(1)?,
                subject: r.get(2)?,
                event: r.get(3)?,
            })
        })
        .map(|it| it.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    fn store_chat(&self, id: &str, from: Role, text: &str, ts: i64) {
        let who = if from == Role::Agent { "agent" } else { "tech" };
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "INSERT INTO chat(device_id, sender, text, ts) VALUES (?1,?2,?3,?4)",
            rusqlite::params![id, who, text, ts],
        );
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        let online: HashSet<String> = self.agents.lock().unwrap().keys().cloned().collect();
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) = db.prepare(
            "SELECT device_id, hostname, os, last_seen, site_id, identity, require_consent, temporary FROM devices
              WHERE secret_hash IS NOT NULL ORDER BY last_seen DESC",
        ) else {
            return vec![];
        };
        let rows = stmt.query_map((), |r| {
            Ok(DeviceInfo {
                device_id: r.get(0)?,
                hostname: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                os: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                last_seen: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
                site_id: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
                identity: r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                require_consent: r.get::<_, Option<bool>>(6)?,
                temporary: r.get::<_, Option<bool>>(7)?.unwrap_or(false),
                online: false,
            })
        });
        let mut v: Vec<DeviceInfo> = match rows {
            Ok(it) => it.filter_map(Result::ok).collect(),
            Err(_) => vec![],
        };
        for d in &mut v {
            d.online = online.contains(&d.device_id);
        }
        v
    }

    fn device(&self, id: &str) -> Option<DeviceInfo> {
        self.devices().into_iter().find(|d| d.device_id == id)
    }

    fn history(&self, id: &str) -> Vec<ChatLine> {
        let db = self.db.lock().unwrap();
        let mut stmt = match db.prepare(
            "SELECT sender, text, ts FROM chat WHERE device_id=?1 ORDER BY id DESC LIMIT 200",
        ) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let rows = stmt.query_map([id], |r| {
            let sender: String = r.get(0)?;
            Ok(ChatLine {
                from: if sender == "agent" {
                    Role::Agent
                } else {
                    Role::Tech
                },
                text: r.get(1)?,
                ts: r.get(2)?,
            })
        });
        let mut out: Vec<ChatLine> = match rows {
            Ok(it) => it.filter_map(Result::ok).collect(),
            Err(_) => vec![],
        };
        out.reverse();
        out
    }
}

/// The enrolled device making this request, if its credentials are valid.
fn device_auth(st: &AppState, headers: &HeaderMap) -> Option<String> {
    let device = header(headers, "x-ferretlink-device").filter(|d| valid_device_id(d))?;
    let secret = header(headers, "authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    st.device_authorised(device, secret)
        .then(|| device.to_string())
}

async fn agent_ws(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(device) = device_auth(&st, &headers) else {
        tokio::time::sleep(Duration::from_millis(500)).await;
        return StatusCode::UNAUTHORIZED.into_response();
    };
    // Room for run output (JSON-escaped).
    ws.max_message_size(256 * 1024)
        .on_upgrade(move |s| handle_agent(s, st, device))
        .into_response()
}

/// Enrol a new device with a site's enrolment key. The server picks the
/// device ID and secret and sends them once over this socket.
async fn agent_enrol(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let key = header(&headers, "x-ferretlink-enrol").unwrap_or("");
    let hostname: String = header(&headers, "x-ferretlink-hostname")
        .unwrap_or("unknown")
        .chars()
        .take(255)
        .collect();
    let os: String = header(&headers, "x-ferretlink-os")
        .unwrap_or("")
        .chars()
        .take(64)
        .collect();
    // Signed apps only enrol with a licensed server. Say so before the key is used up.
    if header(&headers, "x-ferretlink-licensed-only").is_some() && !st.licence_status().state.paid() {
        st.audit("enrol", "enrolment refused (signed app, server has no valid licence)");
        return (StatusCode::PAYMENT_REQUIRED, "licence").into_response();
    }
    let Some((device_id, secret, site_id)) = st.enrol(key, &hostname, &os) else {
        // Slow down guessing; keys are ~99 bits so this is belt and braces.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        st.audit("enrol", "enrolment refused (bad, used or expired key)");
        return StatusCode::UNAUTHORIZED.into_response();
    };
    st.audit(
        &device_id,
        &format!("enrolled in site {site_id} as {hostname} ({os})"),
    );
    let _ = st.techs.send(Msg::Devices {
        devices: st.devices(),
    });
    let _ = st.techs.send(Msg::EnrolKeys {
        keys: st.enrol_keys(),
    });
    let licence = st.licence_text();
    ws.max_message_size(4096)
        .on_upgrade(move |mut sock| async move {
            // The licence first, so a signed app can check it before keeping the credentials.
            if let Ok(j) = serde_json::to_string(&Msg::Licence { text: licence }) {
                let _ = sock.send(Message::Text(j)).await;
            }
            let m = Msg::Enrolled { device_id, secret };
            if let Ok(j) = serde_json::to_string(&m) {
                let _ = sock.send(Message::Text(j)).await;
            }
            let _ = sock.close().await;
        })
        .into_response()
}

async fn tech_ws(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(session) = tech_auth(&st, &headers) else {
        tokio::time::sleep(Duration::from_millis(300)).await;
        return StatusCode::UNAUTHORIZED.into_response();
    };
    ws.max_message_size(64 * 1024)
        .on_upgrade(move |s| handle_tech(s, st, session))
        .into_response()
}

async fn handle_agent(socket: WebSocket, st: Arc<AppState>, device: String) {
    let (mut tx, mut rx) = socket.split();

    let device_id = match rx.next().await {
        Some(Ok(Message::Text(t))) => match serde_json::from_str::<Msg>(&t) {
            Ok(Msg::Hello {
                device_id,
                hostname,
                os,
                identity,
            }) if device_id == device => {
                st.update_device(
                    &device_id,
                    &hostname.chars().take(255).collect::<String>(),
                    &os.chars().take(64).collect::<String>(),
                    &identity,
                );
                device_id
            }
            _ => return,
        },
        _ => return,
    };

    let (otx, mut orx) = mpsc::unbounded_channel::<Msg>();
    st.agents
        .lock()
        .unwrap()
        .insert(device_id.clone(), otx.clone());

    let hist = Msg::History {
        device_id: device_id.clone(),
        messages: st.history(&device_id),
    };
    if let Ok(j) = serde_json::to_string(&hist) {
        let _ = tx.send(Message::Text(j)).await;
    }
    // Licence and branding, for signed apps, auto-update and white label.
    if let Ok(j) = serde_json::to_string(&Msg::AgentInfo {
        licence: st.licence_text(),
        branding: st.branding(),
    }) {
        let _ = tx.send(Message::Text(j)).await;
    }
    eprintln!("agent connected: {device_id}");
    if let Some(d) = st.device(&device_id) {
        let _ = st.techs.send(Msg::Presence { device: d });
    }

    let writer = tokio::spawn(async move {
        while let Some(m) = orx.recv().await {
            let Ok(j) = serde_json::to_string(&m) else {
                continue;
            };
            if tx.send(Message::Text(j)).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = rx.next().await {
        // Stop at once if the device was removed or replaced by a newer connection.
        let current = st
            .agents
            .lock()
            .unwrap()
            .get(&device_id)
            .map(|s| s.same_channel(&otx))
            .unwrap_or(false);
        if !current {
            break;
        }
        match msg {
            Message::Text(t) => match serde_json::from_str::<Msg>(&t) {
                Ok(Msg::Chat { text, .. }) => {
                    if text.is_empty() || text.len() > MAX_TEXT_LEN {
                        continue;
                    }
                    let ts = now();
                    st.store_chat(&device_id, Role::Agent, &text, ts);
                    let _ = st.techs.send(Msg::Chat {
                        device_id: device_id.clone(),
                        from: Role::Agent,
                        text,
                        ts,
                    });
                }
                Ok(Msg::RunResult {
                    run_id,
                    exit_code,
                    output,
                    truncated,
                    ..
                }) => tools::run_finished(&st, &device_id, run_id, exit_code, output, truncated),
                Ok(Msg::BackstageRun { tunnel_id, tool_id }) => {
                    tools::backstage_run(&st, &device_id, &tunnel_id, tool_id)
                }
                Ok(Msg::AgentAudit { event }) => {
                    let event: String = event
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(300)
                        .collect();
                    st.audit(&device_id, &format!("device: {event}"));
                }
                _ => {}
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    // Only remove our own registration (a newer connection may have replaced it).
    {
        let mut agents = st.agents.lock().unwrap();
        if agents
            .get(&device_id)
            .map(|s| s.same_channel(&otx))
            .unwrap_or(false)
        {
            agents.remove(&device_id);
        }
    }
    writer.abort();
    eprintln!("agent disconnected: {device_id}");
}

async fn send_json(tx: &mut SplitSink<WebSocket, Message>, m: &Msg) -> bool {
    match serde_json::to_string(m) {
        Ok(j) => tx.send(Message::Text(j)).await.is_ok(),
        Err(_) => true,
    }
}

/// What a technician's connection may see of a broadcast: only what's in
/// their scope (see `scope`), never screen-sharing passwords in the web
/// admin, and technician accounts only for admins.
fn for_tech(st: &AppState, m: Msg, s: &Session, a: &Access) -> Option<Msg> {
    let device_ok = match &m {
        Msg::Chat { device_id, .. }
        | Msg::RunStarted { device_id, .. }
        | Msg::RunResult { device_id, .. }
        | Msg::TunnelError { device_id, .. }
        | Msg::History { device_id, .. }
        | Msg::Runs { device_id, .. } => Some(a.device(st, device_id)),
        Msg::Presence { device } => Some(a.site(device.site_id)),
        _ => None,
    };
    if let Some(ok) = device_ok {
        return ok.then_some(m);
    }
    match m {
        Msg::Org { tenants } => {
            let mut tenants = a.org(tenants);
            if s.web {
                for t in &mut tenants {
                    t.vnc_password.clear();
                }
            }
            Some(Msg::Org { tenants })
        }
        Msg::Techs { techs } => s.admin.then(|| Msg::Techs { techs: a.techs(techs) }),
        Msg::Devices { devices } => Some(Msg::Devices {
            devices: a.devices(devices),
        }),
        Msg::Tools { tools } => Some(Msg::Tools {
            tools: a.tools(tools, &st.org()),
        }),
        Msg::EnrolKeys { keys } => Some(Msg::EnrolKeys {
            keys: a.enrol_keys(keys),
        }),
        // Licence details are for admins with the whole organisation; everyone
        // else only needs the branding.
        Msg::LicenceState { licence, branding } => Some(Msg::LicenceState {
            licence: if s.admin && !a.limited { licence } else { Default::default() },
            branding,
        }),
        Msg::OneTime { codes } => Some(Msg::OneTime {
            codes: codes.into_iter().filter(|c| a.site(c.site_id)).collect(),
        }),
        Msg::Audit { entries } => Some(Msg::Audit {
            entries: a.audit(st, &s.username, entries),
        }),
        m => Some(m),
    }
}

/// The licence page's data. `full`: with the licence details (admins).
fn licence_msg(st: &AppState, full: bool) -> Msg {
    Msg::LicenceState {
        licence: if full { st.licence_info() } else { Default::default() },
        branding: st.branding(),
    }
}

fn licence_changed(st: &AppState) {
    let _ = st.techs.send(licence_msg(st, true));
}

const OUT_OF_SCOPE: &str = "That's outside the part of the organisation you can work on.";

async fn handle_tech(socket: WebSocket, st: Arc<AppState>, session: Session) {
    let (mut tx, mut rx) = socket.split();
    let mut brx = st.techs.subscribe();
    let who = session.username.clone();
    // What this technician may see; refreshed as the organisation and
    // accounts change.
    let mut access = st.access_for(session.tech_id);
    let mut first = vec![
        Msg::Me {
            username: who.clone(),
            admin: session.admin,
            limited: access.limited,
            scopes: access.scopes.clone(),
        },
        Msg::Devices {
            devices: st.devices(),
        },
        Msg::Org { tenants: st.org() },
        Msg::EnrolKeys {
            keys: st.enrol_keys(),
        },
        Msg::Tools { tools: st.tools() },
        licence_msg(&st, session.admin && !access.limited),
        Msg::OneTime { codes: st.onetime_list() },
    ];
    if session.admin {
        first.push(Msg::Techs {
            techs: st.techs_list(),
        });
    }
    for m in first {
        let Some(m) = for_tech(&st, m, &session, &access) else {
            continue;
        };
        if !send_json(&mut tx, &m).await {
            return;
        }
    }
    // Sessions can be ended (sign out, account disabled or reset) at any time.
    let mut check = tokio::time::interval(Duration::from_secs(20));
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !st.session_live(&session) {
                    break;
                }
                let now = st.access_for(session.tech_id);
                if now.limited != access.limited || now.scopes != access.scopes {
                    // An admin changed this account's access: start again so
                    // everything shown matches it.
                    break;
                }
                access = now;
            }
            incoming = rx.next() => match incoming {
                Some(Ok(Message::Text(t))) => {
                    if !st.session_live(&session) {
                        break;
                    }
                    let msg = serde_json::from_str::<Msg>(&t);
                    // Anything about one device: that device must be in scope.
                    let device = match &msg {
                        Ok(Msg::Chat { device_id, .. }
                            | Msg::GetHistory { device_id }
                            | Msg::GetRuns { device_id }
                            | Msg::RunTool { device_id, .. }
                            | Msg::RunScript { device_id, .. }) => Some(device_id.clone()),
                        _ => None,
                    };
                    if let Some(d) = device {
                        if !access.device(&st, &d) {
                            if !send_json(&mut tx, &Msg::Error { reason: OUT_OF_SCOPE.into() }).await {
                                break;
                            }
                            continue;
                        }
                    }
                    let reply = match msg {
                        Ok(Msg::Chat { device_id, text, .. }) => {
                            if valid_device_id(&device_id) && !text.is_empty() && text.len() <= MAX_TEXT_LEN {
                                st.audit_as(&who, &device_id, "sent a chat message");
                                let ts = now();
                                st.store_chat(&device_id, Role::Tech, &text, ts);
                                let m = Msg::Chat { device_id: device_id.clone(), from: Role::Tech, text, ts };
                                if let Some(a) = st.agents.lock().unwrap().get(&device_id) {
                                    let _ = a.send(m.clone());
                                }
                                let _ = st.techs.send(m);
                            }
                            None
                        }
                        Ok(Msg::GetHistory { device_id }) if valid_device_id(&device_id) => {
                            Some(Msg::History { messages: st.history(&device_id), device_id })
                        }
                        Ok(Msg::ListDevices) => Some(Msg::Devices { devices: access.devices(st.devices()) }),
                        Ok(Msg::ListEnrolKeys) => Some(Msg::EnrolKeys { keys: access.enrol_keys(st.enrol_keys()) }),
                        Ok(Msg::GetRuns { device_id }) if valid_device_id(&device_id) => {
                            Some(Msg::Runs { runs: st.runs(&device_id), device_id })
                        }
                        // The toolbox library is shared by every tenant.
                        Ok(Msg::DeleteTool { .. } | Msg::SetToolScopes { .. }) if access.limited => {
                            Some(Msg::Error { reason: "Only technicians with access to the whole organisation can change the toolbox.".into() })
                        }
                        Ok(m @ (Msg::RunTool { .. } | Msg::RunScript { .. } | Msg::DeleteTool { .. } | Msg::SetToolScopes { .. })) => {
                            tools::tech_request(&st, &who, m)
                        }
                        Ok(Msg::GetAudit) => Some(Msg::Audit { entries: access.audit(&st, &who, st.audit_log()) }),
                        Ok(m) => admin(&st, &session, &access, m),
                        Err(_) => None,
                    };
                    if let Some(r) = reply {
                        if !send_json(&mut tx, &r).await {
                            break;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                _ => {}
            },
            out = brx.recv() => match out {
                Ok(m) => {
                    // The tree or accounts changed: what's in scope may have too.
                    if matches!(m, Msg::Org { .. } | Msg::Techs { .. }) {
                        let now = st.access_for(session.tech_id);
                        if now.limited != access.limited || now.scopes != access.scopes {
                            break;
                        }
                        access = now;
                    }
                    let Some(m) = for_tech(&st, m, &session, &access) else { continue };
                    if !send_json(&mut tx, &m).await { break; }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            },
        }
    }
}

/// Organisation and enrolment requests from a technician. Changes are audited
/// and broadcast to every technician; the reply goes to the requester only.
fn admin(st: &AppState, s: &Session, a: &Access, m: Msg) -> Option<Msg> {
    let who = s.username.as_str();
    let org_changed = |what: String| {
        st.audit_as(who, "org", &what);
        let _ = st.techs.send(Msg::Org { tenants: st.org() });
    };
    if let Err(reason) = in_scope(st, s, a, &m) {
        return Some(Msg::Error { reason });
    }
    let result: Result<Option<Msg>, String> = match m {
        Msg::SetPolicy { tenant_id, policy } => st.set_policy(tenant_id, policy).map(|()| {
            org_changed(format!(
                "tenant {tenant_id} policy: require_consent={} session_banner={}",
                policy.require_consent, policy.session_banner
            ));
            None
        }),
        Msg::SetConsent {
            org,
            device_id,
            require,
        } => {
            let what = match require {
                Some(true) => "ask the user first",
                Some(false) => "don't ask the user",
                None => "as the level above",
            };
            match (org, device_id) {
                (Some(o), None) if o.kind != ferretlink_proto::OrgKind::Tenant => {
                    let table = if o.kind == ferretlink_proto::OrgKind::Company { "company" } else { "site" };
                    st.set_consent(table, &o.id, require).map(|()| {
                        org_changed(format!("{table} {} screen sharing: {what}", o.id));
                        None
                    })
                }
                (None, Some(d)) if valid_device_id(&d) => st.set_consent("devices", &d, require).map(|()| {
                    st.audit_as(who, &d, &format!("screen sharing: {what}"));
                    let _ = st.techs.send(Msg::Devices { devices: st.devices() });
                    None
                }),
                _ => Err("Choose a company, site or device (tenants are set in their settings).".into()),
            }
        }
        Msg::CreateOrg {
            kind,
            parent_id,
            name,
        } => st.create_org(kind, parent_id, &name).map(|id| {
            org_changed(format!("created {kind:?} {id} ({name}) under {parent_id}"));
            None
        }),
        Msg::RenameOrg { kind, id, name } => st.rename_org(kind, id, &name).map(|()| {
            org_changed(format!("renamed {kind:?} {id} to {name}"));
            None
        }),
        Msg::DeleteOrg { kind, id } => st.delete_org(kind, id).map(|()| {
            org_changed(format!("deleted {kind:?} {id}"));
            let _ = st.techs.send(Msg::EnrolKeys {
                keys: st.enrol_keys(),
            });
            None
        }),
        Msg::MoveDevice { device_id, site_id } => st.move_device(&device_id, site_id).map(|()| {
            st.audit_as(who, &device_id, &format!("moved to site {site_id}"));
            let _ = st.techs.send(Msg::Devices {
                devices: st.devices(),
            });
            None
        }),
        Msg::RemoveDevice { device_id } if valid_device_id(&device_id) => {
            st.remove_device(&device_id);
            // Tell the device to forget its credentials, then drop it.
            if let Some(a) = st.agents.lock().unwrap().remove(&device_id) {
                let _ = a.send(Msg::Revoked);
            }
            st.audit_as(who, &device_id, "removed; credentials revoked");
            let _ = st.techs.send(Msg::Devices {
                devices: st.devices(),
            });
            Ok(None)
        }
        Msg::CreateEnrolKey {
            site_id,
            hours,
            uses,
        } => st
            .create_enrol_key(site_id, hours, uses)
            .map(|(key, expires)| {
                st.audit_as(
                    who,
                    "org",
                    &format!("enrolment key {} created for site {site_id}", &key[..5]),
                );
                let _ = st.techs.send(Msg::EnrolKeys {
                    keys: st.enrol_keys(),
                });
                Some(Msg::EnrolKeyCreated {
                    site_id,
                    key,
                    expires,
                })
            }),
        Msg::RevokeEnrolKey { key_id } => {
            st.revoke_enrol_key(key_id);
            st.audit_as(who, "org", &format!("enrolment key {key_id} revoked"));
            let _ = st.techs.send(Msg::EnrolKeys {
                keys: st.enrol_keys(),
            });
            Ok(None)
        }
        Msg::ListTechs
        | Msg::CreateTech { .. }
        | Msg::SetTechScopes { .. }
        | Msg::ResetTech { .. }
        | Msg::SetTechDisabled { .. }
        | Msg::DeleteTech { .. }
            if !s.admin =>
        {
            Err("Only admins can manage technicians.".into())
        }
        Msg::ListTechs => Ok(Some(Msg::Techs {
            techs: a.techs(st.techs_list()),
        })),
        Msg::CreateTech {
            username,
            admin,
            scopes,
        } => {
            let limited = !scopes.is_empty();
            st.create_tech(&username, admin, limited)
                .and_then(|(code, expires, id)| {
                    st.set_tech_scopes(id, limited, &scopes)?;
                    Ok((code, expires))
                })
                .map(|(code, expires)| {
                    let username = username.trim().to_lowercase();
                    st.audit_as(
                        who,
                        "technicians",
                        &format!(
                            "added {username}{}; access: {}",
                            if admin { " (admin)" } else { "" },
                            describe_scopes(limited, &scopes)
                        ),
                    );
                    techs_changed(st);
                    Some(Msg::TechSetupCode {
                        username,
                        code,
                        expires,
                    })
                })
        }
        Msg::SetTechScopes { tech_id, scopes } => {
            let limited = !scopes.is_empty();
            st.set_tech_scopes(tech_id, limited, &scopes).map(|()| {
                let name = st
                    .techs_list()
                    .into_iter()
                    .find(|t| t.id == tech_id)
                    .map(|t| t.username)
                    .unwrap_or_else(|| tech_id.to_string());
                st.audit_as(
                    who,
                    "technicians",
                    &format!("{name}'s access: {}", describe_scopes(limited, &scopes)),
                );
                techs_changed(st);
                None
            })
        }
        Msg::ResetTech { tech_id }
        | Msg::SetTechDisabled { tech_id, .. }
        | Msg::DeleteTech { tech_id }
            if tech_id == s.tech_id =>
        {
            Err("You can't do that to your own account. Ask another admin.".into())
        }
        Msg::ResetTech { tech_id } => st.reset_tech(tech_id).map(|(username, code, expires)| {
            st.audit_as(
                who,
                "technicians",
                &format!("reset {username}; signed out everywhere"),
            );
            techs_changed(st);
            Some(Msg::TechSetupCode {
                username,
                code,
                expires,
            })
        }),
        Msg::SetTechDisabled { tech_id, disabled } => {
            st.set_tech_disabled(tech_id, disabled).map(|username| {
                let what = if disabled { "disabled" } else { "enabled" };
                st.audit_as(who, "technicians", &format!("{what} {username}"));
                techs_changed(st);
                None
            })
        }
        Msg::CreateOneTime { site_id, label } => st.create_onetime(site_id, &label, who).map(|(code, expires)| {
            st.audit_as(who, "one-time", &format!("code made for site {site_id}{}", if label.trim().is_empty() { String::new() } else { format!(" (\"{}\")", label.trim()) }));
            let _ = st.techs.send(Msg::OneTime { codes: st.onetime_list() });
            Some(Msg::OneTimeCreated { code, expires, label: label.trim().to_string() })
        }),
        Msg::ListOneTime => Ok(Some(Msg::OneTime { codes: st.onetime_list().into_iter().filter(|c| a.site(c.site_id)).collect() })),
        Msg::EndOneTime { id } => st.end_onetime(id).map(|device| {
            st.audit_as(who, device.as_deref().unwrap_or("one-time"), "ended a one-time session");
            let _ = st.techs.send(Msg::Devices { devices: st.devices() });
            let _ = st.techs.send(Msg::OneTime { codes: st.onetime_list() });
            None
        }),
        Msg::SetLicence { .. } | Msg::SetBranding { .. } if !s.admin || a.limited => {
            Err("Only an admin with access to the whole organisation can change the licence or branding.".into())
        }
        Msg::SetLicence { text } => st.set_licence(&text).map(|()| {
            st.audit_as(who, "licence", if text.trim().is_empty() { "licence removed" } else { "licence installed" });
            licence_changed(st);
            None
        }),
        Msg::SetBranding { branding } => st.set_branding(&branding).map(|()| {
            st.audit_as(who, "licence", &format!("branding set: {}", branding.name));
            licence_changed(st);
            None
        }),
        Msg::DeleteTech { tech_id } => st.delete_tech(tech_id).map(|username| {
            st.audit_as(who, "technicians", &format!("deleted {username}"));
            techs_changed(st);
            None
        }),
        _ => Ok(None),
    };
    result.unwrap_or_else(|reason| Some(Msg::Error { reason }))
}

pub(crate) fn describe_scopes(limited: bool, scopes: &[ferretlink_proto::ScopeRef]) -> String {
    if !limited {
        return "whole organisation".into();
    }
    if scopes.is_empty() {
        return "nothing".into();
    }
    scopes
        .iter()
        .map(|s| format!("{:?} {}", s.kind, s.id).to_lowercase())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a technician's request stays inside their scope. Anything about
/// a tenant itself (policy, renaming, adding companies) needs the whole
/// tenant; new tenants and deleting tenants need the whole organisation.
/// Admins manage only accounts entirely inside their own scope, and only
/// an admin with the whole organisation can give anyone the whole of it.
fn in_scope(st: &AppState, s: &Session, a: &Access, m: &Msg) -> Result<(), String> {
    use ferretlink_proto::OrgKind;
    let ok = |b: bool| if b { Ok(()) } else { Err(OUT_OF_SCOPE.to_string()) };
    match m {
        Msg::SetPolicy { tenant_id, .. } => ok(a.tenant(*tenant_id)),
        Msg::SetConsent { org, device_id, .. } => ok(match (org, device_id) {
            (Some(o), None) => a.org_item(o.kind, o.id),
            (None, Some(d)) => a.device(st, d),
            _ => false,
        }),
        Msg::CreateOrg { kind, parent_id, .. } => ok(match kind {
            OrgKind::Tenant => !a.limited,
            OrgKind::Company => a.tenant(*parent_id),
            OrgKind::Site => a.company(*parent_id),
        }),
        Msg::RenameOrg { kind, id, .. } => ok(a.org_item(*kind, *id)),
        Msg::DeleteOrg { kind, id } => ok(match kind {
            OrgKind::Tenant => !a.limited,
            _ => a.org_item(*kind, *id),
        }),
        Msg::MoveDevice { device_id, site_id } => {
            ok(a.device(st, device_id) && a.site(*site_id))
        }
        Msg::RemoveDevice { device_id } => ok(a.device(st, device_id)),
        Msg::CreateEnrolKey { site_id, .. } | Msg::CreateOneTime { site_id, .. } => ok(a.site(*site_id)),
        Msg::EndOneTime { id } => ok(st.onetime_site(*id).is_some_and(|sid| a.site(sid))),
        Msg::RevokeEnrolKey { key_id } => ok(st
            .enrol_keys()
            .iter()
            .find(|k| k.id == *key_id)
            .is_some_and(|k| a.site(k.site_id))),
        Msg::CreateTech { scopes, .. } | Msg::SetTechScopes { scopes, .. } if s.admin => {
            if let Msg::SetTechScopes { tech_id, .. } = m {
                if *tech_id == s.tech_id {
                    return Err("You can't change your own access. Ask another admin.".into());
                }
                let (l, sc) = st.tech_scopes(*tech_id);
                if !a.covers(l, &sc) {
                    return Err(OUT_OF_SCOPE.into());
                }
            }
            if scopes.is_empty() {
                return if a.limited {
                    Err("Choose the tenants, companies or sites this technician can work on.".into())
                } else {
                    Ok(())
                };
            }
            if !st.scopes_exist(scopes) {
                return Err("One of those tenants, companies or sites no longer exists.".into());
            }
            ok(a.covers(true, scopes))
        }
        Msg::ResetTech { tech_id }
        | Msg::SetTechDisabled { tech_id, .. }
        | Msg::DeleteTech { tech_id }
            if s.admin =>
        {
            let (l, sc) = st.tech_scopes(*tech_id);
            ok(a.covers(l, &sc))
        }
        _ => Ok(()),
    }
}

fn techs_changed(st: &AppState) {
    let _ = st.techs.send(Msg::Techs {
        techs: st.techs_list(),
    });
}

/// Largest message relayed through a tunnel (a video key frame can be big).
const TUNNEL_MAX_MESSAGE: usize = 8 << 20;

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// Technician asks for a tunnel to a port on a device.
async fn tech_tunnel(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Remote sessions run in the app only; the web admin hands over to it.
    let Some(session) = tech_auth(&st, &headers).filter(|s| !s.web) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(device) = header(&headers, "x-ferretlink-device").filter(|d| valid_device_id(d))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(port) = header(&headers, "x-ferretlink-port")
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|p| *p != 0)
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // Native screen sessions may name a Windows session (terminal servers).
    let win_session = match header(&headers, "x-ferretlink-session") {
        None => None,
        Some(v) => match v.parse::<u32>() {
            Ok(n) if port == NATIVE_PORT && n > 0 => Some(n),
            _ => return StatusCode::BAD_REQUEST.into_response(),
        },
    };
    let device = device.to_string();
    // Remote sessions and file transfer: only devices in the technician's scope.
    if !st.access_for(session.tech_id).device(&st, &device) {
        st.audit_as(&session.username, &device, &format!("refused port {port}: outside their access"));
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(agent) = st.agents.lock().unwrap().get(&device).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    ws.max_message_size(TUNNEL_MAX_MESSAGE).on_upgrade(move |sock| {
        handle_tech_tunnel(sock, st, session.username, device, port, win_session, agent)
    })
        .into_response()
}

async fn handle_tech_tunnel(
    tech: WebSocket,
    st: Arc<AppState>,
    who: String,
    device: String,
    port: u16,
    win_session: Option<u32>,
    agent: mpsc::UnboundedSender<Msg>,
) {
    let tunnel_id = uuid::Uuid::new_v4().simple().to_string();
    let (tx, rx) = oneshot::channel();
    st.pending
        .lock()
        .unwrap()
        .insert(tunnel_id.clone(), (device.clone(), tx));
    // Screen sharing needs the user's consent, so give them time to answer.
    let share_ports = [VNC_PORT, BACKSTAGE_PORT, NATIVE_PORT, NATIVE_BACKSTAGE_PORT];
    let (request, wait) = if share_ports.contains(&port) {
        let backstage = port == BACKSTAGE_PORT || port == NATIVE_BACKSTAGE_PORT;
        let native = port == NATIVE_PORT || port == NATIVE_BACKSTAGE_PORT;
        let Some((policy, password)) = st.device_tenant(&device) else {
            st.pending.lock().unwrap().remove(&tunnel_id);
            return;
        };
        // Backstage works on a hidden desktop, so the user is never asked.
        let consent = policy.require_consent && !backstage;
        let how = if backstage {
            "hidden desktop, no prompt"
        } else if consent {
            "asking the user"
        } else {
            "unattended, no prompt"
        };
        let what = match (backstage, native) {
            (true, true) => "backstage (FerretLink)",
            (true, false) => "backstage",
            (false, true) => "share (FerretLink, end-to-end encrypted)",
            (false, false) => "share",
        };
        st.audit_as(
            &who,
            &device,
            &format!(
                "{what}_requested id={tunnel_id} ({how}){}",
                win_session.map(|n| format!(", Windows session {n}")).unwrap_or_default()
            ),
        );
        // Backstage: toolbox items for its launcher bar.
        let tools = if backstage && policy.allow_tools {
            let os = st.device(&device).map(|d| d.os).unwrap_or_default();
            st.tools()
                .into_iter()
                .filter(|t| tools::runs_on(t.kind, &os))
                .collect()
        } else {
            Vec::new()
        };
        let req = Msg::ShareRequest {
            tunnel_id: tunnel_id.clone(),
            // Native sessions are authenticated end to end instead.
            password: if native { String::new() } else { password },
            consent,
            // Backstage is private: no banner on the user's screen.
            banner: policy.session_banner && !backstage,
            backstage,
            tools,
            native,
            session: win_session,
            tech: who.clone(),
        };
        (req, Duration::from_secs(65))
    } else if port == FILES_PORT {
        // Files are read and written as SYSTEM, so they follow the tenant's
        // "Allow commands and tools" setting.
        let allowed = st
            .device_tenant(&device)
            .is_some_and(|(p, _)| p.allow_tools);
        if !allowed {
            st.pending.lock().unwrap().remove(&tunnel_id);
            let reason = "File transfer is turned off for this tenant (\"Allow commands, tools and files\" in Organisation › Settings).";
            let mut tech = tech;
            let _ = tech
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: reason.into(),
                })))
                .await;
            return;
        }
        st.audit_as(&who, &device, &format!("files_opened id={tunnel_id}"));
        let req = Msg::OpenTunnel {
            tunnel_id: tunnel_id.clone(),
            port,
        };
        (req, Duration::from_secs(15))
    } else {
        let req = Msg::OpenTunnel {
            tunnel_id: tunnel_id.clone(),
            port,
        };
        (req, Duration::from_secs(15))
    };
    if agent.send(request).is_err() {
        st.pending.lock().unwrap().remove(&tunnel_id);
        return;
    }
    let outcome = match tokio::time::timeout(wait, rx).await {
        Ok(Ok(result)) => result,
        _ => {
            st.pending.lock().unwrap().remove(&tunnel_id);
            Err("the device didn't respond".to_string())
        }
    };
    let agent_sock = match outcome {
        Ok(s) => s,
        Err(reason) => {
            st.audit_as(
                &who,
                &device,
                &format!("tunnel_failed port={port} reason={reason}"),
            );
            let _ = st.techs.send(Msg::TunnelError {
                device_id: device.clone(),
                port,
                reason: reason.clone(),
            });
            let mut tech = tech;
            let _ = tech
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: reason.chars().take(120).collect::<String>().into(),
                })))
                .await;
            return;
        }
    };
    st.audit_as(
        &who,
        &device,
        &format!("tunnel_open port={port} id={tunnel_id}"),
    );
    let is_backstage = port == BACKSTAGE_PORT || port == NATIVE_BACKSTAGE_PORT;
    if is_backstage {
        st.backstage
            .lock()
            .unwrap()
            .insert(device.clone(), (tunnel_id.clone(), who.clone()));
    }
    st.session_opened(&who, &device);
    let (up, down) = pipe_ws(tech, agent_sock).await;
    st.session_closed();
    if is_backstage {
        let mut open = st.backstage.lock().unwrap();
        if open.get(&device).is_some_and(|(t, _)| *t == tunnel_id) {
            open.remove(&device);
        }
    }
    st.audit_as(&who, &device, &format!("tunnel_closed port={port} id={tunnel_id} bytes_to_device={up} bytes_from_device={down}"));
}

/// Agent joins a tunnel the server asked it to open.
async fn agent_tunnel(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    let Some(device) = device_auth(&st, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let device = device.as_str();
    let Some(tunnel) = header(&headers, "x-ferretlink-tunnel") else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    // The tunnel must exist and belong to this device.
    let entry = {
        let mut pending = st.pending.lock().unwrap();
        match pending.get(tunnel) {
            Some((d, _)) if d == device => pending.remove(tunnel),
            _ => None,
        }
    };
    let Some((_, handoff)) = entry else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(reason) = header(&headers, "x-ferretlink-error") {
        let _ = handoff.send(Err(reason.chars().take(200).collect()));
        return StatusCode::NO_CONTENT.into_response();
    }
    ws.max_message_size(TUNNEL_MAX_MESSAGE)
        .on_upgrade(move |sock| async move {
            let _ = handoff.send(Ok(sock));
        })
        .into_response()
}

/// Relay binary frames between two sockets; returns (a->b, b->a) byte counts.
async fn pipe_ws(a: WebSocket, b: WebSocket) -> (u64, u64) {
    let (mut atx, mut arx) = a.split();
    let (mut btx, mut brx) = b.split();
    let a2b = AtomicU64::new(0);
    let b2a = AtomicU64::new(0);
    let f1 = async {
        while let Some(Ok(m)) = arx.next().await {
            match m {
                Message::Binary(d) => {
                    a2b.fetch_add(d.len() as u64, Ordering::Relaxed);
                    if btx.send(Message::Binary(d)).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    let f2 = async {
        while let Some(Ok(m)) = brx.next().await {
            match m {
                Message::Binary(d) => {
                    b2a.fetch_add(d.len() as u64, Ordering::Relaxed);
                    if atx.send(Message::Binary(d)).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = f1 => {}
        _ = f2 => {}
    }
    let _ = atx.close().await;
    let _ = btx.close().await;
    (a2b.load(Ordering::Relaxed), b2a.load(Ordering::Relaxed))
}

#[tokio::main]
async fn main() {
    let db_path = std::env::var("FERRETLINK_DB").unwrap_or_else(|_| "ferretlink.db".into());
    let bind = std::env::var("FERRETLINK_BIND").unwrap_or_else(|_| "127.0.0.1:8443".into());

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "backup") {
        let Some(out) = args.get(1) else {
            eprintln!("usage: ferretlink-server backup <new-file>");
            std::process::exit(2);
        };
        match backup::run(std::path::Path::new(&db_path), std::path::Path::new(out)) {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("backup failed: {e}");
                std::process::exit(1);
            }
        }
    }

    // Check outgoing email from the shell (settings come from the environment):
    //   ferretlink-server mail-test you@example.com
    if args.first().is_some_and(|a| a == "mail-test") {
        let Some(to) = args.get(1).cloned() else {
            eprintln!("usage: ferretlink-server mail-test ADDRESS");
            std::process::exit(2);
        };
        let r = tokio::task::spawn_blocking(move || {
            mail::send_blocking(&to, "FerretLink test email", "If you can read this, FerretLink can send email.")
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match r {
            Ok(()) => {
                println!("sent");
                std::process::exit(0);
            }
            Err(e) => {
                eprintln!("not sent: {e}");
                std::process::exit(1);
            }
        }
    }

    if args.first().is_some_and(|a| a == "healthcheck") {
        use std::io::{Read, Write};
        let addr = bind.replace("0.0.0.0", "127.0.0.1");
        let ok = std::net::TcpStream::connect_timeout(
            &addr.parse().expect("FERRETLINK_BIND is an address"),
            std::time::Duration::from_secs(2),
        )
        .and_then(|mut s| {
            s.set_read_timeout(Some(std::time::Duration::from_secs(2)))?;
            s.write_all(b"GET /healthz HTTP/1.0\r\n\r\n")?;
            let mut out = String::new();
            s.read_to_string(&mut out)?;
            Ok(out.starts_with("HTTP/1.1 200") || out.starts_with("HTTP/1.0 200"))
        })
        .unwrap_or(false);
        std::process::exit(if ok { 0 } else { 1 });
    }

    let db = rusqlite::Connection::open(&db_path).expect("open database");
    AppState::init_db(&db).expect("init database");

    let (techs, _) = broadcast::channel(256);
    let state = Arc::new(AppState {
        db: Mutex::new(db),
        agents: Mutex::new(HashMap::new()),
        techs,
        pending: Mutex::new(HashMap::new()),
        tool_fetch: Mutex::new(HashMap::new()),
        throttle: auth::Throttle::default(),
        backstage: Mutex::new(HashMap::new()),
        open_sessions: Default::default(),
        guesses: Default::default(),
        link_guesses: Default::default(),
        mail_limit: Default::default(),
    });
    tokio::spawn(onetime::sweeper(state.clone()));

    if let Some(code) = licence::cli(&args, &state) {
        std::process::exit(code);
    }
    if let Some(code) = auth::cli(&args, &state) {
        std::process::exit(code);
    }
    first_run::prepare(&state);
    if std::env::var("FERRETLINK_TECH_TOKEN").is_ok() {
        eprintln!(
            "note: FERRETLINK_TECH_TOKEN is no longer used; technicians sign in with accounts"
        );
    }

    let app = Router::new()
        .route("/agent/ws", get(agent_ws))
        .route("/tech/ws", get(tech_ws))
        .route("/tech/tunnel", get(tech_tunnel))
        .route("/agent/tunnel", get(agent_tunnel))
        .route("/agent/enrol", get(agent_enrol))
        .route("/agent/redeem", get(onetime::agent_redeem))
        .route("/support", get(onetime::support_page))
        .route("/support/", get(onetime::support_page))
        .route("/support/support.js", get(onetime::support_js))
        .route("/support/support.css", get(onetime::support_css))
        .route("/support/check", post(onetime::support_check))
        .route("/support/download", post(onetime::support_download))
        .route("/tech/tool", get(tools::tech_upload))
        .route("/tech/installers", get(installers::list))
        .route("/tech/site/:id/link", post(installers::make_link))
        .route("/tech/links", get(installers::list_links))
        .route("/tech/mail", get(installers::mail_status))
        .route("/tech/link/:id/revoke", post(installers::revoke_link))
        .route("/install/:token", get(installers::link_page))
        .route("/install/:token/info", get(installers::link_info))
        .route("/install/:token/dl/:platform", get(installers::link_download))
        .route("/support/install.js", get(installers::link_js))
        .route("/tech/site/:id/installer", post(installers::make))
        .route("/tech/apps", get(downloads::apps))
        .route("/tech/app/:name", get(downloads::app))
        .route("/tech/downloads", get(downloads::list))
        .route("/tech/download/:name", get(downloads::get))
        .route("/tech/login", post(auth::login))
        .route("/tech/logout", post(auth::logout))
        .route("/tech/forget", post(auth::forget))
        .route("/tech/session", get(auth::session_check))
        .route("/tech/setup", post(auth::setup))
        .route("/tech/password", post(auth::password))
        .route("/tech/passkey/info", get(passkey::info))
        .route("/tech/passkey/list", post(passkey::list))
        .route("/tech/passkey/delete", post(passkey::delete))
        .route("/tech/passkey/register/start", post(passkey::register_start))
        .route("/tech/passkey/register/finish", post(passkey::register_finish))
        .route("/tech/passkey/login/start", post(passkey::login_start))
        .route("/tech/passkey/login/finish", post(passkey::login_finish))
        .route("/", get(web::home))
        .route("/admin", get(web::home))
        .route("/admin/", get(web::index))
        .route("/admin/:file", get(web::file))
        .route("/agent/tool", get(tools::agent_fetch))
        .route("/branding.json", get(licence::branding_json))
        .route("/first-run", get(first_run::page_html).post(first_run::create))
        .route("/first-run.js", get(first_run::page_js))
        .route("/healthz", get(|| async { "ok" }))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&bind).await.expect("bind");
    eprintln!("ferretlink-server listening on {bind}");
    axum::serve(listener, app).await.expect("serve");
}
