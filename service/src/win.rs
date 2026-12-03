use std::ffi::{c_void, OsString};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ferretlink_core::{BackstageBar, BoxFut, ScreenProvider, ShareKind};
use ferretlink_proto::ui::{UiCommand, UiEvent};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
use tokio::sync::{broadcast, mpsc, watch};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
    PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ALL_ACCESS,
};
use windows::Win32::System::Pipes::GetNamedPipeClientSessionId;
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
    CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
        ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
    service_manager::{ServiceManager, ServiceManagerAccess},
};

mod backstage;
mod bsrun;
mod filebrowser;
mod launcher;
mod tray;
mod userrun;

const SERVICE_NAME: &str = "FerretLink";
const UI_PIPE: &str = r"\\.\pipe\ferretlink-ui";
const SAS_PIPE: &str = r"\\.\pipe\ferretlink-sas";
/// SYSTEM and Administrators only.
const SDDL_SYSTEM: &str = "D:P(A;;GA;;;SY)";
/// SYSTEM full; interactive users read/write (the session is checked as well).
const SDDL_UI: &str = "D:P(A;;GA;;;SY)(A;;GRGW;;;IU)";

fn data_dir() -> PathBuf {
    let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
    PathBuf::from(base).join("FerretLink")
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Config {
    url: String,
    #[serde(default)]
    ca_file: Option<String>,
    #[serde(default)]
    allow_insecure: bool,
    /// Enrolment key, removed once the device has enrolled.
    #[serde(default)]
    enrol: Option<String>,
}

fn load_config() -> Result<Config, String> {
    let text = std::fs::read_to_string(data_dir().join("config.json"))
        .map_err(|e| format!("can't read config.json: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("bad config.json: {e}"))
}

fn save_config(c: &Config) -> Result<(), String> {
    let text = serde_json::to_string_pretty(c).map_err(|e| e.to_string())?;
    std::fs::write(data_dir().join("config.json"), text).map_err(|e| e.to_string())
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let result = match args.get(1).map(String::as_str) {
        Some("install") => install(
            arg("--url"),
            arg("--ca"),
            arg("--enrol"),
            args.iter().any(|a| a == "--allow-insecure"),
        ),
        Some("uninstall") => uninstall(args.iter().any(|a| a == "--purge")),
        Some("run") => service_dispatcher::start(SERVICE_NAME, ffi_service_main)
            .map_err(|e| format!("not started by the service manager: {e}")),
        Some("console") => {
            let (_tx, rx) = watch::channel(false);
            runtime().block_on(run_service(rx))
        }
        Some("screen-helper") => helper(args.get(2).cloned(), ShareKind::Screen, false),
        Some("backstage-helper") => helper(args.get(2).cloned(), ShareKind::Backstage, false),
        Some("native-selftest") => {
            let out = args.get(2).cloned().unwrap_or_else(|| "native-test.h264".into());
            ferretlink_screen::native_selftest(std::path::Path::new(&out), 6).map(|r| println!("{r}"))
        }
        Some("native-screen-helper") => helper(args.get(2).cloned(), ShareKind::Screen, true),
        Some("native-backstage-helper") => {
            helper(args.get(2).cloned(), ShareKind::Backstage, true)
        }
        _ => Err("usage: ferretlink-service install --url wss://HOST/agent/ws [--ca FILE] [--enrol KEY] | uninstall [--purge] | console".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
}

// ---------------------------------------------------------------------------
// Install / uninstall

fn install(
    url: Option<String>,
    ca: Option<String>,
    enrol: Option<String>,
    allow_insecure: bool,
) -> Result<(), String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Only SYSTEM and Administrators can read the data folder (credentials live here).
    let status = std::process::Command::new("icacls")
        .arg(&dir)
        .args([
            "/inheritance:r",
            "/grant:r",
            "*S-1-5-18:(OI)(CI)F",
            "*S-1-5-32-544:(OI)(CI)F",
        ])
        .output()
        .map_err(|e| e.to_string())?;
    if !status.status.success() {
        return Err("couldn't secure the data folder (run as Administrator)".into());
    }
    let mut cfg = load_config().unwrap_or_default();
    if let Some(u) = url {
        cfg.url = u;
    }
    if cfg.url.is_empty() {
        return Err("--url is required, e.g. --url wss://support.example.com/agent/ws".into());
    }
    if let Some(ca) = ca {
        let dest = dir.join("ca.crt");
        if std::path::Path::new(&ca) != dest {
            std::fs::copy(&ca, &dest).map_err(|e| format!("can't copy CA file: {e}"))?;
        }
        cfg.ca_file = Some(dest.display().to_string());
    }
    cfg.allow_insecure = allow_insecure;
    if enrol.is_some() {
        cfg.enrol = enrol;
    }
    save_config(&cfg)?;

    // Let services generate Ctrl+Alt+Del (SoftwareSASGeneration = 1).
    let _ = std::process::Command::new("reg")
        .args([
            "add",
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
            "/v",
            "SoftwareSASGeneration",
            "/t",
            "REG_DWORD",
            "/d",
            "1",
            "/f",
        ])
        .output();

    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(|e| format!("can't open the service manager (run as Administrator): {e}"))?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from("FerretLink"),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe,
        launch_arguments: vec![OsString::from("run")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };
    let service = match manager.create_service(&info, ServiceAccess::all()) {
        Ok(s) => s,
        Err(_) => manager
            .open_service(SERVICE_NAME, ServiceAccess::all())
            .map_err(|e| e.to_string())?,
    };
    let _ = service.set_description("FerretLink remote support");
    // Restart after a failure; a signed update replaces the program and exits
    // so Windows starts the new one.
    let _ = service.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) },
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(30) },
            ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(60) },
        ]),
    });
    let _ = service.start::<&str>(&[]);
    println!("FerretLink service installed and started.");
    Ok(())
}

