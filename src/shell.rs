//! Windows shell glue: tray icon, popup menus, run-at-startup (HKCU Run key), the generated app icon,
//! and argv forwarding to the running instance.

use crate::i18n::t;
use std::sync::OnceLock;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const WM_APP_TRAY: u32 = WM_APP + 2;
pub const MSG_CLASS: PCWSTR = w!("Islet.Msg");
/// `dwData` tag of our WM_COPYDATA argv packets.
pub const COPYDATA_ARGV: usize = 0x15E7;
const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const RUN_VALUE: PCWSTR = w!("Islet");

fn w16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A 32x32 icon drawn in code (a dark island pill with a light rim), shared by the tray and windows.
pub fn app_icon() -> HICON {
    static ICON: OnceLock<isize> = OnceLock::new();
    let h = *ICON.get_or_init(|| unsafe {
        const N: i32 = 32;
        let mut px = vec![0u32; (N * N) as usize];
        // Signed distance to a rounded rect (pill) centred in the icon; 1 px anti-aliased edge.
        let (hw, hh, r) = (14.0f32, 7.5f32, 7.5f32);
        for y in 0..N {
            for x in 0..N {
                let (dx, dy) = ((x as f32 + 0.5 - 16.0).abs() - (hw - r), (y as f32 + 0.5 - 16.0).abs() - (hh - r));
                let d = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
                let cover = (0.5 - d).clamp(0.0, 1.0);
                if cover <= 0.0 {
                    continue;
                }
                let rim = (1.0 - (d + 1.5).abs()).clamp(0.0, 1.0);
                let v = (0x10 as f32 + (0xf0 - 0x10) as f32 * rim) * cover;
                let a = (cover * 255.0) as u32;
                let c = v as u32;
                px[(y * N + x) as usize] = (a << 24) | (c << 16) | (c << 8) | c;
            }
        }
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(color) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { return 0 };
        std::ptr::copy_nonoverlapping(px.as_ptr(), bits as *mut u32, px.len());
        // All-zero AND mask (1 bpp, rows padded to 16 bits): paths that ignore alpha draw the pill, not noise.
        let zeros = [0u8; (N * N / 8) as usize];
        let mask = CreateBitmap(N, N, 1, 1, Some(zeros.as_ptr() as *const _));
        let info = ICONINFO { fIcon: TRUE, hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&info).map(|i| i.0 as isize).unwrap_or(0);
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        icon
    });
    HICON(h as _)
}

pub struct Tray {
    hwnd: HWND,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        let mut t = Tray { hwnd, added: false };
        t.add();
        t
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut d = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: app_icon(),
            ..Default::default()
        };
        for (dst, src) in d.szTip.iter_mut().zip(t("tray.tip").encode_utf16().take(127)) {
            *dst = src;
        }
        d
    }

    /// Adds (or re-adds after Explorer restarts: TaskbarCreated) the icon.
    pub fn add(&mut self) {
        unsafe {
            self.added = Shell_NotifyIconW(NIM_ADD, &self.data()).as_bool();
            if !self.added {
                self.added = Shell_NotifyIconW(NIM_MODIFY, &self.data()).as_bool();
            }
        }
        if !self.added {
            crate::log_warn!("tray: icon not added");
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        if self.added {
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.data());
            }
        }
    }
}

/// Windows "apps" theme is dark (Settings > Personalization > Colors).
pub fn apps_dark() -> bool {
    let (mut v, mut n) = (1u32, 4u32);
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let ok = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as *mut _), Some(&mut n)) };
    ok.is_ok() && v == 0
}

/// Win32 popup menus follow the apps theme. Uses uxtheme's exported-by-ordinal SetPreferredAppMode (135)
/// and FlushMenuThemes (136), present since Windows 10 1903; silently does nothing where missing.
fn theme_menus() {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        let (Some(set), Some(flush)) = (GetProcAddress(ux, PCSTR(135 as *const u8)), GetProcAddress(ux, PCSTR(136 as *const u8))) else {
            return;
        };
        let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
        let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
        set(if apps_dark() { 2 } else { 3 }); // ForceDark / ForceLight
        flush();
    }
}

