//! OLED black (`Surface::PureBlack`): pure #000, no grey fills (outlines instead), dimmed static text, and a
//! slow 1-2 px orbit of the island and its static content against burn-in (`appearance.oled_pixel_shift`).

use super::{Backdrop, Material, Palette, accent, dark_palette};
use crate::gfx::draw::{Canvas, Color};
use crate::settings::{Settings, Surface};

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
        self.pal
    }
    fn paint(&mut self, c: &mut Canvas, b: &Backdrop) {
        c.fill_geometry(b.shape, Color::BLACK);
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
    pal.fg = Color::WHITE.alpha(0.86);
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
}
