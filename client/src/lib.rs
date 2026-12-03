//! Shared client plumbing for the agent and test tools.

use tokio::net::TcpStream;
use tokio_tungstenite::{
    tungstenite::client::IntoClientRequest, Connector, MaybeTlsStream, WebSocketStream,
};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub type Error = Box<dyn std::error::Error + Send + Sync>;

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

/// Connect to the server with a bearer token.
///
/// - Refuses plain `ws://` to anything but loopback (override with
///   `FERRETLINK_ALLOW_INSECURE=1`, for development only).
/// - `FERRETLINK_CA_FILE` adds a trusted root (PEM), used for the server's private CA.
pub async fn connect(url: &str, token: &str) -> Result<Ws, Error> {
    connect_with(url, token, &[]).await
}

/// Like [`connect`], with extra request headers.
pub async fn connect_with(
    url: &str,
    token: &str,
    extra: &[(&'static str, String)],
) -> Result<Ws, Error> {
    let mut req = url.into_client_request()?;
    let uri = req.uri().clone();
    let host = uri.host().unwrap_or("");
    let insecure_ok =
        is_loopback(host) || std::env::var("FERRETLINK_ALLOW_INSECURE").as_deref() == Ok("1");
    if uri.scheme_str() != Some("wss") && !insecure_ok {
        return Err("refusing unencrypted ws:// to a remote host; use wss://".into());
    }
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse()?);
    for (k, v) in extra {
        req.headers_mut().insert(*k, v.parse()?);
    }

    let connector = tls_connector()?.map(Connector::NativeTls);
    let (ws, _) =
        tokio_tungstenite::connect_async_tls_with_config(req, None, false, connector).await?;
    Ok(ws)
}

static CA_FILE: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Trust this root certificate (PEM file) for the server, instead of
/// `FERRETLINK_CA_FILE`. The technician app sets it from its settings.
pub fn set_ca_file(path: Option<String>) {
    *CA_FILE.write().unwrap() = path.filter(|p| !p.trim().is_empty());
}

fn ca_file() -> Option<String> {
    CA_FILE
        .read()
        .unwrap()
        .clone()
        .or_else(|| std::env::var("FERRETLINK_CA_FILE").ok())
}

/// A TLS connector trusting the configured private CA, or `None` for the
/// system's trusted roots only.
fn tls_connector() -> Result<Option<native_tls::TlsConnector>, Error> {
    let Some(path) = ca_file() else {
        return Ok(None);
    };
    let pem =
        std::fs::read(&path).map_err(|e| format!("can't read the certificate {path}: {e}"))?;
    let cert = native_tls::Certificate::from_pem(&pem)?;
    Ok(Some(
        native_tls::TlsConnector::builder()
            .add_root_certificate(cert)
            .build()?,
    ))
}

/// Whether a connection failed because the server refused the credentials.
pub fn is_unauthorised(e: &Error) -> bool {
    use tokio_tungstenite::tungstenite::Error as WsError;
    matches!(
        e.downcast_ref::<WsError>(),
        Some(WsError::Http(r)) if r.status() == 401
    )
}

/// POST a JSON body to the server (`url` is http(s)://host[:port]/path) and
/// return the status code and response body. Same TLS rules as [`connect`].
pub async fn post_json(
    url: &str,
    body: &str,
    bearer: Option<&str>,
) -> Result<(u16, String), Error> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let uri: tokio_tungstenite::tungstenite::http::Uri = url.parse()?;
    let host = uri
        .host()
        .ok_or("no host in the server address")?
        .to_string();
    let tls = match uri.scheme_str() {
        Some("https") => true,
        Some("http")
            if is_loopback(&host)
                || std::env::var("FERRETLINK_ALLOW_INSECURE").as_deref() == Ok("1") =>
        {
            false
        }
        _ => return Err("refusing unencrypted http:// to a remote host; use https://".into()),
    };
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    let path = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let host_hdr = match uri.port_u16() {
        Some(p) => format!("{host}:{p}"),
        None => host.clone(),
    };
    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_hdr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    if let Some(t) = bearer {
        req.push_str(&format!("Authorization: Bearer {t}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let tcp = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        TcpStream::connect((host.trim_matches(|c| c == '[' || c == ']'), port)),
    )
    .await
    .map_err(|_| "the server didn't answer")??;
    let mut raw = Vec::new();
    let io = async {
        if tls {
            let connector = match tls_connector()? {
                Some(c) => c,
                None => native_tls::TlsConnector::new()?,
            };
            let mut s = tokio_native_tls::TlsConnector::from(connector)
                .connect(host.trim_matches(|c| c == '[' || c == ']'), tcp)
                .await?;
            s.write_all(req.as_bytes()).await?;
            s.take(1 << 20).read_to_end(&mut raw).await?;
        } else {
            let mut s = tcp;
            s.write_all(req.as_bytes()).await?;
            s.take(1 << 20).read_to_end(&mut raw).await?;
        }
        Ok::<(), Error>(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), io)
        .await
        .map_err(|_| "the server took too long to answer")??;
    let text = String::from_utf8_lossy(&raw);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or("bad reply from the server")?;
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("bad reply from the server")?;
    Ok((status, body.to_string()))
}

pub use tokio_tungstenite::tungstenite::Message;

/// This device's identity, issued by the server at enrolment.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Credentials {
    pub device_id: String,
    pub secret: String,
}

/// Where credentials are kept: `FERRETLINK_CREDENTIALS_FILE`, or
/// `~/.ferretlink/credentials.json` (readable by this user only on macOS/Linux).
pub fn credentials_path() -> std::path::PathBuf {
    use std::path::PathBuf;
    std::env::var("FERRETLINK_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let home = std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .unwrap_or_else(|_| ".".into());
            PathBuf::from(home)
                .join(".ferretlink")
                .join("credentials.json")
        })
}

