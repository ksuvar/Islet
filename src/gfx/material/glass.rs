//! Glass (code name LiquidGlass) and Acrylic: a live backdrop under the shape.
//!
//! Glass is clear glass, not frosted plastic. What it aims for (from the public design material on
//! layered glass interfaces):
//! - Lensing, not scattering: the slab bends and gathers light. The middle is clear (a blur under a DIP by
//!   default, text behind stays readable); a rounded bevel pulls the backdrop in and magnifies it toward the
//!   rim, in both axes at the corners, so straight lines curve as they reach the edge. Rim and middle bend
//!   the same picture, so clarity has no step at the bevel.
//! - Thickness follows size: a resting pill is a drop of glass (almost a third of its height bevels on each
//!   side), a card keeps a thin band (at most 22 DIPs) and a wide flat middle.
//! - Where the bent light gathers, a caustic band runs just inside the rim: light added in the colour of
//!   what is behind, so the edge glows with the backdrop instead of a fixed white outline.
//! - A crisp specular arc on the edges facing the light (top left, leaning toward the pointer), a fainter
//!   one opposite, a faint line of shade on the far side and a soft inner shade along the bottom.
//! - A hint of colour splitting where the rim bends hardest (red and blue at most half a DIP apart).
//! - It adapts to what is behind, only as much as legibility needs: over bright content the glass turns
//!   light (dark text, a white veil only over the darker parts), over dark or colourful content it stays
//!   dark (white text, bright parts dimmed just enough to read). Busy content such as text gets a little
//!   more veil or dim, a calm wallpaper none. The flip animates.
//! - A shadow that floats it: deeper over busy content such as text, fainter over a calm surface.
//!
//! Pipeline: capture of the monitor (`capture.rs`, our windows excluded) -> saturation -> light gaussian
//! blur for the middle; the same picture displaced by the slab's refraction map (`lens.rs`; one pass per
//! colour channel when the fringe is on) and masked to the rim band; then the legibility layer (a wide, cheap
//! blur of the backdrop sets how much to dim, lift or veil) and the caustic (the bent backdrop added as light,
//! masked to the band from `lens.rs`), all one effect graph drawn once; then the inner shade and the rim light
//! (`lens.rs`). Everything runs on the GPU. The refraction map, the masks and the rim light depend on the
//! shape and the light only and are rendered once into bitmaps (`lens.rs`); `preview::glass_cost` times a
//! frame. Acrylic: the same backdrop, heavier blur and tint, a fine grain, no slab.
//!
//! Each window (one island window per monitor, the bar) keeps its own slab, light direction and light or
//! dark state ([`Slot`]): a morph re-records its slab instead of making a new one, and two windows never
//! pull one shared light back and forth. Light or dark comes from a few rows of the capture under the body,
//! copied to a CPU-readable strip and read on the next paint (no GPU stall); a new copy wakes one more frame.
//!
//! Capture runs only while the island is visible and no game is in front (`set_paused`), never in safe mode,
//! and not when the user wants the island visible in screen captures (`island.glass_in_captures`; our own
//! windows would then be in the capture). Without a live backdrop Glass is a static tinted slab with the same
//! rim, and Acrylic its flat look. Frames are event-driven: a new capture frame, a moving highlight or a
//! light / dark flip wakes the scheduler (`live::wake`).

use super::capture::{self, Capture};
use super::lens::{self, Lens, Light, link, out, set, set_enum, set_u32};
use super::{Backdrop, Material, Palette, accent, dark_palette, live, solid};
use crate::gfx::Gpu;
use crate::gfx::draw::{Canvas, Color, Rect};
use crate::settings::{Settings, Surface};
use std::cell::RefCell;
use std::f32::consts::PI;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows_numerics::Vector2;

/// Largest rim offset at 100 % "edge refraction", in bevel widths: the strongest setting magnifies a thin
/// line just inside the rim about 14x without folding the picture over (see the magnification test).
const MAX_REFRACT: f32 = 0.8;
/// Caustic: light added along the rim, the bent backdrop times gain plus a lift.
const GLOW: (f32, f32) = (0.85, 0.12);
/// The caustic line of the static look (white, no backdrop to colour it), relative to the live one.
const STATIC_CAUSTIC: f32 = 0.4;
/// Extra veil (light glass) and dim (dark glass) over a busy backdrop.
const BUSY_VEIL: f32 = 0.4;
const BUSY_DIM: f32 = 0.15;
/// Largest distance between the red and the blue copy of the rim, DIPs.
const FRINGE_DIPS: f32 = 0.5;
/// Wide blur that measures how bright the backdrop is around each point, DIPs (cheap: D2D downsamples).
const ADAPT_SIGMA: f32 = 32.0;
/// The light's resting direction: from the top left (screen axes, y down).
const LIGHT_REST: f32 = -0.75 * PI;
/// How far the light turns toward the pointer (0 = fixed, 1 = points at it).
const LIGHT_FOLLOW: f32 = 0.8;
/// The pointer leans the light of a body only when it is this close to it, DIPs.
const LIGHT_REACH: f32 = 160.0;
/// Margin around a Glass body for its shadow, DIPs (the island grows its window by this).
pub(super) const HALO: f32 = 8.0;
/// Backdrop brightness (0..1) above which the glass turns light, and below which it turns dark again.
const TO_LIGHT: f32 = 0.52;
const TO_DARK: f32 = 0.42;
/// Brightness probe: rows copied across the body, and the widest row, capture px.
const PROBE_ROWS: u32 = 6;
const PROBE_W: u32 = 1024;
/// A window's state is dropped when it has not painted for this long, seconds.
const SLOT_TTL: f64 = 5.0;

/// What the pipeline does, from settings.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    /// Gaussian standard deviation, DIPs.
    sigma: f32,
    /// Rim offset at the steepest point of the bevel, in bevel widths (0 = none).
    refract: f32,
    /// Relative extra / reduced displacement of red / blue (0 = no fringe).
    fringe: f32,
    saturation: f32,
    /// Mix toward `tint_col`, 0..1 (Acrylic).
    tint: f32,
    tint_col: Color,
    /// Highlight compression: out = amp * in ^ exp (Acrylic; 1, 1 = none).
    amp: f32,
    exp: f32,
    /// Strength of the legibility layer, 0..1 (Glass: the "Tint" setting).
    milk: f32,
    /// Rim light strength 0..1.
    highlight: f32,
    /// Grain opacity (Acrylic).
    noise: f32,
}

