//! FerretLink endpoint app: tray icon, chat window, consent prompts and the
//! "session live" banner.
//!
//! The background work (server connection, enrolment, sessions) is the agent
//! core. On Windows, when the FerretLink service is installed, the core runs in
//! the service as SYSTEM and this app talks to it over a local pipe; otherwise
//! (macOS, Linux, or no service) the core runs in this process.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Mutex;

use ferretlink_proto::{
    ui::{UiCommand, UiEvent},
    ChatLine,
};
use tauri::{
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    AppHandle, Emitter, Manager, WindowEvent,
};
use tokio::sync::{mpsc, oneshot};

#[cfg(windows)]
mod service_pipe;
#[cfg(target_os = "macos")]
mod service_socket;
mod mac_perms;

/// With the macOS service: the permissions its screen agent reports (the
/// agent, not this app, records the screen). None: this app does it itself.
struct ServicePerms(Mutex<Option<mac_perms::Permissions>>);

fn service_perms(app: &AppHandle) -> Option<mac_perms::Permissions> {
    *app.state::<ServicePerms>().0.lock().unwrap()
}

fn using_service() -> bool {
    #[cfg(target_os = "macos")]
    return service_socket::installed();
    #[cfg(not(target_os = "macos"))]
    false
}

/// Commands to the core (in-process or the service).
struct Commands(mpsc::UnboundedSender<UiCommand>);
struct Log(Mutex<Vec<ChatLine>>);
struct LastStatus(Mutex<Status>);
/// Waiting `enrol` call, answered by the core's EnrolResult.
struct EnrolWaiter(Mutex<Option<oneshot::Sender<Option<String>>>>);

#[derive(Clone, serde::Serialize)]
struct Status {
    connected: bool,
    detail: String,
    enrolled: bool,
}

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn send(app: &AppHandle, c: UiCommand) -> Result<(), String> {
    app.state::<Commands>()
        .0
        .send(c)
        .map_err(|_| "FerretLink isn't running in the background.".to_string())
}

#[tauri::command]
fn send_chat(app: AppHandle, text: String) -> Result<(), String> {
    send(&app, UiCommand::SendChat { text })
}

/// Async: on Windows, creating a window (the banner) from a synchronous command deadlocks.
#[tauri::command]
async fn answer_share(app: AppHandle, tunnel_id: String, allow: bool) -> Result<(), String> {
    send(
        &app,
        UiCommand::AnswerShare {
            id: tunnel_id,
            allow,
        },
    )
}

#[tauri::command]
fn stop_sharing(app: AppHandle) -> Result<(), String> {
    send(&app, UiCommand::StopSharing)
}

#[tauri::command]
fn get_log(log: tauri::State<'_, Log>) -> Vec<ChatLine> {
    log.0.lock().unwrap().clone()
}

#[tauri::command]
fn current_status(st: tauri::State<'_, LastStatus>) -> Status {
    st.0.lock().unwrap().clone()
}

/// macOS privacy permissions (Screen Recording, Accessibility).
/// Also `name`: the app macOS lists them under.
#[tauri::command]
fn permissions(app: AppHandle) -> serde_json::Value {
    let (p, name) = if using_service() {
        // Until the agent reports, there's nothing to ask for here.
        let p = service_perms(&app).unwrap_or(mac_perms::Permissions {
            applies: false,
            screen: true,
            accessibility: true,
        });
        (p, "FerretLink Agent")
    } else {
        (mac_perms::check(), "FerretLink Client")
    };
    let mut v = serde_json::to_value(p).unwrap_or_default();
    v["name"] = name.into();
    v
}

/// Ask for one: "screen" or "accessibility".
#[tauri::command]
fn ask_permission(app: AppHandle, kind: String) {
    if using_service() {
        let _ = send(&app, UiCommand::AskPermission { kind });
    } else {
        mac_perms::ask(&kind);
    }
}

/// Screen Recording only takes effect after the app (or the service's
/// screen agent) starts again.
#[tauri::command]
fn relaunch(app: AppHandle) {
    if using_service() {
        let _ = send(&app, UiCommand::AskPermission { kind: "restart".into() });
    } else {
        app.restart();
    }
}

