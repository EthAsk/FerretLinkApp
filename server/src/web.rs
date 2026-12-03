//! The web admin: the same pages as the technician app, served from the
//! binary. `bridge.js` stands in for the app's backend, talking to /tech/ws
//! with the session cookie. Remote control is handed to the app.

use axum::{
    extract::Path,
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Redirect, Response},
};

macro_rules! ui {
    ($f:literal) => {
        include_bytes!(concat!("../../viewer/ui/", $f)).as_slice()
    };
}

const FILES: &[(&str, &str, &[u8])] = &[
    ("index.html", "text/html; charset=utf-8", ui!("index.html")),
    ("style.css", "text/css; charset=utf-8", ui!("style.css")),
    ("app.js", "text/javascript; charset=utf-8", ui!("app.js")),
    ("org.js", "text/javascript; charset=utf-8", ui!("org.js")),
    (
        "tools.js",
        "text/javascript; charset=utf-8",
        ui!("tools.js"),
    ),
    (
        "files.js",
        "text/javascript; charset=utf-8",
        ui!("files.js"),
    ),
    (
        "admin.js",
        "text/javascript; charset=utf-8",
        ui!("admin.js"),
    ),
    (
        "signin.js",
        "text/javascript; charset=utf-8",
        ui!("signin.js"),
    ),
    (
        "passkeys.js",
        "text/javascript; charset=utf-8",
        ui!("passkeys.js"),
    ),
    (
        "licence.js",
        "text/javascript; charset=utf-8",
        ui!("licence.js"),
    ),
    (
        "onetime.js",
        "text/javascript; charset=utf-8",
        ui!("onetime.js"),
    ),
    (
        "downloads.js",
        "text/javascript; charset=utf-8",
        ui!("downloads.js"),
    ),
    (
        "bridge.js",
        "text/javascript; charset=utf-8",
        ui!("bridge.js"),
    ),
    ("logo.png", "image/png", ui!("logo.png")),
];

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'";

fn serve(name: &str) -> Response {
    let Some((_, mime, body)) = FILES.iter().find(|(n, _, _)| *n == name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut r = (*body).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    r
}

pub async fn home() -> Redirect {
    Redirect::permanent("/admin/")
}

pub async fn index(axum::extract::State(st): axum::extract::State<std::sync::Arc<crate::AppState>>) -> Response {
    // A brand-new server has no accounts: go and create the first one.
    if !st.has_techs() {
        return Redirect::temporary("/first-run").into_response();
    }
    serve("index.html")
}

pub async fn file(Path(name): Path<String>) -> Response {
    serve(&name)
}
