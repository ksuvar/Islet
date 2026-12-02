//! Files tab: the shelf. Files dropped on the island (`Tab::drag`) or passed with `islet.exe --shelf <files>`
//! (other features emit the same `Event::Argv`) wait here until they are dragged out, opened, removed or Islet
//! quits (the shelf only keeps paths, in memory). Thumbnails come from the shell (`IShellItemImageFactory`) on a
//! short-lived thread per batch. Every change is announced with `Event::Custom(SHELF_FILES, [paths])` so phones
//! can list the shelf. Builds with `--features phone` also give each file a phone button (with
//! `panels.send_to_phone`) that emits `Event::Custom(SEND_TO_PHONE, [path])` for the phone feature.

use super::panel_kit::{self, Bitmaps, HEADER};
use super::{Drag, DragKind, Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Art, Event, Sender};
use crate::gfx::controls::Button;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::Settings;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const W: f32 = 520.0;
const H: f32 = HEADER + 128.0;
const TILE: (f32, f32) = (92.0, 116.0);
const GAP: f32 = 8.0;
const COLS: usize = 5;
const MAX: usize = 64;
/// `Event::Custom` name that wakes the tab when the thumbnail thread queued something.
const WAKE: &str = "files.inbox";
/// `Event::Custom` the phone button emits: a JSON array of paths (the phone feature's contract).
#[cfg(feature = "phone")]
const SEND_TO_PHONE: &str = "phone.send";
/// `Event::Custom` with every shelf path as a JSON array, sent after each change.
const SHELF_FILES: &str = "shelf.files";

/// Thumbnails done by the thumbnail thread.
static INBOX: Mutex<Vec<(PathBuf, Arc<Art>)>> = Mutex::new(Vec::new());

fn paths_json<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> serde_json::Value {
    paths.map(|p| p.display().to_string()).collect()
}

struct Item {
    path: PathBuf,
    name: String,
    dir: bool,
    thumb: Option<Arc<Art>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Body,
    Remove,
    #[cfg(feature = "phone")]
    Phone,
}

pub struct Files {
    items: Vec<Item>,
    first: usize,
    hover: Option<(usize, Part)>,
    /// Press on an item body (index, x, y): a move past a few DIPs drags it out.
    press: Option<(usize, f32, f32)>,
    drop_over: bool,
    #[cfg(feature = "phone")]
    phone: bool,
    clear: Button,
    bitmaps: Bitmaps,
    r: Rect,
}

impl Default for Files {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            first: 0,
            hover: None,
            press: None,
            drop_over: false,
            #[cfg(feature = "phone")]
            phone: false,
            clear: Button::text(t("panel.clear")),
            bitmaps: Bitmaps::default(),
            r: Rect::new(0.0, 0.0, W, H),
        }
    }
}

/// Adds `paths` in front of `items` (most recent first), skipping ones already there, keeping at most MAX.
/// Returns the paths that are new.
fn merge(items: &mut Vec<PathBuf>, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut new = Vec::new();
    for p in paths {
        if !items.contains(&p) && !new.contains(&p) {
            new.push(p);
        }
    }
    items.splice(0..0, new.iter().cloned());
    items.truncate(MAX);
    new
}

impl Files {
    fn tile(&self, slot: usize) -> Rect {
        let x0 = self.r.x + (W - (COLS as f32 * TILE.0 + (COLS - 1) as f32 * GAP)) / 2.0;
        Rect::new(x0 + slot as f32 * (TILE.0 + GAP), self.r.y + HEADER + 6.0, TILE.0, TILE.1)
    }

    /// The hit areas of a tile, buttons first.
    fn parts(&self, slot: usize) -> impl Iterator<Item = (Part, Rect)> {
        let r = self.tile(slot);
        #[cfg(feature = "phone")]
        let phone = self.phone.then(|| (Part::Phone, Rect::new(r.x + 2.0, r.y + 2.0, 22.0, 22.0)));
        #[cfg(not(feature = "phone"))]
        let phone = None;
        [Some((Part::Remove, Rect::new(r.r() - 24.0, r.y + 2.0, 22.0, 22.0))), phone, Some((Part::Body, r))].into_iter().flatten()
    }

