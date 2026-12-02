//! The music progress bar: six looks (`ProgressStyle`) over the shared `Slider` behaviour (>= 28 DIP hit
//! area past both ends, click jumps, drag scrubs with capture, wheel steps, tooltip with the time).
//!
//! Wave (default): the played part is a sine that travels along the bar like a snake (one wavelength per
//! second, ~3 DIP amplitude), an anti-aliased path with round caps; pausing springs the amplitude down to a
//! flat line, playing springs it back. The unplayed part is a thin flat line, the thumb a short vertical bar.

use super::look::fmt_time;
use crate::gfx::anim::{Spring, SpringCfg};
use crate::gfx::controls::{Slider, Tooltip};
use crate::gfx::{Canvas, Color, Rect};
use crate::settings::ProgressStyle;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

const WAVELENGTH: f32 = 18.0;
const AMPLITUDE: f32 = 3.0;
const HEART: char = '\u{E00B}';
const HEART_OUTLINE: char = '\u{E006}';

pub struct Progress {
    pub slider: Slider,
    /// Wave amplitude 0..1 (springs with play / pause).
    amp: Spring,
    /// Thumb growth 0..1 (hover / drag).
    grow: Spring,
    last: f64,
    round: Option<(u32, ID2D1StrokeStyle)>,
    pts: Vec<Vector2>,
    /// Song-shape heights for the current song.
    shape: (u64, Vec<f32>),
}

impl Progress {
    pub fn new(name: &str) -> Self {
        Self {
            slider: Slider::new(name, 0.0),
            amp: Spring::new(0.0, 0.002),
            grow: Spring::new(0.0, 0.002),
            last: 0.0,
            round: None,
            pts: Vec::new(),
            shape: (0, Vec::new()),
        }
    }

    pub fn animating(&self) -> bool {
        !self.amp.settled() || !self.grow.settled()
    }

    /// `r`: the bar area (track along its vertical centre). `frac`: playback position (ignored while
    /// dragging). `seed`: changes per song (song shape). `duration` formats the tooltip.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, c: &mut Canvas, r: Rect, style: ProgressStyle, frac: f32, playing: bool, seed: u64, duration: f64, col: Color, a: f32) {
        self.slider.place(Rect::new(r.x, r.cy() - 2.0, r.w, 4.0));
        if !self.slider.dragging() {
            self.slider.value = frac.clamp(0.0, 1.0);
        }
        let dt = if self.last <= 0.0 { 0.0 } else { (c.time - self.last).clamp(0.0, 0.05) as f32 };
        self.last = c.time;
        self.amp.set(if playing { 1.0 } else { 0.0 });
        self.amp.step(dt, SpringCfg::ISLAND);
        let active = self.slider.hovered() || self.slider.dragging();
        self.grow.set(if active { 1.0 } else { 0.0 });
        self.grow.step(dt, SpringCfg::SMOOTH);

