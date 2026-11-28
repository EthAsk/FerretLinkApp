//! Embedded remote desktop clients for the FerretLink viewer.
//!
//! Each client connects through a local tunnel port, keeps an RGBA
//! framebuffer, reports dirty rectangles and sends mouse and keyboard input.
//! Sessions run on their own threads.

pub mod rdp;
pub mod vnc;

/// Connection settings. Credentials are used once and never stored.
pub struct Params {
    pub local_port: u16,
    pub username: String,
    pub password: String,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
}

/// Input from the viewer window.
#[derive(Debug, Clone)]
pub enum Input {
    MouseMove {
        x: u16,
        y: u16,
    },
    /// `button` uses the DOM numbering (0 left, 1 middle, 2 right, 3 back, 4 forward).
    MouseButton {
        button: u8,
        down: bool,
    },
    /// Positive `units` scroll up (vertical) or right (horizontal).
    Wheel {
        vertical: bool,
        units: i16,
    },
    /// `scancode` is PC/AT set 1 (0xE000 for extended keys), used by RDP;
    /// `keysym` is the X11 keysym, used by VNC.
    Key {
        scancode: u16,
        keysym: u32,
        down: bool,
    },
    ReleaseAll,
    Disconnect,
}

/// Output to the viewer window.
pub enum Event {
    /// Session established, or the remote screen changed size.
    Connected { width: u16, height: u16 },
    /// A dirty rectangle of RGBA pixels.
    Frame {
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        rgba: Vec<u8>,
    },
}
