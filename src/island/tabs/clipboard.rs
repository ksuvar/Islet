//! Clipboard history: the [`ClipboardHistory`] feature listens with `AddClipboardFormatListener` on the
//! message window (`Event::WinMsg` WM_CLIPBOARDUPDATE), records copied text and keeps it in
//! `%APPDATA%\Islet\clipboard.bin`, encrypted for the current Windows user with DPAPI. Copies that ask not
//! to be recorded (password managers set `ExcludeClipboardContentFromMonitorProcessing`,
//! `Clipboard Viewer Ignore` or `CanIncludeInClipboardHistory` = 0) are skipped while
//! `panels.clipboard_skip_sensitive` is on. Unpinned items expire after `panels.clipboard_hours` (a one-shot
//! timer at the next expiry) and beyond `panels.clipboard_keep`. Turning history off deletes it.
//! The [`Clipboard`] tab shows it as cards or a list; a click copies the text back.

use super::panel_kit::{self, HEADER};
use super::{Pointer, PointerKind, Tab};
use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::controls::Button;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::{ClipboardLayout, Settings};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::core::*;

const T_SAVE: &str = "clipboard.save";
const T_EXPIRE: &str = "clipboard.expire";
const T_RETRY: &str = "clipboard.retry";
const T_FLASH: &str = "clipboard.flash";
const WM_CLIPBOARDUPDATE: u32 = 0x031D;
/// Longer copies are not recorded (they would bloat the file and the cards show a few lines anyway).
const MAX_CHARS: usize = 200_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Clip {
    text: String,
    /// Copied at (unix seconds).
    at: u64,
    #[serde(default)]
    pin: bool,
}

thread_local! {
    /// Newest first.
    static HIST: RefCell<Vec<Clip>> = const { RefCell::new(Vec::new()) };
}

/// Records `text` at the top; copying something already in the list moves it up (keeping its pin).
fn add(items: &mut Vec<Clip>, text: String, now: u64) {
    let pin = match items.iter().position(|c| c.text == text) {
        Some(i) => items.remove(i).pin,
        None => false,
    };
    items.insert(0, Clip { text, at: now, pin });
}

/// Drops unpinned items older than `hours` and beyond the newest `keep`. Returns true if any went.
fn prune(items: &mut Vec<Clip>, now: u64, keep: usize, hours: u64) -> bool {
    let before = items.len();
    let mut kept = 0;
    items.retain(|c| {
        if c.pin {
            return true;
        }
        kept += 1;
        now.saturating_sub(c.at) < hours * 3600 && kept <= keep
    });
    items.len() != before
}

/// When the oldest unpinned item expires (unix seconds).
fn next_expiry(items: &[Clip], hours: u64) -> Option<u64> {
    items.iter().filter(|c| !c.pin).map(|c| c.at + hours * 3600).min()
}

fn file() -> PathBuf {
    crate::log::data_dir().join("clipboard.bin")
}