pub fn load_credentials() -> Option<Credentials> {
    let text = std::fs::read_to_string(credentials_path()).ok()?;
    let c: Credentials = serde_json::from_str(&text).ok()?;
    (ferretlink_proto::valid_device_id(&c.device_id) && !c.secret.is_empty()).then_some(c)
}

pub fn save_credentials(c: &Credentials) -> std::io::Result<()> {
    use std::io::Write;
    let path = credentials_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&path)?;
    f.write_all(serde_json::to_string(c)?.as_bytes())
}

pub fn forget_credentials() {
    let _ = std::fs::remove_file(credentials_path());
}

/// Signed builds (made with `FERRETLINK_SIGNED_BUILD=1`) only enrol with a
/// server that holds a valid licence. Unsigned builds work with any server.
pub fn licensed_only() -> bool {
    option_env!("FERRETLINK_SIGNED_BUILD").is_some_and(|v| v == "1")
}

pub const LICENCE_REFUSED: &str = "This server doesn't have a valid FerretLink licence, which the signed FerretLink app needs. Ask your IT support, or use the free build.";

/// Enrol this device with a site's enrolment key. Returns (and saves) its credentials.
pub async fn enrol(agent_ws_url: &str, key: &str) -> Result<Credentials, Error> {
    let key: String = key
        .trim()
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(64)
        .collect();
    if key.is_empty() {
        return Err("Enter the enrolment key from your IT support.".into());
    }
    enrol_with(agent_ws_url, "/agent/enrol", "x-ferretlink-enrol", key, "That enrolment key isn't valid. It may have expired or been used up.").await
}

/// Trade a one-time support code for temporary credentials (saved like any others).
pub async fn redeem(agent_ws_url: &str, code: &str) -> Result<Credentials, Error> {
    let code: String = code.chars().filter(char::is_ascii_digit).take(6).collect();
    if code.len() != 6 {
        return Err("The support code is 6 digits.".into());
    }
    enrol_with(agent_ws_url, "/agent/redeem", "x-ferretlink-code", code, "That support code isn't valid. It may have been used or expired. Ask your technician for a new one.").await
}

