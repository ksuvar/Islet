//! HUDs: short readouts shown in the island's widened pill (volume, brightness, battery, bluetooth,
//! lock keys, mic). A HUD is a `Feature` that calls `ctx.island.show_hud(id, view, ms)`.
//! Register each HUD with ONE line in `register()`.
//!
//! Also here: the privacy dot, the call timer activity and the downloads activity (live readouts of the same
//! kind, fed by `services::{privacy, mic, downloads}`).

pub mod battery;
pub mod bluetooth;
pub mod brightness;
pub mod calls;
pub mod downloads;
pub mod lockkeys;
pub mod mic;
mod power;
pub mod privacy;
pub mod view;
pub mod volume;

use crate::app::Feature;
use crate::gfx::{Canvas, Color, Rect};

pub fn register(f: &mut Vec<Box<dyn Feature>>) {
    f.push(Box::new(volume::VolumeHud::default()));
    f.push(Box::new(brightness::BrightnessHud::default()));
    f.push(Box::new(battery::BatteryHud::default()));
    f.push(Box::new(bluetooth::BluetoothHud));
    f.push(Box::new(lockkeys::LockKeysHud::default()));
    f.push(Box::new(mic::MicHud::default()));
    f.push(Box::new(privacy::Privacy::default()));
    f.push(Box::new(calls::Calls));
    f.push(Box::new(downloads::Downloads::default()));
    // more HUDs: one line each
}

/// What a HUD draws inside the pill. Showing the same id again replaces the view and extends the timeout
/// without re-animating the shape.
pub trait HudView {
    /// Pill width in DIPs while this HUD is up (height is the pill height).
    fn width(&self) -> f32 {
        300.0
    }
    fn draw(&self, c: &mut Canvas, r: Rect, alpha: f32);
}

/// The privacy dot the island draws (`IslandHandle::set_privacy_dot`): colour, the tooltip naming the apps,
/// and whether the resting pill shows it too.
#[derive(Clone, Debug, PartialEq)]
pub struct PrivacyDot {
    pub color: Color,
    pub label: String,
    pub pill: bool,
}
