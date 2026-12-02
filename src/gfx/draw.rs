//! Canvas: thin, allocation-light helpers over the shared D2D device context. All coordinates are DIPs.
//! Drawing calls ignore errors on purpose: D2D reports failures (device loss) once, from `EndDraw`.
#![allow(dead_code)] // public drawing API for feature modules; not every helper is used by the foundation yet

use super::Gpu;
use super::material::Palette;
use windows::Win32::Graphics::{Direct2D::Common::*, Direct2D::*, DirectWrite::*};
use windows::core::*;
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgb(hex: u32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as f32 / 255.0,
            g: ((hex >> 8) & 0xff) as f32 / 255.0,
            b: (hex & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }
    pub const WHITE: Color = Color::rgb(0xffffff);
    pub const BLACK: Color = Color::rgb(0x000000);
    pub const CLEAR: Color = Color::rgba(0.0, 0.0, 0.0, 0.0);

    /// Same colour with alpha multiplied by `a`.
    pub fn alpha(self, a: f32) -> Self {
        Self { a: self.a * a.clamp(0.0, 1.0), ..self }
    }
    pub fn lerp(self, o: Color, t: f32) -> Self {
        let l = |a: f32, b: f32| a + (b - a) * t;
        Self { r: l(self.r, o.r), g: l(self.g, o.g), b: l(self.b, o.b), a: l(self.a, o.a) }
    }
    /// "#RRGGBB" (or "RRGGBB"); `None` when malformed.
    pub fn parse(s: &str) -> Option<Self> {
        let h = s.trim().trim_start_matches('#');
        (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok().map(Color::rgb)).flatten()
    }
    fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.r, g: self.g, b: self.b, a: self.a }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn r(&self) -> f32 {
        self.x + self.w
    }
    pub fn b(&self) -> f32 {
        self.y + self.h
    }
    pub fn cx(&self) -> f32 {
        self.x + self.w / 2.0
    }
    pub fn cy(&self) -> f32 {
        self.y + self.h / 2.0
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.r() && y >= self.y && y < self.b()
    }
    pub fn inset(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, (self.w - 2.0 * dx).max(0.0), (self.h - 2.0 * dy).max(0.0))
    }
    pub fn offset(&self, dx: f32, dy: f32) -> Rect {
        Rect::new(self.x + dx, self.y + dy, self.w, self.h)
    }
    /// Square of side `s` centred in this rect.
    pub fn center_square(&self, s: f32) -> Rect {
        Rect::new(self.cx() - s / 2.0, self.cy() - s / 2.0, s, s)
    }
    pub fn union(&self, o: &Rect) -> Rect {
        let (x, y) = (self.x.min(o.x), self.y.min(o.y));
        Rect::new(x, y, self.r().max(o.r()) - x, self.b().max(o.b()) - y)
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.r(), bottom: self.b() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    /// The user's UI font (appearance.font), Segoe UI Variable by default.
    Ui,
    Display,
    Mono,
    Icons,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// Text style; formats are created once and cached in `Gpu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Font {
    size_10: u16,
    weight: u16,
    pub family: Family,
    pub align: Align,
}

impl Font {
    pub const fn ui(size: f32) -> Self {
        Self { size_10: (size * 10.0) as u16, weight: 400, family: Family::Ui, align: Align::Left }
    }
    pub const fn display(size: f32) -> Self {
        Self { family: Family::Display, weight: 600, ..Self::ui(size) }
    }
    /// Even-width digits for times and numbers.
    pub const fn mono(size: f32) -> Self {
        Self { family: Family::Mono, ..Self::ui(size) }
    }
    pub const fn icon(size: f32) -> Self {
        Self { family: Family::Icons, align: Align::Center, ..Self::ui(size) }
    }
    pub const fn weight(self, w: u16) -> Self {
        Self { weight: w, ..self }
    }
    pub const fn semibold(self) -> Self {
        self.weight(600)
    }
    pub const fn bold(self) -> Self {
        self.weight(700)
    }
    pub const fn center(self) -> Self {
        Self { align: Align::Center, ..self }
    }
    pub const fn right(self) -> Self {
        Self { align: Align::Right, ..self }
    }
    pub fn size(&self) -> f32 {
        self.size_10 as f32 / 10.0
    }
}

