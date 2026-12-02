//! Deck tab: the PC side of the phone link (`services::phone`). Off: what it does + "Turn on". On: QR and
//! pairing code, phones asking to connect (Allow / Deny), approved phones (Forget), and the files shared
//! with phones (drop files on the tab to add them).
//! While visible a 1 s timer refreshes the status (code expiry, phones' activity); nothing runs when hidden.

use super::{Drag, DragKind, Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::controls::{Button, Change};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::services::phone;
use crate::settings::{Settings, touched};

const W: f32 = 520.0;
const TICK: &str = "deck.tick";
const QR: f32 = 148.0;
const ROW: f32 = 36.0;
const MAX_PHONES_SHOWN: usize = 4;

/// Dark modules of a QR code as horizontal runs (row, first column, length), and its width in modules.
#[derive(Default, PartialEq, Debug)]
struct QrRuns {
    width: usize,
    runs: Vec<(u16, u16, u16)>,
}

fn qr_runs(text: &str) -> Option<QrRuns> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let width = code.width();
    let colors = code.to_colors();
    let mut runs = Vec::new();
    for (y, row) in colors.chunks(width).enumerate() {
        let mut x = 0;
        while x < width {
            if row[x] == qrcode::Color::Dark {
                let start = x;
                while x < width && row[x] == qrcode::Color::Dark {
                    x += 1;
                }
                runs.push((y as u16, start as u16, (x - start) as u16));
            } else {
                x += 1;
            }
        }
    }
    Some(QrRuns { width, runs })
}

pub struct Deck {
    visible: bool,
    safe: bool,
    st: phone::Status,
    qr: Option<(String, QrRuns)>,
    toggle: Button,
    clear: Button,
    /// (phone id, Allow, Deny) per pending request.
    asks: Vec<(String, Button, Button)>,
    /// (phone id, Forget) per approved phone.
    forgets: Vec<(String, Button)>,
    drop_hover: bool,
}

impl Default for Deck {
    fn default() -> Self {
        Self {
            visible: false,
            safe: false,
            st: phone::Status { on: false, problem: "", url: None, code: String::new(), pending: Vec::new(), phones: Vec::new(), shared: 0 },
            qr: None,
            toggle: Button::text(""),
            clear: Button::text(""),
            asks: Vec::new(),
            forgets: Vec::new(),
            drop_hover: false,
        }
    }
}

impl Deck {
    fn refresh(&mut self, s: &Settings) {
        self.safe = s.runtime.safe_mode;
        self.st = phone::status(s);
        if let Some(url) = &self.st.url
            && self.qr.as_ref().is_none_or(|(u, _)| u != url)
        {
            self.qr = qr_runs(url).map(|q| (url.clone(), q));
        }
        if self.st.url.is_none() {
            self.qr = None;
        }
        self.toggle.label = t(if self.st.on { "deck.turn_off" } else { "deck.turn_on" }).into();
        self.toggle.accent = !self.st.on;
        self.clear.label = t("deck.clear").into();
        if self.asks.iter().map(|a| &a.0).ne(self.st.pending.iter().map(|p| &p.0)) {
            self.asks = self.st.pending.iter().map(|(id, _)| {
                let mut allow = Button::text(t("deck.allow"));
                allow.accent = true;
                (id.clone(), allow, Button::text(t("deck.deny")))
            }).collect();
        }
        let shown = self.st.phones.iter().take(MAX_PHONES_SHOWN).map(|p| &p.0);
        if self.forgets.iter().map(|f| &f.0).ne(shown) {
            self.forgets = self.st.phones.iter().take(MAX_PHONES_SHOWN).map(|(id, _, _)| (id.clone(), Button::text(t("deck.forget")))).collect();
        }
    }

    fn sync_timer(&self, ctx: &mut Ctx) {
        if self.visible && self.st.on {
            ctx.timers.set(TICK, 1000, true);
        } else {
            ctx.timers.kill(TICK);
        }
    }

    fn rows(&self) -> usize {
        self.st.pending.len() + self.st.phones.len().clamp(1, MAX_PHONES_SHOWN) + 1
    }
}

