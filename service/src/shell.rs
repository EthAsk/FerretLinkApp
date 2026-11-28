//! "Shell" sessions: a root terminal the technician uses without the user
//! seeing anything (the macOS and Linux stand-in for Windows backstage). The tunnel
//! carries framed native messages: `ToApp::Term` out, `ToDevice::TermInput`
//! and `TermSize` in.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;

use ferretlink_native::msg::{read_frame, write_frame, ToApp, ToDevice};
use tokio::sync::{mpsc, watch};

struct Pty {
    master: OwnedFd,
    child: std::process::Child,
}

impl Drop for Pty {
    fn drop(&mut self) {
        // Hang up the whole shell session (its process group).
        let pid = self.child.id() as i32;
        unsafe {
            libc::kill(-pid, libc::SIGHUP);
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

fn set_size(fd: i32, cols: u16, rows: u16) {
    let ws = libc::winsize {
        ws_row: rows.clamp(1, 500),
        ws_col: cols.clamp(1, 1000),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        libc::ioctl(fd, libc::TIOCSWINSZ, &ws);
    }
}

fn spawn_shell() -> Result<Pty, String> {
    let (mut master, mut slave) = (0, 0);
    let mut ws = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::addr_of_mut!(ws),
        )
    };
    if r != 0 {
        return Err(format!(
            "couldn't open a terminal: {}",
            std::io::Error::last_os_error()
        ));
    }
    let master = unsafe { OwnedFd::from_raw_fd(master) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    unsafe {
        libc::fcntl(master.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
    }
    let fd = slave.as_raw_fd();
    let io = |f: &OwnedFd| -> Result<std::process::Stdio, String> {
        Ok(std::process::Stdio::from(
            f.try_clone().map_err(|e| e.to_string())?,
        ))
    };
    // Root's home and name (whoever runs this: root in the service).
    let uid = unsafe { libc::geteuid() };
    let fallback_home = if cfg!(target_os = "macos") { "/var/root" } else { "/root" };
    let (user, home, _) =
        crate::unix::user_name(uid).unwrap_or(("root".into(), fallback_home.into(), 0));
    let (shell, path, lang) = if cfg!(target_os = "macos") {
        (
            "/bin/zsh",
            "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin",
            "en_GB.UTF-8",
        )
    } else {
        (
            if std::path::Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" },
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            "C.UTF-8",
        )
    };
    let mut cmd = std::process::Command::new(shell);
    cmd.arg("-l")
        .env_clear()
        .env("TERM", "xterm-256color")
        .env("HOME", &home)
        .env("USER", &user)
        .env("LOGNAME", &user)
        .env("SHELL", shell)
        .env("PATH", path)
        .env("LANG", lang)
        .current_dir(&home)
        .stdin(io(&slave)?)
        .stdout(io(&slave)?)
        .stderr(io(&slave)?);
    unsafe {
        cmd.pre_exec(move || {
            // Its own session, with the terminal as its controlling tty.
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::ioctl(fd, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("couldn't start a shell: {e}"))?;
    drop(slave);
    Ok(Pty { master, child })
}

pub async fn serve(
    io: tokio::io::DuplexStream,
    mut stop: watch::Receiver<bool>,
) -> Result<(), String> {
    let pty = spawn_shell()?;
    let fd = pty.master.as_raw_fd();
    let mut reader = std::fs::File::from(pty.master.try_clone().map_err(|e| e.to_string())?);
    let mut writer = std::fs::File::from(pty.master.try_clone().map_err(|e| e.to_string())?);

    // Terminal output, read on its own thread (blocking).
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    // Keystrokes, written on another.
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(b) = in_rx.recv() {
            if writer.write_all(&b).is_err() {
                break;
            }
        }
    });

    let (mut rd, mut wr) = tokio::io::split(io);
    let up = async {
        loop {
            let f = read_frame(&mut rd).await.map_err(|e| e.to_string())?;
            match ToDevice::decode(&f) {
                Some(ToDevice::TermInput(b)) => {
                    if in_tx.send(b).is_err() {
                        return Ok::<(), String>(());
                    }
                }
                Some(ToDevice::TermSize { cols, rows }) => set_size(fd, cols, rows),
                _ => {}
            }
        }
    };
    let down = async {
        while let Some(b) = out_rx.recv().await {
            write_frame(&mut wr, &ToApp::Term(b).encode())
                .await
                .map_err(|e| e.to_string())?;
        }
        // The shell exited.
        let _ = write_frame(
            &mut wr,
            &ToApp::Notice("The shell ended.".into()).encode(),
        )
        .await;
        Ok::<(), String>(())
    };
    let r = tokio::select! {
        r = up => r,
        r = down => r,
        _ = stop.changed() => Ok(()),
    };
    drop(pty);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shell answers typed commands and resizes (runs as whoever runs the test).
    #[tokio::test]
    async fn shell_round_trip() {
        let (app, dev) = tokio::io::duplex(1 << 16);
        let (_stop_tx, stop) = watch::channel(false);
        let server = tokio::spawn(serve(dev, stop));
        let (mut rd, mut wr) = tokio::io::split(app);
        if server.is_finished() {
            panic!("shell didn't start: {:?}", server.await);
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if server.is_finished() {
            panic!("shell ended: {:?}", server.await);
        }
        write_frame(&mut wr, &ToDevice::TermSize { cols: 120, rows: 40 }.encode()).await.unwrap();
        write_frame(&mut wr, &ToDevice::TermInput(b"stty size; echo ferret-$((6*7))\r".to_vec()).encode())
            .await
            .unwrap();
        let mut seen = String::new();
        let found = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let f = read_frame(&mut rd).await.unwrap();
                if let Some(ToApp::Term(b)) = ToApp::decode(&f) {
                    seen.push_str(&String::from_utf8_lossy(&b));
                    if seen.contains("ferret-42") && seen.contains("40 120") {
                        return;
                    }
                }
            }
        })
        .await;
        assert!(found.is_ok(), "no answer from the shell: {seen:?}");
        drop(wr);
        drop(rd);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), server).await;
    }
}
