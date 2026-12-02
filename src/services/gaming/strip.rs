//! The gamer strip's window and drawing: our own topmost, layered, click-through, non-activating window
//! (never a child of, or attached to, the game; DWM composites it above borderless / windowed games).
//! Created when the strip shows and destroyed when it hides.

use super::fmt::{self, Kind};
use crate::gfx::{Canvas, Color, Font, Gpu, Rect};
use crate::settings::StripBackground;
use crate::window::{Opts, Window};
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE};

pub const OWNER: &str = "gaming.strip";
pub const H: f32 = 26.0;
const PAD: f32 = 12.0;
const GAP: f32 = 14.0;
const LABEL_GAP: f32 = 5.0;
/// Usage bar: 4 px spacing + 18 px bar.
const BAR: f32 = 22.0;

fn label_font() -> Font {
    Font::ui(10.5).semibold()
}
fn value_font() -> Font {
    Font::mono(12.0).semibold()
}

/// One readout: a short label (or a glyph), a value and an optional load for its usage bar.
pub struct Item {
    pub kind: Kind,
    pub label: &'static str,
    pub glyph: Option<char>,
    pub value: String,
    /// Width reserved in characters, so the strip does not jitter as digits change.
    pub min_chars: usize,
    pub load: Option<f32>,
}

struct Placed {
    item: Item,
    x: f32,
    label_w: f32,
    value_w: f32,
}

/// What the strip shows.
pub enum Content {
    Stats(Vec<Item>, bool),
    /// A reminder / timer over a game: glyph, title, body.
    Notice(char, String, String),
}

pub struct Layout {
    items: Vec<Placed>,
    bars: bool,
    notice: Option<(char, String, String)>,
    pub w: f32,
}

impl Layout {
    /// Everything visible, for "did anything change since the last frame".
    pub fn key(&self) -> String {
        let mut k = format!("{}|{}|{:?}", self.w, self.bars, self.notice);
        for p in &self.items {
            k += &format!("|{:?}{}{:?}", p.item.kind, p.item.value, p.item.load.map(|l| l.round() as i32));
        }
        k
    }
}

/// Lays `content` out in at most `max` DIPs (the strip shrinks to fit what is kept).
pub fn layout(c: &Canvas, content: Content, max: f32) -> Layout {
    match content {
        Content::Notice(g, title, body) => {
            let tw = c.measure(&title, Font::ui(12.0).semibold()).0;
            let bw = c.measure(&body, Font::ui(12.0)).0;
            let w = (PAD + 18.0 + 8.0 + tw + if body.is_empty() { 0.0 } else { 10.0 + bw } + PAD).min(max).ceil();
            Layout { items: Vec::new(), bars: false, notice: Some((g, title, body)), w }
        }
        Content::Stats(items, bars) => {
            let widths: Vec<(Kind, f32, f32)> = items
                .iter()
                .map(|i| {
                    let lw = match i.glyph {
                        Some(_) => 12.0,
                        None if i.label.is_empty() => 0.0,
                        None => c.measure(i.label, label_font()).0,
                    };
                    let n = i.value.chars().count().max(i.min_chars);
                    let vw = c.measure(&"0".repeat(n), value_font()).0;
                    (i.kind, lw, vw)
                })
                .collect();
            let sizes: Vec<(Kind, f32)> = widths.iter().map(|(k, lw, vw)| (*k, lw + if *lw > 0.0 { LABEL_GAP } else { 0.0 } + vw)).collect();
            let (bars, keep, w) = fmt::fit(&sizes, bars, BAR, GAP, PAD, max);
            let mut x = PAD;
            let mut placed = Vec::new();
            for ((item, (_, lw, vw)), k) in items.into_iter().zip(widths).zip(keep) {
                if !k {
                    continue;
                }
                let span = lw + if lw > 0.0 { LABEL_GAP } else { 0.0 } + vw + if bars && item.kind.has_bar() { BAR } else { 0.0 };
                placed.push(Placed { item, x, label_w: lw, value_w: vw });
                x += span + GAP;
            }
            Layout { items: placed, bars, notice: None, w: w.ceil() }
        }
    }
}

/// Text with a soft dark halo when there is no background behind it.
fn text(c: &Canvas, s: &str, r: Rect, f: Font, col: Color, halo: bool) {
    if halo {
        for (dx, dy) in [(0.0, 1.0), (1.0, 0.0), (-1.0, 0.0), (0.0, -1.0), (0.5, 1.5)] {
            c.text(s, r.offset(dx, dy), f, Color::BLACK.alpha(0.4 * col.a));
        }
    }
    c.text(s, r, f, col);
}

