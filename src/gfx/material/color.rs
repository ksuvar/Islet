//! Colour math for the materials: WCAG luminance / contrast, accents that stay readable on a surface, and the
//! Windows accent colour (the default accent: `appearance.accent` = "system").

use crate::gfx::draw::Color;

/// WCAG relative luminance of an sRGB colour (alpha ignored).
pub fn luminance(c: Color) -> f32 {
    let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio, 1..=21.
pub fn contrast(a: Color, b: Color) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `accent` mixed toward white (dark `bg`) or black (light `bg`) just enough to reach `min` contrast on `bg`.
pub fn readable(accent: Color, bg: Color, min: f32) -> Color {
    if contrast(accent, bg) >= min {
        return accent;
    }
    let ink = if luminance(bg) > 0.18 { Color::BLACK } else { Color::WHITE };
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..14 {
        let m = (lo + hi) / 2.0;
        if contrast(accent.lerp(ink, m), bg) >= min { hi = m } else { lo = m }
    }
    Color { a: accent.a, ..accent.lerp(ink, hi) }
}

/// The Windows accent colour in the shade Windows itself uses on dark (light = false) or light surfaces.
pub fn windows_accent(light: bool) -> Option<Color> {
    use windows::UI::ViewManagement::{UIColorType, UISettings};
    let shade = if light { UIColorType::AccentDark1 } else { UIColorType::AccentLight2 };
    let c = UISettings::new().and_then(|u| u.GetColorValue(shade)).ok()?;
    Some(Color::rgba(c.R as f32 / 255.0, c.G as f32 / 255.0, c.B as f32 / 255.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_matches_wcag() {
        assert!((contrast(Color::WHITE, Color::BLACK) - 21.0).abs() < 0.01);
        assert!((contrast(Color::rgb(0x777777), Color::WHITE) - 4.48).abs() < 0.02);
        assert_eq!(contrast(Color::rgb(0x336699), Color::rgb(0x336699)), 1.0);
        assert!((luminance(Color::WHITE) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn readable_only_moves_what_it_must() {
        let blue = Color::rgb(0x0078d4);
        assert_eq!(readable(blue, Color::WHITE, 4.5), blue, "already readable");
        let on_black = readable(blue, Color::BLACK, 7.0);
        assert!(contrast(on_black, Color::BLACK) >= 7.0);
        assert!(on_black.b > on_black.r, "still blue");
        let pale = readable(Color::rgb(0xffe08a), Color::WHITE, 3.0);
        assert!(contrast(pale, Color::WHITE) >= 3.0 && pale.r < 1.0);
    }
}
