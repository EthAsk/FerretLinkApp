//! The backstage launcher: a bar along the bottom of the backstage desktop,
//! like a taskbar. Rows: the usual admin tools and the file browser; the
//! tenant's toolbox (run through the server, as the technician); and the
//! windows open backstage, to bring one forward, minimise or restore it.
//!
//! It's an ordinary window on that desktop, so it's drawn and clicked the same
//! way as everything else there. It paints its own buttons (no child
//! controls), so clicks need nothing but the posted mouse messages backstage
//! input uses.

use std::io::Write;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::StationsAndDesktops::{
    EnumDesktopWindows, GetThreadDesktop, SetThreadDesktop, HDESK,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

enum Kind {
    /// A program, found on the system path.
    Exe(&'static str),
    /// A management console in System32.
    Msc(&'static str),
}

const TOOLS: &[(&str, Kind)] = &[
    ("Command Prompt", Kind::Exe("cmd.exe")),
    ("PowerShell", Kind::Exe("powershell.exe -NoLogo")),
    ("Task Manager", Kind::Exe("taskmgr.exe")),
    ("Registry", Kind::Exe("regedit.exe")),
    ("Services", Kind::Msc("services.msc")),
    ("Event Viewer", Kind::Msc("eventvwr.msc")),
    ("Computer Management", Kind::Msc("compmgmt.msc")),
    ("Device Manager", Kind::Msc("devmgmt.msc")),
    ("Task Scheduler", Kind::Msc("taskschd.msc")),
    ("System Info", Kind::Exe("msinfo32.exe")),
    ("Notepad", Kind::Exe("notepad.exe")),
];

pub const CLASS: &str = "FerretLinkBackstageBar";
const TITLE_W: i32 = 170;
const BTN_H: i32 = 28;
const GAP: i32 = 6;
const WINDOW_W: i32 = 200;
pub const BG: COLORREF = COLORREF(0x0038_2e28);
const BTN: COLORREF = COLORREF(0x0058_4a40);
const BTN_HOT: COLORREF = COLORREF(0x0090_6a3a);
const EDGE: COLORREF = COLORREF(0x0078_6a60);
pub const TEXT: COLORREF = COLORREF(0x00f0_f0f0);
const DIM: COLORREF = COLORREF(0x00a0_a0a0);
const WARN: COLORREF = COLORREF(0x0080_b0ff);
const INFO: COLORREF = COLORREF(0x00a0_e0a0);

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Tool(usize),
    Files,
    Toolbox(i64),
    Window(isize),
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    Normal,
    /// The window in front.
    Active,
    /// A minimised window.
    Minimised,
}

struct Item {
    rect: RECT,
    label: String,
    action: Action,
    look: Look,
}

/// Row captions down the left: (text, y).
static ROWS: Mutex<Vec<(&'static str, i32)>> = Mutex::new(Vec::new());
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// (message, is a problem)
static STATUS: Mutex<Option<(String, bool)>> = Mutex::new(None);
static FONT: AtomicIsize = AtomicIsize::new(0);
static BAR: AtomicIsize = AtomicIsize::new(0);
/// Toolbox items offered for this session: (id, name).
static TOOLBOX: Mutex<Vec<(i64, String)>> = Mutex::new(Vec::new());
/// Pipe to the service for toolbox clicks: its name, then the open pipe.
static CTL_NAME: Mutex<String> = Mutex::new(String::new());
static CTL: Mutex<Option<std::fs::File>> = Mutex::new(None);
/// Open windows in the order they appeared (so buttons don't jump around).
static WINDOWS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

const WM_TOOLBOX: u32 = WM_APP + 1;
const TIMER_STATUS: usize = 1;
const TIMER_WINDOWS: usize = 2;

fn command(kind: &Kind) -> String {
    match kind {
        Kind::Exe(c) => (*c).to_string(),
        Kind::Msc(m) => {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
            format!("mmc.exe \"{root}\\System32\\{m}\"")
        }
    }
}

/// The font backstage windows use.
pub fn font() -> HGDIOBJ {
    HGDIOBJ(FONT.load(Ordering::Relaxed) as _)
}

/// The toolbox for this session, and the pipe its clicks go to.
pub fn set_toolbox(tools: Vec<(i64, String)>, pipe: String) {
    *TOOLBOX.lock().unwrap() = tools;
    *CTL_NAME.lock().unwrap() = pipe;
    let bar = BAR.load(Ordering::SeqCst);
    if bar != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(bar as _)), WM_TOOLBOX, WPARAM(0), LPARAM(0));
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// Windows a taskbar would show: visible, unowned, titled, not tool windows.
fn taskbar_windows(me: HWND) -> Vec<isize> {
    unsafe extern "system" fn collect(hwnd: HWND, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
        unsafe {
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null());
            if IsWindowVisible(hwnd).as_bool()
                && !owned
                && ex & WS_EX_TOOLWINDOW.0 == 0
                && GetWindowTextLengthW(hwnd) > 0
            {
                v.push(hwnd.0 as isize);
            }
        }
        true.into()
    }
    let mut v: Vec<isize> = Vec::new();
    unsafe {
        let desk = GetThreadDesktop(GetCurrentThreadId());
        if let Ok(desk) = desk {
            let _ =
                EnumDesktopWindows(Some(desk), Some(collect), LPARAM(&mut v as *mut _ as isize));
        }
    }
    v.retain(|&w| w != me.0 as isize);
    v
}

/// Refresh the window list. Returns true if anything on the bar changed.
fn refresh_windows(me: HWND) -> bool {
    let now = taskbar_windows(me); // front to back
    let mut known = WINDOWS.lock().unwrap();
    let before = known.clone();
    known.retain(|w| now.contains(w));
    for w in &now {
        if !known.contains(w) {
            known.push(*w);
        }
    }
    *known != before
}

fn text_width(dc: HDC, s: &str) -> i32 {
    let t: Vec<u16> = s.encode_utf16().collect();
    let mut size = SIZE::default();
    unsafe {
        let _ = GetTextExtentPoint32W(dc, &t, &mut size);
    }
    size.cx
}

/// Lay out every row, wrapping when the screen is narrow, and resize the bar
/// to fit. Returns the bar's height.
fn layout(me: HWND) -> i32 {
    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let mut items = Vec::new();
    let mut rows = Vec::new();
    let mut y = GAP;
    let front = taskbar_windows(me)
        .into_iter()
        .find(|&w| unsafe { !IsIconic(HWND(w as _)).as_bool() });
    unsafe {
        let dc = GetDC(None);
        let old = SelectObject(dc, font());
        let mut row = |caption: &'static str, buttons: Vec<(String, Action, Look, Option<i32>)>| {
            if buttons.is_empty() {
                return;
            }
            rows.push((caption, y));
            let mut x = GAP + TITLE_W;
            for (label, action, look, fixed) in buttons {
                let w = fixed.unwrap_or_else(|| text_width(dc, &label) + 24);
                if x + w > width - GAP && x > GAP + TITLE_W {
                    x = GAP + TITLE_W;
                    y += BTN_H + GAP;
                }
                items.push(Item {
                    rect: RECT {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + BTN_H,
                    },
                    label,
                    action,
                    look,
                });
                x += w + GAP;
            }
            y += BTN_H + GAP;
        };
        let mut tools: Vec<_> = TOOLS
            .iter()
            .enumerate()
            .map(|(i, (l, _))| (l.to_string(), Action::Tool(i), Look::Normal, None))
            .collect();
        tools.push(("Files".into(), Action::Files, Look::Normal, None));
        row("FerretLink backstage", tools);
        row(
            "Toolbox",
            TOOLBOX
                .lock()
                .unwrap()
                .iter()
                .map(|(id, n)| (n.clone(), Action::Toolbox(*id), Look::Normal, None))
                .collect(),
        );
        row(
            "Open windows",
            WINDOWS
                .lock()
                .unwrap()
                .iter()
                .map(|&w| {
                    let hwnd = HWND(w as _);
                    let look = if IsIconic(hwnd).as_bool() {
                        Look::Minimised
                    } else if front == Some(w) {
                        Look::Active
                    } else {
                        Look::Normal
                    };
                    (window_title(hwnd), Action::Window(w), look, Some(WINDOW_W))
                })
                .collect(),
        );
        SelectObject(dc, old);
        ReleaseDC(None, dc);
    }
    *ITEMS.lock().unwrap() = items;
    *ROWS.lock().unwrap() = rows;
    let h = y;
    unsafe {
        let _ = SetWindowPos(
            me,
            Some(HWND_TOPMOST),
            0,
            height - h,
            width,
            h,
            SWP_NOACTIVATE,
        );
    }
    h
}

