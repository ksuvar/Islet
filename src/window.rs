//! Window plumbing shared by the island and feature-owned windows (taskbar, desktop widgets, previews,
//! popups, the Bar): Win32 message -> [`Input`] translation, the click-through toggle, and [`Window`], a
//! small topmost DirectComposition window with a [`Surface`] whose input reaches its owning feature as
//! `Event::Window(WindowInput)` (filter on `owner`). When `draw` fails with `gfx::is_device_lost`, call
//! `ctx.device_lost()`; on `Event::GpuReset` call `window.surface.rebuild(&ctx.gpu)` before drawing again.

use crate::app::{self, UiMsg};
use crate::gfx::material::Palette;
use crate::gfx::{Canvas, Gpu, Surface};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const WM_MOUSELEAVE: u32 = 0x02A3;
const CLASS: PCWSTR = w!("Islet.Window");

/// A key press (`ch == '\0'`, from WM_KEYDOWN) or a typed character (`vk == 0`, from WM_CHAR).
#[allow(dead_code)] // fields are for tabs and feature windows
#[derive(Clone, Copy, Debug)]
pub struct Key {
    pub vk: u16,
    pub ch: char,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

/// Input from one of our windows; positions are client pixels.
#[allow(dead_code)] // payloads are for feature windows
#[derive(Debug, Clone, Copy)]
pub enum Input {
    Move(i32, i32),
    Leave,
    Down(i32, i32),
    Up(i32, i32),
    RUp(i32, i32),
    Wheel(i16),
    Key(Key),
    Focus(bool),
    /// Mouse capture was taken away (another window, Alt+Tab...).
    CaptureLost,
    Dpi,
    /// A `WM_APP`-range message (AppBar callbacks and the like): (msg, wparam, lparam).
    App(u32, usize, isize),
}

/// Feature-window input as dispatched in `Event::Window`.
#[allow(dead_code)] // read by feature windows
#[derive(Debug, Clone, Copy)]
pub struct WindowInput {
    pub owner: &'static str,
    /// `HWND.0` of the window (kept as an integer so `Event` stays `Send`); compare with [`WindowInput::is`].
    pub hwnd: isize,
    pub input: Input,
}

#[allow(dead_code)] // for feature windows
impl WindowInput {
    pub fn is(&self, h: HWND) -> bool {
        self.hwnd == h.0 as isize
    }
}

thread_local! {
    static TRACKED: Cell<isize> = const { Cell::new(0) };
    /// High surrogate of a WM_CHAR pair waiting for its low half (characters outside the BMP, emoji).
    static HIGH: Cell<u16> = const { Cell::new(0) };
    static OWNERS: RefCell<Vec<(isize, &'static str)>> = const { RefCell::new(Vec::new()) };
}

fn down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetKeyState(vk.0 as i32) < 0 }
}

/// Turns a window message into [`Input`] (None = let DefWindowProc have it).
pub fn translate(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> Option<Input> {
    let x = (lp.0 & 0xffff) as i16 as i32;
    let y = ((lp.0 >> 16) & 0xffff) as i16 as i32;
    let key = |vk: u16, ch: char| Key { vk, ch, ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt: down(VK_MENU) };
    Some(match m {
        WM_MOUSEMOVE => {
            if TRACKED.get() != h.0 as isize {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                if unsafe { TrackMouseEvent(&mut t) }.is_ok() {
                    TRACKED.set(h.0 as isize);
                }
            }
            Input::Move(x, y)
        }
        WM_MOUSELEAVE => {
            TRACKED.set(0);
            Input::Leave
        }
        WM_LBUTTONDOWN => Input::Down(x, y),
        WM_LBUTTONUP => Input::Up(x, y),
        WM_RBUTTONUP => Input::RUp(x, y),
        WM_MOUSEWHEEL => Input::Wheel((wp.0 >> 16) as u16 as i16),
        // VK_PROCESSKEY: the IME is composing; its result arrives as WM_CHAR.
        WM_KEYDOWN if wp.0 == VK_PROCESSKEY.0 as usize => return None,
        WM_KEYDOWN => Input::Key(key(wp.0 as u16, '\0')),
        WM_CHAR => {
            let u = wp.0 as u16;
            let c = match u {
                0xD800..=0xDBFF => {
                    HIGH.set(u);
                    return None;
                }
                0xDC00..=0xDFFF => char::decode_utf16([HIGH.replace(0), u]).next().and_then(|r| r.ok()),
                _ => char::from_u32(u as u32),
            };
            match c {
                Some(c) if !c.is_control() => Input::Key(key(0, c)),
                _ => return None,
            }
        }
        WM_SETFOCUS => Input::Focus(true),
        WM_KILLFOCUS => Input::Focus(false),
        WM_CAPTURECHANGED => Input::CaptureLost,
        WM_DPICHANGED => Input::Dpi,
        WM_APP..0xC000 => Input::App(m, wp.0, lp.0),
        _ => return None,
    })
}

/// WS_EX_TRANSPARENT on a layered window = every click goes to the window below. Returns true if it changed.
pub fn set_click_through(h: HWND, on: bool) -> bool {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let t = WS_EX_TRANSPARENT.0 as isize;
        let next = if on { ex | t } else { ex & !t };
        if next == ex {
            return false;
        }
        SetWindowLongPtrW(h, GWL_EXSTYLE, next);
        true
    }
}

