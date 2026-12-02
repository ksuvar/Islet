//! Glass surface (code name LiquidGlass). Placeholder: the Acrylic look until the live backdrop lands here
//! (Windows.Graphics.Capture of the monitor with our windows excluded, gaussian blur, edge refraction,
//! chromatic fringe, pointer-following specular rim; `appearance.glass_*` tune it). Rules for that work:
//! capture only while visible and not `set_paused`, fall back to this look when capture is unavailable.

use super::Material;
use crate::settings::{Settings, Surface};

pub(super) fn make(s: &Settings, kind: Surface) -> Box<dyn Material> {
    super::solid::acrylic(s, kind)
}
