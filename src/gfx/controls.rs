//! Shared Fluent-style controls drawn with Direct2D: [`Slider`], [`Toggle`], [`Button`] (text or icon),
//! [`Segmented`], [`TextInput`] and [`Tooltip`]. Tabs, widgets, HUDs and feature windows use these instead of
//! drawing their own; colours come from the material palette (`c.pal`), so every surface themes them.
//!
//! Pattern: keep the control in your state, call `draw(c, rect, alpha)` every time you draw (it remembers the
//! rect for hit-testing), forward `pointer` / `wheel` / `key`, act on the returned [`Change`], and keep
//! frames coming while `animating()`. Pointer coordinates are the same local DIPs as the drawing rect.
//! Keyboard: set `focused = true` on the control that has focus (it draws a focus ring and takes keys); ask
//! the island for keys with `ctx.island.request_focus(true)` and describe the control to screen readers by
//! returning its `access()` from `Tab::access` (see `gfx::a11y`).

#![allow(dead_code)] // shared control set: not every control has a user in the foundation yet

use super::a11y::{Access, Role};
use super::anim::{Spring, SpringCfg};
use super::draw::{Canvas, Color, Font, Rect};
pub use crate::window::Key;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerKind {
    Move,
    Down,
    Up,
    Leave,
}

/// Pointer in local DIPs.
#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub x: f32,
    pub y: f32,
    pub kind: PointerKind,
}

/// What an input did to a control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Change {
    None,
    /// Only the look changed (hover, press, caret): redraw.
    Redraw,
    /// New value while interacting (slider drag, typing): apply it live.
    Value(f32),
    /// Done / activated (release, click, toggle, Enter): the final value.
    Commit(f32),
}

impl Change {
    /// The host should redraw.
    pub fn redraw(self) -> bool {
        self != Change::None
    }
}

/// Seconds since the previous draw (for springs stepped while drawing), clamped to one slow frame.
fn tick(last: &mut f64, now: f64) -> f32 {
    let dt = if *last <= 0.0 { 0.0 } else { (now - *last) as f32 };
    *last = now;
    dt.clamp(0.0, 0.05)
}

/// Readable ink on top of `c` (dark text on light fills).
fn ink_on(c: Color) -> Color {
    if 0.299 * c.r + 0.587 * c.g + 0.114 * c.b > 0.6 { Color::rgb(0x111111) } else { Color::WHITE }
}

fn focus_ring(c: &Canvas, r: Rect, radius: f32, alpha: f32) {
    c.stroke_rrect(r.inset(-3.0, -3.0), radius + 3.0, c.pal.fg.alpha(alpha), 1.5);
}

fn pressed_key(k: &Key) -> bool {
    k.ch == '\0' && (k.vk == VK_SPACE.0 || k.vk == VK_RETURN.0)
}

// ---- Slider -------------------------------------------------------------------------------------------

const KNOB: f32 = 6.0;
const KNOB_BIG: f32 = 8.0;
const TRACK_H: f32 = 4.0;
const HIT_H: f32 = 28.0;

/// Round-thumb slider (0..1). The thumb is ~12 DIP and springs to ~16 on hover/drag; the hit area is at least
/// 28 DIP tall and reaches past both ends by the thumb radius; click jumps, drag scrubs (the island captures
/// the pointer), wheel and arrow keys step; hovering shows the value in a tooltip above the thumb.
pub struct Slider {
    pub value: f32,
    /// Wheel notch / arrow key step.
    pub step: f32,
    pub focused: bool,
    /// Accessible name.
    pub name: String,
    /// Value text for the tooltip and screen readers.
    pub format: fn(f32) -> String,
    track: Rect,
    hover: bool,
    drag: bool,
    knob: Spring,
    last: f64,
}

impl Slider {
    pub fn new(name: impl Into<String>, value: f32) -> Self {
        Self {
            value: value.clamp(0.0, 1.0),
            step: 0.02,
            focused: false,
            name: name.into(),
            format: Slider::percent,
            track: Rect::default(),
            hover: false,
            drag: false,
            knob: Spring::new(KNOB, 0.05),
            last: 0.0,
        }
    }

