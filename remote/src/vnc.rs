//! VNC (RFB 3.8) client.
//!
//! Security types: Apple Remote Desktop (30, macOS username + password),
//! VNC password (2) and None (1). Encodings: ZRLE, CopyRect, Raw and the
//! DesktopSize pseudo-encoding. Pixels are requested as 32-bit RGBX.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{Event, Input, Params};

const ENC_RAW: i32 = 0;
const ENC_COPYRECT: i32 = 1;
const ENC_ZRLE: i32 = 16;
const ENC_DESKTOP_SIZE: i32 = -223;

type Writer = Arc<Mutex<TcpStream>>;

/// Run a session until it ends. Returns `Ok` on a normal disconnect.
pub fn run(
    params: Params,
    inputs: Receiver<Input>,
    mut on_event: impl FnMut(Event) + Send + 'static,
) -> Result<(), String> {
    let mut stream = TcpStream::connect(("127.0.0.1", params.local_port))
        .map_err(|e| format!("Couldn't connect: {e}"))?;
    stream.set_nodelay(true).ok();
    let (width, height) = handshake(&mut stream, &params)?;
    on_event(Event::Connected { width, height });

    let writer: Writer = Arc::new(Mutex::new(stream.try_clone().map_err(|e| e.to_string())?));
    let shutdown = stream.try_clone().map_err(|e| e.to_string())?;

    let (done_tx, done_rx) = mpsc::channel();
    let reader_writer = writer.clone();
    std::thread::spawn(move || {
        let mut reader = Reader::new(stream, width, height);
        let _ = done_tx.send(reader.run(&reader_writer, &mut on_event));
    });

    let mut buttons: u8 = 0;
    let mut pos = (0u16, 0u16);
    loop {
        match done_rx.try_recv() {
            Ok(result) => return result,
            Err(mpsc::TryRecvError::Disconnected) => return Err("The remote session ended.".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let input = match inputs.recv_timeout(Duration::from_millis(100)) {
            Ok(i) => i,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => Input::Disconnect,
        };
        let mut msgs: Vec<Vec<u8>> = Vec::new();
        match input {
            Input::Disconnect => {
                let _ = shutdown.shutdown(Shutdown::Both);
                return Ok(());
            }
            Input::MouseMove { x, y } => {
                pos = (x, y);
                msgs.push(pointer(buttons, pos));
            }
            Input::MouseButton { button, down } => {
                let bit = match button {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    _ => 0,
                };
                if down {
                    buttons |= bit;
                } else {
                    buttons &= !bit;
                }
                msgs.push(pointer(buttons, pos));
            }
            Input::Wheel { vertical, units } => {
                let bit = match (vertical, units > 0) {
                    (true, true) => 8,
                    (true, false) => 16,
                    (false, false) => 32,
                    (false, true) => 64,
                };
                let clicks = (units.unsigned_abs() / 40).clamp(1, 5);
                for _ in 0..clicks {
                    msgs.push(pointer(buttons | bit, pos));
                    msgs.push(pointer(buttons, pos));
                }
            }
            Input::Key { keysym, down, .. } => {
                if keysym != 0 {
                    let mut m = vec![4, u8::from(down), 0, 0];
                    m.extend_from_slice(&keysym.to_be_bytes());
                    msgs.push(m);
                }
            }
            Input::ReleaseAll => {
                buttons = 0;
                msgs.push(pointer(buttons, pos));
            }
        }
        let mut w = writer.lock().unwrap();
        for m in msgs {
            if w.write_all(&m).is_err() {
                return Err("The remote session ended.".into());
            }
        }
    }
}

fn pointer(mask: u8, (x, y): (u16, u16)) -> Vec<u8> {
    let mut m = vec![5, mask];
    m.extend_from_slice(&x.to_be_bytes());
    m.extend_from_slice(&y.to_be_bytes());
    m
}

// ---------------------------------------------------------------------------
// Handshake

fn rd<const N: usize>(s: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0u8; N];
    s.read_exact(&mut b)?;
    Ok(b)
}
fn rd_u8(s: &mut impl Read) -> io::Result<u8> {
    Ok(rd::<1>(s)?[0])
}
fn rd_u16(s: &mut impl Read) -> io::Result<u16> {
    Ok(u16::from_be_bytes(rd(s)?))
}
fn rd_u32(s: &mut impl Read) -> io::Result<u32> {
    Ok(u32::from_be_bytes(rd(s)?))
}
fn rd_vec(s: &mut impl Read, n: usize) -> io::Result<Vec<u8>> {
    let mut v = vec![0u8; n];
    s.read_exact(&mut v)?;
    Ok(v)
}
fn rd_reason(s: &mut impl Read) -> String {
    rd_u32(s)
        .ok()
        .filter(|n| *n < 4096)
        .and_then(|n| rd_vec(s, n as usize).ok())
        .map(|v| String::from_utf8_lossy(&v).into_owned())
        .unwrap_or_default()
}

fn handshake(s: &mut TcpStream, p: &Params) -> Result<(u16, u16), String> {
    let e = |e: io::Error| format!("VNC handshake failed: {e}");
    let version = rd::<12>(s).map_err(e)?;
    if &version[..4] != b"RFB " {
        return Err("The remote service isn't a VNC server.".into());
    }
    s.write_all(b"RFB 003.008\n").map_err(e)?;

    let n = rd_u8(s).map_err(e)?;
    if n == 0 {
        return Err(format!(
            "The VNC server refused the connection: {}",
            rd_reason(s)
        ));
    }
    let types = rd_vec(s, n as usize).map_err(e)?;
    let has = |t: u8| types.contains(&t);
    let chosen = if has(30) && !p.username.is_empty() {
        30
    } else if has(2) && !p.password.is_empty() {
        2
    } else if has(1) {
        1
    } else if has(30) {
        return Err("This computer needs a username and password (macOS account).".into());
    } else if has(2) {
        return Err("This VNC server needs a password.".into());
    } else {
        return Err(format!("Unsupported VNC security types: {types:?}"));
    };
    s.write_all(&[chosen]).map_err(e)?;
    match chosen {
        2 => vnc_auth(s, &p.password).map_err(e)?,
        30 => ard_auth(s, &p.username, &p.password).map_err(e)?,
        _ => {}
    }
    if rd_u32(s).map_err(e)? != 0 {
        let reason = rd_reason(s);
        return Err(if reason.is_empty() {
            "Sign-in failed. Check the username and password.".into()
        } else {
            format!("Sign-in failed: {reason}")
        });
    }

    // ClientInit (shared session), then ServerInit.
    s.write_all(&[1]).map_err(e)?;
    let width = rd_u16(s).map_err(e)?;
    let height = rd_u16(s).map_err(e)?;
    let _server_pixel_format = rd::<16>(s).map_err(e)?;
    let _name = rd_reason(s);

    // 32 bpp, depth 24, little endian, true colour, R/G/B in the low three bytes.
    let mut pf = vec![0u8, 0, 0, 0, 32, 24, 0, 1];
    for max in [255u16, 255, 255] {
        pf.extend_from_slice(&max.to_be_bytes());
    }
    pf.extend_from_slice(&[0, 8, 16, 0, 0, 0]);
    s.write_all(&pf).map_err(e)?;

    let encodings = [ENC_ZRLE, ENC_COPYRECT, ENC_RAW, ENC_DESKTOP_SIZE];
    let mut se = vec![2u8, 0];
    se.extend_from_slice(&(encodings.len() as u16).to_be_bytes());
    for enc in encodings {
        se.extend_from_slice(&enc.to_be_bytes());
    }
    s.write_all(&se).map_err(e)?;
    s.write_all(&update_request(false, width, height))
        .map_err(e)?;
    Ok((width, height))
}

fn update_request(incremental: bool, w: u16, h: u16) -> Vec<u8> {
    let mut m = vec![3, u8::from(incremental), 0, 0, 0, 0];
    m.extend_from_slice(&w.to_be_bytes());
    m.extend_from_slice(&h.to_be_bytes());
    m
}

fn random_bytes(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    getrandom::getrandom(&mut v).expect("system random number generator");
    v
}

/// Classic VNC authentication: DES-encrypt the challenge with the password.
fn vnc_auth(s: &mut TcpStream, password: &str) -> io::Result<()> {
    use des::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let mut challenge = rd::<16>(s)?;
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(password.bytes()) {
        *k = b.reverse_bits();
    }
    let cipher = des::Des::new_from_slice(&key).map_err(io::Error::other)?;
    for block in challenge.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut block[..]));
    }
    s.write_all(&challenge)
}

