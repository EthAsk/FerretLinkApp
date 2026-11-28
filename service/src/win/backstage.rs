//! Backstage: a hidden desktop in session 0 for working without touching the
//! user's screen. The helper (SYSTEM, session 0) attaches to WinSta0, creates
//! its own desktop, puts the launcher bar on it (see launcher.rs) and starts a
//! command prompt. Session 0 has no display, so the screen crate draws the
//! desktop window by window. Everything started there is in a job object, so
//! it all closes when the session ends.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GENERIC_ALL, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, CreateDesktopW, OpenWindowStationW, SetProcessWindowStation, SetThreadDesktop,
    DESKTOP_CONTROL_FLAGS, HDESK,
};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NEW_CONSOLE, PROCESS_INFORMATION, STARTUPINFOW,
};

pub(super) const DESKTOP: &str = "FerretLinkBackstage";

/// The job everything backstage runs in (set once per helper process).
static JOB: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub struct Desktop {
    desk: HDESK,
    job: HANDLE,
}

impl Desktop {
    pub fn create() -> Result<Self, String> {
        unsafe {
            let ws = OpenWindowStationW(PCWSTR(wide("WinSta0").as_ptr()), false, GENERIC_ALL.0)
                .map_err(|e| format!("can't open the window station: {e}"))?;
            SetProcessWindowStation(ws).map_err(|e| e.to_string())?;
            let name = wide(DESKTOP);
            let desk = CreateDesktopW(
                PCWSTR(name.as_ptr()),
                None,
                None,
                DESKTOP_CONTROL_FLAGS(0),
                GENERIC_ALL.0,
                None,
            )
            .map_err(|e| format!("can't create the backstage desktop: {e}"))?;
            let _ = SetThreadDesktop(desk);
            ferretlink_screen::use_hidden_desktop(DESKTOP);

            let job = CreateJobObjectW(None, None).map_err(|e| e.to_string())?;
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            let _ = JOB.set(job.0 as isize);
            super::launcher::start(desk);
            let me = Desktop { desk, job };
            launch("cmd.exe")?;
            Ok(me)
        }
    }
}

/// Start a program on the backstage desktop, in the backstage job.
pub fn launch(command: &str) -> Result<(), String> {
    let mut cmd = wide(command);
    let mut desktop = wide(&format!("WinSta0\\{DESKTOP}"));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let dir = wide(r"C:\");
    unsafe {
        CreateProcessW(
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE,
            None,
            PCWSTR(dir.as_ptr()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("can't start {command}: {e}"))?;
        if let Some(&job) = JOB.get() {
            let _ = AssignProcessToJobObject(HANDLE(job as _), pi.hProcess);
        }
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            // Closing the job ends everything started backstage.
            let _ = CloseHandle(self.job);
            let _ = CloseDesktop(self.desk);
        }
    }
}
