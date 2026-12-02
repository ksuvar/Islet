//! Widgets tab: the widgets in `widgets.island` (in that order) as a two-column grid of tiles (`WIDE` widgets
//! take a whole row), scrolled by the wheel when there are more than three rows. Dragging a tile out of the
//! card and letting go puts a copy on the desktop (`widgets::desktop`). While the tab is visible a 1 s timer
//! checks the widgets' `stamp()`s and redraws only when one changed; nothing runs while it is hidden.

use super::{Key, Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Action, Event};
use crate::gfx::controls::{Button, Change};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::Settings;
use crate::widgets::{self, TILE, WIDE, Widget};

const TICK: &str = "widgets.tab.tick";
const GAP: f32 = 8.0;
const PAD: f32 = 8.0;
const W: f32 = WIDE.0 + 2.0 * PAD;
const ROWS: usize = 3;
const VK_ESCAPE: u16 = 0x1B;

/// Tile rects (origin = content top-left, no scroll) for widgets of the given sizes, and the row count.
fn layout(sizes: &[(f32, f32)]) -> (Vec<Rect>, usize) {
    let mut out = Vec::with_capacity(sizes.len());
    let (mut row, mut col) = (0usize, 0usize);
    for &(w, h) in sizes {
        let wide = w > TILE.0 + 1.0;
        if wide && col > 0 {
            row += 1;
            col = 0;
        }
        let x = PAD + col as f32 * (TILE.0 + GAP);
        out.push(Rect::new(x, row as f32 * (TILE.1 + GAP), if wide { WIDE.0 } else { TILE.0 }, h.min(TILE.1)));
        if wide || col == 1 {
            row += 1;
            col = 0;
        } else {
            col = 1;
        }
    }
    (out, row + usize::from(col > 0))
}

fn rows_height(rows: usize) -> f32 {
    rows as f32 * TILE.1 + rows.saturating_sub(1) as f32 * GAP
}

pub struct Widgets {
    ids: Vec<String>,
    items: Vec<Box<dyn Widget>>,
    stamps: Vec<u64>,
    rects: Vec<Rect>,
    rows: usize,
    scroll: usize,
    /// Last content rect drawn (pointer space).
    r: Rect,
    hover: Option<usize>,
    /// Pressed tile and where the press started.
    press: Option<(usize, f32, f32)>,
    out: bool,
    focus: Option<usize>,
    visible: bool,
    add: Button,
}

impl Default for Widgets {
    fn default() -> Self {
        Self {
            ids: Vec::new(),
            items: Vec::new(),
            stamps: Vec::new(),
            rects: Vec::new(),
            rows: 0,
            scroll: 0,
            r: Rect::default(),
            hover: None,
            press: None,
            out: false,
            focus: None,
            visible: false,
            add: Button::text(t("w.tab.add")),
        }
    }
}

impl Widgets {
    fn sync(&mut self, ctx: &mut Ctx) {
        let ids = ctx.settings().widgets.island.clone();
        if ids == self.ids {
            return;
        }
        self.blur(ctx);
        self.items = ids.iter().filter_map(|id| widgets::make(id)).collect();
        let all = Event::SettingsChanged(vec![String::new()]);
        for w in &mut self.items {
            w.on_event(ctx, &all);
            if self.visible {
                w.shown(ctx, true);
            }
        }
        self.ids = ids;
        let sizes: Vec<_> = self.items.iter().map(|w| w.size()).collect();
        (self.rects, self.rows) = layout(&sizes);
        self.scroll = self.scroll.min(self.rows.saturating_sub(ROWS));
        self.stamps = self.items.iter().map(|w| w.stamp()).collect();
        (self.hover, self.press) = (None, None);
        ctx.request_frame();
    }

