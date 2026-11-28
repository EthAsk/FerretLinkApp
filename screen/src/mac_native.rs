//! The native video loop on macOS: ScreenCaptureKit pictures (already NV12,
//! pointer drawn in) into VideoToolbox, out to the app. Pictures only arrive
//! when the screen changes, so the last one is kept to answer key frame
//! requests and refresh now and then while the screen is still. Displays are
//! rescanned every couple of seconds; the one the app asks for is followed.

use std::sync::atomic::Ordering;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferretlink_native::msg::ToApp;
use tokio::sync::{mpsc, watch};

use crate::h264::{codec_string, is_key};
use crate::mac_capture::{displays, Capture, Display, Frame};
use crate::mac_h264::Encoder;
use crate::native::{profile, Control};
use crate::Geometry;

const FPS: u32 = 30;
const RESCAN: Duration = Duration::from_secs(2);
/// Send the still picture again this often, so a late decoder catches up.
const IDLE_REFRESH: Duration = Duration::from_secs(5);

pub(crate) fn run(out: mpsc::Sender<Vec<u8>>, geo: watch::Sender<Geometry>, ctl: Arc<Control>) {
    if let Err(e) = video(&out, &geo, &ctl) {
        let _ = out.blocking_send(ToApp::Notice(e).encode());
    }
}

fn video(out: &mpsc::Sender<Vec<u8>>, geo: &watch::Sender<Geometry>, ctl: &Control) -> Result<(), String> {
    let send = |m: ToApp| out.blocking_send(m.encode()).is_ok();
    let begun = Instant::now();
    let mut list: Vec<Display> = Vec::new();
    let mut shown: Option<usize> = None;
    let mut rescan = Instant::now();
    let mut capture: Option<Capture> = None;
    let mut enc: Option<Encoder> = None;
    let mut started = false;
    let mut last: Option<Frame> = None;
    let mut last_sent = Instant::now();
    let mut quality = ctl.quality.load(Ordering::SeqCst);

    while ctl.running.load(Ordering::SeqCst) {
        // Displays: tell the app when they change, follow the one it wants.
        if shown.is_none() || Instant::now() >= rescan {
            rescan = Instant::now() + RESCAN;
            let now = displays();
            if now.is_empty() {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            if now != list {
                list = now;
                shown = None;
            }
        }
        let want = usize::from(ctl.screen.load(Ordering::SeqCst)).min(list.len() - 1);
        if shown != Some(want) {
            let screens = list.iter().map(|d| d.screen.clone()).collect();
            if !send(ToApp::Screens { current: want as u8, list: screens }) {
                break;
            }
            drop(capture.take()); // stop the old stream first
            last = None;
            let d = &list[want];
            capture = Some(Capture::start(d, FPS)?);
            let (pw, ph) = capture.as_ref().unwrap().size;
            let _ = geo.send(Geometry {
                origin_x: d.screen.x,
                origin_y: d.screen.y,
                logical_w: d.points.0,
                logical_h: d.points.1,
                frame_w: pw as u32,
                frame_h: ph as u32,
            });
            shown = Some(want);
            ctl.keyframe.store(true, Ordering::SeqCst);
        }

        let cap = capture.as_ref().unwrap();
        let fresh = match cap.frames.recv_timeout(Duration::from_millis(100)) {
            Ok(f) => {
                last = Some(f);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return Err("screen capture stopped".into()),
        };
        let Some(frame) = last.as_ref() else { continue };
        let key = ctl.keyframe.load(Ordering::SeqCst);
        if !(fresh || key || last_sent.elapsed() > IDLE_REFRESH) {
            continue;
        }

        let (w, h) = frame.size();
        let wanted = ctl.quality.load(Ordering::SeqCst);
        let (bitrate, gap) = profile(wanted, w, h);
        // Lower quality also means fewer frames.
        std::thread::sleep(gap.saturating_sub(last_sent.elapsed()));
        if wanted != quality || enc.as_ref().is_none_or(|e| e.w as usize != w || e.h as usize != h) {
            quality = wanted;
            enc = Some(Encoder::new(w as u32, h as u32, FPS, bitrate)?);
            started = false;
        }
        let e = enc.as_mut().unwrap();
        let force = ctl.keyframe.swap(false, Ordering::SeqCst) || !started;
        let ts = begun.elapsed().as_micros() as u64;
        let data = e.encode(&frame.0, ts, force)?;
        if data.is_empty() {
            continue;
        }
        let key_frame = is_key(&data);
        if !started {
            // The decoder needs the codec details from the first key frame.
            let Some(codec) = codec_string(&data).filter(|_| key_frame) else {
                ctl.keyframe.store(true, Ordering::SeqCst);
                continue;
            };
            if !send(ToApp::Init { width: w as u16, height: h as u16, codec }) {
                break;
            }
            started = true;
        }
        if !send(ToApp::Video { key: key_frame, ts, data }) {
            break;
        }
        last_sent = Instant::now();
    }
    Ok(())
}

/// For the self-test: the displays and whether capture is allowed.
pub(crate) fn diagnose() -> String {
    let mut out = format!("screen recording allowed: {}; ", crate::mac_capture::allowed());
    for (i, d) in displays().iter().enumerate() {
        out += &format!(
            "screen {i}: {}x{} px, {}x{} pt at {},{}{}; ",
            d.screen.w, d.screen.h, d.points.0, d.points.1, d.screen.x, d.screen.y,
            if d.screen.primary { " (main)" } else { "" }
        );
    }
    out
}
