//! Native remote access, device side: video of the screen (or backstage) out,
//! pointer and keys in, as framed [`ferretlink_native::msg`] messages. The
//! endpoint core has already done the end-to-end encryption; this runs in the
//! screen helper. The video work is platform code (`win_native` on Windows).

// Video engines: Windows and macOS so far.
#![cfg_attr(not(any(windows, target_os = "macos")), allow(unused_imports, dead_code))]

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;

use ferretlink_native::msg::{
    read_frame, write_frame, ToApp, ToDevice, MAX_CLIPBOARD, QUALITY_HIGH, QUALITY_LOW,
    QUALITY_NORMAL,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;

use crate::{inject, Geometry, InputEvent, Res, SasHook};

#[cfg(target_os = "macos")]
use crate::mac_native as engine;
#[cfg(windows)]
use crate::win_native as engine;

/// What the capture side and the session share.
pub(crate) struct Control {
    /// Send a key frame next (start, or the app asked).
    pub keyframe: AtomicBool,
    /// Cleared when the session ends.
    pub running: AtomicBool,
    /// The display the app asked for (index into the list it was sent).
    pub screen: AtomicU8,
    /// The `QUALITY_*` value the app asked for.
    pub quality: AtomicU8,
}

/// Bits a second and the shortest time between frames for a quality choice.
/// Normal is about 3 Mbit/s at 1080p and 30 frames a second.
pub(crate) fn profile(quality: u8, w: usize, h: usize) -> (u32, std::time::Duration) {
    let px = (w * h) as u64;
    let normal = (px * 3_000_000 / (1920 * 1080)).clamp(1_000_000, 12_000_000);
    let (bits, fps) = match quality {
        QUALITY_LOW => (normal / 3, 12),
        QUALITY_HIGH => (normal * 2, 30),
        _ => (normal, 30),
    };
    (bits as u32, std::time::Duration::from_millis(1000 / fps))
}

#[cfg(any(windows, target_os = "macos"))]
fn set_clipboard(text: String) -> Res<()> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text))
        .map_err(|e| e.to_string())
}

#[cfg(any(windows, target_os = "macos"))]
fn get_clipboard() -> Res<String> {
    let text = arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .map_err(|e| e.to_string())?;
    if text.len() > MAX_CLIPBOARD {
        return Err("it's too large (256 KB at most)".into());
    }
    Ok(text)
}

