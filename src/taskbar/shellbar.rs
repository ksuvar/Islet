//! Hiding Windows' own taskbar while ours is on, and always putting it back.
//!
//! Hide = set Explorer's taskbar to auto-hide (so it gives its work area back) and hide its windows
//! (`Shell_TrayWnd` + every `Shell_SecondaryTrayWnd`). The previous auto-hide state is written to a marker file
//! first; restore puts that state back and shows the windows. The marker makes the restore crash-proof: the
//! watchdog calls [`restore_after_crash`] when Islet dies, and the next start calls it too.

use std::path::PathBuf;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

fn marker() -> PathBuf {
    crate::log::data_dir().join("taskbar-hidden")
}

/// Explorer's taskbar windows (main first). Empty when Explorer is not running.
pub fn tray_windows() -> Vec<HWND> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        if class_of(h) == "Shell_SecondaryTrayWnd" {
            unsafe { (*(lp.0 as *mut Vec<HWND>)).push(h) };
        }
        TRUE
    }
    let mut v = Vec::new();
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            v.push(h);
        }
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn is_tray(h: HWND) -> bool {
    matches!(class_of(h).as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

fn state(tray: HWND) -> u32 {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: tray, ..Default::default() };
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut d) as u32 }
}

fn set_state(tray: HWND, s: u32) {
    let mut d = APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: tray, lParam: LPARAM(s as isize), ..Default::default() };
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

/// Hides Windows' taskbar. Safe to call again (after an Explorer restart, or when it showed itself).
pub fn hide() {
    let wins = tray_windows();
    let Some(&main) = wins.first() else { return };
    let p = marker();
    if !p.exists() {
        // The state from before the first hide; never overwritten by our own auto-hide.
        let prev = state(main);
        if std::fs::write(&p, prev.to_string()).is_err() {
            crate::log_warn!("taskbar: cannot write the restore marker; not hiding Windows' taskbar");
            return;
        }
        crate::log_info!("taskbar: hiding Windows' taskbar (state {prev})");
    }
    if state(main) & ABS_AUTOHIDE == 0 {
        set_state(main, ABS_AUTOHIDE | ABS_ALWAYSONTOP);
    }
    for h in wins {
        unsafe {
            let _ = ShowWindow(h, SW_HIDE);
        }
    }
}

/// Puts Windows' taskbar back as it was. Does nothing when we never hid it.
pub fn restore() {
    let p = marker();
    let Ok(text) = std::fs::read_to_string(&p) else { return };
    let prev = text.trim().parse::<u32>().unwrap_or(ABS_ALWAYSONTOP);
    let wins = tray_windows();
    let Some(&main) = wins.first() else {
        // Explorer is not running; it keeps the auto-hide state, so keep the marker for its restart or our next start.
        crate::log_info!("taskbar: Windows' taskbar not found; restoring it later");
        return;
    };
    set_state(main, prev);
    for h in wins {
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNA);
        }
    }
    let _ = std::fs::remove_file(&p);
    crate::log_info!("taskbar: Windows' taskbar restored (state {prev})");
}

/// Called by the watchdog after Islet exited abnormally, and at start-up: restores Windows' taskbar if a
/// previous run left it hidden.
pub fn restore_after_crash() {
    if marker().exists() {
        restore();
    }
}

const ABS_AUTOHIDE: u32 = 1;
const ABS_ALWAYSONTOP: u32 = 2;
