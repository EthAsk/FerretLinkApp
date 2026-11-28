//! FerretLink screen sharing: a minimal VNC (RFB 3.8) server for the endpoint.
//!
//! It never listens on a network port. The endpoint runs it over the
//! authenticated FerretLink tunnel, and only after the user has allowed the
//! session. The technician must also present the tenant's VNC password.
//!
//! Captures the primary display, sends changed 64x64 tiles (ZRLE or Raw), and
//! injects pointer and keyboard input.

use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;

const ENC_RAW: i32 = 0;
const ENC_ZRLE: i32 = 16;
const ENC_DESKTOP_SIZE: i32 = -223;
const TILE: usize = 64;
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) type Res<T> = Result<T, String>;

/// A captured frame in RGBA.
struct Frame {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

/// The display being shared and how its pixels map to input coordinates.
#[derive(Clone, Copy)]
pub(crate) struct Geometry {
    origin_x: i32,
    origin_y: i32,
    /// Logical (input) size of the display.
    logical_w: u32,
    logical_h: u32,
    /// Captured size in pixels (what the technician's coordinates refer to).
    frame_w: u32,
    frame_h: u32,
}

#[cfg(windows)]
mod win;
#[cfg(windows)]
mod win_dxgi;
#[cfg(windows)]
mod win_h264;
#[cfg(windows)]
mod win_hidden;
#[cfg(windows)]
mod win_native;
#[cfg(any(windows, target_os = "macos"))]
mod h264;
#[cfg(target_os = "macos")]
mod mac_capture;
#[cfg(target_os = "macos")]
mod mac_h264;
#[cfg(target_os = "macos")]
mod mac_native;

mod native;
pub use native::{native_selftest, serve_native};

/// Windows: serve the named hidden desktop (backstage) instead of the screen.
/// Backstage: send keys to this window next (the bar picked it).
#[cfg(windows)]
pub fn hidden_focus(hwnd: isize) {
    win_hidden::set_focus(hwnd);
}

#[cfg(windows)]
pub fn use_hidden_desktop(name: &str) {
    win_hidden::set_desktop(name);
}

/// Called when the technician presses Ctrl+Alt+Del (Windows only; the service
/// generates the real secure attention sequence).
pub type SasHook = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(not(windows))]
fn primary() -> Res<xcap::Monitor> {
    let monitors = xcap::Monitor::all().map_err(|e| format!("can't list displays: {e}"))?;
    let mut fallback = None;
    for m in monitors {
        if m.is_primary().unwrap_or(false) {
            return Ok(m);
        }
        fallback.get_or_insert(m);
    }
    fallback.ok_or_else(|| "no display found".to_string())
}

#[cfg(windows)]
fn capture() -> Res<(Frame, Geometry)> {
    let (rgba, w, h) = if win_hidden::active() {
        win_hidden::capture()?
    } else {
        win::capture()?
    };
    let geo = Geometry {
        origin_x: 0,
        origin_y: 0,
        logical_w: (w as u32).max(1),
        logical_h: (h as u32).max(1),
        frame_w: (w as u32).max(1),
        frame_h: (h as u32).max(1),
    };
    Ok((Frame { w, h, rgba }, geo))
}

#[cfg(not(windows))]
fn capture() -> Res<(Frame, Geometry)> {
    let m = primary()?;
    let img = m
        .capture_image()
        .map_err(|e| format!("can't capture the screen: {e}"))?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let geo = Geometry {
        origin_x: m.x().unwrap_or(0),
        origin_y: m.y().unwrap_or(0),
        logical_w: m.width().unwrap_or(w as u32).max(1),
        logical_h: m.height().unwrap_or(h as u32).max(1),
        frame_w: (w as u32).max(1),
        frame_h: (h as u32).max(1),
    };
    Ok((
        Frame {
            w,
            h,
            rgba: img.into_raw(),
        },
        geo,
    ))
}

async fn capture_async() -> Res<(Frame, Geometry)> {
    tokio::task::spawn_blocking(capture)
        .await
        .map_err(|e| e.to_string())?
}