    pub fn percent(v: f32) -> String {
        format!("{}%", (v * 100.0).round() as i32)
    }

    pub fn dragging(&self) -> bool {
        self.drag
    }

    pub fn hovered(&self) -> bool {
        self.hover
    }

    /// Where it takes the pointer: >= 28 DIP tall, past both ends by the big thumb radius.
    pub fn hit_rect(&self) -> Rect {
        let h = HIT_H.max(self.track.h);
        Rect::new(self.track.x - KNOB_BIG, self.track.cy() - h / 2.0, self.track.w + 2.0 * KNOB_BIG, h)
    }

    /// The value under pointer x.
    pub fn value_at(&self, x: f32) -> f32 {
        if self.track.w <= 0.0 { self.value } else { ((x - self.track.x) / self.track.w).clamp(0.0, 1.0) }
    }

    /// Sets the track rect without drawing, for hosts that draw their own track (music progress styles)
    /// but keep the shared hit area, click / drag / wheel / key behaviour.
    pub fn place(&mut self, r: Rect) {
        self.track = r;
    }

    /// `r`: the track runs along its vertical centre, full width.
    pub fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        self.track = r;
        let dt = tick(&mut self.last, c.time);
        self.knob.set(if self.hover || self.drag { KNOB_BIG } else { KNOB });
        self.knob.step(dt, SpringCfg::SMOOTH);
        let p = c.pal;
        let (cy, x) = (r.cy(), r.x + r.w * self.value);
        let track = Rect::new(r.x, cy - TRACK_H / 2.0, r.w, TRACK_H);
        if p.oled {
            c.stroke_rrect(track, TRACK_H / 2.0, p.fg3.alpha(alpha), 1.0);
        } else {
            c.fill_rrect(track, TRACK_H / 2.0, p.control.alpha(alpha));
        }
        c.fill_rrect(Rect::new(r.x, track.y, x - r.x, TRACK_H), TRACK_H / 2.0, p.accent.alpha(alpha));
        // Fluent thumb: an outer disc with the accent dot inside.
        let k = self.knob.value;
        let outer = if p.oled { Color::BLACK } else if p.light { Color::WHITE } else { Color::rgb(0x454545) };
        c.fill_circle(x, cy, k, outer.alpha(alpha));
        c.stroke_rrect(Rect::new(x - k, cy - k, 2.0 * k, 2.0 * k), k, p.hairline.alpha(alpha), 1.0);
        c.fill_circle(x, cy, k * 0.55, p.accent.alpha(alpha));
        if self.focused {
            focus_ring(c, self.hit_rect(), 4.0, alpha);
        }
        if self.hover || self.drag {
            Tooltip::draw(c, Rect::new(x - k, cy - k, 2.0 * k, 2.0 * k), &(self.format)(self.value), alpha);
        }
    }

    pub fn pointer(&mut self, p: Pointer) -> Change {
        let inside = self.hit_rect().contains(p.x, p.y);
        match p.kind {
            PointerKind::Down if inside => {
                self.drag = true;
                self.hover = true;
                self.value = self.value_at(p.x);
                Change::Value(self.value)
            }
            PointerKind::Move if self.drag => {
                self.value = self.value_at(p.x);
                Change::Value(self.value)
            }
            PointerKind::Up if self.drag => {
                self.drag = false;
                self.hover = inside;
                Change::Commit(self.value)
            }
            PointerKind::Leave if self.drag => {
                self.drag = false;
                self.hover = false;
                Change::Commit(self.value)
            }
            PointerKind::Leave => self.set_hover(false),
            PointerKind::Move | PointerKind::Up => self.set_hover(inside),
            PointerKind::Down => Change::None,
        }
    }

    fn set_hover(&mut self, on: bool) -> Change {
        if on == self.hover {
            return Change::None;
        }
        self.hover = on;
        Change::Redraw
    }

    /// Wheel notches (+ = up/right) while the pointer is over it (`hovered()`).
    pub fn wheel(&mut self, notches: f32) -> Change {
        self.nudge(notches * self.step)
    }

    fn nudge(&mut self, d: f32) -> Change {
        let v = (self.value + d).clamp(0.0, 1.0);
        if v == self.value {
            return Change::None;
        }
        self.value = v;
        Change::Commit(v)
    }

    pub fn key(&mut self, k: Key) -> Change {
        if !self.focused || k.ch != '\0' {
            return Change::None;
        }
        match VIRTUAL_KEY(k.vk) {
            VK_LEFT | VK_DOWN => self.nudge(-self.step),
            VK_RIGHT | VK_UP => self.nudge(self.step),
            VK_NEXT => self.nudge(-10.0 * self.step),
            VK_PRIOR => self.nudge(10.0 * self.step),
            VK_HOME => self.nudge(-1.0),
            VK_END => self.nudge(1.0),
            _ => Change::None,
        }
    }

    pub fn animating(&self) -> bool {
        !self.knob.settled()
    }

    pub fn access(&self) -> Access {
        Access { name: self.name.clone(), role: Role::Slider, value: Some((self.format)(self.value)) }
    }
}