async fn enrol_with(
    agent_ws_url: &str,
    path: &str,
    key_header: &'static str,
    key: String,
    refused: &str,
) -> Result<Credentials, Error> {
    let url = agent_ws_url.replace("/agent/ws", path);
    let mut headers = vec![
        (key_header, key),
        ("x-ferretlink-hostname", hostname()),
        ("x-ferretlink-os", std::env::consts::OS.to_string()),
    ];
    if licensed_only() {
        headers.push(("x-ferretlink-licensed-only", "1".into()));
    }
    let mut ws = connect_with(&url, "", &headers).await.map_err(|e| {
        if e.to_string().contains("401") {
            Error::from(refused)
        } else if e.to_string().contains("402") {
            Error::from(LICENCE_REFUSED)
        } else if e.to_string().contains("429") {
            Error::from("Too many wrong tries. Wait a few minutes.")
        } else {
            let host = url
                .split("://")
                .nth(1)
                .and_then(|r| r.split('/').next())
                .unwrap_or(&url)
                .to_string();
            Error::from(format!("Can't reach the FerretLink server ({host}): {e}"))
        }
    })?;
    use futures_util::StreamExt as _;
    let mut licence: Option<String> = None;
    while let Some(m) = ws.next().await {
        if let Message::Text(t) = m? {
            match serde_json::from_str(&t) {
                Ok(ferretlink_proto::Msg::Licence { text }) => licence = Some(text),
                Ok(ferretlink_proto::Msg::Enrolled { device_id, secret }) => {
                    // Signed apps check the licence themselves; a server can't just claim one.
                    if licensed_only() {
                        let status = ferretlink_licence::status(
                            licence.as_deref(),
                            Some(&url),
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs() as i64)
                                .unwrap_or(0),
                        );
                        if !status.state.paid() {
                            return Err(LICENCE_REFUSED.into());
                        }
                    }
                    let c = Credentials { device_id, secret };
                    save_credentials(&c)?;
                    return Ok(c);
                }
                _ => {}
            }
        }
    }
    Err("The server closed the connection during enrolment.".into())
}

/// Connect as an enrolled device.
pub async fn connect_device(url: &str, c: &Credentials) -> Result<Ws, Error> {
    connect_with(url, &c.secret, &[(HDR_DEVICE, c.device_id.clone())]).await
}

pub fn hostname() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

// ---------------------------------------------------------------------------
// TCP tunnels (RDP / VNC) carried over WebSocket binary frames.

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub const HDR_DEVICE: &str = "x-ferretlink-device";
pub const HDR_TUNNEL: &str = "x-ferretlink-tunnel";
pub const HDR_PORT: &str = "x-ferretlink-port";
/// Native sessions: the Windows session to show (terminal servers).
pub const HDR_SESSION: &str = "x-ferretlink-session";
pub const HDR_ERROR: &str = "x-ferretlink-error";

/// Ports the agent will tunnel to on 127.0.0.1. Override with
/// `FERRETLINK_TUNNEL_PORTS=3389,5900`.
pub fn allowed_ports() -> Vec<u16> {
    std::env::var("FERRETLINK_TUNNEL_PORTS")
        .ok()
        .map(|v| v.split(',').filter_map(|p| p.trim().parse().ok()).collect())
        .unwrap_or_else(|| ferretlink_proto::DEFAULT_TUNNEL_PORTS.to_vec())
}

/// Copy bytes between a WebSocket and a TCP stream until either side closes.
pub async fn pipe(ws: Ws, tcp: TcpStream) {
    pipe_io(ws, tcp).await
}

