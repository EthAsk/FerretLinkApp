//! Keep the tray app running for whoever is signed in at the console, so they
//! can chat and answer requests. The service starts `ferretlink-endpoint.exe`
//! (installed next to it) as that user, in their session, when they sign in
//! and whenever something needs them while no tray app is connected.

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ferretlink_proto::ui::UiEvent;
use tokio::sync::broadcast;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{
    WTSFreeMemory, WTSQuerySessionInformationW, WTSQueryUserToken, WTSUserName,
    WTS_CURRENT_SERVER_HANDLE,
};
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};

use super::{console_session, log};

/// Tray apps connected to the UI pipe right now.
pub static UI_CLIENTS: AtomicUsize = AtomicUsize::new(0);

/// Counts a connected tray app while it lives.
pub struct Connected;
impl Connected {
    pub fn new() -> Self {
        UI_CLIENTS.fetch_add(1, Ordering::SeqCst);
        Connected
    }
}
impl Drop for Connected {
    fn drop(&mut self) {
        UI_CLIENTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The user signed in to a session, if any.
fn session_user(session: u32) -> Option<String> {
    unsafe {
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSUserName,
            &mut buf,
            &mut len,
        )
        .ok()?;
        let user = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0 as *mut c_void);
        (!user.is_empty()).then_some(user)
    }
}

/// Start the tray app as the session's user, with their environment.
fn launch(session: u32) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("ferretlink-endpoint.exe");
    if !exe.is_file() {
        return Err(format!("{} isn't installed", exe.display()));
    }
    let dir = exe
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let mut cmd: Vec<u16> = format!("\"{}\"", exe.display())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let dir: Vec<u16> = dir.encode_utf16().chain(Some(0)).collect();
    let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        let mut token = HANDLE::default();
        WTSQueryUserToken(session, &mut token).map_err(|e| format!("no user token: {e}"))?;
        let mut env: *mut c_void = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut env, Some(token), false).is_ok();
        let r = CreateProcessAsUserW(
            Some(token),
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            have_env.then_some(env as *const c_void),
            PCWSTR(dir.as_ptr()),
            &si,
            &mut pi,
        );
        if have_env {
            let _ = DestroyEnvironmentBlock(env);
        }
        let _ = CloseHandle(token);
        r.map_err(|e| format!("can't start the tray app: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

/// Watch for sign-ins and for events nobody is there to see.
pub async fn keep_running(mut events: broadcast::Receiver<UiEvent>) {
    // A tray app that was already running reconnects in this time.
    tokio::time::sleep(Duration::from_secs(15)).await;
    let mut launched_for: Option<(u32, String)> = None;
    let mut last_try: Option<Instant> = None;
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        let needed = tokio::select! {
            _ = tick.tick() => false,
            e = events.recv() => match e {
                Ok(UiEvent::ShareRequest { .. } | UiEvent::Chat { .. } | UiEvent::Show | UiEvent::Notice { .. }) => true,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => false,
                Err(_) => return,
            },
        };
        if UI_CLIENTS.load(Ordering::SeqCst) > 0 {
            continue;
        }
        let session = console_session();
        if session == u32::MAX {
            continue;
        }
        let Some(user) = session_user(session) else {
            launched_for = None;
            continue;
        };
        let key = (session, user);
        let new_sign_in = launched_for.as_ref() != Some(&key);
        let recently = last_try.is_some_and(|t| t.elapsed() < Duration::from_secs(30));
        if (new_sign_in || needed) && !recently {
            last_try = Some(Instant::now());
            launched_for = Some(key);
            match tokio::task::spawn_blocking(move || launch(session)).await {
                Ok(Ok(())) => log("started the tray app for the signed-in user"),
                Ok(Err(e)) => log(&format!("tray app: {e}")),
                Err(_) => {}
            }
        }
    }
}