// ---- Toggle -------------------------------------------------------------------------------------------

/// Fluent toggle switch (40 x 20 DIP), drawn at the left of the rect, vertically centred.
pub struct Toggle {
    pub on: bool,
    pub focused: bool,
    pub name: String,
    rect: Rect,
    hover: bool,
    press: bool,
    pos: Spring,
    last: f64,
}

impl Toggle {
    pub const SIZE: (f32, f32) = (40.0, 20.0);

    pub fn new(name: impl Into<String>, on: bool) -> Self {
        Self { on, focused: false, name: name.into(), rect: Rect::default(), hover: false, press: false, pos: Spring::new(if on { 1.0 } else { 0.0 }, 0.002), last: 0.0 }
    }

    pub fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let (w, h) = Self::SIZE;
        let sw = Rect::new(r.x, r.cy() - h / 2.0, w, h);
        self.rect = sw;
        let dt = tick(&mut self.last, c.time);
        self.pos.set(if self.on { 1.0 } else { 0.0 });
        self.pos.step(dt, SpringCfg::ISLAND);
        let p = c.pal;
        let t = self.pos.value;
        let knob_r = if self.press { 7.0 } else if self.hover { 6.5 } else { 6.0 };
        let kx = sw.x + 10.0 + t * (w - 20.0);
        if self.on {
            c.fill_rrect(sw, h / 2.0, p.accent.alpha(alpha));
            c.fill_circle(kx, sw.cy(), knob_r, ink_on(p.accent).alpha(alpha));
        } else {
            if self.hover && !p.oled {
                c.fill_rrect(sw, h / 2.0, p.control.alpha(alpha));
            }
            c.stroke_rrect(sw.inset(0.5, 0.5), h / 2.0 - 0.5, p.fg2.alpha(alpha), 1.0);
            c.fill_circle(kx, sw.cy(), knob_r - 1.0, p.fg2.alpha(alpha));
        }
        if self.focused {
            focus_ring(c, sw, h / 2.0, alpha);
        }
    }

    fn flip(&mut self) -> Change {
        self.on = !self.on;
        Change::Commit(if self.on { 1.0 } else { 0.0 })
    }

    pub fn pointer(&mut self, p: Pointer) -> Change {
        let inside = self.rect.inset(-4.0, -4.0).contains(p.x, p.y);
        let before = (self.hover, self.press);
        match p.kind {
            PointerKind::Down if inside => self.press = true,
            PointerKind::Up => {
                let click = self.press && inside;
                self.press = false;
                self.hover = inside;
                if click {
                    return self.flip();
                }
            }
            PointerKind::Leave => (self.hover, self.press) = (false, false),
            _ => self.hover = inside,
        }
        if before != (self.hover, self.press) { Change::Redraw } else { Change::None }
    }

    pub fn key(&mut self, k: Key) -> Change {
        if self.focused && pressed_key(&k) { self.flip() } else { Change::None }
    }

    pub fn animating(&self) -> bool {
        !self.pos.settled()
    }

    pub fn access(&self) -> Access {
        Access { name: self.name.clone(), role: Role::Toggle, value: Some(if self.on { "on" } else { "off" }.into()) }
    }
}

