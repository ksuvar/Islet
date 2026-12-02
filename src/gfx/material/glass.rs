//! Glass (code name LiquidGlass) and Acrylic: a live, blurred backdrop under the shape.
//!
//! Glass: capture of the monitor under the shape (`capture.rs`, our windows excluded) -> gaussian blur ->
//! tone (saturation, tint, highlights compressed so white text stays readable) -> edge refraction (a
//! displacement map strongest at the rim, built on the CPU at 2 DIP per texel and cached per shape size) ->
//! optional chromatic fringe (the three channels refract by slightly different amounts) -> specular rim that
//! follows the pointer. Acrylic: the same backdrop without refraction, a heavier tint and a fine grain.
//!
//! Capture runs only while the island is visible and no game is in front (`set_paused`), never in safe mode,
//! and not when the user wants the island visible in screen captures (`island.glass_in_captures`; our own
//! windows would then be in the capture). Without a live backdrop both fall back to the flat Acrylic look.
//! Frames are event-driven: a new capture frame or a moving highlight wakes the scheduler (`live::wake`).

use super::capture::{self, Capture};
use std::cell::RefCell;
use super::{Backdrop, Material, Palette, accent, dark_palette};
use crate::gfx::Gpu;
use crate::gfx::draw::{Canvas, Color, Rect};
use crate::settings::{Settings, Surface};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

/// Rim displacement at 100 % "edge refraction", DIPs.
const MAX_REFRACT: f32 = 18.0;
/// Displacement map texel size, DIPs (the map is smooth; the GPU interpolates).
const MAP_STEP: f32 = 2.0;
/// Rim band where refraction happens, DIPs (at most this, and at most 45 % of the short side).
const BAND: f32 = 18.0;

