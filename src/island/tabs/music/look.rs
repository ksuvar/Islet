//! Pure helpers for the music card's look: cover palette, readable album colours, the title marquee and
//! time labels.

use crate::gfx::Color;

/// Up to four distinct, preferably colourful colours of a premultiplied BGRA cover (most prominent first).
/// Coarse 3-bit-per-channel histogram weighted by saturation, then near-duplicates are skipped.
pub fn palette(bgra: &[u8]) -> [[u8; 3]; 4] {
    let mut bins = [(0u64, [0u64; 3], 0f32); 512];
    for px in bgra.as_chunks::<4>().0.iter().step_by(3) {
        let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
        if a < 128 {
            continue;
        }
        let i = ((r >> 5) as usize) << 6 | ((g >> 5) as usize) << 3 | (b >> 5) as usize;
        let (mx, mn) = (r.max(g).max(b) as f32, r.min(g).min(b) as f32);
        let sat = if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        let bin = &mut bins[i];
        bin.0 += 1;
        bin.1[0] += r as u64;
        bin.1[1] += g as u64;
        bin.1[2] += b as u64;
        bin.2 += 1.0 + 3.0 * sat * (mx / 255.0);
    }
    let mut order: Vec<usize> = (0..512).filter(|&i| bins[i].0 > 0).collect();
    order.sort_by(|a, b| bins[*b].2.total_cmp(&bins[*a].2));
    let mut out: Vec<[u8; 3]> = Vec::with_capacity(4);
    for i in order {
        let (n, s, _) = bins[i];
        let c = s.map(|v| (v / n) as u8);
        let far = |o: &[u8; 3]| (0..3).map(|k| (c[k] as i32 - o[k] as i32).pow(2)).sum::<i32>() > 56 * 56;
        if out.iter().all(far) {
            out.push(c);
            if out.len() == 4 {
                break;
            }
        }
    }
    let first = out.first().copied().unwrap_or([128; 3]);
    std::array::from_fn(|i| out.get(i).copied().unwrap_or(first))
}

pub fn color(c: [u8; 3]) -> Color {
    Color::rgba(c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, 1.0)
}

fn luma(c: Color) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

/// The most colourful palette entry, lifted until it reads on a dark surface.
pub fn vivid(pal: &[[u8; 3]; 4]) -> Color {
    let sat = |c: &[u8; 3]| {
        let (mx, mn) = (*c.iter().max().unwrap() as f32, *c.iter().min().unwrap() as f32);
        if mx > 0.0 { (mx - mn) / mx * (0.4 + mx / 255.0) } else { 0.0 }
    };
    let best = pal.iter().max_by(|a, b| sat(a).total_cmp(&sat(b))).copied().unwrap_or([255; 3]);
    let c = color(best);
    // Lerp toward white just enough for ~0.55 luminance (keeps the hue).
    let l = luma(c);
    if l >= 0.55 { c } else { c.lerp(Color::WHITE, (0.55 - l) / (1.0 - l).max(0.01)) }
}

/// Horizontal marquee offset (DIP, 0..=over) at `t` seconds for a text `over` DIPs wider than its box:
/// rest at the start, glide to the end, rest, glide back. Speed ~30 DIP/s, eased at both ends.
pub fn marquee(t: f64, over: f32) -> f32 {
    if over <= 0.5 {
        return 0.0;
    }
    const REST: f64 = 2.0;
    let glide = (over as f64 / 30.0).max(0.6);
    let cycle = 2.0 * (REST + glide);
    let x = t.rem_euclid(cycle);
    let ease = |u: f64| {
        let u = u.clamp(0.0, 1.0);
        u * u * (3.0 - 2.0 * u)
    };
    let k = if x < REST {
        0.0
    } else if x < REST + glide {
        ease((x - REST) / glide)
    } else if x < 2.0 * REST + glide {
        1.0
    } else {
        1.0 - ease((x - 2.0 * REST - glide) / glide)
    };
    (k as f32) * over
}

pub fn fmt_time(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_finds_the_main_colours() {
        // 3/4 red, 1/4 blue, premultiplied opaque.
        let mut px = Vec::new();
        for i in 0..400 {
            px.extend_from_slice(if i % 4 == 0 { &[200, 30, 20, 255] } else { &[20, 30, 210, 255] });
        }
        let p = palette(&px);
        assert!(p[0][0] > 180 && p[0][2] < 40, "{p:?}"); // red first
        assert!(p[1][2] > 180, "{p:?}"); // then blue
        assert_eq!(p[2], p[0]); // only two distinct: padded with the first
        assert_eq!(palette(&[]), [[128; 3]; 4]);
    }

    #[test]
    fn vivid_is_readable() {
        let dark_blue = vivid(&[[10, 10, 90], [20, 20, 20], [30, 30, 30], [40, 40, 40]]);
        assert!(luma(dark_blue) >= 0.54);
        assert!(dark_blue.b > dark_blue.r);
    }

    #[test]
    fn marquee_rests_and_glides() {
        assert_eq!(marquee(1.0, 0.0), 0.0);
        assert_eq!(marquee(0.5, 60.0), 0.0); // resting at the start
        assert_eq!(marquee(2.0 + 2.0 + 1.0, 60.0), 60.0); // resting at the end (glide = 2 s)
        let mid = marquee(3.0, 60.0);
        assert!(mid > 20.0 && mid < 40.0, "{mid}");
        assert_eq!(marquee(8.0 + 0.5, 60.0), 0.0); // next cycle
    }

    #[test]
    fn times() {
        assert_eq!(fmt_time(84.9), "1:24");
        assert_eq!(fmt_time(-3.0), "0:00");
        assert_eq!(fmt_time(3725.0), "1:02:05");
    }
}
