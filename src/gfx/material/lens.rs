//! The glass slab of the Glass surface: everything that follows from the shape alone, on the GPU.
//!
//! The body is treated as a slab of clear glass with a rounded bevel along its rim ([`bevel_width`]: almost
//! a third of the height on pills, at most 22 DIPs on cards, never much wider than the corner radius). Its height field is the shape mask blurred (a smooth
//! step across the edge), passed through a lookup table that turns "how far inside" into the height of a
//! circular bevel ([`bevel_table`]). The table assumes a straight edge; at a corner the blurred level set
//! moves inward by about sigma^2 / (2 radius), under a DIP for every island shape, so corners bend evenly in
//! both axes. From that field:
//! - the refraction map: the slope (two Sobel filters) scaled so a ray bent by the surface normal (Snell,
//!   n = 1.5) lands where [`snell_profile`] says; strongest just inside the rim, zero on the flat top, and
//!   in both axes at the corners. It feeds a displacement effect over the backdrop.
//! - the band mask (1 - height): where the bent backdrop replaces the softly blurred middle.
//! - the rim light: a distant specular light on a thin bevel minus what the flat top reflects (a crisp line,
//!   brightest where the rim faces the light), a weaker one from the opposite side, and a faint line of
//!   shade on the side facing away. It is added onto the glass, so it stays bright over light content.
//! - the caustic line: the same blurred mask through a second table ([`caustic`]), a thin line just inside
//!   the rim; the glass fills it with a brightened copy of the bent backdrop.
//! - the inner shade: the mask blurred up and down only, lifted and inverted, so the bottom of the slab
//!   darkens softly and the sides do not.
//! - the outer shadow: the mask blurred and offset, drawn under the body, inside the island's halo; its
//!   opacity follows how busy the backdrop is.
//!
//! The mask is a command list recorded when the shape changes (size, radius, notch, open sides, DPI; a morph
//! re-records it in the same `Lens`). The map, band and caustic band are then rendered once into bitmaps over
//! the body, and the rim light once per light direction, so a still shape and light cost no rebuild (the
//! effect cache alone did not hold across frames). They go when the island hides (the slab is dropped).
//! Nothing here is proportional to pixels on the CPU.

use super::Backdrop;
use crate::gfx::draw::{Canvas, Color, Rect};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT};
use windows_numerics::{Matrix3x2, Vector2};

/// Ears of a notch flare this far along the screen edge at most, DIPs (the mask continues past it).
const EAR_MAX: f32 = 12.0;

/// Refractive index of the glass.
const IOR: f32 = 1.5;
/// Lookup table entries (height from blurred coverage).
const TABLE: usize = 256;
/// Blur of the mask that carries the height, as a fraction of the bevel width.
const SIGMA_K: f32 = 0.5;
/// Blur of the mask for the thin specular rim, DIPs.
const THIN: f32 = 1.0;
/// Rim light: elevation of the light (degrees) and how tightly the highlight gathers where the rim faces it.
const SPEC_ELEVATION: f32 = 15.0;
const SPEC_EXPONENT: f32 = 20.0;
/// Rim light gain on the lit side and on the opposite side.
const SPEC_GAIN: (f32, f32) = (2.4, 0.7);
/// Outer shadow: blur (DIPs), drop (DIPs) and opacity over a calm backdrop. Its soft edge (3 sigma + drop)
/// stays inside the halo. Over busy content (text) the opacity rises up to `SHADOW_BUSY`.
pub(super) const SHADOW: (f32, f32, f32) = (2.2, 1.0, 0.14);
pub(super) const SHADOW_BUSY: f32 = 0.3;
/// Caustic: where the bent light gathers, a bright line just inside the rim. Peak and width in bevel widths.
const CAUSTIC_PEAK: f32 = 0.08;
const CAUSTIC_WIDTH: f32 = 0.2;
/// Inner shade along the bottom (the slab's own thickness seen from above): vertical blur and lift in bevel
/// widths, opacity. The blur runs up and down only, so the sides get no shade.
const INNER: (f32, f32, f32) = (0.3, 0.4, 0.25);

/// Circular bevel: height 0 at the rim (`x` = 0) rising to 1 at the flat top (`x` = 1), vertical at the
/// rim. (A squircle bevel packs all the bending into the outer few percent, where the backdrop then smears.)
pub(super) fn bevel(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    (1.0 - (1.0 - x) * (1.0 - x)).max(0.0).sqrt()
}

/// Inward offset of a vertical ray refracted by the bevel at `x` (0 = rim, 1 = flat), relative to the
/// largest one: the ray bends toward the normal, travels down through the glass and lands further inside.
pub(super) fn snell_profile(x: f32) -> f32 {
    raw_offset(x) / max_offset()
}

fn raw_offset(x: f32) -> f32 {
    if x >= 1.0 {
        return 0.0;
    }
    let eps = 1e-3;
    // Slope of the bevel (height and width are both one bevel), and the surface normal (d, z).
    let (lo, hi) = ((x - eps).max(0.0), (x + eps).min(1.0));
    let m = (bevel(hi) - bevel(lo)) / (hi - lo);
    let len = (1.0 + m * m).sqrt();
    let (nd, nz) = (-m / len, 1.0 / len);
    let eta = 1.0 / IOR;
    let cosi = nz;
    let k = 1.0 - eta * eta * (1.0 - cosi * cosi);
    let a = eta * cosi - k.max(0.0).sqrt();
    let (td, tz) = (a * nd, a * nz - eta);
    // Depth below this point: the bevel height plus a base so the rim itself still bends.
    let depth = bevel(x) + 0.25;
    td / tz.abs() * depth
}

