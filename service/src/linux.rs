//! The headless Linux service, for servers: the endpoint core run by systemd
//! as root, with commands and tools, file transfer, tunnels (SSH, RDP, VNC as
//! allowed) and a root shell. No desktop: no screen sharing, chat window or
//! consent prompt.
//!
//! - `ferretlink-service install --url wss://HOST/agent/ws [--ca FILE] [--enrol KEY]`
//! - `ferretlink-service uninstall [--purge]`
//! - `ferretlink-service run` (what the unit starts)
//!
//! Settings are in /etc/ferretlink-agent, credentials and the identity key in
//! /var/lib/ferretlink-agent (both root only; not the server's folders).

use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ferretlink_core::{
    BackstageBar, BoxFut, Config, ScreenProvider, ShareKind, ShareOpts, UserRun,
};
use ferretlink_proto::{ui::UiEvent, ToolKind};
use tokio::sync::{broadcast, mpsc, watch};

use crate::shell;

const UNIT_NAME: &str = "ferretlink-agent.service";
const UNIT_PATH: &str = "/etc/systemd/system/ferretlink-agent.service";
const BINARY: &str = "/usr/local/sbin/ferretlink-service";

const UNIT: &str = "[Unit]
Description=FerretLink remote support (endpoint)
After=network-online.target
Wants=network-online.target

[Service]
ExecStart=/usr/local/sbin/ferretlink-service run
Restart=always
RestartSec=5
UMask=0077

[Install]
WantedBy=multi-user.target
";

/// Overridable so the service can be tried without root or systemd.
fn config_dir() -> PathBuf {
    std::env::var_os("FERRETLINK_AGENT_CONFIG_DIR")
        .map_or_else(|| "/etc/ferretlink-agent".into(), PathBuf::from)
}

fn data_dir() -> PathBuf {
    std::env::var_os("FERRETLINK_AGENT_DATA_DIR")
        .map_or_else(|| "/var/lib/ferretlink-agent".into(), PathBuf::from)
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Settings {
    url: String,
    #[serde(default)]
    ca_file: Option<String>,
    #[serde(default)]
    allow_insecure: bool,
    /// Removed once the device has enrolled.
    #[serde(default)]
    enrol: Option<String>,
}

fn load() -> Result<Settings, String> {
    let path = config_dir().join("config.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("can't read {}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("bad {}: {e}", path.display()))
}

/// Write a file only root can read (it may hold an enrolment key).
fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let fail = |e: std::io::Error| format!("can't write {}: {e}", path.display());
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(fail)?;
    f.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(fail)?;
    f.write_all(bytes).map_err(fail)
}

fn save(s: &Settings) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(s).map_err(|e| e.to_string())?;
    write_private(&config_dir().join("config.json"), &text)
}

fn private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("can't secure {}: {e}", dir.display()))
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let flag = |name: &str| args.iter().any(|a| a == name);
    let result = match args.get(1).map(String::as_str) {
        Some("install") => install(
            arg("--url"),
            arg("--ca"),
            arg("--enrol"),
            flag("--allow-insecure"),
        ),
        Some("uninstall") => uninstall(flag("--purge")),
        Some("run") => run(),
        _ => Err("usage: ferretlink-service install --url wss://HOST/agent/ws [--ca FILE] [--enrol KEY] | uninstall [--purge] | run".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn require_root() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("Run this as root (sudo).".into());
    }
    Ok(())
}

fn systemctl(args: &[&str]) -> Result<(), String> {
    let status = Command::new("systemctl")
        .args(args)
        .status()
        .map_err(|e| format!("can't run systemctl: {e}"))?;
    if !status.success() {
        return Err(format!("systemctl {} failed", args.join(" ")));
    }
    Ok(())
}

fn install(
    url: Option<String>,
    ca: Option<String>,
    enrol: Option<String>,
    allow_insecure: bool,
) -> Result<(), String> {
    require_root()?;
    private_dir(&config_dir())?;
    private_dir(&data_dir())?;
    // An upgrade keeps what isn't given again.
    let mut settings = load().unwrap_or_default();
    if let Some(u) = url {
        settings.url = u;
    }
    if settings.url.is_empty() {
        return Err("--url is required, e.g. --url wss://support.example.com/agent/ws".into());
    }
    if let Some(ca) = ca {
        let dest = config_dir().join("ca.crt");
        if Path::new(&ca) != dest {
            std::fs::copy(&ca, &dest).map_err(|e| format!("can't copy the CA file: {e}"))?;
        }
        settings.ca_file = Some(dest.display().to_string());
    }
    settings.allow_insecure = allow_insecure;
    if enrol.is_some() {
        settings.enrol = enrol;
    }
    save(&settings)?;

    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if me != Path::new(BINARY) {
        // Copy beside it and rename, so replacing a running program works.
        let new = format!("{BINARY}.new");
        std::fs::copy(&me, &new).map_err(|e| format!("can't install the program: {e}"))?;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        std::fs::rename(&new, BINARY).map_err(|e| format!("can't install the program: {e}"))?;
    }
    std::fs::write(UNIT_PATH, UNIT).map_err(|e| format!("can't write the unit: {e}"))?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT_NAME])?;
    systemctl(&["restart", UNIT_NAME])?;
    println!("FerretLink installed. Log: journalctl -u {UNIT_NAME}");
    Ok(())
}

