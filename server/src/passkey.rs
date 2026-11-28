//! Passkeys (WebAuthn) for the web console. A passkey sign-in is a full
//! sign-in on its own: the authenticator checks the person (fingerprint,
//! face, PIN) as well as holding the key, and it can't be phished. Passwords
//! and authenticator codes keep working everywhere else.
//!
//! Browsers only allow passkeys on a domain name, so they work only on the
//! server's public address (`FERRETLINK_PUBLIC_URL`, e.g.
//! `https://support.example.com`), not a LAN IP or the desktop app.
//!
//! Adding a passkey needs a fresh authenticator code, so a stolen browser
//! session can't be turned into lasting access. Resetting a technician
//! removes their passkeys.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use rusqlite::{params, OptionalExtension};
use webauthn_rs::prelude::*;

use crate::{
    auth::{self, client_ip, error, no_store, tech_auth, COOKIE},
    now, AppState,
};

const PENDING_FOR: Duration = Duration::from_secs(180);
const MAX_PENDING: usize = 500;
const MAX_PASSKEYS: i64 = 10;
const WEB_SESSION_SECS: i64 = 12 * 3600;

struct Passkeys {
    webauthn: Webauthn,
    /// The browser origin, e.g. https://support.example.com.
    origin: String,
    host: String,
    registering: Mutex<HashMap<i64, (Instant, PasskeyRegistration)>>,
    signing_in: Mutex<HashMap<String, (Instant, i64, PasskeyAuthentication)>>,
}

fn config() -> Option<&'static Passkeys> {
    static CONFIG: OnceLock<Option<Passkeys>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let raw = std::env::var("FERRETLINK_PUBLIC_URL").ok()?;
            let url = Url::parse(raw.trim()).ok()?;
            let host = url.host_str()?.to_string();
            // An IP address can't be a WebAuthn relying party; plain http
            // only for localhost (testing).
            let secure = url.scheme() == "https" || host == "localhost";
            if !secure || host.parse::<std::net::IpAddr>().is_ok() {
                eprintln!("FERRETLINK_PUBLIC_URL must be https://NAME: passkeys are off");
                return None;
            }
            let webauthn = WebauthnBuilder::new(&host, &url)
                .ok()?
                .rp_name("FerretLink")
                .build()
                .ok()?;
            Some(Passkeys {
                webauthn,
                origin: url.origin().ascii_serialization(),
                host,
                registering: Mutex::new(HashMap::new()),
                signing_in: Mutex::new(HashMap::new()),
            })
        })
        .as_ref()
}

/// Passkeys are on and this request is from the public address's own page.
fn here(headers: &HeaderMap) -> Option<&'static Passkeys> {
    let pk = config()?;
    let origin = headers.get(header::ORIGIN)?.to_str().ok()?;
    (origin == pk.origin).then_some(pk)
}

fn refused() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "Passkeys work only on the console's public address.",
    )
}

/// A web session on the public address.
fn signed_in(st: &AppState, headers: &HeaderMap) -> Option<auth::Session> {
    tech_auth(st, headers).filter(|s| s.web)
}