// ---- Button -------------------------------------------------------------------------------------------

/// Push button: text (standard or accent style) or an icon glyph (subtle until hovered).
pub struct Button {
    /// Text; for icon buttons the accessible name (not drawn).
    pub label: String,
    pub icon: Option<char>,
    pub accent: bool,
    pub enabled: bool,
    pub focused: bool,
    rect: Rect,
    hover: bool,
    press: bool,
}

impl Button {
    pub fn text(label: impl Into<String>) -> Self {
        Self { label: label.into(), icon: None, accent: false, enabled: true, focused: false, rect: Rect::default(), hover: false, press: false }
    }

    pub fn icon(glyph: char, name: impl Into<String>) -> Self {
        Self { icon: Some(glyph), ..Self::text(name) }
    }

    pub fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        self.rect = r;
        let p = c.pal;
        let a = alpha * if self.enabled { 1.0 } else { 0.45 };
        let state: f32 = if self.press { 0.7 } else if self.hover { 1.4 } else { 1.0 };
        let radius = if self.icon.is_some() { r.h.min(r.w) / 2.0 } else { 4.0 };
        let (fill, ink) = if self.accent { (p.accent, ink_on(p.accent)) } else { (p.control, p.fg) };
        let subtle = self.icon.is_some() && !self.accent;
        if p.oled && !self.accent {
            if !subtle || self.hover || self.press {
                c.stroke_rrect(r.inset(0.5, 0.5), radius, p.fg3.alpha(a * state.min(1.0)), 1.0);
            }
        } else if !subtle || self.hover || self.press {
            let f = if self.accent { fill.alpha(a * if self.press { 0.8 } else { 1.0 }) } else { fill.alpha(a * state) };
            c.fill_rrect(r, radius, f);
            if !self.accent {
                c.stroke_rrect(r.inset(0.5, 0.5), radius, p.hairline.alpha(a), 1.0);
            }
        }
        match self.icon {
            Some(g) => c.icon(g, r, (r.h * 0.45).clamp(12.0, 20.0), ink.alpha(a)),
            None => c.text(&self.label, r.inset(10.0, 0.0), Font::ui(13.0).center(), ink.alpha(a)),
        }
        if self.focused {
            focus_ring(c, r, radius, alpha);
        }
    }

    pub fn pointer(&mut self, p: Pointer) -> Change {
        if !self.enabled {
            return Change::None;
        }
        let inside = self.rect.contains(p.x, p.y);
        let before = (self.hover, self.press);
        match p.kind {
            PointerKind::Down if inside => self.press = true,
            PointerKind::Up => {
                let click = self.press && inside;
                self.press = false;
                self.hover = inside;
                if click {
                    return Change::Commit(1.0);
                }
            }
            PointerKind::Leave => (self.hover, self.press) = (false, false),
            _ => self.hover = inside,
        }
        if before != (self.hover, self.press) { Change::Redraw } else { Change::None }
    }

    pub fn key(&mut self, k: Key) -> Change {
        if self.enabled && self.focused && pressed_key(&k) { Change::Commit(1.0) } else { Change::None }
    }

    pub fn access(&self) -> Access {
        Access { name: self.label.clone(), role: Role::Button, value: None }
    }
}

// ---- Segmented ----------------------------------------------------------------------------------------

/// A row of mutually exclusive options with a sliding highlight.
pub struct Segmented {
    pub items: Vec<String>,
    pub selected: usize,
    pub focused: bool,
    pub name: String,
    rect: Rect,
    hover: Option<usize>,
    pos: Spring,
    last: f64,
}

impl Segmented {
    pub fn new(name: impl Into<String>, items: Vec<String>, selected: usize) -> Self {
        Self { items, selected, focused: false, name: name.into(), rect: Rect::default(), hover: None, pos: Spring::new(selected as f32, 0.002), last: 0.0 }
    }

