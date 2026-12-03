//! Brightness HUD. The built-in panel reports every change (brightness keys, ambient light sensor, adaptive
//! brightness, dimming, Settings) through the `GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS` power setting
//! (WM_POWERBROADCAST on the message window, no polling). Only changes right after user input show the HUD, so
//! automatic ones stay silent. External DDC/CI monitors and HDR displays (SDR content brightness) changed by the
//! Controls tab report through `Event::Custom("brightness")` from `services::controls`.

use super::power::{Power, setting};
use super::view::Level;
use crate::app::{Ctx, Feature};
use crate::event::Event;
use windows::Win32::System::SystemServices::GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS;

#[derive(Default)]
pub struct BrightnessHud {
    reg: Power,
    /// The power setting sends the current value right after registering: that one is not a change.
    primed: bool,
    level: Option<f32>,
}

/// A key press or slider drag comes with input moments before the change; the ambient light sensor, adaptive
/// brightness and idle dimming come without.
fn by_user(idle_ms: u32) -> bool {
    idle_ms < 2000
}

impl BrightnessHud {
    fn sync(&mut self, ctx: &mut Ctx) {
        let on = ctx.settings().huds.brightness;
        if on != self.reg.active() {
            self.primed = false;
            self.reg.set(ctx.hwnd, if on { &[GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS] } else { &[] });
        }
    }

    fn show(&mut self, ctx: &mut Ctx, level: f32) {
        let level = level.clamp(0.0, 1.0);
        self.level = Some(level);
        if !ctx.island.is_open() {
            let text = format!("{}", (level * 100.0).round());
            ctx.island.show_hud("brightness", Box::new(Level { icon: '\u{E706}', level, text, off: false }), 1500);
        }
    }
}

impl Feature for BrightnessHud {
    fn id(&self) -> &'static str {
        "hud.brightness"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "huds.brightness") => self.sync(ctx),
            Event::WinMsg { msg, wparam, data, .. } => {
                if let Some((g, v)) = setting(*msg, *wparam, data)
                    && g == GUID_VIDEO_CURRENT_MONITOR_BRIGHTNESS
                {
                    let level = v as f32 / 100.0;
                    if std::mem::replace(&mut self.primed, true) && self.level != Some(level) && by_user(crate::gfx::material::idle_ms()) {
                        self.show(ctx, level);
                    }
                    self.level = Some(level);
                }
            }
            Event::Custom("brightness", v) if ctx.settings().huds.brightness => {
                if let Some(l) = v["level"].as_f64() {
                    self.show(ctx, l as f32);
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        self.reg.set(ctx.hwnd, &[]);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_changes_near_input_count() {
        assert!(super::by_user(0));
        assert!(super::by_user(1500));
        assert!(!super::by_user(2000));
        assert!(!super::by_user(60_000));
    }
}