fn bar_colour(c: &Canvas, load: f32) -> Color {
    match fmt::level(load) {
        2 => Color::rgb(0xF1707A),
        1 => Color::rgb(0xFFB900),
        _ if c.pal.accent == Color::WHITE => c.pal.fg.alpha(0.9),
        _ => c.pal.accent,
    }
}

pub fn draw(c: &mut Canvas, l: &Layout, bg: StripBackground) {
    let body = Rect::new(0.0, 0.0, l.w, H);
    let p = c.pal;
    match bg {
        StripBackground::Black => {
            c.fill_rrect(body, H / 2.0, Color::BLACK);
            c.stroke_rrect(body.inset(0.5, 0.5), H / 2.0 - 0.5, p.hairline, 1.0);
        }
        // No capture of what is behind (anti-cheat: nothing of the game is ever read): a tinted, lit pane.
        StripBackground::Glass => {
            c.fill_rrect(body, H / 2.0, Color::rgba(0.06, 0.06, 0.08, 0.55));
            if let Some(b) = c.linear((0.0, 0.0), (0.0, H), &[(0.0, Color::WHITE.alpha(0.16)), (0.6, Color::WHITE.alpha(0.03)), (1.0, Color::WHITE.alpha(0.06))]) {
                c.fill_rrect_with(body, H / 2.0, &b);
            }
            c.stroke_rrect(body.inset(0.5, 0.5), H / 2.0 - 0.5, Color::WHITE.alpha(0.24), 1.0);
        }
        StripBackground::None => {}
    }
    let halo = bg == StripBackground::None;
    if let Some((g, title, body_text)) = &l.notice {
        let x = PAD;
        if halo {
            text(c, &g.to_string(), Rect::new(x, 0.0, 18.0, H), Font::icon(14.0), p.fg, true);
        } else {
            c.icon(*g, Rect::new(x, 0.0, 18.0, H), 14.0, p.fg);
        }
        let tw = c.measure(title, Font::ui(12.0).semibold()).0.min(l.w - x - 26.0 - PAD);
        text(c, title, Rect::new(x + 26.0, 0.0, tw, H), Font::ui(12.0).semibold(), p.fg, halo);
        let bx = x + 26.0 + tw + 10.0;
        if !body_text.is_empty() && bx < l.w - PAD {
            text(c, body_text, Rect::new(bx, 0.0, l.w - PAD - bx, H), Font::ui(12.0), p.fg2, halo);
        }
        return;
    }
    for pl in &l.items {
        let i = &pl.item;
        let mut x = pl.x;
        match i.glyph {
            Some(g) => text(c, &g.to_string(), Rect::new(x, 0.0, pl.label_w, H), Font::icon(11.0), p.fg2, halo),
            None => text(c, i.label, Rect::new(x, 0.0, pl.label_w, H), label_font(), p.fg2, halo),
        }
        if pl.label_w > 0.0 {
            x += pl.label_w + LABEL_GAP;
        }
        text(c, &i.value, Rect::new(x, 0.0, pl.value_w + 1.0, H), value_font(), p.fg, halo);
        x += pl.value_w;
        if l.bars
            && i.kind.has_bar()
            && let Some(load) = i.load
        {
            let r = Rect::new(x + 4.0, H / 2.0 - 2.0, BAR - 4.0, 4.0);
            c.fill_rrect(r, 2.0, p.fg3.alpha(if halo { 0.8 } else { 0.5 }));
            let fill = (load / 100.0).clamp(0.0, 1.0);
            if fill > 0.0 {
                c.fill_rrect(Rect::new(r.x, r.y, (r.w * fill).max(r.h), r.h), 2.0, bar_colour(c, load));
            }
        }
    }
}

/// The strip window and what it last showed.
pub struct Strip {
    pub win: Window,
    pub rect: RECT,
    /// Key of the last drawn frame (nothing is presented while it stays the same).
    pub drawn: String,
    pub hidden: bool,
}

impl Strip {
    pub fn new(gpu: &Gpu, hide_from_captures: bool) -> windows::core::Result<Strip> {
        let win = Window::new(gpu, Opts { owner: OWNER, topmost: true, click_through: true, parent: None })?;
        unsafe {
            let _ = SetWindowDisplayAffinity(win.hwnd, if hide_from_captures { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
        }
        Ok(Strip { win, rect: RECT::default(), drawn: String::new(), hidden: true })
    }
}