/// The tray / island context menu: Settings, Show|Hide, Quit.
pub fn main_menu(owner: HWND, hidden: bool) -> Option<crate::event::Action> {
    use crate::event::Action;
    let items = [(1, t("menu.settings")), (2, t(if hidden { "menu.show" } else { "menu.hide" })), (0, ""), (3, t("menu.quit"))];
    match popup_menu(owner, &items) {
        1 => Some(Action::OpenSettings),
        2 => Some(Action::ToggleHidden),
        3 => Some(Action::Quit),
        _ => None,
    }
}

/// Shows a popup menu at the cursor; returns the chosen id (0 = dismissed). Items with id 0 are separators.
pub fn popup_menu(owner: HWND, items: &[(u32, &str)]) -> u32 {
    theme_menus();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for (id, label) in items {
            if *id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let l = w16(label);
                let _ = AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(l.as_ptr()));
            }
        }
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        // Required so the menu closes when clicking elsewhere.
        let _ = SetForegroundWindow(owner);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, None, owner, None);
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}

pub fn startup_enabled() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

pub fn set_startup(on: bool) {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key).is_err() {
            crate::log_warn!("startup: cannot open Run key");
            return;
        }
        let r = if on {
            let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
            let v = w16(&format!("\"{exe}\""));
            let bytes = std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 2);
            RegSetValueExW(key, RUN_VALUE, None, REG_SZ, Some(bytes))
        } else {
            RegDeleteValueW(key, RUN_VALUE)
        };
        let _ = RegCloseKey(key);
        crate::log_info!("startup: run at sign-in = {on} ({:?})", r);
    }
}

/// Second instance: hand argv to the running one. Returns false when no running instance was found.
pub fn forward_argv(args: &[String]) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(MSG_CLASS, PCWSTR::null()) else { return false };
        let payload: Vec<u16> = args.join("\0").encode_utf16().collect();
        let cds = COPYDATASTRUCT { dwData: COPYDATA_ARGV, cbData: (payload.len() * 2) as u32, lpData: payload.as_ptr() as *mut _ };
        // Let the running instance bring its settings window to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        // Never block forever on a hung instance; it still owns the mutex, so do not start a second one.
        let mut res = 0usize;
        let r = SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG | SMTO_BLOCK, 5000, Some(&mut res));
        if r.0 == 0 {
            crate::log_warn!("argv: running instance did not answer");
        }
        true
    }
}

/// Decodes a WM_COPYDATA argv packet.
pub fn parse_copydata(lp: LPARAM) -> Option<Vec<String>> {
    let cds = unsafe { (lp.0 as *const COPYDATASTRUCT).as_ref()? };
    if cds.dwData != COPYDATA_ARGV {
        return None;
    }
    let n = cds.cbData as usize / 2;
    let s = if n == 0 { String::new() } else { String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(cds.lpData as *const u16, n) }) };
    Some(if s.is_empty() { Vec::new() } else { s.split('\0').map(String::from).collect() })
}

/// Opens a folder or file with its default handler (Explorer for folders).
pub fn open_path(p: &std::path::Path) {
    let path = HSTRING::from(p.as_os_str());
    unsafe {
        ShellExecuteW(None, w!("open"), &path, None, None, SW_SHOWNORMAL);
    }
}

/// Process id of the Explorer that owns the taskbar (0 when there is none). Tells a real Explorer restart
/// from a `TaskbarCreated` sent for other reasons.
pub fn taskbar_pid() -> u32 {
    let mut pid = 0;
    unsafe {
        if let Ok(h) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            GetWindowThreadProcessId(h, Some(&mut pid));
        }
    }
    pid
}
