//! Custom taskbar (notch/island style), dock magnification, window previews, Start menu, Alt+Tab.
//! Not built yet: the taskbar agent adds its files here and registers its features in `register()`.

use crate::app::Feature;

pub fn register(_f: &mut Vec<Box<dyn Feature>>) {
    // f.push(Box::new(bar::Taskbar::default()));
}
