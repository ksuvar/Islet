//! The two HUD layouts every HUD uses: [`Level`] (icon + level bar + value, volume / brightness / mic) and
//! [`Info`] (icon + title + detail, battery / bluetooth / lock keys).

use super::HudView;
use crate::gfx::{Canvas, Color, Font, Rect};

/// Icon, a level bar and its value on the right. `off` greys the bar out (muted).
pub struct Level {
    pub icon: char,
    pub level: f32,
    pub text: String,
    pub off: bool,
}

impl HudView for Level {
    fn width(&self) -> f32 {
        320.0
    }

    fn draw(&self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        c.icon(self.icon, Rect::new(r.x + pad - 6.0, r.y, 28.0, r.h), 16.0, p.fg.alpha(a));
        let tw = 52.0;
        c.text(&self.text, Rect::new(r.r() - pad - tw + 6.0, r.y, tw, r.h), Font::mono(12.0).right(), p.fg2.alpha(a));
        let (x0, x1, y) = (r.x + pad + 30.0, r.r() - pad - tw + 2.0, r.cy());
        let track = Rect::new(x0, y - 2.5, x1 - x0, 5.0);
        if p.oled {
            c.stroke_rrect(track, 2.5, p.fg3.alpha(a), 1.0);
        } else {
            c.fill_rrect(track, 2.5, p.fg3.alpha(a * 0.6));
        }
        let lvl = if self.off { 0.0 } else { self.level.clamp(0.0, 1.0) };
        let col = if p.accent == Color::WHITE { p.fg } else { p.accent };
        if lvl > 0.0 {
            c.fill_rrect(Rect::new(x0, y - 2.5, (track.w * lvl).max(5.0), 5.0), 2.5, col.alpha(a));
        }
    }
}

/// Icon (optionally tinted), a title and a secondary detail on the right.
pub struct Info {
    pub icon: char,
    pub tint: Option<Color>,
    pub title: String,
    pub detail: String,
}

impl HudView for Info {
    fn width(&self) -> f32 {
        320.0
    }

    fn draw(&self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        c.icon(self.icon, Rect::new(r.x + pad - 6.0, r.y, 28.0, r.h), 16.0, self.tint.unwrap_or(p.fg).alpha(a));
        let x = r.x + pad + 30.0;
        let f = Font::ui(12.0).right();
        let dw = if self.detail.is_empty() { 0.0 } else { c.measure(&self.detail, f).0.min(r.w * 0.45) + 8.0 };
        c.text(&self.title, Rect::new(x, r.y, r.r() - pad - x - dw, r.h), Font::ui(13.0).semibold(), p.fg.alpha(a));
        if dw > 0.0 {
            c.text(&self.detail, Rect::new(r.r() - pad - dw + 6.0, r.y, dw, r.h), f, p.fg2.alpha(a));
        }
    }
}
