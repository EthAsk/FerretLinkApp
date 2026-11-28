//! Screen capture for native remote access on Windows.
//!
//! Desktop Duplication (DXGI) hands over a new frame only when the screen
//! changes, straight from the compositor. It stops working when the desktop
//! switches (lock screen, UAC prompt), so it's set up again on the new one,
//! and while it can't be, frames come from GDI instead. Either way the pixels
//! land in a [`Canvas`] (a GDI DIB section) so the mouse pointer can be drawn
//! in with the system's own cursor drawing.

use std::time::{Duration, Instant};

use windows::core::Interface;
use ferretlink_native::msg::Screen;
use windows::core::BOOL;
use windows::Win32::Foundation::{HMODULE, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{
    DrawIconEx, GetCursorInfo, GetIconInfo, CURSORINFO, CURSOR_SHOWING, DI_NORMAL, HICON,
    ICONINFO,
};

use crate::win::follow_input_desktop;

/// A BGRA bitmap GDI can draw on, with its pixels in memory.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    /// The picture without the pointer, so it can be redrawn without trails.
    clean: Vec<u8>,
    pub w: usize,
    pub h: usize,
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Result<Self, String> {
        unsafe {
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("can't make a frame buffer: {e}"))?;
            let old = SelectObject(dc, bmp.into());
            Ok(Self {
                dc,
                bmp,
                old,
                bits: bits.cast(),
                clean: Vec::new(),
                w,
                h,
            })
        }
    }

    /// The pixels, BGRA, `w * 4` bytes per row.
    pub fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits, self.w * self.h * 4) }
    }

    /// Remember the picture as it is now (call before drawing the pointer).
    pub fn snapshot(&mut self) {
        let _ = unsafe { GdiFlush() };
        let n = self.w * self.h * 4;
        self.clean.clear();
        self.clean
            .extend_from_slice(unsafe { std::slice::from_raw_parts(self.bits, n) });
    }

    /// Whether a picture without the pointer has been remembered.
    pub fn has_snapshot(&self) -> bool {
        !self.clean.is_empty()
    }

    /// Put back the remembered picture, wiping the pointer drawn on it.
    pub fn restore(&mut self) {
        if self.clean.len() == self.w * self.h * 4 {
            let n = self.clean.len();
            unsafe { std::slice::from_raw_parts_mut(self.bits, n) }.copy_from_slice(&self.clean);
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.w * self.h * 4) }
    }

    /// Draw the mouse pointer where it is, for a canvas showing the display
    /// whose top left is at `origin`. Returns its position (to notice it
    /// moving).
    pub fn draw_cursor(&self, origin: (i32, i32)) -> Option<(i32, i32)> {
        unsafe {
            let _ = GdiFlush();
            let mut ci = CURSORINFO {
                cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 {
                return None;
            }
            let mut ii = ICONINFO::default();
            let icon = HICON(ci.hCursor.0);
            let (hx, hy) = if GetIconInfo(icon, &mut ii).is_ok() {
                if !ii.hbmMask.is_invalid() {
                    let _ = DeleteObject(ii.hbmMask.into());
                }
                if !ii.hbmColor.is_invalid() {
                    let _ = DeleteObject(ii.hbmColor.into());
                }
                (ii.xHotspot as i32, ii.yHotspot as i32)
            } else {
                (0, 0)
            };
            let POINT { x, y } = ci.ptScreenPos;
            let (cx, cy) = (x - origin.0 - hx, y - origin.1 - hy);
            let _ = DrawIconEx(self.dc, cx, cy, icon, 0, 0, 0, None, DI_NORMAL);
            let _ = GdiFlush();
            Some((x, y))
        }
    }

    /// Copy a display in with GDI (works on every desktop); `origin` is its
    /// top left on the desktop.
    pub fn grab_gdi(&mut self, origin: (i32, i32)) -> bool {
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return false;
            }
            let ok = BitBlt(
                self.dc,
                0,
                0,
                self.w as i32,
                self.h as i32,
                Some(screen),
                origin.0,
                origin.1,
                SRCCOPY | CAPTUREBLT,
            )
            .is_ok();
            ReleaseDC(None, screen);
            let _ = GdiFlush();
            ok
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// The displays, primary first then left to right (desktop pixels; the
/// process is per-monitor DPI aware).
pub fn monitors() -> Vec<Screen> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<Screen>) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(m, &mut mi) }.as_bool() {
            let r = mi.rcMonitor;
            list.push(Screen {
                x: r.left,
                y: r.top,
                w: (r.right - r.left).max(1) as u32,
                h: (r.bottom - r.top).max(1) as u32,
                primary: mi.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
            });
        }
        true.into()
    }
    crate::win::dpi_aware();
    let mut list: Vec<Screen> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut list as *mut _ as isize));
    }
    list.sort_by_key(|s| (!s.primary, s.x, s.y));
    if list.is_empty() {
        list.push(Screen {
            x: 0,
            y: 0,
            w: 1024,
            h: 768,
            primary: true,
        });
    }
    list
}

