//! Windows 11 look of the settings window: Mica backdrop, light/dark title bar and the user's accent
//! colour (all shades, so the page can pick the ones Windows uses on light and dark surfaces).

use serde_json::{Map, Value};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::core::BOOL;

/// `DWMSBT_MAINWINDOW` is documented from Windows 11 22H2 (build 22621).
/// shortcut: 21H2 (22000) gets the solid background, upgrade with the undocumented attribute 1029 if asked.
pub fn mica_supported(build: u32) -> bool {
    build >= 22621
}

/// Title bar follows `dark`; with `mica` the Mica backdrop fills the frame and the whole client area,
/// showing wherever the page is transparent.
pub fn apply(hwnd: HWND, dark: bool, mica: bool) {
    unsafe {
        let d = BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, size_of::<BOOL>() as u32);
        if mica {
            let m = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
            let t = DWMSBT_MAINWINDOW;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &t as *const _ as _, size_of::<DWM_SYSTEMBACKDROP_TYPE>() as u32);
        }
    }
}

const SHADES: [(&str, UIColorType); 7] = [
    ("light3", UIColorType::AccentLight3),
    ("light2", UIColorType::AccentLight2),
    ("light1", UIColorType::AccentLight1),
    ("base", UIColorType::Accent),
    ("dark1", UIColorType::AccentDark1),
    ("dark2", UIColorType::AccentDark2),
    ("dark3", UIColorType::AccentDark3),
];

pub fn hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// `{light3, light2, light1, base, dark1, dark2, dark3}` as `#rrggbb`; `null` when WinRT cannot say (the
/// page then keeps the default Windows blue).
pub fn accent() -> Value {
    let Ok(u) = UISettings::new() else { return Value::Null };
    let out: Map<String, Value> = SHADES.iter().filter_map(|(name, ty)| u.GetColorValue(*ty).ok().map(|c| ((*name).to_string(), hex(c.R, c.G, c.B).into()))).collect();
    if out.is_empty() { Value::Null } else { out.into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mica_needs_22h2() {
        assert!(!mica_supported(0) && !mica_supported(19045) && !mica_supported(22000));
        assert!(mica_supported(22621) && mica_supported(26100));
    }

    #[test]
    fn hex_is_css_ready() {
        assert_eq!(hex(0, 95, 184), "#005fb8");
        assert_eq!(hex(255, 255, 255), "#ffffff");
    }
}
