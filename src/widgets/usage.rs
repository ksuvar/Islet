//! Screen time (foreground time per app today) and Play time (time per game today). Local only: kept in
//! `%APPDATA%\Islet\usage.json`, never sent anywhere.
//!
//! The `UsageTracker` feature runs only while one of the two widgets is placed (island or desktop list).
//! It is event-driven: a foreground WinEvent hook (`WINEVENT_OUTOFCONTEXT`, delivered to the UI thread),
//! `Event::GameFullscreen` for games, and pauses on lock (WTS session notifications), sleep and display
//! off (power broadcasts). No timers. Processes are only named (`PROCESS_QUERY_LIMITED_INFORMATION`).

use super::Widget;
use super::kit::{self, PAD, Refresh};
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::{Settings, touched};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};

const IDS: [&str; 2] = ["screen_time", "play_time"];

#[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Day {
    pub date: String,
    /// Display name -> seconds.
    pub apps: BTreeMap<String, u64>,
    pub games: BTreeMap<String, u64>,
}

/// One running span: what is counted since when.
#[derive(Default)]
struct Span(Option<(String, Instant)>);

impl Span {
    /// Adds the time since the last accrual to `into` and restarts the span at `now`.
    fn accrue(&mut self, into: &mut BTreeMap<String, u64>, now: Instant, counting: bool) {
        if let Some((name, since)) = &mut self.0 {
            if counting {
                *into.entry(name.clone()).or_default() += now.duration_since(*since).as_secs();
            }
            // Whole seconds were added; keep the remainder for the next accrual.
            let rem = now.duration_since(*since).as_millis() as u64 % 1000;
            *since = now - Duration::from_millis(if counting { rem } else { 0 });
        }
    }
}

#[derive(Default)]
struct Store {
    day: Day,
    app: Span,
    game: Span,
    locked: bool,
    asleep: bool,
    display_off: bool,
    /// Exe path -> display name.
    names: HashMap<String, String>,
}

impl Store {
    fn counting(&self) -> bool {
        !self.locked && !self.asleep && !self.display_off
    }

    /// Brings the totals up to now (and rolls over at midnight).
    fn accrue(&mut self) {
        let now = Instant::now();
        let c = self.counting();
        self.app.accrue(&mut self.day.apps, now, c);
        self.game.accrue(&mut self.day.games, now, c);
        let today = kit::today();
        if self.day.date != today {
            if !self.day.date.is_empty() {
                save(&self.day);
            }
            self.day = Day { date: today, ..Default::default() };
        }
    }
}

thread_local! {
    /// UI thread only (the WinEvent callback runs there too).
    static STORE: RefCell<Store> = RefCell::default();
}

fn path() -> std::path::PathBuf {
    crate::log::data_dir().join("usage.json")
}

fn save(d: &Day) {
    if let Ok(b) = serde_json::to_vec(d)
        && let Err(e) = std::fs::write(path(), b)
    {
        crate::log_warn!("usage: save failed: {e}");
    }
}

fn load() -> Day {
    let d: Day = std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    if d.date == kit::today() { d } else { Day { date: kit::today(), ..Default::default() } }
}