/// Enrol this computer with a key from IT support.
#[tauri::command]
async fn enrol(app: AppHandle, key: String) -> Result<(), String> {
    let (tx, rx) = oneshot::channel();
    *app.state::<EnrolWaiter>().0.lock().unwrap() = Some(tx);
    send(&app, UiCommand::Enrol { key })?;
    match rx.await {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err("Enrolment was interrupted. Try again.".into()),
    }
}

/// Apply one event from the core to the windows.
fn on_event(app: &AppHandle, e: UiEvent) {
    match e {
        UiEvent::Status {
            connected,
            detail,
            enrolled,
        } => {
            let s = Status {
                connected,
                detail,
                enrolled,
            };
            *app.state::<LastStatus>().0.lock().unwrap() = s.clone();
            let _ = app.emit("status", s);
        }
        UiEvent::History { messages } => {
            *app.state::<Log>().0.lock().unwrap() = messages.clone();
            let _ = app.emit("history", messages);
        }
        UiEvent::Chat { line } => {
            app.state::<Log>().0.lock().unwrap().push(line.clone());
            let _ = app.emit("chat", line);
        }
        UiEvent::Notice { text } => {
            let _ = app.emit("notice", text);
        }
        UiEvent::ShareRequest { id, backstage } => {
            let _ = app.emit(
                "share_request",
                serde_json::json!({ "id": id, "backstage": backstage }),
            );
            show(app);
        }
        UiEvent::ShareClosed { id } => {
            let _ = app.emit("share_closed", id);
        }
        UiEvent::Sharing {
            active,
            banner,
            backstage,
        } => {
            let _ = app.emit("sharing", active);
            set_banner(app, banner, backstage);
        }
        UiEvent::Show => show(app),
        UiEvent::EnrolResult { error } => {
            if let Some(tx) = app.state::<EnrolWaiter>().0.lock().unwrap().take() {
                let _ = tx.send(error);
            }
        }
        UiEvent::Permissions {
            applies,
            screen,
            accessibility,
        } => {
            let p = mac_perms::Permissions {
                applies,
                screen,
                accessibility,
            };
            let before = app.state::<ServicePerms>().0.lock().unwrap().replace(p);
            // Something newly missing: open the window, which explains and asks.
            if applies && !(screen && accessibility) && before != Some(p) {
                show(app);
            }
        }
    }
}

/// Show or hide the always-on-top "session live" banner.
fn set_banner(app: &AppHandle, on: bool, backstage: bool) {
    let existing = app.get_webview_window("indicator");
    match (on, existing) {
        (true, None) => {
            let page = if backstage {
                "indicator.html?backstage=1"
            } else {
                "indicator.html"
            };
            let built = tauri::WebviewWindowBuilder::new(
                app,
                "indicator",
                tauri::WebviewUrl::App(page.into()),
            )
            .title("FerretLink: session live")
            .inner_size(420.0, 44.0)
            .decorations(false)
            .resizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .visible_on_all_workspaces(true)
            .build();
            if let Ok(w) = built {
                // Bottom right, just above the taskbar: out of the way of
                // title bars and tabs. The user can drag it elsewhere.
                // Worked out in physical pixels from the window's real size,
                // so scaling can't push it off the edge.
                if let (Ok(Some(m)), Ok(win)) = (w.primary_monitor(), w.outer_size()) {
                    let gap = (12.0 * m.scale_factor()).round() as i32;
                    let area = m.work_area();
                    let x = area.position.x + area.size.width as i32 - win.width as i32 - gap;
                    let y = area.position.y + area.size.height as i32 - win.height as i32 - gap;
                    let _ = w.set_position(tauri::PhysicalPosition::new(
                        x.max(area.position.x),
                        y.max(area.position.y),
                    ));
                }
                // The user sees it; the technician's picture doesn't (so it
                // never hides what they're working on).
                #[cfg(windows)]
                if let Ok(h) = w.hwnd() {
                    use windows::Win32::UI::WindowsAndMessaging::{
                        SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
                    };
                    unsafe {
                        let _ = SetWindowDisplayAffinity(
                            windows::Win32::Foundation::HWND(h.0 as _),
                            WDA_EXCLUDEFROMCAPTURE,
                        );
                    }
                }
            }
        }
        (false, Some(w)) => {
            let _ = w.destroy();
        }
        _ => {}
    }
}

