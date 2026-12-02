//! Web tab: pinned sites (`panels.web_sites`, entries "url" or "url|title") as cards tinted with their
//! favicon's colour, and a dashed "Add a site" card. A card opens the site in the floating browser
//! (`browser.rs`), which only exists while it is open; its "+ Add site" pins the page it shows. Right
//! click a card: open in the default browser, rename, remove. Favicons are cached as PNG files and
//! decoded only while the tab is visible. Extensions (`panels.web_extensions`, see `ext.rs`) load into the
//! browser's own profile (`%APPDATA%\Islet\WebTab`). Off in safe mode.

mod browser;
mod ext;

use super::panel_kit::Bitmaps;
use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Art, Event, Notice, Sender};
use crate::gfx::controls::{Change, TextInput};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::{Settings, touched};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::*;

const W: f32 = 520.0;
const PAD: f32 = 20.0;
const GAP: f32 = 8.0;
const TOP: f32 = 8.0;
const CARD_H: f32 = 52.0;
const COLS: usize = 3;
const ROWS: usize = 2;
const FOOT: f32 = 40.0;
const H: f32 = TOP + ROWS as f32 * (CARD_H + GAP) + FOOT;
/// Address-field searches.
const SEARCH: &str = "https://www.bing.com/search?q=";

/// "https://music.youtube.com/x" -> "music.youtube.com".
fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let h = rest.split(['/', '?', '#']).next().unwrap_or_default();
    h.rsplit_once('@').map_or(h, |(_, h)| h)
}

/// Card title when none was saved: factual names for the default sites, else the host without "www.".
fn label(url: &str) -> String {
    match host(url).trim_start_matches("www.") {
        "music.youtube.com" => "YouTube Music".into(),
        "youtube.com" | "m.youtube.com" => "YouTube".into(),
        "open.spotify.com" => "Spotify".into(),
        h => h.into(),
    }
}

/// What the user typed as a site, or `None` if it is not an http(s) address.
fn normalize(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return None;
    }
    let url = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let (scheme, _) = url.split_once("://")?;
    let h = host(&url);
    let ok = matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") && !h.is_empty()
        && !h.starts_with(['.', '-', ':'])
        && h.len() <= 253
        && h.chars().all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
    ok.then_some(url)
}

/// Address field: an address goes there, anything else is searched. `None` = refuse (other schemes).
fn resolve(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let addressy = !s.contains(char::is_whitespace) && (s.contains("://") || s.contains('.') || s.starts_with("localhost"));
    if addressy {
        if let Some(u) = normalize(s) {
            return Some(u);
        }
        if s.contains("://") {
            return None;
        }
    }
    let q: String = s
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    Some(format!("{SEARCH}{q}"))
}

/// A settings entry: (url, saved title).
fn split(entry: &str) -> (&str, Option<&str>) {
    match entry.split_once('|') {
        Some((u, t)) if !t.trim().is_empty() => (u.trim(), Some(t.trim())),
        Some((u, _)) => (u.trim(), None),
        None => (entry.trim(), None),
    }
}

fn join(url: &str, title: &str) -> String {
    let title = title.replace('|', " ");
    let title = title.trim();
    if title.is_empty() { url.to_string() } else { format!("{url}|{title}") }
}

