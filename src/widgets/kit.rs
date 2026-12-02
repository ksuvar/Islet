//! Shared plumbing for the network / system widgets: background jobs on short-lived threads, refresh
//! timers that run only while a widget is visible, and the common tile look (caption, big value, sub line).
//! Widgets draw content only; the host draws the tile frame.

use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Inner padding of a tile, DIP.
pub const PAD: f32 = 12.0;

/// Result slot of one background job. `run` starts a short-lived thread (COM MTA) unless one is still
/// busy; the thread stores its result and sends `Event::Custom(tag, Null)`; `take` collects it on that
/// event. Several instances may share a tag: each only finds its own result.
pub struct Job<T> {
    slot: Arc<Mutex<Option<T>>>,
    busy: bool,
}

impl<T> Default for Job<T> {
    fn default() -> Self {
        Self { slot: Arc::new(Mutex::new(None)), busy: false }
    }
}

impl<T: Send + 'static> Job<T> {
    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn run(&mut self, ctx: &Ctx, tag: &'static str, f: impl FnOnce() -> T + Send + 'static) {
        if self.busy {
            return;
        }
        let (slot, tx) = (self.slot.clone(), ctx.sender.clone());
        let spawned = std::thread::Builder::new().name(tag.into()).stack_size(512 * 1024).spawn(move || {
            use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            let v = f();
            if com {
                unsafe { CoUninitialize() };
            }
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(v);
            tx.send(Event::Custom(tag, serde_json::Value::Null));
        });
        match spawned {
            Ok(_) => self.busy = true,
            Err(e) => crate::log_warn!("{tag}: thread not started: {e}"),
        }
    }

    pub fn take(&mut self, ev: &Event, tag: &'static str) -> Option<T> {
        match ev {
            Event::Custom(t, _) if *t == tag => {
                let v = self.slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                if v.is_some() {
                    self.busy = false;
                }
                v
            }
            _ => None,
        }
    }
}

/// Timer names given back by dropped `Refresh`es, reused by the next ones.
static FREE_NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// A timer name for one widget instance (timers are named by `&'static str`). Names come back to
/// [`FREE_NAMES`] when their `Refresh` drops, so only as many are ever leaked as instances live at once.
fn timer_name(base: &str) -> &'static str {
    let mut free = FREE_NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = free.iter().position(|n| n.rsplit_once('.').is_some_and(|(b, _)| b == base)) {
        return free.swap_remove(i);
    }
    static N: AtomicU32 = AtomicU32::new(0);
    Box::leak(format!("{base}.{}", N.fetch_add(1, Ordering::Relaxed)).into_boxed_str())
}

/// A repeating refresh that runs only while the widget is visible.
pub struct Refresh {
    base: &'static str,
    /// Taken on the first `shown(true)`: widgets built only to be looked at (`widgets::make`) take none.
    timer: Option<&'static str>,
    period: Duration,
    last: Option<Instant>,
    pub visible: bool,
}

impl Drop for Refresh {
    fn drop(&mut self) {
        if let Some(n) = self.timer {
            FREE_NAMES.lock().unwrap_or_else(|e| e.into_inner()).push(n);
        }
    }
}

impl Refresh {
    pub fn new(base: &'static str, period: Duration) -> Self {
        Self { base, timer: None, period, last: None, visible: false }
    }

    /// Starts / stops the timer; true when the widget just became visible and its data is stale.
    pub fn shown(&mut self, ctx: &mut Ctx, visible: bool) -> bool {
        self.visible = visible;
        if visible {
            let base = self.base;
            let timer = *self.timer.get_or_insert_with(|| timer_name(base));
            ctx.timers.set(timer, self.period.as_millis() as u32, true);
            self.last.is_none_or(|t| t.elapsed() >= self.period)
        } else {
            if let Some(n) = self.timer {
                ctx.timers.kill(n);
            }
            false
        }
    }

    /// True when `ev` is this refresh's tick (only while visible: a reused name may still have a stray tick).
    pub fn fired(&self, ev: &Event) -> bool {
        self.visible && matches!(ev, Event::Timer(n) if Some(*n) == self.timer)
    }

    /// Data fetched now.
    pub fn mark(&mut self) {
        self.last = Some(Instant::now());
    }

