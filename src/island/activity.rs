//! Live activities: what owns the resting pill. Features call `ctx.island.set_activity(id, Box::new(..))`
//! and `clear_activity(id)`; the arbiter shows the highest priority one.
//!
//! Priority guide: 0 resting content (time, pet...), 10 downloads/exports, 20 music, 30 timers/reminders,
//! 40 agent working, 50 call, 60 recording/sensor alerts.

use crate::app::Ctx;
use crate::gfx::{Canvas, Rect};

pub trait Activity {
    fn priority(&self) -> u8;
    /// Pill width in DIPs (top positions). The resting pill is 212.
    fn pill_width(&self) -> f32 {
        super::shape::PILL_W
    }
    /// `t` = seconds since app start, for time-based drawing during animation frames.
    fn draw_pill(&self, c: &mut Canvas, r: Rect, t: f32);
    /// Click on the closed pill. Only in Bar mode: in Floating mode the closed pill is click-through and
    /// opens by resting on it. Return true when handled (the card then does not open).
    fn on_click(&mut self, _ctx: &mut Ctx) -> bool {
        false
    }
    /// True while the pill needs continuous frames (visualizer, spinner...). Keep this rare.
    fn animating(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct Arbiter {
    items: Vec<(&'static str, Box<dyn Activity>)>,
}

impl Arbiter {
    pub fn set(&mut self, id: &'static str, a: Option<Box<dyn Activity>>) {
        self.items.retain(|(i, _)| *i != id);
        if let Some(a) = a {
            self.items.push((id, a));
        }
    }

    fn top(&self) -> Option<usize> {
        // Ties: the most recently set wins.
        self.items.iter().enumerate().rev().max_by_key(|(_, (_, a))| a.priority()).map(|(i, _)| i)
    }

    pub fn current(&self) -> Option<&dyn Activity> {
        self.top().map(|i| &*self.items[i].1)
    }

    pub fn current_mut(&mut self) -> Option<&mut Box<dyn Activity>> {
        self.top().map(|i| &mut self.items[i].1)
    }

    pub fn current_id(&self) -> Option<&'static str> {
        self.top().map(|i| self.items[i].0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct P(u8);
    impl Activity for P {
        fn priority(&self) -> u8 {
            self.0
        }
        fn draw_pill(&self, _: &mut Canvas, _: Rect, _: f32) {}
    }

    #[test]
    fn highest_priority_wins() {
        let mut a = Arbiter::default();
        assert!(a.current_id().is_none());
        a.set("music", Some(Box::new(P(20))));
        a.set("pet", Some(Box::new(P(0))));
        assert_eq!(a.current_id(), Some("music"));
        a.set("call", Some(Box::new(P(50))));
        assert_eq!(a.current_id(), Some("call"));
        a.set("call", None);
        assert_eq!(a.current_id(), Some("music"));
    }
}
