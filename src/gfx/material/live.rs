//! The `surfaces` feature: the UI-thread side of the materials.
//! - Wakes the frame scheduler when a live backdrop has a new frame or the glass highlight must follow the
//!   pointer (`wake()` is callable from any thread; one queued event at a time).
//! - OLED auto-dim: after `appearance.oled_auto_dim_min` idle minutes the OLED palette dims (`oled::set_dimmed`)
//!   and returns on the next input. Timers only; no hooks.

use crate::app::{Ctx, Feature};
use crate::event::{Event, Sender};
use crate::settings::{self, Surface};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const WAKE_EVENT: &str = "surfaces.frame";
const T_IDLE: &str = "surfaces.oled_idle";

static SENDER: OnceLock<Sender> = OnceLock::new();
/// A wake event is queued and not handled yet: further wakes are dropped (they would redraw the same frame).
static QUEUED: AtomicBool = AtomicBool::new(false);

/// Ask the UI thread for one redraw of every island window. Any thread.
pub fn wake() {
    if let Some(s) = SENDER.get()
        && !QUEUED.swap(true, Ordering::AcqRel)
    {
        s.send(Event::Custom(WAKE_EVENT, serde_json::Value::Null));
    }
}

#[derive(Default)]
pub struct Surfaces {
    /// Idle threshold in ms while OLED auto-dim is on.
    dim_ms: Option<u32>,
}

impl Feature for Surfaces {
    fn id(&self) -> &'static str {
        "surfaces"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        let _ = SENDER.set(ctx.sender.clone());
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom(WAKE_EVENT, _) => {
                QUEUED.store(false, Ordering::Release);
                ctx.request_frame();
            }
            Event::SettingsChanged(paths) => {
                // The island has made the new material by now; captures it no longer uses stop here.
                if !super::glass::live_allowed(ctx.settings()) {
                    super::glass::stop_captures();
                }
                if settings::touched(paths, "appearance") {
                    self.sync(ctx);
                }
            }
            Event::Timer(T_IDLE) => self.check_idle(ctx),
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(T_IDLE);
        super::glass::stop_captures();
    }
}

impl Surfaces {
    fn sync(&mut self, ctx: &mut Ctx) {
        let a = &ctx.settings().appearance;
        self.dim_ms = (a.surface == Surface::PureBlack && a.oled_auto_dim_min > 0).then(|| a.oled_auto_dim_min.saturating_mul(60_000));
        if super::oled::set_dimmed(false) {
            ctx.request_frame();
        }
        match self.dim_ms {
            Some(ms) => ctx.timers.set(T_IDLE, ms, false),
            None => ctx.timers.kill(T_IDLE),
        }
    }

    fn check_idle(&mut self, ctx: &mut Ctx) {
        let Some(limit) = self.dim_ms else { return };
        let (dim, next) = idle_plan(idle_ms(), limit);
        if super::oled::set_dimmed(dim) {
            ctx.request_frame();
        }
        ctx.timers.set(T_IDLE, next, false);
    }
}

/// Whether to be dimmed after `idle` ms without input, and when to look again: at the threshold while active;
/// every second while dimmed (no input hooks; the next input brightens within a second).
fn idle_plan(idle: u32, limit: u32) -> (bool, u32) {
    if idle >= limit { (true, 1000) } else { (false, (limit - idle).max(1000)) }
}

/// Milliseconds since the last keyboard / mouse input in this session.
pub(crate) fn idle_ms() -> u32 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe {
        if GetLastInputInfo(&mut li).as_bool() { GetTickCount().wrapping_sub(li.dwTime) } else { 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_plan_dims_at_the_limit_and_rechecks() {
        assert_eq!(idle_plan(0, 60_000), (false, 60_000));
        assert_eq!(idle_plan(59_500, 60_000), (false, 1000), "never re-arm faster than 1 s");
        assert_eq!(idle_plan(45_000, 60_000), (false, 15_000));
        assert_eq!(idle_plan(60_000, 60_000), (true, 1000));
        assert!(!idle_plan(10, 60_000).0, "input brightens again");
    }
}