/// Apple Remote Desktop authentication (Diffie-Hellman + AES-128-ECB).
fn ard_auth(s: &mut TcpStream, username: &str, password: &str) -> io::Result<()> {
    use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    use md5::{Digest, Md5};
    use num_bigint::BigUint;

    let generator = rd_u16(s)?;
    let key_len = rd_u16(s)? as usize;
    let prime = BigUint::from_bytes_be(&rd_vec(s, key_len)?);
    let server_pub = BigUint::from_bytes_be(&rd_vec(s, key_len)?);

    let private = BigUint::from_bytes_be(&random_bytes(key_len));
    let public = BigUint::from(generator).modpow(&private, &prime);
    let shared = server_pub.modpow(&private, &prime);
    let pad = |n: &BigUint| {
        let b = n.to_bytes_be();
        let mut out = vec![0u8; key_len.saturating_sub(b.len())];
        out.extend_from_slice(&b);
        out
    };
    let key = Md5::digest(pad(&shared));

    let mut creds = random_bytes(128);
    for (field, value) in [(0usize, username), (64usize, password)] {
        let bytes: Vec<u8> = value.bytes().take(63).collect();
        creds[field..field + bytes.len()].copy_from_slice(&bytes);
        creds[field + bytes.len()] = 0;
    }
    let cipher = aes::Aes128::new_from_slice(&key).map_err(io::Error::other)?;
    for block in creds.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(&mut block[..]));
    }
    s.write_all(&creds)?;
    s.write_all(&pad(&public))
}

