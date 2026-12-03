//! First-run set-up: a fresh server has no technicians, so /admin/ sends you
//! to a page that creates the first administrator. Anyone who can reach a
//! fresh server could otherwise claim it, so it needs a token that only
//! someone with access to the server itself can read: it's printed to the
//! log when the server starts and written (owner-only) next to the database.
//! Once there is an account the page and token are gone.

use std::{path::PathBuf, sync::Arc};

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    Json,
};

use crate::auth::{client_ip, error, no_store};
use crate::{ct_eq, AppState};

fn token_path() -> PathBuf {
    let db = std::env::var("FERRETLINK_DB").unwrap_or_else(|_| "ferretlink.db".into());
    PathBuf::from(db).with_file_name("first-run-token")
}

impl AppState {
    pub fn has_techs(&self) -> bool {
        self.db
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM tech", (), |r| r.get::<_, i64>(0))
            .unwrap_or(1)
            > 0
    }
}

/// Make sure a token exists while there are no accounts, and print where it is.
pub fn prepare(st: &AppState) {
    let path = token_path();
    if st.has_techs() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let token = match std::fs::read_to_string(&path) {
        Ok(t) if t.trim().len() >= 20 => t.trim().to_string(),
        _ => {
            let mut b = [0u8; 15];
            getrandom::getrandom(&mut b).expect("system random number generator");
            let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            match std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)
                .and_then(|mut f| f.write_all(t.as_bytes()))
            {
                Ok(()) => t,
                Err(e) => {
                    eprintln!("can't write {}: {e}. Create the first account with: ferretlink-server add-tech NAME --admin", path.display());
                    return;
                }
            }
        }
    };
    eprintln!("No accounts yet. To create the first administrator, open /first-run on this server and enter this setup token:\n  {token}\n(also in {})", path.display());
}

fn page(body: &'static [u8], mime: &'static str) -> Response {
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, mime.parse().unwrap());
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
            .parse()
            .unwrap(),
    );
    h.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    h.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    h.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    r
}

/// GET /first-run
pub async fn page_html(State(st): State<Arc<AppState>>) -> Response {
    if st.has_techs() {
        return Redirect::temporary("/admin/").into_response();
    }
    page(include_bytes!("../support/first-run.html"), "text/html; charset=utf-8")
}

pub async fn page_js() -> Response {
    page(include_bytes!("../support/first-run.js"), "text/javascript; charset=utf-8")
}

#[derive(serde::Deserialize)]
pub struct Request {
    token: String,
    username: String,
}

/// POST /first-run
pub async fn create(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Response {
    let ip = client_ip(&headers);
    if st.throttle.blocked(&ip) {
        return error(StatusCode::TOO_MANY_REQUESTS, "Too many wrong tries from here. Wait a few minutes.");
    }
    if st.has_techs() {
        return error(StatusCode::GONE, "This server already has accounts. Sign in instead.");
    }
    let expected = std::fs::read_to_string(token_path()).unwrap_or_default();
    let expected = expected.trim();
    if expected.len() < 20 || !ct_eq(req.token.trim().as_bytes(), expected.as_bytes()) {
        st.throttle.fail(&ip);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        return error(StatusCode::BAD_REQUEST, "That setup token isn't right. It's in the server's log and in the first-run-token file.");
    }
    match st.create_tech(&req.username, true, false) {
        Ok((code, expires, _)) => {
            let _ = std::fs::remove_file(token_path());
            st.audit_as(req.username.trim(), "sign-in", &format!("first administrator created from {ip}"));
            no_store(Json(serde_json::json!({ "code": code, "expires": expires })).into_response())
        }
        Err(e) => error(StatusCode::BAD_REQUEST, &e),
    }
}
