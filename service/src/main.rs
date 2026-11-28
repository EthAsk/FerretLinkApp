//! FerretLink service (Windows; macOS in `mac.rs`; headless Linux in
//! `linux.rs`).
//!
//! - `ferretlink-service install --url wss://host/agent/ws [--ca FILE] [--enrol KEY] [--allow-insecure]`
//!   (as Administrator) installs and starts the service.
//! - `ferretlink-service uninstall [--purge]` stops and removes it.
//! - `ferretlink-service console` runs it in the foreground for testing.
//!
//! The service runs the endpoint core as SYSTEM. The tray app is its UI over a
//! local pipe. Screen sharing runs in a helper started as SYSTEM in the
//! console user's session (so it follows the login screen and UAC prompts);
//! backstage runs in a helper in session 0 on its own hidden desktop.

#[cfg(windows)]
mod win;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shell;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix;

#[cfg(target_os = "macos")]
mod mac;

#[cfg(windows)]
fn main() {
    win::main();
}

#[cfg(target_os = "macos")]
fn main() {
    mac::main();
}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn main() {
    eprintln!("ferretlink-service isn't available on this system.");
    std::process::exit(2);
}
