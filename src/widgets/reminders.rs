//! Reminders: typed in natural language ("20m milk", "19:30 call mum", "tomorrow 9:00 stand-up";
//! `remind_parse.rs`) in the Reminders widget, kept in `widgets.reminders` (unix seconds). The feature arms
//! ONE timer for the soonest reminder (at most 6 h ahead, then re-armed), and when it is due shows its own
//! small topmost window at the top of the screen in front of the user: it shows over borderless/windowed
//! fullscreen games too (our own window, click-through-free only where it is drawn, never activating).
//! Sound per `widgets.reminder_sound`: until answered (repeats every 4 s for up to 2 minutes), once, off.

use super::Widget;
use super::time::{self, Dt};
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::gfx::controls::{Button, Change, TextInput};
use crate::gfx::material;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Key, Pointer, PointerKind};
use crate::settings::{ReminderItem, ReminderSound};
use crate::window::{Input, Opts, Window};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

const DUE: &str = "reminders.due";
const SOUND: &str = "reminders.sound";
const OWNER: &str = "reminders";
const SNOOZE_MIN: i64 = 10;
/// Overlay size in DIPs.
const OW: f32 = 400.0;
const OH: f32 = 76.0;

/// The system notification sound, asynchronously (no beep when the alias is missing).
pub fn play_sound() {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
    unsafe {
        let _ = PlaySoundW(windows::core::w!("Notification.Reminder"), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Reminders due at unix time `now` (split off, sorted), and the ones still pending.
pub fn split_due(mut all: Vec<ReminderItem>, now: i64) -> (Vec<ReminderItem>, Vec<ReminderItem>) {
    all.sort_by_key(|r| r.at);
    let n = all.iter().take_while(|r| r.at <= now).count();
    let later = all.split_off(n);
    (all, later)
}

/// Milliseconds until the timer should next fire for `next` (unix secs): capped at 6 h, never 0.
pub fn arm_ms(next: i64, now: i64) -> u32 {
    ((next - now).clamp(0, 6 * 3600) * 1000).max(200) as u32
}

struct Overlay {
    win: Window,
    items: Vec<ReminderItem>,
    done: Button,
    snooze: Button,
    k: f32,
    rings: u32,
}

#[derive(Default)]
pub struct Reminders {
    overlay: Option<Overlay>,
}

impl Reminders {
    fn arm(&self, ctx: &mut Ctx) {
        match ctx.settings().widgets.reminders.iter().map(|r| r.at).min() {
            Some(next) => ctx.timers.set(DUE, arm_ms(next, time::unix_now()), false),
            None => ctx.timers.kill(DUE),
        }
    }

    fn fire(&mut self, ctx: &mut Ctx) {
        let now = time::unix_now();
        let (due, later) = split_due(ctx.settings().widgets.reminders.clone(), now);
        if due.is_empty() {
            self.arm(ctx);
            return;
        }
        ctx.update_settings("widgets.reminders", |s| s.widgets.reminders = later);
        let mut items = self.overlay.take().map(|o| o.items).unwrap_or_default();
        items.extend(due);
        if let Err(e) = self.show(ctx, items) {
            crate::log_warn!("reminders: overlay failed: {e}");
        }
        match ctx.settings().widgets.reminder_sound {
            ReminderSound::Off => {}
            ReminderSound::Once => play_sound(),
            ReminderSound::UntilAnswer => {
                play_sound();
                ctx.timers.set(SOUND, 4000, true);
            }
        }
    }

    fn show(&mut self, ctx: &mut Ctx, items: Vec<ReminderItem>) -> windows::core::Result<()> {
        let win = Window::new(&ctx.gpu, Opts { owner: OWNER, topmost: true, click_through: false, parent: None })?;
        let mut o = Overlay { win, items, done: super::focus::accent(Button::text(t("w.reminders.done"))), snooze: Button::text(t("w.reminders.snooze")), k: 1.0, rings: 0 };
        // The monitor the user is looking at: the one with the foreground window.
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let m = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let _ = GetMonitorInfoW(m, &mut mi);
        }
        let mon = mi.rcMonitor;
        o.k = o.win.scale();
        let (w, h) = ((OW * o.k) as i32, (OH * o.k) as i32);
        let x = (mon.left + mon.right) / 2 - w / 2;
        let y = mon.top + (64.0 * o.k) as i32;
        o.win.place(RECT { left: x, top: y, right: x + w, bottom: y + h })?;
        // Re-read the scale on the target monitor (the window was created on the primary one).
        o.k = o.win.scale();
        self.overlay = Some(o);
        self.draw(ctx);
        Ok(())
    }

    fn close(&mut self, ctx: &mut Ctx) {
        self.overlay = None;
        ctx.timers.kill(SOUND);
        crate::app::schedule_trim(ctx, 3000);
    }

    fn draw(&mut self, ctx: &mut Ctx) {
        let Some(o) = &mut self.overlay else { return };
        let s = ctx.settings();
        let pal = material::dark_palette(s, material::accent(s));
        let tf = s.widgets.time_format;
        let r = Rect::new(0.0, 0.0, OW, OH);
        let res = o.win.draw(&ctx.gpu, pal, |c| {
            let p = c.pal;
            c.fill_rrect(r, 8.0, Color::rgb(0x202020).alpha(0.97));
            c.stroke_rrect(r.inset(0.5, 0.5), 8.0, p.hairline, 1.0);
            c.fill_circle(34.0, OH / 2.0, 18.0, p.accent.alpha(0.2));
            c.icon('\u{EA8F}', Rect::new(16.0, OH / 2.0 - 18.0, 36.0, 36.0), 16.0, p.fg);
            let first = &o.items[0];
            let title = if first.text.is_empty() { t("w.reminders.name").to_string() } else { first.text.clone() };
            let more = if o.items.len() > 1 { format!("  +{}", o.items.len() - 1) } else { String::new() };
            c.text(&format!("{title}{more}"), Rect::new(64.0, 14.0, OW - 250.0, 24.0), Font::ui(15.0).semibold(), p.fg);
            let when = time::hm(time::unix_local(first.at), tf);
            c.text(&format!("{} · {when}", t("w.reminders.name")), Rect::new(64.0, 38.0, OW - 250.0, 20.0), Font::ui(12.0), p.fg2);
            o.snooze.draw(c, Rect::new(OW - 180.0, OH / 2.0 - 16.0, 92.0, 32.0), 1.0);
            o.done.draw(c, Rect::new(OW - 82.0, OH / 2.0 - 16.0, 68.0, 32.0), 1.0);
        });
        if let Err(e) = res {
            if crate::gfx::is_device_lost(&e) {
                ctx.device_lost();
            } else {
                crate::log_warn!("reminders: draw failed: {e}");
            }
        }
    }

    fn input(&mut self, ctx: &mut Ctx, input: Input) {
        let Some(o) = &mut self.overlay else { return };
        let k = o.k;
        let pt = |x: i32, y: i32, kind| Pointer { x: x as f32 / k, y: y as f32 / k, kind };
        let p = match input {
            Input::Move(x, y) => pt(x, y, PointerKind::Move),
            Input::Down(x, y) => pt(x, y, PointerKind::Down),
            Input::Up(x, y) => pt(x, y, PointerKind::Up),
            Input::Leave | Input::CaptureLost => pt(-1, -1, PointerKind::Leave),
            _ => return,
        };
        let (d, s) = (o.done.pointer(p), o.snooze.pointer(p));
        if let Change::Commit(_) = s {
            let at = time::unix_now() + SNOOZE_MIN * 60;
            let again: Vec<ReminderItem> = o.items.iter().map(|r| ReminderItem { at, text: r.text.clone() }).collect();
            ctx.update_settings("widgets.reminders", |s| s.widgets.reminders.extend(again));
            self.close(ctx);
        } else if let Change::Commit(_) = d {
            self.close(ctx);
        } else if d.redraw() || s.redraw() {
            self.draw(ctx);
        }
    }
}

impl Feature for Reminders {
    fn id(&self) -> &'static str {
        "reminders"
    }
    fn init(&mut self, ctx: &mut Ctx) {
        self.arm(ctx);
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Timer(DUE) => self.fire(ctx),
            // The hotkey / tray item: the Reminders widget (if on the island) focuses its field; without it,
            // say where to add it and open Settings.
            Event::Action(Action::NewReminder) => {
                if ctx.settings().widgets.island.iter().any(|w| w == "reminders") {
                    ctx.island.open_tab("widgets");
                } else {
                    let body = t("w.reminders.not_placed").into();
                    ctx.island.push_notice(crate::event::Notice { id: "reminders.add".into(), icon: '\u{EA8F}', title: t("w.reminders.name").into(), body, ms: 4000, tab: None });
                    ctx.emit(Event::Action(Action::OpenSettings));
                }
            }
            Event::Timer(SOUND) => match &mut self.overlay {
                Some(o) if o.rings < 30 => {
                    o.rings += 1;
                    play_sound();
                }
                _ => ctx.timers.kill(SOUND),
            },
            Event::SettingsChanged(p) if crate::settings::touched(p, "widgets.reminders") => self.arm(ctx),
            // Sleep, resume or a clock change can make the armed delay wrong: re-check.
            Event::WinMsg { msg, .. } if *msg == windows::Win32::UI::WindowsAndMessaging::WM_POWERBROADCAST => self.arm(ctx),
            Event::Window(w) if w.owner == OWNER => self.input(ctx, w.input),
            Event::GpuReset => {
                if let Some(o) = &mut self.overlay {
                    let _ = o.win.surface.rebuild(&ctx.gpu);
                }
                self.draw(ctx);
            }
            _ => {}
        }
    }
    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(DUE);
        ctx.timers.kill(SOUND);
        self.overlay = None;
    }
}

