//! The licence (paid edition), white-label branding and session counting.
//!
//! The free edition runs with no licence. A licence file signed by Ferret
//! Link turns on runtime branding and lets signed apps enrol; see
//! `ferretlink-licence`. Nothing here ever cuts a working device off: an
//! expired licence only switches branding back and stops signed apps
//! enrolling *new* devices, after the 30 day grace period.

use std::sync::atomic::Ordering;

use axum::{
    extract::State,
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
};
use ferretlink_licence::{Model, State as LState, Status};
use ferretlink_proto::{Branding, LicenceInfo, MAX_LOGO_LEN};
use std::sync::Arc;

use crate::{now, AppState};

pub fn init(db: &rusqlite::Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS session_peak (day INTEGER PRIMARY KEY, peak INTEGER NOT NULL);",
    )
}

/// The console's public address, if the operator set one.
pub fn console_url() -> Option<String> {
    std::env::var("FERRETLINK_PUBLIC_URL").ok().filter(|u| !u.is_empty())
}

impl AppState {
    pub fn setting(&self, key: &str) -> Option<String> {
        self.db
            .lock()
            .unwrap()
            .query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| r.get(0))
            .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        let db = self.db.lock().unwrap();
        let _ = if value.is_empty() {
            db.execute("DELETE FROM setting WHERE key = ?1", [key])
        } else {
            db.execute(
                "INSERT INTO setting(key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
        };
    }

    pub fn licence_text(&self) -> String {
        self.setting("licence").unwrap_or_default()
    }

    pub fn licence_status(&self) -> Status {
        let text = self.licence_text();
        ferretlink_licence::status(Some(&text), console_url().as_deref(), now())
    }

    /// Technician accounts that can sign in.
    fn tech_count(&self) -> u32 {
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM tech WHERE disabled = 0 AND pw_hash IS NOT NULL",
                (),
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    fn peak_sessions(&self) -> u32 {
        let since = now() / 86400 - 30;
        self.db
            .lock()
            .unwrap()
            .query_row(
                "SELECT COALESCE(MAX(peak), 0) FROM session_peak WHERE day >= ?1",
                [since],
                |r| r.get(0),
            )
            .unwrap_or(0)
    }

    pub fn licence_info(&self) -> LicenceInfo {
        let s = self.licence_status();
        let state = serde_json::to_value(s.state)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_default();
        let mut info = LicenceInfo {
            state,
            problem: s.problem,
            ..LicenceInfo::default()
        };
        if let Some(l) = s.licence {
            info.id = l.id;
            info.customer = l.customer;
            info.seats = l.seats;
            info.expires = l.expires;
            info.custom_build = l.custom_build;
            info.model = match l.model {
                Model::Technician => "technician",
                Model::Session => "session",
            }
            .into();
            info.used = match l.model {
                Model::Technician => self.tech_count(),
                Model::Session => self.peak_sessions(),
            };
        }
        info
    }

    /// The branding the operator saved, whether or not it's in force.
    pub fn saved_branding(&self) -> Branding {
        Branding {
            name: self.setting("brand_name").unwrap_or_default(),
            colour: self.setting("brand_colour").unwrap_or_default(),
            logo: self.setting("brand_logo").unwrap_or_default(),
            support: self.setting("brand_support").unwrap_or_default(),
        }
    }

    /// The branding in force: the saved one while the licence is paid, else
    /// Ferret Link's own (all empty).
    pub fn branding(&self) -> Branding {
        if self.licence_status().state.paid() {
            self.saved_branding()
        } else {
            Branding::default()
        }
    }

    pub fn set_branding(&self, b: &Branding) -> Result<(), String> {
        if !self.licence_status().state.paid() {
            return Err("White label branding needs a valid licence.".into());
        }
        validate_branding(b)?;
        self.set_setting("brand_name", b.name.trim());
        self.set_setting("brand_colour", &b.colour);
        self.set_setting("brand_logo", &b.logo);
        self.set_setting("brand_support", b.support.trim());
        Ok(())
    }

    pub fn set_licence(&self, text: &str) -> Result<(), String> {
        let text: String = text.split_whitespace().collect();
        if !text.is_empty() {
            let s = ferretlink_licence::status(Some(&text), console_url().as_deref(), now());
            if s.state == LState::Invalid {
                return Err(s.problem);
            }
        }
        self.set_setting("licence", &text);
        Ok(())
    }

    /// A session opened: remember the busiest moment of the day, and say so
    /// when it's over the licence (soft: the session still opens).
    pub fn session_opened(&self, who: &str, device: &str) {
        let n = self.open_sessions.fetch_add(1, Ordering::SeqCst) + 1;
        let day = now() / 86400;
        {
            let db = self.db.lock().unwrap();
            let _ = db.execute(
                "INSERT INTO session_peak(day, peak) VALUES (?1, ?2)
                 ON CONFLICT(day) DO UPDATE SET peak = MAX(peak, excluded.peak)",
                (day, n),
            );
        }
        let s = self.licence_status();
        if let (true, Some(l)) = (s.state.paid(), s.licence) {
            if l.model == Model::Session && n > l.seats {
                self.audit_as(
                    who,
                    device,
                    &format!("over the licence: {n} sessions open, licence has {}", l.seats),
                );
            }
        }
    }

    #[allow(deprecated)] // try_update needs a newer Rust than we build with
    pub fn session_closed(&self) {
        let _ = self
            .open_sessions
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(1)));
    }
}

