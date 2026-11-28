//! The native video loop on Windows: capture, convert, encode, send.
//!
//! The chosen display comes from Desktop Duplication (or GDI while that's
//! unavailable) with the pointer drawn in; backstage comes from its own
//! window-by-window capture. Frames are encoded only when something changed,
//! up to [`FPS`] a second. A new encoder (and an `Init` message) is made
//! whenever the size changes. The app is told which displays there are and
//! which sessions are signed in, and again whenever that changes.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferretlink_native::msg::{Screen, ToApp, UserSession};
use tokio::sync::{mpsc, watch};

use crate::native::{profile, Control};
use crate::win_dxgi::{monitors, Canvas, Capturer};
use crate::win_h264::{codec_string, is_key, to_nv12, Encoder};
use crate::{win_hidden, Geometry};

const FPS: u32 = 30;
const BACKSTAGE_FPS: u64 = 15;
/// How often to look for displays and sessions coming and going.
const RESCAN: Duration = Duration::from_secs(2);

/// A quick fingerprint of a frame, to tell whether it changed.
fn fingerprint(px: &[u8], extra: u64) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ extra;
    for c in px.as_chunks::<8>().0.iter().step_by(3) {
        h = (h ^ u64::from_le_bytes(*c)).wrapping_mul(0x1000_0000_01b3);
    }
    h
}

/// Sessions someone is signed in to, and the one this process is in.
pub fn sessions() -> (u32, Vec<UserSession>) {
    use windows::core::PWSTR;
    use windows::Win32::System::RemoteDesktop::*;
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    let mut current = 0u32;
    let mut list = Vec::new();
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut current);
        let console = WTSGetActiveConsoleSessionId();
        let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
        let mut n = 0u32;
        if WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut n).is_err() {
            return (current, list);
        }
        let query = |id: u32, class: WTS_INFO_CLASS| {
            let mut buf = PWSTR::null();
            let mut len = 0u32;
            if WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), id, class, &mut buf, &mut len)
                .is_err()
                || buf.is_null()
            {
                return String::new();
            }
            let s = buf.to_string().unwrap_or_default();
            WTSFreeMemory(buf.0 as _);
            s
        };
        for s in std::slice::from_raw_parts(info, n as usize) {
            let user = query(s.SessionId, WTSUserName);
            if user.is_empty() || s.SessionId == 0 {
                continue;
            }
            let domain = query(s.SessionId, WTSDomainName);
            list.push(UserSession {
                id: s.SessionId,
                user: if domain.is_empty() { user } else { format!("{domain}\\{user}") },
                console: s.SessionId == console,
                active: s.State == WTSActive,
            });
        }
        WTSFreeMemory(info as _);
    }
    list.sort_by_key(|s| (!s.console, s.id));
    (current, list)
}

struct Video {
    enc: Encoder,
    started: bool,
}

pub(crate) fn run(out: mpsc::Sender<Vec<u8>>, geo: watch::Sender<Geometry>, ctl: Arc<Control>) {
    if let Err(e) = video(&out, &geo, &ctl) {
        let _ = out.blocking_send(ToApp::Notice(e).encode());
    }
}