fn max_offset() -> f32 {
    use std::sync::OnceLock;
    static MAX: OnceLock<f32> = OnceLock::new();
    *MAX.get_or_init(|| (0..=400).map(|i| raw_offset(i as f32 / 400.0)).fold(0.0, f32::max))
}

/// Integral of `snell_profile` over 0..1 (mean offset across the bevel).
fn mean_profile() -> f32 {
    let n = 400;
    (0..n).map(|i| snell_profile((i as f32 + 0.5) / n as f32)).sum::<f32>() / n as f32
}

/// Standard normal CDF (Abramowitz-Stegun 7.1.26, error < 1.5e-7).
fn phi(z: f32) -> f32 {
    let x = (z as f64) / std::f64::consts::SQRT_2;
    let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
    let y = 1.0 - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736) * t + 0.254_829_592) * t * (-x * x).exp();
    (0.5 * (1.0 + if x < 0.0 { -y } else { y })) as f32
}

/// Inverse of [`phi`] on 0.5..1 by bisection (monotonic, cheap: table entries once).
fn phi_inv(a: f32) -> f32 {
    let (mut lo, mut hi) = (0.0f32, 6.0f32);
    for _ in 0..40 {
        let m = (lo + hi) / 2.0;
        if phi(m) < a { lo = m } else { hi = m }
    }
    lo
}

/// Brightness of the caustic line at `x` (0 = rim, 1 = flat top): peaks just inside the rim and is gone
/// a third of the way in. Light entering the steep bevel is bent hardest and gathers in this thin line.
/// shortcut: a gaussian, not traced ray density; trace rays if the line ever looks too even.
pub(super) fn caustic(x: f32) -> f32 {
    if x < 0.0 {
        return 0.0;
    }
    let d = (x - CAUSTIC_PEAK) / CAUSTIC_WIDTH;
    (-d * d).exp()
}

/// [`caustic`] over blurred coverage, like [`bevel_table`].
pub(super) fn caustic_table() -> Vec<f32> {
    (0..TABLE)
        .map(|i| {
            let a = i as f32 / (TABLE - 1) as f32;
            if a <= 0.5 { 0.0 } else { caustic(phi_inv(a) * SIGMA_K) }
        })
        .collect()
}

/// Height table over blurred coverage `a` (0..1): `a` = phi(d / sigma) for a point `d` inside a straight edge,
/// so `d / bevel` = phi^-1(a) * SIGMA_K. The height integrates the refraction profile, so its slope (what
/// the Sobel filters measure) is that profile.
pub(super) fn bevel_table() -> Vec<f32> {
    let n = 600;
    // Cumulative integral of the profile, normalised to 1 at the flat top.
    let mut cum = Vec::with_capacity(n + 1);
    let mut s = 0.0;
    cum.push(0.0);
    for i in 0..n {
        s += snell_profile((i as f32 + 0.5) / n as f32);
        cum.push(s);
    }
    let total = s;
    let height = |x: f32| {
        let f = x.clamp(0.0, 1.0) * n as f32;
        let i = (f as usize).min(n - 1);
        (cum[i] + (cum[i + 1] - cum[i]) * (f - i as f32)) / total
    };
    (0..TABLE)
        .map(|i| {
            let a = i as f32 / (TABLE - 1) as f32;
            if a <= 0.5 {
                return 0.0;
            }
            height(phi_inv(a) * SIGMA_K)
        })
        .collect()
}

/// Bevel width for a body: a quarter of the height on small shapes, so a pill reads as a thick drop of
/// glass, and at most 22 DIPs on a card, which keeps its middle clear and flat.
pub(super) fn bevel_width(body: Rect, radius: f32) -> f32 {
    let m = body.w.min(body.h);
    // Never much wider than the corner: a bevel past the radius pinches the corner into a point.
    (0.3 * m).clamp(3.0, 22.0).min(0.5 * m).min(radius.max(16.0) * 0.8)
}

/// Sets a float / vector / matrix property (at most 20 floats; no allocation).
pub(super) fn set(e: &ID2D1Effect, i: u32, ty: D2D1_PROPERTY_TYPE, v: &[f32]) {
    let mut buf = [0u8; 80];
    for (d, f) in buf.as_chunks_mut::<4>().0.iter_mut().zip(v) {
        d.copy_from_slice(&f.to_le_bytes());
    }
    unsafe {
        let _ = e.SetValue(i, ty, &buf[..v.len().min(20) * 4]);
    }
}
/// Sets a blob of floats (tables, kernels).
fn set_blob(e: &ID2D1Effect, i: u32, v: &[f32]) {
    let bytes: Vec<u8> = v.iter().flat_map(|f| f.to_le_bytes()).collect();
    unsafe {
        let _ = e.SetValue(i, D2D1_PROPERTY_TYPE_BLOB, &bytes);
    }
}
pub(super) fn set_u32(e: &ID2D1Effect, i: u32, ty: D2D1_PROPERTY_TYPE, v: u32) {
    unsafe {
        let _ = e.SetValue(i, ty, &v.to_le_bytes());
    }
}
pub(super) fn set_enum(e: &ID2D1Effect, i: u32, v: u32) {
    set_u32(e, i, D2D1_PROPERTY_TYPE_ENUM, v);
}
pub(super) fn link(e: &ID2D1Effect, i: u32, from: &ID2D1Effect) {
    unsafe {
        if let Ok(o) = from.GetOutput() {
            e.SetInput(i, &o, false);
        }
    }
}
/// An effect's output (none just means nothing to draw this frame).
pub(super) fn out(e: &ID2D1Effect) -> Option<ID2D1Image> {
    unsafe { e.GetOutput().ok() }
}
/// Half-float intermediates: slopes of an 8-bit height field would band.
fn precise(e: &ID2D1Effect) {
    set_enum(e, D2D1_PROPERTY_PRECISION.0 as u32, D2D1_BUFFER_PRECISION_16BPC_FLOAT.0 as u32);
}
/// A colour matrix applied to the raw (premultiplied) values: `m` rows are inputs r, g, b, a, 1.
fn raw_matrix(e: &ID2D1Effect, m: &[f32; 20]) {
    set(e, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, m);
    set_enum(e, D2D1_COLORMATRIX_PROP_ALPHA_MODE.0 as u32, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT.0 as u32);
}

