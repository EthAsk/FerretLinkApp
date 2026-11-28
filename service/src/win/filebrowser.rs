//! A file browser for the backstage desktop (Explorer can't run there). Each
//! window has its own thread. A classic list view shows the folder; the
//! buttons are painted by the window itself, like the launcher bar's, so they
//! work with backstage's posted mouse messages. Everything it opens starts in
//! the backstage job. Copying files to or from the technician's computer is
//! in the app's Files tab.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::StationsAndDesktops::{
    GetThreadDesktop, OpenDesktopW, SetThreadDesktop, DESKTOP_CONTROL_FLAGS,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DELETE, VK_F5, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::backstage::{launch, DESKTOP};
use super::launcher::{button, font, BG, TEXT};

const CLASS: &str = "FerretLinkBackstageFiles";
const BTN_H: i32 = 28;
const GAP: i32 = 6;
const BTN_W: i32 = 110;
const ID_LIST: isize = 100;
const ID_PATH: isize = 101;

#[derive(Clone, Copy, PartialEq)]
enum Btn {
    Up,
    Refresh,
    Go,
    Open,
    Notepad,
    Cmd,
    Delete,
}

const ROW1: &[(Btn, &str)] = &[(Btn::Up, "Up"), (Btn::Refresh, "Refresh"), (Btn::Go, "Go")];
const ROW2: &[(Btn, &str)] = &[
    (Btn::Open, "Open"),
    (Btn::Notepad, "Edit in Notepad"),
    (Btn::Cmd, "Command Prompt here"),
    (Btn::Delete, "Delete"),
];

struct Item {
    name: String,
    path: PathBuf,
    dir: bool,
    size: u64,
    modified: i64,
}

#[derive(Default)]
struct State {
    /// The folder shown; empty for the list of drives.
    path: String,
    items: Vec<Item>,
    list: HWND,
    edit: HWND,
    status: String,
    /// "Delete" was clicked once for this path; a second click deletes it.
    armed: Option<(PathBuf, Instant)>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State::default());
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn fmt_size(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{} KB", n.div_ceil(1024)),
        n if n < 1024 * 1024 * 1024 => format!("{:.1} MB", n as f64 / 1048576.0),
        n => format!("{:.1} GB", n as f64 / 1073741824.0),
    }
}

fn fmt_time(unix: i64) -> String {
    if unix <= 0 {
        return String::new();
    }
    let ticks = (unix as u64 + 11_644_473_600) * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    unsafe {
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
        )
    }
}

fn read_folder(path: &str) -> Result<Vec<Item>, String> {
    if path.is_empty() {
        return Ok((b'A'..=b'Z')
            .map(|c| format!("{}:\\", c as char))
            .filter(|p| Path::new(p).exists())
            .map(|p| Item {
                name: p.clone(),
                path: PathBuf::from(p),
                dir: true,
                size: 0,
                modified: 0,
            })
            .collect());
    }
    let rd = std::fs::read_dir(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "That folder isn't there.".to_string(),
        std::io::ErrorKind::PermissionDenied => "Access denied.".to_string(),
        _ => e.to_string(),
    })?;
    let mut v: Vec<Item> = rd
        .flatten()
        .take(10_000)
        .filter_map(|e| {
            let path = e.path();
            let meta = std::fs::metadata(&path).or_else(|_| e.metadata()).ok()?;
            Some(Item {
                name: e.file_name().to_string_lossy().into_owned(),
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
                path,
            })
        })
        .collect();
    v.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(v)
}

fn set_cell(list: HWND, row: i32, col: i32, text: &str, insert: bool) {
    let mut t = wide(text);
    let item = LVITEMW {
        mask: LVIF_TEXT,
        iItem: row,
        iSubItem: col,
        pszText: PWSTR(t.as_mut_ptr()),
        ..Default::default()
    };
    unsafe {
        SendMessageW(
            list,
            if insert {
                LVM_INSERTITEMW
            } else {
                LVM_SETITEMW
            },
            Some(WPARAM(0)),
            Some(LPARAM(&item as *const _ as isize)),
        );
    }
}

