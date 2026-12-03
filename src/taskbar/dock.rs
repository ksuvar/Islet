//! Dock motion: icon magnification around the pointer (cosine falloff, each icon on its own spring), the
//! launch bounce, and the row layout along the bar's main axis. Pure maths, unit-tested; the bar draws it.
//!
//! Targets come from the unmagnified icon centres, never from the magnified ones, so the effect cannot feed
//! back on itself (no jitter). The magnified row is anchored at the pointer: the spot under the pointer stays
//! put and the row grows away from it on both sides.

use crate::gfx::anim::{Spring, SpringCfg};
use std::f32::consts::PI;

/// Magnification reaches this many icon cells either side of the pointer.
pub const RADIUS_CELLS: f32 = 2.5;
/// A launch bounce lasts this long (or until the app shows a window).
pub const BOUNCE_SECS: f32 = 1.4;
/// Highest hop of a launch bounce as a fraction of the icon size.
const PEAK: f32 = 0.45 * 1.2;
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
    (t * 3.0 * PI / BOUNCE_SECS).sin().abs() * decay * PEAK
}

/// Highest lift of an `icon`-sized icon (window headroom).
pub fn max_lift(icon: f32) -> f32 {
    PEAK * icon
}

/// Most extra main-axis length magnification can add to a row of `cell`-sized icons (window headroom).
pub fn max_extra(cell: f32, max: f32) -> f32 {
    (max - 1.0).max(0.0) * cell * (RADIUS_CELLS + 1.0)
}

/// Start of the magnified row: segments of base length `lens` drawn `scales` times as long, placed so that
/// the main-axis point `anchor` (the pointer, clamped to the unmagnified row starting at `u0`) stays where it
/// is. `None` = centred on the unmagnified row.
pub fn anchored_start(u0: f32, lens: &[f32], scales: &[f32], anchor: Option<f32>) -> f32 {
    let total: f32 = lens.iter().sum();
    let Some(a) = anchor else {
        let grown: f32 = lens.iter().zip(scales).map(|(l, s)| l * s).sum();
        return u0 - (grown - total) / 2.0;
    };
    let a = a.clamp(u0, u0 + total);
    let (mut u, mut m) = (u0, 0.0);
    for (&l, &s) in lens.iter().zip(scales) {
        if a <= u + l {
            m += (a - u) * s;
            break;
        }
        m += l * s;
        u += l;
    }
    a - m
}

/// Per-icon scale springs, and one for the bar body.
pub struct Dock {
    scales: Vec<Spring>,
    /// Body magnification: flat while the pointer is anywhere over the row, so the body top never ripples
    /// as the pointer crosses icons.
    grow: Spring,
    /// Pointer the row is anchored at; kept after the pointer leaves so the row springs back in place.
    anchor: Option<f32>,
    max: f32,
}

impl Default for Dock {
    fn default() -> Self {
        Dock { scales: Vec::new(), grow: Spring::new(1.0, 0.002), anchor: None, max: 1.0 }
    }
}

impl Dock {
    /// Points every icon at its target scale. `centers` are the unmagnified icon centres on the main axis,
    /// `pointer` the pointer on the same axis (None = not over the bar: everything returns to 1).
    pub fn aim(&mut self, centers: &[f32], pointer: Option<f32>, cell: f32, max: f32) {
        self.scales.resize(centers.len(), Spring::new(1.0, 0.002));
        self.max = max;
        if pointer.is_some() {
            self.anchor = pointer;
        }
        for (s, &c) in self.scales.iter_mut().zip(centers) {
            s.set(pointer.map_or(1.0, |p| magnify(p - c, cell * RADIUS_CELLS, max)));
        }
        // Distance from the pointer to the row's span: no icon is nearer, so no icon outgrows the body.
        let row = centers.first().zip(centers.last()).map(|(a, b)| (a - cell / 2.0, b + cell / 2.0));
        let d = pointer.zip(row).map(|(p, (a, b))| (a - p).max(p - b).max(0.0));
        self.grow.set(d.map_or(1.0, |d| magnify(d, cell * RADIUS_CELLS, max)));
    }

    /// Advances the springs; true while any still moves.
    pub fn step(&mut self, dt: f32) -> bool {
        let mut moving = false;
        for s in &mut self.scales {
            moving |= s.step(dt, SPRING);
        }
        moving |= self.grow.step(dt, SPRING);
        moving
    }

    /// Layout scale of icon `i`: spring overshoot is clamped to 1..max so the bar never outgrows its window.
    pub fn scale(&self, i: usize) -> f32 {
        self.scales.get(i).map_or(1.0, |s| s.value.clamp(1.0, self.max.max(1.0)))
    }

    /// Body magnification: the body spring, and never less than the largest icon (springs can lag apart).
    pub fn body_scale(&self) -> f32 {
        let icons = (0..self.scales.len()).map(|i| self.scale(i)).fold(1.0, f32::max);
        self.grow.value.clamp(1.0, self.max.max(1.0)).max(icons)
    }

    pub fn anchor(&self) -> Option<f32> {
        self.anchor
    }

