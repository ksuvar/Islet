//! Volume HUD: icon + level bar + percent, in the widened pill, whenever the default output volume changes
//! and the card is closed (the open card has its own volume line).

use super::HudView;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};

pub struct VolumeHud;

impl Feature for VolumeHud {
    fn id(&self) -> &'static str {
        "hud.volume"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Volume { level, muted, initial: false } = *ev
            && ctx.settings().huds.volume
            && !ctx.island.is_open()
        {
            ctx.island.show_hud("volume", Box::new(VolumeView { level, muted }), 1500);
        }
    }
}

struct VolumeView {
    level: f32,
    muted: bool,
}

pub fn glyph(level: f32, muted: bool) -> char {
    match () {
        _ if muted || level <= 0.0 => '\u{E74F}',
        _ if level < 0.34 => '\u{E993}',
        _ if level < 0.67 => '\u{E994}',
        _ => '\u{E995}',
    }
}

impl HudView for VolumeView {
    fn width(&self) -> f32 {
        320.0
    }

    fn draw(&self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        c.icon(glyph(self.level, self.muted), Rect::new(r.x + pad - 6.0, r.y, 28.0, r.h), 16.0, p.fg.alpha(a));
        let pct = if self.muted { crate::i18n::t("hud.muted").to_string() } else { format!("{}", (self.level * 100.0).round()) };
        let tw = 44.0;
        c.text(&pct, Rect::new(r.r() - pad - tw + 6.0, r.y, tw, r.h), Font::mono(12.0).right(), p.fg2.alpha(a));
        let (x0, x1, y) = (r.x + pad + 30.0, r.r() - pad - tw, r.cy());
        c.fill_rrect(Rect::new(x0, y - 2.5, x1 - x0, 5.0), 2.5, p.fg3.alpha(a * 0.6));
        let lvl = if self.muted { 0.0 } else { self.level.clamp(0.0, 1.0) };
        let col = if p.accent == Color::WHITE { p.fg } else { p.accent };
        if lvl > 0.0 {
            c.fill_rrect(Rect::new(x0, y - 2.5, (x1 - x0) * lvl, 5.0), 2.5, col.alpha(a));
        }
    }
}
