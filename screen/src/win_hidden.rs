//! Backstage on Windows: a hidden desktop that isn't on screen.
//!
//! Windows only draws the desktop being looked at, so the picture is built by
//! asking each window on the hidden desktop to draw itself (PrintWindow) and
//! layering them bottom to top. Input is delivered as window messages to the
//! window under the pointer, and keys to the window that was last clicked.
//! This suits classic tools (Command Prompt, PowerShell, Task Manager,
//! Registry Editor, MMC consoles).

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, GENERIC_ALL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateSolidBrush, DeleteDC, DeleteObject,
    FillRect, GetDC, GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HDC, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::StationsAndDesktops::{
    EnumDesktopWindows, OpenDesktopW, SetThreadDesktop, DESKTOP_CONTROL_FLAGS, HDESK,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

static NAME: OnceLock<String> = OnceLock::new();
/// A window the launcher bar brought forward; keys go to it next.
static PENDING_FOCUS: AtomicIsize = AtomicIsize::new(0);

/// The backstage launcher bar (keys never go to it).
const BAR_CLASS: &str = "FerretLinkBackstageBar";

pub fn set_focus(hwnd: isize) {
    PENDING_FOCUS.store(hwnd, Ordering::SeqCst);
}

fn is_bar(hwnd: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == BAR_CLASS
}

/// Take a focus change the bar asked for.
fn take_pending(st: &mut InputState) {
    let w = PENDING_FOCUS.swap(0, Ordering::SeqCst);
    if w != 0 {
        st.focus = Some(w);
    }
}

/// Serve the named hidden desktop instead of the screen.
pub fn set_desktop(name: &str) {
    let _ = NAME.set(name.to_string());
}

pub fn active() -> bool {
    NAME.get().is_some()
}

thread_local! {
    static DESK: Cell<isize> = const { Cell::new(0) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Attach this thread to the hidden desktop (once per thread).
fn attach() -> Option<HDESK> {
    let name = NAME.get()?;
    let cur = DESK.with(|d| d.get());
    if cur != 0 {
        return Some(HDESK(cur as _));
    }
    unsafe {
        let desk = OpenDesktopW(
            PCWSTR(wide(name).as_ptr()),
            DESKTOP_CONTROL_FLAGS(0),
            false,
            GENERIC_ALL.0,
        )
        .ok()?;
        SetThreadDesktop(desk).ok()?;
        DESK.with(|d| d.set(desk.0 as isize));
        Some(desk)
    }
}

/// Visible top-level windows, top of the z-order first.
pub fn windows() -> Vec<HWND> {
    let Some(desk) = attach() else {
        return vec![];
    };
    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        unsafe {
            if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                v.push(hwnd);
            }
        }
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumDesktopWindows(Some(desk), Some(collect), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn capture() -> Result<(Vec<u8>, usize, usize), String> {
    attach().ok_or("can't open the backstage desktop")?;
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(800);
        let h = GetSystemMetrics(SM_CYSCREEN).max(600);
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        // Backstage background: dark slate, so it's obviously not the user's desktop.
        let brush = CreateSolidBrush(COLORREF(0x002c_2420));
        FillRect(
            mem,
            &RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            },
            brush,
        );
        let _ = DeleteObject(brush.into());

        for hwnd in windows().into_iter().rev() {
            let mut r = RECT::default();
            if GetWindowRect(hwnd, &mut r).is_err() {
                continue;
            }
            let (rw, rh) = (r.right - r.left, r.bottom - r.top);
            if rw <= 0 || rh <= 0 || rw > 8192 || rh > 8192 {
                continue;
            }
            draw_window(screen, mem, hwnd, &r, rw, rh);
        }

        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let (wu, hu) = (w as usize, h as usize);
        let mut buf = vec![0u8; wu * hu * 4];
        let lines = GetDIBits(
            mem,
            bmp,
            0,
            h as u32,
            Some(buf.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        SelectObject(mem, old);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if lines == 0 {
            return Err("can't draw the backstage desktop".into());
        }
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok((buf, wu, hu))
    }
}

unsafe fn draw_window(screen: HDC, target: HDC, hwnd: HWND, r: &RECT, rw: i32, rh: i32) {
    unsafe {
        let wdc = CreateCompatibleDC(Some(screen));
        let wbmp = CreateCompatibleBitmap(screen, rw, rh);
        let old = SelectObject(wdc, wbmp.into());
        // PW_RENDERFULLCONTENT (2) also draws modern-styled content.
        if PrintWindow(hwnd, wdc, PRINT_WINDOW_FLAGS(2)).as_bool() {
            let _ = BitBlt(target, r.left, r.top, rw, rh, Some(wdc), 0, 0, SRCCOPY);
        }
        SelectObject(wdc, old);
        let _ = DeleteObject(wbmp.into());
        let _ = DeleteDC(wdc);
    }
}

// ---------------------------------------------------------------------------
// Input

#[derive(Default)]
struct InputState {
    buttons: u8,
    /// Window that gets keyboard input (last clicked).
    focus: Option<isize>,
    /// Dragging a window by its title bar: (window, grab offset).
    drag: Option<(isize, POINT)>,
    /// Window that received the last button-down (gets the button-up).
    capture: Option<isize>,
    /// Last left press (window, x, y, when), to make double-clicks.
    last_down: Option<(isize, i32, i32, Instant)>,
    shift: bool,
    ctrl: bool,
}

thread_local! {
    static STATE: RefCell<InputState> = RefCell::new(InputState::default());
}

fn lparam_xy(x: i32, y: i32) -> LPARAM {
    LPARAM(((y as u16 as isize) << 16) | (x as u16 as isize))
}

fn to_client(hwnd: HWND, x: i32, y: i32) -> LPARAM {
    let mut p = POINT { x, y };
    unsafe {
        let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
    }
    lparam_xy(p.x, p.y)
}

fn post(hwnd: HWND, msg: u32, wp: usize, lp: LPARAM) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), msg, WPARAM(wp), lp);
    }
}