    fn cell(&self, i: usize) -> Rect {
        let w = self.rect.w / self.items.len().max(1) as f32;
        Rect::new(self.rect.x + w * i as f32, self.rect.y, w, self.rect.h)
    }

    fn index_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.items.len()).find(|&i| self.cell(i).contains(x, y))
    }

    pub fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        self.rect = r;
        let dt = tick(&mut self.last, c.time);
        self.pos.set(self.selected as f32);
        self.pos.step(dt, SpringCfg::ISLAND);
        let p = c.pal;
        if p.oled {
            c.stroke_rrect(r.inset(0.5, 0.5), 4.0, p.fg3.alpha(alpha), 1.0);
        } else {
            c.fill_rrect(r, 4.0, p.control.alpha(alpha));
        }
        let w = r.w / self.items.len().max(1) as f32;
        let hl = Rect::new(r.x + w * self.pos.value, r.y, w, r.h).inset(2.0, 2.0);
        if p.oled {
            c.stroke_rrect(hl, 3.0, p.fg.alpha(alpha), 1.0);
        } else {
            c.fill_rrect(hl, 3.0, p.control.alpha(alpha * 2.2));
        }
        for i in 0..self.items.len() {
            let cell = self.cell(i);
            let ink = if i == self.selected { p.fg } else if self.hover == Some(i) { p.fg.alpha(0.85) } else { p.fg2 };
            c.text(&self.items[i], cell.inset(6.0, 0.0), Font::ui(13.0).center(), ink.alpha(alpha));
        }
        if self.focused {
            focus_ring(c, r, 4.0, alpha);
        }
    }

    fn select(&mut self, i: usize) -> Change {
        if i == self.selected || i >= self.items.len() {
            return Change::None;
        }
        self.selected = i;
        Change::Commit(i as f32)
    }

    pub fn pointer(&mut self, p: Pointer) -> Change {
        let at = if p.kind == PointerKind::Leave { None } else { self.index_at(p.x, p.y) };
        if p.kind == PointerKind::Up
            && let Some(i) = at
        {
            let c = self.select(i);
            if c != Change::None {
                return c;
            }
        }
        if at != self.hover {
            self.hover = at;
            return Change::Redraw;
        }
        Change::None
    }

    pub fn key(&mut self, k: Key) -> Change {
        if !self.focused || k.ch != '\0' {
            return Change::None;
        }
        match VIRTUAL_KEY(k.vk) {
            VK_LEFT if self.selected > 0 => self.select(self.selected - 1),
            VK_RIGHT => self.select(self.selected + 1),
            _ => Change::None,
        }
    }

    pub fn animating(&self) -> bool {
        !self.pos.settled()
    }

    pub fn access(&self) -> Access {
        Access { name: self.name.clone(), role: Role::Tabs, value: self.items.get(self.selected).cloned() }
    }
}

// ---- TextInput ----------------------------------------------------------------------------------------

/// Single-line text field. Characters arrive as `Key { ch, .. }` from WM_CHAR (IME results and surrogate
/// pairs are already combined by `window::translate`), editing keys as `Key { vk, .. }`. While focused, tell
/// the IME where the caret is: `ctx.island.ime_caret(field.caret_rect())` (or `window::set_ime_pos`).
/// shortcut: no mouse selection; Ctrl+A selects all, a click puts the caret at the end.
pub struct TextInput {
    pub text: String,
    pub placeholder: String,
    pub focused: bool,
    pub name: String,
    /// Caret position in chars.
    caret: usize,
    all: bool,
    rect: Rect,
    scroll: f32,
    caret_rect: Rect,
}

impl TextInput {
    pub fn new(name: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        let caret = text.chars().count();
        Self { text, placeholder: String::new(), focused: false, name: name.into(), caret, all: false, rect: Rect::default(), scroll: 0.0, caret_rect: Rect::default() }
    }

    /// Local DIPs of the caret as last drawn (IME window placement).
    pub fn caret_rect(&self) -> Rect {
        self.caret_rect
    }

    fn byte(&self, ch: usize) -> usize {
        self.text.char_indices().nth(ch).map_or(self.text.len(), |(b, _)| b)
    }