/// Copy bytes between a WebSocket and any byte stream until either side closes.
pub async fn pipe_io<S>(ws: Ws, io: S)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite,
{
    let (mut wtx, mut wrx) = ws.split();
    let (mut tr, mut tw) = tokio::io::split(io);
    let up = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match tr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if wtx.send(Message::Binary(buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }
        }
    };
    let down = async {
        while let Some(Ok(m)) = wrx.next().await {
            match m {
                Message::Binary(b) => {
                    if tw.write_all(&b).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = up => {}
        _ = down => {}
    }
}

/// Agent side: connect to 127.0.0.1:`port` and join the tunnel the server asked for.
pub async fn agent_tunnel(
    agent_ws_url: &str,
    token: &str,
    device_id: &str,
    tunnel_id: &str,
    port: u16,
) -> Result<(), Error> {
    let url = agent_ws_url.replace("/agent/ws", "/agent/tunnel");
    let ids = [
        (HDR_DEVICE, device_id.to_string()),
        (HDR_TUNNEL, tunnel_id.to_string()),
    ];
    let local = if allowed_ports().contains(&port) {
        TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| match (port, e.kind()) {
                (5900, std::io::ErrorKind::ConnectionRefused) => {
                    "no VNC server is running on this computer".to_string()
                }
                (3389, std::io::ErrorKind::ConnectionRefused) => {
                    "Remote Desktop is turned off on this computer".to_string()
                }
                _ => format!("couldn't reach port {port}: {e}"),
            })
    } else {
        Err(format!("port {port} isn't allowed for remote sessions"))
    };
    match local {
        Ok(tcp) => {
            let ws = connect_with(&url, token, &ids).await?;
            pipe(ws, tcp).await;
            Ok(())
        }
        Err(reason) => {
            // Tell the server straight away so the technician isn't left waiting.
            agent_tunnel_refuse(agent_ws_url, token, device_id, tunnel_id, &reason).await;
            Err(reason.into())
        }
    }
}

/// Agent side: join tunnel `tunnel_id` and return the socket, for sessions the
/// agent serves itself (screen sharing).
pub async fn agent_tunnel_join(
    agent_ws_url: &str,
    token: &str,
    device_id: &str,
    tunnel_id: &str,
) -> Result<Ws, Error> {
    let url = agent_ws_url.replace("/agent/ws", "/agent/tunnel");
    let ids = [
        (HDR_DEVICE, device_id.to_string()),
        (HDR_TUNNEL, tunnel_id.to_string()),
    ];
    connect_with(&url, token, &ids).await
}

pub const HDR_RUN: &str = "x-ferretlink-run";

/// Agent side: download the toolbox file for run `run_id` (`size` bytes).
pub async fn fetch_tool(
    agent_ws_url: &str,
    token: &str,
    device_id: &str,
    run_id: &str,
    size: u64,
) -> Result<Vec<u8>, Error> {
    use futures_util::StreamExt;
    let url = agent_ws_url.replace("/agent/ws", "/agent/tool");
    let headers = [
        (HDR_DEVICE, device_id.to_string()),
        (HDR_RUN, run_id.to_string()),
    ];
    let mut ws = connect_with(&url, token, &headers).await?;
    let mut data = Vec::with_capacity(size.min(ferretlink_proto::MAX_TOOL_SIZE) as usize);
    while let Some(m) = ws.next().await {
        match m? {
            Message::Binary(b) => {
                if data.len() as u64 + b.len() as u64 > size {
                    return Err("the server sent more than expected".into());
                }
                data.extend_from_slice(&b);
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    if data.len() as u64 != size {
        return Err("the download was incomplete".into());
    }
    Ok(data)
}

/// Technician side: add a file to the toolbox. Returns the server's reply
/// (`Tools` on success, `Error` otherwise).
pub async fn upload_tool(
    tech_ws_url: &str,
    token: &str,
    meta: &ferretlink_proto::ToolUpload,
    data: &[u8],
) -> Result<ferretlink_proto::Msg, Error> {
    use futures_util::{SinkExt, StreamExt};
    let url = tech_ws_url.replace("/tech/ws", "/tech/tool");
    let mut ws = connect_with(&url, token, &[]).await?;
    ws.send(Message::Text(serde_json::to_string(meta)?)).await?;
    for chunk in data.chunks(256 * 1024) {
        ws.send(Message::Binary(chunk.to_vec())).await?;
    }
    while let Some(m) = ws.next().await {
        if let Message::Text(t) = m? {
            return Ok(serde_json::from_str(&t)?);
        }
    }
    Err("the server closed the upload without a reply".into())
}

/// Agent side: decline tunnel `tunnel_id`, giving the technician a reason.
pub async fn agent_tunnel_refuse(
    agent_ws_url: &str,
    token: &str,
    device_id: &str,
    tunnel_id: &str,
    reason: &str,
) {
    let url = agent_ws_url.replace("/agent/ws", "/agent/tunnel");
    let safe: String = reason
        .chars()
        .filter(|c| c.is_ascii() && !c.is_ascii_control())
        .take(200)
        .collect();
    let headers = [
        (HDR_DEVICE, device_id.to_string()),
        (HDR_TUNNEL, tunnel_id.to_string()),
        (HDR_ERROR, safe),
    ];
    let _ = connect_with(&url, token, &headers).await;
}

/// Technician side: listen on 127.0.0.1 (random port) and tunnel one local
/// connection to `port` on the device. The listener closes as soon as that
/// connection arrives, so no other local process can use it afterwards.
/// Aborting the returned task ends the tunnel. Returns the local port.
pub async fn serve_local_tunnel(
    tech_ws_url: &str,
    token: &str,
    device_id: &str,
    port: u16,
) -> Result<(u16, tokio::task::JoinHandle<()>), Error> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let local = listener.local_addr()?.port();
    let url = tech_ws_url.replace("/tech/ws", "/tech/tunnel");
    let token = token.to_string();
    let device = device_id.to_string();
    let handle = tokio::spawn(async move {
        let Ok((tcp, _)) = listener.accept().await else {
            return;
        };
        drop(listener);
        let headers = [(HDR_DEVICE, device), (HDR_PORT, port.to_string())];
        match connect_with(&url, &token, &headers).await {
            Ok(ws) => pipe(ws, tcp).await,
            Err(e) => eprintln!("tunnel failed: {e}"),
        }
    });
    Ok((local, handle))
}

// ---------------------------------------------------------------------------
// HTTPS downloads and signed updates

/// GET a URL (https, or http to loopback) and return the status and body,
/// at most `max` bytes. Trusts the configured private CA like the rest.
pub async fn http_get(url: &str, max: u64) -> Result<(u16, Vec<u8>), Error> {
    let url = url.to_string();
    let ca = tls_connector()?;
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let host = url
            .split("://")
            .nth(1)
            .and_then(|r| r.split(['/', ':']).next())
            .unwrap_or("");
        if !url.starts_with("https://")
            && !(url.starts_with("http://")
                && (is_loopback(host)
                    || std::env::var("FERRETLINK_ALLOW_INSECURE").as_deref() == Ok("1")))
        {
            return Err(Error::from("refusing unencrypted http:// to a remote host"));
        }
        let mut b = ureq::AgentBuilder::new().timeout(std::time::Duration::from_secs(120));
        if let Some(c) = ca {
            b = b.tls_connector(std::sync::Arc::new(c));
        }
        let resp = match b.build().get(&url).call() {
            Ok(r) => r,
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(Error::from(e.to_string())),
        };
        let status = resp.status();
        let mut body = Vec::new();
        resp.into_reader().take(max + 1).read_to_end(&mut body)?;
        if body.len() as u64 > max {
            return Err(Error::from("the download is bigger than allowed"));
        }
        Ok((status, body))
    })
    .await?
}

/// Signed updates for the paid edition.
pub mod update {
    use super::{http_get, Error};
    use ferretlink_licence::{newer, parse_manifest, sha256_hex, Artifact};

    /// Where manifests are published unless the service is told otherwise.
    pub const DEFAULT_URL: &str = "https://ferretlink.com/updates/stable.json";

    /// `linux-x86_64`, `macos-aarch64`, `windows-x86_64`...
    pub fn platform() -> String {
        format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    }

    /// The newer build of `kind` for this platform, if the signed manifest at
    /// `manifest_url` lists one. Returns its version too.
    pub async fn check(
        manifest_url: &str,
        current: &str,
        kind: &str,
    ) -> Result<Option<(String, Artifact)>, Error> {
        let (status, body) = http_get(manifest_url, 256 * 1024).await?;
        if status != 200 {
            return Err(format!("the update list isn't available (HTTP {status})").into());
        }
        let m = parse_manifest(&String::from_utf8_lossy(&body))?;
        if !newer(&m.version, current) {
            return Ok(None);
        }
        let plat = platform();
        Ok(m.artifacts
            .into_iter()
            .find(|a| a.platform == plat && a.kind == kind)
            .map(|a| (m.version, a)))
    }

    /// Download an artifact and check its size and SHA-256 against the signed
    /// manifest. Returns the bytes; nothing is written to disk here.
    pub async fn download(a: &Artifact) -> Result<Vec<u8>, Error> {
        if !a.url.starts_with("https://") && !a.url.starts_with("http://127.0.0.1") {
            return Err("updates must come over https".into());
        }
        let (status, body) = http_get(&a.url, a.size.min(512 * 1024 * 1024)).await?;
        if status != 200 {
            return Err(format!("the download failed (HTTP {status})").into());
        }
        if body.len() as u64 != a.size || sha256_hex(&body) != a.sha256 {
            return Err("the download doesn't match the signed update list; not installing it".into());
        }
        Ok(body)
    }
}