/// The deepest child window at a screen point, using the backstage window
/// list (WindowFromPoint only looks at the desktop on screen).
fn window_at(x: i32, y: i32) -> Option<HWND> {
    let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
    let top = windows().into_iter().find(|&w| {
        let mut r = RECT::default();
        unsafe { GetWindowRect(w, &mut r).is_ok() && inside(&r) }
    })?;
    let mut hwnd = top;
    loop {
        let mut p = POINT { x, y };
        let child = unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
            ChildWindowFromPointEx(
                hwnd,
                p,
                CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT,
            )
        };
        if child.0.is_null() || child == hwnd {
            return Some(hwnd);
        }
        hwnd = child;
    }
}

fn mk_flags(buttons: u8, st: &InputState) -> usize {
    let mut f = 0usize;
    if buttons & 1 != 0 {
        f |= 0x0001;
    }
    if buttons & 4 != 0 {
        f |= 0x0002;
    }
    if st.shift {
        f |= 0x0004;
    }
    if st.ctrl {
        f |= 0x0008;
    }
    if buttons & 2 != 0 {
        f |= 0x0010;
    }
    f
}

pub fn pointer(mask: u8, x: i32, y: i32) {
    if attach().is_none() {
        return;
    }
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        take_pending(&mut st);
        let prev = st.buttons;
        let pressed = mask & !prev;
        let released = prev & !mask;
        let target = window_at(x, y);

        // Dragging a window by its title bar.
        if let Some((w, grab)) = st.drag {
            let hwnd = HWND(w as _);
            if mask & 1 != 0 {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        x - grab.x,
                        y - grab.y,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                st.buttons = mask;
                return;
            }
            st.drag = None;
        }

        if pressed & (1 | 4 | 2) != 0 {
            if let Some(hwnd) = target {
                let top = unsafe { GetAncestor(hwnd, GA_ROOT) };
                unsafe {
                    let _ = SetWindowPos(
                        top,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
                // The bar is a launcher: clicking it leaves keys where they were.
                if !is_bar(top) {
                    post(top, WM_ACTIVATE, 1, LPARAM(0));
                    st.focus = Some(top.0 as isize);
                }
                if pressed & 1 != 0 {
                    let hit = unsafe {
                        let mut res = 0usize;
                        let _ = SendMessageTimeoutW(
                            top,
                            WM_NCHITTEST,
                            WPARAM(0),
                            lparam_xy(x, y),
                            SMTO_ABORTIFHUNG,
                            200,
                            Some(&mut res),
                        );
                        res as u32
                    };
                    match hit {
                        HTCAPTION => {
                            let mut r = RECT::default();
                            unsafe {
                                let _ = GetWindowRect(top, &mut r);
                            }
                            st.drag = Some((
                                top.0 as isize,
                                POINT {
                                    x: x - r.left,
                                    y: y - r.top,
                                },
                            ));
                            st.buttons = mask;
                            return;
                        }
                        HTCLOSE => {
                            post(top, WM_CLOSE, 0, LPARAM(0));
                            st.buttons = mask;
                            return;
                        }
                        HTMAXBUTTON => {
                            unsafe {
                                let max = IsZoomed(top).as_bool();
                                let _ = ShowWindow(top, if max { SW_RESTORE } else { SW_MAXIMIZE });
                            }
                            st.buttons = mask;
                            return;
                        }
                        HTMINBUTTON => {
                            // The bar lists it, to bring it back.
                            unsafe {
                                let _ = ShowWindowAsync(top, SW_MINIMIZE);
                            }
                            if st.focus == Some(top.0 as isize) {
                                st.focus = None;
                            }
                            st.buttons = mask;
                            return;
                        }
                        _ => {}
                    }
                }
                st.capture = Some(hwnd.0 as isize);
            }
        }

        let dest = st.capture.map(|w| HWND(w as _)).or(target);
        if let Some(hwnd) = dest {
            let lp = to_client(hwnd, x, y);
            for (bit, down, up) in [
                (1u8, WM_LBUTTONDOWN, WM_LBUTTONUP),
                (4, WM_RBUTTONDOWN, WM_RBUTTONUP),
                (2, WM_MBUTTONDOWN, WM_MBUTTONUP),
            ] {
                if pressed & bit != 0 {
                    let mut msg = down;
                    if bit == 1 {
                        msg = double_click(&mut st, hwnd, x, y).unwrap_or(down);
                    }
                    post(hwnd, msg, mk_flags(mask, &st), lp);
                }
                if released & bit != 0 {
                    post(hwnd, up, mk_flags(mask, &st), lp);
                }
            }
            if pressed == 0 && released == 0 {
                post(hwnd, WM_MOUSEMOVE, mk_flags(mask, &st), lp);
            }
            for (bit, delta, msg) in [
                (8u8, 120i32, WM_MOUSEWHEEL),
                (16, -120, WM_MOUSEWHEEL),
                (32, -120, WM_MOUSEHWHEEL),
                (64, 120, WM_MOUSEHWHEEL),
            ] {
                if pressed & bit != 0 {
                    let wp = ((delta as i16 as u16 as usize) << 16) | mk_flags(mask, &st);
                    post(hwnd, msg, wp, lparam_xy(x, y));
                }
            }
        }
        if mask & (1 | 2 | 4) == 0 {
            st.capture = None;
        }
        st.buttons = mask;
    });
}

