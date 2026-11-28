//! Windows: talk to the FerretLink service over its UI pipe.
//!
//! Messages are JSON lines: `UiCommand`s to the service, `UiEvent`s back. The
//! service only accepts connections from the console session's user.

use std::time::Duration;

use ferretlink_proto::ui::{UiCommand, UiEvent};
use tauri::AppHandle;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::mpsc;

pub const PIPE: &str = r"\\.\pipe\ferretlink-ui";

/// Is the FerretLink service installed on this computer?
fn service_installed() -> bool {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    };
    let mut key = HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SYSTEM\CurrentControlSet\Services\FerretLink"),
            Some(0),
            KEY_READ,
            &mut key,
        )
    }
    .is_ok();
    if ok {
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    ok
}

/// Use the service if it's installed (waiting for it if it isn't running yet).
/// Returns the command receiver unused if there's no service.
pub async fn run(
    app: AppHandle,
    mut commands: mpsc::UnboundedReceiver<UiCommand>,
) -> Result<(), mpsc::UnboundedReceiver<UiCommand>> {
    if !service_installed() {
        return Err(commands);
    }
    loop {
        let client = match ClientOptions::new().open(PIPE) {
            Ok(c) => c,
            Err(_) => {
                super::on_event(
                    &app,
                    UiEvent::Status {
                        connected: false,
                        detail: "Waiting for the FerretLink service…".into(),
                        enrolled: true,
                    },
                );
                tokio::time::sleep(Duration::from_secs(2)).await;
                continue;
            }
        };
        let (rd, mut wr) = tokio::io::split(client);
        let mut lines = BufReader::new(rd).lines();
        let hello = serde_json::to_string(&UiCommand::Hello).unwrap_or_default() + "\n";
        if wr.write_all(hello.as_bytes()).await.is_err() {
            continue;
        }
        loop {
            tokio::select! {
                line = lines.next_line() => match line {
                    Ok(Some(l)) => {
                        if let Ok(e) = serde_json::from_str::<UiEvent>(&l) {
                            super::on_event(&app, e);
                        }
                    }
                    _ => break,
                },
                Some(c) = commands.recv() => {
                    let Ok(j) = serde_json::to_string(&c) else { continue };
                    if wr.write_all((j + "\n").as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        }
        super::on_event(
            &app,
            UiEvent::Status {
                connected: false,
                detail: "Lost contact with the FerretLink service. Reconnecting…".into(),
                enrolled: true,
            },
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
