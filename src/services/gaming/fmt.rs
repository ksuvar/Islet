//! Readouts of the strip and how it shrinks to fit (pure).

use crate::settings::{NetUnit, TempUnit};

/// Strip items in display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Fps,
    Cpu,
    Gpu,
    Ram,
    Down,
    Up,
    Clock,
}

impl Kind {
    /// Items with a usage bar.
    pub fn has_bar(self) -> bool {
        matches!(self, Kind::Cpu | Kind::Gpu | Kind::Ram)
    }
}

/// Dropped first when the strip runs out of room: Upload, then Network, then from the right; FPS last.
const DROP_ORDER: [Kind; 7] = [Kind::Up, Kind::Down, Kind::Clock, Kind::Ram, Kind::Gpu, Kind::Cpu, Kind::Fps];

/// Which items fit in `max` DIPs. `items` = (kind, width without bar); every item is `gap` apart, `pad` on
/// both ends, `bar` extra for items with a usage bar. Bars give way before any reading.
/// Returns (bars shown, kept flags in `items` order, total width).
pub fn fit(items: &[(Kind, f32)], bars: bool, bar: f32, gap: f32, pad: f32, max: f32) -> (bool, Vec<bool>, f32) {
    let mut keep = vec![true; items.len()];
    let mut bars = bars;
    let width = |keep: &[bool], bars: bool| {
        let kept = items.iter().zip(keep).filter(|(_, k)| **k);
        let (n, w) = kept.fold((0, 0.0), |(n, w), ((kind, iw), _)| (n + 1, w + iw + if bars && kind.has_bar() { bar } else { 0.0 }));
        if n == 0 { 0.0 } else { w + gap * (n - 1) as f32 + 2.0 * pad }
    };
    let mut order = DROP_ORDER.iter();
    loop {
        let w = width(&keep, bars);
        if w <= max {
            return (bars, keep, w);
        }
        if bars {
            bars = false;
            continue;
        }
        let Some(k) = order.next() else { return (bars, keep, w) };
        if let Some(i) = items.iter().position(|(x, _)| x == k) {
            keep[i] = false;
        }
    }
}

/// "144", or an en dash when no frames are known.
pub fn fps(f: Option<f32>) -> String {
    f.map_or("\u{2013}".into(), |f| format!("{}", f.round() as i64))
}

/// "23%", or an en dash.
pub fn pct(p: Option<f32>) -> String {
    p.map_or("\u{2013}".into(), |p| format!("{}%", p.clamp(0.0, 100.0).round() as i64))
}

/// "54°" in the user's unit.
pub fn temp(c: f32, unit: TempUnit) -> String {
    let v = match unit {
        TempUnit::Celsius => c,
        TempUnit::Fahrenheit => c * 9.0 / 5.0 + 32.0,
    };
    format!("{}\u{b0}", v.round() as i64)
}

/// Network speed in bytes ("12.3 MB/s", like file downloads) or bits ("98 Mbps", like speed tests).
/// Decimal units; one decimal below 10.
pub fn rate(bytes_per_s: Option<f64>, unit: NetUnit) -> String {
    let Some(b) = bytes_per_s else { return "\u{2013}".into() };
    let (v, units) = match unit {
        NetUnit::Bytes => (b.max(0.0), ["KB/s", "MB/s", "GB/s"]),
        NetUnit::Bits => (b.max(0.0) * 8.0, ["kbps", "Mbps", "Gbps"]),
    };
    let (n, u) = if v < 1e6 {
        (v / 1e3, units[0])
    } else if v < 1e9 {
        (v / 1e6, units[1])
    } else {
        (v / 1e9, units[2])
    };
    if n < 10.0 && u != units[0] { format!("{n:.1} {u}") } else { format!("{} {u}", n.round() as i64) }
}