/// Pixel format negotiated with the client (32-bit true colour only).
#[derive(Clone, Copy)]
struct PixelFormat {
    big_endian: bool,
    shifts: [u8; 3],
    /// ZRLE "compact pixel": 3 bytes when depth <= 24 and the colour fits.
    cpixel_bytes: usize,
}

impl PixelFormat {
    fn native() -> Self {
        Self {
            big_endian: false,
            shifts: [0, 8, 16],
            cpixel_bytes: 3,
        }
    }

    fn parse(b: &[u8; 16]) -> Res<Self> {
        let (bpp, depth, big_endian, true_colour) = (b[0], b[1], b[2] != 0, b[3] != 0);
        let maxes = [
            u16::from_be_bytes([b[4], b[5]]),
            u16::from_be_bytes([b[6], b[7]]),
            u16::from_be_bytes([b[8], b[9]]),
        ];
        let shifts = [b[10], b[11], b[12]];
        if bpp != 32 || !true_colour || maxes != [255, 255, 255] || shifts.iter().any(|s| *s > 24) {
            return Err("unsupported pixel format (32-bit true colour only)".into());
        }
        let low = shifts.iter().all(|s| *s <= 16);
        let high = shifts.iter().all(|s| *s >= 8);
        let cpixel_bytes = if depth <= 24 && ((!big_endian && low) || (big_endian && high)) {
            3
        } else {
            4
        };
        Ok(Self {
            big_endian,
            shifts,
            cpixel_bytes,
        })
    }

    fn write(&self, out: &mut Vec<u8>, rgba: &[u8], compact: bool) {
        let v = (u32::from(rgba[0]) << self.shifts[0])
            | (u32::from(rgba[1]) << self.shifts[1])
            | (u32::from(rgba[2]) << self.shifts[2]);
        let bytes = if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        };
        if compact && self.cpixel_bytes == 3 {
            if self.big_endian {
                out.extend_from_slice(&bytes[1..4]);
            } else {
                out.extend_from_slice(&bytes[0..3]);
            }
        } else {
            out.extend_from_slice(&bytes);
        }
    }
}

/// Classic VNC authentication check: DES-encrypt the challenge with the password.
fn vnc_response(password: &str, challenge: &[u8; 16]) -> [u8; 16] {
    use des::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.bytes()) {
        *k = b.reverse_bits();
    }
    let cipher = des::Des::new_from_slice(&key).expect("8-byte key");
    let mut out = *challenge;
    for block in out.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut block[..]));
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) enum InputEvent {
    Pointer { mask: u8, x: u16, y: u16 },
    Key { keysym: u32, down: bool },
}

/// Serve one screen-sharing session over `io` until the client leaves or
/// `stop` changes to `true`. `password` is the tenant's VNC password.
pub async fn serve<S>(io: S, password: String, stop: watch::Receiver<bool>) -> Res<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    serve_with(io, password, stop, None).await
}

