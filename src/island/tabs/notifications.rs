//! Notifications tab + the notification mirror on the island. Windows notifications come from
//! `services::notifications` (drained on `Event::Custom(WAKE)`); Islet's own notices are recorded by
//! [`record`] (called from `IslandHandle::push_notice`). The tab keeps the last 24, newest first, in memory.
//! A new toast shows on the closed island for `panels.notification_seconds` unless Windows says now is not
//! the time (quiet hours, presentation, fullscreen D3D). Clicking a row opens the app (shell Apps folder,
//! by AUMID; toasts do not expose their launch arguments to listeners).

use super::panel_kit::{self, Bitmaps, HEADER};
use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Art, Event, Notice};
use crate::gfx::controls::Button;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::services::notifications::{self as svc, Access, Msg};
use crate::settings::Settings;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

const W: f32 = 520.0;
const ROW: f32 = 56.0;
const ROWS: usize = 4;
const H: f32 = HEADER + 4.0 + ROW * ROWS as f32;
const MAX: usize = 24;
const TICK: &str = "notifications.tick";
/// Notice ids of mirrored toasts start with this (they are recorded with their logo instead).
const MIRROR: &str = "notif.";
const GLYPH: char = '\u{EA8F}';

struct Entry {
    app: String,
    aumid: String,
    /// Islet's own notice: the tab it points to.
    tab: Option<&'static str>,
    icon: char,
    title: String,
    body: String,
    at: u64,
    clock: String,
    logo: Option<Arc<Art>>,
}

thread_local! {
    static LOG: RefCell<VecDeque<Entry>> = const { RefCell::new(VecDeque::new()) };
}

fn push(e: Entry) {
    LOG.with_borrow_mut(|l| {
        l.push_front(e);
        l.truncate(MAX);
    });
}

/// Records one of Islet's own notices in the tab (UI thread).
pub fn record(n: &Notice) {
    if n.id.starts_with(MIRROR) {
        return;
    }
    let at = panel_kit::now();
    push(Entry {
        app: t("app.name").into(),
        aumid: String::new(),
        tab: n.tab,
        icon: if n.icon == '\0' { GLYPH } else { n.icon },
        title: n.title.clone(),
        body: n.body.clone(),
        at,
        clock: panel_kit::clock(at),
        logo: None,
    });
}

/// Windows is fine with a notification popping up now (not quiet hours, presenting or a D3D fullscreen app).
fn accepts_notices() -> bool {
    use windows::Win32::UI::Shell::*;
    !matches!(
        unsafe { SHQueryUserNotificationState() },
        Ok(QUNS_BUSY | QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE | QUNS_QUIET_TIME)
    )
}

pub struct Notifications {
    access: Access,
    visible: bool,
    first: usize,
    hover: Option<usize>,
    clear: Button,
    settings: Button,
    logos: Bitmaps,
    clock_times: bool,
    r: Rect,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            access: Access::Unknown,
            visible: false,
            first: 0,
            hover: None,
            clear: Button::text(t("panel.clear")),
            settings: Button::text(t("notif.open_settings")),
            logos: Bitmaps::default(),
            clock_times: false,
            r: Rect::new(0.0, 0.0, W, H),
        }
    }
}

impl Notifications {
    fn len() -> usize {
        LOG.with_borrow(|l| l.len())
    }

    fn row_rect(&self, i: usize) -> Rect {
        Rect::new(self.r.x + 8.0, self.r.y + HEADER + 4.0 + i as f32 * ROW, W - 16.0, ROW)
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let n = Self::len();
        (0..ROWS).find(|&i| self.first + i < n && self.row_rect(i).contains(x, y)).map(|i| self.first + i)
    }

