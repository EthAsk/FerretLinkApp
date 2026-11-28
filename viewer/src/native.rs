//! Native remote access, technician side. The session is end-to-end
//! encrypted between this app and the device: the server only relays sealed
//! messages. The device proves who it is with its identity key, which is
//! pinned here the first time (and must match what the server has on record)
//! and checked every time after.
//!
//! Video arrives as H.264 for the window to decode (WebCodecs); input goes
//! back as pointer masks and keysyms, like VNC.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferretlink_client::{Message, HDR_DEVICE, HDR_PORT, HDR_SESSION};
use ferretlink_native::msg::{ToApp, ToDevice, MAX_CLIPBOARD, QUALITY_HIGH};
use ferretlink_native::{fingerprint, from_hex, hex, AppHello};
use ferretlink_proto::{valid_device_id, NATIVE_BACKSTAGE_PORT, NATIVE_PORT};
use futures_util::{SinkExt, StreamExt};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager};

use crate::Config;

/// What a native window sends to its session.
pub enum NativeIn {
    Input(ferretlink_remote::Input),
    Keyframe,
    SelectScreen(u8),
    /// Shell sessions (macOS backstage): typed text and terminal size.
    TermInput(Vec<u8>),
    TermSize(u16, u16),
    Quality(u8),
    SetClipboard(String),
    GetClipboard,
}

/// Live native sessions, keyed by window label.
pub struct NativeSessions(pub Mutex<HashMap<String, tokio::sync::mpsc::UnboundedSender<NativeIn>>>);

fn trusted_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|d| d.join("trusted_devices.json"))
}