fn uninstall(purge: bool) -> Result<(), String> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(|e| e.to_string())?;
    if let Ok(service) = manager.open_service(
        SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
    ) {
        let _ = service.stop();
        std::thread::sleep(Duration::from_secs(2));
        service.delete().map_err(|e| e.to_string())?;
    }
    if purge {
        let _ = std::fs::remove_dir_all(data_dir());
    }
    println!("FerretLink service removed.");
    Ok(())
}

// ---------------------------------------------------------------------------
// Service

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<OsString>) {
    let (stop_tx, stop_rx) = watch::channel(false);
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let Ok(status) = service_control_handler::register(SERVICE_NAME, handler) else {
        return;
    };
    let set = |state, accept| {
        let _ = status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accept,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
            process_id: None,
        });
    };
    set(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
    );
    if let Err(e) = runtime().block_on(run_service(stop_rx)) {
        log(&format!("service error: {e}"));
    }
    set(ServiceState::Stopped, ServiceControlAccept::empty());
}

fn log(msg: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(data_dir().join("service.log"))
    {
        let _ = writeln!(f, "{msg}");
    }
}

async fn run_service(mut stop: watch::Receiver<bool>) -> Result<(), String> {
    let mut cfg = load_config()?;
    // SAFETY: set before any other threads read the environment.
    unsafe {
        std::env::set_var(
            "FERRETLINK_CREDENTIALS_FILE",
            data_dir().join("credentials.json"),
        );
        if let Some(ca) = &cfg.ca_file {
            std::env::set_var("FERRETLINK_CA_FILE", ca);
        }
        if cfg.allow_insecure {
            std::env::set_var("FERRETLINK_ALLOW_INSECURE", "1");
        }
    }
    // The enrolment key is single-purpose: drop it once enrolled.
    if ferretlink_client::load_credentials().is_some() && cfg.enrol.is_some() {
        cfg.enrol = None;
        let _ = save_config(&cfg);
    }

    // Signed auto-update (only with a licensed server): the new program has
    // been checked against the signed update list. A running program can be
    // renamed but not overwritten: move it aside, put the new one in its place
    // and exit with an error so the service manager restarts it.
    ferretlink_core::set_updater(ferretlink_core::Updater {
        kind: "service",
        apply: Box::new(|bytes| {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let new = exe.with_extension("exe.new");
            let old = exe.with_extension("exe.old");
            std::fs::write(&new, &bytes).map_err(|e| format!("can't write the update: {e}"))?;
            let _ = std::fs::remove_file(&old);
            std::fs::rename(&exe, &old).map_err(|e| format!("can't move the old program aside: {e}"))?;
            if let Err(e) = std::fs::rename(&new, &exe) {
                let _ = std::fs::rename(&old, &exe);
                return Err(format!("can't put the update in place: {e}"));
            }
            std::process::exit(1);
        }),
    });

    let (events, _) = broadcast::channel::<UiEvent>(256);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<UiCommand>();
    let core_cfg = ferretlink_core::Config {
        url: cfg.url.clone(),
        launch_key: cfg.enrol.clone(),
        screen: Arc::new(ServiceScreen),
    };
    tokio::spawn(ui_pipe(events.clone(), cmd_tx));
    tokio::spawn(sas_pipe());
    tokio::spawn(forget_key_after_enrol(events.subscribe()));
    tokio::spawn(tray::keep_running(events.subscribe()));
    tokio::select! {
        _ = ferretlink_core::run(core_cfg, events, cmd_rx) => {}
        _ = stop.changed() => {}
    }
    Ok(())
}

