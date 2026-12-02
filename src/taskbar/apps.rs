//! What the taskbar shows: pinned apps + running windows grouped by app (AppUserModelID, else the exe
//! path), kept current by out-of-context WinEvent hooks (create / destroy / show / hide / cloak / rename /
//! foreground / minimize / move), coalesced into one rescan per burst. Also launching, activating and closing.
//!
//! A pin is a string: a `.lnk` path, an `.exe` path, or a Start "apps folder" id (an AppUserModelID or a
//! `{KNOWNFOLDERID}\path\app.exe` parsing name). [`Pin::resolve`] turns it into the key running windows
//! match on.

use crate::event::{Event, Sender};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Com::StructuredStorage::PropVariantToBSTR;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// `System.AppUserModel.ID` (defined here to avoid pulling in the whole EnhancedStorage feature).
const PKEY_AUMID: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
pub const CHANGED: &str = "taskbar.windows";

/// A window the taskbar shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    pub title: String,
    /// Grouping key (lower case): AppUserModelID, else the exe path.
    pub key: String,
    /// The same, original case (what pinning stores and launching opens).
    pub id: String,
    pub exe: String,
    /// HMONITOR the window is mostly on.
    pub monitor: isize,
}

impl Win {
    pub fn h(&self) -> HWND {
        HWND(self.hwnd as _)
    }
}

/// One taskbar button: a pinned app and/or a running app with its windows.
#[derive(Clone, Debug, PartialEq)]
pub struct App {
    pub key: String,
    /// The pin string when pinned.
    pub pin: Option<String>,
    /// What "open" starts: the pin, else the running app's id.
    pub launch: String,
    pub name: String,
    /// What the icon is loaded from (a path or `shell:AppsFolder\<id>`).
    pub icon: String,
    /// Indexes into the window list, in z-order (most recent first).
    pub wins: Vec<usize>,
}

/// A resolved pin.
#[derive(Clone, Debug)]
pub struct Pin {
    pub raw: String,
    pub key: String,
    pub name: String,
    pub icon: String,
}

thread_local! {
    static SENDER: RefCell<Option<Sender>> = const { RefCell::new(None) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    /// Windows' taskbar showed itself while we hide it (Start, Explorer quirks): hide it again.
    static TRAY_SHOWN: Cell<bool> = const { Cell::new(false) };
    /// Window moves matter only for per-screen apps and "hide over maximized"; otherwise they are dropped.
    static MOVES: Cell<bool> = const { Cell::new(false) };
    /// (hwnd, key, exe) of windows seen by the last scan: a window's app never changes, so moves and renames
    /// (busy event streams) cost no process or property-store queries.
    static KEYS: RefCell<Vec<(isize, String, String)>> = const { RefCell::new(Vec::new()) };
    static NAMES: RefCell<std::collections::HashMap<String, String>> = RefCell::new(std::collections::HashMap::new());
}

/// Pure visibility rule of Windows' taskbar: app windows and unowned, activatable top-level windows.
pub fn shows(ex: u32, owned: bool, cloaked: bool, titled: bool) -> bool {
    let app = ex & WS_EX_APPWINDOW.0 != 0;
    if cloaked || !titled {
        return false;
    }
    app || (!owned && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0)
}

/// Never sends WM_GETTEXT (a hung app cannot stall us).
pub fn title(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { InternalGetWindowText(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn cloaked(h: HWND) -> bool {
    let mut v = 0u32;
    unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut v as *mut _ as _, 4) }.is_ok() && v != 0
}

/// The explicit AppUserModelID of a window ("" when it has none).
pub fn window_aumid(h: HWND) -> String {
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) else { return String::new() };
        let Ok(v) = store.GetValue(&PKEY_AUMID) else { return String::new() };
        PropVariantToBSTR(&v).map(|b| String::from_utf16_lossy(&b)).unwrap_or_default()
    }
}