// ---- widget -------------------------------------------------------------------------------------------

pub struct RemindersWidget {
    items: Vec<ReminderItem>,
    field: TextInput,
    error: bool,
    hover: Option<usize>,
    tf: crate::settings::TimeFormat,
}

impl Default for RemindersWidget {
    fn default() -> Self {
        Self { items: Vec::new(), field: TextInput::new(t("w.reminders.name"), ""), error: false, hover: None, tf: Default::default() }
    }
}

fn when_label(at: i64, now: i64, tf: crate::settings::TimeFormat) -> String {
    let (l, n) = (time::unix_local(at), time::unix_local(now));
    if at - now < 3600 {
        t("w.reminders.in").replace("{t}", &time::span(at - now))
    } else if l.day_start() == n.day_start() {
        time::hm(l, tf)
    } else {
        format!("{} {}", time::date_fmt(l, "ddd"), time::hm(l, tf))
    }
}

impl RemindersWidget {
    fn add(&mut self, ctx: &mut Ctx) {
        match super::remind_parse::parse(&self.field.text, time::now_local()) {
            Some((when, text)) => {
                let at = time::local_unix(Dt { s: when.s, ..when });
                ctx.update_settings("widgets.reminders", |s| s.widgets.reminders.push(ReminderItem { at, text }));
                self.field = TextInput::new(t("w.reminders.name"), "");
                self.field.focused = true;
                self.error = false;
            }
            None => self.error = true,
        }
    }
    fn row(r: Rect, i: usize) -> Rect {
        Rect::new(r.x + 10.0, r.y + 30.0 + i as f32 * 20.0, r.w - 20.0, 20.0)
    }
}