/// [`serve`], with a hook for Ctrl+Alt+Del.
pub async fn serve_with<S>(
    io: S,
    password: String,
    mut stop: watch::Receiver<bool>,
    sas: Option<SasHook>,
) -> Res<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut rd, mut wr) = tokio::io::split(io);
    let e = |e: std::io::Error| format!("screen share: {e}");

    // Version and security: VNC password only.
    wr.write_all(b"RFB 003.008\n").await.map_err(e)?;
    let mut version = [0u8; 12];
    rd.read_exact(&mut version).await.map_err(e)?;
    if &version[..4] != b"RFB " {
        return Err("screen share: not a VNC client".into());
    }
    wr.write_all(&[1, 2]).await.map_err(e)?;
    if rd.read_u8().await.map_err(e)? != 2 {
        return Err("screen share: client refused VNC authentication".into());
    }
    let mut challenge = [0u8; 16];
    getrandom::getrandom(&mut challenge).map_err(|e| e.to_string())?;
    wr.write_all(&challenge).await.map_err(e)?;
    let mut response = [0u8; 16];
    rd.read_exact(&mut response).await.map_err(e)?;
    if password.is_empty() || !ct_eq(&response, &vnc_response(&password, &challenge)) {
        let reason = b"Authentication failed";
        let mut m = 1u32.to_be_bytes().to_vec();
        m.extend_from_slice(&(reason.len() as u32).to_be_bytes());
        m.extend_from_slice(reason);
        let _ = wr.write_all(&m).await;
        return Err("screen share: wrong VNC password".into());
    }
    wr.write_all(&0u32.to_be_bytes()).await.map_err(e)?;
    let _shared = rd.read_u8().await.map_err(e)?;

    // ServerInit with the current display size.
    let (mut prev, mut geo) = capture_async().await?;
    let mut init = Vec::new();
    init.extend_from_slice(&(prev.w as u16).to_be_bytes());
    init.extend_from_slice(&(prev.h as u16).to_be_bytes());
    init.extend_from_slice(&[32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0]);
    let name = b"FerretLink";
    init.extend_from_slice(&(name.len() as u32).to_be_bytes());
    init.extend_from_slice(name);
    wr.write_all(&init).await.map_err(e)?;

    // Input injection runs on its own thread (some platforms need a stable thread).
    let (input_tx, input_rx) = std_mpsc::channel::<InputEvent>();
    let (geo_tx, geo_rx) = watch::channel(geo);
    std::thread::spawn(move || inject(input_rx, geo_rx, sas));

    // Client messages update shared state for the frame loop.
    let (state_tx, mut state_rx) = tokio::sync::mpsc::unbounded_channel::<ClientMsg>();
    let reader = tokio::spawn(async move {
        let r = read_client(&mut rd, &state_tx, &input_tx).await;
        let _ = state_tx.send(ClientMsg::Gone);
        r
    });

    let mut pf = PixelFormat::native();
    let mut zrle = false;
    let mut desktop_size = false;
    let mut zlib = flate2::Compress::new(flate2::Compression::fast(), true);
    let mut pending: Option<bool> = None; // Some(incremental)
    let mut sent_first = false;

    let result = 'frames: loop {
        // Wait for something to do.
        let msg = if pending.is_some() {
            state_rx.try_recv().ok()
        } else {
            tokio::select! {
                m = state_rx.recv() => Some(m.unwrap_or(ClientMsg::Gone)),
                _ = stop.changed() => break Ok(()),
            }
        };
        match msg {
            Some(ClientMsg::Gone) => break Ok(()),
            Some(ClientMsg::PixelFormat(p)) => {
                pf = p;
                sent_first = false;
                continue;
            }
            Some(ClientMsg::Encodings(list)) => {
                zrle = list.contains(&ENC_ZRLE);
                desktop_size = list.contains(&ENC_DESKTOP_SIZE);
                continue;
            }
            Some(ClientMsg::Update { incremental }) => {
                pending = Some(pending.unwrap_or(true) && incremental);
                continue;
            }
            Some(ClientMsg::Error(err)) => break Err(err),
            None => {}
        }
        if *stop.borrow() {
            break Ok(());
        }

        let incremental = pending.unwrap_or(true) && sent_first;
        let (frame, g) = match capture_async().await {
            Ok(f) => f,
            Err(err) => break Err(err),
        };
        geo = g;
        let _ = geo_tx.send(geo);

        let mut rects: Vec<(usize, usize, usize, usize)> = Vec::new();
        let resized = frame.w != prev.w || frame.h != prev.h;
        if resized || !incremental {
            for ty in (0..frame.h).step_by(TILE) {
                for tx in (0..frame.w).step_by(TILE) {
                    rects.push((tx, ty, TILE.min(frame.w - tx), TILE.min(frame.h - ty)));
                }
            }
        } else {
            for ty in (0..frame.h).step_by(TILE) {
                for tx in (0..frame.w).step_by(TILE) {
                    let (w, h) = (TILE.min(frame.w - tx), TILE.min(frame.h - ty));
                    if tile_changed(&prev, &frame, tx, ty, w, h) {
                        rects.push((tx, ty, w, h));
                    }
                }
            }
        }

        if rects.is_empty() {
            // Nothing changed: keep the request open and look again shortly.
            prev = frame;
            tokio::select! {
                _ = tokio::time::sleep(FRAME_INTERVAL) => {}
                _ = stop.changed() => break Ok(()),
            }
            continue;
        }

        let mut out = Vec::with_capacity(64 * 1024);
        let count = rects.len() + usize::from(resized && desktop_size);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&(count.min(u16::MAX as usize) as u16).to_be_bytes());
        if resized && desktop_size {
            out.extend_from_slice(&[0, 0, 0, 0]);
            out.extend_from_slice(&(frame.w as u16).to_be_bytes());
            out.extend_from_slice(&(frame.h as u16).to_be_bytes());
            out.extend_from_slice(&ENC_DESKTOP_SIZE.to_be_bytes());
        }
        for &(x, y, w, h) in &rects {
            for v in [x, y, w, h] {
                out.extend_from_slice(&(v as u16).to_be_bytes());
            }
            if zrle {
                out.extend_from_slice(&ENC_ZRLE.to_be_bytes());
                let mut raw = Vec::with_capacity(1 + w * h * 3);
                encode_zrle_tile(&mut raw, &frame, &pf, x, y, w, h);
                let Ok(compressed) = deflate(&mut zlib, &raw) else {
                    break 'frames Err("screen share: compression failed".into());
                };
                out.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
                out.extend_from_slice(&compressed);
            } else {
                out.extend_from_slice(&ENC_RAW.to_be_bytes());
                for row in y..y + h {
                    let i = (row * frame.w + x) * 4;
                    for px in frame.rgba[i..i + w * 4].as_chunks::<4>().0 {
                        pf.write(&mut out, px, false);
                    }
                }
            }
        }
        if let Err(err) = wr.write_all(&out).await {
            break Err(e(err));
        }
        prev = frame;
        sent_first = true;
        pending = None;
        tokio::time::sleep(FRAME_INTERVAL).await;
    };
    reader.abort();
    let _ = wr.shutdown().await;
    result
}