// ---------------------------------------------------------------------------
// Framebuffer updates

struct Reader {
    s: io::BufReader<TcpStream>,
    w: u16,
    h: u16,
    fb: Vec<u8>,
    zlib: flate2::Decompress,
}

#[derive(Clone, Copy)]
struct Rect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

impl Reader {
    fn new(s: TcpStream, w: u16, h: u16) -> Self {
        Self {
            s: io::BufReader::with_capacity(256 * 1024, s),
            w,
            h,
            fb: vec![0; usize::from(w) * usize::from(h) * 4],
            zlib: flate2::Decompress::new(true),
        }
    }

    fn run(&mut self, writer: &Writer, on_event: &mut impl FnMut(Event)) -> Result<(), String> {
        let min_interval = Duration::from_millis(33);
        loop {
            let started = Instant::now();
            let msg = match rd_u8(&mut self.s) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err("The remote session ended.".into())
                }
                Err(_) => return Ok(()),
            };
            match msg {
                0 => {
                    let dirty = self.update(on_event).map_err(|e| format!("VNC: {e}"))?;
                    if let Some(r) = dirty {
                        on_event(self.extract(r));
                    }
                    if let Some(rest) = min_interval.checked_sub(started.elapsed()) {
                        std::thread::sleep(rest);
                    }
                    let req = update_request(true, self.w, self.h);
                    if writer.lock().unwrap().write_all(&req).is_err() {
                        return Ok(());
                    }
                }
                1 => {
                    let _ = rd::<1>(&mut self.s).map_err(|e| e.to_string())?;
                    let _first = rd_u16(&mut self.s).map_err(|e| e.to_string())?;
                    let n = rd_u16(&mut self.s).map_err(|e| e.to_string())?;
                    rd_vec(&mut self.s, usize::from(n) * 6).map_err(|e| e.to_string())?;
                }
                2 => {} // bell
                3 => {
                    let _ = rd::<3>(&mut self.s).map_err(|e| e.to_string())?;
                    let n = rd_u32(&mut self.s).map_err(|e| e.to_string())?;
                    rd_vec(&mut self.s, n as usize).map_err(|e| e.to_string())?;
                }
                other => return Err(format!("VNC: unexpected server message {other}")),
            }
        }
    }

    fn update(&mut self, on_event: &mut impl FnMut(Event)) -> io::Result<Option<Rect>> {
        let _pad = rd_u8(&mut self.s)?;
        let n = rd_u16(&mut self.s)?;
        let mut dirty: Option<Rect> = None;
        for _ in 0..n {
            let r = Rect {
                x: rd_u16(&mut self.s)?,
                y: rd_u16(&mut self.s)?,
                w: rd_u16(&mut self.s)?,
                h: rd_u16(&mut self.s)?,
            };
            let enc = i32::from_be_bytes(rd(&mut self.s)?);
            match enc {
                ENC_RAW => self.raw(r)?,
                ENC_COPYRECT => self.copy_rect(r)?,
                ENC_ZRLE => self.zrle(r)?,
                ENC_DESKTOP_SIZE => {
                    self.w = r.w;
                    self.h = r.h;
                    self.fb = vec![0; usize::from(r.w) * usize::from(r.h) * 4];
                    on_event(Event::Connected {
                        width: r.w,
                        height: r.h,
                    });
                    dirty = Some(Rect {
                        x: 0,
                        y: 0,
                        w: r.w,
                        h: r.h,
                    });
                    continue;
                }
                other => return Err(io::Error::other(format!("unsupported encoding {other}"))),
            }
            if r.w == 0 || r.h == 0 {
                continue;
            }
            dirty = Some(match dirty {
                None => r,
                Some(d) => {
                    let x0 = d.x.min(r.x);
                    let y0 = d.y.min(r.y);
                    let x1 = (d.x + d.w).max(r.x + r.w);
                    let y1 = (d.y + d.h).max(r.y + r.h);
                    Rect {
                        x: x0,
                        y: y0,
                        w: x1 - x0,
                        h: y1 - y0,
                    }
                }
            });
        }
        Ok(dirty)
    }

    fn put(&mut self, x: usize, y: usize, rgb: [u8; 3]) {
        if x < usize::from(self.w) && y < usize::from(self.h) {
            let i = (y * usize::from(self.w) + x) * 4;
            self.fb[i..i + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }

    fn raw(&mut self, r: Rect) -> io::Result<()> {
        let data = rd_vec(&mut self.s, usize::from(r.w) * usize::from(r.h) * 4)?;
        for row in 0..usize::from(r.h) {
            for col in 0..usize::from(r.w) {
                let i = (row * usize::from(r.w) + col) * 4;
                self.put(
                    usize::from(r.x) + col,
                    usize::from(r.y) + row,
                    [data[i], data[i + 1], data[i + 2]],
                );
            }
        }
        Ok(())
    }

    fn copy_rect(&mut self, r: Rect) -> io::Result<()> {
        let sx = usize::from(rd_u16(&mut self.s)?);
        let sy = usize::from(rd_u16(&mut self.s)?);
        let (w, fw) = (usize::from(r.w), usize::from(self.w));
        if sx + w > fw || sy + usize::from(r.h) > usize::from(self.h) || usize::from(r.x) + w > fw {
            return Ok(());
        }
        let mut tmp = Vec::with_capacity(w * usize::from(r.h) * 4);
        for row in 0..usize::from(r.h) {
            let i = ((sy + row) * fw + sx) * 4;
            tmp.extend_from_slice(&self.fb[i..i + w * 4]);
        }
        for row in 0..usize::from(r.h) {
            let dy = usize::from(r.y) + row;
            if dy >= usize::from(self.h) {
                break;
            }
            let i = (dy * fw + usize::from(r.x)) * 4;
            self.fb[i..i + w * 4].copy_from_slice(&tmp[row * w * 4..(row + 1) * w * 4]);
        }
        Ok(())
    }

    fn zrle(&mut self, r: Rect) -> io::Result<()> {
        let len = rd_u32(&mut self.s)? as usize;
        let compressed = rd_vec(&mut self.s, len)?;
        let data = self.inflate(&compressed)?;
        let mut c = io::Cursor::new(data.as_slice());
        for ty in (0..r.h).step_by(64) {
            for tx in (0..r.w).step_by(64) {
                let tw = usize::from((r.w - tx).min(64));
                let th = usize::from((r.h - ty).min(64));
                let ox = usize::from(r.x + tx);
                let oy = usize::from(r.y + ty);
                self.zrle_tile(&mut c, ox, oy, tw, th)?;
            }
        }
        Ok(())
    }

    fn inflate(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(input.len() * 4 + 1024);
        let mut consumed = 0;
        while consumed < input.len() {
            if out.capacity() - out.len() < 64 * 1024 {
                out.reserve(256 * 1024);
            }
            let before_in = self.zlib.total_in();
            self.zlib
                .decompress_vec(&input[consumed..], &mut out, flate2::FlushDecompress::Sync)
                .map_err(io::Error::other)?;
            let used = (self.zlib.total_in() - before_in) as usize;
            consumed += used;
            if used == 0 && out.capacity() > out.len() {
                break;
            }
        }
        // Drain any output still buffered in the decompressor.
        loop {
            out.reserve(64 * 1024);
            let before = out.len();
            self.zlib
                .decompress_vec(&[], &mut out, flate2::FlushDecompress::Sync)
                .map_err(io::Error::other)?;
            if out.len() == before {
                break;
            }
        }
        Ok(out)
    }

    fn zrle_tile(
        &mut self,
        c: &mut io::Cursor<&[u8]>,
        ox: usize,
        oy: usize,
        tw: usize,
        th: usize,
    ) -> io::Result<()> {
        let cpixel = |c: &mut io::Cursor<&[u8]>| -> io::Result<[u8; 3]> { rd::<3>(c) };
        let sub = rd_u8(c)?;
        match sub {
            0 => {
                for y in 0..th {
                    for x in 0..tw {
                        let p = cpixel(c)?;
                        self.put(ox + x, oy + y, p);
                    }
                }
            }
            1 => {
                let p = cpixel(c)?;
                for y in 0..th {
                    for x in 0..tw {
                        self.put(ox + x, oy + y, p);
                    }
                }
            }
            2..=16 => {
                let palette: Vec<[u8; 3]> =
                    (0..sub).map(|_| cpixel(c)).collect::<io::Result<_>>()?;
                let bits = match sub {
                    2 => 1,
                    3 | 4 => 2,
                    _ => 4,
                };
                let mask = (1u8 << bits) - 1;
                for y in 0..th {
                    let mut byte = 0u8;
                    let mut left = 0;
                    for x in 0..tw {
                        if left == 0 {
                            byte = rd_u8(c)?;
                            left = 8;
                        }
                        left -= bits;
                        let idx = usize::from((byte >> left) & mask);
                        let p = *palette
                            .get(idx)
                            .ok_or_else(|| io::Error::other("bad palette index"))?;
                        self.put(ox + x, oy + y, p);
                    }
                }
            }
            128 => {
                let mut i = 0;
                while i < tw * th {
                    let p = cpixel(c)?;
                    let run = run_length(c)?;
                    for k in i..(i + run).min(tw * th) {
                        self.put(ox + k % tw, oy + k / tw, p);
                    }
                    i += run;
                }
            }
            130..=255 => {
                let palette: Vec<[u8; 3]> = (0..sub - 128)
                    .map(|_| cpixel(c))
                    .collect::<io::Result<_>>()?;
                let mut i = 0;
                while i < tw * th {
                    let b = rd_u8(c)?;
                    let p = *palette
                        .get(usize::from(b & 0x7f))
                        .ok_or_else(|| io::Error::other("bad palette index"))?;
                    let run = if b & 0x80 != 0 { run_length(c)? } else { 1 };
                    for k in i..(i + run).min(tw * th) {
                        self.put(ox + k % tw, oy + k / tw, p);
                    }
                    i += run;
                }
            }
            other => return Err(io::Error::other(format!("bad ZRLE subencoding {other}"))),
        }
        Ok(())
    }

    fn extract(&self, r: Rect) -> Event {
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(self.h);
        let (x, y) = (r.x.min(x1), r.y.min(y1));
        let (w, h) = (x1 - x, y1 - y);
        let stride = usize::from(self.w) * 4;
        let mut rgba = Vec::with_capacity(usize::from(w) * usize::from(h) * 4);
        for row in usize::from(y)..usize::from(y1) {
            let i = row * stride + usize::from(x) * 4;
            rgba.extend_from_slice(&self.fb[i..i + usize::from(w) * 4]);
        }
        Event::Frame { x, y, w, h, rgba }
    }
}

fn run_length(c: &mut impl Read) -> io::Result<usize> {
    let mut run = 1usize;
    loop {
        let b = rd_u8(c)?;
        run += usize::from(b);
        if b != 255 {
            return Ok(run);
        }
    }
}