fn validate_branding(b: &Branding) -> Result<(), String> {
    if b.name.chars().count() > 40 {
        return Err("The name can be at most 40 characters.".into());
    }
    if !b.colour.is_empty() {
        let c = b.colour.as_bytes();
        if !(c.len() == 7 && c[0] == b'#' && c[1..].iter().all(u8::is_ascii_hexdigit)) {
            return Err("The colour must look like #1a7f5a.".into());
        }
    }
    if b.support.chars().count() > 600 {
        return Err("The support text can be at most 600 characters.".into());
    }
    if !b.logo.is_empty() {
        if b.logo.len() > MAX_LOGO_LEN {
            return Err("The logo is too big (150 KB at most).".into());
        }
        let ok = ["data:image/png;base64,", "data:image/jpeg;base64,", "data:image/webp;base64,"]
            .iter()
            .any(|p| b.logo.starts_with(p));
        let body = b.logo.split(',').nth(1).unwrap_or("");
        if !ok
            || !body
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'='))
        {
            return Err("The logo must be a png, jpeg or webp image.".into());
        }
    }
    Ok(())
}

/// Public: what to show people before they sign in, and the licence text so
/// signed apps can check it themselves. Nothing secret.
pub async fn branding_json(State(st): State<Arc<AppState>>) -> Response {
    let b = st.branding();
    let status = st.licence_status();
    let body = serde_json::json!({
        "name": b.name,
        "colour": b.colour,
        "logo": b.logo,
        "support": b.support,
        "powered_by": !status.state.paid() || b.name.is_empty(),
        "licensed": status.state.paid(),
    });
    let mut r = body.to_string().into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r
}

/// `ferretlink-server licence install FILE | remove | status`
pub fn cli(args: &[String], st: &AppState) -> Option<i32> {
    if args.first().map(String::as_str) != Some("licence") {
        return None;
    }
    match args.get(1).map(String::as_str) {
        Some("install") => {
            let Some(path) = args.get(2) else {
                eprintln!("usage: ferretlink-server licence install FILE");
                return Some(2);
            };
            let text = match std::fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("can't read {path}: {e}");
                    return Some(1);
                }
            };
            match st.set_licence(&text) {
                Ok(()) => println!("Licence installed. {}", describe(st)),
                Err(e) => {
                    eprintln!("{e}");
                    return Some(1);
                }
            }
        }
        Some("remove") => {
            let _ = st.set_licence("");
            println!("Licence removed.");
        }
        Some("status") => println!("{}", describe(st)),
        _ => {
            eprintln!("usage: ferretlink-server licence install FILE | remove | status");
            return Some(2);
        }
    }
    Some(0)
}

fn describe(st: &AppState) -> String {
    let i = st.licence_info();
    if i.customer.is_empty() {
        return format!("State: {}. {}", i.state, i.problem);
    }
    format!(
        "State: {}. {} ({}), {} {}, expires {}.",
        i.state,
        i.customer,
        i.id,
        i.seats,
        if i.model == "technician" { "technicians" } else { "sessions" },
        i.expires
    )
}
