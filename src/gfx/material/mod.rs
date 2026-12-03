//! Surface materials: how the island body (and the Bar) is filled, and which colours content uses on top.
//!
//! Extension point: a material is any `impl Material` in its own file in this folder, added with ONE line in
//! `REGISTRY` (the `appearance.surface` values it serves + its constructor). The island never matches on
//! materials: it hands each one a [`Backdrop`] (shape geometry, monitor, screen mapping, time, pointer) and the
//! material paints everything under the content, including any live backdrop (capture, blur, refraction).
//! - `solid.rs`: Black, Graphite, Pure white, the flat Acrylic look and the tinted themes.
//! - `oled.rs`: Pure black / OLED black (no grey fills, dimmed text, pixel shift, optional auto-dim).
//! - `glass.rs`: Glass (code name LiquidGlass) and Acrylic over a live, blurred backdrop (`capture.rs`); capture
//!   pauses on `set_paused(true)` (island hidden, a game in front: anti-cheat rules).
//! - `color.rs`: contrast math and the Windows accent; `live.rs`: the `surfaces` feature (frame wake-ups for
//!   live backdrops, OLED auto-dim timer).
//!
//! A material that animates (pointer-following highlight) returns true from `animating()` while it moves; live
//! backdrops ask for frames only when Windows delivers a new one. A window that paints a material with
//! `exclude_from_capture()` must keep `WDA_EXCLUDEFROMCAPTURE` on (else the backdrop would capture itself).

mod capture;
mod color;
mod glass;
mod lens;
mod live;
pub(crate) use live::idle_ms;
mod oled;
#[cfg(test)]
mod preview;
mod solid;

use color::readable;
pub use color::windows_accent;
pub use live::Surfaces;

use super::draw::{Canvas, Color, Rect};
use crate::settings::{Font, Settings, Surface, Tri};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::ID2D1Geometry;

/// Colours content should use on the current material. Copy it, don't hard-code white.
#[derive(Clone, Copy, Debug)]
pub struct Palette {
    /// Main text and icons.
    pub fg: Color,
    /// Secondary text.
    pub fg2: Color,
    /// Tertiary / disabled.
    pub fg3: Color,
    /// Button and track fills (outline-only on OLED, see `oled`).
    pub control: Color,
    pub hairline: Color,
    /// appearance.accent (visualizer, progress, level bars).
    pub accent: Color,
    /// Family name for `Family::Ui` text.
    pub ui_font: &'static str,
    /// Pure black OLED mode: avoid grey fills, prefer outlines; static content may be pixel-shifted.
    pub oled: bool,
    /// Light material (dark text).
    pub light: bool,
}

impl Backdrop<'_> {
    /// Sides of the body that lie on the monitor edge (left, top, right, bottom): a notch hangs from one.
    /// Nothing is drawn along them (no rim, no outline): there the shape continues past the screen.
    pub fn open_sides(&self) -> [bool; 4] {
        let sx = |x: f32| self.origin.0 as f32 + x * self.k;
        let sy = |y: f32| self.origin.1 as f32 + y * self.k;
        let m = &self.monitor;
        [
            sx(self.body.x) <= m.left as f32 + 1.0,
            sy(self.body.y) <= m.top as f32 + 1.0,
            sx(self.body.r()) >= m.right as f32 - 1.0,
            sy(self.body.b()) >= m.bottom as f32 - 1.0,
        ]
    }

    /// Strokes the outline of the shape except along open sides: an outline there would show as a light
    /// line where a notch meets the screen edge.
    pub fn stroke_rim(&self, c: &Canvas, col: Color, width: f32) {
        let open = self.open_sides();
        if !open.contains(&true) {
            return c.stroke_geometry(self.shape, col, width);
        }
        // Cut a band of the stroke width plus one device pixel off each open side.
        let cut = width + 1.0 / self.k.max(0.5);
        let b = self.body;
        let far = 1e6;
        let r = windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F {
            left: if open[0] { b.x + cut } else { -far },
            top: if open[1] { b.y + cut } else { -far },
            right: if open[2] { b.r() - cut } else { far },
            bottom: if open[3] { b.b() - cut } else { far },
        };
        unsafe {
            use windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_ALIASED;
            c.dc.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_ALIASED);
            c.stroke_geometry(self.shape, col, width);
            c.dc.PopAxisAlignedClip();
        }
    }
}

/// Extra room around the body the material draws into (Glass: its shadow), DIPs. The island grows its
/// windows by this much; the open card still takes clicks only inside its shape.
pub fn halo(s: &Settings) -> f32 {
    if s.appearance.surface == Surface::LiquidGlass && !s.runtime.safe_mode { glass::HALO } else { 0.0 }
}

/// Everything a material needs to paint the body of one window for one frame.
#[allow(dead_code)] // monitor / origin / k / time are for materials with a live backdrop (glass)
pub struct Backdrop<'a> {
    /// The body shape (pill / notch / card), in surface DIPs.
    pub shape: &'a ID2D1Geometry,
    /// Bounding box of `shape`, surface DIPs.
    pub body: Rect,
    /// The window's monitor, screen px (for backdrop capture).
    pub monitor: RECT,
    /// Screen px of surface DIP (0, 0); screen = origin + dip * k.
    pub origin: (i32, i32),
    /// Physical px per DIP.
    pub k: f32,
    /// Seconds since the app started.
    pub time: f64,
}

