//! Text the shared `Canvas` does not do: word-wrapped paragraphs (note, event titles) and outlined text
//! (the day clock's Outline style, built from the font's glyph outlines).

use crate::gfx::{Canvas, Color, Rect};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::*;
use windows_numerics::{Matrix3x2, Vector2};

thread_local! {
    static FORMATS: RefCell<HashMap<(u16, u16, &'static str), IDWriteTextFormat>> = RefCell::new(HashMap::new());
}

fn wrap_format(c: &Canvas, size: f32, weight: u16) -> Option<IDWriteTextFormat> {
    let key = ((size * 10.0) as u16, weight, c.pal.ui_font);
    if let Some(f) = FORMATS.with(|m| m.borrow().get(&key).cloned()) {
        return Some(f);
    }
    unsafe {
        let f = c
            .gpu
            .dw
            .CreateTextFormat(&HSTRING::from(c.pal.ui_font), None, DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!(""))
            .ok()?;
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_WORD, ..Default::default() };
        if let Ok(sign) = c.gpu.dw.CreateEllipsisTrimmingSign(&f) {
            let _ = f.SetTrimming(&trim, &sign);
        }
        FORMATS.with(|m| m.borrow_mut().insert(key, f.clone()));
        Some(f)
    }
}

/// Word-wrapped text from the top-left of `r`, clipped (with an ellipsis) to `r`.
pub fn wrapped(c: &Canvas, s: &str, r: Rect, size: f32, weight: u16, col: Color) {
    if s.is_empty() || col.a <= 0.0 {
        return;
    }
    let Some(fmt) = wrap_format(c, size, weight) else { return };
    let w: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        let Ok(layout) = c.gpu.dw.CreateTextLayout(&w, &fmt, r.w.max(1.0), r.h.max(1.0)) else { return };
        c.dc.DrawTextLayout(Vector2 { x: r.x, y: r.y }, &layout, c.brush(col), D2D1_DRAW_TEXT_OPTIONS_CLIP);
    }
}

/// Glyph outlines of a single line in `family` at `size`, with its advance width; the geometry's origin is
/// the left end of the baseline. Returns (geometry, width, ascent).
pub fn outline(c: &Canvas, s: &str, family: &str, weight: u16, size: f32) -> Option<(ID2D1Geometry, f32, f32)> {
    unsafe {
        let mut coll = None;
        c.gpu.dw.GetSystemFontCollection(&mut coll, false).ok()?;
        let coll = coll?;
        let (mut idx, mut exists) = (0u32, BOOL(0));
        coll.FindFamilyName(&HSTRING::from(family), &mut idx, &mut exists).ok()?;
        if !exists.as_bool() {
            coll.FindFamilyName(w!("Segoe UI"), &mut idx, &mut exists).ok()?;
        }
        let font = coll.GetFontFamily(idx).ok()?.GetFirstMatchingFont(DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL).ok()?;
        let face = font.CreateFontFace().ok()?;
        let mut fm = DWRITE_FONT_METRICS::default();
        face.GetMetrics(&mut fm);
        let em = fm.designUnitsPerEm.max(1) as f32;
        let cps: Vec<u32> = s.chars().map(|ch| ch as u32).collect();
        let mut glyphs = vec![0u16; cps.len()];
        face.GetGlyphIndices(cps.as_ptr(), cps.len() as u32, glyphs.as_mut_ptr()).ok()?;
        let mut metrics = vec![DWRITE_GLYPH_METRICS::default(); glyphs.len()];
        face.GetDesignGlyphMetrics(glyphs.as_ptr(), glyphs.len() as u32, metrics.as_mut_ptr(), false).ok()?;
        let advances: Vec<f32> = metrics.iter().map(|m| m.advanceWidth as f32 * size / em).collect();
        let path = c.gpu.d2f.CreatePathGeometry().ok()?;
        let sink = path.Open().ok()?;
        face.GetGlyphRunOutline(size, glyphs.as_ptr(), Some(advances.as_ptr()), None, glyphs.len() as u32, false, false, &sink).ok()?;
        sink.Close().ok()?;
        Some((path.into(), advances.iter().sum(), fm.ascent as f32 * size / em))
    }
}

/// Strokes `g` (from `outline`) with its baseline-left at (x, y).
pub fn stroke_at(c: &Canvas, g: &ID2D1Geometry, x: f32, y: f32, col: Color, width: f32) {
    let m = Matrix3x2 { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, m31: x, m32: y };
    unsafe {
        if let Ok(t) = c.gpu.d2f.CreateTransformedGeometry(g, &m) {
            c.dc.DrawGeometry(&t, c.brush(col), width, None);
        }
    }
}

/// A filled pie/arc ring from angle `a0` sweeping `sweep` (radians, clockwise from 12 o'clock).
pub fn arc(c: &Canvas, cx: f32, cy: f32, rad: f32, a0: f32, sweep: f32, col: Color, width: f32) {
    if sweep.abs() < 1e-3 {
        return;
    }
    let pt = |a: f32| Vector2 { x: cx + rad * a.sin(), y: cy - rad * a.cos() };
    if sweep.abs() >= std::f32::consts::TAU - 1e-3 {
        let e = D2D1_ELLIPSE { point: Vector2 { x: cx, y: cy }, radiusX: rad, radiusY: rad };
        unsafe { c.dc.DrawEllipse(&e, c.brush(col), width, None) };
        return;
    }
    unsafe {
        let Ok(path) = c.gpu.d2f.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        sink.BeginFigure(pt(a0), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: pt(a0 + sweep),
            size: D2D_SIZE_F { width: rad, height: rad },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > std::f32::consts::PI { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_ok() {
            let props = D2D1_STROKE_STYLE_PROPERTIES1 { startCap: D2D1_CAP_STYLE_ROUND, endCap: D2D1_CAP_STYLE_ROUND, ..Default::default() };
            let style: Option<ID2D1StrokeStyle> = c.gpu.d2f.CreateStrokeStyle(&props, None).ok().map(Into::into);
            c.dc.DrawGeometry(&path, c.brush(col), width, style.as_ref());
        }
    }
}

/// Small tile header: icon glyph + title in secondary ink.
pub fn header(c: &Canvas, r: Rect, glyph: char, title: &str, a: f32) {
    let p = c.pal;
    c.icon(glyph, Rect::new(r.x + 12.0, r.y + 10.0, 16.0, 16.0), 13.0, p.fg2.alpha(a));
    c.text(title, Rect::new(r.x + 34.0, r.y + 8.0, r.w - 46.0, 20.0), crate::gfx::Font::ui(12.0).semibold(), p.fg2.alpha(a));
}

/// Readable ink on top of a fill (dark on light colours).
pub fn ink_on(c: Color) -> Color {
    if 0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 0.6 { Color::rgb(0x111111) } else { Color::WHITE }
}