    fn insert(&mut self, s: &str) {
        if self.all {
            self.text.clear();
            self.caret = 0;
            self.all = false;
        }
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        let at = self.byte(self.caret);
        self.text.insert_str(at, &s);
        self.caret += s.chars().count();
    }

    /// Editing logic (pure; `paste` supplies clipboard text for Ctrl+V).
    pub fn edit(&mut self, k: Key, paste: impl FnOnce() -> Option<String>) -> Change {
        if k.ch != '\0' {
            if k.ch.is_control() || k.ctrl && !k.alt {
                return Change::None;
            }
            let mut b = [0u8; 4];
            self.insert(k.ch.encode_utf8(&mut b));
            return Change::Value(0.0);
        }
        let n = self.text.chars().count();
        let vk = VIRTUAL_KEY(k.vk);
        if self.all && matches!(vk, VK_BACK | VK_DELETE) {
            self.text.clear();
            (self.caret, self.all) = (0, false);
            return Change::Value(0.0);
        }
        match vk {
            VK_RETURN => return Change::Commit(0.0),
            VK_BACK if self.caret > 0 => {
                let from = if k.ctrl { word_start(&self.text, self.caret) } else { self.caret - 1 };
                let (a, b) = (self.byte(from), self.byte(self.caret));
                self.text.replace_range(a..b, "");
                self.caret = from;
                return Change::Value(0.0);
            }
            VK_DELETE if self.caret < n => {
                let (a, b) = (self.byte(self.caret), self.byte(self.caret + 1));
                self.text.replace_range(a..b, "");
                return Change::Value(0.0);
            }
            VK_LEFT => self.caret = if k.ctrl { word_start(&self.text, self.caret) } else { self.caret.saturating_sub(1) },
            VK_RIGHT => self.caret = (self.caret + 1).min(n),
            VK_HOME => self.caret = 0,
            VK_END => self.caret = n,
            VIRTUAL_KEY(0x41) if k.ctrl => {
                self.all = true;
                return Change::Redraw;
            }
            VIRTUAL_KEY(0x56) if k.ctrl => {
                return match paste() {
                    Some(s) => {
                        self.insert(&s);
                        Change::Value(0.0)
                    }
                    None => Change::None,
                };
            }
            _ => return Change::None,
        }
        self.all = false;
        Change::Redraw
    }

    pub fn key(&mut self, k: Key) -> Change {
        if !self.focused {
            return Change::None;
        }
        self.edit(k, clipboard_text)
    }

    pub fn pointer(&mut self, p: Pointer) -> Change {
        let inside = self.rect.contains(p.x, p.y);
        match p.kind {
            PointerKind::Down if inside => {
                self.focused = true;
                self.caret = self.text.chars().count();
                self.all = false;
                Change::Redraw
            }
            PointerKind::Down if self.focused => {
                self.focused = false;
                Change::Redraw
            }
            _ => Change::None,
        }
    }

    pub fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        self.rect = r;
        let p = c.pal;
        if !p.oled {
            c.fill_rrect(r, 4.0, p.control.alpha(alpha * if self.focused { 0.6 } else { 1.0 }));
        }
        c.stroke_rrect(r.inset(0.5, 0.5), 4.0, p.hairline.alpha(alpha), 1.0);
        if self.focused {
            c.fill_rrect(Rect::new(r.x + 1.0, r.b() - 2.0, r.w - 2.0, 2.0), 1.0, p.accent.alpha(alpha));
        }
        let f = Font::ui(13.0);
        let inner = r.inset(10.0, 0.0);
        if self.text.is_empty() {
            c.text(&self.placeholder, inner, f, p.fg3.alpha(alpha));
        }
        let prefix: String = self.text.chars().take(self.caret).collect();
        let cx = c.measure(&prefix, f).0;
        // Keep the caret inside the field.
        if cx - self.scroll > inner.w {
            self.scroll = cx - inner.w;
        } else if cx < self.scroll {
            self.scroll = cx;
        }
        let Some(clip) = c.island_geometry(inner, 0.0, false, 0.0, super::draw::Edge::Top) else { return };
        let (text, scroll, all, focused) = (self.text.clone(), self.scroll, self.all, self.focused);
        c.clip(&clip, 1.0, |c| {
            if all && !text.is_empty() {
                let w = c.measure(&text, f).0;
                c.fill_rect(Rect::new(inner.x - scroll, inner.cy() - 9.0, w, 18.0), p.accent.alpha(0.35 * alpha));
            }
            c.text(&text, Rect::new(inner.x - scroll, r.y, 10_000.0, r.h), f, p.fg.alpha(alpha));
            if focused {
                c.line(inner.x - scroll + cx, inner.cy() - 8.0, inner.x - scroll + cx, inner.cy() + 8.0, 1.0, p.fg.alpha(alpha));
            }
        });
        self.caret_rect = Rect::new(inner.x - scroll + cx, inner.cy() - 9.0, 1.0, 18.0);
    }

    pub fn access(&self) -> Access {
        Access { name: self.name.clone(), role: Role::Edit, value: Some(self.text.clone()) }
    }
}

