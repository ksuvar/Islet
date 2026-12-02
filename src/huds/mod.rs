//! HUDs: short readouts shown in the island's widened pill (volume, brightness, battery, bluetooth,
//! lock keys, mic). A HUD is a `Feature` that calls `ctx.island.show_hud(id, view, ms)`.
//! Register each HUD with ONE line in `register()`.

pub mod volume;

use crate::app::Feature;
use crate::gfx::{Canvas, Rect};

pub fn register(f: &mut Vec<Box<dyn Feature>>) {
    f.push(Box::new(volume::VolumeHud));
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