    /// Tile `i` in pointer space (scrolled), if it is in view.
    fn tile(&self, i: usize) -> Option<Rect> {
        let r = self.rects.get(i)?.offset(self.r.x, self.r.y - self.scroll as f32 * (TILE.1 + GAP));
        (r.y >= self.r.y - 1.0 && r.b() <= self.r.b() + 1.0).then_some(r)
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.items.len()).find(|&i| self.tile(i).is_some_and(|r| r.contains(x, y)))
    }

    fn local(&self, i: usize, p: Pointer) -> Pointer {
        let r = self.tile(i).unwrap_or_default();
        Pointer { x: p.x - r.x, y: p.y - r.y, kind: p.kind }
    }

    fn blur(&mut self, ctx: &mut Ctx) {
        if let Some(i) = self.focus.take() {
            if let Some(w) = self.items.get_mut(i) {
                w.blur(ctx);
            }
            ctx.island.request_focus(false);
        }
    }

    /// After input to tile `i`: take keyboard focus while it shows a caret, give it back otherwise.
    fn follow_caret(&mut self, ctx: &mut Ctx, i: usize) {
        match self.items[i].caret() {
            Some(c) => {
                if self.focus.is_some_and(|f| f != i) {
                    self.blur(ctx);
                }
                if self.focus != Some(i) {
                    self.focus = Some(i);
                    ctx.island.request_focus(true);
                }
                if let Some(r) = self.tile(i) {
                    ctx.island.ime_caret(c.offset(r.x, r.y));
                }
            }
            _ if self.focus == Some(i) => {
                self.focus = None;
                ctx.island.request_focus(false);
            }
            _ => {}
        }
    }

    fn restamp(&mut self, ctx: &mut Ctx) {
        let mut changed = false;
        for (w, s) in self.items.iter().zip(self.stamps.iter_mut()) {
            let n = w.stamp();
            changed |= n != *s;
            *s = n;
        }
        if changed && self.visible {
            ctx.request_frame();
        }
    }
}

