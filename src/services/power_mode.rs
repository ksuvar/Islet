//! Windows power mode for the `keys.power_mode` hotkey and the tray item "Power mode: <current>" (click
//! cycles). The powrprof calls live in `controls::power`.

use super::controls::power;
use windows::core::*;

/// i18n keys of `power::MODES`.
const NAMES: [&str; 3] = ["power.efficiency", "power.balanced", "power.performance"];

/// Name of the current mode, or the active plan's name when it is not Balanced (power mode has no effect then).
pub fn current_name() -> String {
    match power::plan() {
        Some(p) if !p.is_empty() => p,
        _ => crate::i18n::t(NAMES[power::get().unwrap_or(1)]).to_string(),
    }
}

/// Switches to the next mode; returns its name. Fails on a non-Balanced plan.
pub fn cycle() -> Result<String> {
    power::cycle()?;
    Ok(current_name())
}
