//! Quick status shared by the taskbar and Bar mode: clock + date (one timer per minute, aligned to the
//! minute), network (NetworkStatusChanged, no polling), volume and battery (from their events), and the
//! Windows flyouts they open. Windows' own panels are opened, never re-created (see ARCHITECTURE.md).
//! Also the notification-area overflow ("show hidden icons") of Windows' taskbar.

use crate::app::Ctx;
use crate::event::Event;
use crate::island::bar::BarItem;
use crate::gfx::{Canvas, Font, Rect};
use windows::Networking::Connectivity::*;
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

pub const NET_CHANGED: &str = "taskbar.net";
const PBT_APMPOWERSTATUSCHANGE: usize = 0xA;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Net {
    #[default]
    None,
    Wifi,
    Wired,
}

impl Net {
    pub fn glyph(self) -> char {
        match self {
            Net::Wifi => '\u{E701}',
            Net::Wired => '\u{E839}',
            Net::None => '\u{E774}',
        }
    }
}

/// Which Windows panel to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flyout {
    Network,
    Quick,
    Notifications,
}

pub fn open(f: Flyout) {
    let uri = match f {
        Flyout::Network => w!("ms-availablenetworks:"),
        Flyout::Quick => w!("ms-actioncenter:controlcenter/&showFooter=true"),
        // Windows 11 shows the calendar with it; Windows 10 the Action Center.
        Flyout::Notifications => w!("ms-actioncenter:"),
    };
    unsafe {
        ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL);
    }
}

/// Opens Windows' Start menu (the user turned ours off).
pub fn windows_start() {
    unsafe {
        if let Ok(t) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            let _ = PostMessageW(Some(t), WM_SYSCOMMAND, WPARAM(SC_TASKLIST as usize), LPARAM(0));
        }
    }
}

/// Opens Windows' notification-area overflow ("show hidden icons"). Windows 10: the chevron button is a
/// real child window. Windows 11: it is a XAML button, invoked through UI Automation.
pub fn open_overflow() {
    unsafe {
        let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) else { return };
        if let Ok(notify) = FindWindowExW(Some(tray), None, w!("TrayNotifyWnd"), PCWSTR::null())
            && let Ok(btn) = FindWindowExW(Some(notify), None, w!("Button"), PCWSTR::null())
        {
            let _ = PostMessageW(Some(btn), BM_CLICK, WPARAM(0), LPARAM(0));
            return;
        }
        if let Err(e) = uia_invoke(tray, "SystemTrayIcon") {
            crate::log_warn!("taskbar: overflow chevron not found ({e})");
        }
    }
}

unsafe fn uia_invoke(root: HWND, automation_id: &str) -> Result<()> {
    unsafe {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?;
        let el = uia.ElementFromHandle(root)?;
        let all = el.FindAll(TreeScope_Descendants, &uia.CreateTrueCondition()?)?;
        for i in 0..all.Length()? {
            let e = all.GetElement(i)?;
            if e.CurrentAutomationId().is_ok_and(|id| id == automation_id) {
                let p: IUIAutomationInvokePattern = e.GetCurrentPatternAs(UIA_InvokePatternId)?;
                return p.Invoke();
            }
        }
        Err(E_FAIL.into())
    }
}

fn net_now() -> Net {
    let Ok(p) = NetworkInformation::GetInternetConnectionProfile() else { return Net::None };
    if p.GetNetworkConnectivityLevel().is_ok_and(|l| l == NetworkConnectivityLevel::None) {
        return Net::None;
    }
    if p.IsWlanConnectionProfile().unwrap_or(false) { Net::Wifi } else { Net::Wired }
}

/// (percent, charging) when the PC has a battery.
fn battery_now() -> Option<(u8, bool)> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128 = no system battery, 255 = unknown.
    (s.BatteryFlag & 128 == 0 && s.BatteryFlag != 255 && s.BatteryLifePercent <= 100).then_some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

