//! Music tab + the music pill activity. Data comes from `services::media` (`Event::Media`) and
//! `services::audio` (`Event::Volume`); buttons call back into those services.
//!
//! Card: large artwork with the source app's icon as a badge, title (marquee when too long), artist in the
//! album colour or accent, prev / play-pause / next, the progress bar in the chosen style with elapsed and
//! "-remaining" times, a volume slider, the palette button (album colours / plain background) and, with
//! `island.lyrics`, a lyrics drawer (LRCLIB, synced, click a line to seek). Frames run only while the card
//! shows this tab and something moves (playback, marquee, springs); nothing runs when it is closed.

mod look;
mod pill;
mod progress;

use super::{Access, Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Art, Event, MediaState};
use crate::gfx::a11y::Role;
use crate::gfx::anim::{Spring, SpringCfg};
use crate::gfx::controls::{Change, Slider};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::services::visualizer::Vis;
use crate::services::{audio, lyrics, media};
use crate::settings::{MusicBackground, ProgressStyle, Visualizer};
use std::cell::RefCell;
use std::rc::Rc;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Matrix3x2;

const W: f32 = 520.0;
const H: f32 = 172.0;
const ART: f32 = 112.0;
/// Extra height while the lyrics drawer is open.
const LYRICS_H: f32 = 200.0;
const LINE_H: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Prev,
    Play,
    Next,
    Palette,
    Lyrics,
}

/// GPU copy of an `Art`, re-made when the art or the device generation changes.
#[derive(Default)]
struct ArtCache(Option<(u64, u32, ID2D1Bitmap1)>);

impl ArtCache {
    fn get(&mut self, c: &Canvas, art: &Art) -> Option<ID2D1Bitmap1> {
        let fresh = matches!(&self.0, Some((k, g, _)) if *k == art.key && *g == c.gpu.generation);
        if !fresh {
            self.0 = c.bitmap_from_bgra(art.w, art.h, &art.bgra).map(|b| (art.key, c.gpu.generation, b));
        }
        self.0.as_ref().map(|(_, _, b)| b.clone())
    }
}

enum Lyrics {
    Off,
    Loading,
    None,
    Video,
    Ready(Vec<(f64, String)>),
}

/// What the pill shows; a new pill is handed to the island only when this changes.
#[derive(PartialEq)]
struct PillKey {
    art: Option<u64>,
    playing: bool,
    title: Option<String>,
    style: Visualizer,
    col: Option<[u32; 3]>,
}

pub struct Music {
    media: Option<MediaState>,
    pill: Option<PillKey>,
    vol: f32,
    muted: bool,
    art: ArtCache,
    icon: ArtCache,
    /// Cover palette for the current art key.
    pal: Option<(u64, [[u8; 3]; 4])>,
    hover: Option<Hit>,
    visible: bool,
    ready: bool,
    style: ProgressStyle,
    background: MusicBackground,
    visualizer: Visualizer,
    lyrics_on: bool,
    title_in_pill: bool,
    /// Content rect from the last draw, for hit-testing.
    r: Rect,
    progress: progress::Progress,
    volume: Slider,
    vis: Rc<Vis>,
    /// Marquee clock start (reset on a new title) and how far the title overflows (last draw).
    marquee: (f64, f32),
    /// Title and its natural width (measured once per title).
    measured: (String, f32),
    title_key: String,
    song: String,
    lyrics: Lyrics,
    lyrics_key: String,
    drawer: bool,
    scroll: Spring,
    lines: Vec<(Rect, f64)>,
    blur: Option<(u32, ID2D1Effect)>,
    drawer_geom: Option<(u32, Rect, ID2D1Geometry)>,
    last: f64,
}

