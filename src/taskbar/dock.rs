//! Dock motion: icon magnification around the pointer (cosine falloff, each icon on its own spring), the
//! launch bounce, and the row layout along the bar's main axis. Pure maths, unit-tested; the bar draws it.

use crate::gfx::anim::{Spring, SpringCfg};
use std::f32::consts::PI;

/// Magnification reaches this many icon cells either side of the pointer.
pub const RADIUS_CELLS: f32 = 2.5;
/// A launch bounce lasts this long (or until the app shows a window).
pub const BOUNCE_SECS: f32 = 1.4;
const SPRING: SpringCfg = SpringCfg { stiffness: 520.0, damping: 34.0 };

/// Scale of an icon whose (unmagnified) centre is `d` DIPs from the pointer: 1 outside `radius`, `max` under
/// the pointer, a raised cosine in between (smooth at both ends, no kink at the edge of the effect).
pub fn magnify(d: f32, radius: f32, max: f32) -> f32 {
    let d = d.abs();
    if d >= radius || radius <= 0.0 {
        return 1.0;
    }
    1.0 + (max - 1.0) * 0.5 * (1.0 + (PI * d / radius).cos())
}

/// Lift of a bouncing icon as a fraction of its size, `t` seconds after launch: three hops, each lower.
pub fn bounce(t: f32) -> f32 {
    if !(0.0..BOUNCE_SECS).contains(&t) {
        return 0.0;
    }
    let decay = 1.0 - t / BOUNCE_SECS;
    (t * 3.0 * PI / BOUNCE_SECS).sin().abs() * decay * 0.45
}

/// Most extra main-axis length magnification can add to a row of `cell`-sized icons (window headroom).
pub fn max_extra(cell: f32, max: f32) -> f32 {
    (max - 1.0).max(0.0) * cell * (RADIUS_CELLS + 1.0)
}

/// Per-icon scale springs.
#[derive(Default)]
pub struct Dock {
    scales: Vec<Spring>,
}

impl Dock {
    /// Points every icon at its target scale. `centers` are the unmagnified icon centres on the main axis,
    /// `pointer` the pointer on the same axis (None = not over the bar: everything returns to 1).
    pub fn aim(&mut self, centers: &[f32], pointer: Option<f32>, cell: f32, max: f32) {
        self.scales.resize(centers.len(), Spring::new(1.0, 0.002));
        for (s, &c) in self.scales.iter_mut().zip(centers) {
            s.set(pointer.map_or(1.0, |p| magnify(p - c, cell * RADIUS_CELLS, max)));
        }
    }

    /// Advances the springs; true while any still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in &mut self.scales {
            moving |= s.step(dt, SPRING);
        }
        moving
    }

    pub fn scale(&self, i: usize) -> f32 {
        self.scales.get(i).map_or(1.0, |s| s.value)
    }

    /// Settles at once (reduce motion, layout change).
    pub fn snap(&mut self) {
        for s in &mut self.scales {
            let t = s.target;
            s.snap(t);
        }
    }

    /// Lengths of `n` icons of `cell` DIPs after magnification.
    pub fn sizes(&self, n: usize, cell: f32) -> impl Iterator<Item = f32> + '_ {
        (0..n).map(move |i| cell * self.scale(i))
    }
}

/// Unmagnified centres of `n` icons of `cell` DIPs starting at `start`.
#[cfg(test)]
pub fn centers(start: f32, n: usize, cell: f32) -> Vec<f32> {
    (0..n).map(|i| start + cell * (i as f32 + 0.5)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magnify_falls_off_smoothly() {
        assert_eq!(magnify(0.0, 100.0, 2.0), 2.0);
        assert_eq!(magnify(100.0, 100.0, 2.0), 1.0);
        assert_eq!(magnify(-150.0, 100.0, 2.0), 1.0);
        assert!((magnify(50.0, 100.0, 2.0) - 1.5).abs() < 1e-5, "half way = half the effect");
        let mut last = 2.0;
        for d in 1..100 {
            let s = magnify(d as f32, 100.0, 2.0);
            assert!(s <= last && s >= 1.0);
            last = s;
        }
        assert!(magnify(99.0, 100.0, 2.0) - 1.0 < 0.001, "no step at the rim");
        assert_eq!(magnify(10.0, 100.0, 1.0), 1.0, "max 100% = off");
    }

    #[test]
    fn bounce_hops_and_ends() {
        assert_eq!(bounce(0.0), 0.0);
        assert_eq!(bounce(BOUNCE_SECS), 0.0);
        assert_eq!(bounce(-1.0), 0.0);
        let first = bounce(BOUNCE_SECS / 6.0);
        let last = bounce(BOUNCE_SECS * 5.0 / 6.0);
        assert!(first > 0.3 && last > 0.0 && last < first);
        assert!(bounce(BOUNCE_SECS / 3.0) < 0.01, "touches down between hops");
    }

    #[test]
    fn dock_springs_settle_back() {
        let mut d = Dock::default();
        let c = centers(0.0, 5, 40.0);
        d.aim(&c, Some(c[2]), 40.0, 1.6);
        for _ in 0..200 {
            d.step(1.0 / 60.0);
        }
        assert!((d.scale(2) - 1.6).abs() < 0.01);
        assert!(d.scale(1) > 1.0 && d.scale(1) < 1.6);
        assert!((d.scale(1) - d.scale(3)).abs() < 1e-4, "symmetric");
        d.aim(&c, None, 40.0, 1.6);
        let mut frames = 0;
        while d.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 240);
        }
        assert!((0..5).all(|i| d.scale(i) == 1.0));
        let extra: f32 = {
            d.aim(&c, Some(c[2]), 40.0, 1.6);
            d.snap();
            d.sizes(5, 40.0).sum::<f32>() - 200.0
        };
        assert!(extra > 0.0 && extra <= max_extra(40.0, 1.6));
    }
}