enum ClientMsg {
    PixelFormat(PixelFormat),
    Encodings(Vec<i32>),
    Update { incremental: bool },
    Error(String),
    Gone,
}

async fn read_client<R: AsyncRead + Unpin>(
    rd: &mut R,
    state: &tokio::sync::mpsc::UnboundedSender<ClientMsg>,
    input: &std_mpsc::Sender<InputEvent>,
) -> Res<()> {
    let e = |e: std::io::Error| e.to_string();
    loop {
        let Ok(kind) = rd.read_u8().await else {
            return Ok(());
        };
        match kind {
            0 => {
                let mut b = [0u8; 19];
                rd.read_exact(&mut b).await.map_err(e)?;
                let pf: [u8; 16] = b[3..].try_into().expect("16 bytes");
                let msg = match PixelFormat::parse(&pf) {
                    Ok(p) => ClientMsg::PixelFormat(p),
                    Err(err) => ClientMsg::Error(err),
                };
                let _ = state.send(msg);
            }
            2 => {
                let _pad = rd.read_u8().await.map_err(e)?;
                let n = rd.read_u16().await.map_err(e)?;
                let mut list = Vec::with_capacity(usize::from(n));
                for _ in 0..n {
                    list.push(rd.read_i32().await.map_err(e)?);
                }
                let _ = state.send(ClientMsg::Encodings(list));
            }
            3 => {
                let incremental = rd.read_u8().await.map_err(e)? != 0;
                let mut b = [0u8; 8];
                rd.read_exact(&mut b).await.map_err(e)?;
                let _ = state.send(ClientMsg::Update { incremental });
            }
            4 => {
                let down = rd.read_u8().await.map_err(e)? != 0;
                let _pad = rd.read_u16().await.map_err(e)?;
                let keysym = rd.read_u32().await.map_err(e)?;
                let _ = input.send(InputEvent::Key { keysym, down });
            }
            5 => {
                let mask = rd.read_u8().await.map_err(e)?;
                let x = rd.read_u16().await.map_err(e)?;
                let y = rd.read_u16().await.map_err(e)?;
                let _ = input.send(InputEvent::Pointer { mask, x, y });
            }
            6 => {
                // Clipboard from the technician: not used by VNC sessions (bounded read).
                let mut pad = [0u8; 3];
                rd.read_exact(&mut pad).await.map_err(e)?;
                let n = rd.read_u32().await.map_err(e)?;
                if n > 1024 * 1024 {
                    return Err("clipboard message too large".into());
                }
                let mut skip = vec![0u8; n as usize];
                rd.read_exact(&mut skip).await.map_err(e)?;
            }
            other => {
                let _ = state.send(ClientMsg::Error(format!("unknown client message {other}")));
                return Ok(());
            }
        }
    }
}

