//! What is in front of the island, per monitor: nothing special, a maximized window (slim strip), a
//! fullscreen app (handle) or a fullscreen game (island hidden, `Event::GameFullscreen`). Driven by
//! `SetWinEventHook(WINEVENT_OUTOFCONTEXT)` on foreground / minimize changes plus location changes of the
//! foreground process only; never polled. Game classification is replaceable (`set_game_classifier`).

use crate::app::{self, UiMsg};
use crate::settings::{FullscreenApps, FullscreenGames, LayoutMode, Settings};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    /// A maximized window is under the island: a 4 px strip flush with the top edge.
    Slim,
    /// A fullscreen app (not a game) is in front: only a small handle bar remains.
    Handle,
    /// Hidden (fullscreen game, "hide" rule, "hide completely" option).
    Hidden,
}

/// The foreground window as the classifier sees it.
#[derive(Clone, Debug, Default)]
pub struct Foreground {
    pub hwnd: HWND,
    pub pid: u32,
    /// Full image path ("" when unknown).
    pub path: String,
    /// File name, lower case ("game.exe").
    pub exe: String,
    pub class: String,
}

/// Decides whether a fullscreen foreground window is a game. The gaming feature replaces the default
/// (known exes + engine window classes) with one backed by ETW present events.
pub type GameClassifier = fn(&Foreground) -> bool;

thread_local! {
    static CLASSIFIER: Cell<GameClassifier> = const { Cell::new(default_is_game) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
}

pub fn set_game_classifier(f: GameClassifier) {
    CLASSIFIER.set(f);
}

pub fn is_game(fg: &Foreground) -> bool {
    CLASSIFIER.get()(fg)
}

/// The built-in test (known exes, engine window classes); the gaming classifier starts from it.
pub fn default_is_game(fg: &Foreground) -> bool {
    const EXES: &[&str] = &[
        "valorant-win64-shipping.exe", "cs2.exe", "csgo.exe", "dota2.exe", "leagueoflegends.exe", "fortniteclient-win64-shipping.exe",
        "r5apex.exe", "overwatch.exe", "gta5.exe", "rdr2.exe", "eldenring.exe", "minecraft.windows.exe", "javaw.exe", "rocketleague.exe",
        "cod.exe", "destiny2.exe", "eurotrucks2.exe", "witcher3.exe", "cyberpunk2077.exe", "bg3.exe", "starfield.exe",
    ];
    // Window classes of common engines. Placeholder for "owns a DXGI swapchain covering the monitor",
    // which needs ETW present events (the gaming feature's classifier).
    const CLASSES: &[&str] = &["UnityWndClass", "UnrealWindow", "SDL_app", "GLFW30", "Valve001", "CryENGINE", "LaunchUnrealUWindowsClient", "Engine"];
    EXES.contains(&fg.exe.as_str()) || CLASSES.contains(&fg.class.as_str())
}

/// What the state machine knows about one monitor.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    /// The foreground window is on this monitor.
    pub front: bool,
    /// ...and covers all of it.
    pub covers: bool,
    /// The classifier says the foreground app is a game.
    pub game: bool,
    /// A maximized window is under the island (top positions only).
    pub maximized: bool,
}

/// Per-app rule for `exe` from `gaming.rules`: "hide" | "strip" | "normal".
pub fn rule<'a>(s: &'a Settings, exe: &str) -> Option<&'a str> {
    s.gaming.rules.iter().find(|r| r.exe.eq_ignore_ascii_case(exe)).map(|r| r.action.as_str())
}

/// What a fullscreen game gets: a "strip" rule asks for the FPS strip whatever the global choice is.
pub fn games_mode(s: &Settings, rule: Option<&str>) -> FullscreenGames {
    if rule == Some("strip") { FullscreenGames::Strip } else { s.island.fullscreen_games }
}

/// The island mode for one monitor, and whether a fullscreen game is in front of it.
pub fn decide(s: &Settings, rule: Option<&str>, f: Facts) -> (Mode, bool) {
    let game = match rule {
        Some("strip") => true,
        Some("normal") => false,
        _ => f.game,
    } && f.covers;
    let mode = if rule == Some("hide") && f.front {
        Mode::Hidden
    } else if game {
        match games_mode(s, rule) {
            FullscreenGames::Strip | FullscreenGames::Hide => Mode::Hidden,
            FullscreenGames::Keep => Mode::Normal,
        }
    } else if f.covers {
        match s.island.fullscreen_apps {
            _ if s.gaming.hide_in_fullscreen => Mode::Hidden,
            FullscreenApps::Handle => Mode::Handle,
            FullscreenApps::Hide => Mode::Hidden,
            FullscreenApps::Keep => Mode::Normal,
        }
    } else if f.maximized && s.general.slim_strip && s.island.layout_mode == LayoutMode::Floating {
        Mode::Slim
    } else {
        Mode::Normal
    };
    (mode, game)
}

