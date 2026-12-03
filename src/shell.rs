//! Windows shell glue: tray icon, popup menus, run-at-startup (HKCU Run key), the app icon (the logo resource),
//! and argv forwarding to the running instance.

use crate::i18n::t;
use std::sync::Mutex;
use windows::Win32::Foundation::*;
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

/// The logo (icon resource 1, built from assets/islet.ico) at `size` px. Each size is loaded once and kept
/// for the life of the process (a handful of DPI sizes at most), so callers never destroy it.
pub fn app_icon(size: i32) -> HICON {
    static ICONS: Mutex<Vec<(i32, isize)>> = Mutex::new(Vec::new());
    let mut icons = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, h)) = icons.iter().find(|(s, _)| *s == size) {
        return HICON(h as _);
    }
    let h = unsafe {
        let inst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default();
        windows::Win32::UI::Controls::LoadIconWithScaleDown(Some(inst.into()), PCWSTR(1 as _), size, size).unwrap_or_default()
    };
    if !h.is_invalid() {
        icons.push((size, h.0 as isize));
    }
    h
}

/// The small (title bar, tray) or large (Alt+Tab) icon size at `dpi`.
pub fn icon_size(small: bool, dpi: u32) -> i32 {
    unsafe { windows::Win32::UI::HiDpi::GetSystemMetricsForDpi(if small { SM_CXSMICON } else { SM_CXICON }, dpi) }
}

/// Sets a window's title bar and Alt+Tab icons for its current DPI (call again on WM_DPICHANGED).
pub fn set_window_icons(hwnd: HWND) {
    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) }.max(96);
    for (kind, small) in [(ICON_SMALL, true), (ICON_BIG, false)] {
        let icon = app_icon(icon_size(small, dpi));
        unsafe { SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon.0 as isize))) };
    }
}

/// The tray icon size: the small icon size at the taskbar's DPI.
fn tray_icon_size() -> i32 {
    let dpi = unsafe {
        match FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            Ok(h) => windows::Win32::UI::HiDpi::GetDpiForWindow(h),
            Err(_) => 0,
        }
    };
    let dpi = if dpi == 0 { unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() } } else { dpi };
    icon_size(true, dpi.max(96))
}

pub struct Tray {
    hwnd: HWND,
    added: bool,
    size: i32,
}

impl Tray {
    pub fn new(hwnd: HWND) -> Self {
        let mut t = Tray { hwnd, added: false, size: tray_icon_size() };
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
            hIcon: app_icon(self.size),
            ..Default::default()
        };
        for (dst, src) in d.szTip.iter_mut().zip(t("tray.tip").encode_utf16().take(127)) {
            *dst = src;
        }
        d
    }

    /// Adds (or re-adds after Explorer restarts: TaskbarCreated) the icon.
    pub fn add(&mut self) {
        self.size = tray_icon_size();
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

impl Tray {
    /// Swaps in the icon for the taskbar's DPI when it changed (display or scale change).
    pub fn refresh(&mut self) {
        let size = tray_icon_size();
        if self.added && size != self.size {
            self.size = size;
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &self.data());
            }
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

/// Switches in the tray menu: (menu id, label key, bool setting path). Clicking one flips the setting.
const MENU_TOGGLES: [(u32, &str, &str); 5] = [
    (20, "menu.run_at_startup", "general.run_at_startup"),
    (21, "menu.slim_strip", "general.slim_strip"),
    (22, "menu.hide_fullscreen", "gaming.hide_in_fullscreen"),
    (23, "menu.gamer_overlay", "gaming.gamer_overlay"),
    (24, "menu.volume_hud", "huds.volume"),
];

/// The tray / island context menu: quick actions, switches, getting started, Settings, Show|Hide, Uninstall, Quit.
/// Every item becomes an `Action` on the bus (switches: `Ipc("tray.toggle", path)`, see `services::actions`).
pub fn main_menu(owner: HWND, hidden: bool, s: &crate::settings::Settings) -> Option<crate::event::Action> {
    use crate::event::Action;
    let on = |path: &str| s.get_path(path) == Some(serde_json::Value::Bool(true));
    let power = t("menu.power_mode").replace("{mode}", &crate::services::power_mode::current_name());
    let mut items: Vec<(u32, &str, bool)> = vec![
        (10, t("menu.new_reminder"), false),
        (11, t("menu.focus_timer"), false),
        (12, t("menu.audio_output"), false),
        (13, &power, false),
        (14, t("menu.connect_obs"), false),
        (0, "", false),
    ];
    items.extend(MENU_TOGGLES.iter().map(|(id, label, path)| (*id, t(label), on(path))));
    items.extend([
        (0, "", false),
        (30, t("menu.getting_started"), false),
        (31, t("menu.tour"), false),
        (0, "", false),
        (40, t("links.star"), false),
        (41, t("links.sponsor"), false),
        (42, t("links.coffee"), false),
        (0, "", false),
        (1, t("menu.settings"), false),
        (2, t(if hidden { "menu.show" } else { "menu.hide" }), false),
        (0, "", false),
        (4, t("uninstall.menu"), false),
        (3, t("menu.quit"), false),
    ]);
    let ipc = |name: &str, arg: serde_json::Value| Some(Action::Ipc(name.into(), arg));
    match popup_menu_checked(owner, &items) {
        1 => Some(Action::OpenSettings),
        2 => Some(Action::ToggleHidden),
        3 => Some(Action::Quit),
        4 => ipc("uninstall", serde_json::Value::Null),
        10 => Some(Action::NewReminder),
        11 => Some(Action::TimerToggle),
        12 => Some(Action::NextAudioOutput),
        13 => Some(Action::PowerMode),
        14 => ipc("tray.connect_obs", serde_json::Value::Null),
        30 => ipc("tray.welcome", serde_json::Value::Null),
        31 => ipc("tray.tour", serde_json::Value::Null),
        id @ 40..=42 => {
            crate::links::open(["star", "sponsor", "coffee"][(id - 40) as usize]);
            None
        }
        id => MENU_TOGGLES.iter().find(|m| m.0 == id).and_then(|m| ipc("tray.toggle", m.2.into())),
    }
}

/// Shows a popup menu at the cursor; returns the chosen id (0 = dismissed). Items with id 0 are separators.
#[allow(dead_code)] // shared API for feature menus
pub fn popup_menu(owner: HWND, items: &[(u32, &str)]) -> u32 {
    popup_menu_checked(owner, &items.iter().map(|(id, l)| (*id, *l, false)).collect::<Vec<_>>())
}

/// `popup_menu` with a check mark on items whose flag is true.
pub fn popup_menu_checked(owner: HWND, items: &[(u32, &str, bool)]) -> u32 {
    theme_menus();
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return 0 };
        for (id, label, checked) in items {
            if *id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let l = w16(label);
                let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                let _ = AppendMenuW(menu, flags, *id as usize, PCWSTR(l.as_ptr()));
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