/// "Blur" in the settings is a radius; a gaussian reaches ~1 % at 3 sigma. D2D caps sigma at 250.
fn blur_sigma(radius: f32) -> f32 {
    (radius.max(0.0) / 3.0).min(250.0)
}

fn look(s: &Settings, kind: Surface) -> Look {
    let a = &s.appearance;
    let pct = |v: f32| (v / 100.0).clamp(0.0, 1.0);
    if kind == Surface::Acrylic {
        return Look {
            sigma: blur_sigma(90.0),
            refract: 0.0,
            fringe: 0.0,
            saturation: 1.25,
            tint: 0.35,
            tint_col: Color::rgb(0x1c1c21),
            amp: 0.42,
            exp: 0.8,
            milk: 0.0,
            highlight: 0.0,
            noise: 0.03,
        };
    }
    Look {
        sigma: blur_sigma(a.glass_blur),
        refract: pct(a.glass_refraction) * MAX_REFRACT,
        fringe: if a.glass_fringe { 0.04 } else { 0.0 },
        saturation: 1.1,
        tint: 0.0,
        tint_col: Color::BLACK,
        amp: 1.0,
        exp: 1.0,
        milk: pct(a.glass_tint),
        highlight: pct(a.glass_highlight),
        noise: 0.0,
    }
}

/// 5x4 colour matrix (row = input r, g, b, a, 1; column = output r, g, b, a): saturation, then a mix of
/// `t` toward `col`. Alpha passes through.
fn tone_matrix(sat: f32, t: f32, col: Color) -> [f32; 20] {
    let l = [0.2126, 0.7152, 0.0722];
    let mut m = [0.0f32; 20];
    for i in 0..3 {
        for o in 0..3 {
            let s = (1.0 - sat) * l[i] + if i == o { sat } else { 0.0 };
            m[i * 4 + o] = s * (1.0 - t);
        }
    }
    m[15] = 1.0;
    let c = [col.r, col.g, col.b];
    for o in 0..3 {
        m[16 + o] = c[o] * t;
    }
    m
}

/// The legibility layer as straight lines in L, the luma of the surroundings (wide blur, raw values):
/// premultiplied grey `g0 + g1 L` with alpha `a0 + a1 L`. Drawn over a pixel A it gives A (1 - a) + g.
/// Dark glass (`light` = 0, white content) dims bright surroundings and lifts dark ones a little. Light
/// glass (`light` = 1, dark content) lays a thin white veil, a little thicker over darker spots. In between
/// (the flip animating) it blends the two.
/// `busy` (0..1, text or fine detail behind) adds a little even veil or dim on top: busy content competes
/// with the island's own text, a calm wallpaper does not.
fn overlay(milk: f32, light: f32, busy: f32) -> [f32; 4] {
    // Just enough for 4.5:1 at the flip points with the default tint (see the tests); nothing over the rest.
    let dim = 0.09 + 0.4 * milk;
    let lift = 0.02 + 0.05 * milk;
    let busy = busy.clamp(0.0, 1.0);
    let dark = [lift, -lift, lift + BUSY_DIM * busy, dim - lift];
    let (v0, v1) = (BUSY_VEIL * busy, 0.12 + 0.2 * milk);
    let veil = [v0 + v1, -v1, v0 + v1, -v1];
    let t = light.clamp(0.0, 1.0);
    std::array::from_fn(|i| dark[i] + (veil[i] - dark[i]) * t)
}

/// [`overlay`] as a colour matrix over the opaque wide blur (straight alpha mode).
fn overlay_matrix(milk: f32, light: f32, busy: f32) -> [f32; 20] {
    let [g0, g1, a0, a1] = overlay(milk, light, busy);
    let l = [0.2126, 0.7152, 0.0722];
    let mut m = [0.0f32; 20];
    for i in 0..3 {
        for o in 0..3 {
            m[i * 4 + o] = g1 * l[i];
        }
        m[i * 4 + 3] = a1 * l[i];
    }
    m[16..20].copy_from_slice(&[g0, g0, g0, a0]);
    m
}

/// Light or dark glass after a brightness reading `l` (0..1); the gap between the thresholds keeps a
/// backdrop near the middle from flipping it back and forth.
fn next_light(light: bool, l: f32) -> bool {
    if light { l >= TO_DARK } else { l > TO_LIGHT }
}

/// The palette between dark (`t` = 0) and light (`t` = 1) glass.
fn blend(d: Palette, l: Palette, t: f32) -> Palette {
    if t <= 0.0 {
        return d;
    }
    if t >= 1.0 {
        return l;
    }
    Palette {
        fg: d.fg.lerp(l.fg, t),
        fg2: d.fg2.lerp(l.fg2, t),
        fg3: d.fg3.lerp(l.fg3, t),
        control: d.control.lerp(l.control, t),
        hairline: d.hairline.lerp(l.hairline, t),
        accent: d.accent.lerp(l.accent, t),
        light: t >= 0.5,
        ..d
    }
}

/// The backdrop graph, built once per GPU generation; inputs and values are set per frame.
struct Fx {
    generation: u32,
    border: ID2D1Effect,
    place: ID2D1Effect,
    tone: ID2D1Effect,
    curve: ID2D1Effect,
    /// The middle: lightly blurred. The rim bends this same picture, so clarity has no step at the bevel.
    blur: ID2D1Effect,
    disp: [ID2D1Effect; 3],
    chan: [ID2D1Effect; 3],
    sum: ID2D1Effect,
    /// The displaced backdrop limited to the rim band.
    rim: ID2D1Effect,
    wide: ID2D1Effect,
    adapt: ID2D1Effect,
    /// The bent backdrop brightened, masked to the caustic line.
    glow: ID2D1Effect,
    caustic: ID2D1Effect,
    /// Middle, rim and legibility layer stacked, then the caustic added: one graph, one draw, so the bent
    /// backdrop that feeds both the rim and the caustic is rendered once.
    over: ID2D1Effect,
    lit: ID2D1Effect,
}

