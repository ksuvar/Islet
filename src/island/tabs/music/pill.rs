//! The resting pill while music is on: artwork on the left, the live visualizer on the right (pixel
//! columns or bars, `appearance.visualizer`), optionally the song title between them.

use super::ArtCache;
use crate::event::Art;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::island::activity::Activity;
use crate::services::visualizer::{BANDS, Vis};
use crate::settings::Visualizer;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

const TITLE_PILL_W: f32 = 300.0;

pub struct MusicPill {
    pub art: Option<Arc<Art>>,
    pub playing: bool,
    /// Song title shown in the pill (`island.title_in_pill`).
    pub title: Option<String>,
    pub style: Visualizer,
    /// Album colour for the bars; `None` = accent.
    pub col: Option<Color>,
    pub vis: Rc<Vis>,
    pub cache: RefCell<ArtCache>,
}

impl Activity for MusicPill {
    fn priority(&self) -> u8 {
        20
    }

    fn pill_width(&self) -> f32 {
        if self.title.is_some() { TITLE_PILL_W } else { crate::island::shape::PILL_W }
    }

    fn animating(&self) -> bool {
        self.vis.animating(self.playing)
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let s = (r.w.min(r.h) - 12.0).clamp(12.0, 26.0);
        let upright = r.w < r.h;
        let ar = if upright {
            Rect::new(r.cx() - s / 2.0, r.y + (r.w - s) / 2.0, s, s)
        } else {
            Rect::new(r.x + (r.h - s) / 2.0 + 2.0, r.cy() - s / 2.0, s, s)
        };
        match self.art.as_ref().and_then(|a| self.cache.borrow_mut().get(c, a)) {
            Some(b) => c.image(&b, ar, 7.0, 1.0),
            None => c.icon('\u{E8D6}', ar, 14.0, c.pal.fg),
        }
        if upright || r.w < r.h * 2.0 {
            self.vis.stop();
            return; // upright side pill: cover only
        }
        let levels = self.vis.step(c.time, self.playing);
        let col = self.col.filter(|_| !c.pal.light).unwrap_or(if c.pal.accent == Color::WHITE { c.pal.fg } else { c.pal.accent });
        let (colw, gap) = (3.0, 2.0);
        let vw = BANDS as f32 * (colw + gap) - gap;
        let vx = r.r() - r.h / 2.0 - vw + 2.0;
        let maxh = r.h - 16.0;
        for (i, lv) in levels.iter().enumerate() {
            let x = vx + i as f32 * (colw + gap);
            match self.style {
                Visualizer::Bars => {
                    let bh = (lv * maxh).max(colw);
                    c.fill_rrect(Rect::new(x, r.cy() - bh / 2.0, colw, bh), colw / 2.0, col);
                }
                Visualizer::Pixels => {
                    // Square cells stacked from the bottom; the top lit cell fades in for smoothness.
                    let cells = 5;
                    let cell = (maxh + 1.0) / cells as f32 - 1.0;
                    let lit = lv * cells as f32;
                    for k in 0..cells {
                        let on = (lit - k as f32).clamp(0.0, 1.0);
                        let y = r.cy() + maxh / 2.0 - (k + 1) as f32 * (cell + 1.0) + 1.0;
                        let a = if k == 0 { 1.0 } else { on };
                        if a > 0.02 {
                            c.fill_rect(Rect::new(x, y, colw, cell.min(colw)), col.alpha(a));
                        }
                    }
                }
            }
        }
        if let Some(title) = &self.title {
            let tx = ar.r() + 10.0;
            c.text(title, Rect::new(tx, r.y, vx - 10.0 - tx, r.h), Font::ui(12.5).semibold(), c.pal.fg);
        }
    }
}