fn text(dc: HDC, s: &str, r: &RECT, flags: DRAW_TEXT_FORMAT) {
    let mut t: Vec<u16> = s.encode_utf16().collect();
    let mut r = *r;
    unsafe {
        DrawTextW(
            dc,
            &mut t,
            &mut r,
            flags | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

/// A flat button, as the bar and the file browser draw them.
pub fn button(dc: HDC, r: &RECT, label: &str, hot: bool, dim: bool) {
    unsafe {
        let fill = CreateSolidBrush(if hot { BTN_HOT } else { BTN });
        let edge = CreateSolidBrush(EDGE);
        FillRect(dc, r, fill);
        FrameRect(dc, r, edge);
        let _ = DeleteObject(fill.into());
        let _ = DeleteObject(edge.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, if dim { DIM } else { TEXT });
        let inner = RECT {
            left: r.left + 8,
            right: r.right - 8,
            ..*r
        };
        text(dc, label, &inner, DT_CENTER);
    }
}

fn paint(hwnd: HWND, dc: HDC) {
    unsafe {
        let mut area = RECT::default();
        let _ = GetClientRect(hwnd, &mut area);
        let bg = CreateSolidBrush(BG);
        FillRect(dc, &area, bg);
        let _ = DeleteObject(bg.into());
        let old = SelectObject(dc, font());
        SetBkMode(dc, TRANSPARENT);

        let status = STATUS.lock().unwrap().clone();
        for (i, (caption, y)) in ROWS.lock().unwrap().iter().enumerate() {
            let r = RECT {
                left: GAP + 4,
                top: *y,
                right: GAP + TITLE_W - 8,
                bottom: y + BTN_H,
            };
            match (&status, i) {
                (Some((msg, bad)), 0) => {
                    SetTextColor(dc, if *bad { WARN } else { INFO });
                    text(dc, msg, &r, DT_LEFT);
                }
                _ => {
                    SetTextColor(dc, if i == 0 { TEXT } else { DIM });
                    text(dc, caption, &r, DT_LEFT);
                }
            }
        }
        for it in ITEMS.lock().unwrap().iter() {
            button(
                dc,
                &it.rect,
                &it.label,
                it.look == Look::Active,
                it.look == Look::Minimised,
            );
        }
        SelectObject(dc, old);
    }
}

fn set_status(hwnd: HWND, msg: String, bad: bool) {
    *STATUS.lock().unwrap() = Some((msg, bad));
    unsafe {
        SetTimer(Some(hwnd), TIMER_STATUS, 6000, None);
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Ask the service to run a toolbox item (it goes to the server, which runs
/// it on this desktop as the technician).
fn run_toolbox(id: i64) -> Result<(), String> {
    let mut ctl = CTL.lock().unwrap();
    if ctl.is_none() {
        let name = CTL_NAME.lock().unwrap().clone();
        if name.is_empty() {
            return Err("The toolbox isn't available.".into());
        }
        *ctl = Some(
            std::fs::OpenOptions::new()
                .write(true)
                .open(&name)
                .map_err(|e| e.to_string())?,
        );
    }
    let f = ctl.as_mut().unwrap();
    if let Err(e) = writeln!(f, "{id}") {
        *ctl = None;
        return Err(e.to_string());
    }
    Ok(())
}

fn window_clicked(w: isize) {
    let hwnd = HWND(w as _);
    let front = taskbar_windows(HWND(BAR.load(Ordering::SeqCst) as _))
        .into_iter()
        .find(|&x| unsafe { !IsIconic(HWND(x as _)).as_bool() });
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        } else if front == Some(w) {
            // Clicking the window in front minimises it, as on a taskbar.
            let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
            return;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
    ferretlink_screen::hidden_focus(w);
}

fn clicked(hwnd: HWND, lp: LPARAM) {
    let (x, y) = (
        (lp.0 & 0xffff) as i16 as i32,
        ((lp.0 >> 16) & 0xffff) as i16 as i32,
    );
    let hit = ITEMS
        .lock()
        .unwrap()
        .iter()
        .find(|it| x >= it.rect.left && x < it.rect.right && y >= it.rect.top && y < it.rect.bottom)
        .map(|it| (it.action, it.label.clone()));
    let Some((action, label)) = hit else { return };
    match action {
        Action::Tool(i) => {
            if super::backstage::launch(&command(&TOOLS[i].1)).is_err() {
                set_status(hwnd, format!("Couldn't start {label}"), true);
            }
        }
        Action::Files => super::filebrowser::open(String::new()),
        Action::Toolbox(id) => match run_toolbox(id) {
            Ok(()) => set_status(hwnd, format!("Starting {label}…"), false),
            Err(_) => set_status(hwnd, format!("Couldn't start {label}"), true),
        },
        Action::Window(w) => window_clicked(w),
    }
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                paint(hwnd, dc);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_PRINTCLIENT => {
                paint(hwnd, HDC(wp.0 as _));
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_LBUTTONUP => {
                clicked(hwnd, lp);
                LRESULT(0)
            }
            WM_TOOLBOX => {
                layout(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_STATUS => {
                let _ = KillTimer(Some(hwnd), TIMER_STATUS);
                *STATUS.lock().unwrap() = None;
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_TIMER if wp.0 == TIMER_WINDOWS => {
                // Relayout on every tick: titles, minimised and front change too.
                refresh_windows(hwnd);
                layout(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            // The bar stays for the whole session.
            WM_CLOSE => LRESULT(0),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Show the bar on the backstage desktop (on its own thread, for good).
pub fn start(desk: HDESK) {
    let desk = desk.0 as isize;
    std::thread::spawn(move || unsafe {
        if SetThreadDesktop(HDESK(desk as _)).is_err() {
            return;
        }
        let f = CreateFontW(
            -15,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Segoe UI"),
        );
        FONT.store(f.0 as isize, Ordering::Relaxed);
        let class = wide(CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            lpszClassName: PCWSTR(class.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(bar) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class.as_ptr()),
            w!("FerretLink backstage"),
            WS_POPUP,
            0,
            0,
            800,
            40,
            None,
            None,
            None,
            None,
        ) else {
            return;
        };
        BAR.store(bar.0 as isize, Ordering::SeqCst);
        layout(bar);
        let _ = ShowWindow(bar, SW_SHOWNOACTIVATE);
        SetTimer(Some(bar), TIMER_WINDOWS, 1000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    });
}
