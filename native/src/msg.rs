//! The messages inside a native session (sealed by [`crate::Session`]), and
//! length-prefixed framing for byte streams (the device's pipe to its screen
//! helper).

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest framed message.
pub const MAX_FRAME: usize = 16 << 20;

/// Largest clipboard text carried either way.
pub const MAX_CLIPBOARD: usize = 256 * 1024;

/// Picture quality the technician asks for (`ToDevice::Quality`).
pub const QUALITY_LOW: u8 = 0;
pub const QUALITY_NORMAL: u8 = 1;
pub const QUALITY_HIGH: u8 = 2;

/// Device -> app.
#[derive(Debug, Clone, PartialEq)]
pub enum ToApp {
    /// The video starting, or changing size. `codec` is a WebCodecs codec
    /// string such as `avc1.42e028`.
    Init {
        width: u16,
        height: u16,
        codec: String,
    },
    /// H.264 in Annex B form. `ts` is microseconds since the session began.
    Video { key: bool, ts: u64, data: Vec<u8> },
    /// Something to show the technician (e.g. why the session ended).
    Notice(String),
    /// The device's displays, and which one is being sent.
    Screens { current: u8, list: Vec<Screen> },
    /// Signed-in sessions (several on a terminal server), and which one this
    /// is.
    Sessions { current: u32, list: Vec<UserSession> },
    /// Terminal output (a shell session instead of video: macOS backstage).
    Term(Vec<u8>),
    /// The device's clipboard text, in answer to `ToDevice::GetClipboard`.
    Clipboard(String),
    /// The person at the computer ended the session: don't reconnect.
    Stopped,
}

/// One display, in desktop pixels.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Screen {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub primary: bool,
}

/// A Windows session with someone signed in to it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UserSession {
    pub id: u32,
    pub user: String,
    /// The physical console (vs remote desktop).
    pub console: bool,
    /// Someone is connected to it (vs disconnected but still signed in).
    pub active: bool,
}

/// App -> device. Pointer and keys use the same meanings as VNC: a button
/// mask (1 left, 2 middle, 4 right, 8/16 wheel up/down, 32/64 left/right)
/// and X11 keysyms.
#[derive(Debug, Clone, PartialEq)]
pub enum ToDevice {
    Pointer { mask: u8, x: u16, y: u16 },
    Key { down: bool, keysym: u32 },
    /// Send a key frame (the decoder lost its place).
    Keyframe,
    /// Send this display instead (index into `ToApp::Screens`).
    SelectScreen(u8),
    /// Typed into a shell session.
    TermInput(Vec<u8>),
    /// The technician's terminal size.
    TermSize { cols: u16, rows: u16 },
    /// One of the `QUALITY_*` values.
    Quality(u8),
    /// Put this text on the device's clipboard.
    SetClipboard(String),
    /// Send back the device's clipboard text.
    GetClipboard,
}

impl ToApp {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToApp::Init {
                width,
                height,
                codec,
            } => {
                let mut v = vec![1];
                v.extend_from_slice(&width.to_le_bytes());
                v.extend_from_slice(&height.to_le_bytes());
                v.extend_from_slice(codec.as_bytes());
                v
            }
            ToApp::Video { key, ts, data } => {
                let mut v = Vec::with_capacity(10 + data.len());
                v.push(2);
                v.push(u8::from(*key));
                v.extend_from_slice(&ts.to_le_bytes());
                v.extend_from_slice(data);
                v
            }
            ToApp::Notice(t) => {
                let mut v = vec![3];
                v.extend_from_slice(t.as_bytes());
                v
            }
            ToApp::Screens { current, list } => {
                let mut v = vec![4, *current];
                v.extend_from_slice(&serde_json::to_vec(list).unwrap_or_default());
                v
            }
            ToApp::Sessions { current, list } => {
                let mut v = vec![5];
                v.extend_from_slice(&current.to_le_bytes());
                v.extend_from_slice(&serde_json::to_vec(list).unwrap_or_default());
                v
            }
            ToApp::Term(b) => {
                let mut v = vec![6];
                v.extend_from_slice(b);
                v
            }
            ToApp::Clipboard(t) => {
                let mut v = vec![7];
                v.extend_from_slice(t.as_bytes());
                v
            }
            ToApp::Stopped => vec![8],
        }
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        match *b.first()? {
            1 if b.len() >= 5 => Some(ToApp::Init {
                width: u16::from_le_bytes([b[1], b[2]]),
                height: u16::from_le_bytes([b[3], b[4]]),
                codec: String::from_utf8(b[5..].to_vec()).ok()?,
            }),
            2 if b.len() >= 10 => Some(ToApp::Video {
                key: b[1] != 0,
                ts: u64::from_le_bytes(b[2..10].try_into().ok()?),
                data: b[10..].to_vec(),
            }),
            3 => Some(ToApp::Notice(String::from_utf8_lossy(&b[1..]).into_owned())),
            4 if b.len() >= 2 => Some(ToApp::Screens {
                current: b[1],
                list: serde_json::from_slice(&b[2..]).ok()?,
            }),
            5 if b.len() >= 5 => Some(ToApp::Sessions {
                current: u32::from_le_bytes(b[1..5].try_into().ok()?),
                list: serde_json::from_slice(&b[5..]).ok()?,
            }),
            6 => Some(ToApp::Term(b[1..].to_vec())),
            7 if b.len() <= 1 + MAX_CLIPBOARD => {
                Some(ToApp::Clipboard(String::from_utf8(b[1..].to_vec()).ok()?))
            }
            8 if b.len() == 1 => Some(ToApp::Stopped),
            _ => None,
        }
    }
}