fn tile_changed(a: &Frame, b: &Frame, x: usize, y: usize, w: usize, h: usize) -> bool {
    (y..y + h).any(|row| {
        let i = (row * a.w + x) * 4;
        a.rgba[i..i + w * 4] != b.rgba[i..i + w * 4]
    })
}

fn encode_zrle_tile(
    out: &mut Vec<u8>,
    f: &Frame,
    pf: &PixelFormat,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) {
    // A rect is at most one 64x64 tile. Use "solid" when possible, else raw cpixels.
    let first = {
        let i = (y * f.w + x) * 4;
        [f.rgba[i], f.rgba[i + 1], f.rgba[i + 2]]
    };
    let solid = (y..y + h).all(|row| {
        let i = (row * f.w + x) * 4;
        f.rgba[i..i + w * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| p[..3] == first)
    });
    if solid {
        out.push(1);
        pf.write(out, &[first[0], first[1], first[2], 255], true);
        return;
    }
    out.push(0);
    for row in y..y + h {
        let i = (row * f.w + x) * 4;
        for px in f.rgba[i..i + w * 4].as_chunks::<4>().0 {
            pf.write(out, px, true);
        }
    }
}

fn deflate(z: &mut flate2::Compress, input: &[u8]) -> Res<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() / 2 + 64);
    let mut consumed = 0usize;
    loop {
        if out.capacity() - out.len() < 1024 {
            out.reserve(64 * 1024);
        }
        let before = z.total_in();
        z.compress_vec(&input[consumed..], &mut out, flate2::FlushCompress::Sync)
            .map_err(|e| e.to_string())?;
        consumed += (z.total_in() - before) as usize;
        // Done when all input is consumed and the flush left spare room.
        if consumed >= input.len() && out.capacity() > out.len() {
            return Ok(out);
        }
    }
}

// ---------------------------------------------------------------------------
// Input injection

pub(crate) fn inject(
    rx: std_mpsc::Receiver<InputEvent>,
    geo: watch::Receiver<Geometry>,
    sas: Option<SasHook>,
) {
    use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};
    #[cfg(windows)]
    if win_hidden::active() {
        // Backstage: input goes to the hidden desktop's windows as messages.
        let _ = &sas;
        while let Ok(ev) = rx.recv() {
            match ev {
                InputEvent::Pointer { mask, x, y } => {
                    let (px, py) = scale_point(&geo.borrow(), x, y);
                    win_hidden::pointer(mask, px, py);
                }
                InputEvent::Key { keysym, down } => win_hidden::key(keysym, down),
            }
        }
        return;
    }
    let Ok(mut enigo) = Enigo::new(&Settings::default()) else {
        return;
    };
    let mut buttons = 0u8;
    let mut held: Vec<enigo::Key> = Vec::new();
    let (mut ctrl, mut alt) = (false, false);
    while let Ok(ev) = rx.recv() {
        // Input goes to whichever desktop is active (login screen, UAC prompt…).
        #[cfg(windows)]
        win::follow_input_desktop();
        match ev {
            InputEvent::Pointer { mask, x, y } => {
                let (px, py) = scale_point(&geo.borrow(), x, y);
                let _ = enigo.move_mouse(px, py, Coordinate::Abs);
                for (bit, button) in [(1u8, Button::Left), (2, Button::Middle), (4, Button::Right)]
                {
                    let now = mask & bit != 0;
                    let was = buttons & bit != 0;
                    if now != was {
                        let dir = if now {
                            Direction::Press
                        } else {
                            Direction::Release
                        };
                        let _ = enigo.button(button, dir);
                    }
                }
                // Wheel buttons arrive as press+release pairs.
                for (bit, axis, amount) in [
                    (8u8, Axis::Vertical, -1),
                    (16, Axis::Vertical, 1),
                    (32, Axis::Horizontal, -1),
                    (64, Axis::Horizontal, 1),
                ] {
                    if mask & bit != 0 && buttons & bit == 0 {
                        let _ = enigo.scroll(amount, axis);
                    }
                }
                buttons = mask;
            }
            InputEvent::Key { keysym, down } => {
                match keysym {
                    0xffe3 | 0xffe4 => ctrl = down,
                    0xffe9 | 0xffea => alt = down,
                    0xffff if down && ctrl && alt => {
                        // Ctrl+Alt+Del can't be faked with key presses on Windows.
                        if let Some(hook) = &sas {
                            hook();
                            continue;
                        }
                    }
                    _ => {}
                }
                let Some(key) = keysym_to_key(keysym) else {
                    continue;
                };
                // Windows: enigo maps Key::Unicode through VkKeyScanExW, whose shift flag
                // ends up in the virtual-key code, so capitals and shifted symbols (A, !, @)
                // were silently dropped. Type plain characters as text instead (independent
                // of Shift state); keep real key events for Ctrl/Alt chords.
                #[cfg(windows)]
                if let enigo::Key::Unicode(c) = key {
                    if !ctrl && !alt {
                        if down {
                            let _ = enigo.text(&c.to_string());
                        }
                        continue;
                    }
                }
                // Chords: Shift is held separately, so send the base (lowercase) letter.
                #[cfg(windows)]
                let key = match key {
                    enigo::Key::Unicode(c) if c.is_ascii_uppercase() => {
                        enigo::Key::Unicode(c.to_ascii_lowercase())
                    }
                    k => k,
                };
                let dir = if down {
                    Direction::Press
                } else {
                    Direction::Release
                };
                if enigo.key(key, dir).is_ok() {
                    if down {
                        held.push(key);
                    } else {
                        held.retain(|k| *k != key);
                    }
                }
            }
        }
    }
    // Session over: let go of anything still held so the user isn't stuck.
    for k in held {
        let _ = enigo.key(k, Direction::Release);
    }
    for (bit, button) in [(1u8, Button::Left), (2, Button::Middle), (4, Button::Right)] {
        if buttons & bit != 0 {
            let _ = enigo.button(button, Direction::Release);
        }
    }
}

