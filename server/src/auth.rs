//! Technician accounts: password (Argon2id) plus an authenticator code (TOTP,
//! RFC 6238). The app gets a bearer token; the web admin gets an HttpOnly,
//! SameSite=Strict cookie and every cookie request must come from this
//! server's own origin. Only hashes of tokens and setup codes are stored.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use ferretlink_proto::{
    valid_username, LoginReply, LoginRequest, Msg, SetupReply, SetupRequest, TechInfo,
    MIN_PASSWORD_LEN,
};
use hmac::{Hmac, Mac};
use rusqlite::{params, OptionalExtension};

use crate::{
    now,
    org::{normalise_key, random_from, sha256_hex, KEY_ALPHABET},
    AppState,
};

pub const COOKIE: &str = "fl_session";
/// The web admin's remember-this-computer token (sent only to /tech/…).
pub const REMEMBER_COOKIE: &str = "fl_remember";
/// How long "remember this computer" lasts: then the password is asked again.
const REMEMBER_SECS: i64 = 30 * 24 * 3600;
const APP_SESSION_SECS: i64 = 14 * 24 * 3600;
const WEB_SESSION_SECS: i64 = 12 * 3600;
const SETUP_CODE_SECS: i64 = 48 * 3600;
const MAX_PASSWORD_LEN: usize = 256;
/// Sign-in failures from one address before it has to wait.
const IP_FAILURES: u32 = 20;
const IP_WINDOW: Duration = Duration::from_secs(15 * 60);

/// A signed-in technician.
#[derive(Clone, Debug)]
pub struct Session {
    pub token_hash: String,
    pub tech_id: i64,
    pub username: String,
    pub admin: bool,
    /// Signed in through the web admin (cookie) rather than the app.
    pub web: bool,
}

/// Failed sign-ins per client address.
#[derive(Default)]
pub struct Throttle(Mutex<HashMap<String, (u32, Instant)>>);

impl Throttle {
    pub(crate) fn blocked(&self, ip: &str) -> bool {
        let mut m = self.0.lock().unwrap();
        m.retain(|_, (_, t)| t.elapsed() < IP_WINDOW);
        m.get(ip).is_some_and(|(n, _)| *n >= IP_FAILURES)
    }
    pub(crate) fn fail(&self, ip: &str) {
        let mut m = self.0.lock().unwrap();
        let e = m.entry(ip.to_string()).or_insert((0, Instant::now()));
        e.0 += 1;
    }
}