    /// Forget the data age (settings changed): the next `shown(true)` refreshes.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// Small caption at the top of a tile.
pub fn caption(c: &Canvas, r: Rect, s: &str, alpha: f32) -> Rect {
    let cap = Rect::new(r.x + PAD, r.y + PAD - 2.0, r.w - 2.0 * PAD, 16.0);
    c.text(s, cap, Font::ui(12.0).semibold(), c.pal.fg2.alpha(alpha));
    cap
}

/// A centred status line ("Loading…", an error) under the caption.
pub fn status(c: &Canvas, r: Rect, s: &str, alpha: f32) {
    c.text(s, Rect::new(r.x + PAD, r.y + 28.0, r.w - 2.0 * PAD, r.h - 40.0), Font::ui(12.0).center(), c.pal.fg3.alpha(alpha));
}

/// "7°" in the user's unit (`f` = Fahrenheit already requested from the source).
pub fn temp(v: f64) -> String {
    format!("{}°", v.round() as i64)
}

/// Bytes per second as "1.2 MB/s" or, with `bits`, "9.6 Mbps".
pub fn rate(bytes_per_s: f64, bits: bool) -> String {
    let (v, units) = if bits { (bytes_per_s * 8.0, ["bps", "Kbps", "Mbps", "Gbps"]) } else { (bytes_per_s, ["B/s", "KB/s", "MB/s", "GB/s"]) };
    let mut v = v.max(0.0);
    let mut i = 0;
    while v >= 1000.0 && i < 3 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 { format!("{:.0} {}", v, units[i]) } else { format!("{:.1} {}", v, units[i]) }
}

/// "1 h 05 m" / "12 m" / "< 1 m" for a duration in seconds.
pub fn dur(secs: u64) -> String {
    let m = secs / 60;
    match m {
        0 => crate::i18n::t("wb.under_minute").to_string(),
        1..60 => format!("{m} m"),
        _ => format!("{} h {:02} m", m / 60, m % 60),
    }
}

/// Price-like number with sensible decimals: 70123 -> "70,123", 1.0907 -> "1.0907", 0.000012 -> "0.000012".
pub fn num(v: f64) -> String {
    let a = v.abs();
    let dec = if a >= 1000.0 {
        0
    } else if a >= 10.0 {
        2
    } else if a >= 0.01 {
        4
    } else {
        8
    };
    let s = format!("{v:.dec$}");
    let (int, frac) = s.split_once('.').map_or((s.as_str(), None), |(i, f)| (i, Some(f)));
    let (sign, digits) = int.strip_prefix('-').map_or(("", int), |d| ("-", d));
    let mut grouped = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match frac {
        Some(f) if dec == 8 => format!("{sign}{grouped}.{}", f.trim_end_matches('0')),
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// Today's local date as "YYYY-MM-DD".
pub fn today() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}

/// Colour for a "good / fair / bad" level in 0..=1 (green -> amber -> red).
pub fn level_color(t: f32) -> Color {
    let (g, a, r) = (Color::rgb(0x3FB950), Color::rgb(0xE3A008), Color::rgb(0xE5534B));
    if t < 0.5 { g.lerp(a, t * 2.0) } else { a.lerp(r, (t - 0.5) * 2.0) }
}

/// A thin horizontal level bar (track + fill) for 0..=1.
pub fn bar(c: &Canvas, r: Rect, v: f32, fill: Color, alpha: f32) {
    let track = if c.pal.oled { Color::CLEAR } else { c.pal.control };
    c.fill_rrect(r, r.h / 2.0, track.alpha(alpha));
    if c.pal.oled {
        c.stroke_rrect(r, r.h / 2.0, c.pal.hairline.alpha(alpha), 1.0);
    }
    let w = (r.w * v.clamp(0.0, 1.0)).max(r.h);
    c.fill_rrect(Rect::new(r.x, r.y, w, r.h), r.h / 2.0, fill.alpha(alpha));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timer_names_are_reused_after_drop() {
        let a = timer_name("test.kit.reuse");
        let b = timer_name("test.kit.reuse");
        assert_ne!(a, b);
        let mut r = Refresh::new("test.kit.reuse", Duration::from_secs(1));
        assert!(r.timer.is_none(), "no name until shown");
        r.timer = Some(a);
        drop(r);
        assert_eq!(timer_name("test.kit.reuse"), a);
        assert_ne!(timer_name("test.kit.other"), a);
    }

    #[test]
    fn formats_numbers() {
        assert_eq!(num(70123.4), "70,123");
        assert_eq!(num(-1234567.0), "-1,234,567");
        assert_eq!(num(1.0907), "1.0907");
        assert_eq!(num(25.5), "25.50");
        assert_eq!(num(0.000012), "0.000012");
        assert_eq!(rate(0.0, false), "0 B/s");
        assert_eq!(rate(1_234_000.0, false), "1.2 MB/s");
        assert_eq!(rate(1_234_000.0, true), "9.9 Mbps");
        assert_eq!(rate(512.0, true), "4.1 Kbps");
        assert_eq!(temp(-0.4), "0°");
        assert_eq!(temp(7.6), "8°");
        assert_eq!(dur(65 * 60), "1 h 05 m");
        assert_eq!(dur(600), "10 m");
    }
}