impl ToDevice {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToDevice::Pointer { mask, x, y } => {
                let mut v = vec![16, *mask];
                v.extend_from_slice(&x.to_le_bytes());
                v.extend_from_slice(&y.to_le_bytes());
                v
            }
            ToDevice::Key { down, keysym } => {
                let mut v = vec![17, u8::from(*down)];
                v.extend_from_slice(&keysym.to_le_bytes());
                v
            }
            ToDevice::Keyframe => vec![18],
            ToDevice::SelectScreen(i) => vec![19, *i],
            ToDevice::TermInput(b) => {
                let mut v = vec![20];
                v.extend_from_slice(b);
                v
            }
            ToDevice::TermSize { cols, rows } => {
                let mut v = vec![21];
                v.extend_from_slice(&cols.to_le_bytes());
                v.extend_from_slice(&rows.to_le_bytes());
                v
            }
            ToDevice::Quality(q) => vec![22, *q],
            ToDevice::SetClipboard(t) => {
                let mut v = vec![23];
                v.extend_from_slice(t.as_bytes());
                v
            }
            ToDevice::GetClipboard => vec![24],
        }
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        match *b.first()? {
            16 if b.len() == 6 => Some(ToDevice::Pointer {
                mask: b[1],
                x: u16::from_le_bytes([b[2], b[3]]),
                y: u16::from_le_bytes([b[4], b[5]]),
            }),
            17 if b.len() == 6 => Some(ToDevice::Key {
                down: b[1] != 0,
                keysym: u32::from_le_bytes(b[2..6].try_into().ok()?),
            }),
            18 => Some(ToDevice::Keyframe),
            19 if b.len() == 2 => Some(ToDevice::SelectScreen(b[1])),
            20 => Some(ToDevice::TermInput(b[1..].to_vec())),
            21 if b.len() == 5 => Some(ToDevice::TermSize {
                cols: u16::from_le_bytes([b[1], b[2]]),
                rows: u16::from_le_bytes([b[3], b[4]]),
            }),
            22 if b.len() == 2 && b[1] <= QUALITY_HIGH => Some(ToDevice::Quality(b[1])),
            23 if b.len() <= 1 + MAX_CLIPBOARD => Some(ToDevice::SetClipboard(
                String::from_utf8(b[1..].to_vec()).ok()?,
            )),
            24 if b.len() == 1 => Some(ToDevice::GetClipboard),
            _ => None,
        }
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, b: &[u8]) -> std::io::Result<()> {
    w.write_all(&(b.len() as u32).to_le_bytes()).await?;
    w.write_all(b).await?;
    w.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut b = vec![0u8; len];
    r.read_exact(&mut b).await?;
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        for m in [
            ToApp::Init {
                width: 1920,
                height: 1080,
                codec: "avc1.42e028".into(),
            },
            ToApp::Video {
                key: true,
                ts: 123456,
                data: vec![0, 0, 0, 1, 0x67],
            },
            ToApp::Notice("bye".into()),
            ToApp::Term(b"\x1b[1mhi\x1b[0m".to_vec()),
            ToApp::Clipboard("copied £ text".into()),
            ToApp::Stopped,
            ToApp::Screens {
                current: 1,
                list: vec![Screen {
                    x: -1920,
                    y: 0,
                    w: 1920,
                    h: 1080,
                    primary: false,
                }],
            },
            ToApp::Sessions {
                current: 3,
                list: vec![UserSession {
                    id: 3,
                    user: "CORP\\sam".into(),
                    console: false,
                    active: true,
                }],
            },
        ] {
            assert_eq!(ToApp::decode(&m.encode()), Some(m));
        }
        for m in [
            ToDevice::Pointer {
                mask: 5,
                x: 100,
                y: 2000,
            },
            ToDevice::Key {
                down: true,
                keysym: 0xffe3,
            },
            ToDevice::Keyframe,
            ToDevice::SelectScreen(2),
            ToDevice::TermInput(b"ls -la\r".to_vec()),
            ToDevice::TermSize { cols: 120, rows: 40 },
            ToDevice::Quality(QUALITY_LOW),
            ToDevice::SetClipboard("paste me".into()),
            ToDevice::GetClipboard,
        ] {
            assert_eq!(ToDevice::decode(&m.encode()), Some(m));
        }
        assert_eq!(ToDevice::decode(&[16, 1]), None);
        assert_eq!(ToDevice::decode(&[22, 9]), None);
        let long = ToDevice::SetClipboard("x".repeat(MAX_CLIPBOARD + 1));
        assert_eq!(ToDevice::decode(&long.encode()), None);
    }
}
