//! Window previews: a flyout beside a taskbar button with one card per window of that app: title, close X,
//! and a live DWM thumbnail (`DwmRegisterThumbnail`: DWM composes the window's picture into ours, we never
//! capture anything). Click a card to switch to that window, X to close it.

use crate::gfx::draw::Edge;
use crate::gfx::material::Palette;
use crate::gfx::{Color, Font, Gpu, Rect};
use crate::window::{Input, Opts, Window};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos};
use windows::core::Result;

pub const OWNER: &str = "taskbar.preview";
const CW: f32 = 220.0;
const CH: f32 = 150.0;
const TITLE: f32 = 30.0;
const GAP: f32 = 8.0;
const MAX_CARDS: usize = 6;

/// A live DWM thumbnail of `src` inside `dest`; unregistered on drop.
pub struct Thumb {
    id: isize,
}

impl Thumb {
    pub fn new(dest: HWND, src: isize) -> Option<Thumb> {
        unsafe { DwmRegisterThumbnail(dest, HWND(src as _)) }.ok().map(|id| Thumb { id })
    }

    /// Shows the thumbnail fitted (aspect kept, centred) into `r` (client px of the destination).
    pub fn place(&self, r: RECT, opacity: u8) {
        let size = unsafe { DwmQueryThumbnailSourceSize(self.id) }.unwrap_or(SIZE { cx: 16, cy: 9 });
        let fit = fit(size.cx.max(1) as f32, size.cy.max(1) as f32, r);
        let p = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: fit,
            opacity,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
            ..Default::default()
        };
        unsafe {
            let _ = DwmUpdateThumbnailProperties(self.id, &p);
        }
    }

}

impl Drop for Thumb {
    fn drop(&mut self) {
        unsafe {
            let _ = DwmUnregisterThumbnail(self.id);
        }
    }
}

/// `w` x `h` scaled to fit inside `r`, centred.
pub fn fit(w: f32, h: f32, r: RECT) -> RECT {
    let (rw, rh) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    let k = (rw / w).min(rh / h);
    let (fw, fh) = ((w * k).round() as i32, (h * k).round() as i32);
    let x = r.left + ((rw as i32 - fw) / 2);
    let y = r.top + ((rh as i32 - fh) / 2);
    RECT { left: x, top: y, right: x + fw, bottom: y + fh }
}

/// What a click on the preview asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Activate(isize),
    Close(isize),
}

pub struct Preview {
    win: Window,
    /// App key the flyout belongs to.
    pub key: String,
    wins: Vec<(isize, String)>,
    thumbs: Vec<Thumb>,
    hover: Option<(usize, bool)>,
    pub inside: bool,
    k: f32,
}

/// Card rects (local DIPs) for `n` cards in a row.
fn cards(n: usize) -> Vec<Rect> {
    (0..n).map(|i| Rect::new(GAP + i as f32 * (CW + GAP), GAP, CW, CH)).collect()
}

fn close_rect(card: Rect) -> Rect {
    Rect::new(card.r() - 30.0, card.y + 3.0, 26.0, 24.0)
}