impl Tab for Widgets {
    fn id(&self) -> &'static str {
        "widgets"
    }
    fn icon(&self) -> char {
        '\u{ECA5}'
    }
    fn title(&self) -> &'static str {
        "tab.widgets"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.widgets_tab
    }
    fn size(&self) -> (f32, f32) {
        if self.items.is_empty() { (W, TILE.1) } else { (W, rows_height(self.rows.min(ROWS)) + PAD) }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        // Also builds the widgets on the first event, so they hear actions before the tab was ever shown.
        if ctx.settings().widgets.island != self.ids {
            self.sync(ctx);
        }
        if let Event::Timer(TICK) = ev {
            self.restamp(ctx);
            return;
        }
        for w in &mut self.items {
            w.on_event(ctx, ev);
        }
        self.restamp(ctx);
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.sync(ctx);
            ctx.timers.set(TICK, 1000, true);
        } else {
            ctx.timers.kill(TICK);
            self.blur(ctx);
            (self.hover, self.press, self.out) = (None, None, false);
        }
        for w in &mut self.items {
            w.shown(ctx, visible);
        }
        // A widget that asked for the keyboard while hidden (New reminder) gets it now.
        if let Some(i) = self.items.iter().position(|w| w.caret().is_some()).filter(|_| visible) {
            self.follow_caret(ctx, i);
        }
        self.restamp(ctx);
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = Rect::new(r.x, r.y, r.w, rows_height(self.rows.min(ROWS)).max(TILE.1));
        let p = c.pal;
        if self.items.is_empty() {
            c.text(t("w.tab.empty"), Rect::new(r.x + 16.0, r.y + 22.0, r.w - 32.0, 22.0), Font::ui(14.0).semibold().center(), p.fg.alpha(a));
            self.add.draw(c, Rect::new(r.cx() - 80.0, r.y + 58.0, 160.0, 32.0), a);
            return;
        }
        for i in 0..self.items.len() {
            let Some(tr) = self.tile(i) else { continue };
            // A tile being dragged out of the card fades to show it will leave.
            let ta = if self.out && self.press.is_some_and(|(pi, ..)| pi == i) { a * 0.4 } else { a };
            widgets::panel(c, tr, ta);
            let w = &mut self.items[i];
            let local = Rect::new(0.0, 0.0, tr.w, tr.h);
            widgets::translated(c, tr.x, tr.y, |c| w.draw(c, local, ta));
        }
        let max = self.rows.saturating_sub(ROWS);
        if max > 0 {
            // A thin scroll indicator on the right edge.
            let h = self.r.h * ROWS as f32 / self.rows as f32;
            let y = self.r.y + (self.r.h - h) * self.scroll as f32 / max as f32;
            c.fill_rrect(Rect::new(r.r() - 4.0, y, 2.0, h), 1.0, p.fg3.alpha(a));
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        if self.items.is_empty() {
            let ch = self.add.pointer(p);
            if let Change::Commit(_) = ch {
                ctx.emit(Event::Action(Action::OpenSettings));
            }
            return ch.redraw();
        }
        let mut redraw = false;
        if let Some((i, x0, y0)) = self.press {
            let far = (p.x - x0).hypot(p.y - y0) > 24.0;
            let out = far && !self.r.inset(-4.0, -4.0).contains(p.x, p.y);
            if out != self.out {
                self.out = out;
                redraw = true;
            }
            if p.kind == PointerKind::Up {
                self.press = None;
                if self.out {
                    self.out = false;
                    // Cancel the press inside the widget, then hand a copy to the desktop host.
                    let leave = Pointer { x: -1.0, y: -1.0, kind: PointerKind::Leave };
                    self.items[i].pointer(ctx, leave);
                    ctx.emit(Event::Custom("widgets.to_desktop", serde_json::json!({ "id": self.items[i].id() })));
                    return true;
                }
            }
            let lp = self.local(i, p);
            redraw |= self.items[i].pointer(ctx, lp);
            if p.kind == PointerKind::Up {
                self.follow_caret(ctx, i);
            }
            return redraw;
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.hit(p.x, p.y) };
        if hit != self.hover {
            if let Some(old) = self.hover {
                let leave = Pointer { x: -1.0, y: -1.0, kind: PointerKind::Leave };
                redraw |= self.items[old].pointer(ctx, leave);
            }
            self.hover = hit;
        }
        if p.kind == PointerKind::Down {
            if self.focus.is_some() && self.focus != hit {
                self.blur(ctx);
                redraw = true;
            }
            if let Some(i) = hit {
                self.press = Some((i, p.x, p.y));
            }
        }
        if let Some(i) = hit {
            let lp = self.local(i, p);
            redraw |= self.items[i].pointer(ctx, lp);
            if p.kind != PointerKind::Move {
                self.follow_caret(ctx, i);
            }
        }
        redraw
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        if let Some(i) = self.hover
            && self.items[i].wheel(ctx, d)
        {
            return true;
        }
        let max = self.rows.saturating_sub(ROWS);
        if max == 0 {
            return false;
        }
        self.scroll = if d > 0.0 { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
        self.hover = None;
        ctx.request_frame();
        true
    }

    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool {
        let Some(i) = self.focus else { return false };
        if k.vk == VK_ESCAPE {
            self.blur(ctx);
            return true;
        }
        let redraw = self.items[i].key(ctx, k);
        self.follow_caret(ctx, i);
        if redraw {
            ctx.request_frame();
        }
        true
    }

    fn animating(&self) -> bool {
        self.visible && self.items.iter().any(|w| w.animating())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_layout() {
        let (r, rows) = layout(&[TILE, TILE, TILE]);
        assert_eq!(rows, 2);
        assert_eq!((r[0].x, r[0].y), (PAD, 0.0));
        assert_eq!((r[1].x, r[1].y), (PAD + TILE.0 + GAP, 0.0));
        assert_eq!((r[2].x, r[2].y), (PAD, TILE.1 + GAP));
        // A wide widget after a lone tile starts its own row; the next tile goes below it.
        let (r, rows) = layout(&[TILE, WIDE, TILE]);
        assert_eq!(rows, 3);
        assert_eq!((r[1].x, r[1].y, r[1].w), (PAD, TILE.1 + GAP, WIDE.0));
        assert_eq!(r[2].y, 2.0 * (TILE.1 + GAP));
        assert_eq!(layout(&[]).1, 0);
        assert_eq!(rows_height(2), 2.0 * TILE.1 + GAP);
    }
}
