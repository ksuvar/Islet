//! Widgets shown in the island's Widgets tab (`island/tabs/widgets.rs`) and, dragged off the card, on the
//! desktop (`desktop.rs`). One file per widget; add it with ONE line in `all_widgets()`. Widget-related
//! features (desktop host, focus timer, reminders...) register in `register()`.
//!
//! Hosting: every placement gets its own instance (`make(id)`), so state that must be the same everywhere
//! (to-dos, the note, the focus timer, reminders) lives in settings or in a feature, not in the widget.
//! Hosts draw a widget translated so its rect starts at (0, 0); pointer coordinates use that same space.
//! After construction (and on every settings change) a widget gets `Event::SettingsChanged`; read what it
//! needs there. Hosts redraw when `stamp()` changes (checked after every event and once a minute), when the
//! widget calls `ctx.request_frame()` while handling an event, on input that returns true, and every frame
//! while `animating()`. Network and sampling widgets start their refresh in `shown(true)` and stop it when hidden.

pub mod air_quality;
pub mod analog;
pub mod astro;
pub mod batteries;
pub mod calc;
pub mod countdown;
pub mod currency;
pub mod day_clock;
pub mod desktop;
pub mod focus;
pub mod http;
pub mod http_get;
pub mod ics;
pub mod kit;
pub mod music_cover;
pub mod note;
pub mod photos;
pub mod ping;
pub mod progress;
pub mod remind_parse;
pub mod reminders;
pub mod sun_moon;
pub mod system;
pub mod text;
pub mod ticker;
pub mod time;
pub mod today;
pub mod todo;
pub mod tz;
pub mod usage;
pub mod weather;
pub mod website_check;
pub mod world_clock;

use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::{Canvas, Rect};
use crate::island::tabs::{Key, Pointer};

/// Island tile sizes in DIPs: one column, and a full-width tile (two columns).
pub const TILE: (f32, f32) = (248.0, 112.0);
pub const WIDE: (f32, f32) = (504.0, 112.0);

pub fn register(f: &mut Vec<Box<dyn Feature>>) {
    f.push(Box::new(desktop::Desktop::default()));
    f.push(Box::new(focus::FocusTimer::default()));
    f.push(Box::new(reminders::Reminders::default()));
    f.push(Box::new(usage::UsageTracker::default()));
    f.push(Box::new(weather::Locator::default()));
}

pub fn all_widgets() -> Vec<Box<dyn Widget>> {
    vec![
        Box::new(today::Today::default()),
        Box::new(focus::FocusWidget::default()),
        Box::new(world_clock::Clock::default()),
        Box::new(todo::Todo::default()),
        Box::new(note::Note::default()),
        Box::new(countdown::Countdown::default()),
        Box::new(calc::Calculator::default()),
        Box::new(analog::Analog::default()),
        Box::new(day_clock::DayClock::default()),
        Box::new(progress::Progress::default()),
        Box::new(sun_moon::SunMoon::default()),
        Box::new(reminders::RemindersWidget::default()),
        Box::new(weather::Weather::new(false)),
        Box::new(weather::Weather::new(true)),
        Box::new(air_quality::AirQuality::default()),
        Box::new(currency::Currency::default()),
        Box::new(ticker::Ticker::default()),
        Box::new(website_check::WebsiteCheck::default()),
        Box::new(ping::Ping::default()),
        Box::new(system::System::default()),
        Box::new(batteries::Batteries::default()),
        Box::new(usage::Usage::new(false)),
        Box::new(usage::Usage::new(true)),
        Box::new(photos::Photos::default()),
        Box::new(music_cover::Cover::new(false)),
        Box::new(music_cover::Cover::new(true)),
    ]
}

/// A fresh instance of widget `id` (None for unknown ids, e.g. from a newer settings file).
// shortcut: builds every widget to pick one; constructors are cheap (no I/O), fine for a few dozen widgets.
pub fn make(id: &str) -> Option<Box<dyn Widget>> {
    all_widgets().into_iter().find(|w| w.id() == id)
}