impl Fx {
    fn new(dc: &ID2D1DeviceContext, generation: u32) -> windows::core::Result<Fx> {
        unsafe {
            let mk = |id| dc.CreateEffect(&id);
            let fx = Fx {
                generation,
                border: mk(CLSID_D2D1Border)?,
                place: mk(CLSID_D2D12DAffineTransform)?,
                tone: mk(CLSID_D2D1ColorMatrix)?,
                curve: mk(CLSID_D2D1GammaTransfer)?,
                blur: mk(CLSID_D2D1GaussianBlur)?,
                disp: [mk(CLSID_D2D1DisplacementMap)?, mk(CLSID_D2D1DisplacementMap)?, mk(CLSID_D2D1DisplacementMap)?],
                chan: [mk(CLSID_D2D1ColorMatrix)?, mk(CLSID_D2D1ColorMatrix)?, mk(CLSID_D2D1ColorMatrix)?],
                sum: mk(CLSID_D2D1Composite)?,
                rim: mk(CLSID_D2D1AlphaMask)?,
                wide: mk(CLSID_D2D1GaussianBlur)?,
                adapt: mk(CLSID_D2D1ColorMatrix)?,
                glow: mk(CLSID_D2D1ColorMatrix)?,
                caustic: mk(CLSID_D2D1AlphaMask)?,
                over: mk(CLSID_D2D1Composite)?,
                lit: mk(CLSID_D2D1Composite)?,
            };
            set_enum(&fx.border, D2D1_BORDER_PROP_EDGE_MODE_X.0 as u32, D2D1_BORDER_EDGE_MODE_CLAMP.0 as u32);
            set_enum(&fx.border, D2D1_BORDER_PROP_EDGE_MODE_Y.0 as u32, D2D1_BORDER_EDGE_MODE_CLAMP.0 as u32);
            link(&fx.place, 0, &fx.border);
            set_enum(&fx.place, D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0 as u32, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR.0 as u32);
            link(&fx.tone, 0, &fx.place);
            link(&fx.curve, 0, &fx.tone);
            link(&fx.blur, 0, &fx.curve);
            set_enum(&fx.blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            for (i, d) in fx.disp.iter().enumerate() {
                link(d, 0, &fx.blur);
                set_enum(d, D2D1_DISPLACEMENTMAP_PROP_X_CHANNEL_SELECT.0 as u32, D2D1_CHANNEL_SELECTOR_R.0 as u32);
                set_enum(d, D2D1_DISPLACEMENTMAP_PROP_Y_CHANNEL_SELECT.0 as u32, D2D1_CHANNEL_SELECTOR_G.0 as u32);
                // One colour channel each, a third of the alpha each: the three add up to the opaque picture.
                let c = &fx.chan[i];
                link(c, 0, d);
                let mut m = [0.0f32; 20];
                m[i * 4 + i] = 1.0;
                m[15] = 1.0 / 3.0;
                set(c, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &m);
                set_enum(c, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0 as u32);
            }
            fx.sum.SetInputCount(3)?;
            for i in 0..3 {
                link(&fx.sum, i as u32, &fx.chan[i]);
            }
            set_enum(&fx.sum, D2D1_COMPOSITE_PROP_MODE.0 as u32, D2D1_COMPOSITE_MODE_PLUS.0 as u32);
            link(&fx.wide, 0, &fx.place);
            set_enum(&fx.wide, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32, D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED.0 as u32);
            set_enum(&fx.wide, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            set(&fx.wide, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[ADAPT_SIGMA]);
            link(&fx.adapt, 0, &fx.wide);
            link(&fx.caustic, 0, &fx.glow);
            set_enum(&fx.glow, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0 as u32);
            set_u32(&fx.glow, D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            set_enum(&fx.adapt, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0 as u32);
            fx.lit.SetInputCount(2)?;
            link(&fx.lit, 0, &fx.over);
            set_enum(&fx.lit, D2D1_COMPOSITE_PROP_MODE.0 as u32, D2D1_COMPOSITE_MODE_PLUS.0 as u32);
            Ok(fx)
        }
    }

    fn tune(&self, l: &Look) {
        set(&self.blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.sigma]);
        set(&self.tone, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &tone_matrix(l.saturation, l.tint, l.tint_col));
        set(&self.glow, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &glow_matrix(caustic_strength(l.highlight)));
        for (amp, exp) in [
            (D2D1_GAMMATRANSFER_PROP_RED_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_RED_EXPONENT),
            (D2D1_GAMMATRANSFER_PROP_GREEN_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_GREEN_EXPONENT),
            (D2D1_GAMMATRANSFER_PROP_BLUE_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_BLUE_EXPONENT),
        ] {
            set(&self.curve, amp.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.amp]);
            set(&self.curve, exp.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.exp]);
        }
    }

    /// Rim offset for this bevel; red bends most, blue least, so the rim splits into a faint spectrum.
    fn refract(&self, l: &Look, bevel: f32) {
        let max = l.refract * bevel;
        let fringe = fringe_for(l.fringe, max);
        for (i, d) in self.disp.iter().enumerate() {
            let k = 1.0 + fringe * (1.0 - i as f32);
            // Map values span 0.5 +- 0.5 at the steepest point.
            set(d, D2D1_DISPLACEMENTMAP_PROP_SCALE.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[2.0 * max * k]);
        }
    }
}

/// Relative fringe for a rim offset of `max` DIPs: red and blue land at most `FRINGE_DIPS` apart, so the
/// spectrum stays a hint at the rim however thick the bevel is.
fn fringe_for(fringe: f32, max: f32) -> f32 {
    if max <= 0.0 { 0.0 } else { fringe.min(FRINGE_DIPS / (2.0 * max)) }
}

/// How strongly the caustic line shows for a rim light strength (0..1).
fn caustic_strength(highlight: f32) -> f32 {
    (highlight * 1.3).clamp(0.0, 1.0)
}

/// The caustic light for the (opaque) backdrop: `GLOW` gain and lift on colour, scaled by `a`. Added onto
/// the glass, so it only ever brightens, in the colour of what is behind.
fn glow_matrix(a: f32) -> [f32; 20] {
    let mut m = [0.0f32; 20];
    for i in 0..3 {
        m[i * 4 + i] = a * GLOW.0;
        m[16 + i] = a * GLOW.1;
    }
    m[19] = a;
    m
}

fn affine(e: &ID2D1Effect, sx: f32, sy: f32, tx: f32, ty: f32) {
    set(e, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &[sx, 0.0, 0.0, sy, tx, ty]);
}