/// A second left press soon after the first, in the same place on a window
/// that takes double-clicks, is sent as a double-click (Windows only makes
/// them from real input).
fn double_click(st: &mut InputState, hwnd: HWND, x: i32, y: i32) -> Option<u32> {
    let now = Instant::now();
    let limit = u128::from(unsafe { GetDoubleClickTime() });
    let double = st.last_down.is_some_and(|(w, px, py, t)| {
        w == hwnd.0 as isize
            && (px - x).abs() <= 4
            && (py - y).abs() <= 4
            && now.duration_since(t).as_millis() <= limit
    });
    if double {
        st.last_down = None;
        let style = unsafe { GetClassLongPtrW(hwnd, GCL_STYLE) } as u32;
        return (style & CS_DBLCLKS.0 != 0).then_some(WM_LBUTTONDBLCLK);
    }
    st.last_down = Some((hwnd.0 as isize, x, y, now));
    None
}

/// Where keys go: the focused control in the last clicked window, if any.
fn key_target(st: &InputState) -> Option<HWND> {
    // Nothing clicked yet: the top window that isn't the bar.
    let top = match st.focus {
        Some(w) if unsafe { IsWindow(Some(HWND(w as _))).as_bool() } => HWND(w as _),
        _ => windows().into_iter().find(|&w| !is_bar(w))?,
    };
    unsafe {
        let tid = GetWindowThreadProcessId(top, None);
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(tid, &mut info).is_ok() && !info.hwndFocus.0.is_null() {
            return Some(info.hwndFocus);
        }
    }
    Some(top)
}