/// Start of the word before char index `at` (Ctrl+Backspace / Ctrl+Left).
fn word_start(s: &str, at: usize) -> usize {
    let chars: Vec<char> = s.chars().take(at).collect();
    let mut i = chars.len();
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    while i > 0 && !chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i
}

/// Unicode text on the clipboard.
pub fn clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    unsafe {
        OpenClipboard(None).ok()?;
        let out = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
            let mem = HGLOBAL(h.0);
            let p = GlobalLock(mem) as *const u16;
            if p.is_null() {
                return None;
            }
            let mut n = 0;
            while *p.add(n) != 0 && n < 1 << 20 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            let _ = GlobalUnlock(mem);
            Some(s)
        });
        let _ = CloseClipboard();
        out
    }
}

// ---- Tooltip ------------------------------------------------------------------------------------------

/// A small Fluent tooltip, drawn above `anchor` (below when there is no room).
pub struct Tooltip;

impl Tooltip {
    pub fn draw(c: &mut Canvas, anchor: Rect, text: &str, alpha: f32) {
        if text.is_empty() {
            return;
        }
        let (w, h) = Self::size(c, text);
        let y = if anchor.y - h - 6.0 >= 0.0 { anchor.y - h - 6.0 } else { anchor.b() + 6.0 };
        Self::at(c, Rect::new(anchor.cx() - w / 2.0, y, w, h), text, alpha);
    }

    /// Size of the tooltip for `text`, DIPs.
    pub fn size(c: &Canvas, text: &str) -> (f32, f32) {
        (c.measure(text, Font::ui(12.0).center()).0 + 16.0, 24.0)
    }