fn same_url(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

/// Card tint from favicon pixels (premultiplied BGRA): the average of the colourful, visible pixels,
/// else of all visible ones; `None` for an empty or fully transparent icon.
fn tint(bgra: &[u8]) -> Option<Color> {
    let (mut sum, mut n, mut all, mut na) = ([0f32; 3], 0f32, [0f32; 3], 0f32);
    for p in bgra.as_chunks::<4>().0 {
        let a = p[3] as f32 / 255.0;
        if a < 0.5 {
            continue;
        }
        let (r, g, b) = (p[2] as f32 / 255.0 / a, p[1] as f32 / 255.0 / a, p[0] as f32 / 255.0 / a);
        let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
        all = [all[0] + r, all[1] + g, all[2] + b];
        na += 1.0;
        if mx - mn > 0.25 && mx > 0.2 {
            sum = [sum[0] + r, sum[1] + g, sum[2] + b];
            n += 1.0;
        }
    }
    let (s, k) = if n >= 4.0 { (sum, n) } else { (all, na) };
    (k > 0.0).then(|| Color::rgba((s[0] / k).min(1.0), (s[1] / k).min(1.0), (s[2] / k).min(1.0), 1.0))
}

/// Decodes a cached favicon at most 64 px wide.
fn decode_icon(path: &std::path::Path) -> Option<Art> {
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    if !path.exists() {
        return None;
    }
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let dec = wic.CreateDecoderFromFilename(&windows::core::HSTRING::from(path.as_os_str()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let k = (64.0 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let scaler = wic.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut bgra = vec![0u8; (tw * th * 4) as usize];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut bgra).ok()?;
        Some(crate::services::notifications::art(tw, th, bgra))
    }
}

/// Store ids being downloaded this session (never twice at once).
static FETCHING: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Downloads store extension `id` on a short-lived thread; `web.ext` (ok) / `web.ext_failed` report back.
fn fetch_later(id: &str, sender: &Sender) {
    {
        let mut g = FETCHING.lock().unwrap_or_else(|e| e.into_inner());
        if !g.get_or_insert_with(HashSet::new).insert(id.to_string()) {
            return;
        }
    }
    let (id, sender) = (id.to_string(), sender.clone());
    let _ = std::thread::Builder::new().name("web-ext".into()).spawn(move || {
        let r = ext::fetch(&id);
        if let Some(s) = FETCHING.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            s.remove(&id);
        }
        match r {
            Ok(_) => sender.send(Event::Custom("web.ext", serde_json::Value::String(id))),
            Err(e) => {
                crate::log_warn!("web: extension {id} not fetched: {e}");
                sender.send(Event::Custom("web.ext_failed", serde_json::Value::String(id)));
            }
        }
    });
}

// ---- the tab -------------------------------------------------------------------------------------------

struct Site {
    url: String,
    title: String,
    host: String,
    icon: Option<Arc<Art>>,
    tint: Option<Color>,
}

#[derive(Default)]
pub struct Web {
    visible: bool,
    safe: bool,
    raw: Vec<String>,
    exts: Vec<String>,
    sites: Vec<Site>,
    /// First visible slot (a multiple of COLS); slot `sites.len()` is the "Add a site" card.
    first: usize,
    hover: Option<usize>,
    press: Option<usize>,
    /// Renaming site `.0` (its url) with this field.
    rename: Option<(String, TextInput)>,
    /// Page the browser shows (cards on its host are highlighted).
    current: Option<String>,
    failed: bool,
    /// Content rect of the last draw (pointer coordinates share its space).
    r: Rect,
    bitmaps: Bitmaps,
    dash: Option<(u32, ID2D1StrokeStyle)>,
}

impl Web {
    fn read(&mut self, s: &Settings) {
        self.safe = s.runtime.safe_mode;
        self.exts = s.panels.web_extensions.clone();
        if self.raw != s.panels.web_sites {
            self.raw = s.panels.web_sites.clone();
            self.sites = self
                .raw
                .iter()
                .filter_map(|e| {
                    let (url, title) = split(e);
                    normalize(url).filter(|u| u == url)?;
                    Some(Site { url: url.to_string(), title: title.map_or_else(|| label(url), str::to_string), host: host(url).to_ascii_lowercase(), icon: None, tint: None })
                })
                .collect();
            browser::set_pinned(self.sites.iter().map(|s| s.host.clone()).collect());
            self.first = self.first.min(self.max_first());
            if self.visible {
                self.load_icons();
            }
        }
    }

    fn load_icons(&mut self) {
        for s in &mut self.sites {
            if s.icon.is_none() {
                s.icon = decode_icon(&browser::icon_path(&s.host)).map(Arc::new);
                s.tint = s.icon.as_ref().and_then(|a| tint(&a.bgra));
            }
        }
    }

    fn slots(&self) -> usize {
        self.sites.len() + 1
    }

    fn max_first(&self) -> usize {
        self.slots().saturating_sub(COLS * ROWS).div_ceil(COLS) * COLS
    }

    fn slot_rect(r: Rect, slot: usize) -> Rect {
        let cw = (W - 2.0 * PAD - (COLS - 1) as f32 * GAP) / COLS as f32;
        let (col, row) = ((slot % COLS) as f32, (slot / COLS) as f32);
        Rect::new(r.x + PAD + col * (cw + GAP), r.y + TOP + row * (CARD_H + GAP), cw, CARD_H)
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let r = self.r;
        (0..COLS * ROWS).map(|s| self.first + s).filter(|i| *i < self.slots()).find(|i| Self::slot_rect(r, i - self.first).contains(x, y))
    }

    fn open(&mut self, ctx: &mut Ctx, url: Option<String>) {
        let (Some(card), Some(owner)) = (ctx.island.card_rect(), ctx.island.card_hwnd()) else { return };
        self.failed = browser::open(card, owner, &ctx.sender, url.as_deref(), &self.exts).is_err();
        ctx.island.hold_open(self.visible && browser::anchored());
        ctx.request_frame();
    }

    fn end_rename(&mut self, ctx: &mut Ctx) {
        if self.rename.take().is_some() {
            ctx.island.request_focus(false);
        }
    }

    fn remove(&mut self, ctx: &mut Ctx, url: &str) {
        ctx.update_settings("panels.web_sites", |s| s.panels.web_sites.retain(|e| !same_url(split(e).0, url)));
        let h = host(url).to_ascii_lowercase();
        if !self.sites.iter().any(|s| s.host == h && !same_url(&s.url, url)) {
            let _ = std::fs::remove_file(browser::icon_path(&h));
        }
    }

    fn dash(&mut self, c: &Canvas) -> Option<ID2D1StrokeStyle> {
        if self.dash.as_ref().is_none_or(|(g, _)| *g != c.gpu.generation) {
            let props = D2D1_STROKE_STYLE_PROPERTIES1 { dashCap: D2D1_CAP_STYLE_ROUND, dashStyle: D2D1_DASH_STYLE_DASH, miterLimit: 10.0, ..Default::default() };
            self.dash = unsafe { c.gpu.d2f.CreateStrokeStyle(&props, None) }.ok().map(|s| (c.gpu.generation, s.into()));
        }
        self.dash.as_ref().map(|d| d.1.clone())
    }

    fn draw_site(c: &mut Canvas, s: &Site, cr: Rect, hovered: bool, open: bool, bitmaps: &mut Bitmaps, a: f32) {
        let p = c.pal;
        let base = s.tint.unwrap_or(p.fg);
        if p.oled {
            c.stroke_rrect(cr.inset(0.5, 0.5), 10.0, base.alpha(if hovered { 0.9 } else { 0.55 } * a), 1.0);
        } else {
            let bg = if p.light { Color::WHITE } else { Color::BLACK };
            c.fill_rrect(cr, 10.0, bg.lerp(base, if hovered { 0.32 } else { 0.22 }).alpha(if p.light { 0.75 } else { 0.55 } * a));
        }
        if open {
            c.stroke_rrect(cr.inset(0.75, 0.75), 10.0, p.accent.alpha(a), 1.5);
        }
        let tile = Rect::new(cr.x + 10.0, cr.cy() - 16.0, 32.0, 32.0);
        let tile_bg = if p.oled { Color::BLACK } else if p.light { Color::WHITE.alpha(0.8) } else { Color::BLACK.alpha(0.35) };
        c.fill_rrect(tile, 8.0, tile_bg.alpha(a));
        match s.icon.as_ref().and_then(|i| bitmaps.get(c, i)) {
            Some(b) => c.image(&b, tile.center_square(20.0), 3.0, a),
            None => {
                let letter: String = s.title.chars().next().map(|ch| ch.to_uppercase().collect()).unwrap_or_default();
                c.text(&letter, tile, Font::ui(15.0).semibold().center(), base.alpha(a));
            }
        }
        let tx = tile.r() + 10.0;
        c.text(&s.title, Rect::new(tx, cr.y + 8.0, cr.r() - tx - 8.0, 19.0), Font::ui(13.0).semibold(), p.fg.alpha(a));
        c.text(s.host.trim_start_matches("www."), Rect::new(tx, cr.y + 27.0, cr.r() - tx - 8.0, 17.0), Font::ui(11.5), p.fg2.alpha(a));
    }

    fn draw_add(&mut self, c: &mut Canvas, cr: Rect, hovered: bool, a: f32) {
        let p = c.pal;
        if hovered && !p.oled {
            c.fill_rrect(cr, 10.0, p.control.alpha(a));
        }
        let col = if hovered { p.fg2 } else { p.fg3 };
        if let Some(style) = self.dash(c) {
            let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: cr.x + 0.5, top: cr.y + 0.5, right: cr.r() - 0.5, bottom: cr.b() - 0.5 }, radiusX: 10.0, radiusY: 10.0 };
            unsafe { c.dc.DrawRoundedRectangle(&rr, c.brush(col.alpha(a)), 1.0, &style) };
        }
        let label = t("web.add_card");
        let f = Font::ui(13.0);
        let (tw, _) = c.measure(label, f);
        let x = cr.cx() - (tw + 22.0) / 2.0;
        c.icon('\u{E710}', Rect::new(x, cr.y, 14.0, cr.h), 12.0, p.fg.alpha(a));
        c.text(label, Rect::new(x + 22.0, cr.y, tw + 4.0, cr.h), f, p.fg.alpha(a));
    }
}