/// Shape key: body rect, radius (quarter DIPs) and open sides.
pub(super) type Key = (i32, i32, i32, i32, i32, [bool; 4]);

/// The key of the shape being painted.
pub(super) fn key(b: &Backdrop) -> Key {
    let open = b.open_sides();
    let q = |v: f32| (v * 4.0).round() as i32;
    (q(b.body.x), q(b.body.y), q(b.body.w), q(b.body.h), q(probe_radius(b.shape, b.body, open)), open)
}

pub(super) struct Lens {
    pub generation: u32,
    pub key: Option<Key>,
    bevel: f32,
    /// Device px per DIP the lighting kernels were set for.
    unit: f32,
    /// Light (angle, strength) the cached rim was made for.
    lit: Option<(f32, f32)>,
    blur: ID2D1Effect,
    table: ID2D1Effect,
    sob: [ID2D1Effect; 2],
    pick: [ID2D1Effect; 2],
    map: ID2D1Effect,
    /// Alpha = 1 - bevel height: where the sharp, bent backdrop shows instead of the softly blurred one.
    band: ID2D1Effect,
    mask: ID2D1Effect,
    shadow: ID2D1Effect,
    shadow_place: ID2D1Effect,
    thin: ID2D1Effect,
    thin_a: ID2D1Effect,
    spec: [ID2D1Effect; 2],
    spec_sum: ID2D1Effect,
    /// Both highlights minus what the flat top reflects, cached (added onto the glass).
    spec_cut: ID2D1Effect,
    dark: ID2D1Effect,
    /// The thin shaded rim on the far side, cached.
    dark_ink: ID2D1Effect,
    /// Caustic line as alpha (from the blurred mask), cached; and a white copy for the static look.
    ctab: ID2D1Effect,
    caustic: ID2D1Effect,
    caustic_ink: ID2D1Effect,
    /// Inner shade along the bottom: the shape blurred, lifted, inverted.
    inner_blur: ID2D1Effect,
    inner_place: ID2D1Effect,
    inner: ID2D1Effect,
    /// Outer shadow opacity in use.
    shade: f32,
    /// The shape-only layers rendered into bitmaps over the body ([`Baked`]); `None` until the first bake, or
    /// when a bitmap could not be made (the live effects are used then).
    baked: Option<Baked>,
    /// The rim light (inner shade, shaded far side, specular) rendered for the current light.
    rim_bmp: Option<ID2D1Bitmap1>,
    /// Places a baked bitmap at the body: map, band, caustic, rim light.
    at: [ID2D1Effect; 4],
}

/// Bitmaps of the layers that follow from the shape alone. Direct2D's effect cache does not hold across
/// frames here (measured: the rim light alone cost several ms per frame at 300 %), so they are rendered once
/// per shape and DPI and drawn from memory; a few MB of GPU memory while the island is visible.
struct Baked {
    map: ID2D1Bitmap1,
    band: ID2D1Bitmap1,
    caustic: ID2D1Bitmap1,
}

/// How the rim is lit for one frame.
pub(super) struct Light {
    /// Direction the light comes from, radians, screen axes (x right, y down): top-left = -3/4 pi.
    pub angle: f32,
    /// 0..1: rim highlight strength.
    pub strength: f32,
}

