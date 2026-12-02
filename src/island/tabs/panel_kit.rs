//! Small pieces shared by the panel tabs (notifications, files, clipboard, controls): GPU copies of decoded
//! images, the header row, list paging and time labels.

use crate::event::Art;
use crate::gfx::controls::{Button, Change, Pointer};
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap1;

/// Height of the title row at the top of a panel tab.
pub const HEADER: f32 = 30.0;

/// GPU copies of `Art`, keyed by content; dropped when the tab hides.
#[derive(Default)]
pub struct Bitmaps(HashMap<u64, (u32, ID2D1Bitmap1)>);

impl Bitmaps {
    pub fn get(&mut self, c: &Canvas, a: &Art) -> Option<ID2D1Bitmap1> {
        if let Some((g, b)) = self.0.get(&a.key)
            && *g == c.gpu.generation
        {
            return Some(b.clone());
        }
        let b = c.bitmap_from_bgra(a.w, a.h, &a.bgra)?;
        self.0.insert(a.key, (c.gpu.generation, b.clone()));
        Some(b)
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// Title (+ a small note) on the left, `button` (if shown) on the right of the header row.
pub fn header(c: &mut Canvas, r: Rect, a: f32, title: &str, note: &str, button: Option<&mut Button>) {
    let p = c.pal;
    let f = Font::ui(14.0).semibold();
    let (tw, _) = c.measure(title, f);
    c.text(title, Rect::new(r.x + 20.0, r.y, tw + 4.0, HEADER), f, p.fg.alpha(a));
    c.text(note, Rect::new(r.x + 28.0 + tw, r.y, 200.0, HEADER), Font::ui(12.0), p.fg3.alpha(a));
    if let Some(b) = button {
        let (bw, _) = c.measure(&b.label, Font::ui(13.0));
        b.draw(c, Rect::new(r.r() - 20.0 - bw - 24.0, r.y + 2.0, bw + 24.0, 26.0), a);
    }
}

/// A header button's input: true when it was clicked; `redraw` collects look changes.
pub fn clicked(b: &mut Button, p: Pointer, redraw: &mut bool) -> bool {
    let ch = b.pointer(p);
    *redraw |= ch.redraw();
    matches!(ch, Change::Commit(_))
}

/// First visible index after scrolling `step` pages-of-`stride` items (wheel), keeping a full last page.
pub fn scroll(first: usize, len: usize, visible: usize, stride: usize, step: i32) -> usize {
    let max = len.saturating_sub(visible).div_ceil(stride.max(1)) * stride.max(1);
    let to = first as i64 + step as i64 * stride as i64;
    (to.max(0) as usize).min(max)
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// "now", "5 min", "3 h", "2 d".
pub fn ago(now: u64, at: u64) -> String {
    let s = now.saturating_sub(at);
    let (key, n) = match s {
        0..60 => return t("panel.now").to_string(),
        60..3600 => ("panel.min", s / 60),
        3600..86400 => ("panel.hour", s / 3600),
        _ => ("panel.day", s / 86400),
    };
    t(key).replace("{n}", &n.to_string())
}

/// Local wall-clock time of a unix timestamp in the user's format (e.g. "14:05" or "2:05 PM").
pub fn clock(unix: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = unix * 10_000_000 + 116_444_736_000_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut buf = [0u16; 32];
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let n = GetTimeFormatEx(windows::core::PCWSTR::null(), TIME_NOSECONDS, Some(&local), windows::core::PCWSTR::null(), Some(&mut buf));
        String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
    }
}

/// Opens an app by its AppUserModelID (packaged or not) through the shell's Apps folder.
pub fn open_app(aumid: &str) {
    if !aumid.is_empty() {
        crate::shell::open_path(std::path::Path::new(&format!("shell:AppsFolder\\{aumid}")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_clamps_to_full_pages() {
        assert_eq!(scroll(0, 10, 4, 1, 1), 1);
        assert_eq!(scroll(5, 10, 4, 1, 3), 6, "last page stays full");
        assert_eq!(scroll(1, 10, 4, 1, -5), 0);
        assert_eq!(scroll(0, 3, 4, 1, 1), 0, "fits: no scrolling");
        // Cards: 3 per row, 6 visible, 10 items -> rows start at 0, 3, 6.
        assert_eq!(scroll(0, 10, 6, 3, 1), 3);
        assert_eq!(scroll(3, 10, 6, 3, 5), 6);
    }

    #[test]
    fn ago_buckets() {
        assert_eq!(ago(100, 100), t("panel.now"));
        assert_eq!(ago(1000, 100), t("panel.min").replace("{n}", "15"));
        assert_eq!(ago(100_000, 0), t("panel.day").replace("{n}", "1"));
        assert_eq!(ago(0, 50), t("panel.now"), "clock skew is 'now'");
    }
}