fn random_id() -> String {
    let mut b = [0u8; 24];
    getrandom::getrandom(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn cred_key(id: &CredentialID) -> String {
    serde_json::to_value(id)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl AppState {
    fn passkeys_of(&self, tech_id: i64) -> Vec<(i64, Passkey)> {
        let db = self.db.lock().unwrap();
        let Ok(mut stmt) = db.prepare("SELECT id, passkey FROM tech_passkey WHERE tech_id = ?1")
        else {
            return vec![];
        };
        stmt.query_map([tech_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })
        .map(|rows| {
            rows.flatten()
                .filter_map(|(id, j)| Some((id, serde_json::from_str(&j).ok()?)))
                .collect()
        })
        .unwrap_or_default()
    }

    /// The technician's stable WebAuthn user handle (random, not their id).
    fn webauthn_user(&self, tech_id: i64) -> Uuid {
        let db = self.db.lock().unwrap();
        let found: Option<String> = db
            .query_row(
                "SELECT user_id FROM tech_webauthn WHERE tech_id = ?1",
                [tech_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let Some(u) = found.and_then(|s| Uuid::parse_str(&s).ok()) {
            return u;
        }
        let u = Uuid::new_v4();
        let _ = db.execute(
            "INSERT OR REPLACE INTO tech_webauthn(tech_id, user_id) VALUES (?1, ?2)",
            params![tech_id, u.to_string()],
        );
        u
    }
}

/// GET /tech/passkey/info: whether passkeys can be used from this address.
pub async fn info(headers: HeaderMap) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    let enabled = config().is_some_and(|pk| pk.host == host);
    no_store(Json(serde_json::json!({ "enabled": enabled })).into_response())
}

/// POST /tech/passkey/list: the signed-in technician's passkeys.
pub async fn list(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if here(&headers).is_none() {
        return refused();
    }
    let Some(s) = signed_in(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let db = st.db.lock().unwrap();
    let rows: Vec<serde_json::Value> = db
        .prepare(
            "SELECT id, name, created, last_used FROM tech_passkey
              WHERE tech_id = ?1 ORDER BY created",
        )
        .and_then(|mut stmt| {
            stmt.query_map([s.tech_id], |r| {
                Ok(serde_json::json!({
                    "id": r.get::<_, i64>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "created": r.get::<_, i64>(2)?,
                    "last_used": r.get::<_, Option<i64>>(3)?,
                }))
            })
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    no_store(Json(rows).into_response())
}

#[derive(serde::Deserialize)]
pub struct DeleteRequest {
    id: i64,
}

/// POST /tech/passkey/delete: remove one of your own passkeys.
pub async fn delete(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<DeleteRequest>,
) -> Response {
    if here(&headers).is_none() {
        return refused();
    }
    let Some(s) = signed_in(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let name: Option<String> = {
        let db = st.db.lock().unwrap();
        let name = db
            .query_row(
                "SELECT name FROM tech_passkey WHERE id = ?1 AND tech_id = ?2",
                params![req.id, s.tech_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let _ = db.execute(
            "DELETE FROM tech_passkey WHERE id = ?1 AND tech_id = ?2",
            params![req.id, s.tech_id],
        );
        name
    };
    if let Some(name) = name {
        st.audit_as(
            &s.username,
            "sign-in",
            &format!("removed passkey \"{name}\""),
        );
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(serde::Deserialize)]
pub struct RegisterStart {
    /// A fresh authenticator code.
    code: String,
}

/// POST /tech/passkey/register/start
pub async fn register_start(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RegisterStart>,
) -> Response {
    let Some(pk) = here(&headers) else {
        return refused();
    };
    let Some(s) = signed_in(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries from here. Wait a few minutes.",
        );
    }
    if !st.check_code(s.tech_id, &req.code) {
        st.throttle.fail(&ip);
        st.audit_as(
            &s.username,
            "sign-in",
            &format!("wrong authenticator code adding a passkey from {ip}"),
        );
        tokio::time::sleep(Duration::from_millis(400)).await;
        return error(
            StatusCode::UNAUTHORIZED,
            "That authenticator code didn't match. Wait for the next one and try again.",
        );
    }
    let existing = st.passkeys_of(s.tech_id);
    if existing.len() as i64 >= MAX_PASSKEYS {
        return error(
            StatusCode::BAD_REQUEST,
            "You have the most passkeys allowed (10). Remove one first.",
        );
    }
    let exclude: Vec<CredentialID> = existing.iter().map(|(_, p)| p.cred_id().clone()).collect();
    let user = st.webauthn_user(s.tech_id);
    match pk
        .webauthn
        .start_passkey_registration(user, &s.username, &s.username, Some(exclude))
    {
        Ok((options, state)) => {
            let mut m = pk.registering.lock().unwrap();
            m.retain(|_, (t, _)| t.elapsed() < PENDING_FOR);
            m.insert(s.tech_id, (Instant::now(), state));
            no_store(Json(options).into_response())
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Couldn't start: {e}"),
        ),
    }
}

#[derive(serde::Deserialize)]
pub struct RegisterFinish {
    name: String,
    credential: RegisterPublicKeyCredential,
}

/// POST /tech/passkey/register/finish
pub async fn register_finish(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RegisterFinish>,
) -> Response {
    let Some(pk) = here(&headers) else {
        return refused();
    };
    let Some(s) = signed_in(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let state = pk.registering.lock().unwrap().remove(&s.tech_id);
    let Some((_, state)) = state.filter(|(t, _)| t.elapsed() < PENDING_FOR) else {
        return error(StatusCode::BAD_REQUEST, "That took too long. Start again.");
    };
    let passkey = match pk
        .webauthn
        .finish_passkey_registration(&req.credential, &state)
    {
        Ok(p) => p,
        Err(e) => {
            return error(
                StatusCode::BAD_REQUEST,
                &format!("The passkey wasn't accepted: {e}"),
            )
        }
    };
    let name: String = req
        .name
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect::<String>()
        .trim()
        .to_string();
    let name = if name.is_empty() {
        "Passkey".to_string()
    } else {
        name
    };
    let json = match serde_json::to_string(&passkey) {
        Ok(j) => j,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let saved = st.db.lock().unwrap().execute(
        "INSERT INTO tech_passkey(tech_id, name, cred_id, passkey, created) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![s.tech_id, name, cred_key(passkey.cred_id()), json, now()],
    );
    if let Err(e) = saved {
        return error(
            StatusCode::BAD_REQUEST,
            &format!("Couldn't save the passkey: {e}"),
        );
    }
    st.audit_as(
        &s.username,
        "sign-in",
        &format!("added passkey \"{name}\" from {}", client_ip(&headers)),
    );
    StatusCode::NO_CONTENT.into_response()
}

#[derive(serde::Deserialize)]
pub struct LoginStart {
    username: String,
}

const NO_PASSKEY: &str =
    "There's no passkey for that username here. Sign in with your password and authenticator code.";

/// POST /tech/passkey/login/start
pub async fn login_start(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginStart>,
) -> Response {
    let Some(pk) = here(&headers) else {
        return refused();
    };
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries from here. Wait a few minutes.",
        );
    }
    let username = req.username.trim().to_lowercase();
    let tech: Option<(i64, bool, i64)> = st
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT id, disabled, locked_until FROM tech WHERE username = ?1 AND totp_secret IS NOT NULL",
            [&username],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    let keys: Vec<Passkey> = match tech {
        Some((id, false, locked)) if locked <= now() => {
            st.passkeys_of(id).into_iter().map(|(_, p)| p).collect()
        }
        _ => vec![],
    };
    let (Some((tech_id, _, _)), false) = (tech, keys.is_empty()) else {
        st.throttle.fail(&ip);
        tokio::time::sleep(Duration::from_millis(400)).await;
        return error(StatusCode::UNAUTHORIZED, NO_PASSKEY);
    };
    match pk.webauthn.start_passkey_authentication(&keys) {
        Ok((options, state)) => {
            let id = random_id();
            let mut m = pk.signing_in.lock().unwrap();
            m.retain(|_, (t, _, _)| t.elapsed() < PENDING_FOR);
            if m.len() >= MAX_PENDING {
                return error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many sign-ins in progress. Try again shortly.",
                );
            }
            m.insert(id.clone(), (Instant::now(), tech_id, state));
            no_store(Json(serde_json::json!({ "id": id, "options": options })).into_response())
        }
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Couldn't start: {e}"),
        ),
    }
}

#[derive(serde::Deserialize)]
pub struct LoginFinish {
    id: String,
    credential: PublicKeyCredential,
}

/// POST /tech/passkey/login/finish: signs the browser in (cookie).
pub async fn login_finish(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginFinish>,
) -> Response {
    let Some(pk) = here(&headers) else {
        return refused();
    };
    let ip = client_ip(&headers);
    let pending = pk.signing_in.lock().unwrap().remove(&req.id);
    let Some((_, tech_id, state)) = pending.filter(|(t, _, _)| t.elapsed() < PENDING_FOR) else {
        return error(StatusCode::UNAUTHORIZED, "That took too long. Try again.");
    };
    let fail = |why: &str| {
        st.throttle.fail(&ip);
        st.audit_as(
            "",
            "sign-in",
            &format!("passkey sign-in failed from {ip}: {why}"),
        );
    };
    let result = match pk
        .webauthn
        .finish_passkey_authentication(&req.credential, &state)
    {
        Ok(r) => r,
        Err(e) => {
            fail(&e.to_string());
            tokio::time::sleep(Duration::from_millis(400)).await;
            return error(StatusCode::UNAUTHORIZED, "The passkey wasn't accepted.");
        }
    };
    // Still allowed to sign in? (Checked again: it may have changed.)
    let who: Option<(String, bool, i64)> = st
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT username, disabled, locked_until FROM tech WHERE id = ?1",
            [tech_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    let Some((username, _, _)) = who.filter(|(_, disabled, locked)| !disabled && *locked <= now())
    else {
        fail("account disabled or locked");
        return error(
            StatusCode::UNAUTHORIZED,
            "This account can't sign in at the moment.",
        );
    };
    // Keep the signature counter and backup state current.
    let used = cred_key(result.cred_id());
    for (row, mut key) in st.passkeys_of(tech_id) {
        if cred_key(key.cred_id()) == used {
            key.update_credential(&result);
            if let Ok(j) = serde_json::to_string(&key) {
                let _ = st.db.lock().unwrap().execute(
                    "UPDATE tech_passkey SET passkey = ?2, last_used = ?3 WHERE id = ?1",
                    params![row, j, now()],
                );
            }
        }
    }
    let _ = st.db.lock().unwrap().execute(
        "UPDATE tech SET failed = 0, locked_until = 0, last_sign_in = ?2 WHERE id = ?1",
        params![tech_id, now()],
    );
    let (token, expires) = st.new_session(tech_id, true);
    st.audit_as(
        &username,
        "sign-in",
        &format!("signed in to the web admin with a passkey from {ip}"),
    );
    let mut r =
        Json(serde_json::json!({ "username": username, "expires": expires })).into_response();
    let c = format!(
        "{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={WEB_SESSION_SECS}"
    );
    if let Ok(v) = HeaderValue::from_str(&c) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    no_store(r)
}
