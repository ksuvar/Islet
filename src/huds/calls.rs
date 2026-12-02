//! Call timer: while any app (not ignored) uses the microphone, the pill shows a call activity (priority 50)
//! with the elapsed time and the mute state; in Bar mode a click on it toggles the mute. The state lives here
//! (UI thread) so the Calls tab reads the same call.
//!
//! Meeting clock hook: a calendar feature reports the current meeting with
//! `Event::Custom("meeting", {"title": "...", "end": <unix seconds>})` (`{"end": 0}` or null clears it); the
//! Calls tab shows "ends in N min" while `calls.meeting_clock` is on.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::island::activity::Activity;
use crate::services::{mic, privacy::Usage};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TICK: &str = "calls.tick";
pub const GREEN: Color = Color::rgb(0x30d158);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meeting {
    pub title: String,
    /// Unix seconds.
    pub end: u64,
}

thread_local! {
    static CALL: Cell<Option<Instant>> = const { Cell::new(None) };
    static APPS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    static MUTED: Cell<bool> = const { Cell::new(false) };
    static MEETING: RefCell<Option<Meeting>> = const { RefCell::new(None) };
}

/// When the current call started (None = no app uses the microphone).
pub fn call_start() -> Option<Instant> {
    CALL.get()
}
/// Apps using the microphone right now.
pub fn call_apps() -> Vec<String> {
    APPS.with_borrow(|a| a.clone())
}
pub fn muted() -> bool {
    MUTED.get()
}
pub fn meeting() -> Option<Meeting> {
    MEETING.with_borrow(|m| m.clone())
}

pub fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "4:07" / "1:02:03".
pub fn fmt_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Minutes until `end` (rounded up), None once it is over.
pub fn minutes_left(end: u64, now: u64) -> Option<u64> {
    (end > now).then(|| (end - now).div_ceil(60))
}

/// Mic users that count as a call (our own recorder is not one).
fn callers(u: &Usage) -> Vec<String> {
    u.mic.iter().filter(|a| !a.eq_ignore_ascii_case("islet")).cloned().collect()
}

struct CallPill {
    start: Instant,
    muted: bool,
}

impl Activity for CallPill {
    fn priority(&self) -> u8 {
        50
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        c.fill_circle(r.x + pad, r.cy(), 11.0, GREEN);
        c.icon('\u{E717}', Rect::new(r.x + pad - 11.0, r.cy() - 11.0, 22.0, 22.0), 12.0, Color::WHITE);
        let tw = 64.0;
        c.text(&fmt_elapsed(self.start.elapsed()), Rect::new(r.r() - pad - tw + 4.0, r.y, tw, r.h), Font::mono(13.0).right(), GREEN);
        if self.muted {
            c.icon('\u{EC54}', Rect::new(r.r() - pad - tw - 22.0, r.y, 22.0, r.h), 13.0, super::battery::RED);
        } else {
            c.icon('\u{E720}', Rect::new(r.r() - pad - tw - 22.0, r.y, 22.0, r.h), 13.0, p.fg2);
        }
    }

    fn on_click(&mut self, ctx: &mut Ctx) -> bool {
        ctx.emit(Event::Action(Action::MicMute));
        true
    }
}

#[derive(Default)]
pub struct Calls;

impl Calls {
    fn sync(&self, ctx: &mut Ctx) {
        match CALL.get() {
            Some(start) if ctx.settings().calls.call_timer => {
                ctx.island.set_activity("call", Box::new(CallPill { start, muted: MUTED.get() }));
                if !ctx.timers.is_set(TICK) {
                    ctx.timers.set(TICK, 1000, true);
                }
            }
            _ => {
                ctx.island.clear_activity("call");
                ctx.timers.kill(TICK);
            }
        }
    }
}

impl Feature for Calls {
    fn id(&self) -> &'static str {
        "calls"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom("privacy", v) => {
                let apps = callers(&Usage::from_event(v));
                let active = !apps.is_empty();
                if active != CALL.get().is_some() {
                    CALL.set(active.then(Instant::now));
                    crate::log_info!("calls: call {}", if active { "started" } else { "ended" });
                }
                APPS.set(apps);
                self.sync(ctx);
            }
            Event::Custom("mic", v) => {
                let (m, _) = mic::parse(v);
                if MUTED.replace(m) != m {
                    self.sync(ctx);
                }
            }
            Event::Custom("meeting", v) => {
                let end = v["end"].as_u64().unwrap_or(0);
                let m = (end > 0).then(|| Meeting { title: v["title"].as_str().unwrap_or_default().to_string(), end });
                MEETING.set(m);
                ctx.request_frame();
            }
            Event::Timer(TICK) => ctx.request_frame(),
            Event::SettingsChanged(p) if crate::settings::touched(p, "calls.call_timer") => self.sync(ctx),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats() {
        assert_eq!(fmt_elapsed(Duration::from_secs(247)), "4:07");
        assert_eq!(fmt_elapsed(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(minutes_left(1000, 1000), None);
        assert_eq!(minutes_left(1061, 1000), Some(2));
        assert_eq!(minutes_left(1060, 1000), Some(1));
    }

    #[test]
    fn own_recorder_is_not_a_call() {
        let u = Usage { mic: vec!["Islet".into(), "Zoom".into()], ..Default::default() };
        assert_eq!(callers(&u), vec!["Zoom".to_string()]);
    }
}