/// DPAPI (current user): encrypt or decrypt `data`.
fn dpapi(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    use windows::Win32::Security::Cryptography::*;
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let r = if encrypt {
            CryptProtectData(&input, w!("Islet clipboard"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        r.ok()?;
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(v)
    }
}

fn load() -> Vec<Clip> {
    let Ok(bytes) = std::fs::read(file()) else { return Vec::new() };
    dpapi(&bytes, false).and_then(|j| serde_json::from_slice(&j).ok()).unwrap_or_else(|| {
        crate::log_warn!("clipboard: history file unreadable, starting empty");
        Vec::new()
    })
}

fn save() {
    let p = file();
    let items = HIST.with_borrow(|h| h.clone());
    if items.is_empty() {
        let _ = std::fs::remove_file(&p);
        return;
    }
    let Some(enc) = serde_json::to_vec(&items).ok().and_then(|j| dpapi(&j, true)) else {
        return crate::log_warn!("clipboard: could not encrypt history");
    };
    let tmp = p.with_extension("bin.tmp");
    if let Err(e) = std::fs::write(&tmp, enc).and_then(|_| std::fs::rename(&tmp, &p)) {
        crate::log_warn!("clipboard: save failed: {e}");
    }
}

/// The history changed: save soon and re-arm the expiry timer.
fn changed(ctx: &mut Ctx) {
    ctx.timers.set(T_SAVE, 1000, false);
    arm_expiry(ctx);
}

/// One-shot timer at the next expiry (no periodic wake-ups).
fn arm_expiry(ctx: &mut Ctx) {
    let hours = ctx.settings().panels.clipboard_hours.max(1) as u64;
    match HIST.with_borrow(|h| next_expiry(h, hours)) {
        Some(at) => {
            let ms = (at.saturating_sub(panel_kit::now()) * 1000).clamp(1000, 7 * 86_400_000) as u32;
            ctx.timers.set(T_EXPIRE, ms, false);
        }
        None => ctx.timers.kill(T_EXPIRE),
    }
}

/// The copy asked clipboard watchers to look away (password managers and other sensitive sources).
pub fn sensitive() -> bool {
    unsafe {
        let avail = |name: PCWSTR| {
            let cf = RegisterClipboardFormatW(name);
            (cf != 0 && IsClipboardFormatAvailable(cf).is_ok()).then_some(cf)
        };
        if avail(w!("ExcludeClipboardContentFromMonitorProcessing")).is_some() || avail(w!("Clipboard Viewer Ignore")).is_some() {
            return true;
        }
        let Some(cf) = avail(w!("CanIncludeInClipboardHistory")) else { return false };
        // Unreadable counts as "no": better to miss a copy than to keep a password.
        let dword = || -> Option<u32> {
            OpenClipboard(None).ok()?;
            let v = GetClipboardData(cf).ok().and_then(|h| {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                (!p.is_null()).then(|| {
                    let v = p.read_unaligned();
                    let _ = GlobalUnlock(HGLOBAL(h.0));
                    v
                })
            });
            let _ = CloseClipboard();
            v
        };
        dword() != Some(1)
    }
}

/// Puts `text` on the clipboard (owner: the message window).
fn copy(hwnd: HWND, text: &str) -> bool {
    let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let ok = (|| -> Result<()> {
            EmptyClipboard()?;
            let h = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2)?;
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(h));
                return Err(Error::from(E_OUTOFMEMORY));
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(h);
            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(h.0))) {
                let _ = GlobalFree(Some(h));
                return Err(e);
            }
            Ok(())
        })();
        let _ = CloseClipboard();
        ok.is_ok()
    }
}

/// Records copies while `panels.clipboard_history` is on.
#[derive(Default)]
pub struct ClipboardHistory {
    listening: bool,
    retried: bool,
}

impl ClipboardHistory {
    fn sync(&mut self, ctx: &mut Ctx) {
        let on = ctx.settings().panels.clipboard_history;
        if on && !self.listening {
            HIST.set(load());
            self.listening = unsafe { AddClipboardFormatListener(ctx.hwnd) }.inspect_err(|e| crate::log_warn!("clipboard: listener: {e}")).is_ok();
            self.prune(ctx, false);
        } else if !on {
            if self.listening {
                unsafe {
                    let _ = RemoveClipboardFormatListener(ctx.hwnd);
                }
                self.listening = false;
            }
            HIST.with_borrow_mut(|h| h.clear());
            ctx.timers.kill(T_SAVE);
            ctx.timers.kill(T_EXPIRE);
            let _ = std::fs::remove_file(file());
        }
    }

    /// Applies the limits; `dirty`: the history changed anyway (save it).
    fn prune(&mut self, ctx: &mut Ctx, dirty: bool) {
        let s = &ctx.settings().panels;
        let (keep, hours) = (s.clipboard_keep as usize, s.clipboard_hours.max(1) as u64);
        let pruned = HIST.with_borrow_mut(|h| prune(h, panel_kit::now(), keep, hours));
        if pruned {
            ctx.request_frame();
        }
        if pruned || dirty { changed(ctx) } else { arm_expiry(ctx) }
    }