    fn hit(&self, x: f32, y: f32) -> Option<(usize, Part)> {
        (0..COLS).filter(|s| self.first + s < self.items.len()).find_map(|s| {
            self.parts(s).find(|(_, r)| r.contains(x, y)).map(|(p, _)| (self.first + s, p))
        })
    }

    fn put(&mut self, out: &Sender, paths: Vec<PathBuf>) {
        let mut cur: Vec<PathBuf> = self.items.iter().map(|i| i.path.clone()).collect();
        let new = merge(&mut cur, paths.into_iter().filter(|p| p.exists()).collect());
        if new.is_empty() {
            return;
        }
        let mut old: Vec<Item> = std::mem::take(&mut self.items);
        self.items = cur
            .into_iter()
            .map(|p| match old.iter().position(|i| i.path == p) {
                Some(i) => old.swap_remove(i),
                None => Item {
                    name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()),
                    dir: p.is_dir(),
                    thumb: None,
                    path: p,
                },
            })
            .collect();
        self.first = 0;
        self.announce(out);
        thumbs(out.clone(), new);
    }

    /// Tells the phone feature what the shelf holds now.
    fn announce(&self, out: &Sender) {
        out.send(Event::Custom(SHELF_FILES, paths_json(self.items.iter().map(|i| &i.path))));
    }

    fn ingest(&mut self) {
        let done = std::mem::take(&mut *INBOX.lock().unwrap_or_else(|e| e.into_inner()));
        for (p, a) in done {
            if let Some(i) = self.items.iter_mut().find(|i| i.path == p) {
                i.thumb = Some(a);
            }
        }
    }

    fn remove(&mut self, out: &Sender, i: usize) {
        if i < self.items.len() {
            self.items.remove(i);
        }
        self.first = self.first.min(self.items.len().saturating_sub(COLS));
        self.hover = None;
        self.announce(out);
    }
}

