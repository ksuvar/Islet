//! Clock: your time large, plus up to three cities (`widgets.world_clock`, `second_city`, `third_city`) with
//! their time and the difference to yours. City times come from the Windows time zone database (`tz.rs`).

use super::Widget;
use super::time::{self, Dt};
use super::tz;
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::settings::TimeFormat;

#[derive(Default)]
pub struct Clock {
    cities: Vec<String>,
    tf: TimeFormat,
}

impl Widget for Clock {
    fn id(&self) -> &'static str {
        "clock"
    }
    fn name(&self) -> &'static str {
        "w.clock.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets")
        {
            let w = &ctx.settings().widgets;
            self.cities = [&w.world_clock, &w.second_city, &w.third_city].iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            self.tf = w.time_format;
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(super::minute_stamp(), &self.cities))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let now = time::now_local();
        let unix = time::unix_now();
        let big = if self.cities.len() > 2 { 30.0 } else { 38.0 };
        c.text(&time::hm(now, self.tf), Rect::new(r.x + 14.0, r.y + 6.0, r.w - 80.0, big + 8.0), Font::display(big), p.fg.alpha(a));
        let day = time::date_fmt(now, "ddd").to_uppercase();
        c.text(&day, Rect::new(r.r() - 74.0, r.y + 12.0, 60.0, 18.0), Font::ui(12.0).bold().right(), p.fg.alpha(a));
        let n = self.cities.len().min(3);
        let row = 19.0;
        for (i, city) in self.cities.iter().take(3).enumerate() {
            let y = r.b() - 10.0 - (n - i) as f32 * row;
            c.icon('\u{E909}', Rect::new(r.x + 12.0, y, 16.0, row), 12.0, p.fg2.alpha(a));
            let (time_s, off) = match tz::zone_for(city).and_then(|z| tz::wall_clock(z, unix)) {
                Some(ct) => (time::hm(Dt { s: 0, ..ct }, self.tf), tz::offset_label(ct, now)),
                None => ("--:--".into(), String::new()),
            };
            c.text(&tz::pretty(city), Rect::new(r.x + 32.0, y, r.w - 150.0, row), Font::ui(12.0).semibold(), p.fg.alpha(a));
            c.text(&time_s, Rect::new(r.r() - 118.0, y, 70.0, row), Font::ui(12.0).semibold().right(), p.fg.alpha(a));
            c.text(&off, Rect::new(r.r() - 46.0, y, 36.0, row), Font::ui(11.0).right(), p.fg2.alpha(a));
        }
    }
}