/// Live WinEvent hooks; unhooked on drop.
pub struct Watch {
    global: Vec<HWINEVENTHOOK>,
    local: Option<(u32, HWINEVENTHOOK)>,
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if ev == EVENT_OBJECT_LOCATIONCHANGE
        && (obj != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || h.is_invalid() || unsafe { GetAncestor(h, GA_ROOT) } != h)
    {
        return;
    }
    // Coalesced: one recompute per burst (window drags fire per pixel).
    if !PENDING.replace(true) {
        app::post(UiMsg::Shell);
    }
}

/// Called by the app when it handles `UiMsg::Shell`.
pub fn take_pending() {
    PENDING.set(false);
}

fn hook(min: u32, max: u32, pid: u32) -> Option<HWINEVENTHOOK> {
    let h = unsafe { SetWinEventHook(min, max, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT) };
    (!h.is_invalid()).then_some(h)
}

impl Watch {
    pub fn start() -> Self {
        let global = [hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0), hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, 0)]
            .into_iter()
            .flatten()
            .collect();
        Watch { global, local: None }
    }

    /// Location changes (maximize, F11, drags) are only hooked for the foreground process; `0` unhooks.
    /// The hook also queues that process's cursor / caret moves to us (filtered in `on_event`), so the
    /// island drops it while it is hidden for a game or rule.
    /// shortcut: a hidden game that leaves fullscreen without losing the foreground is noticed at the next
    /// foreground change; hook EVENT_SYSTEM_MOVESIZEEND there if that ever matters.
    pub fn follow(&mut self, pid: u32) {
        if self.local.map(|(p, _)| p) == Some(pid) || (pid == 0 && self.local.is_none()) {
            return;
        }
        if let Some((_, h)) = self.local.take() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        if pid != 0 {
            self.local = hook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, pid).map(|h| (pid, h));
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for h in self.global.drain(..).chain(self.local.take().map(|(_, h)| h)) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

pub fn image_path(pid: u32) -> String {
    unsafe {
        // Name only: never more than PROCESS_QUERY_LIMITED_INFORMATION on another process (anti-cheat rule).
        let Ok(p) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 512];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(p);
        if ok { String::from_utf16_lossy(&buf[..n as usize]) } else { String::new() }
    }
}

/// The current foreground window, or None when it belongs to Islet itself (our card taking focus must
/// not turn a fullscreen handle back into a pill).
pub fn foreground(last: &Foreground) -> Option<Foreground> {
    unsafe {
        let hwnd = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return None;
        }
        let path = if pid == last.pid && !last.path.is_empty() { last.path.clone() } else { image_path(pid) };
        let exe = path.rsplit('\\').next().unwrap_or("").to_lowercase();
        Some(Foreground { hwnd, pid, path, exe, class: class_of(hwnd) })
    }
}

fn is_shell(class: &str) -> bool {
    matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "")
}

/// Window rect `r` with `style`, maximized or not, counts as fullscreen on monitor rect `mon`. A maximized
/// window that keeps a caption or a sizing frame (custom-chrome apps drop only part of WS_CAPTION) is just
/// maximized, even when its rect covers the monitor (auto-hide taskbar, no taskbar on that display).
fn fullscreen_rect(r: RECT, mon: RECT, zoomed: bool, style: u32) -> bool {
    let full = r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom;
    let framed = style & (WS_CAPTION.0 | WS_THICKFRAME.0) != 0;
    full && !(zoomed && framed)
}

/// The foreground window covers the whole monitor (F11, borderless, exclusive, presentations, video
/// players). A maximized window is not fullscreen.
pub fn covers(fg: &Foreground, monitor: HMONITOR, mon: RECT) -> bool {
    if fg.hwnd.is_invalid() || is_shell(&fg.class) {
        return false;
    }
    unsafe {
        if MonitorFromWindow(fg.hwnd, MONITOR_DEFAULTTONEAREST) != monitor || !IsWindowVisible(fg.hwnd).as_bool() {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg.hwnd, &mut r).is_err() {
            return false;
        }
        fullscreen_rect(r, mon, IsZoomed(fg.hwnd).as_bool(), GetWindowLongW(fg.hwnd, GWL_STYLE) as u32)
    }
}

/// The first real window under `pt` (skipping Islet, cloaked, tool and click-through windows) is maximized.
pub fn maximized_under(pt: POINT) -> bool {
    unsafe {
        let me = GetCurrentProcessId();
        let mut h = GetTopWindow(None);
        while let Ok(w) = h {
            h = GetWindow(w, GW_HWNDNEXT);
            if !IsWindowVisible(w).as_bool() {
                continue;
            }
            let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_TRANSPARENT.0) != 0 {
                continue;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(w, Some(&mut pid));
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            let mut r = RECT::default();
            if pid == me || cloaked != 0 || GetWindowRect(w, &mut r).is_err() {
                continue;
            }
            if pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom {
                return IsZoomed(w).as_bool();
            }
        }
        false
    }
}