    /// Draws the tooltip in `r` (text ellipsised when `r` is narrower than [`Tooltip::size`]).
    pub fn at(c: &mut Canvas, r: Rect, text: &str, alpha: f32) {
        let p = c.pal;
        let bg = if p.oled { Color::BLACK } else if p.light { Color::rgb(0xf9f9f9) } else { Color::rgb(0x2c2c2c) };
        c.fill_rrect(r, 4.0, bg.alpha(alpha));
        c.stroke_rrect(r.inset(0.5, 0.5), 4.0, p.hairline.alpha(alpha), 1.0);
        c.text(text, r.inset(8.0, 0.0), Font::ui(12.0).center(), p.fg.alpha(alpha));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(vk: VIRTUAL_KEY) -> Key {
        Key { vk: vk.0, ch: '\0', ctrl: false, shift: false, alt: false }
    }
    fn ch(c: char) -> Key {
        Key { vk: 0, ch: c, ctrl: false, shift: false, alt: false }
    }
    fn ptr(x: f32, y: f32, kind: PointerKind) -> Pointer {
        Pointer { x, y, kind }
    }

    #[test]
    fn slider_hit_area_and_drag() {
        let mut s = Slider::new("Volume", 0.5);
        s.track = Rect::new(100.0, 50.0, 200.0, 4.0);
        let hit = s.hit_rect();
        assert!(hit.h >= 28.0 && hit.x <= 100.0 - KNOB_BIG && hit.r() >= 300.0 + KNOB_BIG);
        assert_eq!(s.pointer(ptr(150.0, 40.0, PointerKind::Down)), Change::Value(0.25));
        // Keeps scrubbing far outside the bar (pointer captured), clamped.
        assert_eq!(s.pointer(ptr(900.0, 400.0, PointerKind::Move)), Change::Value(1.0));
        assert_eq!(s.pointer(ptr(-50.0, 52.0, PointerKind::Move)), Change::Value(0.0));
        assert_eq!(s.pointer(ptr(-50.0, 52.0, PointerKind::Up)), Change::Commit(0.0));
        assert!(!s.dragging());
        assert_eq!(s.pointer(ptr(150.0, 10.0, PointerKind::Down)), Change::None, "outside the hit area");
        assert_eq!(s.wheel(1.0), Change::Commit(0.02));
        assert_eq!(s.key(key(VK_RIGHT)), Change::None, "keys only when focused");
        s.focused = true;
        assert_eq!(s.key(key(VK_END)), Change::Commit(1.0));
        assert_eq!(s.key(key(VK_UP)), Change::None, "already at the end");
        assert_eq!(s.access().value.as_deref(), Some("100%"));
    }

    #[test]
    fn toggle_clicks_and_keys() {
        let mut t = Toggle::new("Wi-Fi", false);
        t.rect = Rect::new(0.0, 0.0, 40.0, 20.0);
        assert_eq!(t.pointer(ptr(10.0, 10.0, PointerKind::Down)), Change::Redraw);
        assert_eq!(t.pointer(ptr(10.0, 10.0, PointerKind::Up)), Change::Commit(1.0));
        t.pointer(ptr(10.0, 10.0, PointerKind::Down));
        assert_eq!(t.pointer(ptr(200.0, 10.0, PointerKind::Up)), Change::Redraw, "released outside: no toggle");
        assert!(t.on);
        t.focused = true;
        assert_eq!(t.key(key(VK_SPACE)), Change::Commit(0.0));
    }

    #[test]
    fn segmented_selects() {
        let mut s = Segmented::new("Shape", vec!["a".into(), "b".into(), "c".into()], 0);
        s.rect = Rect::new(0.0, 0.0, 300.0, 30.0);
        assert_eq!(s.pointer(ptr(250.0, 10.0, PointerKind::Up)), Change::Commit(2.0));
        s.focused = true;
        assert_eq!(s.key(key(VK_RIGHT)), Change::None);
        assert_eq!(s.key(key(VK_LEFT)), Change::Commit(1.0));
    }

    #[test]
    fn text_input_edits() {
        let mut t = TextInput::new("Name", "");
        let none = || None;
        for c in "héllo 😀 w".chars() {
            assert_eq!(t.edit(ch(c), none), Change::Value(0.0));
        }
        assert_eq!(t.text, "héllo 😀 w");
        assert_eq!(t.edit(Key { ctrl: true, ..key(VK_BACK) }, none), Change::Value(0.0));
        assert_eq!(t.text, "héllo 😀 ");
        t.edit(key(VK_BACK), none);
        t.edit(key(VK_BACK), none);
        assert_eq!(t.text, "héllo ");
        t.edit(key(VK_HOME), none);
        t.edit(key(VK_DELETE), none);
        assert_eq!(t.text, "éllo ");
        t.edit(key(VK_RIGHT), none);
        t.edit(ch('X'), none);
        assert_eq!(t.text, "éXllo ");
        assert_eq!(t.edit(Key { ctrl: true, ..ch('a') }, none), Change::None, "Ctrl+letter chars are not text");
        t.edit(Key { ctrl: true, ..key(VIRTUAL_KEY(0x41)) }, none);
        t.edit(Key { ctrl: true, ..key(VIRTUAL_KEY(0x56)) }, || Some("pasted\nline".into()));
        assert_eq!(t.text, "pastedline");
        assert_eq!(t.edit(key(VK_RETURN), none), Change::Commit(0.0));
    }
}