struct Dup {
    ctx: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    w: usize,
    h: usize,
}

impl Dup {
    /// Duplicate the display at `screen`, on the graphics adapter it's on.
    fn new(screen: &Screen) -> Result<Self, String> {
        follow_input_desktop();
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
            let mut found = None;
            'adapters: for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else { break };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else { break };
                    let Ok(desc) = output.GetDesc() else { continue };
                    let r = desc.DesktopCoordinates;
                    if r.left == screen.x && r.top == screen.y {
                        found = Some((adapter.clone(), output));
                        break 'adapters;
                    }
                }
            }
            let (adapter, output) = found.ok_or("display not found")?;
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .map_err(|e| e.to_string())?;
            let (device, ctx) = (device.ok_or("no device")?, ctx.ok_or("no context")?);
            let output1: IDXGIOutput1 = output.cast().map_err(|e| e.to_string())?;
            let dup = output1
                .DuplicateOutput(&device)
                .map_err(|e| format!("desktop duplication: {e}"))?;
            let desc = dup.GetDesc();
            let (w, h) = (desc.ModeDesc.Width as usize, desc.ModeDesc.Height as usize);
            let tdesc = D3D11_TEXTURE2D_DESC {
                Width: w as u32,
                Height: h as u32,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            device
                .CreateTexture2D(&tdesc, None, Some(&mut staging))
                .map_err(|e| e.to_string())?;
            Ok(Self {
                ctx,
                dup,
                staging: staging.ok_or("no staging texture")?,
                w,
                h,
            })
        }
    }

    /// Wait up to `ms` for a new frame and copy it into `canvas`.
    /// Ok(false): nothing changed. Err: duplication was lost.
    fn next(&mut self, ms: u32, canvas: &mut Canvas) -> Result<bool, ()> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res = None;
            match self.dup.AcquireNextFrame(ms, &mut info, &mut res) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                Err(_) => return Err(()),
            }
            let copied = (|| {
                let tex: ID3D11Texture2D = res.ok_or(())?.cast().map_err(|_| ())?;
                self.ctx.CopyResource(&self.staging, &tex);
                Ok::<(), ()>(())
            })();
            let _ = self.dup.ReleaseFrame();
            copied?;
            // Only the pointer moved: the canvas is redrawn anyway.
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|_| ())?;
            let pitch = mapped.RowPitch as usize;
            let (cw, ch) = (canvas.w, canvas.h);
            let row = self.w.min(cw) * 4;
            let src = mapped.pData as *const u8;
            let dst = canvas.pixels_mut();
            for y in 0..self.h.min(ch) {
                std::ptr::copy_nonoverlapping(
                    src.add(y * pitch),
                    dst.as_mut_ptr().add(y * cw * 4),
                    row,
                );
            }
            self.ctx.Unmap(&self.staging, 0);
            Ok(true)
        }
    }
}

/// Name of the desktop that is receiving input right now (Default, Winlogon…).
fn input_desktop_name() -> Option<String> {
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, UOI_NAME,
    };
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(0x1)).ok()?;
        let mut buf = [0u16; 128];
        let mut need = 0u32;
        let ok = GetUserObjectInformationW(
            windows::Win32::Foundation::HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            (buf.len() * 2) as u32,
            Some(&mut need),
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        ok.then(|| {
            let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..n])
        })
    }
}