/// The `n` biggest entries and the total, for the widgets.
pub fn top(m: &BTreeMap<String, u64>, n: usize) -> (u64, Vec<(String, u64)>) {
    let mut v: Vec<(String, u64)> = m.iter().filter(|(_, s)| **s >= 60).map(|(k, s)| (k.clone(), *s)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let total = m.values().sum();
    v.truncate(n);
    (total, v)
}

/// "Game.exe" -> "Game".
pub fn exe_title(exe: &str) -> String {
    let f = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let stem = f.strip_suffix(".exe").or_else(|| f.strip_suffix(".EXE")).unwrap_or(f);
    let mut c = stem.chars();
    c.next().map(|first| first.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The FileDescription of an exe ("Google Chrome"), else its title-cased name.
fn describe(path: &str) -> String {
    use windows::Win32::Storage::FileSystem::*;
    use windows::core::HSTRING;
    let p = HSTRING::from(path);
    unsafe {
        let n = GetFileVersionInfoSizeW(&p, None);
        if n > 0 && n < 1 << 20 {
            let mut buf = vec![0u8; n as usize];
            if GetFileVersionInfoW(&p, None, n, buf.as_mut_ptr() as _).is_ok() {
                let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
                if VerQueryValueW(buf.as_ptr() as _, &HSTRING::from("\\VarFileInfo\\Translation"), &mut ptr, &mut len).as_bool() && len >= 4 {
                    let tr = std::slice::from_raw_parts(ptr as *const u16, 2);
                    let key = format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", tr[0], tr[1]);
                    if VerQueryValueW(buf.as_ptr() as _, &HSTRING::from(key), &mut ptr, &mut len).as_bool() && len > 1 {
                        let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr as *const u16, len as usize - 1));
                        let s = s.trim().to_string();
                        if !s.is_empty() && s.len() < 64 {
                            return s;
                        }
                    }
                }
            }
        }
    }
    exe_title(path)
}

/// Display name of the app owning `hwnd`; `None` for the desktop, the taskbar, our own windows.
fn app_of(hwnd: HWND, names: &mut HashMap<String, String>) -> Option<String> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::*;
    use windows::Win32::UI::WindowsAndMessaging::*;
    use windows::core::PWSTR;
    unsafe {
        let mut class = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut class) as usize;
        let class = String::from_utf16_lossy(&class[..n]);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return None;
        }
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        let exe = path.rsplit('\\').next().unwrap_or_default().to_ascii_lowercase();
        if exe == "lockapp.exe" {
            return None;
        }
        if exe == "applicationframehost.exe" {
            // Store apps live in a frame host; their window title is the app's name.
            let mut title = [0u16; 128];
            let n = GetWindowTextW(hwnd, &mut title) as usize;
            return (n > 0).then(|| String::from_utf16_lossy(&title[..n]));
        }
        Some(names.entry(path.clone()).or_insert_with(|| describe(&path)).clone())
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    STORE.with(|s| {
        let Ok(mut s) = s.try_borrow_mut() else { return };
        s.accrue();
        let st = &mut *s;
        let app = app_of(hwnd, &mut st.names);
        st.app.0 = app.map(|a| (a, Instant::now()));
    });
}

fn wanted(s: &Settings) -> bool {
    IDS.iter().any(|id| s.widgets.island.iter().any(|x| x == id) || s.widgets.desktop.iter().any(|d| d.id == *id))
}

/// Feature: tracks foreground app and game time while a usage widget is placed.
#[derive(Default)]
pub struct UsageTracker {
    hook: Option<HWINEVENTHOOK>,
    power: Option<windows::Win32::System::Power::HPOWERNOTIFY>,
}

impl UsageTracker {
    fn start(&mut self, ctx: &mut Ctx) {
        use windows::Win32::UI::WindowsAndMessaging::{EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, WINEVENT_OUTOFCONTEXT};
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.day = load();
            let st = &mut *s;
            let fg = unsafe { GetForegroundWindow() };
            st.app.0 = app_of(fg, &mut st.names).map(|a| (a, Instant::now()));
        });
        unsafe {
            let h = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT);
            self.hook = (!h.is_invalid()).then_some(h);
            let _ = windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(ctx.hwnd, 0);
            self.power = windows::Win32::System::Power::RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(ctx.hwnd.0),
                &windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE,
                windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE,
            )
            .ok();
        }
        crate::log_info!("usage: tracking");
    }

    fn stop(&mut self) {
        let Some(h) = self.hook.take() else { return };
        unsafe {
            let _ = UnhookWinEvent(h);
            // The session registration on the shared message window stays: it is per window, not counted, and the
            // wallpaper feature relies on it too.
            if let Some(p) = self.power.take() {
                let _ = windows::Win32::System::Power::UnregisterPowerSettingNotification(p);
            }
        }
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.accrue();
            save(&s.day);
            *s = Store::default();
        });
    }
}