    fn capture(&mut self, ctx: &mut Ctx) {
        let skip = ctx.settings().panels.clipboard_skip_sensitive;
        unsafe {
            if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() || (skip && sensitive()) {
                return;
            }
        }
        let Some(text) = crate::gfx::controls::clipboard_text() else {
            // Someone still holds the clipboard: one more try shortly.
            if !std::mem::replace(&mut self.retried, true) {
                ctx.timers.set(T_RETRY, 150, false);
            }
            return;
        };
        self.retried = false;
        if text.trim().is_empty() || text.chars().count() > MAX_CHARS {
            return;
        }
        HIST.with_borrow_mut(|h| add(h, text, panel_kit::now()));
        self.prune(ctx, true);
        ctx.request_frame();
    }
}

impl Feature for ClipboardHistory {
    fn id(&self) -> &'static str {
        "clipboard"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "panels.clipboard_history") => self.sync(ctx),
            Event::SettingsChanged(p)
                if self.listening && (crate::settings::touched(p, "panels.clipboard_keep") || crate::settings::touched(p, "panels.clipboard_hours")) =>
            {
                self.prune(ctx, false)
            }
            Event::WinMsg { msg: WM_CLIPBOARDUPDATE, .. } if self.listening => {
                self.retried = false;
                self.capture(ctx);
            }
            Event::Timer(T_RETRY) if self.listening => self.capture(ctx),
            Event::Timer(T_EXPIRE) if self.listening => self.prune(ctx, false),
            Event::Timer(T_SAVE) if self.listening => save(),
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        if self.listening {
            if ctx.timers.is_set(T_SAVE) {
                save();
            }
            unsafe {
                let _ = RemoveClipboardFormatListener(ctx.hwnd);
            }
        }
    }
}

// ---- tab ------------------------------------------------------------------------------------------------

const W: f32 = 520.0;
const H: f32 = HEADER + 172.0;
const CARD: (f32, f32) = (156.0, 78.0);
const GAP: f32 = 8.0;
const COLS: usize = 3;
const LIST_ROW: f32 = 32.0;
const LIST_ROWS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Body,
    Pin,
    Remove,
}

pub struct Clipboard {
    first: usize,
    hover: Option<(usize, Part)>,
    cards: bool,
    flash: bool,
    clear: Button,
    r: Rect,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self { first: 0, hover: None, cards: true, flash: false, clear: Button::text(t("panel.clear")), r: Rect::new(0.0, 0.0, W, H) }
    }
}

impl Clipboard {
    /// (visible items, items per scroll step).
    fn page(&self) -> (usize, usize) {
        if self.cards { (COLS * 2, COLS) } else { (LIST_ROWS, 1) }
    }

    fn slot(&self, s: usize) -> Rect {
        let top = self.r.y + HEADER + 6.0;
        if self.cards {
            let x0 = self.r.x + (W - (COLS as f32 * CARD.0 + (COLS - 1) as f32 * GAP)) / 2.0;
            Rect::new(x0 + (s % COLS) as f32 * (CARD.0 + GAP), top + (s / COLS) as f32 * (CARD.1 + GAP), CARD.0, CARD.1)
        } else {
            Rect::new(self.r.x + 12.0, top + s as f32 * LIST_ROW, W - 24.0, LIST_ROW - 2.0)
        }
    }

    fn parts(&self, s: usize) -> [(Part, Rect); 3] {
        let r = self.slot(s);
        let y = if self.cards { r.b() - 24.0 } else { r.cy() - 11.0 };
        [(Part::Remove, Rect::new(r.r() - 26.0, y, 22.0, 22.0)), (Part::Pin, Rect::new(r.r() - 50.0, y, 22.0, 22.0)), (Part::Body, r)]
    }