/// Which server this computer belongs to (macOS and Linux; on Windows the
/// service has its own config.json).
#[derive(serde::Deserialize, Default)]
struct ClientConfig {
    /// Agent WebSocket URL, e.g. `wss://support.example.com/agent/ws`.
    url: Option<String>,
    /// The server's private root certificate (PEM), if it has one.
    ca_file: Option<String>,
}

/// `client.json` from the installer (system-wide) or the user's own folder;
/// `FERRETLINK_URL` and `FERRETLINK_CA_FILE` override it for testing.
fn client_config() -> ClientConfig {
    let home = std::env::var("HOME").map(std::path::PathBuf::from).ok();
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        paths.push("/Library/Application Support/FerretLink/client.json".into());
        if let Some(h) = &home {
            paths.push(h.join("Library/Application Support/FerretLink/client.json"));
        }
    } else {
        paths.push("/etc/ferretlink/client.json".into());
        if let Some(h) = &home {
            paths.push(h.join(".config/ferretlink/client.json"));
        }
    }
    let mut c = paths
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .find_map(|t| serde_json::from_str::<ClientConfig>(&t).ok())
        .unwrap_or_default();
    if let Ok(u) = std::env::var("FERRETLINK_URL") {
        c.url = Some(u);
    }
    if let Ok(ca) = std::env::var("FERRETLINK_CA_FILE") {
        c.ca_file = Some(ca);
    }
    c.url = c.url.filter(|u| !u.trim().is_empty());
    c
}

/// Connect the UI to the core: the Windows service if it's running, otherwise in-process.
async fn start_backend(app: AppHandle, commands: mpsc::UnboundedReceiver<UiCommand>) {
    #[cfg(windows)]
    let commands = match service_pipe::run(app.clone(), commands).await {
        Ok(()) => return,
        Err(c) => c,
    };
    #[cfg(target_os = "macos")]
    let commands = match service_socket::run(app.clone(), commands).await {
        Ok(()) => return,
        Err(c) => c,
    };
    let (events, mut rx) = tokio::sync::broadcast::channel(256);
    let server = client_config();
    ferretlink_client::set_ca_file(server.ca_file.clone());
    let cfg = ferretlink_core::Config {
        url: server.url.unwrap_or_default(),
        launch_key: ferretlink_core::enrol_key_from_launch(),
        screen: std::sync::Arc::new(ferretlink_core::LocalScreen),
    };
    tauri::async_runtime::spawn(ferretlink_core::run(cfg, events, commands));
    loop {
        match rx.recv().await {
            Ok(e) => on_event(&app, e),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
}

fn main() {
    let (ctx, crx) = mpsc::unbounded_channel::<UiCommand>();
    tauri::Builder::default()
        .manage(Commands(ctx))
        .manage(Log(Mutex::new(Vec::new())))
        .manage(ServicePerms(Mutex::new(None)))
        .manage(EnrolWaiter(Mutex::new(None)))
        .manage(LastStatus(Mutex::new(Status {
            connected: false,
            detail: "Connecting…".into(),
            enrolled: true,
        })))
        .invoke_handler(tauri::generate_handler![
            send_chat,
            get_log,
            current_status,
            answer_share,
            stop_sharing,
            enrol,
            permissions,
            ask_permission,
            relaunch
        ])
        .on_window_event(|w, e| {
            // Closing the chat hides it; the app keeps running in the tray.
            if let WindowEvent::CloseRequested { api, .. } = e {
                if w.label() == "main" {
                    api.prevent_close();
                    let _ = w.hide();
                }
            }
        })
        .setup(move |app| {
            // Tray-only on macOS: no Dock icon or menu bar.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let open = MenuItem::with_id(app, "open", "Open chat", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit FerretLink Client", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open, &quit])?;
            let mut tray = TrayIconBuilder::new()
                .tooltip("FerretLink Client")
                .menu(&menu)
                .on_menu_event(|app, ev| match ev.id.as_ref() {
                    "open" => show(app),
                    "quit" => app.exit(0),
                    _ => {}
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            // Missing a permission remote sessions need: open the window,
            // which explains and asks.
            if std::env::var("FERRETLINK_SHOW_ON_START").as_deref() == Ok("1")
                || (!using_service() && mac_perms::missing())
            {
                show(app.handle());
            }
            let _ = app.state::<Commands>().0.send(UiCommand::Hello);
            tauri::async_runtime::spawn(start_backend(app.handle().clone(), crx));
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running FerretLink");
}