/// Show a folder ("" for the drives).
fn navigate(hwnd: HWND, path: String) {
    let result = read_folder(&path);
    ST.with(|s| {
        let mut st = s.borrow_mut();
        match result {
            Err(e) => st.status = e,
            Ok(items) => {
                unsafe {
                    SendMessageW(st.list, LVM_DELETEALLITEMS, None, None);
                }
                for (i, it) in items.iter().enumerate() {
                    let i = i as i32;
                    let name = if it.dir && !path.is_empty() {
                        format!("{}\\", it.name)
                    } else {
                        it.name.clone()
                    };
                    set_cell(st.list, i, 0, &name, true);
                    if !it.dir {
                        set_cell(st.list, i, 1, &fmt_size(it.size), false);
                    }
                    set_cell(st.list, i, 2, &fmt_time(it.modified), false);
                }
                st.status = if path.is_empty() {
                    "This PC".into()
                } else {
                    format!("{} items", items.len())
                };
                st.items = items;
                st.path = path.clone();
                st.armed = None;
                let t = wide(&path);
                unsafe {
                    let _ = SetWindowTextW(st.edit, PCWSTR(t.as_ptr()));
                    let title = wide(&if path.is_empty() {
                        "This PC - Files".to_string()
                    } else {
                        format!("{path} - Files")
                    });
                    let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));
                }
            }
        }
    });
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

fn selected() -> Option<(PathBuf, bool)> {
    ST.with(|s| {
        let st = s.borrow();
        let i = unsafe {
            SendMessageW(
                st.list,
                LVM_GETNEXTITEM,
                Some(WPARAM(usize::MAX)),
                Some(LPARAM(LVNI_SELECTED as isize)),
            )
        }
        .0;
        (i >= 0)
            .then(|| st.items.get(i as usize))
            .flatten()
            .map(|it| (it.path.clone(), it.dir))
    })
}

fn current() -> String {
    ST.with(|s| s.borrow().path.clone())
}

fn set_status(hwnd: HWND, msg: impl Into<String>) {
    ST.with(|s| s.borrow_mut().status = msg.into());
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}

fn up(hwnd: HWND) {
    let cur = current();
    if cur.is_empty() {
        return;
    }
    let parent = Path::new(&cur)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    navigate(hwnd, parent);
}

fn open_selected(hwnd: HWND) {
    match selected() {
        Some((p, true)) => navigate(hwnd, p.to_string_lossy().into_owned()),
        Some((p, false)) => {
            // Opens with whatever handles it, as SYSTEM (programs run).
            let cmd = format!("cmd.exe /d /c start \"\" \"{}\"", p.display());
            if launch(&cmd).is_err() {
                set_status(hwnd, "Couldn't open it.");
            }
        }
        None => set_status(hwnd, "Pick a file or folder first."),
    }
}

fn delete_selected(hwnd: HWND) {
    let Some((p, dir)) = selected() else {
        set_status(hwnd, "Pick a file or folder first.");
        return;
    };
    let confirmed = ST.with(|s| {
        let mut st = s.borrow_mut();
        let ok = st
            .armed
            .as_ref()
            .is_some_and(|(a, t)| *a == p && t.elapsed() < Duration::from_secs(8));
        st.armed = (!ok).then(|| (p.clone(), Instant::now()));
        ok
    });
    if !confirmed {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        set_status(
            hwnd,
            format!(
                "Click Delete again to delete {}",
                name.unwrap_or_else(|| p.display().to_string())
            ),
        );
        return;
    }
    let r = if dir {
        std::fs::remove_dir(&p)
    } else {
        std::fs::remove_file(&p)
    };
    match r {
        Ok(()) => navigate(hwnd, current()),
        Err(_) if dir => set_status(hwnd, "Only empty folders can be deleted here."),
        Err(e) => set_status(hwnd, format!("Couldn't delete it: {e}")),
    }
}

