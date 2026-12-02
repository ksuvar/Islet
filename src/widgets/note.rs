//! Note: a sticky note kept in `widgets.note`. Click to edit (one line field, shown wrapped otherwise);
//! Enter or clicking away saves.

use super::Widget;
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::controls::{Change, TextInput};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Key, Pointer, PointerKind};

#[derive(Default)]
pub struct Note {
    text: String,
    edit: Option<TextInput>,
}

impl Note {
    fn save(&mut self, ctx: &mut Ctx) {
        if let Some(f) = self.edit.take() {
            let v = f.text.trim().to_string();
            if v != self.text {
                self.text = v.clone();
                ctx.update_settings("widgets.note", |s| s.widgets.note = v);
            }
        }
    }
}

impl Widget for Note {
    fn id(&self) -> &'static str {
        "note"
    }
    fn name(&self) -> &'static str {
        "w.note.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets.note")
        {
            self.text = ctx.settings().widgets.note.clone();
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(&self.text, self.edit.is_some()))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        if let Some(f) = &mut self.edit {
            super::text::header(c, r, '\u{E70F}', t("w.note.name"), a);
            f.draw(c, Rect::new(r.x + 10.0, r.y + 40.0, r.w - 20.0, 32.0), a);
            c.text(t("w.note.enter"), Rect::new(r.x + 12.0, r.y + 78.0, r.w - 24.0, 18.0), Font::ui(11.0), p.fg3.alpha(a));
        } else if self.text.is_empty() {
            c.icon('\u{E70F}', Rect::new(r.x, r.y + 24.0, r.w, 26.0), 18.0, p.fg2.alpha(a));
            c.text(t("w.note.empty"), Rect::new(r.x + 8.0, r.y + 54.0, r.w - 16.0, 22.0), Font::ui(13.0).semibold().center(), p.fg2.alpha(a));
        } else {
            super::text::wrapped(c, &self.text, r.inset(14.0, 12.0), 14.0, 500, p.fg.alpha(a));
        }
    }
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        match &mut self.edit {
            Some(f) => {
                let ch = f.pointer(p);
                if p.kind == PointerKind::Down && !f.focused {
                    self.save(ctx);
                    return true;
                }
                ch.redraw()
            }
            None if p.kind == PointerKind::Up => {
                let mut f = TextInput::new(t("w.note.name"), self.text.clone());
                f.focused = true;
                self.edit = Some(f);
                true
            }
            None => false,
        }
    }
    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool {
        let Some(f) = &mut self.edit else { return false };
        match f.key(k) {
            Change::Commit(_) => {
                self.save(ctx);
                true
            }
            c => c.redraw(),
        }
    }
    fn caret(&self) -> Option<Rect> {
        self.edit.as_ref().filter(|f| f.focused).map(|f| f.caret_rect())
    }
    fn blur(&mut self, ctx: &mut Ctx) {
        self.save(ctx);
    }
}
