//! Windows screen capture with GDI, following the active (input) desktop so
//! sharing keeps working on UAC prompts, the lock screen and the login screen
//! (when run as SYSTEM in the user's session by the FerretLink service).

use std::cell::Cell;
use std::sync::Once;

use windows::Win32::Foundation::GENERIC_ALL;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CAPTUREBLT, DIB_RGB_COLORS,
    SRCCOPY,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS,
    HDESK,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

thread_local! {
    /// The desktop this thread is attached to (raw handle), if we set one.
    static DESKTOP: Cell<isize> = const { Cell::new(0) };
}

/// Attach the calling thread to the current input desktop.
pub fn follow_input_desktop() {
    unsafe {
        let Ok(desk) = OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0),
        ) else {
            return;
        };
        if SetThreadDesktop(desk).is_ok() {
            let prev = DESKTOP.with(|d| d.replace(desk.0 as isize));
            if prev != 0 && prev != desk.0 as isize {
                let _ = CloseDesktop(HDESK(prev as _));
            }
        } else {
            let _ = CloseDesktop(desk);
        }
    }
}

pub(crate) fn dpi_aware() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

/// Capture the primary display as RGBA: (pixels, width, height).
pub fn capture() -> Result<(Vec<u8>, usize, usize), String> {
    dpi_aware();
    follow_input_desktop();
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        if w <= 0 || h <= 0 {
            return Err("no display found".into());
        }
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err("can't open the screen".into());
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp.into());
        let ok = BitBlt(mem, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY | CAPTUREBLT).is_ok();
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
        if !ok || lines == 0 {
            return Err("can't capture the screen".into());
        }
        // BGRA -> RGBA, opaque.
        for px in buf.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
            px[3] = 255;
        }
        Ok((buf, wu, hu))
    }
}