/// "21:05" or "9:05 PM".
pub fn clock(h: u16, m: u16, twelve: bool) -> String {
    if twelve {
        let h12 = if h % 12 == 0 { 12 } else { h % 12 };
        format!("{h12}:{m:02} {}", if h < 12 { "AM" } else { "PM" })
    } else {
        format!("{h:02}:{m:02}")
    }
}

/// Usage level 0..1 to a bar colour step: 0 normal, 1 high (>= 80 %), 2 critical (>= 95 %).
pub fn level(p: f32) -> u8 {
    match p {
        p if p >= 95.0 => 2,
        p if p >= 80.0 => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readouts() {
        assert_eq!(fps(Some(143.6)), "144");
        assert_eq!(fps(None), "\u{2013}");
        assert_eq!(pct(Some(23.4)), "23%");
        assert_eq!(pct(Some(130.0)), "100%");
        assert_eq!(temp(54.4, TempUnit::Celsius), "54\u{b0}");
        assert_eq!(temp(100.0, TempUnit::Fahrenheit), "212\u{b0}");
        assert_eq!(clock(21, 5, false), "21:05");
        assert_eq!(clock(21, 5, true), "9:05 PM");
        assert_eq!(clock(0, 0, true), "12:00 AM");
        assert_eq!(clock(12, 30, true), "12:30 PM");
        assert_eq!((level(50.0), level(85.0), level(99.0)), (0, 1, 2));
    }

    #[test]
    fn rates_in_bytes_and_bits() {
        assert_eq!(rate(None, NetUnit::Bytes), "\u{2013}");
        assert_eq!(rate(Some(0.0), NetUnit::Bytes), "0 KB/s");
        assert_eq!(rate(Some(640_000.0), NetUnit::Bytes), "640 KB/s");
        assert_eq!(rate(Some(12_345_678.0), NetUnit::Bytes), "12 MB/s");
        assert_eq!(rate(Some(1_234_567.0), NetUnit::Bytes), "1.2 MB/s");
        assert_eq!(rate(Some(2.5e9), NetUnit::Bytes), "2.5 GB/s");
        // 12.25 MB/s = 98 Mbps.
        assert_eq!(rate(Some(12_250_000.0), NetUnit::Bits), "98 Mbps");
        assert_eq!(rate(Some(50_000.0), NetUnit::Bits), "400 kbps");
        assert_eq!(rate(Some(125_000_000.0), NetUnit::Bits), "1.0 Gbps");
    }

    #[test]
    fn shrinks_in_the_promised_order() {
        let items = [(Kind::Fps, 50.0), (Kind::Cpu, 60.0), (Kind::Gpu, 60.0), (Kind::Ram, 60.0), (Kind::Down, 80.0), (Kind::Up, 80.0), (Kind::Clock, 40.0)];
        // Everything + bars: 430 + 3 * 20 + 6 * 10 + 2 * 8 = 566.
        let (bars, keep, w) = fit(&items, true, 20.0, 10.0, 8.0, 600.0);
        assert!(bars && keep.iter().all(|k| *k));
        assert_eq!(w, 566.0);
        // Bars go first...
        let (bars, keep, w) = fit(&items, true, 20.0, 10.0, 8.0, 520.0);
        assert!(!bars && keep.iter().all(|k| *k) && w == 506.0);
        // ...then Upload, then Network.
        let (_, keep, _) = fit(&items, true, 20.0, 10.0, 8.0, 500.0);
        assert_eq!(keep, [true, true, true, true, true, false, true]);
        let (_, keep, w) = fit(&items, false, 20.0, 10.0, 8.0, 340.0);
        assert_eq!(keep, [true, true, true, true, false, false, true]);
        assert_eq!(w, 326.0);
        // FPS is the last to go; nothing fits in nothing.
        let (_, keep, _) = fit(&items, false, 20.0, 10.0, 8.0, 70.0);
        assert_eq!(keep, [true, false, false, false, false, false, false]);
        let (_, keep, w) = fit(&items, false, 20.0, 10.0, 8.0, 10.0);
        assert!(keep.iter().all(|k| !*k) && w == 0.0);
    }
}
