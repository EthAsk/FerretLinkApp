//! Runs in the signed-in user's session: the service starts the toolbox file
//! or command as that user (their token, environment and desktop), so any
//! window it opens appears on their screen. Output comes back over an
//! anonymous pipe, not a file the user could swap. Everything the run starts
//! is in a job object, killed on timeout.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ferretlink_core::UserRun;
use ferretlink_proto::{ToolKind, MAX_RUN_OUTPUT, RUN_TIMEOUT_SECS};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
    HLOCAL, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_USER};
use windows::Win32::Storage::FileSystem::ReadFile;
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
use windows::Win32::System::Threading::{
    CreateProcessAsUserW, GetExitCodeProcess, ResumeThread, WaitForSingleObject, CREATE_NO_WINDOW,
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOW,
};

use super::console_session;

/// A handle closed on drop (and movable between threads).
struct Owned(HANDLE);
unsafe impl Send for Owned {}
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

/// The user's SID as a string (S-1-5-21-…).
fn user_sid(token: HANDLE) -> Result<String, String> {
    unsafe {
        let mut len = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u8; len as usize];
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            len,
            &mut len,
        )
        .map_err(|e| e.to_string())?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut s).map_err(|e| e.to_string())?;
        let out = s.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(s.0 as *mut c_void)));
        Ok(out)
    }
}

/// Let the user read and run the files in this run's folder (nothing more).
fn grant_read(dir: &Path, sid: &str) -> Result<(), String> {
    let ok = std::process::Command::new("icacls")
        .arg(dir)
        .args(["/grant", &format!("*{sid}:(OI)(CI)RX")])
        .output()
        .map_err(|e| e.to_string())?
        .status
        .success();
    if ok {
        Ok(())
    } else {
        Err("couldn't give the user access to the run folder".into())
    }
}

fn command_line(kind: ToolKind, file: &Path) -> Result<String, String> {
    let f = file.display();
    Ok(match kind {
        ToolKind::Powershell => {
            format!("powershell.exe -NoLogo -NoProfile -ExecutionPolicy Bypass -File \"{f}\"")
        }
        ToolKind::Batch => format!("cmd.exe /d /c \"\"{f}\"\""),
        // `start /wait` so the program gets its own window and we wait for it.
        ToolKind::Program => format!("cmd.exe /d /c start \"\" /wait \"{f}\""),
        ToolKind::Shell => return Err("Shell scripts don't run on Windows.".into()),
    })
}

/// Read the pipe to the end, keeping at most MAX_RUN_OUTPUT bytes.
fn read_all(pipe: Owned) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut cut = false;
    let mut buf = [0u8; 8192];
    loop {
        let mut n = 0u32;
        let ok = unsafe { ReadFile(pipe.0, Some(&mut buf), Some(&mut n), None) }.is_ok();
        if !ok || n == 0 {
            break;
        }
        let n = n as usize;
        let room = MAX_RUN_OUTPUT.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
        if n > room {
            cut = true;
        }
    }
    (kept, cut)
}

pub fn run(dir: PathBuf, kind: ToolKind, file: PathBuf) -> Result<UserRun, String> {
    let session = console_session();
    let mut token = HANDLE::default();
    unsafe { WTSQueryUserToken(session, &mut token) }.map_err(|_| {
        "Nobody is signed in, so there's no user session to run in. Use System session instead."
            .to_string()
    })?;
    let token = Owned(token);
    grant_read(&dir, &user_sid(token.0)?)?;

    let mut cmd = wide(&command_line(kind, &file)?);
    let cwd = wide(&dir.display().to_string());
    let mut desktop = wide("winsta0\\default");

    // Output pipe: the child gets an inheritable write end as stdout/stderr.
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let (mut rd, mut wr) = (HANDLE::default(), HANDLE::default());
    unsafe { CreatePipe(&mut rd, &mut wr, Some(&sa), 0) }.map_err(|e| e.to_string())?;
    let (rd, wr) = (Owned(rd), Owned(wr));
    unsafe { SetHandleInformation(rd.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
        .map_err(|e| e.to_string())?;

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        dwFlags: STARTF_USESTDHANDLES,
        hStdOutput: wr.0,
        hStdError: wr.0,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let job = unsafe { CreateJobObjectW(None, None) }.map_err(|e| e.to_string())?;
    let job = Owned(job);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        let _ = SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        let mut env: *mut c_void = std::ptr::null_mut();
        let have_env = CreateEnvironmentBlock(&mut env, Some(token.0), false).is_ok();
        let r = CreateProcessAsUserW(
            Some(token.0),
            None,
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED,
            have_env.then_some(env as *const c_void),
            PCWSTR(cwd.as_ptr()),
            &si,
            &mut pi,
        );
        if have_env {
            let _ = DestroyEnvironmentBlock(env);
        }
        r.map_err(|e| format!("Couldn't start it in the user's session: {e}"))?;
    }
    let process = Owned(pi.hProcess);
    let thread = Owned(pi.hThread);
    unsafe {
        let _ = AssignProcessToJobObject(job.0, process.0);
        ResumeThread(thread.0);
    }
    drop(thread);
    // Only the child holds the write end now, so reading ends when it's done.
    drop(wr);
    let reader = std::thread::spawn(move || read_all(rd));

    let wait = unsafe { WaitForSingleObject(process.0, (RUN_TIMEOUT_SECS * 1000) as u32) };
    if wait != WAIT_OBJECT_0 {
        drop(job); // kills everything the run started
        let _ = reader.join();
        return Err(format!(
            "Stopped after {} minutes without finishing.",
            RUN_TIMEOUT_SECS / 60
        ));
    }
    let mut code = 0u32;
    let exit_code = unsafe { GetExitCodeProcess(process.0, &mut code) }
        .is_ok()
        .then_some(code as i32);
    // Anything it left running still holds the pipe: give it a moment, then
    // end it so the result comes back.
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !reader.is_finished() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(job);
    let (output, truncated) = reader.join().unwrap_or_default();
    Ok(UserRun {
        exit_code,
        output,
        truncated,
    })
}