impl Default for Music {
    fn default() -> Self {
        Self {
            media: None,
            pill: None,
            vol: 0.0,
            muted: false,
            art: ArtCache::default(),
            icon: ArtCache::default(),
            pal: None,
            hover: None,
            visible: false,
            ready: false,
            style: ProgressStyle::Wave,
            background: MusicBackground::AlbumColours,
            visualizer: Visualizer::Pixels,
            lyrics_on: false,
            title_in_pill: false,
            r: Rect::new(0.0, 0.0, W, H),
            progress: progress::Progress::new(crate::i18n::t("music.position")),
            volume: Slider::new(crate::i18n::t("hud.volume"), 0.0),
            vis: Rc::default(),
            marquee: (0.0, 0.0),
            measured: (String::new(), 0.0),
            title_key: String::new(),
            song: String::new(),
            lyrics: Lyrics::Off,
            lyrics_key: String::new(),
            drawer: false,
            scroll: Spring::new(0.0, 0.002),
            lines: Vec::new(),
            blur: None,
            drawer_geom: None,
            last: 0.0,
        }
    }
}

impl Music {
    /// Button rects (the lyrics button only with `island.lyrics`).
    fn buttons(&self) -> impl Iterator<Item = (Hit, Rect)> + use<> {
        let r = self.r;
        let cy = r.y + 4.0 + ART / 2.0;
        let lyrics = self.lyrics_on;
        [
            (Hit::Next, Rect::new(r.r() - 20.0 - 44.0, cy - 22.0, 44.0, 44.0)),
            (Hit::Play, Rect::new(r.r() - 20.0 - 44.0 - 60.0, cy - 26.0, 52.0, 52.0)),
            (Hit::Prev, Rect::new(r.r() - 20.0 - 44.0 - 60.0 - 52.0, cy - 22.0, 44.0, 44.0)),
            (Hit::Palette, Rect::new(r.r() - 20.0 - 30.0, r.y, 30.0, 30.0)),
            (Hit::Lyrics, Rect::new(r.r() - 20.0 - 64.0, r.y, 30.0, 30.0)),
        ]
        .into_iter()
        .filter(move |(h, _)| *h != Hit::Lyrics || lyrics)
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.buttons().find(|(_, r)| r.contains(x, y)).map(|(h, _)| h)
    }

    fn read_settings(&mut self, ctx: &Ctx) {
        let s = ctx.settings();
        self.style = s.appearance.progress_style;
        self.background = s.appearance.music_background;
        self.visualizer = s.appearance.visualizer;
        self.title_in_pill = s.island.title_in_pill;
        self.lyrics_on = s.island.lyrics;
        if !self.lyrics_on {
            self.drawer = false;
        }
    }

    /// Album colour for text, bars and progress, when the album-colour look is on.
    fn album(&self) -> Option<Color> {
        (self.background == MusicBackground::AlbumColours).then(|| self.pal.as_ref().map(|(_, p)| look::vivid(p))).flatten()
    }

    fn update_pill(&mut self, ctx: &mut Ctx) {
        let Some(m) = &self.media else {
            if self.pill.take().is_some() {
                self.vis.stop();
                ctx.island.clear_activity("music");
            }
            return;
        };
        let col = self.album();
        let key = PillKey {
            art: m.art.as_ref().map(|a| a.key),
            playing: m.playing,
            title: (self.title_in_pill && !m.title.is_empty()).then(|| m.title.clone()),
            style: self.visualizer,
            col: col.map(|c| [c.r.to_bits(), c.g.to_bits(), c.b.to_bits()]),
        };
        if self.pill.as_ref() == Some(&key) {
            return;
        }
        let p = pill::MusicPill {
            art: m.art.clone(),
            playing: m.playing,
            title: key.title.clone(),
            style: self.visualizer,
            col,
            vis: self.vis.clone(),
            cache: RefCell::default(),
        };
        self.pill = Some(key);
        ctx.island.set_activity("music", Box::new(p));
    }

