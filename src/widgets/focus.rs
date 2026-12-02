//! Focus timer (Pomodoro): focus for `widgets.focus_minutes`, then a `widgets.break_minutes` break.
//! `FocusTimer` (feature) owns the state, the 1 s tick while running (only then), the pill activity and the
//! notices; `FocusWidget` draws it and sends `Action::TimerToggle` / `Event::Custom("focus.stop")`.
//! The timer hotkey and the tray item send `Action::TimerToggle` too.

use super::Widget;
use super::text::arc;
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::gfx::controls::{Button, Change};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::activity::Activity;
use crate::island::tabs::Pointer;
use std::cell::Cell;
use std::time::{Duration, Instant};

const TICK: &str = "focus.tick";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Focus,
    Break,
}

#[derive(Clone, Copy, Debug)]
pub struct State {
    pub phase: Phase,
    /// Running: when the phase ends.
    pub ends: Option<Instant>,
    /// Paused: seconds left.
    pub left: Option<u64>,
    /// Length of the current phase in seconds.
    pub total: u64,
}

impl State {
    const IDLE: State = State { phase: Phase::Idle, ends: None, left: None, total: 0 };

    pub fn remaining(&self, now: Instant) -> u64 {
        match (self.ends, self.left) {
            (Some(e), _) => e.saturating_duration_since(now).as_secs_f64().ceil() as u64,
            (None, Some(l)) => l,
            _ => 0,
        }
    }
    pub fn running(&self) -> bool {
        self.ends.is_some()
    }
    /// Fraction of the phase still to go (1 = just started).
    pub fn fraction(&self, now: Instant) -> f32 {
        if self.total == 0 { 0.0 } else { self.remaining(now) as f32 / self.total as f32 }
    }
}

thread_local! {
    static STATE: Cell<State> = const { Cell::new(State::IDLE) };
}

pub fn state() -> State {
    STATE.get()
}

fn mmss(s: u64) -> String {
    format!("{}:{:02}", s / 60, s % 60)
}

/// Toggle: idle -> focus, running -> paused, paused -> running.
fn toggled(s: State, now: Instant, focus_secs: u64) -> State {
    match (s.phase, s.ends, s.left) {
        (Phase::Idle, ..) => State { phase: Phase::Focus, ends: Some(now + Duration::from_secs(focus_secs)), left: None, total: focus_secs },
        (_, Some(_), _) => State { ends: None, left: Some(s.remaining(now)), ..s },
        (_, None, left) => State { ends: Some(now + Duration::from_secs(left.unwrap_or(0))), left: None, ..s },
    }
}

/// What follows a finished phase: focus -> break, break -> idle.
fn next(s: State, now: Instant, break_secs: u64) -> State {
    match s.phase {
        Phase::Focus if break_secs > 0 => State { phase: Phase::Break, ends: Some(now + Duration::from_secs(break_secs)), left: None, total: break_secs },
        _ => State::IDLE,
    }
}

#[derive(Default)]
pub struct FocusTimer;

impl FocusTimer {
    fn sync(&self, ctx: &mut Ctx) {
        let s = state();
        if s.running() {
            ctx.timers.set(TICK, 1000, true);
        } else {
            ctx.timers.kill(TICK);
        }
        if s.phase == Phase::Idle {
            ctx.island.clear_activity("focus");
        } else {
            ctx.island.set_activity("focus", Box::new(FocusPill));
        }
        ctx.request_frame();
    }
}

