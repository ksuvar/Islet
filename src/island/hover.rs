//! Hover intent for the click-through island. The resting pill takes no input, so the island watches the
//! pointer with Raw Input (`RIDEV_INPUTSINK` on the message window, registered only while the pointer is in
//! the band around an island window or a card is open) and decides by geometry. [`Intent`] is the pure
//! "pointer rests on the pill" state machine; the rest is the Win32 plumbing around it.

use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Button-down bits of `RAWMOUSE::usButtonFlags` (buttons 1-5).
const DOWN: u16 = (RI_MOUSE_BUTTON_1_DOWN | RI_MOUSE_BUTTON_2_DOWN | RI_MOUSE_BUTTON_3_DOWN | RI_MOUSE_BUTTON_4_DOWN | RI_MOUSE_BUTTON_5_DOWN) as u16;

/// Opens the card only when the pointer RESTS on the closed pill: inside for `delay` ms without moving
/// faster than `fast` px/ms, and no mouse button pressed. A press cancels until the pointer leaves.
#[derive(Default, Debug)]
pub struct Intent {
    /// Time of the last sample that was "still moving" (or the entry); the open is due at start + delay.
    start: Option<u64>,
    last: Option<(u64, i32, i32)>,
    cancelled: bool,
    /// Pointer speed at the last sample, px/ms.
    pub speed: f32,
}

impl Intent {
    /// Feeds one pointer sample at `t` ms. `inside`: over a closed pill; `button`: a button is held or was
    /// pressed since the last sample. Returns ms until the open is due (0 = open now), None = nothing pending.
    pub fn sample(&mut self, t: u64, (x, y): (i32, i32), inside: bool, button: bool, fast: f32, delay: u64) -> Option<u64> {
        self.speed = match self.last {
            Some((lt, lx, ly)) => (((x - lx) as f32).hypot((y - ly) as f32)) / t.saturating_sub(lt).max(1) as f32,
            None => 0.0,
        };
        self.last = Some((t, x, y));
        if !inside {
            self.start = None;
            self.cancelled = false;
            return None;
        }
        // The user was clicking whatever is under the pill (a browser tab): stay closed until they leave.
        self.cancelled |= button;
        if self.cancelled {
            self.start = None;
            return None;
        }
        if self.start.is_none() || self.speed > fast {
            self.start = Some(t);
        }
        self.start.map(|s| (s + delay).saturating_sub(t))
    }

    /// After an open (or a close by the user): the pointer must leave and come back to open again.
    pub fn block(&mut self) {
        self.start = None;
        self.cancelled = true;
    }
}

/// The band around an island window in which raw input stays registered: `r` grown by `dx` left/right
/// and `dy` downward (the top edge is the screen edge).
pub fn band(r: RECT, dx: i32, dy: i32) -> RECT {
    RECT { left: r.left - dx, top: r.top - 2, right: r.right + dx, bottom: r.bottom + dy }
}

pub fn in_rect(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// Registers (or removes) mouse Raw Input for `hwnd`, delivered even when we are not in the foreground.
pub fn register(hwnd: HWND, on: bool) -> bool {
    let d = RAWINPUTDEVICE {
        usUsagePage: 1, // generic desktop
        usUsage: 2,     // mouse
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { hwnd } else { HWND::default() },
    };
    let r = unsafe { RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32) };
    if let Err(e) = &r {
        crate::log_warn!("island: raw input {}: {e}", if on { "register" } else { "remove" });
    }
    r.is_ok()
}

/// Button-down bits of a WM_INPUT packet (0 for moves and non-mouse devices).
pub fn read(lp: LPARAM) -> u16 {
    let mut ri = RAWINPUT::default();
    let mut n = size_of::<RAWINPUT>() as u32;
    let got = unsafe { GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some(&mut ri as *mut _ as *mut _), &mut n, size_of::<RAWINPUTHEADER>() as u32) };
    if got == u32::MAX || ri.header.dwType != RIM_TYPEMOUSE.0 {
        return 0;
    }
    unsafe { ri.data.mouse.Anonymous.Anonymous.usButtonFlags & DOWN }
}

pub fn buttons_held() -> bool {
    unsafe { [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|v| GetAsyncKeyState(v.0 as i32) < 0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAST: f32 = 0.5;

    #[test]
    fn rest_opens_after_delay() {
        let mut i = Intent::default();
        assert_eq!(i.sample(0, (0, 50), false, false, FAST, 150), None);
        assert_eq!(i.sample(10, (0, 5), true, false, FAST, 150), Some(150)); // fast entry starts the clock
        assert_eq!(i.sample(60, (1, 5), true, false, FAST, 150), Some(100)); // slow drift keeps it
        assert_eq!(i.sample(160, (1, 5), true, false, FAST, 150), Some(0));
    }

    #[test]
    fn fast_motion_postpones() {
        let mut i = Intent::default();
        i.sample(0, (0, 5), true, false, FAST, 150);
        assert_eq!(i.sample(100, (200, 5), true, false, FAST, 150), Some(150)); // 2 px/ms: passing through
        assert!(i.speed > FAST);
        assert_eq!(i.sample(250, (200, 5), true, false, FAST, 150), Some(0)); // stopped dead: rests from there
    }

    #[test]
    fn button_cancels_until_leave() {
        let mut i = Intent::default();
        i.sample(0, (0, 5), true, false, FAST, 150);
        assert_eq!(i.sample(20, (0, 5), true, true, FAST, 150), None);
        assert_eq!(i.sample(400, (0, 5), true, false, FAST, 150), None); // released, still over the pill
        assert_eq!(i.sample(410, (0, 80), false, false, FAST, 150), None);
        assert_eq!(i.sample(900, (0, 5), true, false, FAST, 150), Some(150));
    }

    #[test]
    fn block_needs_a_leave() {
        let mut i = Intent::default();
        i.sample(0, (0, 5), true, false, FAST, 150);
        i.block();
        assert_eq!(i.sample(500, (0, 5), true, false, FAST, 150), None);
        i.sample(510, (0, 90), false, false, FAST, 150);
        assert_eq!(i.sample(520, (0, 5), true, false, FAST, 0), Some(0));
    }

    #[test]
    fn band_contains_window() {
        let r = RECT { left: 100, top: 0, right: 300, bottom: 40 };
        let b = band(r, 50, 60);
        assert!(in_rect(&b, POINT { x: 60, y: 90 }) && in_rect(&b, POINT { x: 100, y: 0 }));
        assert!(!in_rect(&b, POINT { x: 40, y: 10 }) && !in_rect(&b, POINT { x: 200, y: 100 }));
    }
}