    /// Asks LRCLIB once per song, only while the drawer is open.
    fn want_lyrics(&mut self, ctx: &Ctx) {
        if !self.drawer || self.lyrics_key == self.song {
            return;
        }
        self.lyrics_key = self.song.clone();
        let Some(m) = &self.media else {
            self.lyrics = Lyrics::None;
            return;
        };
        self.lyrics = if m.title.is_empty() {
            Lyrics::None
        } else if lyrics::is_video(&m.title) {
            Lyrics::Video
        } else {
            lyrics::fetch(ctx.sender.clone(), self.song.clone(), m.title.clone(), m.artist.clone(), m.duration);
            Lyrics::Loading
        };
    }

    fn seek(&mut self, frac: f32) {
        if let Some(m) = &mut self.media
            && m.duration > 0.0
        {
            let to = frac.clamp(0.0, 1.0) as f64 * m.duration;
            media::control(media::Cmd::Seek(to));
            // Optimistic: show the new position right away.
            m.position = to;
            m.sampled = std::time::Instant::now();
        }
    }

    fn seek_to(&mut self, sec: f64) {
        if let Some(d) = self.media.as_ref().map(|m| m.duration).filter(|d| *d > 0.0) {
            self.seek((sec / d) as f32);
        }
    }

    fn drawer_rect(&self) -> Rect {
        Rect::new(self.r.x + 12.0, self.r.y + H, W - 24.0, LYRICS_H - 12.0)
    }

    fn playing(&self) -> bool {
        self.media.as_ref().is_some_and(|m| m.playing)
    }

    fn draw_lyrics(&mut self, c: &mut Canvas, a: f32, col: Color, dt: f32) {
        let d = self.drawer_rect();
        let generation = c.gpu.generation;
        if self.drawer_geom.as_ref().is_none_or(|(g, r, _)| *g != generation || *r != d) {
            let rect = D2D_RECT_F { left: d.x, top: d.y, right: d.r(), bottom: d.b() };
            self.drawer_geom = unsafe { c.gpu.d2f.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect, radiusX: 8.0, radiusY: 8.0 }) }
                .ok()
                .map(|g| (generation, d, g.into()));
        }
        let Some((_, _, geom)) = self.drawer_geom.clone() else { return };
        let art = self.media.as_ref().and_then(|m| m.art.clone()).and_then(|art| self.art.get(c, &art));
        let blur = art.as_ref().and_then(|bmp| self.blurred(c, bmp));
        let pos = self.media.as_ref().map(|m| m.position_now()).unwrap_or(0.0);
        let p = c.pal;
        let lines = &mut self.lines;
        lines.clear();
        let scroll = &mut self.scroll;
        let lyr = &self.lyrics;
        c.clip(&geom, a, |c| {
            // Blurred cover behind, under a scrim so lines stay readable.
            if let (Some((fx, (bw, bh))), false) = (&blur, p.oled) {
                unsafe {
                    let mut m = Matrix3x2::default();
                    c.dc.GetTransform(&mut m);
                    let k = (d.w / bw).max(d.h / bh);
                    let (ox, oy) = (d.x + (d.w - bw * k) / 2.0, d.y + (d.h - bh * k) / 2.0);
                    let local = Matrix3x2 { m11: k, m12: 0.0, m21: 0.0, m22: k, m31: ox, m32: oy };
                    c.dc.SetTransform(&(local * m));
                    if let Ok(img) = fx.GetOutput() {
                        c.dc.DrawImage(&img, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
                    }
                    c.dc.SetTransform(&m);
                }
                c.fill_rect(d, if p.light { Color::WHITE } else { Color::BLACK }.alpha(0.45));
            } else if !p.oled {
                c.fill_rect(d, p.control);
            } else {
                c.stroke_rrect(d.inset(0.5, 0.5), 8.0, p.hairline, 1.0);
            }
            let msg = match lyr {
                Lyrics::Off | Lyrics::Loading => Some("music.lyrics_loading"),
                Lyrics::None => Some("music.lyrics_none"),
                Lyrics::Video => Some("music.lyrics_video"),
                Lyrics::Ready(_) => None,
            };
            if let Some(k) = msg {
                c.text(crate::i18n::t(k), d, Font::ui(13.0).center(), p.fg2);
                return;
            }
            let Lyrics::Ready(ls) = lyr else { return };
            let cur = lyrics::current_line(ls, pos);
            scroll.set(cur.map(|i| i as f32).unwrap_or(-1.0));
            scroll.step(dt, SpringCfg::SMOOTH);
            let first = (scroll.value - d.h / LINE_H).floor().max(0.0) as usize;
            for (i, (t, text)) in ls.iter().enumerate().skip(first) {
                let y = d.cy() + (i as f32 - scroll.value) * LINE_H - LINE_H / 2.0;
                if y > d.b() {
                    break;
                }
                let lr = Rect::new(d.x + 16.0, y, d.w - 32.0, LINE_H);
                let dist = (i as f32 - scroll.value).abs();
                if Some(i) == cur {
                    c.text(text, lr, Font::ui(18.0).semibold().center(), col);
                } else {
                    c.text(text, lr, Font::ui(14.0).center(), p.fg2.alpha((1.0 - dist * 0.18).clamp(0.25, 1.0)));
                }
                lines.push((lr, *t));
            }
        });
    }

    /// Gaussian blur of the cover (cached effect per device); returns it with the bitmap's DIP size.
    fn blurred(&mut self, c: &Canvas, bmp: &ID2D1Bitmap1) -> Option<(ID2D1Effect, (f32, f32))> {
        let generation = c.gpu.generation;
        if self.blur.as_ref().is_none_or(|(g, _)| *g != generation) {
            self.blur = unsafe {
                c.dc.CreateEffect(&CLSID_D2D1GaussianBlur).ok().inspect(|fx| {
                    let _ = fx.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &18.0f32.to_le_bytes());
                    let _ = fx.SetValue(D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32, D2D1_PROPERTY_TYPE_ENUM, &(D2D1_BORDER_MODE_HARD.0 as u32).to_le_bytes());
                })
            }
            .map(|fx| (generation, fx));
        }
        let (_, fx) = self.blur.as_ref()?;
        unsafe {
            fx.SetInput(0, bmp, true);
            let s = bmp.GetSize();
            Some((fx.clone(), (s.width.max(1.0), s.height.max(1.0))))
        }
    }
}