async fn forget_key_after_enrol(mut events: broadcast::Receiver<UiEvent>) {
    while let Ok(e) = events.recv().await {
        if let UiEvent::Status { enrolled: true, .. } = e {
            if let Ok(mut cfg) = load_config() {
                if cfg.enrol.take().is_some() {
                    let _ = save_config(&cfg);
                }
            }
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// Pipes

/// A security descriptor from SDDL, freed on drop.
struct Sd(PSECURITY_DESCRIPTOR);
impl Sd {
    fn new(sddl: &str) -> Result<Self, String> {
        let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(|e| e.to_string())?;
        Ok(Sd(sd))
    }
    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0 .0,
            bInheritHandle: false.into(),
        }
    }
}
impl Drop for Sd {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

fn pipe_server(name: &str, sddl: &str, first: bool) -> Result<NamedPipeServer, String> {
    let sd = Sd::new(sddl)?;
    let mut sa = sd.attributes();
    let mut opts = ServerOptions::new();
    opts.first_pipe_instance(first).reject_remote_clients(true);
    unsafe { opts.create_with_security_attributes_raw(name, &mut sa as *mut _ as *mut c_void) }
        .map_err(|e| e.to_string())
}

fn console_session() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// UI pipe for the tray app, console session only.
async fn ui_pipe(events: broadcast::Sender<UiEvent>, commands: mpsc::UnboundedSender<UiCommand>) {
    let mut first = true;
    loop {
        let server = match pipe_server(UI_PIPE, SDDL_UI, first) {
            Ok(s) => s,
            Err(e) => {
                log(&format!("UI pipe: {e}"));
                tokio::time::sleep(Duration::from_secs(5)).await;
                continue;
            }
        };
        first = false;
        if server.connect().await.is_err() {
            continue;
        }
        let mut session = 0u32;
        let raw = HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(&server));
        let ok = unsafe { GetNamedPipeClientSessionId(raw, &mut session) }.is_ok();
        if !ok || session != console_session() {
            // Only the person at the computer may chat and answer requests.
            drop(server);
            continue;
        }
        let (events, commands) = (events.subscribe(), commands.clone());
        tokio::spawn(ui_client(server, events, commands));
    }
}

async fn ui_client(
    pipe: NamedPipeServer,
    mut events: broadcast::Receiver<UiEvent>,
    commands: mpsc::UnboundedSender<UiCommand>,
) {
    let _connected = tray::Connected::new();
    let (rd, mut wr) = tokio::io::split(pipe);
    let mut lines = BufReader::new(rd.take(16 * 1024 * 1024)).lines();
    loop {
        tokio::select! {
            line = lines.next_line() => match line {
                Ok(Some(l)) if l.len() <= 64 * 1024 => {
                    if let Ok(c) = serde_json::from_str::<UiCommand>(&l) {
                        let _ = commands.send(c);
                    }
                }
                _ => return,
            },
            e = events.recv() => match e {
                Ok(e) => {
                    let Ok(j) = serde_json::to_string(&e) else { continue };
                    if wr.write_all((j + "\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            },
        }
    }
}

#[link(name = "sas")]
unsafe extern "system" {
    fn SendSAS(as_user: i32);
}

/// Screen helpers ask for Ctrl+Alt+Del here (SYSTEM only).
async fn sas_pipe() {
    let mut first = true;
    loop {
        let Ok(server) = pipe_server(SAS_PIPE, SDDL_SYSTEM, first) else {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        first = false;
        if server.connect().await.is_ok() {
            unsafe { SendSAS(0) };
        }
    }
}

// ---------------------------------------------------------------------------
// Screen helpers

struct ServiceScreen;

/// Backstage sessions running now (runs on the backstage desktop end when
/// this drops to zero).
pub static BACKSTAGE_LIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct BackstageLive;
impl BackstageLive {
    fn new() -> Self {
        BACKSTAGE_LIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        BackstageLive
    }
}
impl Drop for BackstageLive {
    fn drop(&mut self) {
        BACKSTAGE_LIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl ScreenProvider for ServiceScreen {
    fn serve(
        &self,
        kind: ShareKind,
        io: tokio::io::DuplexStream,
        password: String,
        bar: Option<BackstageBar>,
        opts: ferretlink_core::ShareOpts,
        mut stop: watch::Receiver<bool>,
    ) -> BoxFut<Result<(), String>> {
        Box::pin(async move {
            let mut id = [0u8; 12];
            getrandom::getrandom(&mut id).map_err(|e| e.to_string())?;
            let name = format!(
                r"\\.\pipe\ferretlink-screen-{}",
                id.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
            let server = pipe_server(&name, SDDL_SYSTEM, true)?;
            // Backstage: the toolbox for the launcher bar, and a second pipe
            // it sends the clicked item's id back on (only those offered).
            let backstage = kind == ShareKind::Backstage;
            let toolbox: Vec<(i64, String)> = bar
                .as_ref()
                .map(|b| b.tools.iter().map(|t| (t.id, t.name.clone())).collect())
                .unwrap_or_default();
            let clicks = match bar.filter(|_| backstage) {
                Some(bar) => {
                    let ctl = pipe_server(&format!("{name}-bar"), SDDL_SYSTEM, true)?;
                    let offered: std::collections::HashSet<i64> =
                        bar.tools.iter().map(|t| t.id).collect();
                    Some(tokio::spawn(async move {
                        if ctl.connect().await.is_err() {
                            return;
                        }
                        let mut lines = BufReader::new(ctl).lines();
                        while let Ok(Some(l)) = lines.next_line().await {
                            if let Ok(id) = l.trim().parse::<i64>() {
                                if offered.contains(&id) {
                                    let _ = bar.run.send(id);
                                }
                            }
                        }
                    }))
                }
                None => None,
            };
            let _live = backstage.then(BackstageLive::new);
            // A FerretLink screen session that follows the console outlives its
            // helper: signing in from the lock screen can tear down the session
            // the helper was in, so start another in the new console session and
            // carry on over the same tunnel instead of dropping the technician.
            let follow = kind == ShareKind::Screen && opts.native && opts.session.is_none();
            let (mut viewer_rd, mut viewer_wr) = tokio::io::split(io);
            let mut server = Some(server);
            let mut name = name;
            let mut restarts = 0u32;
            let result = loop {
                let srv = match server.take() {
                    Some(s) => s,
                    None => {
                        let mut id = [0u8; 12];
                        if let Err(e) = getrandom::getrandom(&mut id) {
                            break Err(e.to_string());
                        }
                        name = format!(
                            r"\\.\pipe\ferretlink-screen-{}",
                            id.iter().map(|b| format!("{b:02x}")).collect::<String>()
                        );
                        match pipe_server(&name, SDDL_SYSTEM, true) {
                            Ok(s) => s,
                            Err(e) => break Err(e),
                        }
                    }
                };
                let child = match spawn_helper(kind, opts.native, opts.session, &name) {
                    Ok(c) => c,
                    Err(e) => {
                        // The new session may not be ready for a moment.
                        if follow && restarts > 0 && restarts < MAX_HELPER_RESTARTS {
                            restarts += 1;
                            tokio::time::sleep(Duration::from_secs(1)).await;
                            continue;
                        }
                        break Err(e);
                    }
                };
                let ended = async {
                    tokio::time::timeout(Duration::from_secs(20), srv.connect())
                        .await
                        .map_err(|_| "the screen helper didn't start".to_string())?
                        .map_err(|e| e.to_string())?;
                    let mut pipe = srv;
                    pipe.write_all(format!("{password}\n").as_bytes())
                        .await
                        .map_err(|e| e.to_string())?;
                    if backstage {
                        let list = serde_json::to_string(&toolbox).map_err(|e| e.to_string())?;
                        pipe.write_all(format!("{list}\n").as_bytes())
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                    let (mut helper_rd, mut helper_wr) = tokio::io::split(pipe);
                    let up = async {
                        let mut buf = [0u8; 16 * 1024];
                        loop {
                            match viewer_rd.read(&mut buf).await {
                                Ok(0) | Err(_) => return Side::Viewer,
                                Ok(n) => {
                                    if helper_wr.write_all(&buf[..n]).await.is_err() {
                                        return Side::Helper;
                                    }
                                }
                            }
                        }
                    };
                    let down = async {
                        let mut buf = [0u8; 64 * 1024];
                        loop {
                            match helper_rd.read(&mut buf).await {
                                Ok(0) | Err(_) => return Side::Helper,
                                Ok(n) => {
                                    if viewer_wr.write_all(&buf[..n]).await.is_err() {
                                        return Side::Viewer;
                                    }
                                }
                            }
                        }
                    };
                    Ok::<Option<Side>, String>(tokio::select! {
                        s = up => Some(s),
                        s = down => Some(s),
                        _ = stop.changed() => None,
                    })
                }
                .await;
                child.kill();
                match ended {
                    Ok(Some(Side::Helper)) if follow && !*stop.borrow() && restarts < MAX_HELPER_RESTARTS => {
                        restarts += 1;
                        log("the screen helper ended while the technician was connected; starting another");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    Err(_) if follow && restarts > 0 && restarts < MAX_HELPER_RESTARTS && !*stop.borrow() => {
                        restarts += 1;
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    Ok(_) => break Ok(()),
                    Err(e) => break Err(e),
                }
            };
            if let Some(c) = clicks {
                c.abort();
            }
            result
        })
    }
    fn supports(&self, _kind: ShareKind) -> bool {
        true
    }
    fn supports_native(&self) -> bool {
        true
    }
    fn session_state(&self, id: u32) -> Option<ferretlink_core::SessionState> {
        session_state(id)
    }
    fn nobody_present(&self) -> bool {
        nobody_at_console()
    }
    fn run_as_user(
        &self,
        dir: PathBuf,
        kind: ferretlink_proto::ToolKind,
        file: PathBuf,
    ) -> Option<BoxFut<Result<ferretlink_core::UserRun, String>>> {
        Some(Box::pin(async move {
            tokio::task::spawn_blocking(move || userrun::run(dir, kind, file))
                .await
                .map_err(|e| e.to_string())?
        }))
    }
    fn run_in_backstage(
        &self,
        dir: PathBuf,
        kind: ferretlink_proto::ToolKind,
        file: PathBuf,
    ) -> Option<BoxFut<Result<ferretlink_core::UserRun, String>>> {
        Some(Box::pin(async move {
            tokio::task::spawn_blocking(move || bsrun::run(dir, kind, file))
                .await
                .map_err(|e| e.to_string())?
        }))
    }
}

/// A session someone is signed in to: whether it's the console, and whether
/// anyone is connected to it.
fn session_state(id: u32) -> Option<ferretlink_core::SessionState> {
    use windows::Win32::System::RemoteDesktop::{
        WTSActive, WTSConnectState, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
        WTS_CONNECTSTATE_CLASS, WTS_CURRENT_SERVER_HANDLE,
    };
    if id == 0 {
        return None;
    }
    unsafe {
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), id, WTSUserName, &mut buf, &mut len)
            .ok()?;
        let user = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0 as _);
        if user.is_empty() {
            return None;
        }
        let mut buf = PWSTR::null();
        WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), id, WTSConnectState, &mut buf, &mut len)
            .ok()?;
        let state = *(buf.0 as *const WTS_CONNECTSTATE_CLASS);
        WTSFreeMemory(buf.0 as _);
        Some(ferretlink_core::SessionState {
            console: id == console_session(),
            active: state == WTSActive,
        })
    }
}

/// The console is at the sign-in screen, or its session is locked.
fn nobody_at_console() -> bool {
    use windows::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSUserName, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_SESSIONSTATE_LOCK,
    };
    let session = console_session();
    if session == u32::MAX {
        return true;
    }
    unsafe {
        let mut buf = PWSTR::null();
        let mut len = 0u32;
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSUserName,
            &mut buf,
            &mut len,
        )
        .is_err()
        {
            return false;
        }
        let user = buf.to_string().unwrap_or_default();
        WTSFreeMemory(buf.0 as *mut c_void);
        if user.is_empty() {
            return true;
        }
        let mut buf = PWSTR::null();
        if WTSQuerySessionInformationW(
            Some(WTS_CURRENT_SERVER_HANDLE),
            session,
            WTSSessionInfoEx,
            &mut buf,
            &mut len,
        )
        .is_err()
        {
            return false;
        }
        let info = &*(buf.0 as *const WTSINFOEXW);
        let locked = info.Level == 1
            && info.Data.WTSInfoExLevel1.SessionFlags == WTS_SESSIONSTATE_LOCK as i32;
        WTSFreeMemory(buf.0 as *mut c_void);
        locked
    }
}

/// Which end of a relayed session finished first.
enum Side {
    Viewer,
    Helper,
}

/// Times a followed screen session may start a new helper (sign-in, user switch).
const MAX_HELPER_RESTARTS: u32 = 6;

struct Child(HANDLE);
impl Child {
    fn kill(self) {
        drop(self);
    }
}
/// Also when the session's future is dropped part way (the tunnel ended).
impl Drop for Child {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.0, 0);
            let _ = CloseHandle(self.0);
        }
    }
}
unsafe impl Send for Child {}

/// Start a helper: screen sharing as SYSTEM in the console session, or
/// backstage in session 0 (this service's session).
fn spawn_helper(
    kind: ShareKind,
    native: bool,
    session: Option<u32>,
    pipe: &str,
) -> Result<Child, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let verb = match (kind, native) {
        (ShareKind::Screen, false) => "screen-helper",
        (ShareKind::Backstage, false) => "backstage-helper",
        (ShareKind::Screen, true) => "native-screen-helper",
        (ShareKind::Backstage, true) => "native-backstage-helper",
    };
    let mut cmd: Vec<u16> = format!("\"{}\" {verb} {pipe}", exe.display())
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain(Some(0)).collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        match kind {
            ShareKind::Screen => {
                let mut own = HANDLE::default();
                OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own)
                    .map_err(|e| e.to_string())?;
                let mut token = HANDLE::default();
                let dup = DuplicateTokenEx(
                    own,
                    TOKEN_ALL_ACCESS,
                    None,
                    SecurityImpersonation,
                    TokenPrimary,
                    &mut token,
                );
                let _ = CloseHandle(own);
                dup.map_err(|e| e.to_string())?;
                let session = session.unwrap_or_else(console_session);
                SetTokenInformation(
                    token,
                    TokenSessionId,
                    &session as *const u32 as *const c_void,
                    4,
                )
                .map_err(|e| format!("can't reach the user's session: {e}"))?;
                let r = CreateProcessAsUserW(
                    Some(token),
                    None,
                    Some(PWSTR(cmd.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW,
                    None,
                    None,
                    &si,
                    &mut pi,
                );
                let _ = CloseHandle(token);
                r.map_err(|e| format!("can't start the screen helper: {e}"))?;
            }
            ShareKind::Backstage => {
                CreateProcessW(
                    None,
                    Some(PWSTR(cmd.as_mut_ptr())),
                    None,
                    None,
                    false,
                    CREATE_NO_WINDOW,
                    None,
                    None,
                    &si,
                    &mut pi,
                )
                .map_err(|e| format!("can't start the backstage helper: {e}"))?;
            }
        }
        let _ = CloseHandle(pi.hThread);
    }
    Ok(Child(pi.hProcess))
}

/// Helper process: serve VNC over the service's pipe.
fn helper(pipe: Option<String>, kind: ShareKind, native: bool) -> Result<(), String> {
    let pipe = pipe.ok_or("missing pipe name")?;
    if !pipe.starts_with(r"\\.\pipe\ferretlink-screen-") {
        return Err("bad pipe name".into());
    }
    let _desk = match kind {
        ShareKind::Backstage => Some(backstage::Desktop::create()?),
        ShareKind::Screen => None,
    };
    runtime().block_on(async move {
        let mut client = ClientOptions::new()
            .open(&pipe)
            .map_err(|e| e.to_string())?;
        // First line: the tenant's VNC password.
        let mut password = Vec::new();
        loop {
            let b = client.read_u8().await.map_err(|e| e.to_string())?;
            if b == b'\n' || password.len() > 64 {
                break;
            }
            password.push(b);
        }
        let password = String::from_utf8(password).map_err(|e| e.to_string())?;
        if kind == ShareKind::Backstage {
            // Second line: the toolbox for the launcher bar.
            let mut line = Vec::new();
            loop {
                let b = client.read_u8().await.map_err(|e| e.to_string())?;
                if b == b'\n' {
                    break;
                }
                if line.len() > 1 << 20 {
                    return Err("toolbox list too long".into());
                }
                line.push(b);
            }
            let toolbox: Vec<(i64, String)> = serde_json::from_slice(&line).unwrap_or_default();
            launcher::set_toolbox(toolbox, format!("{pipe}-bar"));
        }
        let (_stop_tx, stop_rx) = watch::channel(false);
        let sas: ferretlink_screen::SasHook = Arc::new(|| {
            let _ = std::fs::OpenOptions::new().write(true).open(SAS_PIPE);
        });
        if native {
            ferretlink_screen::serve_native(client, stop_rx, Some(sas)).await
        } else {
            ferretlink_screen::serve_with(client, password, stop_rx, Some(sas)).await
        }
    })
}
