//! The desktop side: finding the layer behind the icons, our video windows in it, what covers each
//! monitor, and putting the normal wallpaper back.
//!
//! Behind the icons: Progman, sent the undocumented 0x052C message (used by every live-wallpaper tool
//! since Windows 8), splits the wallpaper into its own WorkerW. Up to Windows 11 23H2 that WorkerW is a
//! top-level window right after the one holding SHELLDLL_DefView (the icons); from 24H2 on WorkerW and
//! SHELLDLL_DefView are children of Progman and our window goes into Progman just below the icons.

use super::policy::{Px, Win};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CLASS: PCWSTR = w!("IsletWallpaper");
/// Present while video windows are attached; the watchdog and the next start restore the wallpaper
/// when it is left behind by a crash.
const MARKER: &str = "wallpaper.live";

thread_local! {
    static SENDER: RefCell<Option<crate::event::Sender>> = const { RefCell::new(None) };
    /// A `wallpaper.shell` event is queued and not handled yet (WinEvent bursts coalesce into one).
    pub static PENDING: Cell<bool> = const { Cell::new(false) };
}

/// Where to put the video windows.
pub struct Host {
    pub parent: HWND,
    /// 24H2+: the icons window inside `parent`; ours goes right below it.
    pub below: Option<HWND>,
}

pub fn find_host() -> Option<Host> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;
        let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);
        if let Ok(icons) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            && FindWindowExW(Some(progman), None, w!("WorkerW"), None).is_ok()
        {
            return Some(Host { parent: progman, below: Some(icons) });
        }
        unsafe extern "system" fn find(h: HWND, lp: LPARAM) -> BOOL {
            unsafe {
                if FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None).is_ok()
                    && let Ok(w) = FindWindowExW(None, Some(h), w!("WorkerW"), None)
                {
                    *(lp.0 as *mut HWND) = w;
                    return FALSE;
                }
            }
            TRUE
        }
        let mut worker = HWND::default();
        let _ = EnumWindows(Some(find), LPARAM(&mut worker as *mut HWND as isize));
        (!worker.is_invalid()).then_some(Host { parent: worker, below: None })
    }
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_DISPLAYCHANGE => {
            send("wallpaper.display");
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

fn send(what: &'static str) {
    SENDER.with(|s| {
        if let Some(s) = s.borrow().as_ref() {
            s.send(crate::event::Event::Custom(what, serde_json::Value::Null));
        }
    });
}

/// Registers the window class and the sender used by window and WinEvent callbacks (UI thread).
pub fn init(sender: crate::event::Sender) {
    SENDER.set(Some(sender));
    unsafe {
        let Ok(inst) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: CLASS, ..Default::default() };
        RegisterClassW(&wc);
    }
}

/// WinEvent hook callback: something moved in front of the desktop. Coalesced per burst.
pub unsafe extern "system" fn on_winevent(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if ev == EVENT_OBJECT_LOCATIONCHANGE && (obj != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || unsafe { GetAncestor(h, GA_ROOT) } != h) {
        return;
    }
    if !PENDING.replace(true) {
        send("wallpaper.shell");
    }
}

/// A hidden top-level window: only top-level windows hear WM_DISPLAYCHANGE.
pub fn message_window() -> Option<HWND> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None).ok()
    }
}

/// One video window over monitor `r` (screen px) inside `host`.
pub fn video_window(host: &Host, r: Px) -> Option<HWND> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None).ok()?.into();
        let mut pts = [POINT { x: r.0, y: r.1 }];
        MapWindowPoints(None, Some(host.parent), &mut pts);
        let ex = WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT;
        let h = CreateWindowExW(ex, CLASS, w!(""), WS_CHILD | WS_VISIBLE, pts[0].x, pts[0].y, r.2 - r.0, r.3 - r.1, Some(host.parent), None, Some(inst), None).ok()?;
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
        if let Some(icons) = host.below {
            let _ = SetWindowPos(h, Some(icons), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        let _ = std::fs::write(crate::log::data_dir().join(MARKER), b"");
        Some(h)
    }
}

pub fn destroy(h: HWND) {
    unsafe {
        let _ = DestroyWindow(h);
    }
}

/// Monitor rects (screen px).
pub fn monitors() -> Vec<Px> {
    unsafe extern "system" fn each(_: HMONITOR, _: HDC, r: *mut RECT, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<Px>) };
        let r = unsafe { *r };
        v.push((r.left, r.top, r.right, r.bottom));
        TRUE
    }
    let mut v: Vec<Px> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Visible, not minimized, not cloaked app windows (not ours, not the shell's) for `policy::covered`.
pub fn windows() -> Vec<Win> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let v = &mut *(lp.0 as *mut Vec<Win>);
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return TRUE;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) != 0 {
                return TRUE;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            let mut r = RECT::default();
            if pid == GetCurrentProcessId() || cloaked != 0 || GetWindowRect(h, &mut r).is_err() || is_shell(h) {
                return TRUE;
            }
            v.push(Win { rect: (r.left, r.top, r.right, r.bottom), zoomed: IsZoomed(h).as_bool() });
            TRUE
        }
    }
    let mut v: Vec<Win> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn is_shell(h: HWND) -> bool {
    let mut buf = [0u16; 32];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    matches!(String::from_utf16_lossy(&buf[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Re-applies the current wallpaper so Explorer repaints the layer our windows covered.
pub fn restore() {
    unsafe {
        let mut buf = [0u16; 520];
        if SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, Some(buf.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok() {
            let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(buf.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
    }
    let _ = std::fs::remove_file(crate::log::data_dir().join(MARKER));
}

/// After a crash (watchdog) or at start: restore when video windows were left attached.
pub fn restore_if_left() {
    if crate::log::data_dir().join(MARKER).exists() {
        crate::log_info!("wallpaper: restoring the desktop after an unclean exit");
        restore();
    }
}