impl Feature for UsageTracker {
    fn id(&self) -> &'static str {
        "widgets.usage"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        if wanted(ctx.settings()) {
            self.start(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
        const WM_POWERBROADCAST: u32 = 0x0218;
        match ev {
            Event::SettingsChanged(p) if touched(p, "widgets.island") || touched(p, "widgets.desktop") => {
                match (wanted(ctx.settings()), self.hook.is_some()) {
                    (true, false) => self.start(ctx),
                    (false, true) => self.stop(),
                    _ => {}
                }
            }
            _ if self.hook.is_none() => {}
            Event::GameFullscreen(on, exe) => STORE.with(|s| {
                let mut s = s.borrow_mut();
                s.accrue();
                s.game.0 = on.then(|| (exe_title(exe), Instant::now()));
            }),
            Event::WinMsg { msg, wparam, data, .. } => {
                let set = |f: &dyn Fn(&mut Store)| {
                    STORE.with(|s| {
                        let mut s = s.borrow_mut();
                        s.accrue();
                        f(&mut s);
                        if !s.counting() {
                            // Away (locked, asleep, screen off): a good moment to keep today's totals.
                            save(&s.day);
                        }
                    })
                };
                match (*msg, *wparam) {
                    (WM_WTSSESSION_CHANGE, 7) => set(&|s| s.locked = true),
                    (WM_WTSSESSION_CHANGE, 8) => set(&|s| s.locked = false),
                    (WM_POWERBROADCAST, 0x4) => set(&|s| s.asleep = true),
                    (WM_POWERBROADCAST, 0x12) | (WM_POWERBROADCAST, 0x7) => set(&|s| s.asleep = false),
                    // PBT_POWERSETTINGCHANGE: GUID (16), length (4), state (0 off, 1 on, 2 dimmed).
                    (WM_POWERBROADCAST, 0x8013) if data.len() >= 24 => {
                        let guid = unsafe { std::ptr::read_unaligned(data.as_ptr() as *const windows::core::GUID) };
                        if guid == windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE {
                            let off = data[20] == 0;
                            set(&|s| s.display_off = off);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.stop();
    }
}

/// The Screen time (`games` = false) or Play time widget.
pub struct Usage {
    games: bool,
    total: u64,
    rows: Vec<(String, u64)>,
    refresh: Refresh,
}

impl Usage {
    pub fn new(games: bool) -> Self {
        Self { games, total: 0, rows: Vec::new(), refresh: Refresh::new("wb.usage", Duration::from_secs(60)) }
    }

    fn read(&mut self) {
        (self.total, self.rows) = STORE.with(|s| {
            let mut s = s.borrow_mut();
            s.accrue();
            top(if self.games { &s.day.games } else { &s.day.apps }, 3)
        });
    }
}

impl Widget for Usage {
    fn id(&self) -> &'static str {
        IDS[self.games as usize]
    }
    fn name(&self) -> &'static str {
        if self.games { "wb.play_time" } else { "wb.screen_time" }
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.refresh.shown(ctx, visible);
        if visible {
            self.read();
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if self.refresh.fired(ev) || (self.refresh.visible && matches!(ev, Event::GameFullscreen(..))) {
            self.read();
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, &format!("{} · {}", t(self.name()), t("wb.today")), alpha);
        let w = r.w - 2.0 * PAD;
        if self.rows.is_empty() {
            kit::status(c, r, t(if self.games { "wb.play_time.none" } else { "wb.screen_time.none" }), alpha);
            return;
        }
        c.text(&kit::dur(self.total), Rect::new(r.x + PAD, r.y + 26.0, w, 28.0), Font::display(22.0), c.pal.fg.alpha(alpha));
        let max = self.rows.first().map_or(1, |r| r.1.max(1)) as f32;
        for (i, (name, secs)) in self.rows.iter().enumerate() {
            let y = r.y + 58.0 + i as f32 * 20.0;
            c.text(name, Rect::new(r.x + PAD, y, w - 58.0, 15.0), Font::ui(11.0), c.pal.fg2.alpha(alpha));
            c.text(&kit::dur(*secs), Rect::new(r.r() - PAD - 58.0, y, 58.0, 15.0), Font::ui(11.0).right(), c.pal.fg2.alpha(alpha));
            kit::bar(c, Rect::new(r.x + PAD, y + 15.0, w, 2.0), *secs as f32 / max, c.pal.accent, alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_accrue_only_while_counting() {
        let mut m = BTreeMap::new();
        let t0 = Instant::now();
        let mut s = Span(Some(("Editor".into(), t0)));
        s.accrue(&mut m, t0 + Duration::from_millis(2500), true);
        assert_eq!(m["Editor"], 2);
        s.accrue(&mut m, t0 + Duration::from_millis(3600), true);
        assert_eq!(m["Editor"], 3, "the half second left over is kept");
        s.accrue(&mut m, t0 + Duration::from_secs(100), false);
        assert_eq!(m["Editor"], 3, "locked time is not counted");
        s.accrue(&mut m, t0 + Duration::from_secs(105), true);
        assert_eq!(m["Editor"], 8);
    }

    #[test]
    fn top_and_names() {
        let m: BTreeMap<String, u64> = [("A".into(), 600), ("B".into(), 3600), ("C".into(), 30), ("D".into(), 600)].into();
        let (total, v) = top(&m, 2);
        assert_eq!(total, 4830);
        assert_eq!(v, vec![("B".to_string(), 3600), ("A".to_string(), 600)]);
        assert_eq!(exe_title("C:\\Games\\shooter.exe"), "Shooter");
        assert_eq!(exe_title("Game.EXE"), "Game");
        let d: Day = serde_json::from_str(r#"{"date":"2026-12-02","apps":{"X":5}}"#).unwrap();
        assert_eq!(d.apps["X"], 5);
        assert!(d.games.is_empty());
    }
}