pub fn battery_glyph(pct: u8, charging: bool) -> char {
    // Segoe glyphs: Battery0..9 = E850..E859, Battery10 = E83F; BatteryCharging0..8 = E85A..E862, 9 = E83E.
    let step = (pct.min(100) as u32 + 5) / 10;
    let code = match (charging, step) {
        (false, 10) => 0xE83F,
        (false, s) => 0xE850 + s,
        (true, s) if s >= 9 => 0xE83E,
        (true, s) => 0xE85A + s,
    };
    char::from_u32(code).unwrap_or('\u{E850}')
}

/// Time and date in the user's formats, honouring the 12/24 h choice.
pub fn clock_strings(fmt: crate::settings::TimeFormat) -> (String, String) {
    use crate::settings::TimeFormat;
    let pattern = match fmt {
        TimeFormat::System => None,
        TimeFormat::Twelve => Some(w!("h:mm tt")),
        TimeFormat::TwentyFour => Some(w!("HH:mm")),
    };
    let mut t = [0u16; 64];
    let mut d = [0u16; 64];
    unsafe {
        let n = match pattern {
            Some(p) => GetTimeFormatEx(PCWSTR::null(), TIME_FORMAT_FLAGS(0), None, p, Some(&mut t)),
            None => GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut t)),
        };
        let m = GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, None, PCWSTR::null(), Some(&mut d), PCWSTR::null());
        let s = |b: &[u16], n: i32| String::from_utf16_lossy(&b[..(n.max(1) - 1) as usize]);
        (s(&t, n), s(&d, m))
    }
}

/// Milliseconds until the next minute starts (+50 ms so the new minute is surely there).
pub fn ms_to_next_minute() -> u32 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let into = (now.as_millis() % 60_000) as u32;
    60_000 - into + 50
}

/// Live quick-status state. `start` subscribes, `stop` unsubscribes; `on_event` returns true on a change.
#[derive(Default)]
pub struct Status {
    pub time: String,
    pub date: String,
    pub net: Net,
    pub volume: Option<(f32, bool)>,
    pub battery: Option<(u8, bool)>,
    token: Option<i64>,
    timer: &'static str,
}

impl Status {
    pub fn running(&self) -> bool {
        !self.timer.is_empty()
    }

    pub fn start(&mut self, ctx: &mut Ctx, timer: &'static str) {
        if self.running() {
            return;
        }
        self.timer = timer;
        self.tick_clock(ctx);
        self.net = net_now();
        self.battery = battery_now();
        let tx = ctx.sender.clone();
        let h = NetworkStatusChangedEventHandler::new(move |_| {
            tx.send(Event::Custom(NET_CHANGED, serde_json::Value::Null));
            Ok(())
        });
        self.token = NetworkInformation::NetworkStatusChanged(&h).inspect_err(|e| crate::log_warn!("taskbar: network events: {e}")).ok();
    }

    pub fn stop(&mut self, ctx: &mut Ctx) {
        if !self.running() {
            return;
        }
        ctx.timers.kill(self.timer);
        self.timer = "";
        if let Some(t) = self.token.take() {
            let _ = NetworkInformation::RemoveNetworkStatusChanged(t);
        }
    }

    fn tick_clock(&mut self, ctx: &mut Ctx) {
        (self.time, self.date) = clock_strings(ctx.settings().widgets.time_format);
        ctx.timers.set(self.timer, ms_to_next_minute(), false);
    }

    /// Volume is tracked even while stopped (the audio service reports it once, at start-up).
    pub fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) -> bool {
        match ev {
            Event::Volume { level, muted, .. } => {
                let v = Some((*level, *muted));
                let changed = self.volume.map(|(l, m)| ((l * 100.0).round(), m)) != v.map(|(l, m)| ((l * 100.0).round(), m));
                self.volume = v;
                changed && self.running()
            }
            _ if !self.running() => false,
            Event::Timer(n) if *n == self.timer => {
                self.tick_clock(ctx);
                true
            }
            Event::Custom(NET_CHANGED, _) => {
                let n = net_now();
                std::mem::replace(&mut self.net, n) != n
            }
            Event::WinMsg { msg: WM_POWERBROADCAST, wparam: PBT_APMPOWERSTATUSCHANGE, .. } => {
                let b = battery_now();
                std::mem::replace(&mut self.battery, b) != b
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "widgets.time_format") || crate::settings::touched(p, "general.language") => {
                self.tick_clock(ctx);
                true
            }
            _ => false,
        }
    }
}

