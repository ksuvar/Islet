//! Pure decisions for the live wallpaper (no Win32 here, unit-tested): which monitors show the desktop,
//! whether the video plays, which files it accepts, how a frame fills a monitor and the colour matrix
//! for hue / saturation / brightness / contrast.

use crate::settings::Wallpaper;

/// A screen rect in physical pixels (left, top, right, bottom).
pub type Px = (i32, i32, i32, i32);

/// A visible, not minimized, not cloaked top-level window as the visibility test sees it.
#[derive(Clone, Copy, Debug)]
pub struct Win {
    pub rect: Px,
    pub zoomed: bool,
}

/// Per monitor: true when a maximized or fullscreen window hides its desktop.
pub fn covered(wins: &[Win], mons: &[Px]) -> Vec<bool> {
    mons.iter()
        .map(|&(l, t, r, b)| {
            wins.iter().any(|w| {
                let (wl, wt, wr, wb) = w.rect;
                let full = wl <= l && wt <= t && wr >= r && wb >= b;
                // A maximized window overhangs its work area by the frame; its centre says which monitor.
                let (cx, cy) = ((wl + wr) / 2, (wt + wb) / 2);
                full || (w.zoomed && cx >= l && cx < r && cy >= t && cy < b)
            })
        })
        .collect()
}

/// Why the video would not play right now.
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    /// Enabled, not safe mode, a readable video that has not failed.
    pub on: bool,
    pub locked: bool,
    pub battery_saver: bool,
    /// At least one monitor shows the desktop.
    pub desktop_visible: bool,
}

pub fn should_play(f: Facts) -> bool {
    f.on && !f.locked && !f.battery_saver && f.desktop_visible
}

/// What to do with a running player that should not play: pause now, release after a minute unseen,
/// release at once when the feature is off.
pub const RELEASE_AFTER_MS: u32 = 60_000;

pub const EXTENSIONS: &[&str] = &["mp4", "mov", "mkv", "webm", "wmv", "avi", "m4v"];