impl Tab for Web {
    fn id(&self) -> &'static str {
        "web"
    }
    fn icon(&self) -> char {
        '\u{E774}' // globe
    }
    fn title(&self) -> &'static str {
        "tab.web"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.web_tab
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if touched(p, "panels") || touched(p, "runtime") => {
                self.read(ctx.settings());
                if self.safe {
                    browser::close();
                }
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::Custom("web.state", v) => {
                self.current = v["url"].as_str().filter(|u| !u.is_empty()).map(str::to_string);
                // Only while visible: the hold flag is shared with the other tabs.
                if self.visible {
                    ctx.island.hold_open(browser::anchored());
                }
                ctx.request_frame();
            }
            Event::Custom("web.closed", _) => {
                self.current = None;
                if self.visible {
                    ctx.island.hold_open(false);
                }
                crate::app::schedule_trim(ctx, 5000);
                ctx.request_frame();
            }
            Event::Custom("web.pin", v) => {
                let (url, title) = (v["url"].as_str().unwrap_or_default(), v["title"].as_str().unwrap_or_default());
                if normalize(url).is_some() && !self.sites.iter().any(|s| same_url(&s.url, url)) {
                    let entry = join(url, title);
                    ctx.update_settings("panels.web_sites", |s| s.panels.web_sites.push(entry));
                } else if let Some(s) = self.sites.iter_mut().find(|s| s.host == host(url).to_ascii_lowercase()) {
                    s.icon = None; // a fresh favicon was saved
                }
                if self.visible {
                    self.load_icons();
                }
                ctx.request_frame();
            }
            Event::Custom("web.icon", v) => {
                let h = v.as_str().unwrap_or_default();
                if let Some(s) = self.sites.iter_mut().find(|s| s.host == h) {
                    s.icon = None;
                }
                if self.visible {
                    self.load_icons();
                    ctx.request_frame();
                }
            }
            Event::Custom("web.ext", v) => browser::extension_ready(&ext::store_dir(v.as_str().unwrap_or_default())),
            Event::Custom("web.ext_failed", v) => ctx.island.push_notice(Notice {
                id: "web.ext_failed".into(),
                icon: '\u{E783}',
                title: t("web.ext_failed").replace("{name}", v.as_str().unwrap_or_default()),
                body: String::new(),
                ms: 4000,
                tab: Some("web"),
            }),
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.read(ctx.settings());
            self.load_icons();
        } else {
            self.end_rename(ctx);
            if browser::anchored() {
                ctx.island.hold_open(false);
            }
            browser::close_anchored();
            (self.hover, self.press) = (None, None);
            // Decoded favicons and their GPU copies only live while the tab shows.
            for s in &mut self.sites {
                (s.icon, s.tint) = (None, None);
            }
            self.bitmaps.clear();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let p = c.pal;
        if self.safe {
            c.text(t("web.safe_mode"), Rect::new(r.x + 20.0, r.y + 20.0, r.w - 40.0, 40.0), Font::ui(14.0).center(), p.fg2.alpha(a));
            return;
        }
        for s in 0..COLS * ROWS {
            let i = self.first + s;
            let cr = Self::slot_rect(r, s);
            let hovered = self.hover == Some(i);
            match self.sites.get(i) {
                Some(site) => {
                    let open = self.current.as_deref().is_some_and(|u| host(u).eq_ignore_ascii_case(&site.host));
                    Self::draw_site(c, site, cr, hovered, open, &mut self.bitmaps, a);
                }
                None if i == self.sites.len() => self.draw_add(c, cr, hovered, a),
                None => break,
            }
        }
        if self.slots() > COLS * ROWS {
            // Which rows show, as a thin bar on the right.
            let track = Rect::new(r.r() - 8.0, r.y + TOP, 2.0, ROWS as f32 * (CARD_H + GAP) - GAP);
            let rows = self.slots().div_ceil(COLS) as f32;
            let h = track.h * ROWS as f32 / rows;
            let y = track.y + (track.h - h) * (self.first / COLS) as f32 / (rows - ROWS as f32).max(1.0);
            c.fill_rrect(Rect::new(track.x, y, 2.0, h), 1.0, p.fg3.alpha(a));
        }
        let line = Rect::new(r.x + PAD, r.y + TOP + ROWS as f32 * (CARD_H + GAP) + 2.0, r.w - 2.0 * PAD, 28.0);
        match &mut self.rename {
            Some((_, input)) => input.draw(c, line, a),
            None => {
                let msg = if self.failed { t("web.no_webview") } else { t("web.hint") };
                c.text(msg, line, Font::ui(12.0), p.fg3.alpha(a));
            }
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        if self.safe {
            return false;
        }
        let mut redraw = false;
        if let Some((_, input)) = &mut self.rename {
            redraw |= input.pointer(p).redraw();
            ctx.island.ime_caret(input.caret_rect());
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        match p.kind {
            PointerKind::Down => self.press = hit,
            PointerKind::Up => {
                if let Some(i) = hit.filter(|i| self.press.take() == Some(*i)) {
                    self.end_rename(ctx);
                    let url = self.sites.get(i).map(|s| s.url.clone());
                    self.open(ctx, url);
                    redraw = true;
                }
            }
            PointerKind::Leave => self.press = None,
            PointerKind::Move => {}
        }
        redraw
    }

    fn context(&mut self, ctx: &mut Ctx, x: f32, y: f32) -> bool {
        let Some(site) = self.hit(x, y).and_then(|i| self.sites.get(i)) else { return false };
        let (url, title) = (site.url.clone(), site.title.clone());
        let items = [(1, t("web.open_browser")), (2, t("web.rename")), (0, ""), (3, t("web.remove"))];
        match crate::shell::popup_menu(ctx.hwnd, &items) {
            1 => {
                crate::shell::open_path(std::path::Path::new(&url));
                ctx.island.close();
            }
            2 => {
                let mut input = TextInput::new(t("web.rename"), title);
                input.focused = true;
                self.rename = Some((url, input));
                ctx.island.request_focus(true);
            }
            3 => self.remove(ctx, &url),
            _ => {}
        }
        ctx.request_frame();
        true
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        if self.slots() <= COLS * ROWS {
            return false;
        }
        self.first = super::panel_kit::scroll(self.first, self.slots(), COLS * ROWS, COLS, if d > 0.0 { -1 } else { 1 });
        ctx.request_frame();
        true
    }

    fn key(&mut self, ctx: &mut Ctx, k: crate::window::Key) -> bool {
        let Some((_, input)) = &mut self.rename else { return false };
        if k.vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE.0 {
            self.end_rename(ctx);
            return true;
        }
        let ch = input.key(k);
        ctx.island.ime_caret(input.caret_rect());
        if let Change::Commit(_) = ch {
            let (url, title) = self.rename.as_ref().map(|(u, i)| (u.clone(), i.text.clone())).unwrap_or_default();
            self.end_rename(ctx);
            ctx.update_settings("panels.web_sites", |s| {
                for e in s.panels.web_sites.iter_mut().filter(|e| same_url(split(e).0, &url)) {
                    *e = join(&url, &title);
                }
            });
            return true;
        }
        ch.redraw()
    }

    fn access(&self) -> Option<super::Access> {
        self.rename.as_ref().map(|(_, i)| i.access())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_hosts() {
        assert_eq!(label("https://music.youtube.com"), "YouTube Music");
        assert_eq!(label("https://www.youtube.com/feed"), "YouTube");
        assert_eq!(label("https://open.spotify.com/"), "Spotify");
        assert_eq!(label("https://www.example.org/a?b"), "example.org");
        assert_eq!(host("https://user@evil.example/x"), "evil.example");
    }

    #[test]
    fn only_web_addresses_are_sites() {
        assert_eq!(normalize("example.org").as_deref(), Some("https://example.org"));
        assert_eq!(normalize(" http://intranet/x ").as_deref(), Some("http://intranet/x"));
        assert_eq!(normalize("javascript:alert(1)"), None);
        assert_eq!(normalize("file:///C:/Windows"), None);
        assert_eq!(normalize("two words"), None);
        assert_eq!(normalize(""), None);
        assert_eq!(normalize("https://"), None);
    }

    #[test]
    fn address_field_goes_or_searches() {
        assert_eq!(resolve("example.org").as_deref(), Some("https://example.org"));
        assert_eq!(resolve("localhost:3000").as_deref(), Some("https://localhost:3000"));
        assert_eq!(resolve("rust lang & co").as_deref(), Some("https://www.bing.com/search?q=rust+lang+%26+co"));
        assert_eq!(resolve("weather").as_deref(), Some("https://www.bing.com/search?q=weather"));
        assert_eq!(resolve("javascript:alert(1)").as_deref(), Some("https://www.bing.com/search?q=javascript%3Aalert%281%29"));
        assert_eq!(resolve("file:///C:/Windows"), None);
        assert_eq!(resolve("  "), None);
        assert!(resolve("çay").unwrap().ends_with("q=%C3%A7ay"));
    }

    #[test]
    fn entries_keep_url_and_title() {
        assert_eq!(split("https://a.example"), ("https://a.example", None));
        assert_eq!(split("https://a.example|My site"), ("https://a.example", Some("My site")));
        assert_eq!(split("https://a.example| "), ("https://a.example", None));
        assert_eq!(join("https://a.example", "A | B"), "https://a.example|A   B");
        assert_eq!(join("https://a.example", "  "), "https://a.example");
        assert!(same_url("https://a.example/", "https://A.example"));
    }

    #[test]
    fn tint_prefers_colourful_pixels() {
        // 4 red pixels and 4 white ones: the card takes red.
        let mut px = Vec::new();
        for _ in 0..4 {
            px.extend_from_slice(&[0, 0, 255, 255]);
            px.extend_from_slice(&[255, 255, 255, 255]);
        }
        let c = tint(&px).unwrap();
        assert!(c.r > 0.99 && c.g < 0.01 && c.b < 0.01);
        // Grey only: the average grey. Transparent only: none.
        let c = tint(&[128, 128, 128, 255]).unwrap();
        assert!((c.r - 0.502).abs() < 0.01 && c.r == c.g);
        assert!(tint(&[0, 0, 0, 0, 255, 0, 0, 10]).is_none());
        // Premultiplied half-alpha red counts as full red.
        let c = tint(&[0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128, 128, 0, 0, 128, 128]).unwrap();
        assert!(c.r > 0.99);
    }
}