/// Map a point in the captured frame to logical screen coordinates.
fn scale_point(g: &Geometry, x: u16, y: u16) -> (i32, i32) {
    let lx = u64::from(x) * u64::from(g.logical_w) / u64::from(g.frame_w);
    let ly = u64::from(y) * u64::from(g.logical_h) / u64::from(g.frame_h);
    (g.origin_x + lx as i32, g.origin_y + ly as i32)
}

fn keysym_to_key(ks: u32) -> Option<enigo::Key> {
    use enigo::Key;
    Some(match ks {
        0xff08 => Key::Backspace,
        0xff09 => Key::Tab,
        0xff0d | 0xff8d => Key::Return,
        0xff1b => Key::Escape,
        0xffff => Key::Delete,
        0xff50 => Key::Home,
        0xff51 => Key::LeftArrow,
        0xff52 => Key::UpArrow,
        0xff53 => Key::RightArrow,
        0xff54 => Key::DownArrow,
        0xff55 => Key::PageUp,
        0xff56 => Key::PageDown,
        0xff57 => Key::End,
        #[cfg(not(target_os = "macos"))]
        0xff63 => Key::Insert,
        #[cfg(not(target_os = "macos"))]
        0xff61 => Key::PrintScr,
        0xffe1 => Key::LShift,
        0xffe2 => Key::RShift,
        0xffe3 => Key::LControl,
        0xffe4 => Key::RControl,
        0xffe5 => Key::CapsLock,
        0xffe9 | 0xffea => Key::Alt,
        0xffeb | 0xffec => Key::Meta,
        0xffbe => Key::F1,
        0xffbf => Key::F2,
        0xffc0 => Key::F3,
        0xffc1 => Key::F4,
        0xffc2 => Key::F5,
        0xffc3 => Key::F6,
        0xffc4 => Key::F7,
        0xffc5 => Key::F8,
        0xffc6 => Key::F9,
        0xffc7 => Key::F10,
        0xffc8 => Key::F11,
        0xffc9 => Key::F12,
        0x20 => Key::Space,
        0x21..=0xff => Key::Unicode(char::from_u32(ks)?),
        0x0100_0000..=0x0110_ffff => Key::Unicode(char::from_u32(ks - 0x0100_0000)?),
        _ => return None,
    })
}
