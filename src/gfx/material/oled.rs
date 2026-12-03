//! OLED black (`Surface::PureBlack`): pure #000, no grey fills (outlines instead), dimmed static text, a
//! slow 1-2 px orbit of the island and its static content against burn-in (`appearance.oled_pixel_shift`),
//! and an optional dim after idle (`appearance.oled_auto_dim_min`, driven by `live::Surfaces`).

use super::{Backdrop, Material, Palette, accent, dark_palette};
use crate::gfx::draw::{Canvas, Color};
use crate::settings::{Settings, Surface};
use std::sync::atomic::{AtomicBool, Ordering};

/// Idle dim is on (UI thread state; an atomic only to avoid `static mut`).
static DIMMED: AtomicBool = AtomicBool::new(false);
/// Content brightness while dimmed.
const DIM: f32 = 0.35;

/// Sets the idle dim; true when it changed (redraw).
pub(super) fn set_dimmed(on: bool) -> bool {
    DIMMED.swap(on, Ordering::Relaxed) != on
}

/// The palette with every colour's alpha scaled by `k`.
fn dimmed(p: Palette, k: f32) -> Palette {
    Palette { fg: p.fg.alpha(k), fg2: p.fg2.alpha(k), fg3: p.fg3.alpha(k), hairline: p.hairline.alpha(k), accent: p.accent.alpha(k), ..p }
}

/// Minutes per orbit step: each step moves 1 px, one full orbit takes 8 steps (24 min).
const STEP_SECS: u64 = 180;
/// The orbit: a 2 x 2 px square walked one pixel at a time, never above the start (the top edge).
const ORBIT: [(f32, f32); 8] = [(0.0, 0.0), (1.0, 0.0), (2.0, 0.0), (2.0, 1.0), (2.0, 2.0), (1.0, 2.0), (0.0, 2.0), (0.0, 1.0)];

struct Oled {
    pal: Palette,
    shift: bool,
}

impl Material for Oled {
    fn kind(&self) -> Surface {
        Surface::PureBlack
    }
    fn palette(&self) -> Palette {
        if DIMMED.load(Ordering::Relaxed) { dimmed(self.pal, DIM) } else { self.pal }
    }
    fn paint(&mut self, c: &mut Canvas, b: &Backdrop) {
        c.fill_geometry(b.shape, Color::BLACK);
        // An outline instead of a lighter fill shows the shape against a black desktop; never along the
        // screen edge a notch hangs from.
        b.stroke_rim(c, self.palette().hairline, 1.0);
    }
    fn pixel_shift(&self, unix_secs: u64) -> Option<(f32, f32)> {
        self.shift.then(|| orbit(unix_secs))
    }
}

fn orbit(unix_secs: u64) -> (f32, f32) {
    ORBIT[((unix_secs / STEP_SECS) % ORBIT.len() as u64) as usize]
}

pub(super) fn make(s: &Settings, _kind: Surface) -> Box<dyn Material> {
    let mut pal = dark_palette(s, accent(s));
    pal.oled = true;
    pal.control = Color::CLEAR;
    // Quieter than Black: less light from the panel, static text dimmed most (it is what burns in).
    // "Higher contrast" keeps the regular dark palette's secondary text.
    pal.fg = Color::WHITE.alpha(0.82);
    if !super::high_contrast(s) {
        pal.fg2 = Color::WHITE.alpha(0.5);
        pal.fg3 = Color::WHITE.alpha(0.3);
    }
    // Outlines replace fills, so they must stay visible on #000.
    pal.hairline = Color::WHITE.alpha(0.2);
    Box::new(Oled { pal, shift: s.appearance.oled_pixel_shift })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbit_moves_one_pixel_at_a_time_within_two() {
        for i in 0..ORBIT.len() as u64 * 2 {
            let (a, b) = (orbit(i * STEP_SECS), orbit((i + 1) * STEP_SECS));
            assert!((a.0 - b.0).abs() + (a.1 - b.1).abs() == 1.0, "step {i}: {a:?} -> {b:?}");
            assert!((0.0..=2.0).contains(&a.0) && (0.0..=2.0).contains(&a.1));
        }
        assert_eq!(orbit(0), orbit(STEP_SECS - 1));
    }

    #[test]
    fn orbit_visits_every_offset_within_one_cycle() {
        let cycle = STEP_SECS * ORBIT.len() as u64;
        assert_eq!(orbit(cycle + 5), orbit(5), "repeats every 24 min");
        let mut seen: Vec<(f32, f32)> = (0..ORBIT.len() as u64).map(|i| orbit(i * STEP_SECS)).collect();
        seen.dedup();
        assert_eq!(seen.len(), ORBIT.len(), "never sits still for two steps");
    }

    #[test]
    fn dimming_scales_content_not_the_flags() {
        let p = make(&Settings::default(), Surface::PureBlack).palette();
        let d = dimmed(p, DIM);
        assert!((d.fg.a - p.fg.a * DIM).abs() < 1e-6 && (d.accent.a - p.accent.a * DIM).abs() < 1e-6);
        assert!(d.oled && d.control == Color::CLEAR);
        assert!(set_dimmed(true) && !set_dimmed(true) && set_dimmed(false));
    }

    #[test]
    fn oled_is_quieter_than_black() {
        let mut s = Settings::default();
        s.accessibility.higher_contrast = crate::settings::Tri::Off;
        let o = make(&s, Surface::PureBlack).palette();
        s.appearance.surface = Surface::Black;
        let b = super::super::make(&s).palette();
        assert!(o.fg.a < b.fg.a && o.fg2.a < b.fg2.a && o.fg3.a < b.fg3.a, "dimmer text");
        assert!(o.control.a == 0.0 && b.control.a > 0.0, "no grey fills");
        assert!(o.oled && !b.oled);
    }
}
