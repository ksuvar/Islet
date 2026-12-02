//! Analog clock: a plain face with hour and minute hands (minute precision: one redraw a minute), the day
//! and date beside it. On the desktop, just the face.

use super::Widget;
use super::time;
use crate::gfx::{Canvas, Color, Font, Rect};
use std::f32::consts::TAU;

#[derive(Default)]
pub struct Analog;

/// Hand angles (radians clockwise from 12) for hour and minute.
pub fn hands(h: u32, m: u32) -> (f32, f32) {
    let mins = (h % 12) as f32 * 60.0 + m as f32;
    (mins / 720.0 * TAU, m as f32 / 60.0 * TAU)
}

pub fn face(c: &Canvas, cx: f32, cy: f32, rad: f32, ink: Color, a: f32) {
    let now = time::now_local();
    for i in 0..12 {
        let ang = i as f32 / 12.0 * TAU;
        let (s, co) = ang.sin_cos();
        let (r0, w) = if i % 3 == 0 { (rad * 0.78, 2.0) } else { (rad * 0.86, 1.2) };
        c.line(cx + s * r0, cy - co * r0, cx + s * rad, cy - co * rad, w * rad / 44.0, ink.alpha(a * if i % 3 == 0 { 0.9 } else { 0.5 }));
    }
    let (ha, ma) = hands(now.h, now.mi);
    let hand = |ang: f32, len: f32, w: f32| c.line(cx, cy, cx + ang.sin() * len, cy - ang.cos() * len, w, ink.alpha(a));
    hand(ha, rad * 0.5, 3.0 * rad / 44.0);
    hand(ma, rad * 0.74, 2.0 * rad / 44.0);
    c.fill_circle(cx, cy, 2.5 * rad / 44.0, ink.alpha(a));
}

impl Widget for Analog {
    fn id(&self) -> &'static str {
        "analog"
    }
    fn name(&self) -> &'static str {
        "w.analog.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn desktop_size(&self) -> (f32, f32) {
        (140.0, 140.0)
    }
    fn bare(&self) -> bool {
        true
    }
    fn stamp(&self) -> u64 {
        super::minute_stamp()
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        if r.w <= r.h + 1.0 {
            // Desktop: the face alone, with a soft shadow ring so it reads on any wallpaper.
            let rad = r.w / 2.0 - 4.0;
            c.fill_circle(r.cx(), r.cy(), rad, Color::BLACK.alpha(0.18 * a));
            face(c, r.cx(), r.cy(), rad - 6.0, Color::WHITE, a);
            return;
        }
        face(c, r.x + 58.0, r.cy(), 42.0, p.fg, a);
        let now = time::now_local();
        c.text(&time::date_fmt(now, "dddd"), Rect::new(r.x + 116.0, r.y + 30.0, r.w - 126.0, 24.0), Font::ui(16.0).semibold(), p.fg.alpha(a));
        c.text(&time::date_fmt(now, "MMMM d"), Rect::new(r.x + 116.0, r.y + 54.0, r.w - 126.0, 20.0), Font::ui(13.0), p.fg2.alpha(a));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hand_angles() {
        let (h, m) = super::hands(3, 0);
        assert!((h - std::f32::consts::FRAC_PI_2).abs() < 1e-5 && m.abs() < 1e-5);
        let (h, m) = super::hands(18, 30);
        assert!((h - std::f32::consts::PI * 13.0 / 12.0).abs() < 1e-5, "6:30 is just past 6");
        assert!((m - std::f32::consts::PI).abs() < 1e-5);
    }
}