    pub fn settled(&self) -> bool {
        self.scales.iter().all(|s| s.settled()) && self.grow.settled()
    }

    /// Settles at once (reduce motion, layout change).
    pub fn snap(&mut self) {
        for s in self.scales.iter_mut().chain([&mut self.grow]) {
            let t = s.target;
            s.snap(t);
        }
    }

    /// Lengths of `n` icons of `cell` DIPs after magnification.
    #[cfg(test)]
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

    /// Start of every segment of the magnified row with the pointer at `p` (springs settled on target).
    fn row(lens: &[f32], apps: std::ops::Range<usize>, p: Option<f32>, max: f32) -> Vec<f32> {
        let cell = 48.0;
        let starts: Vec<f32> = lens.iter().scan(100.0, |u, l| { let s = *u; *u += l; Some(s) }).collect();
        let c: Vec<f32> = apps.clone().map(|i| starts[i] + lens[i] / 2.0).collect();
        let mut d = Dock::default();
        d.aim(&c, p, cell, max);
        d.snap();
        let scales: Vec<f32> = (0..lens.len()).map(|i| if apps.contains(&i) { d.scale(i - apps.start) } else { 1.0 }).collect();
        let mut u = anchored_start(100.0, lens, &scales, d.anchor());
        let mut out: Vec<f32> = lens.iter().zip(&scales).map(|(l, s)| { let r = u; u += l * s; r }).collect();
        out.push(u);
        out
    }

    #[test]
    fn row_grows_around_the_pointer() {
        // Pad, Start, eight apps, divider, clock, pad.
        let mut lens = vec![10.0, 48.0];
        lens.extend([48.0; 8]);
        lens.extend([13.0, 70.0, 10.0]);
        let total: f32 = lens.iter().sum();
        let (apps, max) = (2..10, 1.4);
        let rest = row(&lens, apps.clone(), None, max);
        assert_eq!(rest[0], 100.0, "no pointer, no growth");
        assert!((rest[lens.len()] - (100.0 + total)).abs() < 1e-3);
        let mut prev: Option<Vec<f32>> = None;
        let mut p = 40.0;
        while p < 100.0 + total + 60.0 {
            let r = row(&lens, apps.clone(), Some(p), max);
            let (start, end) = (r[0], r[lens.len()]);
            let extra = end - start - total;
            assert!(extra >= -1e-3 && extra <= max_extra(48.0, max) + 1e-3, "width at {p}: {extra}");
            assert!(start <= 100.0 + 1e-3 && end >= 100.0 + total - 1e-3, "covers the resting row at {p}");
            assert!(r.windows(2).all(|w| w[1] > w[0]), "ordered at {p}");
            // The pointer stays over the segment it is over at rest (what it hovers is what grows).
            if (100.0..100.0 + total).contains(&p) {
                let at = |v: &[f32]| v.windows(2).position(|w| p >= w[0] && p < w[1]);
                assert_eq!(at(&r), at(&rest), "same segment under the pointer at {p}");
            }
            if let Some(q) = &prev {
                let jump = r.iter().zip(q).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                // Measured about 0.2 at 140 %: nothing moves farther than the pointer did.
                assert!(jump < 0.5, "no jump at {p}: {jump}");
            }
            prev = Some(r);
            p += 0.5;
        }
    }

    #[test]
    fn body_stays_flat_over_the_row() {
        let c = centers(100.0, 6, 48.0);
        let mut d = Dock::default();
        let mut p = c[0] - 24.0;
        while p <= c[5] + 24.0 {
            d.aim(&c, Some(p), 48.0, 1.4);
            d.snap();
            assert!((d.body_scale() - 1.4).abs() < 1e-5, "no ripple at {p}: {}", d.body_scale());
            p += 1.0;
        }
        // Lagging springs: the body is never smaller than an icon.
        d.aim(&c, None, 48.0, 1.4);
        d.snap();
        for (i, &q) in [c[0], c[5] + 200.0, c[2], c[4]].iter().enumerate() {
            d.aim(&c, Some(q), 48.0, 1.4);
            for _ in 0..(3 + i * 4) {
                d.step(1.0 / 60.0);
                assert!((0..6).all(|k| d.scale(k) <= d.body_scale()));
            }
        }
    }

    #[test]
    fn anchored_start_keeps_the_anchor() {
        let lens = [10.0, 40.0, 40.0, 10.0];
        let sc = [1.0, 1.5, 1.2, 1.0];
        let s = anchored_start(0.0, &lens, &sc, Some(70.0));
        // 70 is 20 into the third segment: 10 + 60 + 20 * 1.2 before it.
        assert!((s - (70.0 - 10.0 - 60.0 - 24.0)).abs() < 1e-4);
        assert_eq!(anchored_start(0.0, &lens, &[1.0; 4], Some(70.0)), 0.0);
        assert_eq!(anchored_start(0.0, &lens, &sc, None), -14.0, "centred without a pointer");
        assert_eq!(anchored_start(0.0, &lens, &sc, Some(-50.0)), 0.0, "clamped at the start");
    }
}