/// Every window Windows' taskbar would show, in z-order (topmost first).
pub fn scan() -> Vec<Win> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe { (*(lp.0 as *mut Vec<HWND>)).push(h) };
        TRUE
    }
    let mut all: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize));
    }
    let me = unsafe { GetCurrentProcessId() };
    let cache = KEYS.take();
    let mut out = Vec::new();
    for h in all {
        unsafe {
            if !IsWindowVisible(h).as_bool() {
                continue;
            }
            let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let owned = GetWindow(h, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            let t = title(h);
            if !shows(ex, owned, !t.is_empty() && cloaked(h), !t.is_empty()) {
                continue;
            }
            let (id, exe) = match cache.iter().find(|c| c.0 == h.0 as isize) {
                Some(c) => (c.1.clone(), c.2.clone()),
                None => {
                    let mut pid = 0;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    if pid == me {
                        continue;
                    }
                    let exe = crate::island::fullscreen::image_path(pid);
                    let aumid = window_aumid(h);
                    (if aumid.is_empty() { exe.clone() } else { aumid }, exe)
                }
            };
            out.push(Win { hwnd: h.0 as isize, title: t, key: id.to_lowercase(), id, exe, monitor: MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST).0 as isize });
        }
    }
    KEYS.set(out.iter().map(|w| (w.hwnd, w.id.clone(), w.exe.clone())).collect());
    out
}

/// Groups windows under pins (in pin order), then running apps in the order they were first seen (`order`
/// keeps that order across rescans).
pub fn group(pins: &[Pin], wins: &[Win], order: &mut Vec<String>) -> Vec<App> {
    for w in wins {
        if !order.contains(&w.key) {
            order.push(w.key.clone());
        }
    }
    order.retain(|k| wins.iter().any(|w| &w.key == k));
    let idx = |key: &str| wins.iter().enumerate().filter(|(_, w)| w.key == key).map(|(i, _)| i).collect::<Vec<_>>();
    let mut apps: Vec<App> =
        pins.iter().map(|p| App { key: p.key.clone(), pin: Some(p.raw.clone()), launch: p.raw.clone(), name: p.name.clone(), icon: p.icon.clone(), wins: idx(&p.key) }).collect();
    for k in order.iter() {
        if apps.iter().any(|a| &a.key == k) {
            continue;
        }
        let ws = idx(k);
        let Some(&first) = ws.first() else { continue };
        let w = &wins[first];
        let aumid = !w.key.contains(":\\");
        let icon = if aumid { format!("shell:AppsFolder\\{}", w.id) } else { w.exe.clone() };
        let name = if w.exe.is_empty() { w.title.clone() } else { app_name(&w.exe) };
        apps.push(App { key: k.clone(), pin: None, launch: w.id.clone(), name, icon, wins: ws });
    }
    apps
}

/// The app's display name from its version resource, cached (group() runs on every window event).
fn app_name(exe: &str) -> String {
    NAMES.with(|n| n.borrow_mut().entry(exe.to_string()).or_insert_with(|| crate::island::fullscreen::app_name(exe)).clone())
}

// ---- pins ----------------------------------------------------------------------------------------------

/// `{GUID}\rest` (an apps-folder parsing name) with the known folder expanded to its path.
pub fn expand_known_folder(s: &str) -> String {
    let Some(rest) = s.strip_prefix('{') else { return s.to_string() };
    let Some((guid, tail)) = rest.split_once('}') else { return s.to_string() };
    let Ok(g) = GUID::try_from(guid) else { return s.to_string() };
    unsafe {
        let Ok(p) = SHGetKnownFolderPath(&g, KNOWN_FOLDER_FLAG(0), None) else { return s.to_string() };
        let path = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        format!("{path}{tail}")
    }
}

/// What a pin string points at: (key, icon source, launch is an apps-folder id).
pub fn classify(raw: &str) -> (bool, bool) {
    let lower = raw.to_lowercase();
    (lower.ends_with(".lnk"), !lower.contains(":\\"))
}