fn path_typed() -> String {
    ST.with(|s| {
        let st = s.borrow();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetWindowTextW(st.edit, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
            .trim()
            .to_string()
    })
}

fn press(hwnd: HWND, b: Btn) {
    match b {
        Btn::Up => up(hwnd),
        Btn::Refresh => navigate(hwnd, current()),
        Btn::Go => navigate(hwnd, path_typed()),
        Btn::Open => open_selected(hwnd),
        Btn::Notepad => match selected() {
            Some((p, false)) => {
                if launch(&format!("notepad.exe \"{}\"", p.display())).is_err() {
                    set_status(hwnd, "Couldn't start Notepad.");
                }
            }
            _ => set_status(hwnd, "Pick a file first."),
        },
        Btn::Cmd => {
            let cur = current();
            let dir = if cur.is_empty() {
                r"C:\".to_string()
            } else {
                cur
            };
            let _ = launch(&format!("cmd.exe /k cd /d \"{dir}\""));
        }
        Btn::Delete => delete_selected(hwnd),
    }
}

/// Where each painted button is.
fn buttons(hwnd: HWND) -> Vec<(RECT, Btn, &'static str)> {
    let mut area = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut area);
    }
    let mut v = Vec::new();
    let mut x = GAP;
    for (b, label) in ROW1 {
        let left = if *b == Btn::Go {
            area.right - GAP - 60
        } else {
            x
        };
        let w = if *b == Btn::Go { 60 } else { 80 };
        v.push((
            RECT {
                left,
                top: GAP,
                right: left + w,
                bottom: GAP + BTN_H,
            },
            *b,
            *label,
        ));
        if *b != Btn::Go {
            x += w + GAP;
        }
    }
    let mut x = GAP;
    for (b, label) in ROW2 {
        let w = if *b == Btn::Cmd || *b == Btn::Notepad {
            BTN_W + 50
        } else {
            BTN_W - 30
        };
        v.push((
            RECT {
                left: x,
                top: 2 * GAP + BTN_H,
                right: x + w,
                bottom: 2 * GAP + 2 * BTN_H,
            },
            *b,
            *label,
        ));
        x += w + GAP;
    }
    v
}

fn place_children(hwnd: HWND) {
    let mut area = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut area);
    }
    let first = 2 * (80 + GAP) + GAP;
    ST.with(|s| {
        let st = s.borrow();
        unsafe {
            let _ = MoveWindow(
                st.edit,
                first,
                GAP + 2,
                (area.right - GAP - 60 - GAP - first).max(100),
                BTN_H - 4,
                true,
            );
            let top = 3 * GAP + 2 * BTN_H;
            let _ = MoveWindow(
                st.list,
                0,
                top,
                area.right,
                (area.bottom - top).max(50),
                true,
            );
        }
    });
}

