//! Update tab: only in the tab bar while a newer release is known (`general.update_available`, set by
//! `services/update.rs`). "Islet <v> is available" with Update / Later / Skip this version; the update
//! notice opens it. The buttons send the same actions as the settings row.

use super::{Pointer, Tab};
use crate::app::Ctx;
use crate::event::{Action, Event};
use crate::gfx::controls::{Button, Change};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::Settings;

const W: f32 = 440.0;
const H: f32 = 118.0;

pub struct UpdateTab {
    version: String,
    state: String,
    error: bool,
    update: Button,
    later: Button,
    skip: Button,
}

impl Default for UpdateTab {
    fn default() -> Self {
        let mut update = Button::text(t("upd.update"));
        update.accent = true;
        Self { version: String::new(), state: String::new(), error: false, update, later: Button::text(t("upd.later")), skip: Button::text(t("upd.skip")) }
    }
}

impl Tab for UpdateTab {
    fn id(&self) -> &'static str {
        "update"
    }

    fn icon(&self) -> char {
        '\u{E896}'
    }

    fn title(&self) -> &'static str {
        "upd.tab"
    }

    fn enabled(&self, s: &Settings) -> bool {
        !s.general.update_available.is_empty()
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Custom(crate::services::update::STATE, v) = ev {
            self.state = v["text"].as_str().unwrap_or_default().to_string();
            self.error = v["tone"] == "error";
            self.update.enabled = self.error;
            ctx.request_frame();
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        if visible {
            self.version = ctx.settings().general.update_available.clone();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let x = r.x + 20.0;
        let w = W - 40.0;
        c.text(&t("upd.available").replace("{v}", &self.version), Rect::new(x, r.y + 8.0, w, 26.0), Font::display(17.0).semibold(), p.fg.alpha(a));
        let line = if self.state.is_empty() { t("upd.you_have").replace("{v}", env!("CARGO_PKG_VERSION")) } else { self.state.clone() };
        let col = if self.error { p.accent } else { p.fg2 };
        c.text(&line, Rect::new(x, r.y + 36.0, w, 20.0), Font::ui(12.5), col.alpha(a));
        let by = r.y + 72.0;
        self.update.draw(c, Rect::new(x, by, 110.0, 32.0), a);
        self.later.draw(c, Rect::new(x + 118.0, by, 100.0, 32.0), a);
        self.skip.draw(c, Rect::new(x + 226.0, by, w - 226.0, 32.0), a);
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let (u, l, s) = (self.update.pointer(p), self.later.pointer(p), self.skip.pointer(p));
        let ipc = |ctx: &mut Ctx, name: &str| ctx.emit(Event::Action(Action::Ipc(name.into(), serde_json::Value::Null)));
        if u == Change::Commit(1.0) && self.update.enabled {
            self.update.enabled = false;
            ipc(ctx, "update.install");
        }
        if l == Change::Commit(1.0) {
            ipc(ctx, "update.later");
            ctx.island.close();
        }
        if s == Change::Commit(1.0) {
            ipc(ctx, "update.skip");
            ctx.island.close();
        }
        u.redraw() || l.redraw() || s.redraw()
    }
}