/// Which screen edge a notch hangs from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

fn v(x: f32, y: f32) -> Vector2 {
    Vector2 { x, y }
}

pub struct Canvas<'a> {
    pub gpu: &'a Gpu,
    pub dc: &'a ID2D1DeviceContext,
    pub pal: Palette,
    /// Seconds since app start (for time-based effects drawn during an animation frame).
    pub time: f64,
}

impl<'a> Canvas<'a> {
    pub fn new(gpu: &'a Gpu, pal: Palette, time: f64) -> Self {
        Self { gpu, dc: &gpu.dc, pal, time }
    }

    pub fn brush(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.gpu.brush.SetColor(&c.d2d()) };
        &self.gpu.brush
    }

    pub fn fill_rect(&self, r: Rect, c: Color) {
        unsafe { self.dc.FillRectangle(&r.d2d(), self.brush(c)) }
    }

    pub fn fill_rrect(&self, r: Rect, rad: f32, c: Color) {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
        unsafe { self.dc.FillRoundedRectangle(&rr, self.brush(c)) }
    }

    pub fn fill_rrect_with(&self, r: Rect, rad: f32, b: &ID2D1Brush) {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
        unsafe { self.dc.FillRoundedRectangle(&rr, b) }
    }

    pub fn stroke_rrect(&self, r: Rect, rad: f32, c: Color, width: f32) {
        let rr = D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: rad, radiusY: rad };
        unsafe { self.dc.DrawRoundedRectangle(&rr, self.brush(c), width, None) }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, rad: f32, c: Color) {
        let e = D2D1_ELLIPSE { point: v(cx, cy), radiusX: rad, radiusY: rad };
        unsafe { self.dc.FillEllipse(&e, self.brush(c)) }
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        unsafe { self.dc.DrawLine(v(x0, y0), v(x1, y1), self.brush(c), width, None) }
    }

    fn format(&self, f: Font) -> Option<IDWriteTextFormat> {
        let key = (f, self.pal.ui_font);
        if let Some(fmt) = self.gpu.formats.borrow().get(&key) {
            return Some(fmt.clone());
        }
        let family = match f.family {
            Family::Ui => self.pal.ui_font,
            Family::Display => "Segoe UI Variable Display",
            Family::Mono => "Cascadia Mono",
            Family::Icons => self.gpu.icon_family,
        };
        unsafe {
            let fmt = self
                .gpu
                .dw
                .CreateTextFormat(
                    &HSTRING::from(family),
                    None,
                    DWRITE_FONT_WEIGHT(f.weight as i32),
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    f.size(),
                    w!(""),
                )
                .ok()?;
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() };
            if let Ok(sign) = self.gpu.dw.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trim, &sign);
            }
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetTextAlignment(match f.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            });
            self.gpu.formats.borrow_mut().insert(key, fmt.clone());
            Some(fmt)
        }
    }

    /// Single line, vertically centred in `r`, clipped and ellipsised to fit.
    pub fn text(&self, s: &str, r: Rect, f: Font, c: Color) {
        if s.is_empty() || c.a <= 0.0 {
            return;
        }
        let Some(fmt) = self.format(f) else { return };
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.dc.DrawText(
                &w,
                &fmt,
                &r.d2d(),
                self.brush(c),
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            )
        }
    }

    /// Natural (unclipped) width and height of a single line.
    pub fn measure(&self, s: &str, f: Font) -> (f32, f32) {
        let Some(fmt) = self.format(f) else { return (0.0, 0.0) };
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let Ok(layout) = self.gpu.dw.CreateTextLayout(&w, &fmt, 10000.0, 1000.0) else { return (0.0, 0.0) };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            (m.widthIncludingTrailingWhitespace, m.height)
        }
    }

    /// A Segoe Fluent Icons glyph centred in `r`.
    pub fn icon(&self, glyph: char, r: Rect, size: f32, c: Color) {
        let mut b = [0u8; 4];
        self.text(glyph.encode_utf8(&mut b), r, Font::icon(size), c);
    }

    /// The island body as a geometry. `notch`: hangs from `edge` with square corners there and concave
    /// "ears" of radius `ear` flaring into the edge; otherwise a plain rounded rect (radius clamped).
    pub fn island_geometry(&self, body: Rect, radius: f32, notch: bool, ear: f32, edge: Edge) -> Option<ID2D1Geometry> {
        unsafe {
            if !notch {
                let r = radius.min(body.w / 2.0).min(body.h / 2.0).max(0.0);
                let rr = D2D1_ROUNDED_RECT { rect: body.d2d(), radiusX: r, radiusY: r };
                return self.gpu.d2f.CreateRoundedRectangleGeometry(&rr).ok().map(|g| g.into());
            }
            // Build as if hanging from the top, in a frame where x runs along the edge, then map.
            let (local, m) = match edge {
                Edge::Top => (body, None),
                Edge::Bottom => (Rect::new(body.x, -body.b(), body.w, body.h), Some(Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: -1.0, m31: 0.0, m32: 0.0 })),
                Edge::Left => (Rect::new(body.y, body.x, body.h, body.w), Some(Matrix3x2 { m11: 0.0, m12: 1.0, m21: 1.0, m22: 0.0, m31: 0.0, m32: 0.0 })),
                Edge::Right => (Rect::new(body.y, -body.r(), body.h, body.w), Some(Matrix3x2 { m11: 0.0, m12: 1.0, m21: -1.0, m22: 0.0, m31: 0.0, m32: 0.0 })),
            };
            let path = self.gpu.d2f.CreatePathGeometry().ok()?;
            let sink = path.Open().ok()?;
            let (x, y, r_, b) = (local.x, local.y, local.r(), local.b());
            let r = radius.min(local.w / 2.0).min(local.h).max(0.0);
            let e = ear.min(local.h / 2.0).max(0.0);
            let arc = |px: f32, py: f32, rad: f32, cw: bool| D2D1_ARC_SEGMENT {
                point: v(px, py),
                size: D2D_SIZE_F { width: rad, height: rad },
                rotationAngle: 0.0,
                sweepDirection: if cw { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
                arcSize: D2D1_ARC_SIZE_SMALL,
            };
            sink.BeginFigure(v(x - e, y), D2D1_FIGURE_BEGIN_FILLED);
            if e > 0.0 {
                sink.AddArc(&arc(x, y + e, e, true));
            }
            sink.AddLine(v(x, b - r));
            if r > 0.0 {
                sink.AddArc(&arc(x + r, b, r, false));
            }
            sink.AddLine(v(r_ - r, b));
            if r > 0.0 {
                sink.AddArc(&arc(r_, b - r, r, false));
            }
            sink.AddLine(v(r_, y + e));
            if e > 0.0 {
                sink.AddArc(&arc(r_ + e, y, e, true));
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close().ok()?;
            let g: ID2D1Geometry = path.into();
            match m {
                None => Some(g),
                Some(m) => self.gpu.d2f.CreateTransformedGeometry(&g, &m).ok().map(|t| t.into()),
            }
        }
    }

    pub fn fill_geometry(&self, g: &ID2D1Geometry, c: Color) {
        unsafe { self.dc.FillGeometry(g, self.brush(c), None) }
    }

    pub fn fill_geometry_with(&self, g: &ID2D1Geometry, b: &ID2D1Brush) {
        unsafe { self.dc.FillGeometry(g, b, None) }
    }

    pub fn stroke_geometry(&self, g: &ID2D1Geometry, c: Color, width: f32) {
        unsafe { self.dc.DrawGeometry(g, self.brush(c), width, None) }
    }

    fn stops(&self, stops: &[(f32, Color)]) -> Option<ID2D1GradientStopCollection> {
        let s: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: c.d2d() }).collect();
        let rt: &ID2D1RenderTarget = self.dc;
        unsafe { rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).ok() }
    }

    pub fn linear(&self, p0: (f32, f32), p1: (f32, f32), stops: &[(f32, Color)]) -> Option<ID2D1Brush> {
        let coll = self.stops(stops)?;
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: v(p0.0, p0.1), endPoint: v(p1.0, p1.1) };
        unsafe { self.dc.CreateLinearGradientBrush(&props, None, &coll).ok().map(|b| b.into()) }
    }

    pub fn radial(&self, center: (f32, f32), rx: f32, ry: f32, stops: &[(f32, Color)]) -> Option<ID2D1Brush> {
        let coll = self.stops(stops)?;
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: v(center.0, center.1),
            gradientOriginOffset: v(0.0, 0.0),
            radiusX: rx,
            radiusY: ry,
        };
        unsafe { self.dc.CreateRadialGradientBrush(&props, None, &coll).ok().map(|b| b.into()) }
    }

    /// Uploads premultiplied BGRA pixels. Keep the result and re-create it when `gpu.generation` changes.
    pub fn bitmap_from_bgra(&self, w: u32, h: u32, bgra: &[u8]) -> Option<ID2D1Bitmap1> {
        if bgra.len() < (w * h * 4) as usize {
            return None;
        }
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        unsafe {
            self.dc
                .CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(bgra.as_ptr() as _), w * 4, &props)
                .ok()
        }
    }

    /// Draws `bmp` scaled to cover `r` (centre crop), with rounded corners.
    pub fn image(&self, bmp: &ID2D1Bitmap1, r: Rect, radius: f32, opacity: f32) {
        unsafe {
            let s = bmp.GetPixelSize();
            let (bw, bh) = (s.width.max(1) as f32, s.height.max(1) as f32);
            let k = (r.w / bw).max(r.h / bh);
            let (dw, dh) = (bw * k, bh * k);
            let (ox, oy) = (r.x + (r.w - dw) / 2.0, r.y + (r.h - dh) / 2.0);
            let bprops = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                extendModeX: D2D1_EXTEND_MODE_CLAMP,
                extendModeY: D2D1_EXTEND_MODE_CLAMP,
                interpolationMode: D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
            };
            let Ok(brush) = self.dc.CreateBitmapBrush(bmp, Some(&bprops), None) else { return };
            // Bitmap pixels are 96-dpi DIPs; map them onto the destination.
            brush.SetTransform(&Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: ox, m32: oy });
            brush.SetOpacity(opacity);
            self.fill_rrect_with(r, radius, &brush.into());
        }
    }

    /// Runs `f` with drawing clipped to `g` and faded by `opacity`.
    pub fn clip(&mut self, g: &ID2D1Geometry, opacity: f32, f: impl FnOnce(&mut Self)) {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 },
            geometricMask: std::mem::ManuallyDrop::new(Some(g.clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe { self.dc.PushLayer(&params, None::<&ID2D1Layer>) };
        f(self);
        unsafe { self.dc.PopLayer() };
        drop(std::mem::ManuallyDrop::into_inner(params.geometricMask));
    }

    /// Replaces the current transform (DIP space). `scale` is about the origin, then translated.
    pub fn set_transform(&self, scale: f32, tx: f32, ty: f32) {
        let m = Matrix3x2 { m11: scale, m12: 0.0, m21: 0.0, m22: scale, m31: tx, m32: ty };
        unsafe { self.dc.SetTransform(&m) }
    }

    pub fn reset_transform(&self) {
        unsafe { self.dc.SetTransform(&Matrix3x2::identity()) }
    }
}