fn video(
    out: &mpsc::Sender<Vec<u8>>,
    geo: &watch::Sender<Geometry>,
    ctl: &Control,
) -> Result<(), String> {
    crate::win::dpi_aware();
    let backstage = win_hidden::active();
    let begun = Instant::now();
    let mut screens: Vec<Screen> = Vec::new();
    let mut shown: Option<usize> = None;
    let mut sess: Option<(u32, Vec<UserSession>)> = None;
    let mut rescan = Instant::now();
    let mut capturer: Option<Capturer> = None;
    let mut canvas: Option<Canvas> = None;
    let mut video: Option<Video> = None;
    let mut nv12 = Vec::new();
    let mut last_print = 0u64;
    let mut last_sent = Instant::now();
    let mut quality = ctl.quality.load(Ordering::SeqCst);
    let send = |m: ToApp| out.blocking_send(m.encode()).is_ok();

    while ctl.running.load(Ordering::SeqCst) {
        let tick = Instant::now();
        // 0. Displays and sessions: tell the app when they change, and
        //    follow the display it asked for.
        if !backstage && (shown.is_none() || tick >= rescan) {
            rescan = tick + RESCAN;
            let now = monitors();
            let s = sessions();
            if sess.as_ref() != Some(&s) {
                if !send(ToApp::Sessions { current: s.0, list: s.1.clone() }) {
                    break;
                }
                sess = Some(s);
            }
            if now != screens {
                screens = now;
                shown = None; // re-send the list and start again
            }
        }
        if !backstage {
            let want = usize::from(ctl.screen.load(Ordering::SeqCst)).min(screens.len().saturating_sub(1));
            if shown != Some(want) {
                if !send(ToApp::Screens { current: want as u8, list: screens.clone() }) {
                    break;
                }
                capturer = Some(Capturer::new(screens[want].clone()));
                canvas = None;
                shown = Some(want);
                ctl.keyframe.store(true, Ordering::SeqCst);
            }
        }

        // 1. Get the current picture: (pixels, row length, width, height, rgba?, changed)
        let held_backstage;
        let (px, stride, w, h, rgba, changed, origin): (&[u8], usize, usize, usize, bool, bool, (i32, i32)) =
            if let Some(cap) = capturer.as_mut() {
                let (sw, sh) = cap.size();
                if canvas.as_ref().is_none_or(|c| c.w != sw || c.h != sh) {
                    canvas = Some(Canvas::new(sw, sh)?);
                }
                let c = canvas.as_mut().unwrap();
                // Wipe last frame's pointer, then take a new picture if there is one.
                c.restore();
                let mut changed = cap.grab(c, 1000 / FPS);
                if changed || !c.has_snapshot() {
                    c.snapshot();
                }
                let pointer = c.draw_cursor(cap.origin());
                if cap.gdi() {
                    // GDI hands over a frame every time: compare.
                    let p = pointer.map_or(0, |(x, y)| ((x as u64) << 32) ^ y as u64);
                    let print = fingerprint(c.pixels(), p);
                    changed = print != last_print;
                    last_print = print;
                }
                let c = canvas.as_ref().unwrap();
                (c.pixels(), c.w, c.w, c.h, false, changed, cap.origin())
            } else {
                std::thread::sleep(Duration::from_millis(1000 / BACKSTAGE_FPS));
                held_backstage = win_hidden::capture()?;
                let (ref p, w, h) = held_backstage;
                let print = fingerprint(p, 0);
                let changed = print != last_print;
                last_print = print;
                (p.as_slice(), w, w, h, true, changed, (0, 0))
            };
        let _ = geo.send(Geometry {
            origin_x: origin.0,
            origin_y: origin.1,
            logical_w: w as u32,
            logical_h: h as u32,
            frame_w: w as u32,
            frame_h: h as u32,
        });

        // 2. A new size needs a new encoder.
        let (ew, eh) = ((w & !1) as u32, (h & !1) as u32);
        if ew < 2 || eh < 2 {
            continue;
        }
        let wanted = ctl.quality.load(Ordering::SeqCst);
        let (bitrate, frame) = profile(wanted, ew as usize, eh as usize);
        if wanted != quality || video.as_ref().is_none_or(|v| v.enc.w != ew || v.enc.h != eh) {
            quality = wanted;
            video = Some(Video {
                enc: Encoder::new(ew, eh, FPS, bitrate)?,
                started: false,
            });
            ctl.keyframe.store(true, Ordering::SeqCst);
        }
        let v = video.as_mut().unwrap();

        // 3. Encode when something changed, a key frame is due, or now and
        //    then while idle so a late decoder catches up.
        let key = ctl.keyframe.swap(false, Ordering::SeqCst);
        let idle_refresh = last_sent.elapsed() > Duration::from_secs(5);
        if !(changed || key || idle_refresh) {
            continue;
        }
        to_nv12(px, stride, ew as usize, eh as usize, rgba, &mut nv12);
        let ts = begun.elapsed().as_micros() as u64;
        let data = v.enc.encode(&nv12, ts, key || !v.started)?;
        if data.is_empty() {
            continue;
        }
        let key_frame = is_key(&data);
        if !v.started {
            // The decoder needs the codec details from the first key frame.
            let Some(codec) = codec_string(&data).filter(|_| key_frame) else {
                ctl.keyframe.store(true, Ordering::SeqCst);
                continue;
            };
            if !send(ToApp::Init { width: ew as u16, height: eh as u16, codec }) {
                break;
            }
            v.started = true;
        }
        if !send(ToApp::Video { key: key_frame, ts, data }) {
            break;
        }
        last_sent = Instant::now();
        // Keep to the frame rate when duplication returns straight away.
        let spent = tick.elapsed();
        if spent < frame && capturer.is_some() {
            std::thread::sleep(frame - spent);
        }
    }
    Ok(())
}

/// For the self-test: the displays and how capturing each one does.
pub(crate) fn diagnose() -> String {
    crate::win_dxgi::diagnose()
}