/// Pinned identity keys: device id → hex key.
fn trusted(app: &AppHandle) -> HashMap<String, String> {
    trusted_path(app)
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_trusted(app: &AppHandle, map: &HashMap<String, String>) -> Result<(), String> {
    let p = trusted_path(app).ok_or("no settings folder")?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let j = serde_json::to_vec_pretty(map).map_err(|e| e.to_string())?;
    std::fs::write(p, j).map_err(|e| e.to_string())
}

/// Forget a device's pinned key (after it was reinstalled, say). The next
/// session pins whatever the server has on record.
#[tauri::command]
pub fn native_forget_key(app: AppHandle, device_id: String) -> Result<(), String> {
    let mut map = trusted(&app);
    map.remove(&device_id);
    save_trusted(&app, &map)
}

/// Fingerprints of the pinned key and of the server's record (`identity`).
#[tauri::command]
pub fn native_trusted(app: AppHandle, device_id: String, identity: String) -> serde_json::Value {
    let fp = |h: &str| from_hex(h).map(|k| fingerprint(&k));
    serde_json::json!({
        "trusted": trusted(&app).get(&device_id).and_then(|h| fp(h)),
        "record": fp(&identity),
    })
}

/// Check the key the device proved against the pinned one and the server's
/// record; pin it the first time.
fn check_key(
    app: &AppHandle,
    device_id: &str,
    proved: &[u8; 32],
    on_record: &str,
) -> Result<(), String> {
    let proved_hex = hex(proved);
    let mut map = trusted(app);
    if let Some(pinned) = map.get(device_id) {
        if *pinned != proved_hex {
            return Err(format!(
                "This computer's identity key isn't the one this app trusted before \
                 ({} now, {} before). If it was reinstalled, reset its key in Manage; \
                 otherwise don't connect.",
                fingerprint(proved),
                from_hex(pinned).map(|k| fingerprint(&k)).unwrap_or_default()
            ));
        }
        return Ok(());
    }
    if on_record.is_empty() {
        return Err(
            "The server has no identity key on record for this computer yet. Try again \
             once it has reconnected."
                .into(),
        );
    }
    if !on_record.eq_ignore_ascii_case(&proved_hex) {
        return Err(format!(
            "This computer's identity key ({}) doesn't match the one the server has on \
             record. Don't connect; check the device.",
            fingerprint(proved)
        ));
    }
    map.insert(device_id.to_string(), proved_hex);
    save_trusted(app, &map)
}

fn json(ch: &Channel<InvokeResponseBody>, v: serde_json::Value) {
    let _ = ch.send(InvokeResponseBody::Json(v.to_string()));
}

/// Start a native session for the calling window. `identity` is the key the
/// server has on record for the device (from the device list).
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn native_connect(
    window: tauri::WebviewWindow,
    cfg: tauri::State<'_, Config>,
    sessions: tauri::State<'_, NativeSessions>,
    device_id: String,
    backstage: bool,
    identity: String,
    screen: Option<u8>,
    session: Option<u32>,
    on_event: Channel<InvokeResponseBody>,
) -> Result<(), String> {
    if !valid_device_id(&device_id) {
        return Err("Invalid device".into());
    }
    let app = window.app_handle().clone();
    let token = cfg.token()?;
    let url = cfg.url().replace("/tech/ws", "/tech/tunnel");
    let port = if backstage {
        NATIVE_BACKSTAGE_PORT
    } else {
        NATIVE_PORT
    };
    let mut headers = vec![
        (HDR_DEVICE, device_id.clone()),
        (HDR_PORT, port.to_string()),
    ];
    if let Some(n) = session.filter(|_| !backstage) {
        headers.push((HDR_SESSION, n.to_string()));
    }
    let mut ws = ferretlink_client::connect_with(&url, &token, &headers)
        .await
        .map_err(|e| e.to_string())?;

    // Handshake. The device only answers once the session is allowed, so
    // this waits as long as the server does for that.
    let hello = AppHello::new();
    ws.send(Message::Binary(hello.message().to_vec()))
        .await
        .map_err(|e| e.to_string())?;
    let reply = loop {
        match tokio::time::timeout(Duration::from_secs(90), ws.next()).await {
            Err(_) => return Err("The computer didn't answer.".into()),
            Ok(None) => return Err("The connection closed.".into()),
            Ok(Some(Err(e))) => return Err(e.to_string()),
            Ok(Some(Ok(Message::Binary(b)))) => break b,
            Ok(Some(Ok(Message::Close(f)))) => {
                let r = f.map(|f| f.reason.to_string()).unwrap_or_default();
                return Err(if r.is_empty() {
                    "The session didn't start.".into()
                } else {
                    r
                });
            }
            Ok(Some(Ok(_))) => {}
        }
    };
    let (session, device_key) = hello.finish(&reply)?;
    if let Err(e) = check_key(&app, &device_id, &device_key, &identity) {
        let _ = ws.close(None).await;
        return Err(e);
    }
    let fp = fingerprint(&device_key);
    json(
        &on_event,
        serde_json::json!({ "type": "native_ready", "fingerprint": fp }),
    );
    let (mut sealer, mut opener) = session.split();
    let (mut wtx, mut wrx) = ws.split();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<NativeIn>();
    if let Some(i) = screen {
        let _ = tx.send(NativeIn::SelectScreen(i));
    }
    let label = window.label().to_string();
    sessions.0.lock().unwrap().insert(label.clone(), tx);

    // The device's clipboard is only accepted when the technician just asked
    // for it, so it can't overwrite this computer's clipboard on its own.
    let wanted_clipboard = Arc::new(AtomicBool::new(false));

    let ch = on_event.clone();
    tokio::spawn(async move {
        // Device → window.
        let down = async {
            while let Some(m) = wrx.next().await {
                let b = match m.map_err(|e| e.to_string())? {
                    Message::Binary(b) => b,
                    Message::Close(_) => break,
                    _ => continue,
                };
                let plain = opener.open(&b)?;
                match ToApp::decode(&plain) {
                    Some(ToApp::Init {
                        width,
                        height,
                        codec,
                    }) => json(
                        &ch,
                        serde_json::json!({
                            "type": "native_init", "width": width, "height": height,
                            "codec": codec, "fingerprint": fp,
                        }),
                    ),
                    Some(ToApp::Video { key, ts, data }) => {
                        // [key u8][ts u64 LE][H.264]
                        let mut buf = Vec::with_capacity(9 + data.len());
                        buf.push(u8::from(key));
                        buf.extend_from_slice(&ts.to_le_bytes());
                        buf.extend_from_slice(&data);
                        let _ = ch.send(InvokeResponseBody::Raw(buf));
                    }
                    Some(ToApp::Notice(t)) => {
                        json(&ch, serde_json::json!({ "type": "notice", "text": t }))
                    }
                    Some(ToApp::Screens { current, list }) => json(
                        &ch,
                        serde_json::json!({ "type": "screens", "current": current, "list": list }),
                    ),
                    Some(ToApp::Sessions { current, list }) => json(
                        &ch,
                        serde_json::json!({ "type": "sessions", "current": current, "list": list }),
                    ),
                    Some(ToApp::Term(data)) => {
                        // [2][terminal output] (video starts with 0 or 1)
                        let mut buf = Vec::with_capacity(1 + data.len());
                        buf.push(2);
                        buf.extend_from_slice(&data);
                        let _ = ch.send(InvokeResponseBody::Raw(buf));
                    }
                    Some(ToApp::Clipboard(text)) => {
                        if wanted_clipboard.swap(false, Ordering::SeqCst) {
                            let note = match set_local_clipboard(text) {
                                Ok(()) => "The computer's clipboard is copied to yours.".into(),
                                Err(e) => format!("Couldn't set your clipboard: {e}"),
                            };
                            json(&ch, serde_json::json!({ "type": "notice", "text": note }));
                        }
                    }
                    Some(ToApp::Stopped) => json(&ch, serde_json::json!({ "type": "stopped" })),
                    None => {}
                }
            }
            Ok::<(), String>(())
        };
        // Window → device.
        let up = async {
            use ferretlink_remote::Input;
            let (mut buttons, mut pos) = (0u8, (0u16, 0u16));
            while let Some(i) = rx.recv().await {
                let mut out = Vec::new();
                match i {
                    NativeIn::Keyframe => out.push(ToDevice::Keyframe),
                    NativeIn::SelectScreen(i) => out.push(ToDevice::SelectScreen(i)),
                    NativeIn::TermInput(b) => out.push(ToDevice::TermInput(b)),
                    NativeIn::TermSize(cols, rows) => out.push(ToDevice::TermSize { cols, rows }),
                    NativeIn::Quality(q) => out.push(ToDevice::Quality(q)),
                    NativeIn::SetClipboard(t) => out.push(ToDevice::SetClipboard(t)),
                    NativeIn::GetClipboard => {
                        wanted_clipboard.store(true, Ordering::SeqCst);
                        out.push(ToDevice::GetClipboard);
                    }
                    NativeIn::Input(Input::Disconnect) => break,
                    NativeIn::Input(Input::MouseMove { x, y }) => {
                        pos = (x, y);
                        out.push(ToDevice::Pointer {
                            mask: buttons,
                            x,
                            y,
                        });
                    }
                    NativeIn::Input(Input::MouseButton { button, down }) => {
                        let bit = match button {
                            0 => 1,
                            1 => 2,
                            2 => 4,
                            _ => 0,
                        };
                        if down {
                            buttons |= bit;
                        } else {
                            buttons &= !bit;
                        }
                        out.push(ToDevice::Pointer {
                            mask: buttons,
                            x: pos.0,
                            y: pos.1,
                        });
                    }
                    NativeIn::Input(Input::Wheel { vertical, units }) => {
                        let bit = match (vertical, units > 0) {
                            (true, true) => 8,
                            (true, false) => 16,
                            (false, false) => 32,
                            (false, true) => 64,
                        };
                        for _ in 0..(units.unsigned_abs() / 40).clamp(1, 5) {
                            for mask in [buttons | bit, buttons] {
                                out.push(ToDevice::Pointer {
                                    mask,
                                    x: pos.0,
                                    y: pos.1,
                                });
                            }
                        }
                    }
                    NativeIn::Input(Input::Key { keysym, down, .. }) => {
                        if keysym != 0 {
                            out.push(ToDevice::Key { down, keysym });
                        }
                    }
                    NativeIn::Input(Input::ReleaseAll) => {
                        buttons = 0;
                        out.push(ToDevice::Pointer {
                            mask: 0,
                            x: pos.0,
                            y: pos.1,
                        });
                    }
                }
                for m in out {
                    wtx.send(Message::Binary(sealer.seal(&m.encode())))
                        .await
                        .map_err(|e| e.to_string())?;
                }
            }
            let _ = wtx.close().await;
            Ok::<(), String>(())
        };
        let result = tokio::select! {
            r = down => r,
            r = up => r,
        };
        if let Some(s) = app.try_state::<NativeSessions>() {
            s.0.lock().unwrap().remove(&label);
        }
        let reason = match result {
            Ok(()) => "Disconnected.".to_string(),
            Err(e) => e,
        };
        json(
            &on_event,
            serde_json::json!({ "type": "closed", "reason": reason }),
        );
    });
    Ok(())
}

/// Show another of the device's displays in this window.
#[tauri::command]
pub fn native_select_screen(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
    index: u8,
) {
    if let Some(tx) = sessions.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(NativeIn::SelectScreen(index));
    }
}

