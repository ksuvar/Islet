//! Progress: how much of today, this week (Monday first), this month and this year has gone.

use super::Widget;
use super::time::{self, Dt};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;

/// [day, week, month, year] fractions at local time `now`.
pub fn fractions(now: Dt) -> [f64; 4] {
    let sod = (now.secs() - now.day_start().secs()) as f64;
    let day = sod / 86400.0;
    let week = (now.weekday() as f64 * 86400.0 + sod) / (7.0 * 86400.0);
    let month = ((now.d - 1) as f64 * 86400.0 + sod) / (time::days_in_month(now.y, now.mo) as f64 * 86400.0);
    let ylen = if time::is_leap(now.y) { 366.0 } else { 365.0 };
    let year = ((now.yday() - 1) as f64 * 86400.0 + sod) / (ylen * 86400.0);
    [day, week, month, year]
}

#[derive(Default)]
pub struct Progress;

impl Widget for Progress {
    fn id(&self) -> &'static str {
        "progress"
    }
    fn name(&self) -> &'static str {
        "w.progress.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn stamp(&self) -> u64 {
        // Whole percents change at most every ~15 minutes for the day bar; a minute stamp is plenty.
        super::minute_stamp() / 5
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let now = time::now_local();
        let year = now.y.to_string();
        let labels = [t("w.progress.day"), t("w.progress.week"), t("w.progress.month"), year.as_str()];
        let fill = if p.accent == crate::gfx::Color::WHITE { p.fg } else { p.accent };
        for (i, (f, label)) in fractions(now).iter().zip(labels).enumerate() {
            let y = r.y + 12.0 + i as f32 * 22.0;
            c.text(label, Rect::new(r.x + 14.0, y, 64.0, 20.0), Font::ui(12.0).semibold(), p.fg.alpha(a));
            let (x0, x1) = (r.x + 80.0, r.r() - 56.0);
            let cy = y + 10.0;
            c.line(x0, cy, x1, cy, 4.0, p.fg3.alpha(a * 0.5));
            let xm = x0 + (x1 - x0) * *f as f32;
            if xm > x0 + 0.5 {
                c.line(x0, cy, xm, cy, 4.0, fill.alpha(a));
            }
            c.text(&format!("{}%", (f * 100.0).floor() as u32), Rect::new(r.r() - 52.0, y, 40.0, 20.0), Font::ui(12.0).semibold().right(), p.fg.alpha(a));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions_of_time() {
        // Wednesday 2026-12-02 12:00.
        let f = fractions(Dt::date(2026, 12, 2).at(12, 0));
        assert!((f[0] - 0.5).abs() < 1e-9);
        assert!((f[1] - 2.5 / 7.0).abs() < 1e-9);
        assert!((f[2] - 1.5 / 31.0).abs() < 1e-9);
        assert!((f[3] - (335.5 / 365.0)).abs() < 1e-9);
        let start = fractions(Dt::date(2026, 1, 1));
        assert_eq!(start[3], 0.0);
    }
}