impl Tab for Files {
    fn id(&self) -> &'static str {
        "files"
    }
    fn icon(&self) -> char {
        '\u{E8B7}'
    }
    fn title(&self) -> &'static str {
        "tab.files"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.files_tab
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom(WAKE, _) => {
                self.ingest();
                ctx.request_frame();
            }
            Event::Argv(args) => {
                if let Some(i) = args.iter().position(|a| a == "--shelf") {
                    let files = args[i + 1..].iter().take_while(|a| !a.starts_with("--")).map(PathBuf::from).collect();
                    self.put(&ctx.sender.clone(), files);
                    ctx.island.open_tab("files");
                }
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        #[cfg(feature = "phone")]
        {
            self.phone = ctx.settings().panels.send_to_phone;
        }
        #[cfg(not(feature = "phone"))]
        let _ = ctx;
        self.clear.label = t("panel.clear").into();
        if !visible {
            self.bitmaps.clear();
            (self.hover, self.press) = (None, None);
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let p = c.pal;
        let n = self.items.len();
        let note = if n > 0 { n.to_string() } else { String::new() };
        panel_kit::header(c, r, a, t("tab.files"), &note, (n > 0).then_some(&mut self.clear));
        let accent = if p.accent == Color::WHITE { p.fg } else { p.accent };
        if n == 0 || self.drop_over {
            let zone = Rect::new(r.x + 20.0, r.y + HEADER + 6.0, W - 40.0, TILE.1);
            let col = if self.drop_over { accent } else { p.fg3 };
            c.stroke_rrect(zone.inset(0.5, 0.5), 10.0, col.alpha(a), if self.drop_over { 2.0 } else { 1.0 });
            c.icon('\u{E896}', Rect::new(zone.x, zone.y + 22.0, zone.w, 32.0), 24.0, col.alpha(a));
            c.text(t("files.empty"), Rect::new(zone.x, zone.y + 60.0, zone.w, 20.0), Font::ui(13.5).center(), p.fg.alpha(a));
            c.text(t("files.empty_sub"), Rect::new(zone.x, zone.y + 80.0, zone.w, 18.0), Font::ui(12.0).center(), p.fg3.alpha(a));
            return;
        }
        for s in 0..COLS {
            let Some(it) = self.items.get(self.first + s) else { break };
            let i = self.first + s;
            let tr = self.tile(s);
            let hovered = self.hover.is_some_and(|(h, _)| h == i);
            if hovered {
                if p.oled {
                    c.stroke_rrect(tr.inset(0.5, 0.5), 8.0, p.hairline.alpha(a), 1.0);
                } else {
                    c.fill_rrect(tr, 8.0, p.control.alpha(a));
                }
            }
            let ir = Rect::new(tr.cx() - 32.0, tr.y + 12.0, 64.0, 64.0);
            match it.thumb.as_ref().and_then(|t| self.bitmaps.get(c, t)) {
                Some(b) => c.image(&b, ir, 6.0, a),
                None => c.icon(if it.dir { '\u{E8B7}' } else { '\u{E8A5}' }, ir, 36.0, p.fg2.alpha(a)),
            }
            c.text(&it.name, Rect::new(tr.x + 6.0, tr.y + 84.0, tr.w - 12.0, 18.0), Font::ui(12.0).center(), p.fg.alpha(a));
            if hovered {
                for (part, pr) in self.parts(s) {
                    let glyph = match part {
                        Part::Remove => '\u{E711}',
                        #[cfg(feature = "phone")]
                        Part::Phone => '\u{E8EA}',
                        Part::Body => continue,
                    };
                    let on = self.hover == Some((i, part));
                    let bg = if p.oled { Color::BLACK } else if p.light { Color::rgb(0xf3f3f3) } else { Color::rgb(0x3a3a3a) };
                    c.fill_circle(pr.cx(), pr.cy(), 10.0, bg.alpha(a));
                    c.stroke_rrect(pr.inset(1.0, 1.0), 10.0, p.hairline.alpha(a), 1.0);
                    c.icon(glyph, pr, 10.0, if on { p.fg } else { p.fg2 }.alpha(a));
                }
            }
        }
        if n > COLS {
            let track = Rect::new(r.x + 20.0, r.b() - 4.0, W - 40.0, 2.0);
            let w = track.w * COLS as f32 / n as f32;
            let x = track.x + (track.w - w) * self.first as f32 / (n - COLS) as f32;
            c.fill_rrect(Rect::new(x, track.y, w, 2.0), 1.0, p.fg3.alpha(a));
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if !self.items.is_empty() && panel_kit::clicked(&mut self.clear, p, &mut redraw) {
            self.items.clear();
            self.bitmaps.clear();
            (self.first, self.hover, self.press) = (0, None, None);
            self.announce(&ctx.sender);
            return true;
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        match p.kind {
            PointerKind::Down => self.press = hit.filter(|(_, part)| *part == Part::Body).map(|(i, _)| (i, p.x, p.y)),
            PointerKind::Move => {
                if let Some((i, x, y)) = self.press
                    && (p.x - x).hypot(p.y - y) > 6.0
                {
                    self.press = None;
                    if let Some(it) = self.items.get(i) {
                        ctx.island.drag_out(vec![it.path.clone()]);
                    }
                }
            }
            PointerKind::Up => {
                let pressed = self.press.take().map(|(i, ..)| i);
                match hit {
                    Some((i, Part::Body)) if pressed == Some(i) => {
                        crate::shell::open_path(&self.items[i].path);
                        ctx.island.close();
                    }
                    Some((i, Part::Remove)) => {
                        self.remove(&ctx.sender, i);
                        redraw = true;
                    }
                    #[cfg(feature = "phone")]
                    Some((i, Part::Phone)) => {
                        ctx.emit(Event::Custom(SEND_TO_PHONE, paths_json(std::iter::once(&self.items[i].path))));
                    }
                    _ => {}
                }
            }
            PointerKind::Leave => self.press = None,
        }
        redraw
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        if self.items.len() <= COLS {
            return false;
        }
        self.first = panel_kit::scroll(self.first, self.items.len(), COLS, 1, if d > 0.0 { -1 } else { 1 });
        ctx.request_frame();
        true
    }

    fn drag(&mut self, ctx: &mut Ctx, d: &Drag) -> bool {
        let was = self.drop_over;
        match d.kind {
            DragKind::Enter | DragKind::Over => self.drop_over = d.data.offers_files,
            DragKind::Leave => self.drop_over = false,
            DragKind::Drop => {
                self.drop_over = false;
                self.put(&ctx.sender.clone(), d.data.files.clone());
                return true;
            }
        }
        was != self.drop_over
    }
}

/// Shell thumbnails for `paths`, on a thread that ends with the batch.
fn thumbs(out: Sender, paths: Vec<PathBuf>) {
    let spawned = std::thread::Builder::new().name("shelf-thumbs".into()).spawn(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
        for p in paths {
            if let Some(a) = thumb(&p) {
                INBOX.lock().unwrap_or_else(|e| e.into_inner()).push((p, Arc::new(a)));
            }
        }
        unsafe { windows::Win32::System::Com::CoUninitialize() };
        out.send(Event::Custom(WAKE, serde_json::Value::Null));
    });
    if let Err(e) = spawned {
        crate::log_warn!("shelf: thumbnail thread: {e}");
    }
}

fn thumb(p: &Path) -> Option<Art> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Shell::*;
    unsafe {
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(&windows::core::HSTRING::from(p.as_os_str()), None).ok()?;
        let hb = f.GetImage(SIZE { cx: 128, cy: 128 }, SIIGBF_RESIZETOFIT).ok()?;
        let mut bm = BITMAP::default();
        GetObjectW(hb.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _));
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut px = vec![0u8; (w.max(0) * h * 4) as usize];
        let dc = GetDC(None);
        let rows = if px.is_empty() { 0 } else { GetDIBits(dc, hb, 0, h as u32, Some(px.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS) };
        ReleaseDC(None, dc);
        let _ = DeleteObject(hb.into());
        if rows == 0 {
            return None;
        }
        opaque_if_no_alpha(&mut px);
        Some(crate::services::notifications::art(w as u32, h as u32, px))
    }
}