// ---- Bar mode: right-side status items ------------------------------------------------------------------

/// One status item in the Bar's right zone.
struct Item {
    glyph: Option<char>,
    text: String,
    flyout: Flyout,
}

impl BarItem for Item {
    fn width(&self) -> f32 {
        if self.text.is_empty() { 20.0 } else { 6.0 + self.text.chars().count() as f32 * 7.2 + if self.glyph.is_some() { 22.0 } else { 0.0 } }
    }

    fn draw(&self, c: &mut Canvas, r: Rect) {
        let p = c.pal;
        let mut x = r.x;
        if let Some(g) = self.glyph {
            c.icon(g, Rect::new(x, r.y, 20.0, r.h), 14.0, p.fg);
            x += 22.0;
        }
        if !self.text.is_empty() {
            c.text(&self.text, Rect::new(x, r.y, r.r() - x + 4.0, r.h), Font::ui(12.5).semibold(), p.fg);
        }
    }

    fn on_click(&mut self, _ctx: &mut Ctx) {
        open(self.flyout);
    }
}

const BAR_IDS: [&str; 4] = ["taskbar.bar.clock", "taskbar.bar.battery", "taskbar.bar.volume", "taskbar.bar.net"];

/// Wi-Fi / volume / battery / clock on the right of the Bar (Bar layout mode). Clicking opens the Windows panel.
#[derive(Default)]
pub struct BarStatus {
    st: Status,
}

impl BarStatus {
    fn wanted(ctx: &Ctx) -> bool {
        ctx.settings().island.layout_mode == crate::settings::LayoutMode::Bar
    }

    fn sync(&mut self, ctx: &mut Ctx) {
        let on = Self::wanted(ctx);
        if on && !self.st.running() {
            self.st.start(ctx, "taskbar.bar_clock");
        } else if !on && self.st.running() {
            self.st.stop(ctx);
            for id in BAR_IDS {
                ctx.island.set_bar_item(id, false, None);
            }
            return;
        }
        if on {
            self.push(ctx);
        }
    }

    /// Re-adds every item so their order stays fixed (the Bar lays out right items in insertion order).
    fn push(&self, ctx: &mut Ctx) {
        let s = &self.st;
        for id in BAR_IDS {
            ctx.island.set_bar_item(id, false, None);
        }
        let date = format!("{}  {}", s.date, s.time);
        ctx.island.set_bar_item(BAR_IDS[0], false, Some(Box::new(Item { glyph: None, text: date, flyout: Flyout::Notifications })));
        if let Some((pct, ch)) = s.battery {
            ctx.island.set_bar_item(BAR_IDS[1], false, Some(Box::new(Item { glyph: Some(battery_glyph(pct, ch)), text: format!("{pct}%"), flyout: Flyout::Quick })));
        }
        if let Some((l, m)) = s.volume {
            ctx.island.set_bar_item(BAR_IDS[2], false, Some(Box::new(Item { glyph: Some(crate::huds::volume::glyph(l, m)), text: String::new(), flyout: Flyout::Quick })));
        }
        ctx.island.set_bar_item(BAR_IDS[3], false, Some(Box::new(Item { glyph: Some(s.net.glyph()), text: String::new(), flyout: Flyout::Network })));
    }
}

impl crate::app::Feature for BarStatus {
    fn id(&self) -> &'static str {
        "taskbar.bar_status"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "island.layout_mode")
        {
            self.sync(ctx);
        }
        if self.st.on_event(ctx, ev) {
            self.push(ctx);
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        self.st.stop(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_alignment() {
        let ms = ms_to_next_minute();
        assert!((50..=60_050).contains(&ms));
    }

    #[test]
    fn battery_glyphs() {
        assert_eq!(battery_glyph(0, false), '\u{E850}');
        assert_eq!(battery_glyph(100, false), '\u{E83F}');
        assert_eq!(battery_glyph(44, false), '\u{E854}');
        assert_eq!(battery_glyph(54, true), '\u{E85F}');
        assert_eq!(battery_glyph(100, true), '\u{E83E}');
    }
}