pub trait Widget {
    /// Stable id stored in settings (`widgets.island`, `widgets.desktop[].id`).
    fn id(&self) -> &'static str;
    /// i18n key of the display name.
    fn name(&self) -> &'static str;
    /// Size in DIPs. The island fits it into a `TILE` (or a `WIDE` row when wider than a tile, height capped
    /// at the tile's); the desktop uses `desktop_size`.
    fn size(&self) -> (f32, f32);
    /// Draws into `r` (the host translates so `r` starts at the origin).
    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32);
    fn on_event(&mut self, _ctx: &mut Ctx, _ev: &Event) {}
    /// Pointer in the widget's own DIPs (same space as `draw`); return true to redraw.
    fn pointer(&mut self, _ctx: &mut Ctx, _p: Pointer) -> bool {
        false
    }
    /// Wheel notches over the widget; return true when consumed (the host redraws).
    fn wheel(&mut self, _ctx: &mut Ctx, _d: f32) -> bool {
        false
    }
    /// Keys while one of the widget's fields has focus (see `caret`). Return true to redraw.
    fn key(&mut self, _ctx: &mut Ctx, _k: Key) -> bool {
        false
    }
    /// Caret rect (widget DIPs) while a text field has focus: the host then routes keys here and places the IME.
    fn caret(&self) -> Option<Rect> {
        None
    }
    /// The host took keyboard focus away (card closed, click elsewhere): drop field focus.
    fn blur(&mut self, _ctx: &mut Ctx) {}
    /// Changes whenever the picture changes (minute, timer second, data); hosts redraw when it differs.
    fn stamp(&self) -> u64 {
        0
    }
    /// The widget became visible (true) or hidden; start/stop lazy work here.
    fn shown(&mut self, _ctx: &mut Ctx, _visible: bool) {}
    /// Size on the desktop (defaults to the island size).
    fn desktop_size(&self) -> (f32, f32) {
        self.size()
    }
    /// On the desktop, draw without the panel behind it (just the words / the face).
    fn bare(&self) -> bool {
        false
    }
    /// Widgets that are visible and changing every frame return true (keep this rare).
    fn animating(&self) -> bool {
        false
    }
}

/// Runs `f` with the canvas origin moved by (x, y) DIPs on top of the current transform (hosts draw each
/// widget at its own origin).
pub fn translated(c: &mut Canvas, x: f32, y: f32, f: impl FnOnce(&mut Canvas)) {
    let mut m = windows_numerics::Matrix3x2::default();
    unsafe { c.dc.GetTransform(&mut m) };
    let moved = windows_numerics::Matrix3x2 { m31: m.m31 + m.m11 * x + m.m21 * y, m32: m.m32 + m.m12 * x + m.m22 * y, ..m };
    unsafe { c.dc.SetTransform(&moved) };
    f(c);
    unsafe { c.dc.SetTransform(&m) };
}

/// The tile behind a widget: a subtle fill (an outline on OLED) with Windows 11 radii.
pub fn panel(c: &Canvas, r: Rect, a: f32) {
    let p = c.pal;
    if p.oled {
        c.stroke_rrect(r.inset(0.5, 0.5), 8.0, p.hairline.alpha(a), 1.0);
    } else {
        c.fill_rrect(r, 8.0, p.control.alpha(a * 0.6));
    }
}

/// A minute counter in local time: the usual `stamp()` part of clocks.
pub fn minute_stamp() -> u64 {
    (time::unix_now() / 60) as u64
}

/// Hash of anything printable, for `stamp()`.
pub fn hash_of<T: std::hash::Hash + ?Sized>(v: &T) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_are_unique_and_named() {
        let all = super::all_widgets();
        let mut ids: Vec<_> = all.iter().map(|w| w.id()).collect();
        ids.sort_unstable();
        let n = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), n, "duplicate widget id");
        for w in &all {
            assert_ne!(crate::i18n::t(w.name()), w.name(), "{} has no name string", w.id());
            assert!(super::make(w.id()).is_some());
        }
        assert!(super::make("nope").is_none());
    }
}