impl Pin {
    pub fn resolve(raw: &str) -> Pin {
        let (lnk, appid) = classify(raw);
        let stem = raw.rsplit('\\').next().unwrap_or(raw).rsplit_once('.').map_or(raw, |(s, _)| s).to_string();
        if lnk {
            let key = link_key(raw).unwrap_or_else(|| raw.to_lowercase());
            return Pin { raw: raw.into(), key, name: stem, icon: raw.into() };
        }
        if appid {
            let icon = format!("shell:AppsFolder\\{raw}");
            let name = display_name(&icon).unwrap_or(stem);
            return Pin { raw: raw.into(), key: expand_known_folder(raw).to_lowercase(), name, icon };
        }
        Pin { raw: raw.into(), key: raw.to_lowercase(), name: crate::island::fullscreen::app_name(raw), icon: raw.into() }
    }
}

/// A shortcut's AppUserModelID (when it sets one), else its target path; lower case.
fn link_key(lnk: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(lnk), STGM_READ).ok()?;
        let mut buf = [0u16; 520];
        let _ = link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32);
        let n = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let target = String::from_utf16_lossy(&buf[..n]);
        let target = expand_env(&target);
        let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| s.GetValue(&PKEY_AUMID).ok()).and_then(|v| PropVariantToBSTR(&v).ok()).map(|b| String::from_utf16_lossy(&b));
        match aumid.filter(|a| !a.is_empty()) {
            Some(a) => Some(a.to_lowercase()),
            None => (!target.is_empty()).then(|| target.to_lowercase()),
        }
    }
}

fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src = HSTRING::from(s);
    let mut buf = [0u16; 1024];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() { s.to_string() } else { String::from_utf16_lossy(&buf[..n - 1]) }
}

/// Display name of a shell item (`shell:AppsFolder\<id>`, a path).
pub fn display_name(parsing: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(parsing), None).ok()?;
        let p = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

/// The user's Windows taskbar pins (the shortcuts in the taskband's "User Pinned" folder), as pin strings.
/// shortcut: Windows 11 Start pins live in an undocumented binary file and are not read; the taskbar pins are.
pub fn windows_pins() -> Vec<String> {
    let Some(appdata) = std::env::var_os("APPDATA") else { return Vec::new() };
    let dir = std::path::PathBuf::from(appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|d| d.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).map(|p| p.display().to_string()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

// ---- actions -------------------------------------------------------------------------------------------

/// Opens a pin / apps-folder id / path.
pub fn launch(raw: &str) {
    let (_, appid) = classify(raw);
    let target = if appid { format!("shell:AppsFolder\\{raw}") } else { raw.to_string() };
    unsafe {
        let r = ShellExecuteW(None, w!("open"), &HSTRING::from(target.as_str()), None, None, SW_SHOWNORMAL);
        if r.0 as isize <= 32 {
            crate::log_warn!("taskbar: could not open {target}");
        }
    }
}

/// Brings a window to the front (restoring it when minimized). Allowed because the user just clicked us or
/// pressed one of our hotkeys.
pub fn activate(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if !SetForegroundWindow(h).as_bool() {
            SwitchToThisWindow(h, true);
        }
    }
}

pub fn minimize(h: HWND) {
    unsafe {
        let _ = ShowWindowAsync(h, SW_MINIMIZE);
    }
}

/// Asks a window to close (it may still ask to save).
pub fn close(h: HWND) {
    unsafe {
        let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
    }
}

pub fn foreground() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

// ---- change hooks --------------------------------------------------------------------------------------

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || h.is_invalid() {
        return;
    }
    // Only top-level windows matter (child controls fire most of these too).
    if unsafe { GetAncestor(h, GA_ROOT) } != h {
        return;
    }
    if ev == EVENT_OBJECT_LOCATIONCHANGE && !MOVES.get() {
        return;
    }
    if ev == EVENT_OBJECT_SHOW && super::shellbar::is_tray(h) {
        TRAY_SHOWN.set(true);
    }
    if !PENDING.replace(true) {
        SENDER.with(|s| {
            if let Some(s) = &*s.borrow() {
                s.send(Event::Custom(CHANGED, serde_json::Value::Null));
            }
        });
    }
}