#[allow(dead_code)] // hooks for materials that are still placeholders (glass)
pub trait Material {
    fn kind(&self) -> Surface;
    fn palette(&self) -> Palette;
    /// The body's resting fill as one opaque colour (the settings window's open animation starts from it).
    fn fill(&self) -> Color {
        Color::BLACK
    }
    /// Paints the body: backdrop (if any), fill and rim. Content is drawn on top afterwards with `c.pal`,
    /// which a material may change here for this window (Glass turns light over bright backdrops).
    fn paint(&mut self, c: &mut Canvas, b: &Backdrop);
    /// True while the material itself needs frames (moving highlight, live backdrop).
    fn animating(&self) -> bool {
        false
    }
    /// Pointer in surface DIPs (None = left); for pointer-reactive materials.
    fn pointer(&mut self, _p: Option<(f32, f32)>) {}
    /// Burn-in guard: offset in DIPs for the island and its static content at `unix_secs`; `None` = this
    /// material does not shift. The island asks again every minute.
    fn pixel_shift(&self, _unix_secs: u64) -> Option<(f32, f32)> {
        None
    }
    /// Stop (true) / allow (false) live work such as screen capture: the island is hidden or a game is in front.
    fn set_paused(&mut self, _paused: bool) {}
    /// The windows showing this material must be excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`):
    /// it paints a live capture of what is under them.
    fn exclude_from_capture(&self) -> bool {
        false
    }
}

type Make = fn(&Settings, Surface) -> Box<dyn Material>;

/// One line per material: the `appearance.surface` values it serves and its constructor.
const REGISTRY: &[(&[Surface], Make)] = &[
    (&[Surface::Black, Surface::Graphite, Surface::PureWhite, Surface::Rose, Surface::Lavender, Surface::Peach, Surface::Sakura, Surface::CandyGlass], solid::make),
    (&[Surface::PureBlack], oled::make),
    (&[Surface::LiquidGlass, Surface::Acrylic], glass::make),
];

/// The material for `appearance.surface`. Safe mode never uses Glass (no capture): Black instead.
pub fn make(s: &Settings) -> Box<dyn Material> {
    let kind = match s.appearance.surface {
        Surface::LiquidGlass if s.runtime.safe_mode => Surface::Black,
        k => k,
    };
    REGISTRY.iter().find(|(kinds, _)| kinds.contains(&kind)).map_or_else(|| solid::make(s, Surface::Black), |(_, f)| f(s, kind))
}

pub fn ui_font(f: Font) -> &'static str {
    match f {
        Font::System => "Segoe UI Variable Text",
        Font::Geist => "Geist",
        Font::Inter => "Inter",
        Font::Roboto => "Roboto",
        Font::NotoSans => "Noto Sans",
        Font::Manrope => "Manrope",
        Font::Nunito => "Nunito",
    }
}

/// The accent the user picked (`appearance.accent` = "#RRGGBB"); `None` = follow Windows ("system").
pub fn user_accent(s: &Settings) -> Option<Color> {
    Color::parse(&s.appearance.accent)
}

/// The accent for a dark material: the user's, else the Windows accent in its dark-mode shade, else white;
/// lifted just enough to stay readable on black.
pub fn accent(s: &Settings) -> Color {
    readable(user_accent(s).or_else(|| color::windows_accent(false)).unwrap_or(Color::WHITE), Color::BLACK, 4.5)
}

/// The palette of every dark material (white text), honouring "higher contrast".
pub fn dark_palette(s: &Settings, accent: Color) -> Palette {
    let hc = high_contrast(s);
    Palette {
        fg: Color::WHITE,
        fg2: Color::WHITE.alpha(if hc { 0.85 } else { 0.62 }),
        fg3: Color::WHITE.alpha(if hc { 0.6 } else { 0.38 }),
        control: Color::WHITE.alpha(0.1),
        hairline: Color::WHITE.alpha(0.12),
        accent,
        ui_font: ui_font(s.appearance.font),
        oled: false,
        light: false,
    }
}

pub fn high_contrast(s: &Settings) -> bool {
    match s.accessibility.higher_contrast {
        Tri::On => true,
        Tri::Off => false,
        Tri::System => unsafe {
            use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
            use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
            let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
                && (hc.dwFlags & HCF_HIGHCONTRASTON).0 != 0
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resting_fill_follows_the_surface() {
        let fill = |k: Surface| {
            let mut s = Settings::default();
            s.appearance.surface = k;
            make(&s).fill()
        };
        assert_eq!(fill(Surface::Black), Color::BLACK);
        assert_eq!(fill(Surface::PureBlack), Color::BLACK);
        assert_eq!(fill(Surface::PureWhite), Color::WHITE);
        // Tinted themes start from their own colour, glass from its flat look; all opaque.
        for k in [Surface::Rose, Surface::Lavender, Surface::LiquidGlass, Surface::Acrylic] {
            let c = fill(k);
            assert!(c != Color::BLACK && c.a == 1.0, "{k:?} {c:?}");
        }
    }

    #[test]
    fn registry_covers_every_surface() {
        let all = [
            Surface::Black,
            Surface::PureBlack,
            Surface::PureWhite,
            Surface::Graphite,
            Surface::LiquidGlass,
            Surface::Acrylic,
            Surface::Rose,
            Surface::Lavender,
            Surface::Peach,
            Surface::Sakura,
            Surface::CandyGlass,
        ];
        for k in all {
            assert_eq!(REGISTRY.iter().filter(|(ks, _)| ks.contains(&k)).count(), 1, "{k:?}");
        }
    }
}