impl Feature for FocusTimer {
    fn id(&self) -> &'static str {
        "focus"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        let w = &ctx.settings().widgets;
        let (focus, brk) = (w.focus_minutes.clamp(1, 600) as u64 * 60, w.break_minutes.min(600) as u64 * 60);
        let now = Instant::now();
        match ev {
            Event::Action(Action::TimerToggle) => {
                STATE.set(toggled(state(), now, focus));
                self.sync(ctx);
            }
            Event::Custom("focus.stop", _) => {
                STATE.set(State::IDLE);
                self.sync(ctx);
            }
            Event::Timer(TICK) => {
                let s = state();
                if s.running() && s.remaining(now) == 0 {
                    let n = next(s, now, brk);
                    STATE.set(n);
                    let (title, body) = match n.phase {
                        Phase::Break => (t("w.focus.done"), t("w.focus.done_body").replace("{n}", &(brk / 60).to_string())),
                        _ => (t("w.focus.break_over"), t("w.focus.break_over_body").to_string()),
                    };
                    ctx.island.push_notice(Notice { id: "focus".into(), icon: '\u{E916}', title: title.into(), body, ms: 5000, tab: Some("widgets") });
                    super::reminders::play_sound();
                    self.sync(ctx);
                } else {
                    ctx.request_frame();
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(TICK);
    }
}

/// The resting pill while a focus or break phase is on: a small ring and the time left.
struct FocusPill;

impl Activity for FocusPill {
    fn priority(&self) -> u8 {
        30
    }
    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let s = state();
        let now = Instant::now();
        let p = c.pal;
        let col = if s.phase == Phase::Break { Color::rgb(0x6CCB5F) } else if p.accent == Color::WHITE { p.fg } else { p.accent };
        let rad = (r.h / 2.0 - 8.0).clamp(5.0, 9.0);
        let (cx, cy) = (r.x + r.h / 2.0 + 2.0, r.cy());
        c.fill_circle(cx, cy, rad, Color::CLEAR);
        arc(c, cx, cy, rad, 0.0, std::f32::consts::TAU, p.fg3, 2.0);
        arc(c, cx, cy, rad, 0.0, std::f32::consts::TAU * s.fraction(now), col, 2.0);
        if r.w < r.h * 2.0 {
            return;
        }
        let txt = mmss(s.remaining(now));
        let a = if s.running() { 1.0 } else { 0.55 };
        c.text(&txt, Rect::new(r.r() - 86.0, r.y, 72.0, r.h), Font::mono(13.0).right(), p.fg.alpha(a));
    }
    fn on_click(&mut self, ctx: &mut Ctx) -> bool {
        ctx.emit(Event::Action(Action::TimerToggle));
        true
    }
}

pub struct FocusWidget {
    play: Button,
    minus: Button,
    plus: Button,
    stop: Button,
}

/// A button drawn in the accent colour.
pub fn accent(mut b: Button) -> Button {
    b.accent = true;
    b
}

impl Default for FocusWidget {
    fn default() -> Self {
        Self {
            play: accent(Button::icon('\u{E768}', t("w.focus.start"))),
            minus: Button::icon('\u{E738}', t("w.focus.less")),
            plus: Button::icon('\u{E710}', t("w.focus.more")),
            stop: Button::icon('\u{E71A}', t("w.focus.stop")),
        }
    }
}

impl FocusWidget {
    fn minutes(ctx: &mut Ctx, d: i32) {
        let m = (ctx.settings().widgets.focus_minutes as i32 + d).clamp(5, 120) as u32;
        ctx.update_settings("widgets.focus_minutes", |s| s.widgets.focus_minutes = m);
    }
}

thread_local! {
    /// (focus, break) minutes for drawing, refreshed from settings.
    static MINUTES: Cell<(u32, u32)> = const { Cell::new((25, 5)) };
}

impl Widget for FocusWidget {
    fn id(&self) -> &'static str {
        "focus"
    }
    fn name(&self) -> &'static str {
        "w.focus.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets")
        {
            let w = &ctx.settings().widgets;
            MINUTES.set((w.focus_minutes, w.break_minutes));
        }
    }
    fn stamp(&self) -> u64 {
        let s = state();
        super::hash_of(&(s.phase as u8, s.running(), s.remaining(Instant::now()), MINUTES.get()))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let s = state();
        let now = Instant::now();
        let (fm, bm) = MINUTES.get();
        let left = if s.phase == Phase::Idle { fm as u64 * 60 } else { s.remaining(now) };
        let (cx, cy, rad) = (r.x + 54.0, r.cy(), 38.0);
        let col = if s.phase == Phase::Break { Color::rgb(0x6CCB5F) } else if p.accent == Color::WHITE { p.fg } else { p.accent };
        arc(c, cx, cy, rad, 0.0, std::f32::consts::TAU, p.fg3.alpha(a * 0.6), 4.0);
        if s.phase != Phase::Idle {
            arc(c, cx, cy, rad, 0.0, std::f32::consts::TAU * s.fraction(now), col.alpha(a), 4.0);
        }
        c.text(&mmss(left), Rect::new(cx - 34.0, cy - 12.0, 68.0, 24.0), Font::mono(15.0).semibold().center(), p.fg.alpha(a));
        let x = r.x + 106.0;
        let title = match s.phase {
            Phase::Idle | Phase::Focus => t("w.focus.name"),
            Phase::Break => t("w.focus.break"),
        };
        c.text(title, Rect::new(x, r.y + 12.0, r.w - x - 8.0, 22.0), Font::ui(15.0).semibold(), p.fg.alpha(a));
        c.text(&format!("{fm} + {bm} min"), Rect::new(x, r.y + 34.0, r.w - x - 8.0, 18.0), Font::ui(12.0), p.fg2.alpha(a));
        self.play.icon = Some(if s.running() { '\u{E769}' } else { '\u{E768}' });
        self.play.draw(c, Rect::new(x, r.y + 64.0, 32.0, 32.0), a);
        self.minus.draw(c, Rect::new(x + 40.0, r.y + 66.0, 28.0, 28.0), a);
        self.plus.draw(c, Rect::new(x + 72.0, r.y + 66.0, 28.0, 28.0), a);
        if s.phase != Phase::Idle {
            self.stop.draw(c, Rect::new(x + 104.0, r.y + 66.0, 28.0, 28.0), a);
        }
    }
    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let busy = state().phase != Phase::Idle;
        let changes = [self.play.pointer(p), self.minus.pointer(p), self.plus.pointer(p), if busy { self.stop.pointer(p) } else { Change::None }];
        match changes {
            [Change::Commit(_), ..] => ctx.emit(Event::Action(Action::TimerToggle)),
            [_, Change::Commit(_), ..] => Self::minutes(ctx, -5),
            [_, _, Change::Commit(_), _] => Self::minutes(ctx, 5),
            [.., Change::Commit(_)] => ctx.emit(Event::Custom("focus.stop", serde_json::Value::Null)),
            _ => {}
        }
        changes.iter().any(|c| c.redraw())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pomodoro_cycle() {
        let t0 = Instant::now();
        let s = toggled(State::IDLE, t0, 1500);
        assert_eq!((s.phase, s.remaining(t0)), (Phase::Focus, 1500));
        let t1 = t0 + Duration::from_secs(100);
        let paused = toggled(s, t1, 1500);
        assert!(!paused.running());
        assert_eq!(paused.remaining(t1 + Duration::from_secs(500)), 1400, "paused time does not run");
        let t2 = t1 + Duration::from_secs(500);
        let resumed = toggled(paused, t2, 1500);
        assert_eq!(resumed.remaining(t2), 1400);
        let brk = next(resumed, t2, 300);
        assert_eq!((brk.phase, brk.total), (Phase::Break, 300));
        assert_eq!(next(brk, t2, 300).phase, Phase::Idle);
        assert_eq!(next(resumed, t2, 0).phase, Phase::Idle, "no break configured");
        assert_eq!(mmss(1499), "24:59");
        assert!((resumed.fraction(t2) - 1400.0 / 1500.0).abs() < 1e-6);
    }
}
