//! Countdown: days left until `widgets.countdown_date` (YYYY-MM-DD), titled `widgets.countdown_title`.

use super::Widget;
use super::time::{self, Dt};
use crate::app::Ctx;
use crate::event::{Action, Event};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Pointer, PointerKind};

/// Whole days from `now`'s date to `target` (negative once it has passed).
pub fn days_until(now: Dt, target: Dt) -> i64 {
    target.days() - now.days()
}

#[derive(Default)]
pub struct Countdown {
    title: String,
    date: Option<Dt>,
}

impl Widget for Countdown {
    fn id(&self) -> &'static str {
        "countdown"
    }
    fn name(&self) -> &'static str {
        "w.countdown.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets")
        {
            let w = &ctx.settings().widgets;
            self.title = w.countdown_title.trim().to_string();
            self.date = Dt::parse_date(&w.countdown_date);
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(time::now_local().days(), &self.title, self.date))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let Some(date) = self.date else {
            c.icon('\u{E787}', Rect::new(r.x, r.y + 22.0, r.w, 28.0), 20.0, p.fg2.alpha(a));
            c.text(t("w.countdown.empty"), Rect::new(r.x + 8.0, r.y + 56.0, r.w - 16.0, 24.0), Font::ui(13.0).semibold().center(), p.fg2.alpha(a));
            return;
        };
        let n = days_until(time::now_local(), date);
        let big = match n {
            0 => t("w.countdown.today").to_string(),
            1 => t("w.countdown.one_day").to_string(),
            n if n > 0 => t("w.countdown.days").replace("{n}", &n.to_string()),
            n => t("w.countdown.ago").replace("{n}", &(-n).to_string()),
        };
        let title = if self.title.is_empty() { t("w.countdown.name") } else { self.title.as_str() };
        c.text(title, Rect::new(r.x + 14.0, r.y + 10.0, r.w - 28.0, 20.0), Font::ui(13.0).semibold(), p.fg2.alpha(a));
        c.text(&big, Rect::new(r.x + 14.0, r.y + 32.0, r.w - 28.0, 44.0), Font::display(32.0), p.fg.alpha(a));
        c.text(&time::date_fmt(date, "dddd, d MMMM yyyy"), Rect::new(r.x + 14.0, r.y + 80.0, r.w - 28.0, 18.0), Font::ui(12.0), p.fg2.alpha(a));
    }
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        if self.date.is_none() && p.kind == PointerKind::Up {
            ctx.emit(Event::Action(Action::OpenSettings));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn days() {
        use super::*;
        let now = Dt::date(2026, 12, 2).at(23, 59);
        assert_eq!(days_until(now, Dt::date(2026, 12, 25)), 23);
        assert_eq!(days_until(now, Dt::date(2027, 1, 1)), 30);
        assert_eq!(days_until(now, Dt::date(2026, 12, 2)), 0);
        assert_eq!(days_until(now, Dt::date(2026, 11, 30)), -2);
    }
}
