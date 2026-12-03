//! One-time support session mode ("the runner").
//!
//! The support page gives the user a zip with this app and
//! `ferretlink-run.json` (server address and a one-time code) beside it.
//! Started with that file present, the app trades the code for temporary
//! credentials (kept in a temporary folder), connects as usual, and when the
//! session ends it deletes the credentials, the settings file and itself.
//! Nothing is installed and nothing is left running.

use std::path::{Path, PathBuf};

#[derive(serde::Deserialize, Clone)]
pub struct Settings {
    pub url: String,
    pub code: String,
    #[serde(default)]
    pub label: String,
}

/// Where the settings file may be: beside the program, or beside the .app on macOS.
fn candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            v.push(dir.join("ferretlink-run.json"));
            // FerretLink Support.app/Contents/MacOS/<exe>
            if let Some(app_dir) = dir.parent().and_then(Path::parent).and_then(Path::parent) {
                if dir.ancestors().any(|a| a.extension().is_some_and(|e| e == "app")) {
                    v.push(app_dir.join("ferretlink-run.json"));
                }
            }
        }
    }
    if let Ok(p) = std::env::var("FERRETLINK_RUN_FILE") {
        v.insert(0, p.into());
    }
    v
}

pub fn find() -> Option<(PathBuf, Settings)> {
    candidates().into_iter().find_map(|p| {
        let text = std::fs::read_to_string(&p).ok()?;
        let s: Settings = serde_json::from_str(&text).ok()?;
        (!s.url.is_empty() && s.code.len() == 6).then_some((p, s))
    })
}

/// A private temporary folder for the credentials.
pub fn work_dir() -> PathBuf {
    std::env::temp_dir().join(format!("ferretlink-run-{}", std::process::id()))
}

/// Point the client at temporary credentials, before anything reads them.
pub fn use_temp_credentials() {
    let dir = work_dir();
    let _ = std::fs::create_dir_all(&dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    std::env::set_var("FERRETLINK_CREDENTIALS_FILE", dir.join("credentials.json"));
}

/// Delete everything this session left, including the program itself.
pub fn cleanup(settings_file: &Path) {
    let _ = std::fs::remove_dir_all(work_dir());
    let _ = std::fs::remove_file(settings_file);
    let Ok(exe) = std::env::current_exe() else { return };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A running program can't delete itself: a hidden helper does it after we've gone.
        let _ = std::process::Command::new("cmd")
            .args(["/C", "ping -n 4 127.0.0.1 >nul & del /f /q"])
            .arg(&exe)
            .creation_flags(0x0800_0000)
            .spawn();
    }
    #[cfg(unix)]
    {
        // Inside a .app, remove the whole bundle.
        let bundle = exe.ancestors().find(|a| a.extension().is_some_and(|e| e == "app"));
        match bundle {
            Some(b) => {
                let _ = std::fs::remove_dir_all(b);
            }
            None => {
                let _ = std::fs::remove_file(&exe);
            }
        }
    }
}
