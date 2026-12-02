//! System stats: CPU, memory and network speed, sampled once a second only while visible (cheap calls on
//! the UI thread: GetSystemTimes, GlobalMemoryStatusEx, GetIfTable2 over physical interfaces).
//! shortcut: own sampler; switch to the gaming strip's shared sampler once both land on master.

use super::Widget;
use super::kit::{self, PAD, Refresh};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::{NetUnit, touched};
use std::time::{Duration, Instant};

/// One raw reading.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Raw {
    /// GetSystemTimes in 100 ns: idle, kernel (includes idle), user.
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
    pub rx: u64,
    pub tx: u64,
}

/// CPU busy percent between two readings.
pub fn cpu_percent(a: &Raw, b: &Raw) -> f64 {
    let total = (b.kernel.wrapping_sub(a.kernel)).wrapping_add(b.user.wrapping_sub(a.user));
    let idle = b.idle.wrapping_sub(a.idle);
    if total == 0 { 0.0 } else { (total.saturating_sub(idle)) as f64 / total as f64 * 100.0 }
}

fn read() -> Raw {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::NetworkManagement::IpHelper::*;
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    let mut r = Raw::default();
    unsafe {
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if windows::Win32::System::Threading::GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)).is_ok() {
            (r.idle, r.kernel, r.user) = (ft(i), ft(k), ft(u));
        }
        let mut t: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut t).is_ok() && !t.is_null() {
            let rows = std::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
            // Physical adapters only: filter / virtual layers repeat the same bytes.
            for row in rows.iter().filter(|row| row.InterfaceAndOperStatusFlags._bitfield & 1 != 0) {
                r.rx += row.InOctets;
                r.tx += row.OutOctets;
            }
            FreeMibTable(t as _);
        }
    }
    r
}

fn memory() -> Option<(f64, f64)> {
    use windows::Win32::System::SystemInformation::*;
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
    Some((gb(m.ullTotalPhys - m.ullAvailPhys), gb(m.ullTotalPhys)))
}

pub struct System {
    prev: Option<(Instant, Raw)>,
    cpu: f64,
    mem: Option<(f64, f64)>,
    down: f64,
    up: f64,
    bits: bool,
    refresh: Refresh,
}

impl Default for System {
    fn default() -> Self {
        Self { prev: None, cpu: 0.0, mem: None, down: 0.0, up: 0.0, bits: false, refresh: Refresh::new("wb.system", Duration::from_secs(1)) }
    }
}

impl System {
    fn sample(&mut self) {
        let now = (Instant::now(), read());
        if let Some((t0, a)) = &self.prev {
            let dt = now.0.duration_since(*t0).as_secs_f64().max(0.001);
            self.cpu = cpu_percent(a, &now.1);
            self.down = now.1.rx.saturating_sub(a.rx) as f64 / dt;
            self.up = now.1.tx.saturating_sub(a.tx) as f64 / dt;
        }
        self.prev = Some(now);
        self.mem = memory();
    }
}

impl Widget for System {
    fn id(&self) -> &'static str {
        "system"
    }
    fn name(&self) -> &'static str {
        "wb.system"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.bits = ctx.settings().widgets.net_unit == NetUnit::Bits;
        self.refresh.shown(ctx, visible);
        if visible {
            // A stale baseline would average over the hidden time.
            self.prev = None;
            self.sample();
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if self.refresh.fired(ev) {
            self.sample();
            ctx.request_frame();
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.net_unit")
        {
            self.bits = ctx.settings().widgets.net_unit == NetUnit::Bits;
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, t("wb.system"), alpha);
        let w = r.w - 2.0 * PAD;
        let x = r.x + PAD;
        let row = |c: &Canvas, y: f32, label: &str, value: &str, level: f32| {
            c.text(label, Rect::new(x, y, w / 2.0, 18.0), Font::ui(12.0), c.pal.fg2.alpha(alpha));
            c.text(value, Rect::new(x + w / 2.0, y, w / 2.0, 18.0), Font::ui(12.0).weight(500).right(), c.pal.fg.alpha(alpha));
            kit::bar(c, Rect::new(x, y + 19.0, w, 4.0), level, if level > 0.85 { kit::level_color(1.0) } else { c.pal.accent }, alpha);
        };
        row(c, r.y + 28.0, t("wb.system.cpu"), &format!("{:.0}%", self.cpu), (self.cpu / 100.0) as f32);
        if let Some((used, total)) = self.mem {
            row(c, r.y + 56.0, t("wb.system.ram"), &format!("{used:.1} / {total:.0} GB"), (used / total.max(0.1)) as f32);
        }
        let net = format!("↓ {}   ↑ {}", kit::rate(self.down, self.bits), kit::rate(self.up, self.bits));
        c.text(&net, Rect::new(x, r.y + 88.0, w, 18.0), Font::ui(12.0), c.pal.fg2.alpha(alpha));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_from_times() {
        let a = Raw { idle: 1000, kernel: 1500, user: 500, ..Default::default() };
        // 1000 ticks passed (kernel 600 incl. idle, user 400), 250 of them idle -> 75 % busy.
        let b = Raw { idle: 1250, kernel: 2100, user: 900, ..Default::default() };
        assert_eq!(cpu_percent(&a, &b), 75.0);
        assert_eq!(cpu_percent(&a, &a), 0.0);
    }
}