/// Human name of an app ("Notepad", "Google Chrome") from its version resource, else the exe stem.
pub fn app_name(path: &str) -> String {
    use windows::Win32::Storage::FileSystem::*;
    let stem = path.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").trim_end_matches(".EXE").to_string();
    let p = HSTRING::from(path);
    unsafe {
        let n = GetFileVersionInfoSizeW(&p, None);
        if n == 0 {
            return stem;
        }
        let mut buf = vec![0u8; n as usize];
        if GetFileVersionInfoW(&p, None, n, buf.as_mut_ptr() as *mut _).is_err() {
            return stem;
        }
        let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
        if !VerQueryValueW(buf.as_ptr() as *const _, w!("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool() || len < 4 {
            return stem;
        }
        let tr = *(ptr as *const [u16; 2]);
        let key = HSTRING::from(format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", tr[0], tr[1]));
        if !VerQueryValueW(buf.as_ptr() as *const _, &key, &mut ptr, &mut len).as_bool() || len == 0 {
            return stem;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr as *const u16, len as usize));
        let s = s.trim_end_matches('\0').trim().to_string();
        if s.is_empty() { stem } else { s }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(front: bool, covers: bool, game: bool, maximized: bool) -> Facts {
        Facts { front, covers, game, maximized }
    }

    #[test]
    fn defaults() {
        let s = Settings::default();
        assert_eq!(decide(&s, None, f(false, false, false, false)), (Mode::Normal, false));
        assert_eq!(decide(&s, None, f(true, false, false, true)), (Mode::Slim, false));
        assert_eq!(decide(&s, None, f(true, true, false, true)), (Mode::Handle, false));
        assert_eq!(decide(&s, None, f(true, true, true, false)), (Mode::Hidden, true));
        // A game that is not fullscreen is just a window.
        assert_eq!(decide(&s, None, f(true, false, true, false)), (Mode::Normal, false));
    }

    #[test]
    fn options_and_rules() {
        let mut s = Settings::default();
        s.general.slim_strip = false;
        assert_eq!(decide(&s, None, f(true, false, false, true)).0, Mode::Normal);
        s.island.fullscreen_apps = FullscreenApps::Keep;
        s.island.fullscreen_games = FullscreenGames::Keep;
        assert_eq!(decide(&s, None, f(true, true, false, false)).0, Mode::Normal);
        assert_eq!(decide(&s, None, f(true, true, true, false)), (Mode::Normal, true));
        s.gaming.hide_in_fullscreen = true;
        assert_eq!(decide(&s, None, f(true, true, false, false)).0, Mode::Hidden);
        let s = Settings::default();
        assert_eq!(decide(&s, Some("strip"), f(true, true, false, false)), (Mode::Hidden, true));
        assert_eq!(decide(&s, Some("normal"), f(true, true, true, false)), (Mode::Handle, false));
        // A "strip" rule wins over a global "Keep island".
        let mut k = Settings::default();
        k.island.fullscreen_games = FullscreenGames::Keep;
        assert_eq!(decide(&k, Some("strip"), f(true, true, false, false)), (Mode::Hidden, true));
        assert_eq!(games_mode(&k, Some("strip")), FullscreenGames::Strip);
        k.island.fullscreen_games = FullscreenGames::Hide;
        assert_eq!(games_mode(&k, Some("strip")), FullscreenGames::Strip);
        assert_eq!(games_mode(&k, None), FullscreenGames::Hide);
        assert_eq!(decide(&s, Some("hide"), f(true, false, false, false)).0, Mode::Hidden);
        assert_eq!(decide(&s, Some("hide"), f(false, false, false, false)).0, Mode::Normal);
        let mut s = Settings::default();
        s.island.layout_mode = LayoutMode::Bar;
        assert_eq!(decide(&s, None, f(true, false, false, true)).0, Mode::Normal);
    }

    #[test]
    fn maximized_is_not_fullscreen() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let over = RECT { left: -8, top: -8, right: 1928, bottom: 1088 }; // maximized, invisible borders
        let popup = WS_POPUP.0 | WS_VISIBLE.0;
        assert!(!fullscreen_rect(over, mon, true, WS_OVERLAPPEDWINDOW.0), "captioned maximized");
        assert!(!fullscreen_rect(over, mon, true, popup | WS_THICKFRAME.0), "frameless custom chrome, maximized");
        assert!(fullscreen_rect(mon, mon, false, popup), "borderless fullscreen");
        assert!(fullscreen_rect(mon, mon, true, popup), "maximized bare popup (F11 style)");
        assert!(!fullscreen_rect(RECT { bottom: 1040, ..mon }, mon, true, popup), "work area only");
    }

    #[test]
    fn rule_lookup_and_default_classifier() {
        let mut s = Settings::default();
        s.gaming.rules.push(crate::settings::AppRule { exe: "Game.exe".into(), action: "strip".into() });
        assert_eq!(rule(&s, "game.exe"), Some("strip"));
        assert_eq!(rule(&s, "other.exe"), None);
        let fg = |exe: &str, class: &str| Foreground { exe: exe.into(), class: class.into(), ..Default::default() };
        assert!(is_game(&fg("cs2.exe", "")));
        assert!(is_game(&fg("x.exe", "UnityWndClass")));
        assert!(!is_game(&fg("chrome.exe", "Chrome_WidgetWin_1")));
    }
}