pub fn init(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS tech (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             username TEXT NOT NULL UNIQUE,
             admin INTEGER NOT NULL DEFAULT 0,
             disabled INTEGER NOT NULL DEFAULT 0,
             pw_hash TEXT,
             totp_secret BLOB,
             last_step INTEGER NOT NULL DEFAULT 0,
             setup_hash TEXT,
             setup_expires INTEGER,
             pending_secret BLOB,
             failed INTEGER NOT NULL DEFAULT 0,
             locked_until INTEGER NOT NULL DEFAULT 0,
             created INTEGER NOT NULL,
             last_sign_in INTEGER);
         CREATE TABLE IF NOT EXISTS tech_session (
             token_hash TEXT PRIMARY KEY,
             tech_id INTEGER NOT NULL,
             web INTEGER NOT NULL,
             created INTEGER NOT NULL,
             expires INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS tech_remember (
             token_hash TEXT PRIMARY KEY,
             tech_id INTEGER NOT NULL,
             web INTEGER NOT NULL,
             created INTEGER NOT NULL,
             expires INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS tech_passkey (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             tech_id INTEGER NOT NULL,
             name TEXT NOT NULL,
             cred_id TEXT NOT NULL UNIQUE,
             passkey TEXT NOT NULL,
             created INTEGER NOT NULL,
             last_used INTEGER);
         CREATE TABLE IF NOT EXISTS tech_webauthn (
             tech_id INTEGER PRIMARY KEY,
             user_id TEXT NOT NULL);",
    )?;
    // Who did what (added after the first release of the audit table).
    let _ = db.execute(
        "ALTER TABLE audit ADD COLUMN actor TEXT NOT NULL DEFAULT ''",
        [],
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Primitives

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("system random number generator");
    b
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hash_password(pw: &str) -> Result<String, String> {
    let salt = SaltString::encode_b64(&random_bytes::<16>()).map_err(|e| e.to_string())?;
    Argon2::default()
        .hash_password(pw.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

fn check_password(pw: &str, stored: &str) -> bool {
    PasswordHash::new(stored)
        .map(|h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

/// A hash to check against when the account doesn't exist, so a wrong
/// username takes as long as a wrong password.
fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("not a real password").unwrap_or_default())
}

const B32: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

fn base32(data: &[u8]) -> String {
    let mut out = String::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for &b in data {
        buf = (buf << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(char::from(B32[((buf >> (bits - 5)) & 31) as usize]));
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(char::from(B32[((buf << (5 - bits)) & 31) as usize]));
    }
    out
}

/// The six-digit code for a 30-second step (RFC 6238, SHA-1).
fn totp(secret: &[u8], step: i64) -> u32 {
    let mut mac = Hmac::<sha1::Sha1>::new_from_slice(secret).expect("any key length");
    mac.update(&step.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let off = usize::from(h[19] & 0x0f);
    let n = u32::from_be_bytes([h[off] & 0x7f, h[off + 1], h[off + 2], h[off + 3]]);
    n % 1_000_000
}

/// The step a code matches (allowing one step of clock drift either way),
/// if it's newer than `after`, so each code works once.
fn match_code(secret: &[u8], code: &str, after: i64) -> Option<i64> {
    let code = code.trim().replace(' ', "");
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let now_step = now() / 30;
    (now_step - 1..=now_step + 1)
        .filter(|s| *s > after)
        .find(|s| crate::ct_eq(&totp(secret, *s).to_be_bytes(), &want.to_be_bytes()))
}

fn qr_svg(uri: &str) -> String {
    qrcode::QrCode::new(uri.as_bytes())
        .map(|c| {
            c.render::<qrcode::render::svg::Color>()
                .min_dimensions(200, 200)
                .quiet_zone(true)
                .build()
        })
        .unwrap_or_default()
}

fn new_setup_code() -> String {
    let raw = random_from(KEY_ALPHABET, 20);
    raw.as_bytes()
        .chunks(5)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("-")
}

// ---------------------------------------------------------------------------
// Accounts

const WRONG: &str = "Wrong username, password or code.";
const NOT_REMEMBERED: &str =
    "This computer isn't remembered any more. Enter your password as well.";

/// What a successful sign-in check found.
pub struct LoginOk {
    pub tech_id: i64,
    pub username: String,
    /// Signed in with a remember token rather than the password.
    pub remembered: bool,
}

impl AppState {
    pub fn techs_list(&self) -> Vec<TechInfo> {
        let mut list: Vec<TechInfo> = {
            let db = self.db.lock().unwrap();
            let Ok(mut stmt) = db.prepare(
                "SELECT id, username, admin, disabled, pw_hash IS NOT NULL, created, last_sign_in
                   FROM tech ORDER BY username",
            ) else {
                return vec![];
            };
            stmt.query_map((), |r| {
                Ok(TechInfo {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    admin: r.get(2)?,
                    disabled: r.get(3)?,
                    set_up: r.get(4)?,
                    created: r.get(5)?,
                    last_sign_in: r.get(6)?,
                    limited: true,
                    scopes: vec![],
                })
            })
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
        };
        for t in &mut list {
            (t.limited, t.scopes) = self.tech_scopes(t.id);
        }
        list
    }

    /// Add a technician; returns their one-time setup code and its expiry.
    /// `limited`: the account starts limited (scopes are added after), so a
    /// failure part way never leaves it with access to everything.
    pub fn create_tech(&self, username: &str, admin: bool, limited: bool) -> Result<(String, i64, i64), String> {
        let username = username.trim().to_lowercase();
        if !valid_username(&username) {
            return Err(
                "Usernames are 2 to 32 lower-case letters, numbers, dots, dashes or underscores."
                    .into(),
            );
        }
        let code = new_setup_code();
        let expires = now() + SETUP_CODE_SECS;
        let db = self.db.lock().unwrap();
        db.execute(
            "INSERT INTO tech(username, admin, setup_hash, setup_expires, created, limited)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                username,
                admin,
                sha256_hex(&normalise_key(&code)),
                expires,
                now(),
                limited
            ],
        )
        .map_err(|e| {
            if e.to_string().contains("UNIQUE") {
                "There's already a technician with that username.".to_string()
            } else {
                e.to_string()
            }
        })?;
        Ok((code, expires, db.last_insert_rowid()))
    }

    /// Clear a technician's password and authenticator, sign them out, and
    /// give them a new setup code.
    pub fn reset_tech(&self, tech_id: i64) -> Result<(String, String, i64), String> {
        let code = new_setup_code();
        let expires = now() + SETUP_CODE_SECS;
        let db = self.db.lock().unwrap();
        let username: String = db
            .query_row("SELECT username FROM tech WHERE id = ?1", [tech_id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("That technician no longer exists.")?;
        db.execute(
            "UPDATE tech SET pw_hash = NULL, totp_secret = NULL, pending_secret = NULL,
                    setup_hash = ?2, setup_expires = ?3, failed = 0, locked_until = 0
              WHERE id = ?1",
            params![tech_id, sha256_hex(&normalise_key(&code)), expires],
        )
        .map_err(|e| e.to_string())?;
        let _ = db.execute("DELETE FROM tech_session WHERE tech_id = ?1", [tech_id]);
        let _ = db.execute("DELETE FROM tech_remember WHERE tech_id = ?1", [tech_id]);
        // A reset is for a lost phone or key: its passkeys go too.
        let _ = db.execute("DELETE FROM tech_passkey WHERE tech_id = ?1", [tech_id]);
        Ok((username, code, expires))
    }

    pub fn set_tech_disabled(&self, tech_id: i64, disabled: bool) -> Result<String, String> {
        let db = self.db.lock().unwrap();
        let n = db
            .execute(
                "UPDATE tech SET disabled = ?2 WHERE id = ?1",
                params![tech_id, disabled],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("That technician no longer exists.".into());
        }
        if disabled {
            let _ = db.execute("DELETE FROM tech_session WHERE tech_id = ?1", [tech_id]);
            let _ = db.execute("DELETE FROM tech_remember WHERE tech_id = ?1", [tech_id]);
        }
        db.query_row("SELECT username FROM tech WHERE id = ?1", [tech_id], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())
    }

    pub fn delete_tech(&self, tech_id: i64) -> Result<String, String> {
        let db = self.db.lock().unwrap();
        let username: String = db
            .query_row("SELECT username FROM tech WHERE id = ?1", [tech_id], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|e| e.to_string())?
            .ok_or("That technician no longer exists.")?;
        let _ = db.execute("DELETE FROM tech_session WHERE tech_id = ?1", [tech_id]);
        let _ = db.execute("DELETE FROM tech_remember WHERE tech_id = ?1", [tech_id]);
        let _ = db.execute("DELETE FROM tech_passkey WHERE tech_id = ?1", [tech_id]);
        let _ = db.execute("DELETE FROM tech_webauthn WHERE tech_id = ?1", [tech_id]);
        db.execute("DELETE FROM tech WHERE id = ?1", [tech_id])
            .map_err(|e| e.to_string())?;
        Ok(username)
    }

    /// The session for a token, if it's current and its technician may still
    /// sign in.
    pub fn session(&self, token: &str, web: bool) -> Option<Session> {
        if token.len() < 32 {
            return None;
        }
        let token_hash = sha256_hex(token);
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT t.id, t.username, t.admin FROM tech_session s JOIN tech t ON t.id = s.tech_id
              WHERE s.token_hash = ?1 AND s.web = ?2 AND s.expires > ?3
                AND t.disabled = 0 AND t.pw_hash IS NOT NULL",
            params![token_hash, web, now()],
            |r| {
                Ok(Session {
                    token_hash: token_hash.clone(),
                    tech_id: r.get(0)?,
                    username: r.get(1)?,
                    admin: r.get(2)?,
                    web,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Whether a session is still valid (checked while sockets are open).
    pub fn session_live(&self, s: &Session) -> bool {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT 1 FROM tech_session x JOIN tech t ON t.id = x.tech_id
              WHERE x.token_hash = ?1 AND x.expires > ?2 AND t.disabled = 0
                AND t.pw_hash IS NOT NULL",
            params![s.token_hash, now()],
            |_| Ok(()),
        )
        .optional()
        .ok()
        .flatten()
        .is_some()
    }

    /// Change a signed-in technician's password. Needs the current password
    /// and a fresh authenticator code; every other session and remembered
    /// computer is signed out.
    fn change_password(&self, s: &Session, current: &str, code: &str, new: &str) -> Result<(), String> {
        if new.chars().count() < MIN_PASSWORD_LEN || new.len() > MAX_PASSWORD_LEN {
            return Err(format!("Choose a password of at least {MIN_PASSWORD_LEN} characters."));
        }
        let (hash, secret, last_step): (Option<String>, Option<Vec<u8>>, i64) = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT pw_hash, totp_secret, last_step FROM tech WHERE id = ?1",
                [s.tech_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .map_err(|e| e.to_string())?
        };
        let (Some(hash), Some(secret)) = (hash, secret) else {
            return Err("This account isn't set up.".into());
        };
        let ok = current.len() <= MAX_PASSWORD_LEN && check_password(current, &hash);
        let step = if ok { match_code(&secret, code, last_step) } else { None };
        let Some(step) = step else {
            return Err("The current password or authenticator code is wrong.".into());
        };
        let new_hash = hash_password(new)?;
        let db = self.db.lock().unwrap();
        db.execute(
            "UPDATE tech SET pw_hash = ?2, last_step = ?3 WHERE id = ?1",
            params![s.tech_id, new_hash, step],
        )
        .map_err(|e| e.to_string())?;
        let _ = db.execute(
            "DELETE FROM tech_session WHERE tech_id = ?1 AND token_hash != ?2",
            params![s.tech_id, s.token_hash],
        );
        let _ = db.execute("DELETE FROM tech_remember WHERE tech_id = ?1", [s.tech_id]);
        Ok(())
    }

    fn end_session(&self, token: &str) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "DELETE FROM tech_session WHERE token_hash = ?1",
            [sha256_hex(token)],
        );
    }

    /// Check a sign-in: password and code, or (with `remember`, the remember
    /// token for this kind of client) the code alone.
    fn check_login(
        &self,
        req: &LoginRequest,
        remember: Option<&str>,
        web: bool,
    ) -> Result<LoginOk, String> {
        let username = req.username.trim().to_lowercase();
        let row = {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT id, pw_hash, totp_secret, last_step, failed, locked_until, disabled
                   FROM tech WHERE username = ?1",
                [&username],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<Vec<u8>>>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, bool>(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?
        };
        let Some((id, Some(pw_hash), Some(secret), last_step, failed, locked_until, disabled)) =
            row
        else {
            let _ = check_password(&req.password, dummy_hash());
            return Err(WRONG.into());
        };
        if locked_until > now() {
            let mins = (locked_until - now()) / 60 + 1;
            return Err(if mins == 1 {
                "Too many wrong tries. Try again in a minute.".into()
            } else {
                format!("Too many wrong tries. Try again in {mins} minutes.")
            });
        }
        // A remembered computer stands in for the password; the code is
        // still needed.
        let use_remember = req.password.is_empty() && remember.is_some_and(|t| t.len() >= 32);
        let remembered = use_remember && {
            let db = self.db.lock().unwrap();
            db.query_row(
                "SELECT 1 FROM tech_remember
                  WHERE token_hash = ?1 AND tech_id = ?2 AND web = ?3 AND expires > ?4",
                params![sha256_hex(remember.unwrap_or_default()), id, web, now()],
                |_| Ok(()),
            )
            .optional()
            .ok()
            .flatten()
            .is_some()
        };
        let pw_ok = remembered
            || (!use_remember
                && req.password.len() <= MAX_PASSWORD_LEN
                && check_password(&req.password, &pw_hash));
        let step = if pw_ok {
            match_code(&secret, &req.code, last_step)
        } else {
            None
        };
        let db = self.db.lock().unwrap();
        match step {
            Some(step) if !disabled => {
                let _ = db.execute(
                    "UPDATE tech SET failed = 0, locked_until = 0, last_step = ?2, last_sign_in = ?3
                      WHERE id = ?1",
                    params![id, step, now()],
                );
                Ok(LoginOk {
                    tech_id: id,
                    username,
                    remembered,
                })
            }
            _ => {
                let failed = failed + 1;
                // After five misses, wait 1, 2, 4 … up to 30 minutes.
                let lock = if failed >= 5 {
                    now() + (60i64 << (failed - 5).min(5)).min(1800)
                } else {
                    0
                };
                let _ = db.execute(
                    "UPDATE tech SET failed = ?2, locked_until = ?3 WHERE id = ?1",
                    params![id, failed, lock],
                );
                Err(if use_remember && !remembered {
                    NOT_REMEMBERED.into()
                } else {
                    WRONG.into()
                })
            }
        }
    }

    /// Remember a computer for 30 days; returns (token, expires).
    fn new_remember(&self, tech_id: i64, web: bool) -> (String, i64) {
        let token = hex(&random_bytes::<32>());
        let expires = now() + REMEMBER_SECS;
        let db = self.db.lock().unwrap();
        let _ = db.execute("DELETE FROM tech_remember WHERE expires < ?1", [now()]);
        let _ = db.execute(
            "INSERT INTO tech_remember(token_hash, tech_id, web, created, expires)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha256_hex(&token), tech_id, web, now(), expires],
        );
        (token, expires)
    }

    /// Stop remembering a computer.
    fn forget_remember(&self, token: &str) {
        let db = self.db.lock().unwrap();
        let _ = db.execute(
            "DELETE FROM tech_remember WHERE token_hash = ?1",
            [sha256_hex(token)],
        );
    }

    /// When a remember token stops working (None: it doesn't).
    fn remember_expires(&self, token: &str, web: bool) -> Option<i64> {
        let db = self.db.lock().unwrap();
        db.query_row(
            "SELECT r.expires FROM tech_remember r JOIN tech t ON t.id = r.tech_id
              WHERE r.token_hash = ?1 AND r.web = ?2 AND r.expires > ?3 AND t.disabled = 0",
            params![sha256_hex(token), web, now()],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Check a fresh authenticator code for a signed-in technician (to
    /// confirm a sensitive change). Each code works once.
    pub(crate) fn check_code(&self, tech_id: i64, code: &str) -> bool {
        let db = self.db.lock().unwrap();
        let row: Option<(Option<Vec<u8>>, i64)> = db
            .query_row(
                "SELECT totp_secret, last_step FROM tech WHERE id = ?1 AND disabled = 0",
                [tech_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .ok()
            .flatten();
        let Some((Some(secret), last_step)) = row else {
            return false;
        };
        match match_code(&secret, code, last_step) {
            Some(step) => {
                let _ = db.execute(
                    "UPDATE tech SET last_step = ?2 WHERE id = ?1",
                    params![tech_id, step],
                );
                true
            }
            None => false,
        }
    }

    pub(crate) fn new_session(&self, tech_id: i64, web: bool) -> (String, i64) {
        let token = hex(&random_bytes::<32>());
        let expires = now()
            + if web {
                WEB_SESSION_SECS
            } else {
                APP_SESSION_SECS
            };
        let db = self.db.lock().unwrap();
        let _ = db.execute("DELETE FROM tech_session WHERE expires < ?1", [now()]);
        let _ = db.execute(
            "INSERT INTO tech_session(token_hash, tech_id, web, created, expires)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![sha256_hex(&token), tech_id, web, now(), expires],
        );
        (token, expires)
    }

    /// First-time setup with a setup code (see `SetupRequest`).
    fn setup(&self, req: &SetupRequest) -> Result<SetupReply, String> {
        let username = req.username.trim().to_lowercase();
        let code_hash = sha256_hex(&normalise_key(&req.setup_code));
        let db = self.db.lock().unwrap();
        let row = db
            .query_row(
                "SELECT id, setup_hash, setup_expires, pending_secret, failed, locked_until
                   FROM tech WHERE username = ?1 AND disabled = 0",
                [&username],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<Vec<u8>>>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let bad = "That setup code is wrong or has expired. Ask an admin for a new one.";
        let Some((id, Some(setup_hash), Some(expires), pending, failed, locked_until)) = row else {
            return Err(bad.into());
        };
        if locked_until > now() {
            return Err("Too many wrong tries. Try again later.".into());
        }
        if expires < now() || !crate::ct_eq(setup_hash.as_bytes(), code_hash.as_bytes()) {
            let failed = failed + 1;
            let lock = if failed >= 5 { now() + 900 } else { 0 };
            let _ = db.execute(
                "UPDATE tech SET failed = ?2, locked_until = ?3 WHERE id = ?1",
                params![id, failed, lock],
            );
            return Err(bad.into());
        }
        // Step 1: hand out the authenticator secret (the same one until it's used).
        let secret = match pending {
            Some(s) if s.len() == 20 => s,
            _ => {
                let s = random_bytes::<20>().to_vec();
                db.execute(
                    "UPDATE tech SET pending_secret = ?2 WHERE id = ?1",
                    params![id, s],
                )
                .map_err(|e| e.to_string())?;
                s
            }
        };
        if req.password.is_empty() && req.code.is_empty() {
            let b32 = base32(&secret);
            let uri = format!(
                "otpauth://totp/FerretLink:{username}?secret={b32}&issuer=FerretLink&digits=6&period=30"
            );
            return Ok(SetupReply {
                qr_svg: qr_svg(&uri),
                secret: b32,
                uri,
                done: false,
            });
        }
        // Step 2: password and a working code.
        if req.password.chars().count() < MIN_PASSWORD_LEN || req.password.len() > MAX_PASSWORD_LEN
        {
            return Err(format!(
                "Choose a password of at least {MIN_PASSWORD_LEN} characters."
            ));
        }
        let Some(step) = match_code(&secret, &req.code, 0) else {
            return Err(
                "That authenticator code didn't match. Check the time on your phone and try the next code."
                    .into(),
            );
        };
        let pw_hash = hash_password(&req.password)?;
        db.execute(
            "UPDATE tech SET pw_hash = ?2, totp_secret = ?3, last_step = ?4, pending_secret = NULL,
                    setup_hash = NULL, setup_expires = NULL, failed = 0, locked_until = 0
              WHERE id = ?1",
            params![id, pw_hash, secret, step],
        )
        .map_err(|e| e.to_string())?;
        Ok(SetupReply {
            secret: String::new(),
            uri: String::new(),
            qr_svg: String::new(),
            done: true,
        })
    }
}

// ---------------------------------------------------------------------------
// Request checks

pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v)
}

/// A browser request must come from a page on this server.
pub fn same_origin(headers: &HeaderMap) -> bool {
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok());
    match (host, origin) {
        (Some(h), Some(o)) => o == format!("https://{h}") || o == format!("http://{h}"),
        // Browsers leave Origin off same-page GET requests (Safari always does);
        // they say where the request came from in Sec-Fetch-Site, which a
        // page's script can't set.
        (Some(_), None) => {
            headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) == Some("same-origin")
        }
        _ => false,
    }
}

/// The technician making this request: a bearer token from the app, or a
/// cookie from the web admin (same origin only).
pub fn tech_auth(st: &AppState, headers: &HeaderMap) -> Option<Session> {
    if let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        return st.session(token, false);
    }
    if !same_origin(headers) {
        return None;
    }
    st.session(cookie(headers, COOKIE)?, true)
}

pub(crate) fn client_ip(headers: &HeaderMap) -> String {
    // Caddy sets X-Forwarded-For; the server only listens on localhost.
    headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .unwrap_or("local")
        .trim()
        .to_string()
}

pub(crate) fn error(status: StatusCode, reason: &str) -> Response {
    (
        status,
        Json(Msg::Error {
            reason: reason.into(),
        }),
    )
        .into_response()
}

pub(crate) fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

// ---------------------------------------------------------------------------
// Endpoints

/// POST /tech/login
pub async fn login(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<LoginRequest>,
) -> Response {
    let web = req.client == "web";
    if web && !same_origin(&headers) {
        return error(
            StatusCode::FORBIDDEN,
            "Sign in from this server's own page.",
        );
    }
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries from here. Wait a few minutes.",
        );
    }
    // The app sends its remember token; the browser's is an HttpOnly cookie.
    let remember: Option<String> = if web {
        cookie(&headers, REMEMBER_COOKIE).map(str::to_string)
    } else {
        Some(req.remember_token.clone()).filter(|t| !t.is_empty())
    };
    let st2 = st.clone();
    let req2 = req.clone();
    let result = tokio::task::spawn_blocking(move || st2.check_login(&req2, remember.as_deref(), web))
        .await
        .unwrap_or_else(|_| Err("Sign-in failed.".into()));
    match result {
        Err(reason) => {
            st.throttle.fail(&ip);
            let who: String = req
                .username
                .chars()
                .filter(|c| !c.is_control())
                .take(40)
                .collect();
            st.audit_as("", "sign-in", &format!("failed for \"{who}\" from {ip}"));
            tokio::time::sleep(Duration::from_millis(400)).await;
            error(StatusCode::UNAUTHORIZED, &reason)
        }
        Ok(ok) => {
            let LoginOk {
                tech_id,
                username,
                remembered,
            } = ok;
            let (token, expires) = st.new_session(tech_id, web);
            // A new remember token when asked (a remembered sign-in keeps
            // its own, so the 30 days aren't extended without the password).
            let new_remember = (req.remember && !remembered).then(|| st.new_remember(tech_id, web));
            let remember_expires = match (&new_remember, remembered) {
                (Some((_, e)), _) => *e,
                (None, true) => if web {
                    cookie(&headers, REMEMBER_COOKIE).and_then(|t| st.remember_expires(t, true))
                } else {
                    st.remember_expires(&req.remember_token, false)
                }
                .unwrap_or(0),
                _ => 0,
            };
            st.audit_as(
                &username,
                "sign-in",
                &format!(
                    "signed in to the {} from {ip}{}",
                    if web { "web admin" } else { "app" },
                    if remembered {
                        " (remembered computer: authenticator code only)"
                    } else if new_remember.is_some() {
                        "; computer remembered for 30 days"
                    } else {
                        ""
                    }
                ),
            );
            if web {
                let mut r = Json(LoginReply {
                    token: String::new(),
                    expires,
                    username,
                    remember_token: String::new(),
                    remember_expires,
                })
                .into_response();
                let c = format!(
                    "{COOKIE}={token}; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age={WEB_SESSION_SECS}"
                );
                if let Ok(v) = HeaderValue::from_str(&c) {
                    r.headers_mut().append(header::SET_COOKIE, v);
                }
                if let Some((t, _)) = &new_remember {
                    let c = format!(
                        "{REMEMBER_COOKIE}={t}; Path=/tech/; HttpOnly; Secure; SameSite=Strict; Max-Age={REMEMBER_SECS}"
                    );
                    if let Ok(v) = HeaderValue::from_str(&c) {
                        r.headers_mut().append(header::SET_COOKIE, v);
                    }
                }
                no_store(r)
            } else {
                no_store(
                    Json(LoginReply {
                        token,
                        expires,
                        username,
                        remember_token: new_remember.map(|(t, _)| t).unwrap_or_default(),
                        remember_expires,
                    })
                    .into_response(),
                )
            }
        }
    }
}

/// GET /tech/session: 204 if signed in, 401 if not (lets the web admin tell
/// "signed out" from "server unreachable").
pub async fn session_check(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // Browsers send no Origin on a same-origin GET, so only the cookie is
    // checked; the reply is just yes or no, and the cookie is SameSite=Strict.
    let signed_in = tech_auth(&st, &headers).is_some()
        || cookie(&headers, COOKIE).is_some_and(|t| st.session(t, true).is_some());
    let code = if signed_in {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::UNAUTHORIZED
    };
    no_store(code.into_response())
}

/// POST /tech/logout: end this session (bearer or cookie).
pub async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(s) = tech_auth(&st, &headers) {
        st.audit_as(&s.username, "sign-in", "signed out");
    }
    if let Some(t) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        st.end_session(t);
    } else if same_origin(&headers) {
        if let Some(t) = cookie(&headers, COOKIE) {
            st.end_session(t);
        }
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "fl_session=; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=0",
        ),
    );
    r
}

/// POST /tech/forget: stop remembering this computer (the app sends its
/// token as `{"remember_token": …}`; the browser's cookie is cleared).
pub async fn forget(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    body: String,
) -> Response {
    if let Some(t) = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|v| v.get("remember_token")?.as_str().map(str::to_string))
        .filter(|t| t.len() >= 32)
    {
        st.forget_remember(&t);
    } else if same_origin(&headers) {
        if let Some(t) = cookie(&headers, REMEMBER_COOKIE) {
            st.forget_remember(t);
        }
    }
    let mut r = StatusCode::NO_CONTENT.into_response();
    r.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static(
            "fl_remember=; Path=/tech/; HttpOnly; Secure; SameSite=Strict; Max-Age=0",
        ),
    );
    r
}

#[derive(serde::Deserialize)]
pub struct PasswordRequest {
    current: String,
    code: String,
    new: String,
}

/// POST /tech/password: change your own password.
pub async fn password(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<PasswordRequest>,
) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries from here. Wait a few minutes.",
        );
    }
    let st2 = st.clone();
    let s2 = s.clone();
    let result = tokio::task::spawn_blocking(move || {
        st2.change_password(&s2, &req.current, &req.code, &req.new)
    })
    .await
    .unwrap_or_else(|_| Err("That didn't work.".into()));
    match result {
        Ok(()) => {
            st.audit_as(&s.username, "sign-in", &format!("changed their password from {ip}; other sessions signed out"));
            no_store(Json(serde_json::json!({ "ok": true })).into_response())
        }
        Err(reason) => {
            st.throttle.fail(&ip);
            tokio::time::sleep(Duration::from_millis(400)).await;
            error(StatusCode::BAD_REQUEST, &reason)
        }
    }
}

/// POST /tech/setup
pub async fn setup(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> Response {
    // Browsers must be on this server's page; the app sends no Origin.
    if headers.contains_key(header::ORIGIN) && !same_origin(&headers) {
        return error(StatusCode::FORBIDDEN, "Set up from this server's own page.");
    }
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many wrong tries from here. Wait a few minutes.",
        );
    }
    let st2 = st.clone();
    let req2 = req.clone();
    match tokio::task::spawn_blocking(move || st2.setup(&req2))
        .await
        .unwrap_or_else(|_| Err("Setup failed.".into()))
    {
        Ok(reply) => {
            if reply.done {
                st.audit_as(
                    &req.username.trim().to_lowercase(),
                    "sign-in",
                    &format!("finished account setup from {ip}"),
                );
            }
            no_store(Json(reply).into_response())
        }
        Err(reason) => {
            st.throttle.fail(&ip);
            tokio::time::sleep(Duration::from_millis(400)).await;
            error(StatusCode::BAD_REQUEST, &reason)
        }
    }
}