fn uninstall(purge: bool) -> Result<(), String> {
    require_root()?;
    let _ = systemctl(&["disable", "--now", UNIT_NAME]);
    let _ = std::fs::remove_file(UNIT_PATH);
    let _ = std::fs::remove_file(BINARY);
    let _ = systemctl(&["daemon-reload"]);
    if purge {
        let _ = std::fs::remove_dir_all(config_dir());
        let _ = std::fs::remove_dir_all(data_dir());
    }
    println!("FerretLink removed.");
    Ok(())
}

/// No desktop: the only session is the root shell.
struct Headless;

impl ScreenProvider for Headless {
    fn serve(
        &self,
        kind: ShareKind,
        io: tokio::io::DuplexStream,
        _password: String,
        _bar: Option<BackstageBar>,
        opts: ShareOpts,
        stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>> {
        Box::pin(async move {
            // The shell speaks the end-to-end encrypted protocol only.
            if kind != ShareKind::Backstage || !opts.native {
                return Err("this computer has a shell, not a screen".into());
            }
            shell::serve(io, stop).await
        })
    }
    fn supports(&self, kind: ShareKind) -> bool {
        kind == ShareKind::Backstage
    }
    fn supports_native(&self) -> bool {
        true
    }
    /// Without this the core would run "User Context" jobs itself, as root.
    fn run_as_user(
        &self,
        _dir: PathBuf,
        _kind: ToolKind,
        _file: PathBuf,
    ) -> Option<BoxFut<Result<UserRun, String>>> {
        Some(Box::pin(async {
            Err("There's no signed-in user to run this as on a headless Linux computer. Choose System.".into())
        }))
    }
}

fn run() -> Result<(), String> {
    let mut settings = load()?;
    private_dir(&data_dir())?;
    // SAFETY: set before any other threads exist.
    unsafe {
        std::env::set_var(
            "FERRETLINK_CREDENTIALS_FILE",
            data_dir().join("credentials.json"),
        );
        if let Some(ca) = &settings.ca_file {
            std::env::set_var("FERRETLINK_CA_FILE", ca);
        }
        if settings.allow_insecure {
            std::env::set_var("FERRETLINK_ALLOW_INSECURE", "1");
        }
    }
    // Signed auto-update (only with a licensed server): the new program is
    // checked against the signed update list first. Replace this one and
    // exit; systemd starts the new one.
    ferretlink_core::set_updater(ferretlink_core::Updater {
        kind: "service",
        apply: Box::new(|bytes| {
            let new = format!("{BINARY}.new");
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o755)
                .open(&new)
                .map_err(|e| format!("can't write {new}: {e}"))?;
            std::io::Write::write_all(&mut f, &bytes).map_err(|e| e.to_string())?;
            drop(f);
            std::fs::rename(&new, BINARY).map_err(|e| format!("can't replace {BINARY}: {e}"))?;
            eprintln!("updated; restarting");
            std::process::exit(0);
        }),
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async move {
        let (events, mut rx) = broadcast::channel(64);
        // No UI sends commands; the sender is held so the channel stays open.
        let (_commands_tx, commands) = mpsc::unbounded_channel();
        let cfg = Config {
            url: settings.url.clone(),
            launch_key: settings.enrol.clone(),
            screen: Arc::new(Headless),
        };
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    // Connection state goes to the journal; chat doesn't.
                    Ok(UiEvent::Status {
                        detail, enrolled, ..
                    }) => {
                        eprintln!("{detail}");
                        // The enrolment key is single-purpose: drop it.
                        if enrolled && settings.enrol.take().is_some() {
                            if let Err(e) = save(&settings) {
                                eprintln!("{e}");
                            }
                        }
                    }
                    Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        ferretlink_core::run(cfg, events, commands).await;
        Ok(())
    })
}
