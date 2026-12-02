//! Day clock: the day, date and time in large type. Styles (`widgets.day_clock_style`): Classic (the weekday
//! in big spaced capitals), Big date (the day number huge, the rest beside it), Stacked words (weekday, date
//! and time on three lines), Outline (Classic in outlined letters), Mono time (large even digits, the day
//! under it). On the desktop (`widgets.day_clock_desktop`) it is drawn bare in `day_clock_colour` at
//! `day_clock_size` percent; the same widget fits itself into an island tile.

use super::Widget;
use super::time::{self, Dt};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::settings::{DayClockStyle, TimeFormat};

/// Design size of the desktop day clock at 100 %.
pub const BASE: (f32, f32) = (640.0, 170.0);

#[derive(Clone, Copy)]
struct Look {
    style: DayClockStyle,
    colour: Color,
    size: f32,
    tf: TimeFormat,
}

impl Default for Look {
    fn default() -> Self {
        Self { style: DayClockStyle::Classic, colour: Color::WHITE, size: 100.0, tf: TimeFormat::System }
    }
}

#[derive(Default)]
pub struct DayClock {
    look: Look,
}

/// "W E D N E S D A Y".
pub fn spaced(s: &str) -> String {
    s.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" ")
}

/// Draws the day clock fitted into `r` (design units scaled by `r.h / BASE.1`), centred.
fn render(c: &Canvas, r: Rect, look: Look, ink: Color, a: f32, now: Dt) {
    let k = (r.h / BASE.1).min(r.w / BASE.0);
    let (cx, w) = (r.cx(), BASE.0 * k);
    let x = cx - w / 2.0;
    let top = r.cy() - BASE.1 * k / 2.0;
    let line = |s: &str, y: f32, h: f32, f: Font| c.text(s, Rect::new(x, top + y * k, w, h * k), f.center(), ink.alpha(a));
    let weekday = time::date_fmt(now, "dddd").to_uppercase();
    let date = time::date_fmt(now, "dd MMMM, yyyy").to_uppercase();
    let hm = time::hm(now, look.tf);
    match look.style {
        DayClockStyle::Classic => {
            line(&spaced(&weekday), 0.0, 92.0, Font::display(64.0 * k).weight(300));
            line(&format!("{date}."), 96.0, 34.0, Font::ui(22.0 * k).semibold());
            line(&format!("- {hm} -"), 130.0, 30.0, Font::ui(18.0 * k).semibold());
        }
        DayClockStyle::Outline => {
            let size = 64.0 * k;
            match super::text::outline(c, &spaced(&weekday), "Segoe UI Variable Display", 600, size) {
                Some((g, gw, asc)) => {
                    let y = top + (92.0 * k - asc) / 2.0 + asc * 0.95;
                    super::text::stroke_at(c, &g, cx - gw / 2.0, y, ink.alpha(a), (1.5 * k).max(1.0));
                }
                None => line(&spaced(&weekday), 0.0, 92.0, Font::display(size)),
            }
            line(&format!("{date}."), 96.0, 34.0, Font::ui(22.0 * k).semibold());
            line(&format!("- {hm} -"), 130.0, 30.0, Font::ui(18.0 * k).semibold());
        }
        DayClockStyle::BigDate => {
            let num_w = 210.0 * k;
            c.text(&now.d.to_string(), Rect::new(x, top, num_w, BASE.1 * k), Font::display(140.0 * k).right(), ink.alpha(a));
            let tx = x + num_w + 20.0 * k;
            let tw = w - num_w - 20.0 * k;
            let f = |s: &str, y: f32, h: f32, font: Font| c.text(s, Rect::new(tx, top + y * k, tw, h * k), font, ink.alpha(a));
            f(&time::date_fmt(now, "dddd"), 30.0, 44.0, Font::display(36.0 * k));
            f(&time::date_fmt(now, "MMMM yyyy"), 76.0, 32.0, Font::ui(22.0 * k));
            f(&hm, 110.0, 30.0, Font::ui(20.0 * k).semibold());
        }
        DayClockStyle::StackedWords => {
            line(&time::date_fmt(now, "dddd"), 0.0, 66.0, Font::display(54.0 * k));
            line(&time::date_fmt(now, "MMMM d"), 64.0, 52.0, Font::display(38.0 * k).weight(400));
            line(&hm, 116.0, 50.0, Font::display(38.0 * k).weight(300));
        }
        DayClockStyle::MonoTime => {
            line(&hm, 0.0, 120.0, Font::mono(96.0 * k));
            line(&time::date_fmt(now, "dddd, d MMMM"), 120.0, 40.0, Font::ui(22.0 * k).semibold());
        }
    }
}

impl Widget for DayClock {
    fn id(&self) -> &'static str {
        "day_clock"
    }
    fn name(&self) -> &'static str {
        "w.day_clock.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn desktop_size(&self) -> (f32, f32) {
        let k = self.look.size.clamp(30.0, 300.0) / 100.0;
        (BASE.0 * k, BASE.1 * k)
    }
    fn bare(&self) -> bool {
        true
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets")
        {
            let w = &ctx.settings().widgets;
            self.look = Look { style: w.day_clock_style, colour: Color::parse(&w.day_clock_colour).unwrap_or(Color::WHITE), size: w.day_clock_size, tf: w.time_format };
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(super::minute_stamp(), self.look.style as u8, self.look.size.to_bits(), self.look.colour.r.to_bits(), self.look.colour.g.to_bits(), self.look.colour.b.to_bits()))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let now = time::now_local();
        // The desktop rect has the design's wide aspect (any size); an island tile is much squarer.
        let desktop = r.w / r.h.max(1.0) > 3.0;
        if desktop {
            render(c, r, self.look, self.look.colour, a, now);
        } else {
            render(c, r.inset(10.0, 8.0), self.look, c.pal.fg, a, now);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn spacing() {
        assert_eq!(super::spaced("CUMA"), "C U M A");
        assert_eq!(super::spaced(""), "");
    }
}