/// Called when handling [`CHANGED`]: re-arms the coalescing; true when Windows' taskbar showed itself.
pub fn take_pending() -> bool {
    PENDING.set(false);
    TRAY_SHOWN.replace(false)
}

/// Whether window moves should wake the taskbar (see [`MOVES`]).
pub fn follow_moves(on: bool) {
    MOVES.set(on);
}

/// The live hooks; unhooked on drop.
pub struct Hooks(Vec<HWINEVENTHOOK>);

impl Hooks {
    pub fn start(sender: Sender) -> Hooks {
        SENDER.with(|s| *s.borrow_mut() = Some(sender));
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            // create, destroy, show, hide (0x8000-0x8003)
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
            (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
            // Per-screen apps and "hide over maximized" follow moves; this one is busy, but coalesced.
            (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];
        let hooks = ranges
            .iter()
            .filter_map(|&(a, b)| {
                let h = unsafe { SetWinEventHook(a, b, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) };
                (!h.is_invalid()).then_some(h)
            })
            .collect();
        Hooks(hooks)
    }
}

impl Drop for Hooks {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        SENDER.with(|s| *s.borrow_mut() = None);
        PENDING.set(false);
        KEYS.take();
        NAMES.with(|n| n.borrow_mut().clear());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(key: &str, hwnd: isize) -> Win {
        Win { hwnd, title: format!("w{hwnd}"), key: key.into(), id: key.into(), exe: format!("c:\\{key}.exe"), monitor: 1 }
    }

    #[test]
    fn visibility_rule() {
        let tool = WS_EX_TOOLWINDOW.0;
        let app = WS_EX_APPWINDOW.0;
        assert!(shows(0, false, false, true));
        assert!(!shows(0, false, false, false), "untitled");
        assert!(!shows(0, false, true, true), "cloaked (other desktop, suspended app)");
        assert!(!shows(tool, false, false, true));
        assert!(shows(tool | app, false, false, true), "APPWINDOW wins");
        assert!(!shows(0, true, false, true), "owned dialog");
        assert!(shows(app, true, false, true));
        assert!(!shows(WS_EX_NOACTIVATE.0, false, false, true));
    }

    #[test]
    fn grouping_keeps_pins_first_and_running_order() {
        let pins = vec![Pin { raw: "b.lnk".into(), key: "b".into(), name: "B".into(), icon: "b.lnk".into() }];
        let wins = vec![w("c", 1), w("b", 2), w("a", 3), w("c", 4)];
        let mut order = vec!["a".to_string(), "gone".to_string()];
        let apps = group(&pins, &wins, &mut order);
        let keys: Vec<&str> = apps.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["b", "a", "c"], "pins, then first-seen order");
        assert_eq!(apps[0].wins, [1]);
        assert_eq!(apps[2].wins, [0, 3], "z-order kept");
        assert!(apps[0].pin.is_some() && apps[1].pin.is_none());
        assert_eq!(order, ["a", "c", "b"], "closed apps forgotten");
        let none = group(&pins, &[], &mut order);
        assert_eq!(none.len(), 1, "a pin stays without windows");
        assert!(order.is_empty());
    }

    #[test]
    fn pin_kinds() {
        assert_eq!(classify(r"C:\Users\x\Desktop\Tool.lnk"), (true, false));
        assert_eq!(classify(r"C:\Tools\app.exe"), (false, false));
        assert_eq!(classify("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), (false, true));
        assert_eq!(classify(r"{6D809377-6AF0-444B-8957-A3773F02200E}\App\app.exe"), (false, true));
        assert_eq!(expand_known_folder("plain"), "plain");
        assert_eq!(expand_known_folder("{not-a-guid}\\x"), "{not-a-guid}\\x");
    }
}