/// Where frames of one display come from: duplication while it works, GDI
/// otherwise (trying duplication again every couple of seconds).
pub struct Capturer {
    screen: Screen,
    dup: Option<Dup>,
    retry: Instant,
    /// The duplicated screen changed since the last frame was taken.
    fresh: bool,
    /// Name of the input desktop the duplication was made on.
    desk: Option<String>,
}

impl Capturer {
    pub fn new(screen: Screen) -> Self {
        Self {
            dup: Dup::new(&screen).ok(),
            screen,
            retry: Instant::now() + Duration::from_secs(2),
            fresh: true,
            desk: input_desktop_name(),
        }
    }

    /// The display's top left on the desktop.
    pub fn origin(&self) -> (i32, i32) {
        (self.screen.x, self.screen.y)
    }

    /// The size frames will be, as things stand.
    pub fn size(&self) -> (usize, usize) {
        match &self.dup {
            Some(d) => (d.w, d.h),
            None => (self.screen.w as usize, self.screen.h as usize),
        }
    }

    /// Fill `canvas` with the current screen. Returns whether it may have
    /// changed since last time (GDI frames always may; the caller compares).
    pub fn grab(&mut self, canvas: &mut Canvas, wait_ms: u32) -> bool {
        // The lock, sign-in and Ctrl+Alt+Del screens are other desktops, which
        // duplication of the normal one never sees. Let go of the graphics
        // objects first (a thread holding them can't change desktop), follow the
        // input desktop, and use plain GDI on anything but the normal desktop.
        if let Some(now) = input_desktop_name() {
            if self.desk.as_deref() != Some(now.as_str()) {
                self.dup = None;
                follow_input_desktop();
                self.fresh = true;
                self.retry = Instant::now() + Duration::from_secs(1);
                self.desk = Some(now);
                if self.on_default() {
                    self.dup = Dup::new(&self.screen).ok();
                    if self.dup.is_some() {
                        return true;
                    }
                }
            }
        }
        if let Some(d) = &mut self.dup {
            if d.w != canvas.w || d.h != canvas.h {
                self.fresh = true; // the caller makes a new, blank canvas
                return true;
            }
            match d.next(wait_ms, canvas) {
                Ok(true) => {
                    self.fresh = false;
                    return true;
                }
                Ok(false) => {
                    // Some display drivers hand over nothing until the screen
                    // changes: start from a GDI copy so a still screen shows.
                    if std::mem::take(&mut self.fresh) {
                        follow_input_desktop();
                        canvas.grab_gdi(self.origin());
                        return true;
                    }
                    return false;
                }
                Err(()) => {
                    // Desktop switched or mode changed: let go, then set up again.
                    self.dup = None;
                    follow_input_desktop();
                    self.dup = Dup::new(&self.screen).ok();
                    self.fresh = true;
                    if self.dup.is_some() {
                        return true;
                    }
                    self.retry = Instant::now() + Duration::from_secs(2);
                }
            }
        }
        if self.dup.is_none() && self.on_default() && Instant::now() > self.retry {
            self.dup = Dup::new(&self.screen).ok();
            self.fresh = true;
            self.retry = Instant::now() + Duration::from_secs(2);
            if self.dup.is_some() {
                return true;
            }
        }
        follow_input_desktop();
        std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
        canvas.grab_gdi(self.origin())
    }

    fn on_default(&self) -> bool {
        self.desk.as_deref().is_none_or(|d| d.eq_ignore_ascii_case("default"))
    }

    /// Frames come from GDI at the moment.
    pub fn gdi(&self) -> bool {
        self.dup.is_none()
    }
}

/// For the self-test: the displays and how capturing each one does.
pub fn diagnose() -> String {
    let mut out = String::new();
    for (i, m) in monitors().iter().enumerate() {
        out += &format!("screen {i}: {}x{} at {},{}{}; ", m.w, m.h, m.x, m.y, if m.primary { " (primary)" } else { "" });
        match Dup::new(m) {
            Ok(d) => out += &format!("dxgi {}x{}; ", d.w, d.h),
            Err(e) => out += &format!("dxgi failed: {e}; "),
        }
    }
    out
}