impl Lens {
    pub fn new(dc: &ID2D1DeviceContext, generation: u32) -> windows::core::Result<Lens> {
        unsafe {
            let mk = |id| dc.CreateEffect(&id);
            let l = Lens {
                generation,
                key: None,
                bevel: 0.0,
                unit: 0.0,
                lit: None,
                blur: mk(CLSID_D2D1GaussianBlur)?,
                table: mk(CLSID_D2D1TableTransfer)?,
                sob: [mk(CLSID_D2D1ConvolveMatrix)?, mk(CLSID_D2D1ConvolveMatrix)?],
                pick: [mk(CLSID_D2D1ColorMatrix)?, mk(CLSID_D2D1ColorMatrix)?],
                map: mk(CLSID_D2D1Composite)?,
                band: mk(CLSID_D2D1ColorMatrix)?,
                mask: mk(CLSID_D2D1ColorMatrix)?,
                shadow: mk(CLSID_D2D1Shadow)?,
                shadow_place: mk(CLSID_D2D12DAffineTransform)?,
                thin: mk(CLSID_D2D1GaussianBlur)?,
                thin_a: mk(CLSID_D2D1ColorMatrix)?,
                spec: [mk(CLSID_D2D1DistantSpecular)?, mk(CLSID_D2D1DistantSpecular)?],
                spec_sum: mk(CLSID_D2D1Composite)?,
                spec_cut: mk(CLSID_D2D1ColorMatrix)?,
                dark: mk(CLSID_D2D1DistantSpecular)?,
                dark_ink: mk(CLSID_D2D1ColorMatrix)?,
                ctab: mk(CLSID_D2D1TableTransfer)?,
                caustic: mk(CLSID_D2D1ColorMatrix)?,
                caustic_ink: mk(CLSID_D2D1ColorMatrix)?,
                inner_blur: mk(CLSID_D2D1DirectionalBlur)?,
                inner_place: mk(CLSID_D2D12DAffineTransform)?,
                inner: mk(CLSID_D2D1ColorMatrix)?,
                shade: SHADOW.2,
                baked: None,
                rim_bmp: None,
                at: [mk(CLSID_D2D12DAffineTransform)?, mk(CLSID_D2D12DAffineTransform)?, mk(CLSID_D2D12DAffineTransform)?, mk(CLSID_D2D12DAffineTransform)?],
            };
            // Height: blurred mask -> bevel table (colour channels; alpha stays 1).
            for e in [&l.blur, &l.table, &l.sob[0], &l.sob[1], &l.pick[0], &l.pick[1], &l.map, &l.band, &l.thin, &l.thin_a, &l.spec[0], &l.spec[1], &l.dark] {
                precise(e);
            }
            set_enum(&l.blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            link(&l.table, 0, &l.blur);
            let t = bevel_table();
            for (table, disable) in [
                (D2D1_TABLETRANSFER_PROP_RED_TABLE, None),
                (D2D1_TABLETRANSFER_PROP_GREEN_TABLE, None),
                (D2D1_TABLETRANSFER_PROP_BLUE_TABLE, None),
                (D2D1_TABLETRANSFER_PROP_ALPHA_TABLE, Some(D2D1_TABLETRANSFER_PROP_ALPHA_DISABLE)),
            ] {
                set_blob(&l.table, table.0 as u32, &t);
                if let Some(d) = disable {
                    set_u32(&l.table, d.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
                }
            }
            // Slope: Sobel x and y (the kernel is applied flipped, as a true convolution).
            let kx = [1.0, 0.0, -1.0, 2.0, 0.0, -2.0, 1.0, 0.0, -1.0];
            let ky = [1.0, 2.0, 1.0, 0.0, 0.0, 0.0, -1.0, -2.0, -1.0];
            for (s, k) in l.sob.iter().zip([kx, ky]) {
                link(s, 0, &l.table);
                set_u32(s, D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_X.0 as u32, D2D1_PROPERTY_TYPE_UINT32, 3);
                set_u32(s, D2D1_CONVOLVEMATRIX_PROP_KERNEL_SIZE_Y.0 as u32, D2D1_PROPERTY_TYPE_UINT32, 3);
                set_blob(s, D2D1_CONVOLVEMATRIX_PROP_KERNEL_MATRIX.0 as u32, &k);
                set(s, D2D1_CONVOLVEMATRIX_PROP_BIAS.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[0.5]);
                set_u32(s, D2D1_CONVOLVEMATRIX_PROP_PRESERVE_ALPHA.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
                set_u32(s, D2D1_CONVOLVEMATRIX_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
                set_enum(s, D2D1_CONVOLVEMATRIX_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            }
            // Map: R = x slope, G = y slope, B = 0, A = 1.
            for (i, p) in l.pick.iter().enumerate() {
                link(p, 0, &l.sob[i]);
                let mut m = [0.0f32; 20];
                m[i * 4 + i] = 1.0;
                if i == 0 {
                    m[19] = 1.0;
                }
                raw_matrix(p, &m);
            }
            l.map.SetInputCount(2)?;
            link(&l.map, 0, &l.pick[0]);
            link(&l.map, 1, &l.pick[1]);
            set_enum(&l.map, D2D1_COMPOSITE_PROP_MODE.0 as u32, D2D1_COMPOSITE_MODE_PLUS.0 as u32);
            set_u32(&l.map, D2D1_PROPERTY_CACHED.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            // Rim band: alpha = 1 - height (used as a mask only).
            link(&l.band, 0, &l.table);
            let mut m = [0.0f32; 20];
            m[3] = -1.0;
            m[19] = 1.0;
            raw_matrix(&l.band, &m);
            set_u32(&l.band, D2D1_PROPERTY_CACHED.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            // Caustic: blurred coverage (red) -> caustic table -> alpha.
            precise(&l.ctab);
            link(&l.ctab, 0, &l.blur);
            set_blob(&l.ctab, D2D1_TABLETRANSFER_PROP_RED_TABLE.0 as u32, &caustic_table());
            for d in [D2D1_TABLETRANSFER_PROP_GREEN_DISABLE, D2D1_TABLETRANSFER_PROP_BLUE_DISABLE, D2D1_TABLETRANSFER_PROP_ALPHA_DISABLE] {
                set_u32(&l.ctab, d.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            }
            link(&l.caustic, 0, &l.ctab);
            let mut m = [0.0f32; 20];
            m[3] = 1.0;
            raw_matrix(&l.caustic, &m);
            set_u32(&l.caustic, D2D1_PROPERTY_CACHED.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            link(&l.caustic_ink, 0, &l.caustic);
            // Inner shade: black where the lifted shape no longer covers (along the bottom).
            link(&l.inner_blur, 0, &l.mask);
            set(&l.inner_blur, D2D1_DIRECTIONALBLUR_PROP_ANGLE.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[90.0]);
            link(&l.inner_place, 0, &l.inner_blur);
            link(&l.inner, 0, &l.inner_place);
            let mut m = [0.0f32; 20];
            m[15] = -INNER.2;
            m[19] = INNER.2;
            raw_matrix(&l.inner, &m);
            set_u32(&l.inner, D2D1_PROPERTY_CACHED.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            // The plain shape as alpha (the recorded mask is white on black).
            let mut m = [0.0f32; 20];
            m[3] = 1.0;
            raw_matrix(&l.mask, &m);
            link(&l.shadow, 0, &l.mask);
            link(&l.shadow_place, 0, &l.shadow);
            let (sigma, dy, a) = SHADOW;
            set(&l.shadow, D2D1_SHADOW_PROP_BLUR_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[sigma]);
            set(&l.shadow, D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &[0.0, 0.0, 0.0, a]);
            set(&l.shadow_place, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &[1.0, 0.0, 0.0, 1.0, 0.0, dy]);
            // Thin bevel for the crisp rim light: height in alpha.
            set_enum(&l.thin, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            set(&l.thin, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[THIN]);
            link(&l.thin_a, 0, &l.thin);
            raw_matrix(&l.thin_a, &m);
            for s in l.spec.iter().chain([&l.dark]) {
                link(s, 0, &l.thin_a);
                set_enum(s, D2D1_DISTANTSPECULAR_PROP_SCALE_MODE.0 as u32, D2D1_DISTANTSPECULAR_SCALE_MODE_HIGH_QUALITY_CUBIC.0 as u32);
                set(s, D2D1_DISTANTSPECULAR_PROP_ELEVATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[SPEC_ELEVATION]);
                set(s, D2D1_DISTANTSPECULAR_PROP_SPECULAR_EXPONENT.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[SPEC_EXPONENT]);
                set(s, D2D1_DISTANTSPECULAR_PROP_SURFACE_SCALE.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[5.0]);
            }
            l.spec_sum.SetInputCount(2)?;
            link(&l.spec_sum, 0, &l.spec[0]);
            link(&l.spec_sum, 1, &l.spec[1]);
            set_enum(&l.spec_sum, D2D1_COMPOSITE_PROP_MODE.0 as u32, D2D1_COMPOSITE_MODE_PLUS.0 as u32);
            link(&l.spec_cut, 0, &l.spec_sum);
            link(&l.dark_ink, 0, &l.dark);
            for e in [&l.spec_cut, &l.dark_ink] {
                set_u32(e, D2D1_COLORMATRIX_PROP_CLAMP_OUTPUT.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
                set_u32(e, D2D1_PROPERTY_CACHED.0 as u32, D2D1_PROPERTY_TYPE_BOOL, 1);
            }
            Ok(l)
        }
    }

    /// Records the mask for this shape when it changed (a morph keeps this slab and re-records it). Must
    /// run inside the frame's BeginDraw.
    pub fn shape(&mut self, c: &Canvas, b: &Backdrop, key: Key) {
        // Lighting normals from neighbouring device pixels (the default 1 DIP aliases into dots at 200 %).
        let unit = 1.0 / b.k.max(0.5);
        if unit != self.unit {
            self.unit = unit;
            // Another DPI: the baked bitmaps no longer match the pixels.
            self.key = None;
            for s in self.spec.iter().chain([&self.dark]) {
                set(s, D2D1_DISTANTSPECULAR_PROP_KERNEL_UNIT_LENGTH.0 as u32, D2D1_PROPERTY_TYPE_VECTOR2, &[unit, unit]);
            }
        }
        if self.key == Some(key) {
            return;
        }
        self.bevel = bevel_width(b.body, key.4 as f32 / 4.0);
        let Some(cl) = record_mask(c, b, key.5, 3.0 * self.bevel + 8.0) else { return };
        unsafe {
            for e in [&self.blur, &self.mask, &self.thin] {
                e.SetInput(0, &cl, false);
            }
        }
        set(&self.blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[SIGMA_K * self.bevel]);
        set(&self.inner_blur, D2D1_DIRECTIONALBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[INNER.0 * self.bevel]);
        set(&self.inner_place, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &[1.0, 0.0, 0.0, 1.0, 0.0, -INNER.1 * self.bevel]);
        // Sobel ~ 8 x slope per DIP; the steepest slope of the table height is 1 / (bevel x mean profile).
        let div = 16.0 / (self.bevel * mean_profile());
        for s in &self.sob {
            set(s, D2D1_CONVOLVEMATRIX_PROP_DIVISOR.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[div]);
        }
        self.key = Some(key);
        self.rim_bmp = None;
        let r = area(b.body);
        let copy = D2D1_COMPOSITE_MODE_SOURCE_COPY;
        let half = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let rgba = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.baked = match (out(&self.map), out(&self.band), out(&self.caustic)) {
            (Some(m), Some(bd), Some(cs)) => match (bake(c, &[(m, copy)], r, half), bake(c, &[(bd, copy)], r, rgba), bake(c, &[(cs, copy)], r, rgba)) {
                (Some(map), Some(band), Some(caustic)) => Some(Baked { map, band, caustic }),
                _ => None,
            },
            _ => None,
        };
        if let Some(bk) = &self.baked {
            unsafe {
                for (e, bmp) in self.at.iter().zip([&bk.map, &bk.band, &bk.caustic]) {
                    e.SetInput(0, bmp, false);
                }
            }
        }
        for e in &self.at {
            set(e, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &[1.0, 0.0, 0.0, 1.0, r.x, r.y]);
        }
    }

    /// Renders the rim light for `l` when the light or the shape changed. Call before the body clip (it
    /// switches the render target).
    pub fn light(&mut self, c: &Canvas, l: &Light) {
        if self.rim_bmp.is_some() && self.lit == Some((l.angle, l.strength)) {
            return;
        }
        self.set_light(l);
        let Some(key) = self.key else { return };
        let q = |v: i32| v as f32 / 4.0;
        let r = area(Rect::new(q(key.0), q(key.1), q(key.2), q(key.3)));
        self.rim_bmp = bake(c, &self.rim_layers(), r, DXGI_FORMAT_B8G8R8A8_UNORM);
        if let Some(bmp) = &self.rim_bmp {
            unsafe { self.at[3].SetInput(0, bmp, false) };
        }
    }

    /// Inner shade, the shaded far side and the specular, with how each goes on.
    fn rim_layers(&self) -> Vec<(ID2D1Image, D2D1_COMPOSITE_MODE)> {
        let on = self.lit.is_some_and(|l| l.1 > 0.0);
        [
            (out(&self.inner), D2D1_COMPOSITE_MODE_SOURCE_OVER),
            (if on { out(&self.dark_ink) } else { None }, D2D1_COMPOSITE_MODE_SOURCE_OVER),
            (if on { out(&self.spec_cut) } else { None }, D2D1_COMPOSITE_MODE_PLUS),
        ]
        .into_iter()
        .filter_map(|(i, m)| i.map(|i| (i, m)))
        .collect()
    }

    /// Bevel width of the current shape, DIPs.
    pub fn bevel(&self) -> f32 {
        self.bevel
    }

    /// The refraction map (surface DIPs): R, G = 0.5 + 0.5 x inward offset / largest offset.
    pub fn map(&self) -> Option<ID2D1Image> {
        if self.baked.is_some() { out(&self.at[0]) } else { out(&self.map) }
    }

    /// The rim band as alpha: 1 at the rim, 0 on the flat top.
    pub fn band(&self) -> Option<ID2D1Image> {
        if self.baked.is_some() { out(&self.at[1]) } else { out(&self.band) }
    }

    /// The caustic line as alpha (the glass colours it with a brightened copy of what is behind).
    pub fn caustic(&self) -> Option<ID2D1Image> {
        if self.baked.is_some() { out(&self.at[2]) } else { out(&self.caustic) }
    }

    /// The caustic line in white at `alpha` (the static look has no backdrop to colour it); inside the clip.
    pub fn paint_caustic_white(&self, c: &Canvas, alpha: f32) {
        // Raw values: premultiplied white, so colour follows alpha.
        let mut m = [0.0f32; 20];
        m[12..16].copy_from_slice(&[alpha; 4]);
        raw_matrix(&self.caustic_ink, &m);
        if let Some(line) = self.caustic() {
            unsafe { self.caustic_ink.SetInput(0, &line, false) };
        }
        if let Some(img) = out(&self.caustic_ink) {
            unsafe { c.dc.DrawImage(&img, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
        }
    }

    /// Outer shadow opacity for how busy the backdrop is (0 = flat colour, 1 = text or fine detail).
    pub fn set_busy(&mut self, busy: f32) {
        let a = shadow_alpha(busy);
        if (a - self.shade).abs() > 0.005 {
            self.shade = a;
            set(&self.shadow, D2D1_SHADOW_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR4, &[0.0, 0.0, 0.0, a]);
        }
    }

    /// Soft shadow under the body (drawn before it; the body covers the inside).
    pub fn paint_shadow(&self, c: &Canvas) {
        if let Some(img) = out(&self.shadow_place) {
            unsafe { c.dc.DrawImage(&img, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
        }
    }

    /// The soft inner shade along the bottom, a faint line of shade on the far side and the rim light (added,
    /// so it stays bright over light content), as set by [`Lens::light`]; inside the body clip.
    pub fn paint_rim(&self, c: &Canvas) {
        unsafe {
            if self.rim_bmp.is_some() {
                if let Some(img) = out(&self.at[3]) {
                    c.dc.DrawImage(&img, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                }
                return;
            }
            // No bitmap could be made: straight from the effects.
            for (img, mode) in self.rim_layers() {
                c.dc.DrawImage(&img, None, None, D2D1_INTERPOLATION_MODE_LINEAR, mode);
            }
        }
    }

    /// Points the rim light effects at `l`.
    fn set_light(&mut self, l: &Light) {
        let h = l.strength;
        if self.lit != Some((l.angle, h)) {
            self.lit = Some((l.angle, h));
            // D2D's azimuth is measured from +x toward +y of the surface (y down), like our angles.
            let az = |a: f32| a.to_degrees().rem_euclid(360.0);
            let back = l.angle + std::f32::consts::PI;
            let mut sum = 0.0;
            for (s, a, k) in [(&self.spec[0], l.angle, SPEC_GAIN.0), (&self.spec[1], back, SPEC_GAIN.1)] {
                set(s, D2D1_DISTANTSPECULAR_PROP_AZIMUTH.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[az(a)]);
                let v = h * k;
                sum += v;
                set(s, D2D1_DISTANTSPECULAR_PROP_COLOR.0 as u32, D2D1_PROPERTY_TYPE_VECTOR3, &[v, v, v]);
            }
            // The flat top reflects the light too: take that away, so only the rim shines.
            let f = flat_specular();
            let k = 1.0 / (1.0 - f);
            let mut m = [0.0f32; 20];
            for i in 0..3 {
                m[i * 4 + i] = k;
                m[16 + i] = -sum * f * k;
            }
            m[3] = k;
            m[19] = -sum * f * k;
            raw_matrix(&self.spec_cut, &m);
            // The far side: white specular turned into black ink, again without the flat top.
            set(&self.dark, D2D1_DISTANTSPECULAR_PROP_AZIMUTH.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[az(back)]);
            let mut m = [0.0f32; 20];
            m[3] = 0.2 * h * k;
            m[19] = -0.2 * h * f * k;
            raw_matrix(&self.dark_ink, &m);
        }
    }
}

/// What the flat top of the slab reflects of the rim light (normal straight up), 0..1: the specular
/// highlight of a surface is (N . H)^exponent, H halfway between the light and the viewer (straight above).
pub(super) fn flat_specular() -> f32 {
    let e = SPEC_ELEVATION.to_radians();
    let hz = (1.0 + e.sin()) / (e.cos().powi(2) + (1.0 + e.sin()).powi(2)).sqrt();
    hz.powf(SPEC_EXPONENT)
}

/// Outer shadow opacity over a backdrop this busy (0..1): more over text, less over a calm surface.
pub(super) fn shadow_alpha(busy: f32) -> f32 {
    SHADOW.2 + (SHADOW_BUSY - SHADOW.2) * busy.clamp(0.0, 1.0)
}

/// Corner radius of the shape, probed along the diagonal of its most closed corner (a circular corner of
/// radius r is entered at t = r (1 - 1/sqrt 2) along the diagonal).
pub(super) fn probe_radius(g: &ID2D1Geometry, body: Rect, open: [bool; 4]) -> f32 {
    // Corners (x, y, dir x, dir y) with their two sides.
    let corners = [
        (body.x, body.y, 1.0, 1.0, [0, 1]),
        (body.r(), body.y, -1.0, 1.0, [2, 1]),
        (body.x, body.b(), 1.0, -1.0, [0, 3]),
        (body.r(), body.b(), -1.0, -1.0, [2, 3]),
    ];
    let Some(&(x, y, dx, dy, _)) = corners.iter().min_by_key(|c| c.4.iter().filter(|&&s| open[s]).count()) else { return 0.0 };
    let inside = |t: f32| unsafe { g.FillContainsPoint(Vector2 { x: x + dx * t, y: y + dy * t }, None, 0.05).is_ok_and(|b| b.as_bool()) };
    let (mut lo, mut hi) = (0.0f32, body.w.min(body.h) / 2.0);
    if inside(0.5) {
        return 0.0;
    }
    for _ in 0..10 {
        let m = (lo + hi) / 2.0;
        if inside(m) { hi = m } else { lo = m }
    }
    hi / (1.0 - std::f32::consts::FRAC_1_SQRT_2)
}

/// What the baked bitmaps cover: the body and a little room for the clip's soft edge, DIPs.
fn area(body: Rect) -> Rect {
    Rect::new(body.x - 2.0, body.y - 2.0, body.w + 4.0, body.h + 4.0)
}

/// Renders `layers` (each with its composite mode) over `r` (DIPs) into a new bitmap at the context's DPI,
/// which then holds the region with its origin at the top left of `r`. Inside BeginDraw, outside any layer.
fn bake(c: &Canvas, layers: &[(ID2D1Image, D2D1_COMPOSITE_MODE)], r: Rect, format: DXGI_FORMAT) -> Option<ID2D1Bitmap1> {
    unsafe {
        let dc = c.dc;
        let (mut dx, mut dy) = (96.0f32, 96.0f32);
        dc.GetDpi(&mut dx, &mut dy);
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dx,
            dpiY: dy,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            ..Default::default()
        };
        let size = D2D_SIZE_U { width: (r.w * dx / 96.0).ceil().max(1.0) as u32, height: (r.h * dy / 96.0).ceil().max(1.0) as u32 };
        let bmp = dc.CreateBitmap(size, None, 0, &props).inspect_err(|e| crate::log_warn!("glass: no bitmap for the slab: {e}")).ok()?;
        let old = dc.GetTarget().ok();
        let mut m = Matrix3x2::default();
        dc.GetTransform(&mut m);
        dc.SetTarget(&bmp);
        dc.SetTransform(&Matrix3x2::identity());
        dc.Clear(None);
        let src = D2D_RECT_F { left: r.x, top: r.y, right: r.r(), bottom: r.b() };
        for (img, mode) in layers {
            dc.DrawImage(img, Some(&Vector2 { x: 0.0, y: 0.0 }), Some(&src), D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, *mode);
        }
        dc.SetTarget(old.as_ref());
        dc.SetTransform(&m);
        Some(bmp)
    }
}

/// White shape on black, with the open sides continued past the screen edge (no rim there). `pad` DIPs of
/// black around it keep the blur's edge out of view.
fn record_mask(c: &Canvas, b: &Backdrop, open: [bool; 4], pad: f32) -> Option<ID2D1CommandList> {
    unsafe {
        let dc = c.dc;
        let cl = dc.CreateCommandList().ok()?;
        let old = dc.GetTarget().ok();
        let mut m = Matrix3x2::default();
        dc.GetTransform(&mut m);
        dc.SetTarget(&cl);
        dc.SetTransform(&Matrix3x2::identity());
        let r = b.body;
        let big = D2D_RECT_F { left: r.x - pad, top: r.y - pad, right: r.r() + pad, bottom: r.b() + pad };
        dc.FillRectangle(&big, c.brush(Color::BLACK));
        dc.FillGeometry(b.shape, c.brush(Color::WHITE), None);
        // Open sides: the body continues beyond the edge (a notch's ears flare along it, hence the extra).
        let e = EAR_MAX;
        let white = c.brush(Color::WHITE);
        let fill = |l: f32, t: f32, rr: f32, bb: f32| dc.FillRectangle(&D2D_RECT_F { left: l, top: t, right: rr, bottom: bb }, white);
        if open[0] {
            fill(big.left, r.y - e, r.x + 0.5, r.b() + e);
        }
        if open[1] {
            fill(r.x - e, big.top, r.r() + e, r.y + 0.5);
        }
        if open[2] {
            fill(r.r() - 0.5, r.y - e, big.right, r.b() + e);
        }
        if open[3] {
            fill(r.x - e, r.b() - 0.5, r.r() + e, big.bottom);
        }
        dc.SetTarget(old.as_ref());
        dc.SetTransform(&m);
        cl.Close().ok()?;
        Some(cl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bevel_is_a_vertical_rim_rising_to_a_flat_top() {
        assert_eq!(bevel(0.0), 0.0);
        assert!((bevel(1.0) - 1.0).abs() < 1e-6);
        assert!(bevel(0.05) > 0.3, "steep at the rim: {}", bevel(0.05));
        let mut last = 0.0;
        for i in 1..=100 {
            let h = bevel(i as f32 / 100.0);
            assert!(h >= last, "monotonic");
            last = h;
        }
    }

    #[test]
    fn refraction_is_strongest_near_the_rim_and_gone_on_the_flat_top() {
        assert_eq!(snell_profile(1.0), 0.0);
        assert!(snell_profile(0.98) < 0.05, "{}", snell_profile(0.98));
        let peak = (0..100).map(|i| i as f32 / 100.0).max_by(|a, b| snell_profile(*a).total_cmp(&snell_profile(*b))).unwrap();
        assert!(peak < 0.35, "peak within the outer third: {peak}");
        assert!((snell_profile(peak) - 1.0).abs() < 0.02);
        assert!(snell_profile(0.0) > 0.3, "the rim itself still bends: {}", snell_profile(0.0));
        assert!(snell_profile(0.2) > snell_profile(0.6) && snell_profile(0.6) > snell_profile(0.9));
    }

    #[test]
    fn table_is_flat_outside_and_saturates_on_the_top() {
        let t = bevel_table();
        assert_eq!(t.len(), TABLE);
        assert!(t[..=127].iter().all(|v| *v == 0.0), "outside the shape");
        assert!((t[TABLE - 1] - 1.0).abs() < 1e-3, "flat top: {}", t[TABLE - 1]);
        assert!(t.windows(2).all(|w| w[1] >= w[0]), "monotonic");
        assert!(t[140] > 0.0 && t[140] < 0.5);
    }

    #[test]
    fn phi_matches_known_values() {
        assert!((phi(0.0) - 0.5).abs() < 1e-6);
        assert!((phi(1.0) - 0.841_344_7).abs() < 1e-5);
        assert!((phi(2.0) - 0.977_249_9).abs() < 1e-5);
        assert!((phi(-1.0) - 0.158_655_3).abs() < 1e-5);
    }

    #[test]
    fn bevel_is_thick_on_pills_and_a_band_on_cards() {
        let card = bevel_width(Rect::new(0.0, 0.0, 600.0, 300.0), 32.0);
        assert_eq!(card, 22.0);
        assert!(2.0 * card / 300.0 < 0.2, "a card keeps a wide flat middle");
        // A resting pill is a drop: almost a third of its height bends on each side.
        let pill = bevel_width(Rect::new(0.0, 0.0, 212.0, 36.0), 18.0);
        assert!((pill - 10.8).abs() < 1e-4, "{pill}");
        // A thin strip never bevels past its middle.
        assert_eq!(bevel_width(Rect::new(0.0, 0.0, 120.0, 4.0), 2.0), 2.0);
        // A tall shape with a tighter corner keeps the bevel inside the corner.
        assert_eq!(bevel_width(Rect::new(0.0, 0.0, 300.0, 110.0), 25.0), 20.0);
    }

    #[test]
    fn caustic_is_a_thin_line_inside_the_rim() {
        assert!(caustic(CAUSTIC_PEAK) > 0.999);
        assert!(caustic(0.0) > 0.7, "bright right at the rim: {}", caustic(0.0));
        assert!(caustic(0.7) < 0.01, "gone well before the flat top");
        assert_eq!(caustic(-0.1), 0.0);
        let t = caustic_table();
        assert!(t[..=127].iter().all(|v| *v == 0.0), "outside the shape");
        assert!(t[TABLE - 1] < 1e-3, "nothing on the flat top");
        assert!(t.iter().cloned().fold(0.0, f32::max) > 0.95);
    }

    #[test]
    fn shadow_deepens_over_busy_content() {
        assert_eq!(shadow_alpha(0.0), SHADOW.2);
        assert!(shadow_alpha(1.0) > 2.0 * SHADOW.2 - 1e-6);
        assert_eq!(shadow_alpha(5.0), SHADOW_BUSY);
        assert!(INNER.2 < 0.3, "the inner shade is a hint, not a border");
    }

    #[test]
    fn rim_light_is_an_arc_on_the_lit_corner() {
        let f = flat_specular();
        assert!(f < 0.05, "the flat top stays dark: {f}");
        // A rim facing the light peaks at 1; one at 45 degrees to it (a straight edge next to the lit corner)
        // keeps a fading part of it: an arc, not an even outline.
        let e = SPEC_ELEVATION.to_radians();
        let (hd, hz) = (e.cos(), 1.0 + e.sin());
        let len = (hd * hd + hz * hz).sqrt();
        let side = ((hd / len * std::f32::consts::FRAC_1_SQRT_2).powi(2) + (hz / len).powi(2)).sqrt().powf(SPEC_EXPONENT);
        let side = (side - f) / (1.0 - f);
        assert!(side > 0.05 && side < 0.5, "{side}");
    }

    #[test]
    fn shadow_fits_in_the_halo() {
        let (sigma, dy, a) = SHADOW;
        assert!(3.0 * sigma + dy <= super::super::glass::HALO, "the soft edge is not cut off");
        assert!(a <= 0.25, "faint: the glass floats, it is not a heavy button");
    }
}
