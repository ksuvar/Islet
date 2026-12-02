//! Volume HUD: icon + level bar + percent, in the widened pill, whenever the default output volume changes
//! and the card is closed (the open card has its own volume line).
//!
//! While it is on (and `huds.hide_windows_flyout`), the Windows volume pop-up is minimised so only ours shows,
//! and restored when Islet quits or the option is turned off. Windows 10 hosts that pop-up in a
//! `NativeHWNDHost` window with a `DirectUIHWND` child; it is created on the first volume key press, so it is
//! looked up on volume changes until found. Builds without that window are left alone.

use super::view::Level;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

#[derive(Default)]
pub struct VolumeHud {
    /// The Windows pop-up we minimised.
    flyout: Option<HWND>,
}

pub fn glyph(level: f32, muted: bool) -> char {
    match () {
        _ if muted || level <= 0.0 => '\u{E74F}',
        _ if level < 0.34 => '\u{E993}',
        _ if level < 0.67 => '\u{E994}',
        _ => '\u{E995}',
    }
}

fn find_flyout() -> Option<HWND> {
    let mut after = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, w!("NativeHWNDHost"), w!("")) {
            if FindWindowExW(Some(h), None, w!("DirectUIHWND"), w!("")).is_ok() {
                return Some(h);
            }
            after = Some(h);
        }
    }
    None
}

/// After a crash (watchdog): gives back the Windows pop-up if it was left minimised. Only our hiding leaves it
/// iconic, and restoring a hidden, non-minimised one would pop it up, hence the check.
pub fn restore_after_crash() {
    if let Some(h) = find_flyout()
        && unsafe { IsIconic(h) }.as_bool()
    {
        unsafe {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
}

impl VolumeHud {
    fn want_hidden(ctx: &Ctx) -> bool {
        let s = ctx.settings();
        s.huds.volume && s.huds.hide_windows_flyout && !s.runtime.safe_mode
    }

    fn hide_flyout(&mut self) {
        if self.flyout.is_some_and(|h| unsafe { IsWindow(Some(h)) }.as_bool()) {
            return;
        }
        self.flyout = find_flyout();
        if let Some(h) = self.flyout {
            unsafe {
                let _ = ShowWindow(h, SW_MINIMIZE);
            }
            crate::log_info!("volume: Windows volume pop-up hidden");
        }
    }

    fn restore_flyout(&mut self) {
        if let Some(h) = self.flyout.take() {
            unsafe {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            crate::log_info!("volume: Windows volume pop-up restored");
        }
    }
}

impl Feature for VolumeHud {
    fn id(&self) -> &'static str {
        "hud.volume"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        if Self::want_hidden(ctx) {
            self.hide_flyout();
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            &Event::Volume { level, muted, initial: false } => {
                if Self::want_hidden(ctx) {
                    self.hide_flyout();
                }
                if ctx.settings().huds.volume && !ctx.island.is_open() {
                    let text = if muted { crate::i18n::t("hud.muted").to_string() } else { format!("{}", (level * 100.0).round()) };
                    ctx.island.show_hud("volume", Box::new(Level { icon: glyph(level, muted), level, text, off: muted }), 1500);
                }
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "huds") => {
                if Self::want_hidden(ctx) {
                    self.hide_flyout();
                } else {
                    self.restore_flyout();
                }
            }
            // A new Explorer made a new pop-up window.
            Event::ShellRestarted { .. } => {
                self.flyout = None;
                if Self::want_hidden(ctx) {
                    self.hide_flyout();
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.restore_flyout();
    }
}
