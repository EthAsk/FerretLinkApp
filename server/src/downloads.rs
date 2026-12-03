//! Client installers the server hands to signed-in technicians, from a folder
//! the operator fills (`FERRETLINK_DOWNLOAD_DIR`, default
//! /usr/share/ferretlink/downloads): the Windows package zip, the macOS
//! installer, Linux packages. Nothing in it is secret, but only technicians
//! need it, so it isn't public.

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};

use crate::auth::{error, no_store, tech_auth};
use crate::AppState;

fn dir() -> PathBuf {
    std::env::var_os("FERRETLINK_DOWNLOAD_DIR")
        .map_or_else(|| "/usr/share/ferretlink/downloads".into(), Into::into)
}

fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 120
        && !n.starts_with('.')
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

/// The technician apps (FerretLink Console) live in a folder of their own.
fn apps_dir() -> PathBuf {
    dir().join("console")
}

/// GET /tech/downloads
pub async fn list(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    list_in(st, headers, dir()).await
}

/// GET /tech/apps: the technician apps.
pub async fn apps(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    list_in(st, headers, apps_dir()).await
}

async fn list_in(st: Arc<AppState>, headers: HeaderMap, folder: PathBuf) -> Response {
    if tech_auth(&st, &headers).is_none() {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    }
    let mut files: Vec<serde_json::Value> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok()?;
            (valid_name(&name) && meta.is_file())
                .then(|| serde_json::json!({ "name": name, "size": meta.len() }))
        })
        .collect();
    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    no_store(Json(files).into_response())
}

/// GET /tech/download/:name
pub async fn get(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    get_in(st, headers, name, dir()).await
}

/// GET /tech/app/:name
pub async fn app(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    get_in(st, headers, name, apps_dir()).await
}

async fn get_in(st: Arc<AppState>, headers: HeaderMap, name: String, folder: PathBuf) -> Response {
    let Some(s) = tech_auth(&st, &headers) else {
        return error(StatusCode::UNAUTHORIZED, "Sign in first.");
    };
    if !valid_name(&name) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(file) = tokio::fs::File::open(folder.join(&name)).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Ok(meta) = file.metadata().await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !meta.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    st.audit_as(&s.username, "installers", &format!("downloaded {name}"));
    let body = Body::from_stream(read_all(file));
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(meta.len()));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// A file as a stream of chunks (no extra crate).
fn read_all(
    file: tokio::fs::File,
) -> impl futures_util::Stream<Item = Result<Vec<u8>, std::io::Error>> {
    use tokio::io::AsyncReadExt;
    futures_util::stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok(buf), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    })
}
