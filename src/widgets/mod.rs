//! Widgets shown in the island's Widgets tab and (dragged off) on the desktop.
//! One file per widget; add it with ONE line in `all_widgets()`. Widget-related features (desktop host,
//! reminders, ticker...) register in `register()`.

use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::{Canvas, Rect};

pub fn register(_f: &mut Vec<Box<dyn Feature>>) {
    // f.push(Box::new(desktop::DesktopWidgets::default()));
}

#[allow(dead_code)] // filled by the widgets agent
pub fn all_widgets() -> Vec<Box<dyn Widget>> {
    vec![
        // Box::new(today::Today::default()),
    ]
}

#[allow(dead_code)] // contract for the widgets agent
pub trait Widget {
    /// Stable id stored in settings (`widgets.island`, `widgets.desktop[].id`).
    fn id(&self) -> &'static str;
    /// i18n key of the display name.
    fn name(&self) -> &'static str;
    /// Size in DIPs (island tile; desktop uses the same unless overridden).
    fn size(&self) -> (f32, f32);
    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32);
    fn on_event(&mut self, _ctx: &mut Ctx, _ev: &Event) {}
    /// Pointer in widget-local DIPs; return true to redraw.
    fn pointer(&mut self, _ctx: &mut Ctx, _p: crate::island::tabs::Pointer) -> bool {
        false
    }
    /// Widgets that are visible and changing (clock seconds, timer) return true.
    fn animating(&self) -> bool {
        false
    }
}
