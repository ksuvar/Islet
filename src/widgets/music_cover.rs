//! Music cover (the playing song's artwork filling the tile) and Spinning record (a vinyl with the artwork
//! as its label, turning at 33⅓ rpm while music plays). Both follow `Event::Media` from the media service;
//! a click toggles play / pause. The record animates only while playing and visible.

use super::Widget;
use super::kit::PAD;
use crate::app::Ctx;
use crate::event::{Event, MediaState};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Pointer, PointerKind};
use crate::services::media;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;
use windows_numerics::{Matrix3x2, Vector2};

/// 33⅓ rpm in degrees per second.
const DEG_PER_S: f64 = 200.0;

pub struct Cover {
    record: bool,
    media: Option<MediaState>,
    /// (art key, gpu generation, bitmap).
    bmp: Option<(u64, u32, ID2D1Bitmap1)>,
    visible: bool,
    hover: bool,
    angle: f64,
    last_t: Option<f64>,
}

impl Cover {
    pub fn new(record: bool) -> Self {
        Self { record, media: None, bmp: None, visible: false, hover: false, angle: 0.0, last_t: None }
    }

    fn playing(&self) -> bool {
        self.media.as_ref().is_some_and(|m| m.playing)
    }

    fn art(&mut self, c: &Canvas) -> Option<ID2D1Bitmap1> {
        let art = self.media.as_ref()?.art.as_ref()?;
        let generation = c.gpu.generation;
        if !matches!(&self.bmp, Some((k, g, _)) if *k == art.key && *g == generation) {
            self.bmp = c.bitmap_from_bgra(art.w, art.h, &art.bgra).map(|b| (art.key, generation, b));
        }
        self.bmp.as_ref().map(|(_, _, b)| b.clone())
    }

    fn draw_cover(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let Some(bmp) = self.art(c) else {
            c.fill_rrect(r, 8.0, c.pal.control.alpha(alpha));
            c.icon('\u{E8D6}', Rect::new(r.x, r.y, r.w, r.h - 20.0), 28.0, c.pal.fg3.alpha(alpha));
            let s = self.media.as_ref().map_or(t("wb.music.none"), |m| m.title.as_str());
            c.text(s, Rect::new(r.x + PAD, r.b() - 30.0, r.w - 2.0 * PAD, 18.0), Font::ui(12.0).center(), c.pal.fg2.alpha(alpha));
            return;
        };
        c.image(&bmp, r, 8.0, alpha);
        if self.hover {
            // Title over a soft shade, and the play state in the middle.
            if let Some(br) = c.linear((r.x, r.y), (r.x, r.b()), &[(0.0, Color::BLACK.alpha(0.15 * alpha)), (1.0, Color::BLACK.alpha(0.7 * alpha))]) {
                c.fill_rrect_with(r, 8.0, &br);
            }
            let glyph = if self.playing() { '\u{E769}' } else { '\u{E768}' };
            c.icon(glyph, Rect::new(r.x, r.y, r.w, r.h - 24.0), 26.0, Color::WHITE.alpha(alpha));
            if let Some(m) = &self.media {
                c.text(&m.title, Rect::new(r.x + PAD, r.b() - 30.0, r.w - 2.0 * PAD, 18.0), Font::ui(12.0).semibold(), Color::WHITE.alpha(alpha));
            }
        }
    }

    fn draw_record(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        // Advance the spin by real time, only while playing.
        if self.playing() && let Some(t0) = self.last_t {
            self.angle = (self.angle + (c.time - t0).clamp(0.0, 0.25) * DEG_PER_S) % 360.0;
        }
        self.last_t = self.playing().then_some(c.time);
        let d = r.h - 2.0 * PAD;
        let disc = Rect::new(r.x + PAD, r.y + PAD, d, d);
        let (cx, cy, rad) = (disc.cx(), disc.cy(), d / 2.0);
        c.fill_circle(cx, cy, rad, Color::rgb(0x111111).alpha(alpha));
        c.stroke_rrect(disc, rad, c.pal.hairline.alpha(alpha), 1.0);
        for i in 1..6 {
            let gr = rad * (0.48 + 0.09 * i as f32);
            c.stroke_rrect(disc.center_square(gr * 2.0), gr, Color::WHITE.alpha(0.06 * alpha), 0.8);
        }
        let label = disc.center_square(d * 0.42);
        let mut old = Matrix3x2::identity();
        unsafe { c.dc.GetTransform(&mut old) };
        let spin = Matrix3x2::rotation_around(self.angle as f32, Vector2 { x: cx, y: cy }) * old;
        unsafe { c.dc.SetTransform(&spin) };
        match self.art(c) {
            Some(b) => c.image(&b, label, label.w / 2.0, alpha),
            None => c.fill_circle(cx, cy, label.w / 2.0, c.pal.accent.alpha(alpha)),
        }
        // A sheen that turns with the disc shows the motion even on flat artwork.
        c.line(cx - rad * 0.9, cy, cx - rad * 0.55, cy, 2.0, Color::WHITE.alpha(0.12 * alpha));
        unsafe { c.dc.SetTransform(&old) };
        c.fill_circle(cx, cy, 2.5, Color::rgb(0x111111).alpha(alpha));
        let tx = disc.r() + PAD;
        let tw = r.r() - PAD - tx;
        let (title, artist) = self.media.as_ref().map_or((t("wb.music.none"), ""), |m| (m.title.as_str(), m.artist.as_str()));
        c.text(title, Rect::new(tx, r.cy() - 20.0, tw, 20.0), Font::ui(13.0).semibold(), c.pal.fg.alpha(alpha));
        c.text(artist, Rect::new(tx, r.cy(), tw, 18.0), Font::ui(12.0), c.pal.accent.alpha(alpha));
        let glyph = if self.playing() { '\u{E769}' } else { '\u{E768}' };
        c.icon(glyph, Rect::new(tx - 4.0, r.cy() + 20.0, 24.0, 24.0), 14.0, if self.hover { c.pal.fg } else { c.pal.fg2 }.alpha(alpha));
    }
}

impl Widget for Cover {
    fn id(&self) -> &'static str {
        if self.record { "spinning_record" } else { "music_cover" }
    }
    fn name(&self) -> &'static str {
        if self.record { "wb.spinning_record" } else { "wb.music_cover" }
    }
    fn size(&self) -> (f32, f32) {
        if self.record { (260.0, 120.0) } else { (120.0, 120.0) }
    }

    fn shown(&mut self, _ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        self.last_t = None;
        if !visible {
            self.bmp = None;
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Media(m) = ev {
            let redraw = match (&self.media, m) {
                (Some(a), Some(b)) => a.title != b.title || a.playing != b.playing || a.art.as_ref().map(|x| x.key) != b.art.as_ref().map(|x| x.key),
                (None, None) => false,
                _ => true,
            };
            self.media = m.clone();
            if redraw && self.visible {
                ctx.request_frame();
            }
        }
    }

    fn pointer(&mut self, _ctx: &mut Ctx, p: Pointer) -> bool {
        let hover = p.kind != PointerKind::Leave;
        let changed = hover != self.hover;
        self.hover = hover;
        if p.kind == PointerKind::Down && self.media.is_some() {
            media::control(media::Cmd::PlayPause);
        }
        changed
    }

    fn animating(&self) -> bool {
        self.record && self.visible && self.playing()
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        if self.record { self.draw_record(c, r, alpha) } else { self.draw_cover(c, r, alpha) }
    }
}