/// Owner id of a feature window (None for the island's own windows).
pub(crate) fn owner(h: HWND) -> Option<&'static str> {
    OWNERS.with(|o| o.borrow().iter().find(|(w, _)| *w == h.0 as isize).map(|(_, n)| *n))
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // Alt+F4 on a focused window: its owner destroys it (on drop), never DefWindowProc.
    if m == WM_CLOSE {
        return LRESULT(0);
    }
    if m == WM_GETOBJECT
        && let Some(r) = crate::gfx::a11y::get_object(h, wp, lp)
    {
        return r;
    }
    match translate(h, m, wp, lp) {
        Some(i) => {
            app::post(UiMsg::Window(h, i));
            LRESULT(0)
        }
        None => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

pub struct Opts {
    /// Id of the owning feature; its `Event::Window` input carries this.
    pub owner: &'static str,
    pub topmost: bool,
    pub click_through: bool,
    /// Owner window (popups anchored to the card pass `ctx.island.card_hwnd()`).
    pub parent: Option<HWND>,
}

/// A feature-owned, non-activating, layered DirectComposition window. Destroyed on drop.
#[allow(dead_code)] // the feature-facing API; the Bar uses part of it
pub struct Window {
    pub hwnd: HWND,
    pub surface: Surface,
    pub owner: &'static str,
}

#[allow(dead_code)]
impl Window {
    pub fn new(gpu: &Gpu, o: Opts) -> Result<Self> {
        unsafe {
            let inst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
            let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
            RegisterClassW(&wc); // fails harmlessly after the first time
            let mut ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED;
            if o.topmost {
                ex |= WS_EX_TOPMOST;
            }
            if o.click_through {
                ex |= WS_EX_TRANSPARENT;
            }
            let hwnd = CreateWindowExW(ex, CLASS, w!("Islet"), WS_POPUP, 0, 0, 1, 1, o.parent, None, Some(inst), None)?;
            let surface = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA).and_then(|_| Surface::new(gpu, hwnd, 1, 1, 96.0));
            let surface = surface.inspect_err(|_| {
                let _ = DestroyWindow(hwnd);
            })?;
            gpu.commit();
            OWNERS.with(|w| w.borrow_mut().push((hwnd.0 as isize, o.owner)));
            Ok(Self { hwnd, surface, owner: o.owner })
        }
    }

    /// Physical px per DIP.
    pub fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd) }.max(96) as f32 / 96.0
    }

    /// Moves/resizes (screen px), shows without activating and sizes the surface to match.
    pub fn place(&mut self, r: RECT) -> Result<()> {
        unsafe {
            SetWindowPos(self.hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW)?;
        }
        let k = self.scale();
        self.surface.resize((r.right - r.left) as u32, (r.bottom - r.top) as u32, 96.0 * k)
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    pub fn set_click_through(&self, on: bool) {
        set_click_through(self.hwnd, on);
    }

    /// Captures the pointer (drags keep reporting outside the window) until release or `Input::Up`.
    pub fn capture(&self, on: bool) {
        unsafe {
            if on {
                SetCapture(self.hwnd);
            } else {
                let _ = ReleaseCapture();
            }
        }
    }

    /// Draws in DIPs (clears to transparent first) and presents.
    pub fn draw(&mut self, gpu: &Gpu, pal: Palette, f: impl FnOnce(&mut Canvas)) -> Result<()> {
        self.surface.draw(gpu, pal, crate::gfx::clock(), 0, f)?;
        gpu.commit();
        Ok(())
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let h = self.hwnd.0 as isize;
        OWNERS.with(|o| o.borrow_mut().retain(|(w, _)| *w != h));
        crate::gfx::a11y::forget(self.hwnd);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Places the IME composition / candidate window at client px `x, y` (a text field's caret bottom-left).
pub fn set_ime_pos(h: HWND, x: i32, y: i32) {
    use windows::Win32::UI::Input::Ime::*;
    unsafe {
        let imc = ImmGetContext(h);
        if imc.is_invalid() {
            return;
        }
        let cf = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: POINT { x, y }, ..Default::default() };
        let _ = ImmSetCompositionWindow(imc, &cf);
        let _ = ImmReleaseContext(h, imc);
    }
}

/// Screen rect for a `w` x `h` px popup centred under `anchor` (e.g. `ctx.island.card_rect()`), kept on
/// the anchor's monitor.
#[allow(dead_code)]
pub fn popup_rect(anchor: RECT, w: i32, h: i32, gap: i32) -> RECT {
    use windows::Win32::Graphics::Gdi::MONITORINFO;
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let m = windows::Win32::Graphics::Gdi::MonitorFromRect(&anchor, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST);
        let _ = windows::Win32::Graphics::Gdi::GetMonitorInfoW(m, &mut mi);
    }
    place_popup(anchor, mi.rcWork, w, h, gap)
}

/// Below `anchor` when it fits in `work`, else above; horizontally centred and clamped into `work`.
#[allow(dead_code)]
fn place_popup(anchor: RECT, wa: RECT, w: i32, h: i32, gap: i32) -> RECT {
    let x = ((anchor.left + anchor.right) / 2 - w / 2).clamp(wa.left, (wa.right - w).max(wa.left));
    let y = if anchor.bottom + gap + h <= wa.bottom { anchor.bottom + gap } else { (anchor.top - gap - h).max(wa.top) };
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_stays_on_screen() {
        let wa = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let card = RECT { left: 760, top: 0, right: 1160, bottom: 200 };
        assert_eq!(place_popup(card, wa, 200, 100, 8), RECT { left: 860, top: 208, right: 1060, bottom: 308 });
        let corner = RECT { left: 1800, top: 900, right: 1900, bottom: 1000 };
        let r = place_popup(corner, wa, 300, 100, 8);
        assert_eq!((r.right, r.bottom), (1920, 892)); // clamped right, flipped above
    }
}