    fn ingest(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings().panels.clone();
        for m in svc::drain() {
            match m {
                Msg::Access(a) => self.access = a,
                Msg::Note(n) => {
                    if n.fresh && s.mirror_notifications && accepts_notices() {
                        let (title, body) = if n.title.is_empty() { (n.app.clone(), n.body.clone()) } else { (n.title.clone(), n.body.clone()) };
                        ctx.island.push_notice(Notice {
                            id: format!("{MIRROR}{}|{}", n.aumid, n.at),
                            icon: GLYPH,
                            title,
                            body: if body.is_empty() { n.app.clone() } else { body },
                            ms: s.notification_seconds.clamp(1, 60) * 1000,
                            tab: s.notifications_tab.then_some("notifications"),
                        });
                    }
                    push(Entry {
                        clock: panel_kit::clock(n.at),
                        app: n.app,
                        aumid: n.aumid,
                        tab: None,
                        icon: GLYPH,
                        title: n.title,
                        body: n.body,
                        at: n.at,
                        logo: n.logo,
                    });
                }
            }
        }
        self.first = self.first.min(Self::len().saturating_sub(ROWS));
    }

    fn sync_timer(&self, ctx: &mut Ctx) {
        if !self.visible {
            ctx.timers.kill(TICK);
        } else if self.access == Access::Polling {
            ctx.timers.set(TICK, 2000, true);
        } else if !self.clock_times {
            // Only the "5 min" labels change.
            ctx.timers.set(TICK, 30_000, true);
        } else {
            ctx.timers.kill(TICK);
        }
    }
}

