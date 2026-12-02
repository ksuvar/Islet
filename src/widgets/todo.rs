//! To-do: a short list kept in `widgets.todos`. "+" opens a field (Enter adds), the circle ticks an item
//! off, the × on a hovered row deletes it, the wheel scrolls a long list.

use super::Widget;
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::controls::{Button, Change, TextInput};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Key, Pointer, PointerKind};
use crate::settings::TodoItem;

const ROW: f32 = 20.0;

pub struct Todo {
    items: Vec<TodoItem>,
    add: Button,
    field: Option<TextInput>,
    scroll: usize,
    hover: Option<usize>,
}

impl Default for Todo {
    fn default() -> Self {
        Self { items: Vec::new(), add: Button::icon('\u{E710}', t("w.todo.add")), field: None, scroll: 0, hover: None }
    }
}

/// Rows that fit: fewer while the add field is open.
fn visible_rows(adding: bool) -> usize {
    if adding { 2 } else { 4 }
}

impl Todo {
    fn store(&self, ctx: &mut Ctx) {
        let v = self.items.clone();
        ctx.update_settings("widgets.todos", |s| s.widgets.todos = v);
    }
    fn row_rect(&self, r: Rect, i: usize) -> Rect {
        Rect::new(r.x + 8.0, r.y + 32.0 + (i - self.scroll) as f32 * ROW, r.w - 16.0, ROW)
    }
    fn commit_field(&mut self, ctx: &mut Ctx) {
        if let Some(f) = self.field.take() {
            let text = f.text.trim().to_string();
            if !text.is_empty() {
                self.items.push(TodoItem { text, done: false });
                self.store(ctx);
            }
        }
    }
}

impl Widget for Todo {
    fn id(&self) -> &'static str {
        "todo"
    }
    fn name(&self) -> &'static str {
        "w.todo.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets.todos")
        {
            self.items = ctx.settings().widgets.todos.clone();
            self.scroll = self.scroll.min(self.items.len().saturating_sub(1));
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(self.items.iter().map(|i| (&i.text, i.done)).collect::<Vec<_>>(), self.field.is_some(), self.scroll))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let open = self.items.iter().filter(|i| !i.done).count();
        let title = if open > 0 { format!("{} · {open}", t("w.todo.name")) } else { t("w.todo.name").to_string() };
        c.text(&title, Rect::new(r.x + 14.0, r.y + 6.0, r.w - 60.0, 22.0), Font::ui(13.0).semibold(), p.fg.alpha(a));
        self.add.draw(c, Rect::new(r.r() - 34.0, r.y + 5.0, 24.0, 24.0), a);
        let rows = visible_rows(self.field.is_some());
        if self.items.is_empty() && self.field.is_none() {
            c.text(t("w.todo.empty"), Rect::new(r.x + 14.0, r.y + 46.0, r.w - 28.0, 22.0), Font::ui(12.0), p.fg2.alpha(a));
        }
        for i in self.scroll..(self.scroll + rows).min(self.items.len()) {
            let it = &self.items[i];
            let rr = self.row_rect(r, i);
            let ink = if it.done { p.fg3 } else { p.fg };
            c.icon(if it.done { '\u{E73A}' } else { '\u{E739}' }, Rect::new(rr.x, rr.y, 20.0, ROW), 13.0, if it.done { p.accent } else { p.fg2 }.alpha(a));
            c.text(&it.text, Rect::new(rr.x + 24.0, rr.y, rr.w - 46.0, ROW), Font::ui(12.0), ink.alpha(a));
            if it.done {
                let w = c.measure(&it.text, Font::ui(12.0)).0.min(rr.w - 46.0);
                c.line(rr.x + 24.0, rr.cy() + 0.5, rr.x + 24.0 + w, rr.cy() + 0.5, 1.0, p.fg3.alpha(a));
            }
            if self.hover == Some(i) {
                c.icon('\u{E711}', Rect::new(rr.r() - 20.0, rr.y, 20.0, ROW), 10.0, p.fg2.alpha(a));
            }
        }
        let more = self.items.len().saturating_sub(self.scroll + rows);
        if more > 0 && self.field.is_none() {
            c.text(&format!("+{more}"), Rect::new(r.r() - 60.0, r.y + 6.0, 22.0, 22.0), Font::ui(11.0).right(), p.fg3.alpha(a));
        }
        if let Some(f) = &mut self.field {
            f.placeholder = t("w.todo.hint").into();
            f.draw(c, Rect::new(r.x + 10.0, r.b() - 38.0, r.w - 20.0, 30.0), a);
        }
    }
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if let Change::Commit(_) = self.add.pointer(p) {
            if self.field.is_some() {
                self.commit_field(ctx);
            } else {
                let mut f = TextInput::new(t("w.todo.add"), "");
                f.focused = true;
                self.field = Some(f);
            }
            return true;
        }
        if let Some(f) = &mut self.field {
            redraw |= f.pointer(p).redraw();
            if p.kind == PointerKind::Down && !f.focused {
                self.commit_field(ctx);
                redraw = true;
            }
        }
        // Rows: hover, tick, delete. Row geometry uses the draw rect at the origin.
        let r = Rect::new(0.0, 0.0, super::TILE.0, super::TILE.1);
        let rows = visible_rows(self.field.is_some());
        let hit = (self.scroll..(self.scroll + rows).min(self.items.len())).find(|&i| self.row_rect(r, i).contains(p.x, p.y));
        let hit = if p.kind == PointerKind::Leave { None } else { hit };
        if hit != self.hover {
            self.hover = hit;
            redraw = true;
        }
        if p.kind == PointerKind::Up
            && let Some(i) = hit
        {
            let rr = self.row_rect(r, i);
            if p.x >= rr.r() - 22.0 {
                self.items.remove(i);
                self.hover = None;
            } else if p.x < rr.x + 24.0 {
                self.items[i].done = !self.items[i].done;
            } else {
                return redraw;
            }
            self.scroll = self.scroll.min(self.items.len().saturating_sub(1));
            self.store(ctx);
            redraw = true;
        }
        redraw
    }
    fn wheel(&mut self, _ctx: &mut Ctx, d: f32) -> bool {
        let max = self.items.len().saturating_sub(visible_rows(self.field.is_some()));
        let next = if d > 0.0 { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
        let changed = next != self.scroll;
        self.scroll = next;
        changed
    }
    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool {
        let Some(f) = &mut self.field else { return false };
        match f.key(k) {
            Change::Commit(_) => {
                self.commit_field(ctx);
                // Keep the field open for the next item.
                let mut f = TextInput::new(t("w.todo.add"), "");
                f.focused = true;
                self.field = Some(f);
                true
            }
            c => c.redraw(),
        }
    }
    fn caret(&self) -> Option<Rect> {
        self.field.as_ref().filter(|f| f.focused).map(|f| f.caret_rect())
    }
    fn blur(&mut self, ctx: &mut Ctx) {
        self.commit_field(ctx);
    }
}