    fn hit(&self, x: f32, y: f32) -> Option<(usize, Part)> {
        let n = HIST.with_borrow(|h| h.len());
        (0..self.page().0).filter(|s| self.first + s < n).find_map(|s| self.parts(s).into_iter().find(|(_, r)| r.contains(x, y)).map(|(p, _)| (self.first + s, p)))
    }

    fn read_settings(&mut self, s: &Settings) {
        let cards = s.panels.clipboard_layout == ClipboardLayout::Cards;
        if cards != self.cards {
            (self.cards, self.first) = (cards, 0);
        }
    }
}

/// First non-empty lines of `text`, trimmed.
fn lines(text: &str, n: usize) -> Vec<&str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).take(n).collect()
}

impl Tab for Clipboard {
    fn id(&self) -> &'static str {
        "clipboard"
    }
    fn icon(&self) -> char {
        '\u{E77F}'
    }
    fn title(&self) -> &'static str {
        "tab.clipboard"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.clipboard_history
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Timer(T_FLASH) => {
                self.flash = false;
                ctx.request_frame();
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "panels.clipboard_layout") => {
                self.read_settings(ctx.settings());
                ctx.request_frame();
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.read_settings(ctx.settings());
        self.clear.label = t("panel.clear").into();
        if !visible {
            self.hover = None;
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let p = c.pal;
        let now = panel_kit::now();
        let n = HIST.with_borrow(|h| h.len());
        let unpinned = HIST.with_borrow(|h| h.iter().any(|c| !c.pin));
        let note = if self.flash { t("clip.copied").to_string() } else if n > 0 { n.to_string() } else { String::new() };
        panel_kit::header(c, r, a, t("tab.clipboard"), &note, unpinned.then_some(&mut self.clear));
        if n == 0 {
            c.icon('\u{E77F}', Rect::new(r.x, r.y + HEADER + 44.0, W, 36.0), 26.0, p.fg3.alpha(a));
            c.text(t("clip.empty"), Rect::new(r.x, r.y + HEADER + 86.0, W, 22.0), Font::ui(13.5).center(), p.fg2.alpha(a));
            return;
        }
        let (page, _) = self.page();
        let fill = |c: &Canvas, rr: Rect, on: bool| {
            if p.oled {
                c.stroke_rrect(rr.inset(0.5, 0.5), 8.0, if on { p.fg3 } else { p.hairline }.alpha(a), 1.0);
            } else {
                c.fill_rrect(rr, 8.0, p.control.alpha(a * if on { 1.6 } else { 1.0 }));
            }
        };
        HIST.with_borrow(|h| {
            for (s, clip) in h.iter().skip(self.first).take(page).enumerate() {
                let i = self.first + s;
                let rr = self.slot(s);
                let hovered = self.hover.is_some_and(|(x, _)| x == i);
                if self.cards || hovered {
                    fill(c, rr, hovered);
                }
                let when = panel_kit::ago(now, clip.at);
                if self.cards {
                    for (k, line) in lines(&clip.text, 3).into_iter().enumerate() {
                        c.text(line, Rect::new(rr.x + 10.0, rr.y + 6.0 + k as f32 * 16.0, rr.w - 20.0, 16.0), Font::ui(12.5), p.fg.alpha(a));
                    }
                    c.text(&when, Rect::new(rr.x + 10.0, rr.b() - 22.0, 80.0, 18.0), Font::ui(11.0), p.fg3.alpha(a));
                } else {
                    let one = lines(&clip.text, 4).join("  ↵  ");
                    c.text(&one, Rect::new(rr.x + 10.0, rr.y, rr.w - 130.0, rr.h), Font::ui(13.0), p.fg.alpha(a));
                    c.text(&when, Rect::new(rr.r() - 120.0, rr.y, 64.0, rr.h), Font::ui(11.0).right(), p.fg3.alpha(a));
                }
                for (part, pr) in self.parts(s) {
                    let glyph = match part {
                        Part::Pin if clip.pin => '\u{E841}',
                        Part::Pin if hovered => '\u{E718}',
                        Part::Remove if hovered => '\u{E711}',
                        _ => continue,
                    };
                    let on = self.hover == Some((i, part));
                    let accent = if p.accent == Color::WHITE { p.fg } else { p.accent };
                    let col = if clip.pin && part == Part::Pin { accent } else if on { p.fg } else { p.fg2 };
                    c.icon(glyph, pr, 12.0, col.alpha(a));
                }
            }
        });
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if HIST.with_borrow(|h| h.iter().any(|c| !c.pin)) && panel_kit::clicked(&mut self.clear, p, &mut redraw) {
            HIST.with_borrow_mut(|h| h.retain(|c| c.pin));
            (self.first, self.hover) = (0, None);
            changed(ctx);
            return true;
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        if p.kind != PointerKind::Up {
            return redraw;
        }
        match hit {
            Some((i, Part::Body)) => {
                if let Some(text) = HIST.with_borrow(|h| h.get(i).map(|c| c.text.clone()))
                    && copy(ctx.hwnd, &text)
                {
                    self.flash = true;
                    ctx.timers.set(T_FLASH, 1200, false);
                    redraw = true;
                }
            }
            Some((i, Part::Pin)) => {
                HIST.with_borrow_mut(|h| {
                    if let Some(c) = h.get_mut(i) {
                        c.pin = !c.pin;
                    }
                });
                changed(ctx);
                redraw = true;
            }
            Some((i, Part::Remove)) => {
                HIST.with_borrow_mut(|h| {
                    if i < h.len() {
                        h.remove(i);
                    }
                });
                let (page, _) = self.page();
                self.first = self.first.min(HIST.with_borrow(|h| h.len()).saturating_sub(page));
                self.hover = None;
                changed(ctx);
                redraw = true;
            }
            None => {}
        }
        redraw
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        let n = HIST.with_borrow(|h| h.len());
        let (page, stride) = self.page();
        if n <= page {
            return false;
        }
        self.first = panel_kit::scroll(self.first, n, page, stride, if d > 0.0 { -1 } else { 1 });
        ctx.request_frame();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(text: &str, at: u64, pin: bool) -> Clip {
        Clip { text: text.into(), at, pin }
    }

    #[test]
    fn add_moves_duplicates_up_and_keeps_pins() {
        let mut v = vec![clip("b", 2, false), clip("a", 1, true)];
        add(&mut v, "a".into(), 3);
        assert_eq!(v, vec![clip("a", 3, true), clip("b", 2, false)]);
        add(&mut v, "c".into(), 4);
        assert_eq!(v[0], clip("c", 4, false));
    }

    #[test]
    fn prune_by_age_and_count_spares_pins() {
        let mut v = vec![clip("new", 9_000, false), clip("pinned", 0, true), clip("mid", 8_000, false), clip("old", 100, false)];
        assert!(prune(&mut v, 10_000, 5, 1));
        assert_eq!(v.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["new", "pinned", "mid"]);
        assert!(prune(&mut v, 10_000, 1, 1));
        assert_eq!(v.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["new", "pinned"]);
        assert!(!prune(&mut v, 10_000, 1, 1));
        assert_eq!(next_expiry(&v, 1), Some(9_000 + 3600));
    }

    #[test]
    fn dpapi_round_trip() {
        let secret = b"copied text";
        let enc = dpapi(secret, true).expect("encrypt");
        assert_ne!(&enc[..], &secret[..]);
        assert_eq!(dpapi(&enc, false).expect("decrypt"), secret);
    }

    #[test]
    fn card_lines_skip_blanks() {
        assert_eq!(lines("\n  a \n\n b\nc\nd", 3), vec!["a", "b", "c"]);
    }
}