/// What one window (an island window, the bar) keeps between its frames.
struct Slot {
    /// Monitor, surface origin and open sides: what tells the windows apart.
    key: (RECT, (i32, i32), [bool; 4]),
    /// `Backdrop::time` of its last paint.
    seen: f64,
    lens: Option<Lens>,
    /// Light direction (radians), easing toward the pointer.
    angle: Option<f32>,
    /// Light glass wanted (bright backdrop), and the eased mix 0 = dark .. 1 = light.
    light: bool,
    mix: f32,
    /// A reading arrived since the slot was made (the first one applies at once, later ones animate).
    read: bool,
    probe: Option<Probe>,
    /// Light or mix still easing.
    moving: bool,
    /// How busy the backdrop under the body is, 0..1 ([`busy`]).
    busy: f32,
}

/// A CPU-readable strip that a few rows of the capture under the body are copied into.
struct Probe {
    generation: u32,
    bmp: ID2D1Bitmap1,
    /// Width of the rows copied and not read yet.
    pending: Option<u32>,
    /// Capture frame and body of the last copy.
    seq: u64,
    body: Rect,
}

/// The processed backdrop of one paint (surface DIPs).
struct Live {
    middle: ID2D1Image,
    /// Glass: the middle with the bent rim, the legibility layer and the caustic on it.
    full: Option<ID2D1Image>,
}

struct Glass {
    kind: Surface,
    look: Look,
    pal: Palette,
    pal_light: Palette,
    /// The look without a live backdrop (Acrylic).
    flat: Box<dyn Material>,
    /// Live capture allowed by settings and Windows.
    live: bool,
    paused: bool,
    /// Monitors whose capture failed to start (until the material is re-made or un-paused).
    failed: Vec<RECT>,
    fx: Option<Fx>,
    slots: Vec<Slot>,
    /// GPU generation the slab effects failed on (not retried every frame).
    no_lens: Option<u32>,
    noise: Option<(u32, ID2D1BitmapBrush1)>,
    /// Pointer in surface DIPs; the light turns toward it.
    target: Option<(f32, f32)>,
    moving: bool,
    /// A fixed backdrop instead of the capture (offscreen preview).
    #[cfg(test)]
    fixed: Option<ID2D1Bitmap1>,
}

impl Material for Glass {
    fn kind(&self) -> Surface {
        self.kind
    }
    fn palette(&self) -> Palette {
        self.pal
    }
    fn animating(&self) -> bool {
        self.moving
    }
    fn pointer(&mut self, p: Option<(f32, f32)>) {
        if self.look.highlight > 0.0 && p != self.target {
            self.target = p;
            live::wake();
        }
    }
    fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.paused = paused;
            if paused {
                stop_captures();
                // Hidden: give back the GPU intermediates (rebuilt on the next paint).
                self.fx = None;
                self.slots.clear();
                self.moving = false;
            }
            self.failed.clear();
        }
    }
    fn exclude_from_capture(&self) -> bool {
        self.live
    }
    fn fill(&self) -> Color {
        // The live backdrop changes with the desktop; its flat look is the closest single colour.
        self.flat.fill()
    }
    fn paint(&mut self, c: &mut Canvas, b: &Backdrop) {
        if self.kind == Surface::Acrylic {
            return self.paint_acrylic(c, b);
        }
        self.paint_glass(c, b);
    }
}

