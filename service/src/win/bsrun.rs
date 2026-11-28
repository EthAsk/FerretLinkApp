//! Toolbox items started from the backstage bar: the service starts them as
//! SYSTEM on the backstage desktop, in their own console window, which stays
//! open afterwards so the technician can read the output there. The run ends
//! when that window is closed or when backstage ends (no time limit: the
//! technician is watching it); everything it started is in a job object and
//! is killed then.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use ferretlink_core::UserRun;
use ferretlink_proto::ToolKind;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, ResumeThread, WaitForSingleObject, CREATE_NEW_CONSOLE,
    CREATE_SUSPENDED, PROCESS_INFORMATION, STARTUPINFOW,
};

use super::backstage::DESKTOP;
use super::BACKSTAGE_LIVE;

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn command_line(kind: ToolKind, file: &Path) -> Result<String, String> {
    let f = file.display();
    Ok(match kind {
        // -NoExit / /k: the window stays so the output can be read.
        ToolKind::Powershell => format!(
            "powershell.exe -NoLogo -NoProfile -NoExit -ExecutionPolicy Bypass -File \"{f}\""
        ),
        ToolKind::Batch => format!("cmd.exe /d /k \"\"{f}\"\""),
        ToolKind::Program => format!("\"{f}\""),
        ToolKind::Shell => return Err("Shell scripts don't run on Windows.".into()),
    })
}

fn live() -> bool {
    BACKSTAGE_LIVE.load(Ordering::SeqCst) > 0
}

pub fn run(dir: PathBuf, kind: ToolKind, file: PathBuf) -> Result<UserRun, String> {
    if !live() {
        return Err("Backstage isn't open on this computer any more.".into());
    }
    let mut cmd = wide(&command_line(kind, &file)?);
    let cwd = wide(&dir.display().to_string());
    let mut desktop = wide(&format!("WinSta0\\{DESKTOP}"));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let job = Owned(unsafe { CreateJobObjectW(None, None) }.map_err(|e| e.to_string())?);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        let _ = SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        CreateProcessW(
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE | CREATE_SUSPENDED,
            None,
            PCWSTR(cwd.as_ptr()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("Couldn't start it on the backstage desktop: {e}"))?;
    }
    let process = Owned(pi.hProcess);
    let thread = Owned(pi.hThread);
    unsafe {
        let _ = AssignProcessToJobObject(job.0, process.0);
        ResumeThread(thread.0);
    }
    drop(thread);

    loop {
        if unsafe { WaitForSingleObject(process.0, 1000) } == WAIT_OBJECT_0 {
            break;
        }
        if !live() {
            return Err("Backstage was closed, so it was stopped.".into());
        }
    }
    let mut code = 0u32;
    let exit_code = unsafe { GetExitCodeProcess(process.0, &mut code) }
        .is_ok()
        .then_some(code as i32);
    Ok(UserRun {
        exit_code,
        output: b"Ran in a window on the backstage desktop; its output was shown there.".to_vec(),
        truncated: false,
    })
}