/// Typed into a shell session's terminal.
#[tauri::command]
pub fn native_term_input(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
    data: String,
) {
    if data.len() > 64 * 1024 {
        return;
    }
    if let Some(tx) = sessions.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(NativeIn::TermInput(data.into_bytes()));
    }
}

/// A shell session's terminal changed size.
#[tauri::command]
pub fn native_term_size(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
    cols: u16,
    rows: u16,
) {
    if let Some(tx) = sessions.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(NativeIn::TermSize(cols, rows));
    }
}

/// The window's decoder lost its place: ask for a key frame.
#[tauri::command]
pub fn native_keyframe(window: tauri::WebviewWindow, sessions: tauri::State<'_, NativeSessions>) {
    if let Some(tx) = sessions.0.lock().unwrap().get(window.label()) {
        let _ = tx.send(NativeIn::Keyframe);
    }
}

fn set_local_clipboard(text: String) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text))
        .map_err(|e| e.to_string())
}

/// Send this window's session a message, if it still has one.
fn to_session(
    window: &tauri::WebviewWindow,
    sessions: &NativeSessions,
    message: NativeIn,
) -> Result<(), String> {
    sessions
        .0
        .lock()
        .unwrap()
        .get(window.label())
        .and_then(|tx| tx.send(message).ok())
        .ok_or_else(|| "Not connected".to_string())
}

/// Picture quality: 0 low (slow links), 1 normal, 2 high.
#[tauri::command]
pub fn native_quality(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
    quality: u8,
) -> Result<(), String> {
    if quality > QUALITY_HIGH {
        return Err("Unknown quality".into());
    }
    to_session(&window, &sessions, NativeIn::Quality(quality))
}

/// Put the text on this computer's clipboard onto the device's.
#[tauri::command]
pub fn native_clipboard_send(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
) -> Result<(), String> {
    let text = arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .map_err(|_| "There's no text on your clipboard.".to_string())?;
    if text.len() > MAX_CLIPBOARD {
        return Err("Your clipboard is too large to send (256 KB at most).".into());
    }
    to_session(&window, &sessions, NativeIn::SetClipboard(text))
}

/// Copy the device's clipboard text to this computer's.
#[tauri::command]
pub fn native_clipboard_get(
    window: tauri::WebviewWindow,
    sessions: tauri::State<'_, NativeSessions>,
) -> Result<(), String> {
    to_session(&window, &sessions, NativeIn::GetClipboard)
}
