//! Frame-time math for the FPS counter (pure). Timestamps are QPC ticks from ETW event headers
//! (`etw.rs` starts its session with QPC clock resolution).
//!
//! A present can show up in several events (the app's DXGI call, then the kernel's history token or flip).
//! Each source alone fires once per frame, so frames are counted per source and the best source that has
//! frames wins: never summed, so a frame is never counted twice.

use std::collections::VecDeque;

/// Where a present was seen, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Src {
    /// Microsoft-Windows-DXGI Present_Start / PresentMultiplaneOverlay_Start (D3D10/11/12 apps).
    Dxgi = 0,
    /// Microsoft-Windows-DxgKrnl PresentHistoryDetailed_Start (flip/composed presents of any API).
    HistoryDetailed = 1,
    /// DxgKrnl PresentHistory_Start (older Windows builds).
    History = 2,
    /// DxgKrnl Flip_Info / FlipMultiPlaneOverlay_Info (exclusive / independent flip).
    Flip = 3,
    /// DxgKrnl Present_Info (blt-model D3DKMTPresent: OpenGL, old Vulkan paths).
    Kmt = 4,
}
pub const SOURCES: usize = 5;

/// Event ids (PresentMon's provider manifests).
pub fn source(dxgi: bool, id: u16) -> Option<Src> {
    Some(match (dxgi, id) {
        (true, 0x2a | 0x37) => Src::Dxgi,
        (false, 0xd7) => Src::HistoryDetailed,
        (false, 0xab) => Src::History,
        (false, 0xa8 | 0xfc) => Src::Flip,
        (false, 0xb8) => Src::Kmt,
        _ => return None,
    })
}

/// At most this many timestamps per source (a 1000 fps game over 2 s).
const MAX: usize = 2048;

/// Recent present timestamps of one process.
#[derive(Default, Debug)]
pub struct Frames {
    ts: [VecDeque<i64>; SOURCES],
    /// Newest timestamp seen (events from different CPUs may arrive slightly out of order).
    pub newest: i64,
}

impl Frames {
    /// Adds a present at `t`, forgetting those more than `keep` ticks older than the newest.
    pub fn push(&mut self, s: Src, t: i64, keep: i64) {
        self.newest = self.newest.max(t);
        let q = &mut self.ts[s as usize];
        q.push_back(t);
        while q.front().is_some_and(|&f| self.newest - f > keep) || q.len() > MAX {
            q.pop_front();
        }
    }

    /// Frames per second over the last `window` ticks of presents, from the best source with at least two
    /// frames in it. The window ends at the newest present, not at `now`: real-time ETW delivers events up to
    /// a flush period late. None when nothing presented for `stale` ticks before `now` (paused, minimized).
    pub fn fps(&self, now: i64, freq: i64, window: i64, stale: i64) -> Option<f32> {
        if self.newest == 0 || now - self.newest > stale {
            return None;
        }
        self.ts.iter().find_map(|q| rate(q.iter().copied().filter(|&t| self.newest - t <= window), freq))
    }
}

/// Mean frame rate of the timestamps (any order): (n - 1) intervals over the time they span.
pub fn rate(ts: impl Iterator<Item = i64>, freq: i64) -> Option<f32> {
    let (mut n, mut lo, mut hi) = (0u32, i64::MAX, i64::MIN);
    for t in ts {
        n += 1;
        lo = lo.min(t);
        hi = hi.max(t);
    }
    (n >= 2 && hi > lo && freq > 0).then(|| ((n - 1) as f64 * freq as f64 / (hi - lo) as f64) as f32)
}

/// Mean frame time in milliseconds for a frame rate.
#[allow(dead_code)] // for a frame-time readout; the strip shows FPS
pub fn frame_ms(fps: f32) -> f32 {
    if fps > 0.0 { 1000.0 / fps } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: i64 = 10_000_000; // a 10 MHz QPC

    #[test]
    fn rate_is_intervals_over_span() {
        // 61 presents 1/60 s apart span exactly one second.
        let ts: Vec<i64> = (0..61).map(|i| i * F / 60).collect();
        assert!((rate(ts.iter().copied(), F).unwrap() - 60.0).abs() < 0.01);
        // Order does not matter (per-CPU buffers deliver out of order).
        let mut r = ts.clone();
        r.reverse();
        r.swap(3, 40);
        assert!((rate(r.into_iter(), F).unwrap() - 60.0).abs() < 0.01);
        assert_eq!(rate([5].into_iter(), F), None);
        assert_eq!(rate([5, 5].into_iter(), F), None);
        assert!((frame_ms(144.0) - 6.944).abs() < 0.01);
        assert_eq!(frame_ms(0.0), 0.0);
    }

    #[test]
    fn best_source_wins_and_is_never_summed() {
        let mut f = Frames::default();
        for i in 0..=120 {
            let t = 1 + i * F / 120;
            f.push(Src::HistoryDetailed, t, 2 * F); // the kernel sees each frame...
            if i % 2 == 0 {
                f.push(Src::Kmt, t, 2 * F); // ...a worse source sees half of them
            }
        }
        let now = f.newest;
        assert!((f.fps(now, F, F, 2 * F).unwrap() - 120.0).abs() < 0.5);
        // DXGI events take over once they arrive.
        for i in 0..=30 {
            f.push(Src::Dxgi, now - F / 2 + i * F / 60, 2 * F);
        }
        assert!((f.fps(f.newest, F, F, 2 * F).unwrap() - 60.0).abs() < 0.5);
    }

    #[test]
    fn stale_and_pruned() {
        let mut f = Frames::default();
        assert_eq!(f.fps(F, F, F, F), None);
        for i in 0..10 {
            f.push(Src::Flip, 1 + i * F / 10, F);
        }
        assert!(f.fps(f.newest, F, F, F).is_some());
        assert_eq!(f.fps(f.newest + 2 * F, F, F, F), None, "stopped presenting");
        // Old frames fall out of the window as new ones come.
        f.push(Src::Flip, 10 * F, F);
        assert!(f.ts[Src::Flip as usize].iter().all(|&t| 10 * F - t <= F));
        assert_eq!(source(true, 0x2a), Some(Src::Dxgi));
        assert_eq!(source(false, 0x2a), None);
        assert_eq!(source(false, 0x11), None, "vsync is not a frame");
    }
}