pub fn key(keysym: u32, down: bool) {
    if attach().is_none() {
        return;
    }
    STATE.with(|s| {
        let mut st = s.borrow_mut();
        take_pending(&mut st);
        match keysym {
            0xffe1 | 0xffe2 => st.shift = down,
            0xffe3 | 0xffe4 => st.ctrl = down,
            _ => {}
        }
        let Some(target) = key_target(&st) else {
            return;
        };
        let vk = match keysym {
            0xff08 => Some(VK_BACK),
            0xff09 => Some(VK_TAB),
            0xff0d | 0xff8d => Some(VK_RETURN),
            0xff1b => Some(VK_ESCAPE),
            0xffff => Some(VK_DELETE),
            0xff50 => Some(VK_HOME),
            0xff51 => Some(VK_LEFT),
            0xff52 => Some(VK_UP),
            0xff53 => Some(VK_RIGHT),
            0xff54 => Some(VK_DOWN),
            0xff55 => Some(VK_PRIOR),
            0xff56 => Some(VK_NEXT),
            0xff57 => Some(VK_END),
            0xff63 => Some(VK_INSERT),
            0xffbe..=0xffc9 => Some(VIRTUAL_KEY(VK_F1.0 + (keysym - 0xffbe) as u16)),
            0xffe1 | 0xffe2 => Some(VK_SHIFT),
            0xffe3 | 0xffe4 => Some(VK_CONTROL),
            _ => None,
        };
        if let Some(vk) = vk {
            let scan = unsafe { MapVirtualKeyW(u32::from(vk.0), MAPVK_VK_TO_VSC) } as isize;
            let lp = if down {
                LPARAM(1 | (scan << 16))
            } else {
                LPARAM(1 | (scan << 16) | (1 << 30) | (1 << 31))
            };
            post(
                target,
                if down { WM_KEYDOWN } else { WM_KEYUP },
                usize::from(vk.0),
                lp,
            );
            return;
        }
        if !down {
            return;
        }
        // Printable characters go as WM_CHAR (Ctrl+letter as its control code).
        let ch = match keysym {
            0x20..=0xff => char::from_u32(keysym),
            0x0100_0000..=0x0110_ffff => char::from_u32(keysym - 0x0100_0000),
            _ => None,
        };
        if let Some(c) = ch {
            let code = if st.ctrl && c.is_ascii_alphabetic() {
                (c.to_ascii_uppercase() as u32) - 0x40
            } else {
                c as u32
            };
            post(target, WM_CHAR, code as usize, LPARAM(1));
        }
    });
}