impl Tab for Music {
    fn id(&self) -> &'static str {
        "music"
    }
    fn icon(&self) -> char {
        '\u{E8D6}'
    }
    fn title(&self) -> &'static str {
        "tab.music"
    }
    fn size(&self) -> (f32, f32) {
        (W, if self.drawer { H + LYRICS_H } else { H })
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if !self.ready {
            self.ready = true;
            self.read_settings(ctx);
        }
        match ev {
            Event::Media(m) => {
                self.media = m.clone();
                if let Some(m) = m {
                    let art = m.art.as_ref().map(|a| a.key);
                    if art != self.pal.as_ref().map(|p| p.0) {
                        self.pal = m.art.as_ref().map(|a| (a.key, look::palette(&a.bgra)));
                    }
                    let title_key = format!("{}|{}", m.app, m.title);
                    if title_key != self.title_key {
                        self.title_key = title_key;
                        self.marquee.0 = crate::gfx::clock();
                    }
                    self.song = format!("{}|{}|{}", m.app, m.title, m.artist);
                }
                self.update_pill(ctx);
                self.want_lyrics(ctx);
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::Volume { level, muted, .. } => {
                (self.vol, self.muted) = (*level, *muted);
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::Custom(lyrics::EVENT, v) if v.get("key").and_then(|k| k.as_str()) == Some(self.lyrics_key.as_str()) => {
                let lines: Vec<(f64, String)> = serde_json::from_value(v.get("lines").cloned().unwrap_or_default()).unwrap_or_default();
                self.lyrics = if lines.is_empty() { Lyrics::None } else { Lyrics::Ready(lines) };
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "appearance") || crate::settings::touched(p, "island") => {
                let drawer = self.drawer;
                self.read_settings(ctx);
                self.update_pill(ctx);
                if self.visible || drawer != self.drawer {
                    ctx.request_frame();
                }
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.read_settings(ctx);
            self.marquee.0 = crate::gfx::clock();
            self.want_lyrics(ctx);
        } else {
            self.hover = None;
            self.last = 0.0;
        }
    }

    fn animating(&self) -> bool {
        self.visible
            && (self.playing()
                || self.marquee.1 > 0.5
                || self.progress.animating()
                || self.volume.animating()
                || (self.drawer && !self.scroll.settled()))
    }

    fn access(&self) -> Option<Access> {
        if self.progress.slider.hovered() || self.progress.slider.dragging() {
            let d = self.media.as_ref().map(|m| m.duration).unwrap_or(0.0);
            Some(Access { name: self.progress.slider.name.clone(), role: Role::Slider, value: Some(look::fmt_time(self.progress.slider.value as f64 * d)) })
        } else if self.volume.hovered() || self.volume.dragging() {
            Some(self.volume.access())
        } else {
            let (key, on) = match self.hover? {
                Hit::Palette => ("music.palette", self.background == MusicBackground::AlbumColours),
                Hit::Lyrics => ("music.lyrics", self.drawer),
                _ => return None,
            };
            Some(Access { name: crate::i18n::t(key).into(), role: Role::Toggle, value: Some(if on { "on" } else { "off" }.into()) })
        }
    }

    fn draw_backdrop(&mut self, c: &mut Canvas, card: Rect, alpha: f32) {
        if self.background != MusicBackground::AlbumColours || c.pal.oled || c.pal.light || self.media.is_none() {
            return;
        }
        let Some((_, pal)) = self.pal else { return };
        // Soft streaks of the cover's palette: wide, flat glows at different places.
        let streaks: [(f32, f32, f32, f32, f32); 4] = [(0.12, 0.35, 0.65, 0.48, 0.50), (0.72, 0.12, 0.55, 0.35, 0.35), (0.42, 0.92, 0.75, 0.45, 0.32), (0.98, 0.68, 0.40, 0.64, 0.28)];
        for (i, (x, y, rx, ry, a)) in streaks.into_iter().enumerate() {
            let col = look::color(pal[i]);
            let (cx, cy) = (card.x + card.w * x, card.y + card.h * y);
            if let Some(b) = c.radial((cx, cy), card.w * rx, card.h * ry, &[(0.0, col.alpha(a * alpha)), (1.0, col.alpha(0.0))]) {
                c.fill_rrect_with(card, 0.0, &b);
            }
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let dt = if self.last <= 0.0 { 0.0 } else { (c.time - self.last).clamp(0.0, 0.05) as f32 };
        self.last = c.time;
        let p = c.pal;
        let m = self.media.clone();
        let playing = m.as_ref().is_some_and(|m| m.playing);
        let album = if p.light || p.oled { None } else { self.album() };
        let col = album.unwrap_or(if p.accent == Color::WHITE { p.fg } else { p.accent });

        // Artwork (or a placeholder tile) with the source app's badge.
        let art_r = Rect::new(r.x + 20.0, r.y + 4.0, ART, ART);
        match m.as_ref().and_then(|m| m.art.clone()).and_then(|art| self.art.get(c, &art)) {
            Some(bmp) => c.image(&bmp, art_r, 16.0, a),
            None => {
                c.fill_rrect(art_r, 16.0, p.control.alpha(a));
                if p.oled {
                    c.stroke_rrect(art_r, 16.0, p.hairline.alpha(a), 1.0);
                }
                c.icon('\u{E8D6}', art_r, 36.0, p.fg3.alpha(a));
            }
        }
        if let Some(icon) = m.as_ref().and_then(|m| m.icon.clone()).and_then(|i| self.icon.get(c, &i)) {
            let br = Rect::new(art_r.r() - 24.0, art_r.b() - 24.0, 32.0, 32.0);
            c.fill_rrect(br, 9.0, if p.light { Color::WHITE } else { Color::rgb(0x1c1c1c) }.alpha(a));
            c.stroke_rrect(br.inset(0.5, 0.5), 8.5, p.hairline.alpha(a), 1.0);
            c.image(&icon, br.inset(5.0, 5.0), 3.0, a);
        }

        // Title (marquee when too long) / artist.
        let tx = art_r.r() + 16.0;
        let tw = self.buttons().find(|(h, _)| *h == Hit::Prev).map(|(_, b)| b.x).unwrap_or(r.r()) - 10.0 - tx;
        let (title, artist) = match &m {
            Some(m) if !m.title.is_empty() => (m.title.as_str(), if m.artist.is_empty() { crate::i18n::t("music.unknown_artist") } else { m.artist.as_str() }),
            _ => (crate::i18n::t("music.nothing"), crate::i18n::t("music.nothing_sub")),
        };
        let tf = Font::ui(17.0).semibold();
        let title_r = Rect::new(tx, r.y + 34.0, tw, 26.0);
        if self.measured.0 != title {
            self.measured = (title.to_string(), c.measure(title, tf).0);
        }
        let over = self.measured.1 - tw;
        self.marquee.1 = over.max(0.0);
        if over > 0.5 {
            let off = look::marquee(crate::gfx::clock() - self.marquee.0, over);
            let clip = D2D_RECT_F { left: title_r.x, top: title_r.y - 4.0, right: title_r.r(), bottom: title_r.b() + 4.0 };
            unsafe { c.dc.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
            c.text(title, Rect::new(tx - off, title_r.y, tw + over + 8.0, title_r.h), tf, p.fg.alpha(a));
            unsafe { c.dc.PopAxisAlignedClip() };
        } else {
            c.text(title, title_r, tf, p.fg.alpha(a));
        }
        let artist_col = if album.is_some() || p.accent != Color::WHITE { col } else { p.fg2 };
        c.text(artist, Rect::new(tx, r.y + 60.0, tw, 22.0), Font::ui(14.0), artist_col.alpha(a));

        // Buttons.
        let enabled = m.is_some();
        for (hit, br) in self.buttons() {
            let (glyph, size, on) = match hit {
                Hit::Prev => ('\u{E892}', 20.0, enabled && m.as_ref().is_some_and(|m| m.can_prev)),
                Hit::Play => (if playing { '\u{E769}' } else { '\u{E768}' }, 26.0, enabled),
                Hit::Next => ('\u{E893}', 20.0, enabled && m.as_ref().is_some_and(|m| m.can_next)),
                Hit::Palette => ('\u{E790}', 14.0, true),
                Hit::Lyrics => ('\u{E8E4}', 14.0, true),
            };
            let small = matches!(hit, Hit::Palette | Hit::Lyrics);
            let pressed = (hit == Hit::Palette && self.background == MusicBackground::AlbumColours) || (hit == Hit::Lyrics && self.drawer);
            if (self.hover == Some(hit) && on) || (small && pressed) {
                let radius = if small { 8.0 } else { br.w / 2.0 };
                if p.oled {
                    c.stroke_rrect(br.inset(0.5, 0.5), radius, p.hairline.alpha(a), 1.0);
                } else {
                    c.fill_rrect(br, radius, p.control.alpha(a * if self.hover == Some(hit) { 1.4 } else { 1.0 }));
                }
            } else if small {
                c.stroke_rrect(br.inset(0.5, 0.5), 8.0, p.hairline.alpha(a), 1.0);
            }
            c.icon(glyph, br, size, if on { p.fg } else { p.fg3 }.alpha(a));
        }

        // Progress.
        let (pos, dur) = m.as_ref().map(|m| (m.position_now(), m.duration)).unwrap_or((0.0, 0.0));
        let frac = if dur > 0.0 { (pos / dur) as f32 } else { 0.0 };
        let seed = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.song.hash(&mut h);
            h.finish()
        };
        let bar = Rect::new(r.x + 20.0, r.y + 124.0, W - 40.0, 16.0);
        self.progress.draw(c, bar, self.style, frac, playing, seed, dur, col, a);
        let shown = if self.progress.slider.dragging() { self.progress.slider.value as f64 * dur } else { pos };
        let tf = Font::mono(11.5);
        c.text(&look::fmt_time(shown), Rect::new(bar.x, r.y + 150.0, 70.0, 20.0), tf, p.fg2.alpha(a));
        c.text(&format!("-{}", look::fmt_time(dur - shown)), Rect::new(bar.r() - 70.0, r.y + 150.0, 70.0, 20.0), tf.right(), p.fg2.alpha(a));

        // Volume: icon + shared slider, centred under the bar.
        let lvl = if self.muted { 0.0 } else { self.vol };
        c.icon(crate::huds::volume::glyph(self.vol, self.muted), Rect::new(r.cx() - 112.0, r.y + 150.0, 24.0, 20.0), 14.0, p.fg2.alpha(a));
        if !self.volume.dragging() {
            self.volume.value = lvl;
        }
        self.volume.draw(c, Rect::new(r.cx() - 80.0, r.y + 158.0, 180.0, 4.0), a);

        if self.drawer {
            self.draw_lyrics(c, a, col, dt);
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        // Sliders first: a drag keeps them until release, wherever the pointer goes.
        if !self.volume.dragging() {
            match self.progress.slider.pointer(p) {
                Change::Commit(v) => {
                    self.seek(v);
                    redraw = true;
                }
                ch => redraw |= ch.redraw(),
            }
        }
        if !self.progress.slider.dragging() {
            match self.volume.pointer(p) {
                Change::Value(v) | Change::Commit(v) => {
                    audio::send(audio::Cmd::Set(v));
                    (self.vol, self.muted) = (v, false);
                    redraw = true;
                }
                ch => redraw |= ch.redraw(),
            }
        }
        if self.progress.slider.dragging() || self.volume.dragging() {
            return true;
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        if p.kind == PointerKind::Up {
            match hit {
                Some(Hit::Prev) => media::control(media::Cmd::Prev),
                Some(Hit::Play) => media::control(media::Cmd::PlayPause),
                Some(Hit::Next) => media::control(media::Cmd::Next),
                Some(Hit::Palette) => {
                    let next = if self.background == MusicBackground::AlbumColours { MusicBackground::Plain } else { MusicBackground::AlbumColours };
                    ctx.update_settings("appearance.music_background", |s| s.appearance.music_background = next);
                }
                Some(Hit::Lyrics) => {
                    self.drawer = !self.drawer;
                    self.want_lyrics(ctx);
                    redraw = true;
                }
                None if self.drawer => {
                    if let Some(t) = self.lines.iter().find(|(lr, _)| lr.contains(p.x, p.y)).map(|(_, t)| *t) {
                        self.seek_to(t);
                        redraw = true;
                    }
                }
                None => {}
            }
        }
        redraw
    }

    fn wheel(&mut self, _ctx: &mut Ctx, d: f32) -> bool {
        if self.progress.slider.hovered() {
            let dur = self.media.as_ref().map(|m| m.duration).unwrap_or(0.0);
            if dur > 0.0 {
                self.progress.slider.step = (5.0 / dur) as f32;
                if let Change::Commit(v) = self.progress.slider.wheel(d) {
                    self.seek(v);
                }
            }
            return true;
        }
        if self.volume.hovered() {
            if let Change::Commit(v) = self.volume.wheel(d) {
                audio::send(audio::Cmd::Set(v));
                (self.vol, self.muted) = (v, false);
            }
            return true;
        }
        false
    }
}

impl Drop for Music {
    fn drop(&mut self) {
        self.vis.stop();
    }
}