fn paint(hwnd: HWND, dc: HDC) {
    unsafe {
        let mut area = RECT::default();
        let _ = GetClientRect(hwnd, &mut area);
        let bg = CreateSolidBrush(BG);
        let top = RECT {
            bottom: 3 * GAP + 2 * BTN_H,
            ..area
        };
        FillRect(dc, &top, bg);
        let _ = DeleteObject(bg.into());
        let old = SelectObject(dc, font());
        let bs = buttons(hwnd);
        for (r, _, label) in &bs {
            button(dc, r, label, false, false);
        }
        // Status to the right of the second row.
        let right_of = bs.last().map(|(r, _, _)| r.right).unwrap_or(0) + 2 * GAP;
        let mut r = RECT {
            left: right_of,
            top: 2 * GAP + BTN_H,
            right: area.right - GAP,
            bottom: 2 * GAP + 2 * BTN_H,
        };
        let mut t: Vec<u16> = ST.with(|s| s.borrow().status.encode_utf16().collect());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, TEXT);
        DrawTextW(
            dc,
            &mut t,
            &mut r,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(dc, old);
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
            WM_SIZE => {
                place_children(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, true);
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                let (x, y) = (
                    (lp.0 & 0xffff) as i16 as i32,
                    ((lp.0 >> 16) & 0xffff) as i16 as i32,
                );
                let hit = buttons(hwnd)
                    .into_iter()
                    .find(|(r, _, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
                if let Some((_, b, _)) = hit {
                    press(hwnd, b);
                }
                LRESULT(0)
            }
            WM_NOTIFY => {
                let hdr = &*(lp.0 as *const NMHDR);
                if hdr.idFrom == ID_LIST as usize
                    && (hdr.code == NM_DBLCLK || hdr.code == NM_RETURN)
                {
                    open_selected(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn create(start: String) {
    unsafe {
        let _ = InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_LISTVIEW_CLASSES,
        });
        let class = wide(CLASS);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc_),
            lpszClassName: PCWSTR(class.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            ..Default::default()
        };
        RegisterClassW(&wc); // fails harmlessly if already registered
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            w!("Files"),
            WS_OVERLAPPEDWINDOW,
            60,
            40,
            960,
            620,
            None,
            None,
            None,
            None,
        ) else {
            return;
        };
        let child = |cls: PCWSTR, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, id: isize| {
            CreateWindowExW(
                ex,
                cls,
                None,
                WS_CHILD | WS_VISIBLE | style,
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as _)),
                None,
                None,
            )
            .unwrap_or_default()
        };
        let list = child(
            w!("SysListView32"),
            WINDOW_STYLE(LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS),
            WS_EX_CLIENTEDGE,
            ID_LIST,
        );
        let edit = child(
            w!("Edit"),
            WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            WINDOW_EX_STYLE(0),
            ID_PATH,
        );
        for h in [list, edit] {
            SendMessageW(
                h,
                WM_SETFONT,
                Some(WPARAM(font().0 as usize)),
                Some(LPARAM(1)),
            );
        }
        SendMessageW(
            list,
            LVM_SETEXTENDEDLISTVIEWSTYLE,
            Some(WPARAM(0)),
            Some(LPARAM(LVS_EX_FULLROWSELECT as isize)),
        );
        for (i, (title, width)) in [("Name", 460), ("Size", 110), ("Modified", 170)]
            .iter()
            .enumerate()
        {
            let mut t = wide(title);
            let col = LVCOLUMNW {
                mask: LVCF_TEXT | LVCF_WIDTH,
                cx: *width,
                pszText: PWSTR(t.as_mut_ptr()),
                ..Default::default()
            };
            SendMessageW(
                list,
                LVM_INSERTCOLUMNW,
                Some(WPARAM(i)),
                Some(LPARAM(&col as *const _ as isize)),
            );
        }
        ST.with(|s| {
            let mut st = s.borrow_mut();
            st.list = list;
            st.edit = edit;
        });
        place_children(hwnd);
        navigate(hwnd, start);
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            // Keys arrive as posted messages, so shortcuts are handled here.
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u16;
                if msg.hwnd == edit && vk == VK_RETURN.0 {
                    navigate(hwnd, path_typed());
                    continue;
                }
                if msg.hwnd == list {
                    match vk {
                        v if v == VK_BACK.0 => {
                            up(hwnd);
                            continue;
                        }
                        v if v == VK_DELETE.0 => {
                            delete_selected(hwnd);
                            continue;
                        }
                        v if v == VK_F5.0 => {
                            navigate(hwnd, current());
                            continue;
                        }
                        _ => {}
                    }
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Open a file browser window on the backstage desktop at `start` ("" for
/// the drives).
pub fn open(start: String) {
    std::thread::spawn(move || {
        unsafe {
            // A new thread starts on the process's default desktop; move it to
            // backstage before making any window.
            let name = wide(DESKTOP);
            let Ok(desk) = OpenDesktopW(
                PCWSTR(name.as_ptr()),
                DESKTOP_CONTROL_FLAGS(0),
                false,
                windows::Win32::Foundation::GENERIC_ALL.0,
            ) else {
                return;
            };
            if SetThreadDesktop(desk).is_err() {
                return;
            }
            let _ = GetThreadDesktop(GetCurrentThreadId());
        }
        create(start);
    });
}
