//! Battery HUD: plugged in / unplugged (with time left when Windows knows it and `island.battery_time_left`),
//! and low battery at 20 / 10 / 5 %. Driven by WM_POWERBROADCAST (PBT_APMPOWERSTATUSCHANGE and the
//! battery-percentage / power-source power settings); nothing is polled. PCs without a battery never show it.

use super::power::Power;
use super::view::Info;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::Color;
use crate::i18n::t;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemServices::{GUID_ACDC_POWER_SOURCE, GUID_BATTERY_PERCENTAGE_REMAINING};
use windows::Win32::UI::WindowsAndMessaging::WM_POWERBROADCAST;

pub const GREEN: Color = Color::rgb(0x30d158);
pub const RED: Color = Color::rgb(0xff453a);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Batt {
    pub ac: bool,
    pub pct: u8,
    /// Seconds left on battery, when Windows has an estimate.
    pub secs: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Show {
    Plugged,
    Unplugged,
    Low(u8),
}

/// What to show for a change from `prev` to `now` (nothing for the first reading).
pub fn decide(prev: Option<Batt>, now: Batt) -> Option<Show> {
    let p = prev?;
    match (p.ac, now.ac) {
        (false, true) => Some(Show::Plugged),
        (true, false) => Some(Show::Unplugged),
        (false, false) => [20u8, 10, 5].into_iter().find(|&th| p.pct > th && now.pct <= th).map(Show::Low),
        _ => None,
    }
}

/// "3 h 12 min left" / "45 min left".
pub fn time_left(secs: u32) -> String {
    fill(secs, t("battery.left_hm"), t("battery.left_m"))
}

fn fill(secs: u32, hm: &str, only_m: &str) -> String {
    let m = secs / 60;
    let s = if m >= 60 { hm } else { only_m };
    s.replace("{h}", &(m / 60).to_string()).replace("{m}", &(m % 60).to_string())
}

fn read() -> Option<Batt> {
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128 = no system battery, 255 = unknown.
    if s.BatteryFlag & 128 != 0 || s.BatteryFlag == 255 || s.BatteryLifePercent > 100 {
        return None;
    }
    Some(Batt { ac: s.ACLineStatus == 1, pct: s.BatteryLifePercent, secs: (s.BatteryLifeTime != u32::MAX).then_some(s.BatteryLifeTime) })
}

/// Battery glyph for a level (Segoe Fluent Icons Battery0..10 / BatteryCharging0..10).
fn glyph(b: Batt) -> char {
    let step = (b.pct as u32 + 5) / 10;
    char::from_u32(if b.ac { 0xEBAB } else { 0xEBA0 } + step.min(10)).unwrap_or('\u{EBA0}')
}

#[derive(Default)]
pub struct BatteryHud {
    reg: Power,
    last: Option<Batt>,
}

impl BatteryHud {
    fn sync(&mut self, ctx: &mut Ctx) {
        let on = ctx.settings().huds.battery;
        if on != self.reg.active() {
            self.reg.set(ctx.hwnd, if on { &[GUID_BATTERY_PERCENTAGE_REMAINING, GUID_ACDC_POWER_SOURCE] } else { &[] });
            self.last = if on { read() } else { None };
        }
    }
}

impl Feature for BatteryHud {
    fn id(&self) -> &'static str {
        "hud.battery"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "huds.battery") => self.sync(ctx),
            Event::WinMsg { msg: WM_POWERBROADCAST, .. } if self.reg.active() => {
                let Some(now) = read() else { return };
                let show = decide(self.last, now);
                self.last = Some(now);
                let Some(show) = show else { return };
                let pct = format!("{}%", now.pct);
                let (title, detail, tint, ms) = match show {
                    Show::Plugged => (t("battery.charging"), pct, Some(GREEN), 2000),
                    Show::Unplugged => {
                        let left = now.secs.filter(|_| ctx.settings().island.battery_time_left).map(time_left);
                        (t("battery.on_battery"), left.map(|l| format!("{pct} · {l}")).unwrap_or(pct), None, 2500)
                    }
                    Show::Low(_) => (t("battery.low"), pct, Some(RED), 4000),
                };
                ctx.island.show_hud("battery", Box::new(Info { icon: glyph(now), tint, title: title.into(), detail }), ms);
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        self.reg.set(ctx.hwnd, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(ac: bool, pct: u8) -> Batt {
        Batt { ac, pct, secs: None }
    }

    #[test]
    fn decisions() {
        assert_eq!(decide(None, b(true, 50)), None);
        assert_eq!(decide(Some(b(false, 50)), b(true, 50)), Some(Show::Plugged));
        assert_eq!(decide(Some(b(true, 50)), b(false, 50)), Some(Show::Unplugged));
        assert_eq!(decide(Some(b(false, 21)), b(false, 20)), Some(Show::Low(20)));
        assert_eq!(decide(Some(b(false, 20)), b(false, 19)), None);
        assert_eq!(decide(Some(b(false, 11)), b(false, 9)), Some(Show::Low(10)));
        assert_eq!(decide(Some(b(true, 21)), b(true, 20)), None);
    }

    #[test]
    fn glyphs_and_time() {
        assert_eq!(glyph(b(false, 0)), '\u{EBA0}');
        assert_eq!(glyph(b(false, 100)), '\u{EBAA}');
        assert_eq!(glyph(b(true, 54)), '\u{EBB0}');
        let f = |s| fill(s, "{h} h {m} min left", "{m} min left");
        assert_eq!(f(3 * 3600 + 12 * 60), "3 h 12 min left");
        assert_eq!(f(45 * 60 + 30), "45 min left");
    }
}