// ---------------------------------------------------------------------------
// Command line: create the first admin on the server.

/// `ferretlink-server add-tech <username> [--admin]` prints a setup code.
pub fn cli(args: &[String], st: &AppState) -> Option<i32> {
    match args.first().map(String::as_str) {
        Some("add-tech") | Some("reset-tech") => {}
        _ => return None,
    }
    let Some(username) = args.get(1) else {
        eprintln!("usage: ferretlink-server add-tech <username> [--admin] | reset-tech <username>");
        return Some(2);
    };
    let admin = args.iter().any(|a| a == "--admin");
    let result = if args[0] == "add-tech" {
        st.create_tech(username, admin, false).map(|(c, e, _)| (c, e))
    } else {
        let id: Option<i64> = st
            .db
            .lock()
            .unwrap()
            .query_row(
                "SELECT id FROM tech WHERE username = ?1",
                [username.to_lowercase()],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        match id {
            Some(id) => st.reset_tech(id).map(|(_, c, e)| (c, e)),
            None => Err("No technician with that username.".into()),
        }
    };
    match result {
        Ok((code, _)) => {
            st.audit_as(
                "(server console)",
                "sign-in",
                &format!("{} {username}", args[0]),
            );
            println!("Setup code for {username} (works once, for 48 hours): {code}");
            println!(
                "Open FerretLink Console or the web admin, choose \"Set up account\", and enter it."
            );
            Some(0)
        }
        Err(e) => {
            eprintln!("{e}");
            Some(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_vectors() {
        // RFC 6238 appendix B, SHA-1, secret "12345678901234567890".
        let s = b"12345678901234567890";
        assert_eq!(totp(s, 59 / 30), 287082);
        assert_eq!(totp(s, 1111111109 / 30), 81804);
        assert_eq!(totp(s, 1234567890 / 30), 5924);
        assert_eq!(totp(s, 2000000000 / 30), 279037);
    }

    #[test]
    fn base32_encodes() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(
            base32(b"12345678901234567890"),
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"
        );
    }

    #[test]
    fn passwords_round_trip() {
        let h = hash_password("correct horse battery").unwrap();
        assert!(check_password("correct horse battery", &h));
        assert!(!check_password("wrong", &h));
    }
}