impl Tab for Notifications {
    fn id(&self) -> &'static str {
        "notifications"
    }
    fn icon(&self) -> char {
        GLYPH
    }
    fn title(&self) -> &'static str {
        "tab.notifications"
    }
    fn enabled(&self, s: &Settings) -> bool {
        s.panels.notifications_tab
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom(svc::WAKE, _) => {
                self.ingest(ctx);
                if self.visible {
                    self.sync_timer(ctx);
                    ctx.request_frame();
                }
            }
            Event::Timer(TICK) => {
                if self.access == Access::Polling {
                    svc::refresh();
                }
                ctx.request_frame();
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "panels.clock_times") => {
                self.clock_times = ctx.settings().panels.clock_times;
                self.sync_timer(ctx);
                ctx.request_frame();
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        self.clock_times = ctx.settings().panels.clock_times;
        (self.clear.label, self.settings.label) = (t("panel.clear").into(), t("notif.open_settings").into());
        if visible && self.access == Access::Polling {
            svc::refresh();
        }
        if !visible {
            self.logos.clear();
            self.hover = None;
        }
        self.sync_timer(ctx);
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.r = r;
        let p = c.pal;
        let n = Self::len();
        let note = if n > 0 { n.to_string() } else { String::new() };
        panel_kit::header(c, r, a, t("tab.notifications"), &note, (n > 0).then_some(&mut self.clear));
        if n == 0 {
            let body = Rect::new(r.x, r.y + HEADER, W, H - HEADER);
            if self.access == Access::Denied {
                c.text(t("notif.denied"), Rect::new(body.x, body.y + 40.0, W, 22.0), Font::ui(14.0).semibold().center(), p.fg.alpha(a));
                c.text(t("notif.denied_body"), Rect::new(body.x + 20.0, body.y + 64.0, W - 40.0, 20.0), Font::ui(12.5).center(), p.fg2.alpha(a));
                let (bw, _) = c.measure(&self.settings.label, Font::ui(13.0));
                self.settings.draw(c, Rect::new(body.cx() - bw / 2.0 - 14.0, body.y + 100.0, bw + 28.0, 30.0), a);
            } else {
                c.icon(GLYPH, Rect::new(body.x, body.y + 46.0, W, 40.0), 28.0, p.fg3.alpha(a));
                c.text(t("notif.empty"), Rect::new(body.x, body.y + 92.0, W, 22.0), Font::ui(13.5).center(), p.fg2.alpha(a));
            }
            return;
        }
        let now = panel_kit::now();
        let clock_times = self.clock_times;
        LOG.with_borrow(|log| {
            for (i, e) in log.iter().skip(self.first).take(ROWS).enumerate() {
                let rr = self.row_rect(i);
                if self.hover == Some(self.first + i) {
                    if p.oled {
                        c.stroke_rrect(rr.inset(0.5, 0.5), 8.0, p.hairline.alpha(a), 1.0);
                    } else {
                        c.fill_rrect(rr, 8.0, p.control.alpha(a));
                    }
                }
                let ir = Rect::new(rr.x + 10.0, rr.y + 10.0, 36.0, 36.0);
                match e.logo.as_ref().and_then(|l| self.logos.get(c, l)) {
                    Some(b) => c.image(&b, ir, 8.0, a),
                    None => {
                        c.fill_rrect(ir, 8.0, if p.oled { crate::gfx::Color::CLEAR } else { p.control.alpha(a) });
                        if p.oled {
                            c.stroke_rrect(ir, 8.0, p.hairline.alpha(a), 1.0);
                        }
                        c.icon(e.icon, ir, 16.0, p.fg2.alpha(a));
                    }
                }
                let tx = ir.r() + 12.0;
                let tw = rr.r() - tx - 12.0;
                let when = if clock_times { e.clock.clone() } else { panel_kit::ago(now, e.at) };
                c.text(&e.app, Rect::new(tx, rr.y + 4.0, tw - 70.0, 16.0), Font::ui(11.5), p.fg2.alpha(a));
                c.text(&when, Rect::new(rr.r() - 92.0, rr.y + 4.0, 80.0, 16.0), Font::ui(11.5).right(), p.fg3.alpha(a));
                let (title, body) = if e.title.is_empty() { (e.body.as_str(), "") } else { (e.title.as_str(), e.body.as_str()) };
                c.text(title, Rect::new(tx, rr.y + 19.0, tw, 18.0), Font::ui(13.5).semibold(), p.fg.alpha(a));
                c.text(body, Rect::new(tx, rr.y + 36.0, tw, 17.0), Font::ui(12.5), p.fg2.alpha(a));
            }
        });
        if n > ROWS {
            // Thin scroll indicator on the right edge.
            let track = Rect::new(r.r() - 5.0, r.y + HEADER + 8.0, 2.0, ROW * ROWS as f32 - 8.0);
            let h = track.h * ROWS as f32 / n as f32;
            let y = track.y + (track.h - h) * self.first as f32 / (n - ROWS) as f32;
            c.fill_rrect(Rect::new(track.x, y, 2.0, h), 1.0, p.fg3.alpha(a));
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = false;
        if Self::len() > 0 && panel_kit::clicked(&mut self.clear, p, &mut redraw) {
            LOG.with_borrow_mut(|l| l.clear());
            self.first = 0;
            self.logos.clear();
            return true;
        }
        if self.access == Access::Denied && panel_kit::clicked(&mut self.settings, p, &mut redraw) {
            crate::shell::open_path(std::path::Path::new("ms-settings:privacy-notifications"));
            ctx.island.close();
        }
        let hit = if p.kind == PointerKind::Leave { None } else { self.row_at(p.x, p.y) };
        redraw |= hit != self.hover;
        self.hover = hit;
        if p.kind == PointerKind::Up
            && let Some(i) = hit
        {
            let (aumid, tab) = LOG.with_borrow(|l| l.get(i).map(|e| (e.aumid.clone(), e.tab)).unwrap_or_default());
            if let Some(tab) = tab {
                ctx.island.open_tab(tab);
            } else if !aumid.is_empty() {
                panel_kit::open_app(&aumid);
                ctx.island.close();
            }
        }
        redraw
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        let n = Self::len();
        if n <= ROWS {
            return false;
        }
        self.first = panel_kit::scroll(self.first, n, ROWS, 1, if d > 0.0 { -1 } else { 1 });
        ctx.request_frame();
        true
    }
}