impl Glass {
    fn paint_acrylic(&mut self, c: &mut Canvas, b: &Backdrop) {
        let backdrop = if self.live && !self.paused { self.backdrop(c, b, None).map(|f| f.middle) } else { None };
        match backdrop {
            Some(img) => {
                let r = D2D_RECT_F { left: b.body.x, top: b.body.y, right: b.body.r(), bottom: b.body.b() };
                c.clip(b.shape, 1.0, |c| unsafe {
                    c.dc.DrawImage(&img, Some(&Vector2 { x: b.body.x, y: b.body.y }), Some(&r), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                });
                self.grain(c, b);
                // The flat look brings its own hairline.
                b.stroke_rim(c, Color::WHITE.alpha(0.12), 1.0);
            }
            None => self.flat.paint(c, b),
        }
    }

    fn paint_glass(&mut self, c: &mut Canvas, b: &Backdrop) {
        let gpu: &Gpu = c.gpu;
        let (si, dt) = self.slot(b);
        let s = &mut self.slots[si];
        if s.lens.as_ref().is_some_and(|l| l.generation != gpu.generation) {
            s.lens = None;
        }
        if s.lens.is_none() && self.no_lens != Some(gpu.generation) {
            match Lens::new(c.dc, gpu.generation) {
                Ok(l) => s.lens = Some(l),
                Err(e) => {
                    crate::log_warn!("glass: lens effects unavailable: {e}");
                    self.no_lens = Some(gpu.generation);
                }
            }
        }
        if let Some(l) = &mut s.lens {
            l.shape(c, b, lens::key(b));
        }
        // Last paint's brightness reading, then this paint's backdrop (which may copy a new one).
        if let Some((l, busy)) = s.probe.as_mut().and_then(read_probe) {
            if let Some(lens) = &mut s.lens {
                lens.set_busy(busy);
            }
            s.busy = busy;
            s.light = next_light(s.light, l);
            if !s.read {
                s.read = true;
                s.mix = if s.light { 1.0 } else { 0.0 };
            }
        }
        let angle = self.light(si, b, dt);
        let live = if self.live && !self.paused { self.backdrop(c, b, Some(si)) } else { None };
        let mix = self.mode(si, live.is_some(), dt);
        self.moving = self.slots.iter().any(|s| s.moving && b.time - s.seen < 0.5);
        c.pal = blend(self.pal, self.pal_light, mix);
        let look = self.look;
        if let (Some(fx), Some(_)) = (&self.fx, &live) {
            set(&fx.adapt, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &overlay_matrix(look.milk, mix, self.slots[si].busy));
        }
        let lens = self.slots[si].lens.as_mut();
        if let Some(l) = lens {
            l.light(c, &Light { angle, strength: look.highlight });
            l.paint_shadow(c);
        }
        let lens = self.slots[si].lens.as_ref();
        let src = D2D_RECT_F { left: b.body.x - 1.0, top: b.body.y - 1.0, right: b.body.r() + 1.0, bottom: b.body.b() + 1.0 };
        let at = Vector2 { x: src.left, y: src.top };
        c.clip(b.shape, 1.0, |c| {
            match &live {
                Some(v) => unsafe {
                    let img = v.full.as_ref().unwrap_or(&v.middle);
                    c.dc.DrawImage(img, Some(&at), Some(&src), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                },
                None => frosted(c, b),
            }
            if let Some(l) = lens {
                l.paint_rim(c);
                if live.is_none() {
                    l.paint_caustic_white(c, STATIC_CAUSTIC * caustic_strength(look.highlight));
                }
            }
        });
    }

    /// This window's slot (made on first use) and the seconds since its last paint (at most 0.1).
    fn slot(&mut self, b: &Backdrop) -> (usize, f32) {
        let key = (b.monitor, b.origin, b.open_sides());
        let now = b.time;
        self.slots.retain(|s| s.key == key || (now - s.seen).abs() < SLOT_TTL);
        let i = match self.slots.iter().position(|s| s.key == key) {
            Some(i) => i,
            None => {
                self.slots.push(Slot { key, seen: now, lens: None, angle: None, light: false, mix: 0.0, read: false, probe: None, moving: false, busy: 0.0 });
                self.slots.len() - 1
            }
        };
        let s = &mut self.slots[i];
        let dt = (now - s.seen).clamp(0.0, 0.1) as f32;
        s.seen = now;
        (i, dt)
    }

    /// The light direction of slot `si` this frame, easing toward the pointer when it is near this body
    /// (only part of the way: the light leans, it does not chase).
    fn light(&mut self, si: usize, b: &Backdrop, dt: f32) -> f32 {
        let body = b.body;
        let near = |p: &(f32, f32)| p.0 > body.x - LIGHT_REACH && p.0 < body.r() + LIGHT_REACH && p.1 > body.y - LIGHT_REACH && p.1 < body.b() + LIGHT_REACH;
        let target = match self.target.filter(near) {
            Some(p) => {
                let toward = (p.1 - body.cy()).atan2(p.0 - body.cx());
                LIGHT_REST + LIGHT_FOLLOW * wrap(toward - LIGHT_REST)
            }
            None => LIGHT_REST,
        };
        let s = &mut self.slots[si];
        let cur = s.angle.unwrap_or(target);
        let a = cur + wrap(target - cur) * (1.0 - (-dt * 10.0).exp());
        // Settled: snap, so the cached rim light stops changing.
        let a = if wrap(target - a).abs() <= 0.004 { target } else { a };
        s.angle = Some(a);
        s.moving = a != target;
        a
    }

    /// Eases slot `si` toward light or dark glass; dark without a live backdrop. Returns the mix.
    fn mode(&mut self, si: usize, live: bool, dt: f32) -> f32 {
        let s = &mut self.slots[si];
        let target = if live && s.light { 1.0 } else { 0.0 };
        let m = s.mix + (target - s.mix) * (1.0 - (-dt * 10.0).exp());
        s.mix = if (target - m).abs() < 0.01 { target } else { m };
        s.moving |= s.mix != target;
        s.mix
    }

    /// The processed backdrop and, for Glass (`slot` given), its rim and legibility layer; `None` when
    /// there is no frame (yet).
    fn backdrop(&mut self, c: &Canvas, b: &Backdrop, slot: Option<usize>) -> Option<Live> {
        let gpu: &Gpu = c.gpu;
        let (mut dpi, mut _y) = (96.0f32, 0.0f32);
        unsafe { c.dc.GetDpi(&mut dpi, &mut _y) };
        let lens = slot.and_then(|i| self.slots[i].lens.as_ref());
        let bevel = lens.map_or(0.0, |l| l.bevel());
        // What this paint shows, in capture px (blurs and refraction reach a little beyond the body).
        let reach = if slot.is_some() { (2.5 * self.look.sigma).max(2.5 * ADAPT_SIGMA) + self.look.refract * bevel } else { 2.5 * self.look.sigma };
        let margin = reach * b.k + 2.0;
        let (sx, sy) = (b.origin.0 - b.monitor.left, b.origin.1 - b.monitor.top);
        let area = RECT {
            left: sx + (b.body.x * b.k - margin) as i32,
            top: sy + (b.body.y * b.k - margin) as i32,
            right: sx + (b.body.r() * b.k + margin) as i32,
            bottom: sy + (b.body.b() * b.k + margin) as i32,
        };
        let (bmp, seq) = self.frame(gpu, b.monitor, dpi, area, b.time)?;
        if self.fx.as_ref().is_none_or(|f| f.generation != gpu.generation) {
            self.fx = Fx::new(c.dc, gpu.generation).inspect_err(|e| crate::log_warn!("glass: effects unavailable: {e}")).ok();
            if let Some(f) = &self.fx {
                f.tune(&self.look);
            }
        }
        let fx = self.fx.as_ref()?;
        unsafe {
            let (mut bdpi, mut _y) = (96.0f32, 0.0f32);
            bmp.GetDpi(&mut bdpi, &mut _y);
            fx.border.SetInput(0, &bmp, false);
            // Capture px -> surface DIPs.
            let s = bdpi / 96.0 / b.k;
            let tx = (b.monitor.left - b.origin.0) as f32 / b.k;
            let ty = (b.monitor.top - b.origin.1) as f32 / b.k;
            affine(&fx.place, s, s, tx, ty);
        }
        let middle = out(&fx.blur)?;
        let Some(si) = slot else { return Some(Live { middle, full: None }) };
        let lens = self.slots[si].lens.as_ref();
        // The rim: the backdrop bent by the slab, limited to the bevel band.
        let bent = match (lens.and_then(|l| l.map()), self.look.refract > 0.0) {
            (Some(map), true) => unsafe {
                fx.refract(&self.look, bevel);
                for d in &fx.disp {
                    d.SetInput(1, &map, false);
                }
                if self.look.fringe > 0.0 { out(&fx.sum) } else { out(&fx.disp[1]) }
            },
            _ => None,
        };
        let rim = match (&bent, lens.and_then(|l| l.band())) {
            (Some(i), Some(band)) => unsafe {
                fx.rim.SetInput(0, i, false);
                fx.rim.SetInput(1, &band, false);
                out(&fx.rim)
            },
            _ => None,
        };
        // The caustic: light gathered along the rim, coloured by what is behind (bent where there is a slab).
        let caustic = match (bent.or_else(|| out(&fx.blur)), lens.and_then(|l| l.caustic()), self.look.highlight > 0.0) {
            (Some(i), Some(line), true) => unsafe {
                fx.glow.SetInput(0, &i, false);
                fx.caustic.SetInput(1, &line, false);
                out(&fx.caustic)
            },
            _ => None,
        };
        let adapt = out(&fx.adapt);
        // The caustic goes on after the legibility layer: concentrated light is not dimmed.
        let full = unsafe {
            let layers: Vec<&ID2D1Image> = [Some(&middle), rim.as_ref(), adapt.as_ref()].into_iter().flatten().collect();
            let _ = fx.over.SetInputCount(layers.len() as u32);
            for (i, img) in layers.into_iter().enumerate() {
                fx.over.SetInput(i as u32, img, false);
            }
            match &caustic {
                Some(cs) => {
                    fx.lit.SetInput(1, cs, false);
                    out(&fx.lit)
                }
                None => out(&fx.over),
            }
        };
        self.probe(c, b, si, &bmp, seq);
        Some(Live { middle, full })
    }

    /// Copies a few rows of the capture under the body for the brightness reading, when the picture or the
    /// body changed and no copy is waiting; wakes one more frame to read it.
    fn probe(&mut self, c: &Canvas, b: &Backdrop, si: usize, bmp: &ID2D1Bitmap1, seq: u64) {
        let generation = c.gpu.generation;
        let s = &mut self.slots[si];
        if s.probe.as_ref().is_some_and(|p| p.generation != generation) {
            s.probe = None;
        }
        if s.probe.is_none() {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let size = D2D_SIZE_U { width: PROBE_W, height: PROBE_ROWS };
            match unsafe { c.dc.CreateBitmap(size, None, 0, &props) } {
                Ok(bmp) => s.probe = Some(Probe { generation, bmp, pending: None, seq: u64::MAX, body: Rect::new(0.0, 0.0, 0.0, 0.0) }),
                Err(e) => crate::log_warn!("glass: brightness probe unavailable: {e}"),
            }
        }
        let Some(p) = s.probe.as_mut() else { return };
        let body = b.body;
        let moved = [(p.body.x, body.x), (p.body.y, body.y), (p.body.w, body.w), (p.body.h, body.h)].iter().any(|(a, z)| (a - z).abs() > 12.0);
        if p.pending.is_some() || (p.seq == seq && !moved) {
            return;
        }
        let size = unsafe { bmp.GetPixelSize() };
        let (sx, sy) = ((b.origin.0 - b.monitor.left) as f32, (b.origin.1 - b.monitor.top) as f32);
        let px = |x: f32, hi: u32| (x.max(0.0) as u32).min(hi);
        let (x0, x1) = (px(sx + body.x * b.k, size.width), px(sx + body.r() * b.k, size.width));
        let w = (x1 - x0).min(PROBE_W);
        if w == 0 || size.height == 0 {
            return;
        }
        let left = x0 + (x1 - x0 - w) / 2;
        for r in 0..PROBE_ROWS {
            let y = px(sy + (body.y + body.h * (r as f32 + 0.5) / PROBE_ROWS as f32) * b.k, size.height - 1);
            let src = D2D_RECT_U { left, top: y, right: left + w, bottom: y + 1 };
            if unsafe { p.bmp.CopyFromBitmap(Some(&D2D_POINT_2U { x: 0, y: r }), bmp, Some(&src)) }.is_err() {
                return;
            }
        }
        p.pending = Some(w);
        p.seq = seq;
        p.body = body;
        live::wake();
    }

    /// The newest bitmap of `mon` and its frame number, starting its capture on first use. `area` (capture
    /// px) is what this paint shows: changes elsewhere on the monitor do not wake the island.
    fn frame(&mut self, gpu: &Gpu, mon: RECT, dpi: f32, area: RECT, time: f64) -> Option<(ID2D1Bitmap1, u64)> {
        #[cfg(test)]
        if let Some(b) = &self.fixed {
            return Some((b.clone(), 0));
        }
        if self.failed.contains(&mon) {
            return None;
        }
        CAPS.with(|caps| {
            let mut caps = caps.borrow_mut();
            caps.retain(|c| c.generation == gpu.generation);
            let i = match caps.iter().position(|c| c.mon == mon) {
                Some(i) => i,
                None => match Capture::start(gpu, mon) {
                    Ok(c) => {
                        caps.push(c);
                        caps.len() - 1
                    }
                    Err(e) => {
                        crate::log_warn!("glass: capture unavailable ({e}); using the static look");
                        self.failed.push(mon);
                        return None;
                    }
                },
            };
            caps[i].note_area(area, time);
            let bmp = caps[i].latest(gpu, dpi).cloned()?;
            Some((bmp, caps[i].seq))
        })
    }

    /// Acrylic grain: a small tiled noise texture.
    fn grain(&mut self, c: &mut Canvas, b: &Backdrop) {
        if self.look.noise <= 0.0 {
            return;
        }
        let generation = c.gpu.generation;
        if self.noise.as_ref().is_none_or(|(g, _)| *g != generation) {
            const N: u32 = 64;
            let mut px = Vec::with_capacity((N * N * 4) as usize);
            let mut h = 0x9e37_79b9u32;
            for _ in 0..N * N {
                // xorshift: cheap, deterministic grain.
                h ^= h << 13;
                h ^= h >> 17;
                h ^= h << 5;
                let v = (h >> 24) as u8;
                px.extend_from_slice(&[v, v, v, 255]);
            }
            let props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_WRAP,
                extendModeY: D2D1_EXTEND_MODE_WRAP,
                interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            };
            self.noise = c
                .bitmap_from_bgra(N, N, &px)
                .and_then(|bmp| unsafe { c.dc.CreateBitmapBrush(&bmp, Some(&props), None).ok() })
                .map(|br| (generation, br));
        }
        if let Some((_, br)) = &self.noise {
            unsafe {
                br.SetOpacity(self.look.noise);
                c.dc.FillGeometry(b.shape, br, None::<&ID2D1Brush>);
            }
        }
    }
}

/// Reads the rows a probe copied: their mean luma 0..1 (raw values, like the legibility layer) and how busy
/// they are ([`busy`]), or `None` when nothing is waiting.
fn read_probe(p: &mut Probe) -> Option<(f32, f32)> {
    let w = p.pending.take()?;
    unsafe {
        let m = p.bmp.Map(D2D1_MAP_OPTIONS_READ).ok()?;
        let (mut sum, mut n, mut step) = (0.0f32, 0u32, 0.0f32);
        for r in 0..PROBE_ROWS {
            let row = std::slice::from_raw_parts(m.bits.add((r * m.pitch) as usize), (w * 4) as usize);
            let mut last = None;
            // Every 2nd pixel: plenty after the rows already span the body, and fine enough to see text.
            for px in row.as_chunks::<4>().0.iter().step_by(2) {
                let v = luma(px);
                sum += v;
                n += 1;
                if let Some(l) = last {
                    step += (v - l as f32).abs();
                }
                last = Some(v);
            }
        }
        let _ = p.bmp.Unmap();
        (n > 0).then(|| (sum / n as f32, busy(step / n as f32)))
    }
}

/// How busy a backdrop is (0 = flat or a gradient, 1 = text or fine detail) from the mean luma step between
/// neighbouring samples.
fn busy(mean_step: f32) -> f32 {
    ((mean_step - 0.01) * 12.0).clamp(0.0, 1.0)
}

/// Luma of one BGRA pixel, 0..1.
fn luma(px: &[u8; 4]) -> f32 {
    (0.0722 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.2126 * px[2] as f32) / 255.0
}

/// Angle difference folded into -pi..pi.
fn wrap(a: f32) -> f32 {
    (a + PI).rem_euclid(2.0 * PI) - PI
}

/// Glass without a live backdrop: a translucent tinted slab, the desktop showing through (Windows composes
/// the window), with a soft sheen in its upper part where the light enters. The slab's rim light, inner
/// shade and a white caustic band go on top.
fn frosted(c: &Canvas, b: &Backdrop) {
    let body = b.body;
    // Translucent, so the desktop shows through like clear glass; still dark enough for white text.
    let top = Color::rgba(0.2, 0.21, 0.24, 0.64);
    let bottom = Color::rgba(0.09, 0.09, 0.11, 0.74);
    match c.linear((body.x, body.y), (body.x, body.b()), &[(0.0, top), (1.0, bottom)]) {
        Some(br) => c.fill_geometry_with(b.shape, &br),
        None => c.fill_geometry(b.shape, bottom),
    }
    let sheen = body.y + body.h.min(80.0) * 0.6;
    if let Some(br) = c.linear((body.x, body.y), (body.x, sheen), &[(0.0, Color::WHITE.alpha(0.12)), (1.0, Color::WHITE.alpha(0.0))]) {
        c.fill_geometry_with(b.shape, &br);
    }
}

thread_local! {
    /// Running captures (UI thread). They outlive a material so a settings change (a slider drag re-makes the
    /// material) never restarts capture; `stop_captures` ends them (paused, surface without live backdrop, exit).
    static CAPS: RefCell<Vec<Capture>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn stop_captures() {
    // Drop outside the borrow: stopping a session may pump COM.
    let caps = CAPS.with(|c| std::mem::take(&mut *c.borrow_mut()));
    drop(caps);
}

/// Whether these settings show a live backdrop: Glass or Acrylic, not in safe mode, and not when the island
/// must stay visible in screen captures (it would capture itself).
pub(super) fn live_allowed(s: &Settings) -> bool {
    let isl = &s.island;
    matches!(s.appearance.surface, Surface::LiquidGlass | Surface::Acrylic)
        && !s.runtime.safe_mode
        && (!isl.glass_in_captures || isl.hide_from_captures)
        && capture::supported()
}

fn glass(s: &Settings, kind: Surface, live: bool) -> Glass {
    Glass {
        kind,
        look: look(s, kind),
        pal: dark_palette(s, accent(s)),
        pal_light: solid::light_palette(s),
        flat: solid::acrylic(s, kind),
        live,
        paused: false,
        failed: Vec::new(),
        fx: None,
        slots: Vec::new(),
        no_lens: None,
        noise: None,
        target: None,
        moving: false,
        #[cfg(test)]
        fixed: None,
    }
}

pub(super) fn make(s: &Settings, kind: Surface) -> Box<dyn Material> {
    Box::new(glass(s, kind, live_allowed(s)))
}

/// Glass over a fixed picture of the "monitor" (`None`: the static look), for the offscreen preview.
#[cfg(test)]
pub(super) fn make_over(s: &Settings, kind: Surface, backdrop: Option<ID2D1Bitmap1>) -> Box<dyn Material> {
    let mut g = glass(s, kind, backdrop.is_some());
    g.fixed = backdrop;
    Box::new(g)
}

#[cfg(test)]
mod tests {
    use super::super::color::contrast;
    use super::*;

    #[test]
    fn blur_radius_maps_to_three_sigma() {
        assert_eq!(blur_sigma(24.0), 8.0);
        assert_eq!(blur_sigma(-5.0), 0.0);
        assert_eq!(blur_sigma(10_000.0), 250.0);
        // The kernel has faded to ~1 % at the radius the user picked.
        let (r, s) = (24.0f32, blur_sigma(24.0));
        let w = (-(r * r) / (2.0 * s * s)).exp();
        assert!(w > 0.005 && w < 0.02, "{w}");
    }

    #[test]
    fn tone_keeps_grey_grey_and_tints() {
        let m = tone_matrix(1.4, 0.0, Color::BLACK);
        let g = apply4(&m, [0.5, 0.5, 0.5]);
        assert!(g[..3].iter().all(|v| (v - 0.5).abs() < 1e-4), "saturation leaves greys alone: {g:?}");
        let red = apply4(&m, [0.8, 0.2, 0.2]);
        assert!(red[0] > 0.8 && red[1] < 0.2, "and boosts colour: {red:?}");
        let t = apply4(&tone_matrix(1.0, 1.0, Color::rgb(0x336699)), [1.0, 1.0, 1.0]);
        assert!((t[2] - 0x99 as f32 / 255.0).abs() < 1e-4, "full tint is the tint colour");
    }

    /// Applies a colour matrix to an opaque colour; returns (r, g, b, a).
    fn apply4(m: &[f32; 20], c: [f32; 3]) -> [f32; 4] {
        let mut out = [0.0; 4];
        for (o, v) in out.iter_mut().enumerate() {
            *v = c[0] * m[o] + c[1] * m[4 + o] + c[2] * m[8 + o] + m[12 + o] + m[16 + o];
        }
        out
    }

    /// The grey pixel `a` after the legibility layer, on surroundings of grey `l`.
    fn adapted(milk: f32, light: f32, a: f32, l: f32) -> f32 {
        let o = apply4(&overlay_matrix(milk, light, 0.0), [l, l, l]);
        a * (1.0 - o[3]) + o[0]
    }

    fn grey(v: f32) -> Color {
        Color::rgba(v, v, v, 1.0)
    }

    #[test]
    fn content_stays_readable_up_to_the_flip() {
        let milk = look(&Settings::default(), Surface::LiquidGlass).milk;
        // Dark glass on the brightest backdrop it keeps: white text still reads.
        let v = adapted(milk, 0.0, TO_LIGHT, TO_LIGHT);
        assert!(contrast(Color::WHITE, grey(v)) >= 4.5, "{v}");
        // Light glass on the darkest backdrop it keeps: dark text still reads.
        let v = adapted(milk, 1.0, TO_DARK, TO_DARK);
        assert!(contrast(Color::rgb(0x111111), grey(v)) >= 4.5, "{v}");
    }

    #[test]
    fn glass_stays_clear_not_smoked() {
        let milk = look(&Settings::default(), Surface::LiquidGlass).milk;
        // A white page under light glass stays white (no grey slab), its dark text softens a little.
        assert!(adapted(milk, 1.0, 1.0, 1.0) > 0.99);
        let ink = adapted(milk, 1.0, 0.0, 0.9);
        assert!(ink < 0.1, "dark text on a white page stays dark: {ink}");
        // Mid tones under dark glass barely change.
        assert!((adapted(milk, 0.0, 0.35, 0.35) - 0.35).abs() < 0.04);
        // A dark wallpaper is not veiled.
        assert!((adapted(milk, 0.0, 0.2, 0.2) - 0.2).abs() < 0.03);
        // Text behind light glass fades back so the island's own text leads; still recognisable.
        let o = apply4(&overlay_matrix(milk, 1.0, 1.0), [0.9, 0.9, 0.9]);
        let ink = o[0];
        assert!(ink > 0.3 && ink < 0.55, "{ink}");
        // Black reads as dark glass, not a hole.
        let v = adapted(milk, 0.0, 0.0, 0.0);
        assert!(v > 0.02 && v < 0.15, "{v}");
    }

    #[test]
    fn layer_is_neutral_and_premultiplied_while_flipping() {
        for t in [0.0, 0.3, 0.7, 1.0] {
            for l in [0.0, 0.5, 1.0] {
                let o = apply4(&overlay_matrix(0.4, t, 1.0), [l, l, l]);
                assert!((o[0] - o[1]).abs() < 1e-6 && (o[1] - o[2]).abs() < 1e-6, "{o:?}");
                assert!(o[0] >= -1e-6 && o[0] <= o[3] + 1e-6 && o[3] <= 1.0, "{t} {l} {o:?}");
            }
        }
    }

    #[test]
    fn flip_has_a_gap() {
        assert!(!next_light(false, TO_LIGHT - 0.05));
        assert!(next_light(false, TO_LIGHT + 0.05));
        assert!(next_light(true, TO_LIGHT - 0.05), "stays light just below the flip point");
        assert!(!next_light(true, TO_DARK - 0.05));
        let (d, l) = (dark_palette(&Settings::default(), Color::WHITE), solid::light_palette(&Settings::default()));
        assert_eq!(blend(d, l, 0.0).fg, d.fg);
        assert_eq!(blend(d, l, 1.0).fg, l.fg);
        assert!(blend(d, l, 0.6).light && !blend(d, l, 0.4).light);
    }

    #[test]
    fn rim_magnification_is_bounded() {
        // Sampling position across the bevel: x + offset(x). Its slope is 1 / magnification.
        let slope = |r: f32| {
            let n = 400;
            (1..n).map(|i| {
                let (x0, x1) = ((i - 1) as f32 / n as f32, i as f32 / n as f32);
                ((x1 + r * lens::snell_profile(x1)) - (x0 + r * lens::snell_profile(x0))) * n as f32
            })
            .fold(f32::MAX, f32::min)
        };
        let full = slope(MAX_REFRACT);
        assert!(full > 0.03, "the picture never folds over, even at 100 %: {full}");
        let default = slope(look(&Settings::default(), Surface::LiquidGlass).refract);
        assert!(default > 0.15 && default < 0.4, "a clear lens, about 3x at the rim: {default}");
    }

    #[test]
    fn settings_drive_the_look() {
        let mut s = Settings::default();
        s.appearance.glass_refraction = 0.0;
        s.appearance.glass_fringe = false;
        s.appearance.glass_highlight = 0.0;
        let l = look(&s, Surface::LiquidGlass);
        assert_eq!((l.refract, l.fringe, l.highlight), (0.0, 0.0, 0.0));
        s.appearance.glass_tint = 100.0;
        let thick = look(&s, Surface::LiquidGlass);
        s.appearance.glass_tint = 0.0;
        let thin = look(&s, Surface::LiquidGlass);
        assert!(adapted(thick.milk, 0.0, 0.5, 0.5) < adapted(thin.milk, 0.0, 0.5, 0.5));
        // Acrylic is untouched by the glass settings.
        assert_eq!(look(&s, Surface::Acrylic), look(&Settings::default(), Surface::Acrylic));
    }

    #[test]
    fn light_leans_toward_the_pointer_and_wraps() {
        assert!((wrap(3.0 * PI) - PI).abs() < 1e-5 || (wrap(3.0 * PI) + PI).abs() < 1e-5);
        assert!((wrap(0.25) - 0.25).abs() < 1e-6);
        assert!((wrap(-PI / 2.0 - 2.0 * PI) + PI / 2.0).abs() < 1e-5);
    }

    #[test]
    fn busy_tells_text_from_gradients() {
        assert_eq!(busy(0.0), 0.0);
        assert_eq!(busy(0.005), 0.0, "a smooth gradient is calm");
        assert_eq!(busy(0.2), 1.0, "text is busy");
    }

    #[test]
    fn caustic_glow_brightens_and_keeps_colour() {
        let m = glow_matrix(0.5);
        let o = apply4(&m, [0.6, 0.2, 0.1]);
        assert!(o[..3].iter().all(|v| *v > 0.0) && o[0] > o[1] && o[1] > o[2], "adds light of the same hue: {o:?}");
        assert!(o[0] < 0.6, "a glow, not a white outline: {o:?}");
        // The colour split stays under a DIP however thick the bevel.
        for max in [1.0, 5.0, 12.0, 30.0] {
            assert!(2.0 * max * fringe_for(0.04, max) <= FRINGE_DIPS + 1e-5);
        }
        assert_eq!(fringe_for(0.04, 0.0), 0.0);
        assert_eq!(caustic_strength(0.0), 0.0);
        assert!(caustic_strength(1.0) <= 1.0);
    }

    #[test]
    fn luma_of_bgra() {
        assert!((luma(&[255, 255, 255, 255]) - 1.0).abs() < 1e-4);
        assert!(luma(&[255, 0, 0, 255]) < 0.1, "blue is dark");
        assert!(luma(&[0, 255, 0, 255]) > 0.7);
    }
}