/// Shell thumbnails of photos often come without alpha (all zero): make them opaque.
fn opaque_if_no_alpha(px: &mut [u8]) {
    if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_puts_new_first_and_dedupes() {
        let mut items = vec![PathBuf::from("a"), PathBuf::from("b")];
        let new = merge(&mut items, vec![PathBuf::from("c"), PathBuf::from("a"), PathBuf::from("c")]);
        assert_eq!(new, vec![PathBuf::from("c")]);
        assert_eq!(items, vec![PathBuf::from("c"), PathBuf::from("a"), PathBuf::from("b")]);
        let many: Vec<PathBuf> = (0..100).map(|i| PathBuf::from(i.to_string())).collect();
        merge(&mut items, many);
        assert_eq!(items.len(), MAX);
    }

    #[test]
    fn phone_payload_is_a_plain_array() {
        let v = paths_json([PathBuf::from("a"), PathBuf::from("b")].iter());
        assert_eq!(v, serde_json::json!(["a", "b"]));
    }

    #[test]
    fn alpha_fix_only_for_alphaless() {
        let mut a = vec![1, 2, 3, 0, 4, 5, 6, 0];
        opaque_if_no_alpha(&mut a);
        assert_eq!(a, vec![1, 2, 3, 255, 4, 5, 6, 255]);
        let mut b = vec![1, 2, 3, 0, 4, 5, 6, 128];
        opaque_if_no_alpha(&mut b);
        assert_eq!(b[3], 0);
    }
}