impl Widget for RemindersWidget {
    fn id(&self) -> &'static str {
        "reminders"
    }
    fn name(&self) -> &'static str {
        "w.reminders.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "widgets") => {
                let w = &ctx.settings().widgets;
                self.items = w.reminders.clone();
                self.items.sort_by_key(|r| r.at);
                self.tf = w.time_format;
            }
            Event::Action(Action::NewReminder) => self.field.focused = true,
            _ => {}
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(super::minute_stamp(), self.items.iter().map(|r| r.at).collect::<Vec<_>>(), self.error))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        super::text::header(c, r, '\u{EA8F}', t("w.reminders.name"), a);
        let now = time::unix_now();
        if self.items.is_empty() {
            c.text(t("w.reminders.empty"), Self::row(r, 0), Font::ui(12.0), p.fg2.alpha(a));
        }
        for (i, it) in self.items.iter().take(2).enumerate() {
            let rr = Self::row(r, i);
            c.text(&when_label(it.at, now, self.tf), Rect::new(rr.x + 2.0, rr.y, 78.0, rr.h), Font::ui(11.0).semibold(), p.accent.alpha(a));
            c.text(&it.text, Rect::new(rr.x + 82.0, rr.y, rr.w - 104.0, rr.h), Font::ui(12.0), p.fg.alpha(a));
            if self.hover == Some(i) {
                c.icon('\u{E711}', Rect::new(rr.r() - 20.0, rr.y, 20.0, rr.h), 10.0, p.fg2.alpha(a));
            }
        }
        if self.items.len() > 2 {
            c.text(&format!("+{}", self.items.len() - 2), Rect::new(r.r() - 50.0, r.y + 8.0, 38.0, 20.0), Font::ui(11.0).right(), p.fg3.alpha(a));
        }
        self.field.placeholder = t(if self.error { "w.reminders.need_time" } else { "w.reminders.hint" }).into();
        self.field.draw(c, Rect::new(r.x + 10.0, r.b() - 38.0, r.w - 20.0, 30.0), a);
    }
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let mut redraw = self.field.pointer(p).redraw();
        let r = Rect::new(0.0, 0.0, super::TILE.0, super::TILE.1);
        let hit = (0..self.items.len().min(2)).find(|&i| Self::row(r, i).contains(p.x, p.y)).filter(|_| p.kind != PointerKind::Leave);
        if hit != self.hover {
            self.hover = hit;
            redraw = true;
        }
        if p.kind == PointerKind::Up
            && let Some(i) = hit
            && p.x >= Self::row(r, i).r() - 22.0
        {
            let gone = self.items.remove(i);
            ctx.update_settings("widgets.reminders", |s| s.widgets.reminders.retain(|x| x != &gone));
            self.hover = None;
            redraw = true;
        }
        redraw
    }
    fn key(&mut self, ctx: &mut Ctx, k: Key) -> bool {
        match self.field.key(k) {
            Change::Commit(_) => {
                self.add(ctx);
                true
            }
            Change::Value(_) => {
                self.error = false;
                true
            }
            c => c.redraw(),
        }
    }
    fn caret(&self) -> Option<Rect> {
        self.field.focused.then(|| self.field.caret_rect())
    }
    fn blur(&mut self, _ctx: &mut Ctx) {
        self.field.focused = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_split_and_arming() {
        let r = |at: i64| ReminderItem { at, text: at.to_string() };
        let (due, later) = split_due(vec![r(50), r(10), r(200), r(100)], 100);
        assert_eq!(due.iter().map(|x| x.at).collect::<Vec<_>>(), vec![10, 50, 100]);
        assert_eq!(later.iter().map(|x| x.at).collect::<Vec<_>>(), vec![200]);
        assert_eq!(arm_ms(160, 100), 60_000);
        assert_eq!(arm_ms(100, 100), 200, "due now: fire soon, never a 0 ms timer");
        assert_eq!(arm_ms(100 + 86400, 100), 6 * 3600 * 1000, "re-armed at most every 6 h");
    }

    #[test]
    fn parse_then_store_roundtrip() {
        let now = Dt::date(2026, 12, 2).at(10, 0);
        let (when, text) = crate::widgets::remind_parse::parse("20m milk", now).unwrap();
        assert_eq!((when, text.as_str()), (now.add_secs(1200), "milk"));
    }
}