/// What the pipeline does, from settings.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    /// Gaussian standard deviation, DIPs.
    sigma: f32,
    /// Rim displacement, DIPs (0 = none).
    refract: f32,
    /// Relative extra / reduced displacement of red / blue (0 = no fringe).
    fringe: f32,
    saturation: f32,
    /// Mix toward `tint_col`, 0..1.
    tint: f32,
    tint_col: Color,
    /// Highlight compression: out = amp * in ^ exp (darks keep their depth, whites become readable grey).
    amp: f32,
    exp: f32,
    /// Specular rim strength 0..1 (0 = plain hairline).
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
            highlight: 0.0,
            noise: 0.03,
        };
    }
    let tint = pct(a.glass_tint);
    Look {
        sigma: blur_sigma(a.glass_blur),
        refract: pct(a.glass_refraction) * MAX_REFRACT,
        fringe: if a.glass_fringe { 0.14 } else { 0.0 },
        saturation: 1.4,
        tint: 0.08 + 0.3 * tint,
        tint_col: Color::rgb(0x0b0b10),
        amp: 0.56 - 0.4 * tint,
        exp: 0.8,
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

/// Applies `tone_matrix` to an opaque colour (tests, and the fallback reasoning).
#[cfg(test)]
fn apply(m: &[f32; 20], c: [f32; 3]) -> [f32; 3] {
    let mut out = [0.0; 3];
    for (o, v) in out.iter_mut().enumerate() {
        *v = c[0] * m[o] + c[1] * m[4 + o] + c[2] * m[8 + o] + m[12 + o] + m[16 + o];
    }
    out
}

/// Inward rim displacement (unit-free, |d| <= 1) at `p` inside a rounded rect `w` x `h` (origin top-left) with
/// corner radius `r`. Sides flagged in `open` (left, top, right, bottom) touch the screen edge: no rim there.
fn rim_offset(p: (f32, f32), w: f32, h: f32, r: f32, band: f32, open: [bool; 4]) -> (f32, f32) {
    // Open sides: pretend the body continues far past the screen edge.
    const FAR: f32 = 4096.0;
    let (x0, y0) = (if open[0] { -FAR } else { 0.0 }, if open[1] { -FAR } else { 0.0 });
    let (x1, y1) = (if open[2] { w + FAR } else { w }, if open[3] { h + FAR } else { h });
    let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
    let (px, py) = (p.0 - (x0 + hw), p.1 - (y0 + hh));
    let r = r.clamp(0.0, hw.min(hh));
    let (ax, ay) = (px.abs(), py.abs());
    let (qx, qy) = (ax - (hw - r), ay - (hh - r));
    // Distance inside the edge and the outward normal (first quadrant).
    let (d, nx, ny) = if qx > 0.0 && qy > 0.0 {
        let len = (qx * qx + qy * qy).sqrt();
        (r - len, qx / len, qy / len)
    } else if qx > qy {
        (hw - ax, 1.0, 0.0)
    } else {
        (hh - ay, 0.0, 1.0)
    };
    if d >= band || d < 0.0 || band <= 0.0 {
        return (0.0, 0.0);
    }
    let f = (1.0 - d / band).powi(2);
    (-nx * px.signum() * f, -ny * py.signum() * f)
}

/// The displacement map for a `w` x `h` DIP body: premultiplied BGRA, R = x, G = y (0.5 = none).
fn displacement_map(w: f32, h: f32, r: f32, open: [bool; 4]) -> (u32, u32, Vec<u8>) {
    let (mw, mh) = (((w / MAP_STEP).ceil() as u32).max(1), ((h / MAP_STEP).ceil() as u32).max(1));
    let (sx, sy) = (w / mw as f32, h / mh as f32);
    let band = BAND.min(0.45 * w.min(h));
    let mut px = Vec::with_capacity((mw * mh * 4) as usize);
    for j in 0..mh {
        for i in 0..mw {
            let (dx, dy) = rim_offset(((i as f32 + 0.5) * sx, (j as f32 + 0.5) * sy), w, h, r, band, open);
            let enc = |d: f32| (128.0 + d * 127.0).round().clamp(0.0, 255.0) as u8;
            px.extend_from_slice(&[128, enc(dy), enc(dx), 255]);
        }
    }
    (mw, mh, px)
}

/// Sides of `body` that lie on the monitor edge (left, top, right, bottom), from the screen mapping.
fn open_sides(b: &Backdrop) -> [bool; 4] {
    let sx = |x: f32| b.origin.0 as f32 + x * b.k;
    let sy = |y: f32| b.origin.1 as f32 + y * b.k;
    let m = &b.monitor;
    [
        sx(b.body.x) <= m.left as f32 + 1.0,
        sy(b.body.y) <= m.top as f32 + 1.0,
        sx(b.body.r()) >= m.right as f32 - 1.0,
        sy(b.body.b()) >= m.bottom as f32 - 1.0,
    ]
}

/// Corner radius of the shape, probed along the diagonal of its most closed corner (a circular corner of
/// radius r is entered at t = r (1 - 1/sqrt 2) along the diagonal).
fn probe_radius(g: &ID2D1Geometry, body: Rect, open: [bool; 4]) -> f32 {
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

/// The effect graph, built once per GPU generation; inputs and values are set per frame.
struct Fx {
    generation: u32,
    border: ID2D1Effect,
    place: ID2D1Effect,
    blur: ID2D1Effect,
    tone: ID2D1Effect,
    curve: ID2D1Effect,
    map_place: ID2D1Effect,
    disp: [ID2D1Effect; 3],
    chan: [ID2D1Effect; 3],
    sum: ID2D1Effect,
}

/// Sets a float / vector / matrix property (at most 20 floats; no allocation).
fn set(e: &ID2D1Effect, i: u32, ty: D2D1_PROPERTY_TYPE, v: &[f32]) {
    let mut buf = [0u8; 80];
    for (d, f) in buf.as_chunks_mut::<4>().0.iter_mut().zip(v) {
        d.copy_from_slice(&f.to_le_bytes());
    }
    unsafe {
        let _ = e.SetValue(i, ty, &buf[..v.len() * 4]);
    }
}
/// An effect's output (none just means no backdrop this frame).
fn out(e: &ID2D1Effect) -> Option<ID2D1Image> {
    unsafe { e.GetOutput().ok() }
}
fn set_enum(e: &ID2D1Effect, i: u32, v: u32) {
    unsafe {
        let _ = e.SetValue(i, D2D1_PROPERTY_TYPE_ENUM, &v.to_le_bytes());
    }
}
fn link(e: &ID2D1Effect, i: u32, from: &ID2D1Effect) {
    unsafe {
        if let Ok(o) = from.GetOutput() {
            e.SetInput(i, &o, false);
        }
    }
}

impl Fx {
    fn new(dc: &ID2D1DeviceContext, generation: u32) -> windows::core::Result<Fx> {
        unsafe {
            let mk = |id| dc.CreateEffect(&id);
            let fx = Fx {
                generation,
                border: mk(CLSID_D2D1Border)?,
                place: mk(CLSID_D2D12DAffineTransform)?,
                blur: mk(CLSID_D2D1GaussianBlur)?,
                tone: mk(CLSID_D2D1ColorMatrix)?,
                curve: mk(CLSID_D2D1GammaTransfer)?,
                map_place: mk(CLSID_D2D12DAffineTransform)?,
                disp: [mk(CLSID_D2D1DisplacementMap)?, mk(CLSID_D2D1DisplacementMap)?, mk(CLSID_D2D1DisplacementMap)?],
                chan: [mk(CLSID_D2D1ColorMatrix)?, mk(CLSID_D2D1ColorMatrix)?, mk(CLSID_D2D1ColorMatrix)?],
                sum: mk(CLSID_D2D1Composite)?,
            };
            set_enum(&fx.border, D2D1_BORDER_PROP_EDGE_MODE_X.0 as u32, D2D1_BORDER_EDGE_MODE_CLAMP.0 as u32);
            set_enum(&fx.border, D2D1_BORDER_PROP_EDGE_MODE_Y.0 as u32, D2D1_BORDER_EDGE_MODE_CLAMP.0 as u32);
            link(&fx.place, 0, &fx.border);
            for e in [&fx.place, &fx.map_place] {
                set_enum(e, D2D1_2DAFFINETRANSFORM_PROP_INTERPOLATION_MODE.0 as u32, D2D1_2DAFFINETRANSFORM_INTERPOLATION_MODE_LINEAR.0 as u32);
            }
            link(&fx.blur, 0, &fx.place);
            set_enum(&fx.blur, D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_BORDER_MODE_HARD.0 as u32);
            link(&fx.tone, 0, &fx.blur);
            link(&fx.curve, 0, &fx.tone);
            for (i, d) in fx.disp.iter().enumerate() {
                link(d, 0, &fx.curve);
                link(d, 1, &fx.map_place);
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
            Ok(fx)
        }
    }

    fn tune(&self, l: &Look) {
        set(&self.blur, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.sigma]);
        set(&self.tone, D2D1_COLORMATRIX_PROP_COLOR_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_5X4, &tone_matrix(l.saturation, l.tint, l.tint_col));
        for (amp, exp) in [
            (D2D1_GAMMATRANSFER_PROP_RED_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_RED_EXPONENT),
            (D2D1_GAMMATRANSFER_PROP_GREEN_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_GREEN_EXPONENT),
            (D2D1_GAMMATRANSFER_PROP_BLUE_AMPLITUDE, D2D1_GAMMATRANSFER_PROP_BLUE_EXPONENT),
        ] {
            set(&self.curve, amp.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.amp]);
            set(&self.curve, exp.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[l.exp]);
        }
        // Red bends most, blue least: the rim splits into a faint spectrum.
        for (i, d) in self.disp.iter().enumerate() {
            let k = 1.0 + l.fringe * (1.0 - i as f32);
            set(d, D2D1_DISPLACEMENTMAP_PROP_SCALE.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &[2.0 * l.refract * k]);
        }
    }
}

fn affine(e: &ID2D1Effect, sx: f32, sy: f32, tx: f32, ty: f32) {
    set(e, D2D1_2DAFFINETRANSFORM_PROP_TRANSFORM_MATRIX.0 as u32, D2D1_PROPERTY_TYPE_MATRIX_3X2, &[sx, 0.0, 0.0, sy, tx, ty]);
}

/// Displacement map size (texels), corner radius and open sides.
type MapKey = (u32, u32, u32, [bool; 4]);

struct Glass {
    kind: Surface,
    look: Look,
    pal: Palette,
    /// The look without a live backdrop.
    flat: Box<dyn Material>,
    /// Live capture allowed by settings and Windows.
    live: bool,
    paused: bool,
    /// Monitors whose capture failed to start (until the material is re-made or un-paused).
    failed: Vec<RECT>,
    fx: Option<Fx>,
    /// Displacement map for (map size, radius, open sides).
    map: Option<(MapKey, ID2D1Bitmap1)>,
    noise: Option<(u32, ID2D1BitmapBrush1)>,
    /// Pointer in surface DIPs; the highlight eases toward it.
    target: Option<(f32, f32)>,
    light: Option<(f32, f32)>,
    last: f64,
    moving: bool,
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
            super::live::wake();
        }
    }
    fn set_paused(&mut self, paused: bool) {
        if paused != self.paused {
            self.paused = paused;
            if paused {
                stop_captures();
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
        let backdrop = if self.live && !self.paused { self.backdrop(c, b) } else { None };
        match backdrop {
            Some(img) => {
                let r = D2D_RECT_F { left: 0.0, top: 0.0, right: b.body.w, bottom: b.body.h };
                c.clip(b.shape, 1.0, |c| unsafe {
                    c.dc.DrawImage(&img, Some(&Vector2 { x: b.body.x, y: b.body.y }), Some(&r), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                });
                self.grain(c, b);
                // The flat look brings its own hairline.
                c.stroke_geometry(b.shape, Color::WHITE.alpha(0.12 + 0.08 * self.look.highlight), 1.0);
            }
            None => self.flat.paint(c, b),
        }
        self.rim(c, b);
    }
}

impl Glass {
    /// The processed backdrop image (body-local DIPs), or `None` when there is no frame (yet).
    fn backdrop(&mut self, c: &Canvas, b: &Backdrop) -> Option<ID2D1Image> {
        let gpu: &Gpu = c.gpu;
        let (mut dpi, mut _y) = (96.0f32, 0.0f32);
        unsafe { c.dc.GetDpi(&mut dpi, &mut _y) };
        // What this paint shows, in capture px (blur and refraction reach a little beyond the body).
        let margin = (2.5 * self.look.sigma + self.look.refract) * b.k + 2.0;
        let (sx, sy) = (b.origin.0 - b.monitor.left, b.origin.1 - b.monitor.top);
        let area = RECT {
            left: sx + (b.body.x * b.k - margin) as i32,
            top: sy + (b.body.y * b.k - margin) as i32,
            right: sx + (b.body.r() * b.k + margin) as i32,
            bottom: sy + (b.body.b() * b.k + margin) as i32,
        };
        let bmp = self.frame(gpu, b.monitor, dpi, area, b.time)?;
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
            // Capture px -> body-local DIPs.
            let s = bdpi / 96.0 / b.k;
            let tx = (b.monitor.left - b.origin.0) as f32 / b.k - b.body.x;
            let ty = (b.monitor.top - b.origin.1) as f32 / b.k - b.body.y;
            affine(&fx.place, s, s, tx, ty);
        }
        if self.look.refract <= 0.0 {
            return out(&fx.curve);
        }
        let open = open_sides(b);
        let radius = probe_radius(b.shape, b.body, open);
        let (mw, mh) = (((b.body.w / MAP_STEP).ceil() as u32).max(1), ((b.body.h / MAP_STEP).ceil() as u32).max(1));
        let key = (mw, mh, radius.round() as u32, open);
        if self.map.as_ref().is_none_or(|(k, _)| *k != key) {
            let (w, h, px) = displacement_map(mw as f32 * MAP_STEP, mh as f32 * MAP_STEP, radius, open);
            self.map = c.bitmap_from_bgra(w, h, &px).map(|m| (key, m));
        }
        let (_, map) = self.map.as_ref()?;
        unsafe {
            fx.map_place.SetInput(0, map, false);
        }
        // 96-dpi map texels stretched exactly over the body.
        affine(&fx.map_place, b.body.w / mw as f32, b.body.h / mh as f32, 0.0, 0.0);
        if self.look.fringe > 0.0 { out(&fx.sum) } else { out(&fx.disp[1]) }
    }

    /// The newest bitmap of `mon`, starting its capture on first use. `area` (capture px) is what this paint
    /// shows: changes elsewhere on the monitor do not wake the island.
    fn frame(&mut self, gpu: &Gpu, mon: RECT, dpi: f32, area: RECT, time: f64) -> Option<ID2D1Bitmap1> {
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
                        crate::log_warn!("glass: capture unavailable ({e}); using the flat look");
                        self.failed.push(mon);
                        return None;
                    }
                },
            };
            caps[i].note_area(area, time);
            caps[i].latest(gpu, dpi).cloned()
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

    /// The specular highlight easing toward the pointer, with a fainter glint opposite.
    fn rim(&mut self, c: &mut Canvas, b: &Backdrop) {
        let h = self.look.highlight;
        if h <= 0.0 {
            self.moving = false;
            return;
        }
        let body = b.body;
        let clampb = |p: (f32, f32)| (p.0.clamp(body.x, body.r()), p.1.clamp(body.y, body.b()));
        let target = clampb(self.target.unwrap_or((body.x + body.w * 0.28, body.y)));
        let dt = (b.time - self.last).clamp(0.0, 0.1) as f32;
        self.last = b.time;
        let cur = clampb(self.light.unwrap_or(target));
        let k = 1.0 - (-dt * 14.0).exp();
        let light = (cur.0 + (target.0 - cur.0) * k, cur.1 + (target.1 - cur.1) * k);
        self.light = Some(light);
        self.moving = (light.0 - target.0).abs() + (light.1 - target.1).abs() > 0.3;
        let reach = body.w.max(body.h) * 0.6;
        let glint = |c: &Canvas, p: (f32, f32), a: f32| {
            if let Some(br) = c.radial(p, reach, reach, &[(0.0, Color::WHITE.alpha(0.9 * a)), (0.4, Color::WHITE.alpha(0.3 * a)), (1.0, Color::CLEAR)]) {
                unsafe {
                    c.dc.DrawGeometry(b.shape, &br, 1.5, None::<&ID2D1StrokeStyle>);
                }
            }
        };
        glint(c, light, h);
        glint(c, (2.0 * body.cx() - light.0, 2.0 * body.cy() - light.1), 0.45 * h);
        // A soft sheen over the top half.
        if let Some(br) = c.linear((body.x, body.y), (body.x, body.cy()), &[(0.0, Color::WHITE.alpha(0.07 * h)), (1.0, Color::CLEAR)]) {
            c.fill_geometry_with(b.shape, &br);
        }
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

pub(super) fn make(s: &Settings, kind: Surface) -> Box<dyn Material> {
    let live = live_allowed(s);
    Box::new(Glass {
        kind,
        look: look(s, kind),
        pal: dark_palette(s, accent(s)),
        flat: super::solid::acrylic(s, kind),
        live,
        paused: false,
        failed: Vec::new(),
        fx: None,
        map: None,
        noise: None,
        target: None,
        light: None,
        last: 0.0,
        moving: false,
    })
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
        let g = apply(&m, [0.5, 0.5, 0.5]);
        assert!(g.iter().all(|v| (v - 0.5).abs() < 1e-4), "saturation leaves greys alone: {g:?}");
        let red = apply(&m, [0.8, 0.2, 0.2]);
        assert!(red[0] > 0.8 && red[1] < 0.2, "and boosts colour: {red:?}");
        let t = apply(&tone_matrix(1.0, 1.0, Color::rgb(0x336699)), [1.0, 1.0, 1.0]);
        assert!((t[2] - 0x99 as f32 / 255.0).abs() < 1e-4, "full tint is the tint colour");
    }

    #[test]
    fn default_glass_keeps_white_text_readable_on_white() {
        let s = Settings::default();
        let l = look(&s, Surface::LiquidGlass);
        // A white desktop after tint + highlight compression, under white text.
        let m = tone_matrix(l.saturation, l.tint, l.tint_col);
        let v = apply(&m, [1.0, 1.0, 1.0])[1].powf(l.exp) * l.amp;
        assert!(contrast(Color::WHITE, Color::rgba(v, v, v, 1.0)) >= 4.0, "{v}");
        // Darks keep their depth (no muddy lift).
        let d = apply(&m, [0.1, 0.1, 0.1])[1].powf(l.exp) * l.amp;
        assert!(d < 0.1, "{d}");
    }

    #[test]
    fn rim_points_inward_and_fades_by_the_centre() {
        let (w, h, r, band) = (200.0, 60.0, 30.0, 18.0);
        let shut = [false; 4];
        assert_eq!(rim_offset((100.0, 30.0), w, h, r, band, shut), (0.0, 0.0), "centre");
        let top = rim_offset((100.0, 0.5), w, h, r, band, shut);
        assert!(top.1 > 0.9 && top.0.abs() < 1e-6, "top edge pulls down: {top:?}");
        let bottom = rim_offset((100.0, 59.0), w, h, r, band, shut);
        assert!(bottom.1 < -0.8, "{bottom:?}");
        let corner = rim_offset((10.0, 10.0), w, h, r, band, shut);
        assert!(corner.0 > 0.0 && corner.1 > 0.0, "corner points to its centre: {corner:?}");
        let near = rim_offset((100.0, 4.0), w, h, r, band, shut).1;
        let far = rim_offset((100.0, 12.0), w, h, r, band, shut).1;
        assert!(near > far && far > 0.0, "stronger at the rim");
        // A notch hangs from the screen edge: no rim along the top.
        assert_eq!(rim_offset((100.0, 0.5), w, h, r, band, [false, true, false, false]), (0.0, 0.0));
    }

    #[test]
    fn displacement_map_is_neutral_inside_and_encodes_the_rim() {
        let (mw, mh, px) = displacement_map(120.0, 80.0, 20.0, [false; 4]);
        assert_eq!((mw, mh, px.len()), (60, 40, 60 * 40 * 4));
        let at = |i: u32, j: u32| &px[((j * mw + i) * 4) as usize..][..4];
        assert_eq!(at(30, 20), &[128, 128, 128, 255], "centre: no displacement");
        assert!(at(0, 20)[2] > 200, "left edge shifts right (R > 0.5)");
        assert!(at(59, 20)[2] < 60, "right edge shifts left");
        assert!(at(30, 0)[1] > 200, "top edge shifts down (G > 0.5)");
    }
}