/// Where the flyout goes: beside `anchor` (the button, screen px) away from the bar's `edge`, kept inside `mon`.
pub fn place(anchor: RECT, mon: RECT, edge: Edge, w: i32, h: i32, gap: i32) -> RECT {
    let (cx, cy) = ((anchor.left + anchor.right) / 2, (anchor.top + anchor.bottom) / 2);
    let (x, y) = match edge {
        Edge::Bottom => (cx - w / 2, anchor.top - gap - h),
        Edge::Top => (cx - w / 2, anchor.bottom + gap),
        Edge::Left => (anchor.right + gap, cy - h / 2),
        Edge::Right => (anchor.left - gap - w, cy - h / 2),
    };
    let x = x.clamp(mon.left, (mon.right - w).max(mon.left));
    let y = y.clamp(mon.top, (mon.bottom - h).max(mon.top));
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

impl Preview {
    pub fn new(gpu: &Gpu) -> Result<Preview> {
        let win = Window::new(gpu, Opts { owner: OWNER, topmost: true, click_through: false, parent: None })?;
        Ok(Preview { win, key: String::new(), wins: Vec::new(), thumbs: Vec::new(), hover: None, inside: false, k: 1.0 })
    }

    pub fn visible(&self) -> bool {
        !self.key.is_empty()
    }

    /// Shows the windows `wins` (hwnd, title) of app `key` next to `anchor`.
    pub fn show(&mut self, gpu: &Gpu, pal: Palette, key: &str, wins: Vec<(isize, String)>, anchor: RECT, mon: RECT, edge: Edge) -> Result<()> {
        let wins: Vec<_> = wins.into_iter().take(MAX_CARDS).collect();
        if wins.is_empty() {
            self.hide();
            return Ok(());
        }
        let same = self.key == key && self.wins.iter().map(|w| w.0).eq(wins.iter().map(|w| w.0));
        self.key = key.to_string();
        self.wins = wins;
        let k = {
            let mut dx = 96u32;
            let mut dy = 96u32;
            let m = unsafe { MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST) };
            unsafe {
                let _ = windows::Win32::UI::HiDpi::GetDpiForMonitor(m, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            }
            dx.max(96) as f32 / 96.0
        };
        self.k = k;
        let n = self.wins.len();
        let (w, h) = (((n as f32 * (CW + GAP) + GAP) * k).ceil() as i32, ((CH + 2.0 * GAP) * k).ceil() as i32);
        self.win.place(place(anchor, mon, edge, w, h, (6.0 * k) as i32))?;
        unsafe {
            let _ = SetWindowPos(self.win.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        if !same {
            self.thumbs = self.wins.iter().filter_map(|w| Thumb::new(self.win.hwnd, w.0)).collect();
        }
        self.draw(gpu, pal)
    }

    pub fn hide(&mut self) {
        self.thumbs.clear();
        self.wins.clear();
        self.key.clear();
        self.hover = None;
        self.inside = false;
        self.win.hide();
    }

    pub fn draw(&mut self, gpu: &Gpu, pal: Palette) -> Result<()> {
        if !self.visible() {
            return Ok(());
        }
        let k = self.k;
        let rects = cards(self.wins.len());
        for (t, r) in self.thumbs.iter().zip(&rects) {
            let body = Rect::new(r.x + 6.0, r.y + TITLE, r.w - 12.0, r.h - TITLE - 6.0);
            t.place(RECT { left: (body.x * k) as i32, top: (body.y * k) as i32, right: (body.r() * k) as i32, bottom: (body.b() * k) as i32 }, 255);
        }
        let (wins, hover) = (&self.wins, self.hover);
        let total = Rect::new(0.0, 0.0, wins.len() as f32 * (CW + GAP) + GAP, CH + 2.0 * GAP);
        self.win.draw(gpu, pal, |c| {
            let bg = if pal.light { Color::rgb(0xf3f3f3).alpha(0.97) } else { Color::rgb(0x202020).alpha(0.97) };
            c.fill_rrect(total.inset(0.5, 0.5), 8.0, bg);
            c.stroke_rrect(total.inset(0.5, 0.5), 8.0, pal.hairline, 1.0);
            for (i, (r, (_, title))) in rects.iter().zip(wins).enumerate() {
                if hover.is_some_and(|h| h.0 == i) {
                    c.fill_rrect(*r, 6.0, pal.control);
                }
                c.text(title, Rect::new(r.x + 10.0, r.y, r.w - 44.0, TITLE), Font::ui(12.0), pal.fg);
                if hover.is_some_and(|h| h.0 == i) {
                    let x = close_rect(*r);
                    if hover == Some((i, true)) {
                        c.fill_rrect(x, 4.0, Color::rgb(0xc42b1c));
                    }
                    c.icon('\u{E8BB}', x, 10.0, if hover == Some((i, true)) { Color::WHITE } else { pal.fg });
                }
            }
        })
    }

    /// Pointer input on the flyout. Returns (redraw, action).
    pub fn input(&mut self, input: Input) -> (bool, Option<Act>) {
        let at = |x: i32, y: i32, k: f32| {
            let (x, y) = (x as f32 / k, y as f32 / k);
            cards(self.wins.len()).iter().position(|r| r.contains(x, y)).map(|i| (i, close_rect(cards(self.wins.len())[i]).contains(x, y)))
        };
        match input {
            Input::Move(x, y) => {
                self.inside = true;
                let h = at(x, y, self.k);
                (std::mem::replace(&mut self.hover, h) != h, None)
            }
            Input::Leave => {
                self.inside = false;
                (self.hover.take().is_some(), None)
            }
            Input::Up(x, y) => match at(x, y, self.k) {
                Some((i, true)) => (false, Some(Act::Close(self.wins[i].0))),
                Some((i, false)) => (false, Some(Act::Activate(self.wins[i].0))),
                None => (false, None),
            },
            _ => (false, None),
        }
    }

    pub fn rebuild(&mut self, gpu: &Gpu) -> Result<()> {
        self.win.surface.rebuild(gpu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect() {
        let r = RECT { left: 0, top: 0, right: 200, bottom: 100 };
        assert_eq!(fit(1920.0, 1080.0, r), RECT { left: 11, top: 0, right: 189, bottom: 100 });
        assert_eq!(fit(100.0, 400.0, r), RECT { left: 87, top: 0, right: 112, bottom: 100 });
    }

    #[test]
    fn flyout_sits_beside_the_bar_on_screen() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let btn = RECT { left: 900, top: 1030, right: 948, bottom: 1080 };
        assert_eq!(place(btn, mon, Edge::Bottom, 300, 200, 6), RECT { left: 774, top: 824, right: 1074, bottom: 1024 });
        let corner = RECT { left: 0, top: 1030, right: 48, bottom: 1080 };
        assert_eq!(place(corner, mon, Edge::Bottom, 300, 200, 6).left, 0, "clamped");
        let side = RECT { left: 0, top: 500, right: 52, bottom: 548 };
        assert_eq!(place(side, mon, Edge::Left, 300, 200, 6), RECT { left: 58, top: 424, right: 358, bottom: 624 });
        let right = RECT { left: 1868, top: 500, right: 1920, bottom: 548 };
        assert_eq!(place(right, mon, Edge::Right, 300, 200, 6).right, 1862);
    }
}