/// A path with a video extension we offer (the picker filter); existence is checked by the caller.
pub fn is_video(path: &str) -> bool {
    let p = std::path::Path::new(path.trim());
    p.is_absolute() && p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

/// Aspect-fill (cover): scale and offset that put a `vw`x`vh` frame over a `mw`x`mh` monitor, centred.
pub fn cover(vw: f32, vh: f32, mw: f32, mh: f32) -> (f32, f32, f32) {
    if vw <= 0.0 || vh <= 0.0 {
        return (1.0, 0.0, 0.0);
    }
    let s = (mw / vw).max(mh / vh);
    (s, (mw - vw * s) / 2.0, (mh - vh * s) / 2.0)
}

/// The settings as a D2D 5x4 colour matrix (row-major, `out = [r g b a 1] x M`), or None when they
/// change nothing (the effect is skipped). Order: hue, saturation, contrast, brightness.
pub fn color_matrix(w: &Wallpaper) -> Option<[f32; 20]> {
    let (hue, sat, bri, con) = (w.hue.clamp(-180.0, 180.0), w.saturation.clamp(0.0, 200.0) / 100.0, w.brightness.clamp(-100.0, 100.0) / 100.0, w.contrast.clamp(0.0, 200.0) / 100.0);
    if hue.abs() < 0.5 && (sat - 1.0).abs() < 0.005 && bri.abs() < 0.005 && (con - 1.0).abs() < 0.005 {
        return None;
    }
    // Column-vector 3x3 maps (out = A * in) plus an offset.
    let (c, s) = (hue.to_radians().cos(), hue.to_radians().sin());
    let h = [
        [0.213 + c * 0.787 - s * 0.213, 0.715 - c * 0.715 - s * 0.715, 0.072 - c * 0.072 + s * 0.928],
        [0.213 - c * 0.213 + s * 0.143, 0.715 + c * 0.285 + s * 0.140, 0.072 - c * 0.072 - s * 0.283],
        [0.213 - c * 0.213 - s * 0.787, 0.715 - c * 0.715 + s * 0.715, 0.072 + c * 0.928 + s * 0.072],
    ];
    let l = [0.2126f32, 0.7152, 0.0722];
    let mut a = [[0f32; 3]; 3];
    for (i, row) in a.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            // saturation * hue, then contrast scales it.
            let sat_ij = |i: usize, k: usize| l[k] * (1.0 - sat) + if i == k { sat } else { 0.0 };
            *v = con * (0..3).map(|k| sat_ij(i, k) * h[k][j]).sum::<f32>();
        }
    }
    let off = 0.5 * (1.0 - con) + bri;
    let mut m = [0f32; 20];
    for i in 0..3 {
        for j in 0..3 {
            m[i * 4 + j] = a[j][i]; // input channel i feeds output j
        }
        m[16 + i] = off;
    }
    m[15] = 1.0; // alpha passes through
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON_A: Px = (0, 0, 1920, 1080);
    const MON_B: Px = (1920, 0, 4480, 1440);

    #[test]
    fn maximized_window_covers_only_its_monitor() {
        let max_on_b = Win { rect: (1912, -8, 4488, 1400), zoomed: true };
        assert_eq!(covered(&[max_on_b], &[MON_A, MON_B]), vec![false, true]);
    }

    #[test]
    fn fullscreen_covers_without_being_zoomed() {
        let f11 = Win { rect: MON_A, zoomed: false };
        assert_eq!(covered(&[f11], &[MON_A, MON_B]), vec![true, false]);
    }

    #[test]
    fn normal_windows_leave_the_desktop_visible() {
        let big = Win { rect: (10, 10, 1900, 1000), zoomed: false };
        let spanning = Win { rect: (1000, 100, 3000, 900), zoomed: false };
        assert_eq!(covered(&[big, spanning], &[MON_A, MON_B]), vec![false, false]);
        assert_eq!(covered(&[], &[MON_A]), vec![false]);
    }

    #[test]
    fn plays_only_when_seen_and_allowed() {
        let ok = Facts { on: true, locked: false, battery_saver: false, desktop_visible: true };
        assert!(should_play(ok));
        assert!(!should_play(Facts { on: false, ..ok }));
        assert!(!should_play(Facts { locked: true, ..ok }));
        assert!(!should_play(Facts { battery_saver: true, ..ok }));
        assert!(!should_play(Facts { desktop_visible: false, ..ok }));
    }

    #[test]
    fn video_extensions() {
        assert!(is_video(r"D:\Clips\sea.MP4"));
        assert!(is_video(r"D:\a b\x.webm"));
        assert!(!is_video(r"D:\x.png"));
        assert!(!is_video("relative.mp4"));
        assert!(!is_video(""));
    }

    #[test]
    fn cover_fills_and_centres() {
        let (s, dx, dy) = cover(1920.0, 1080.0, 1080.0, 1920.0); // landscape video, portrait monitor
        assert!((1080.0 * s - 1920.0).abs() < 0.01 && dy.abs() < 0.01 && dx < 0.0);
        assert!((1920.0 * s + 2.0 * dx - 1080.0).abs() < 0.01);
        assert_eq!(cover(0.0, 0.0, 10.0, 10.0), (1.0, 0.0, 0.0));
    }

    fn apply(m: &[f32; 20], rgb: [f32; 3]) -> [f32; 3] {
        let px = [rgb[0], rgb[1], rgb[2], 1.0];
        let mut o = [0f32; 3];
        for (j, v) in o.iter_mut().enumerate() {
            *v = (0..4).map(|i| px[i] * m[i * 4 + j]).sum::<f32>() + m[16 + j];
        }
        o
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
    }

    #[test]
    fn color_matrix_defaults_and_effects() {
        let base = Wallpaper::default();
        assert!(color_matrix(&base).is_none(), "defaults skip the effect");
        let grey = color_matrix(&Wallpaper { saturation: 0.0, ..base.clone() }).unwrap();
        let g = apply(&grey, [1.0, 0.0, 0.0]);
        assert!((g[0] - g[1]).abs() < 1e-4 && (g[1] - g[2]).abs() < 1e-4, "no saturation = grey");
        let hue = color_matrix(&Wallpaper { hue: 120.0, ..base.clone() }).unwrap();
        assert!(close(apply(&hue, [0.5, 0.5, 0.5]), [0.5, 0.5, 0.5]), "hue keeps greys");
        let bright = color_matrix(&Wallpaper { brightness: 50.0, ..base.clone() }).unwrap();
        assert!(close(apply(&bright, [0.2, 0.3, 0.4]), [0.7, 0.8, 0.9]));
        let flat = color_matrix(&Wallpaper { contrast: 0.0, ..base.clone() }).unwrap();
        assert!(close(apply(&flat, [0.0, 1.0, 0.3]), [0.5, 0.5, 0.5]), "no contrast = mid grey");
        assert_eq!(flat[15], 1.0);
    }
}