impl Tab for Deck {
    fn id(&self) -> &'static str {
        "deck"
    }
    fn icon(&self) -> char {
        '\u{E8EA}' // cell phone
    }
    fn title(&self) -> &'static str {
        "tab.deck"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.deck_tab
    }
    fn size(&self) -> (f32, f32) {
        if self.safe || !self.st.on {
            return (W, 132.0);
        }
        (W, 20.0 + QR + 16.0 + self.rows() as f32 * ROW + 8.0)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        let refresh = match ev {
            Event::Timer(TICK) => true,
            Event::SettingsChanged(p) => touched(p, "panels") || touched(p, "runtime"),
            Event::Custom(name, _) => name.starts_with("phone.") || *name == "shelf.files",
            _ => false,
        };
        if refresh && self.visible {
            self.refresh(ctx.settings());
            self.sync_timer(ctx);
            ctx.request_frame();
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.refresh(ctx.settings());
        } else {
            self.qr = None; // rebuilt on the next show; keeps nothing around while hidden
        }
        self.sync_timer(ctx);
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        if self.safe {
            c.icon('\u{E8EA}', Rect::new(r.x, r.y + 20.0, r.w, 40.0), 28.0, p.fg3.alpha(a));
            c.text(t("deck.safe_mode"), Rect::new(r.x + 20.0, r.y + 70.0, r.w - 40.0, 24.0), Font::ui(14.0).center(), p.fg2.alpha(a));
            return;
        }
        if !self.st.on {
            c.icon('\u{E8EA}', Rect::new(r.x + 20.0, r.y + 16.0, 56.0, 56.0), 32.0, p.fg2.alpha(a));
            c.text(t("deck.off"), Rect::new(r.x + 92.0, r.y + 16.0, r.w - 112.0, 24.0), Font::ui(16.0).semibold(), p.fg.alpha(a));
            c.text(t("deck.off_sub"), Rect::new(r.x + 92.0, r.y + 42.0, r.w - 112.0, 48.0), Font::ui(12.5), p.fg2.alpha(a));
            self.toggle.draw(c, Rect::new(r.r() - 132.0, r.y + 92.0, 112.0, 30.0), a);
            return;
        }

        // QR on a white tile (cameras need the light quiet zone, whatever the surface colour).
        let qr_r = Rect::new(r.x + 20.0, r.y + 12.0, QR, QR);
        c.fill_rrect(qr_r, 8.0, Color::WHITE.alpha(a));
        match &self.qr {
            Some((_, q)) => {
                let m = (QR - 16.0) / q.width as f32;
                let (ox, oy) = (qr_r.x + 8.0, qr_r.y + 8.0);
                for &(y, x, n) in &q.runs {
                    // Overlap by a hair so neighbouring runs never show seams.
                    c.fill_rect(Rect::new(ox + x as f32 * m, oy + y as f32 * m, n as f32 * m + 0.25, m + 0.25), Color::rgba(0.0, 0.0, 0.0, a));
                }
            }
            None => c.icon('\u{E8EA}', qr_r, 28.0, Color::rgba(0.0, 0.0, 0.0, 0.35 * a)),
        }

        // Right of the QR: what to do, the code, the address, problems, and the off switch.
        let tx = qr_r.r() + 20.0;
        let tw = r.r() - tx - 20.0;
        c.text(t("deck.scan"), Rect::new(tx, r.y + 12.0, tw, 22.0), Font::ui(15.0).semibold(), p.fg.alpha(a));
        c.text(t("deck.scan_sub"), Rect::new(tx, r.y + 36.0, tw, 34.0), Font::ui(12.0), p.fg2.alpha(a));
        c.text(t("deck.code"), Rect::new(tx, r.y + 76.0, tw, 18.0), Font::ui(12.0), p.fg3.alpha(a));
        let code = if self.st.code.len() == 6 { format!("{} {}", &self.st.code[..3], &self.st.code[3..]) } else { "— —".into() };
        c.text(&code, Rect::new(tx, r.y + 92.0, 150.0, 34.0), Font::mono(26.0).semibold(), p.fg.alpha(a));
        let note = if !self.st.problem.is_empty() { t(self.st.problem).to_string() } else { self.st.url.as_deref().unwrap_or_default().split('#').next().unwrap_or_default().to_string() };
        c.text(&note, Rect::new(tx, r.y + 132.0, tw - 120.0, 28.0), Font::ui(11.5), p.fg3.alpha(a));
        self.toggle.draw(c, Rect::new(r.r() - 120.0, r.y + 130.0, 100.0, 28.0), a);

        // Rows: requests, phones, shared files.
        let mut y = r.y + 20.0 + QR + 8.0;
        let row = |y: f32| Rect::new(r.x + 20.0, y, r.w - 40.0, ROW);
        let line = |c: &mut Canvas, y: f32| c.line(r.x + 20.0, y, r.r() - 20.0, y, 1.0, p.hairline.alpha(a));
        for ((_, name), (_, allow, deny)) in self.st.pending.iter().zip(self.asks.iter_mut()) {
            let rr = row(y);
            line(c, y);
            c.icon('\u{E8EA}', Rect::new(rr.x, rr.y, 24.0, ROW), 15.0, p.accent.alpha(a));
            c.text(&format!("{name} {}", t("deck.asks")), Rect::new(rr.x + 30.0, rr.y, rr.w - 210.0, ROW), Font::ui(13.0).semibold(), p.fg.alpha(a));
            deny.draw(c, Rect::new(rr.r() - 176.0, rr.y + 4.0, 84.0, 28.0), a);
            allow.draw(c, Rect::new(rr.r() - 86.0, rr.y + 4.0, 86.0, 28.0), a);
            y += ROW;
        }
        line(c, y);
        if self.st.phones.is_empty() {
            c.text(t("deck.no_phones"), Rect::new(r.x + 50.0, y, r.w - 70.0, ROW), Font::ui(13.0), p.fg3.alpha(a));
            y += ROW;
        }
        for ((_, name, active), (_, forget)) in self.st.phones.iter().zip(self.forgets.iter_mut()) {
            let rr = row(y);
            c.icon('\u{E8EA}', Rect::new(rr.x, rr.y, 24.0, ROW), 15.0, p.fg2.alpha(a));
            c.text(name, Rect::new(rr.x + 30.0, rr.y, rr.w - 220.0, ROW), Font::ui(13.0), p.fg.alpha(a));
            if *active {
                c.fill_circle(rr.r() - 176.0, rr.cy(), 3.5, Color::rgba(0.3, 0.8, 0.45, a));
                c.text(t("deck.active"), Rect::new(rr.r() - 166.0, rr.y, 80.0, ROW), Font::ui(12.0), p.fg2.alpha(a));
            }
            forget.draw(c, Rect::new(rr.r() - 80.0, rr.y + 4.0, 80.0, 28.0), a);
            y += ROW;
        }
        line(c, y);
        let rr = row(y);
        if self.drop_hover {
            c.stroke_rrect(rr.inset(-6.0, 2.0), 6.0, p.accent.alpha(a), 1.5);
        }
        c.icon('\u{E898}', Rect::new(rr.x, rr.y, 24.0, ROW), 15.0, p.fg2.alpha(a));
        let label = if self.st.shared > 0 { t("deck.shared").replace("{n}", &self.st.shared.to_string()) } else { t("deck.drop").to_string() };
        c.text(&label, Rect::new(rr.x + 30.0, rr.y, rr.w - 120.0, ROW), Font::ui(13.0), p.fg2.alpha(a));
        self.clear.enabled = self.st.shared > 0;
        self.clear.draw(c, Rect::new(rr.r() - 80.0, rr.y + 4.0, 80.0, 28.0), a);
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        let mut hit = |b: &mut Button| {
            let ch = b.pointer(p);
            redraw |= ch.redraw();
            matches!(ch, Change::Commit(_))
        };
        if hit(&mut self.toggle) {
            let on = !self.st.on;
            ctx.update_settings("panels.phone_link", |s| {
                s.panels.phone_link = on;
                if on && !s.panels.send_to_phone && !s.panels.deck_enabled {
                    s.panels.send_to_phone = true;
                }
            });
        }
        if self.st.on && hit(&mut self.clear) {
            phone::clear_shared();
            ctx.emit(Event::Custom("phone.changed", serde_json::Value::Null));
        }
        let mut answer = None;
        for (id, allow, deny) in &mut self.asks {
            if hit(allow) {
                answer = Some((id.clone(), true));
            }
            if hit(deny) {
                answer = Some((id.clone(), false));
            }
        }
        if let Some((id, allow)) = answer {
            phone::answer(ctx, &id, allow);
            ctx.emit(Event::Custom("phone.changed", serde_json::Value::Null));
        }
        let mut forget = None;
        for (id, b) in &mut self.forgets {
            if hit(b) {
                forget = Some(id.clone());
            }
        }
        if let Some(id) = forget {
            phone::forget(ctx, &id);
            ctx.emit(Event::Custom("phone.changed", serde_json::Value::Null));
        }
        if p.kind == PointerKind::Leave {
            redraw = true;
        }
        redraw
    }

    fn drag(&mut self, ctx: &mut Ctx, d: &Drag) -> bool {
        let on = self.st.on && !self.safe;
        let was = self.drop_hover;
        match d.kind {
            DragKind::Enter | DragKind::Over => self.drop_hover = on && d.data.offers_files,
            DragKind::Leave => self.drop_hover = false,
            DragKind::Drop => {
                self.drop_hover = false;
                if on && !d.data.files.is_empty() {
                    phone::share(&d.data.files);
                    ctx.emit(Event::Custom("phone.changed", serde_json::Value::Null));
                }
            }
        }
        was != self.drop_hover || d.kind == DragKind::Drop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_runs_cover_exactly_the_dark_modules() {
        let url = "https://192.168.1.20:47901/#pair=123456";
        let q = qr_runs(url).expect("fits in a QR");
        let code = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M).unwrap();
        assert_eq!(q.width, code.width());
        let dark = code.to_colors().iter().filter(|c| **c == qrcode::Color::Dark).count();
        assert_eq!(q.runs.iter().map(|r| r.2 as usize).sum::<usize>(), dark);
        assert!(q.runs.iter().all(|&(y, x, n)| n > 0 && (x + n) as usize <= q.width && (y as usize) < q.width));
    }
}