        let p = c.pal;
        let (x0, x1, cy) = (r.x, r.r(), r.cy());
        let xm = x0 + (x1 - x0) * self.slider.value;
        let rest = if p.oled { p.fg3 } else { p.fg3.alpha(0.7) };
        match style {
            ProgressStyle::Wave => {
                c.line(xm, cy, x1, cy, 2.0, rest.alpha(a));
                // Phase in [0, 1): keeps f32 precision however long the app has run.
                self.wave(c, x0, xm, cy, c.time.rem_euclid(1.0) as f32, col.alpha(a));
            }
            ProgressStyle::Simple => {
                let track = Rect::new(x0, cy - 2.0, x1 - x0, 4.0);
                c.fill_rrect(track, 2.0, if p.oled { rest } else { p.control }.alpha(a));
                c.fill_rrect(Rect::new(x0, cy - 2.0, xm - x0, 4.0), 2.0, col.alpha(a));
            }
            ProgressStyle::Pixels => {
                let (cell, gap) = (4.0, 2.0);
                let mut x = x0;
                while x + cell <= x1 + 0.01 {
                    let lit = x + cell / 2.0 <= xm;
                    c.fill_rect(Rect::new(x, cy - cell / 2.0, cell, cell), if lit { col } else { rest.alpha(0.6) }.alpha(a));
                    x += cell + gap;
                }
            }
            ProgressStyle::Comet => {
                c.line(xm, cy, x1, cy, 2.0, rest.alpha(a));
                if xm - x0 > 1.0
                    && let Some(tail) = c.linear((x0, cy), (xm, cy), &[(0.0, col.alpha(0.0)), (0.7, col.alpha(0.6 * a)), (1.0, col.alpha(a))])
                {
                    c.fill_rrect_with(Rect::new(x0, cy - 2.0, xm - x0, 4.0), 2.0, &tail);
                }
                if let Some(glow) = c.radial((xm, cy), 12.0, 12.0, &[(0.0, col.alpha(0.55 * a)), (1.0, col.alpha(0.0))]) {
                    c.fill_rrect_with(Rect::new(xm - 12.0, cy - 12.0, 24.0, 24.0), 12.0, &glow);
                }
            }
            ProgressStyle::SongShape => {
                if self.shape.0 != seed || self.shape.1.is_empty() {
                    self.shape = (seed, song_shape(seed, 96));
                }
                let n = self.shape.1.len();
                let step = (x1 - x0) / n as f32;
                for (i, h) in self.shape.1.iter().enumerate() {
                    let x = x0 + i as f32 * step;
                    let bh = 2.0 + h * 12.0;
                    let lit = x + step / 2.0 <= xm;
                    c.fill_rrect(Rect::new(x + 0.5, cy - bh / 2.0, (step - 1.5).max(1.0), bh), 1.0, if lit { col } else { rest.alpha(0.6) }.alpha(a));
                }
            }
            ProgressStyle::Hearts => {
                let cell = 13.0;
                let n = ((x1 - x0) / cell).floor().max(1.0) as usize;
                let step = (x1 - x0) / n as f32;
                for i in 0..n {
                    let hr = Rect::new(x0 + i as f32 * step, cy - 7.0, step, 14.0);
                    let lit = hr.cx() <= xm;
                    c.icon(if lit { HEART } else { HEART_OUTLINE }, hr, 10.0, if lit { col } else { rest }.alpha(a));
                }
            }
        }
        // Vertical thumb, a little bigger while hovered / dragged.
        let g = self.grow.value;
        let (tw, th) = (3.0 + g, 14.0 + 4.0 * g);
        let thumb = Rect::new(xm - tw / 2.0, cy - th / 2.0, tw, th);
        c.fill_rrect(thumb, tw / 2.0, p.fg.alpha(a));
        if active && duration > 0.0 {
            Tooltip::draw(c, thumb, &fmt_time(self.slider.value as f64 * duration), a);
        }
    }

    fn wave(&mut self, c: &mut Canvas, x0: f32, xm: f32, cy: f32, t: f32, col: Color) {
        if xm - x0 < 1.0 {
            return;
        }
        let amp = AMPLITUDE * self.amp.value;
        if amp < 0.05 {
            c.line(x0, cy, xm, cy, 3.0, col);
            return;
        }
        self.pts.clear();
        let mut x = x0;
        loop {
            // Meet the thumb at the centre line: taper over the last few DIPs.
            let taper = ((xm - x) / 5.0).clamp(0.0, 1.0);
            let y = cy + amp * taper * (std::f32::consts::TAU * ((x - x0) / WAVELENGTH - t)).sin();
            self.pts.push(Vector2 { x, y });
            if x >= xm {
                break;
            }
            x = (x + 1.5).min(xm);
        }
        let Some(stroke) = self.round_caps(c) else { return };
        unsafe {
            let Ok(path) = c.gpu.d2f.CreatePathGeometry() else { return };
            let Ok(sink) = path.Open() else { return };
            sink.BeginFigure(self.pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&self.pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_ok() {
                c.dc.DrawGeometry(&path, c.brush(col), 3.0, &stroke);
            }
        }
    }

    fn round_caps(&mut self, c: &Canvas) -> Option<ID2D1StrokeStyle> {
        let generation = c.gpu.generation;
        if self.round.as_ref().is_none_or(|(g, _)| *g != generation) {
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 1.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            self.round = unsafe { (*c.gpu.d2f).CreateStrokeStyle(&props, None) }.ok().map(|s| (generation, s));
        }
        self.round.as_ref().map(|(_, s)| s.clone())
    }
}

/// A plausible loudness silhouette for a song (deterministic per `seed`): an intro swell, verses and
/// choruses, an outro fade, plus per-bar jitter. Values 0..1.
pub fn song_shape(seed: u64, n: usize) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 40) as f32 / (1u64 << 24) as f32
    };
    let (p1, p2) = (rnd() * std::f32::consts::TAU, rnd() * std::f32::consts::TAU);
    (0..n)
        .map(|i| {
            let u = i as f32 / (n - 1).max(1) as f32;
            let env = (u / 0.08).min(1.0) * ((1.0 - u) / 0.1).min(1.0);
            let sections = 0.6 + 0.25 * (u * 9.0 + p1).sin() + 0.15 * (u * 23.0 + p2).sin();
            (env * sections * (0.75 + 0.25 * rnd())).clamp(0.05, 1.0)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_shape_is_stable_per_song() {
        let a = song_shape(42, 96);
        assert_eq!(a, song_shape(42, 96));
        assert_ne!(a, song_shape(43, 96));
        assert_eq!(a.len(), 96);
        assert!(a.iter().all(|v| (0.05..=1.0).contains(v)));
        // Quiet start and end, louder middle.
        assert!(a[0] < a[48] && a[95] < a[48]);
    }
}