/// Serve one native session over `io` until the app leaves or `stop`
/// becomes true.
pub async fn serve_native<S>(io: S, mut stop: watch::Receiver<bool>, sas: Option<SasHook>) -> Res<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (io, &mut stop, sas);
        Err("FerretLink remote access isn't available on this computer yet".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let (mut rd, mut wr) = tokio::io::split(io);
        let (input_tx, input_rx) = std_mpsc::channel::<InputEvent>();
        let (geo_tx, geo_rx) = watch::channel(Geometry {
            origin_x: 0,
            origin_y: 0,
            logical_w: 1,
            logical_h: 1,
            frame_w: 1,
            frame_h: 1,
        });
        std::thread::spawn(move || inject(input_rx, geo_rx, sas));
        let ctl = Arc::new(Control {
            keyframe: AtomicBool::new(true),
            running: AtomicBool::new(true),
            screen: AtomicU8::new(0),
            quality: AtomicU8::new(QUALITY_NORMAL),
        });
        // Small queue: when the network is slow the encoder waits, and the
        // next capture is simply the latest screen.
        let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(3);
        // Answers to the app that aren't video (clipboard).
        let reply_tx = out_tx.clone();
        let video = {
            let ctl = ctl.clone();
            std::thread::spawn(move || engine::run(out_tx, geo_tx, ctl))
        };
        let reader = async {
            loop {
                let f = read_frame(&mut rd).await.map_err(|e| e.to_string())?;
                match ToDevice::decode(&f) {
                    Some(ToDevice::Pointer { mask, x, y }) => {
                        let _ = input_tx.send(InputEvent::Pointer { mask, x, y });
                    }
                    Some(ToDevice::Key { down, keysym }) => {
                        let _ = input_tx.send(InputEvent::Key { keysym, down });
                    }
                    Some(ToDevice::Keyframe) => ctl.keyframe.store(true, Ordering::SeqCst),
                    Some(ToDevice::SelectScreen(i)) => ctl.screen.store(i, Ordering::SeqCst),
                    Some(ToDevice::Quality(q)) => ctl.quality.store(q, Ordering::SeqCst),
                    Some(ToDevice::SetClipboard(text)) => {
                        let done = tokio::task::spawn_blocking(move || set_clipboard(text)).await;
                        let note = match done.map_err(|e| e.to_string()).and_then(|r| r) {
                            Ok(()) => "Your clipboard is on the computer: paste it there.".into(),
                            Err(e) => format!("Couldn't set the computer's clipboard: {e}"),
                        };
                        let _ = reply_tx.send(ToApp::Notice(note).encode()).await;
                    }
                    Some(ToDevice::GetClipboard) => {
                        let got = tokio::task::spawn_blocking(get_clipboard).await;
                        let m = match got.map_err(|e| e.to_string()).and_then(|r| r) {
                            Ok(text) => ToApp::Clipboard(text),
                            Err(e) => ToApp::Notice(format!("No text to copy from the computer: {e}")),
                        };
                        let _ = reply_tx.send(m.encode()).await;
                    }
                    // Shell sessions only.
                    Some(ToDevice::TermInput(_) | ToDevice::TermSize { .. }) | None => {}
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), String>(())
        };
        let writer = async {
            while let Some(m) = out_rx.recv().await {
                write_frame(&mut wr, &m).await.map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        };
        let mut stopped = false;
        let result = tokio::select! {
            r = reader => r,
            r = writer => r,
            _ = stop.changed() => {
                stopped = *stop.borrow();
                Ok(())
            }
        };
        if stopped {
            // So the app doesn't try to reconnect.
            let _ = write_frame(&mut wr, &ToApp::Stopped.encode()).await;
        }
        ctl.running.store(false, Ordering::SeqCst);
        drop(out_rx);
        let _ = video.join();
        // The read side ending means the app left: that's a normal end.
        result.or(Ok(()))
    }
}

/// Test the video side alone: encode `secs` seconds of the screen to an
/// H.264 file at `path` and describe what happened (Windows and macOS).
pub fn native_selftest(path: &std::path::Path, secs: u64) -> Res<String> {
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (path, secs);
        Err("Windows and macOS only".into())
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let ctl = Arc::new(Control {
            keyframe: AtomicBool::new(true),
            running: AtomicBool::new(true),
            screen: AtomicU8::new(0),
            quality: AtomicU8::new(QUALITY_NORMAL),
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
        let (geo_tx, _geo_rx) = watch::channel(Geometry {
            origin_x: 0,
            origin_y: 0,
            logical_w: 1,
            logical_h: 1,
            frame_w: 1,
            frame_h: 1,
        });
        let c2 = ctl.clone();
        let t = std::thread::spawn(move || engine::run(tx, geo_tx, c2));
        let start = std::time::Instant::now();
        let (mut frames, mut keys, mut bytes, mut log) = (0u32, 0u32, 0usize, Vec::new());
        let mut file = Vec::new();
        while start.elapsed().as_secs() < secs {
            match rx.try_recv() {
                Ok(m) => match ToApp::decode(&m) {
                    Some(ToApp::Video { key, data, .. }) => {
                        frames += 1;
                        keys += u32::from(key);
                        bytes += data.len();
                        file.extend_from_slice(&data);
                    }
                    Some(other) => log.push(format!("{other:?}")),
                    None => {}
                },
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
        ctl.running.store(false, Ordering::SeqCst);
        while rx.try_recv().is_ok() {}
        drop(rx);
        let _ = t.join();
        std::fs::write(path, &file).map_err(|e| e.to_string())?;
        Ok(format!(
            "{frames} frames ({keys} key) in {secs}s, {bytes} bytes; {}\ncapture: {}",
            log.join("; "),
            engine::diagnose()
        ))
    }
}
