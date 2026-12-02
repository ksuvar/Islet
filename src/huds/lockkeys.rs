//! Caps / Num / Scroll Lock HUD. Event-driven without hooks or polling: keyboard Raw Input
//! (`RIDEV_INPUTSINK`, allowed by the anti-cheat rules) on a hidden window of our own, registered only while
//! the HUD is on (never in safe mode). Only the three lock keys are looked at; every other packet is dropped
//! in the window procedure. The toggle state starts from `GetKeyState` and flips on each fresh key press.

use super::view::Info;
use crate::app::{Ctx, Feature, UiMsg, post};
use crate::event::Event;
use crate::i18n::t;
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL, VK_NUMLOCK, VK_SCROLL};
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const KEYS: [u16; 3] = [VK_CAPITAL.0, VK_NUMLOCK.0, VK_SCROLL.0];

thread_local! {
    /// (toggled on, held down) per key in KEYS order. UI thread only (window procedure + feature).
    static STATE: Cell<[(bool, bool); 3]> = const { Cell::new([(false, false); 3]) };
}

/// One raw packet applied to the state: Some((key index, now on)) when a lock key was freshly pressed.
pub fn step(state: &mut [(bool, bool); 3], vk: u16, flags: u16) -> Option<(usize, bool)> {
    let i = KEYS.iter().position(|k| *k == vk)?;
    // Pause/Break arrives as an E1-prefixed NumLock sequence; it is not a lock key.
    if flags as u32 & RI_KEY_E1 != 0 {
        return None;
    }
    let up = flags as u32 & RI_KEY_BREAK != 0;
    let (on, held) = &mut state[i];
    if up {
        *held = false;
        return None;
    }
    if std::mem::replace(held, true) {
        return None; // auto-repeat
    }
    *on = !*on;
    Some((i, *on))
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_INPUT {
        let mut ri = RAWINPUT::default();
        let mut n = size_of::<RAWINPUT>() as u32;
        let got = unsafe { GetRawInputData(HRAWINPUT(lp.0 as _), RID_INPUT, Some(&mut ri as *mut _ as *mut _), &mut n, size_of::<RAWINPUTHEADER>() as u32) };
        if got != u32::MAX && ri.header.dwType == RIM_TYPEKEYBOARD.0 {
            let k = unsafe { ri.data.keyboard };
            let mut s = STATE.get();
            if let Some((i, on)) = step(&mut s, k.VKey, k.Flags) {
                post(UiMsg::WinMsg(WM_INPUT, i, on as isize, Vec::new()));
            }
            STATE.set(s);
        }
    }
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

#[derive(Default)]
pub struct LockKeysHud {
    hwnd: Option<HWND>,
}

impl LockKeysHud {
    fn sync(&mut self, ctx: &Ctx) {
        let s = ctx.settings();
        let want = s.huds.lock_keys && !s.runtime.safe_mode;
        match (want, self.hwnd) {
            (true, None) => self.hwnd = start().inspect_err(|e| crate::log_warn!("lock keys: raw input unavailable ({e})")).ok(),
            (false, Some(h)) => {
                stop(h);
                self.hwnd = None;
            }
            _ => {}
        }
    }
}

fn start() -> windows::core::Result<HWND> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("Islet.LockKeys");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!(""), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None)?;
        let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_INPUTSINK, hwndTarget: h };
        if let Err(e) = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32) {
            let _ = DestroyWindow(h);
            return Err(e);
        }
        STATE.set(KEYS.map(|k| (GetKeyState(k as i32) & 1 != 0, false)));
        Ok(h)
    }
}

fn stop(h: HWND) {
    unsafe {
        let dev = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: RIDEV_REMOVE, hwndTarget: HWND::default() };
        let _ = RegisterRawInputDevices(&[dev], size_of::<RAWINPUTDEVICE>() as u32);
        let _ = DestroyWindow(h);
    }
}

impl Feature for LockKeysHud {
    fn id(&self) -> &'static str {
        "hud.lock_keys"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "huds.lock_keys") => self.sync(ctx),
            &Event::WinMsg { msg: WM_INPUT, wparam, lparam, .. } if self.hwnd.is_some() && wparam < 3 => {
                let title = t(["lockkeys.caps", "lockkeys.num", "lockkeys.scroll"][wparam]);
                let on = lparam != 0;
                let detail = t(if on { "lockkeys.on" } else { "lockkeys.off" }).to_string();
                ctx.island.show_hud("lock_keys", Box::new(Info { icon: '\u{E765}', tint: None, title: title.into(), detail }), 1200);
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        if let Some(h) = self.hwnd.take() {
            stop(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggles_once_per_press() {
        let mut s = [(false, false); 3];
        assert_eq!(step(&mut s, VK_CAPITAL.0, 0), Some((0, true)));
        assert_eq!(step(&mut s, VK_CAPITAL.0, 0), None, "auto-repeat");
        assert_eq!(step(&mut s, VK_CAPITAL.0, RI_KEY_BREAK as u16), None);
        assert_eq!(step(&mut s, VK_CAPITAL.0, 0), Some((0, false)));
        assert_eq!(step(&mut s, VK_NUMLOCK.0, RI_KEY_E1 as u16), None, "pause key");
        assert_eq!(step(&mut s, VK_SCROLL.0, 0), Some((2, true)));
        assert_eq!(step(&mut s, 0x41, 0), None);
    }
}
