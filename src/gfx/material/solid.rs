//! Flat and gradient fills: Black, Graphite, Pure white, the Acrylic look and the tinted themes.

use super::{Backdrop, Material, Palette, accent, color, dark_palette, high_contrast, readable, user_accent};
use crate::gfx::draw::{Canvas, Color};
use crate::settings::{Settings, Surface};

struct Solid {
    kind: Surface,
    fill: Color,
    /// Optional second colour: vertical gradient fill (themes).
    fill2: Option<Color>,
    rim: Option<Color>,
    pal: Palette,
}

impl Material for Solid {
    fn kind(&self) -> Surface {
        self.kind
    }
    fn palette(&self) -> Palette {
        self.pal
    }
    fn fill(&self) -> Color {
        // Gradient themes: the middle of the gradient. Translucent (Acrylic look): as if over black.
        Color { a: 1.0, ..self.fill2.map_or(self.fill, |f2| self.fill.lerp(f2, 0.5)) }
    }
    fn paint(&mut self, c: &mut Canvas, b: &Backdrop) {
        let body = b.body;
        match self.fill2.and_then(|f2| c.linear((body.x, body.y), (body.r(), body.b()), &[(0.0, self.fill), (1.0, f2)])) {
            Some(br) => c.fill_geometry_with(b.shape, &br),
            None => c.fill_geometry(b.shape, self.fill),
        }
        if let Some(rim) = self.rim {
            c.stroke_geometry(b.shape, rim, 1.0);
        }
    }
}

/// A flat/gradient material with a dark palette; also the look of Glass / Acrylic without a live backdrop.
pub(super) fn dark(s: &Settings, kind: Surface, fill: Color, fill2: Option<Color>, rim: Option<Color>, acc: Color) -> Box<dyn Material> {
    Box::new(Solid { kind, fill, fill2, rim, pal: dark_palette(s, acc) })
}

/// The Acrylic look: translucent tint + hairline rim.
pub(super) fn acrylic(s: &Settings, kind: Surface) -> Box<dyn Material> {
    dark(s, kind, Color::rgba(0.11, 0.11, 0.13, 0.86), None, Some(Color::WHITE.alpha(0.16)), accent(s))
}

pub(super) fn make(s: &Settings, kind: Surface) -> Box<dyn Material> {
    let acc = accent(s);
    // Tinted themes bring their own accent and edge colour; an accent the user picked still wins.
    let theme = |a: u32, b: u32, rim: u32, ac: u32| {
        let ac = user_accent(s).map_or(Color::rgb(ac), |u| readable(u, Color::rgb(b), 4.5));
        dark(s, kind, Color::rgb(a), Some(Color::rgb(b)), Some(Color::rgb(rim).alpha(0.5)), ac)
    };
    match kind {
        Surface::Graphite => dark(s, kind, Color::rgb(0x1c1c1f), None, Some(Color::WHITE.alpha(0.08)), acc),
        Surface::PureWhite => {
            let hc = high_contrast(s);
            let ink = Color::rgb(0x111111);
            let acc = user_accent(s).or_else(|| color::windows_accent(true)).map_or(ink, |a| readable(a, Color::WHITE, 4.5));
            Box::new(Solid {
                kind,
                fill: Color::rgb(0xffffff),
                fill2: None,
                rim: Some(Color::BLACK.alpha(0.08)),
                pal: Palette {
                    fg: ink,
                    fg2: ink.alpha(if hc { 0.85 } else { 0.6 }),
                    fg3: ink.alpha(0.38),
                    control: Color::BLACK.alpha(0.07),
                    hairline: Color::BLACK.alpha(0.1),
                    accent: acc,
                    light: true,
                    ..dark_palette(s, acc)
                },
            })
        }
        Surface::Rose => theme(0x2a1418, 0x3a1c24, 0xf3a6b5, 0xf28da0),
        Surface::Lavender => theme(0x1c1828, 0x2a2340, 0xc9b8ff, 0xb39dff),
        Surface::Peach => theme(0x2a1a12, 0x3a2418, 0xffc4a0, 0xffab7a),
        Surface::Sakura => theme(0x26161d, 0x341f2a, 0xffc8dc, 0xff9ec2),
        Surface::CandyGlass => theme(0x231a2e, 0x1a2430, 0xd6c2ff, 0x9fd8ff),
        _ => dark(s, Surface::Black, Color::BLACK, None, None, acc),
    }
}
