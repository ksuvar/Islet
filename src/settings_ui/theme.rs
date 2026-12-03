//! Look of the settings window: a solid near-black (or clean light) page with a title bar of the same colour,
//! or, with the Glass island surface, a translucent window over the DWM transient (acrylic) backdrop. Also the
//! user's accent colour (all shades, so the page can pick the ones Windows uses on light and dark surfaces).

use crate::settings::{Settings, Surface};
use serde_json::{Map, Value};
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::core::BOOL;

/// Page base colour (sidebar, title bar, WebView background, open animation end), `0xRRGGBB`.
/// Keep in sync with `--base` in app.css.
pub const BASE_DARK: u32 = 0x0e0e10;
pub const BASE_LIGHT: u32 = 0xf3f3f6;

pub fn base(dark: bool) -> u32 {
    if dark { BASE_DARK } else { BASE_LIGHT }
}

/// `DWMSBT_TRANSIENTWINDOW` is documented from Windows 11 22H2 (build 22621); older builds get the solid look.
pub fn backdrop_supported(build: u32) -> bool {
    build >= 22621
}

/// The settings window is glass: the island uses the Glass surface (not forced off by safe mode), the
/// option is on, the OS has the backdrop, Windows transparency effects are on and higher contrast is not on
/// (also "system" while a Windows contrast theme is on, which is when the page drops its glass too).
pub fn wants_glass(s: &Settings, build: u32, transparency: bool) -> bool {
    s.appearance.surface == Surface::LiquidGlass
        && s.appearance.glass_settings
        && !s.runtime.safe_mode
        && !crate::gfx::material::high_contrast(s)
        && transparency
        && backdrop_supported(build)
}

/// Windows "Transparency effects" (Personalization > Colors); true when it cannot be read.
pub fn transparency_effects() -> bool {
    UISettings::new().and_then(|u| u.AdvancedEffectsEnabled()).unwrap_or(true)
}

/// `0xRRGGBB` as a Win32 `COLORREF` (`0x00BBGGRR`).
fn colorref(rgb: u32) -> COLORREF {
    COLORREF(((rgb & 0xff) << 16) | (rgb & 0xff00) | (rgb >> 16 & 0xff))
}

/// Title bar follows `dark`. Solid: the caption takes the page base colour (Windows 11; ignored on 10).
/// Glass: the frame is extended over the whole client area and the transient backdrop shows wherever the
/// page is transparent. Safe to call again to switch between the two while the window is open.
pub fn apply(hwnd: HWND, dark: bool, glass: bool) {
    unsafe {
        let set = |attr: DWMWINDOWATTRIBUTE, v: *const core::ffi::c_void, n: usize| {
            let _ = DwmSetWindowAttribute(hwnd, attr, v, n as u32);
        };
        let d = BOOL(dark as i32);
        set(DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, size_of::<BOOL>());
        // DWMWA_COLOR_DEFAULT lets the backdrop show in the caption.
        let caption = if glass { COLORREF(0xFFFF_FFFF) } else { colorref(base(dark)) };
        set(DWMWA_CAPTION_COLOR, &caption as *const _ as _, size_of::<COLORREF>());
        let e = if glass { -1 } else { 0 };
        let m = MARGINS { cxLeftWidth: e, cxRightWidth: e, cyTopHeight: e, cyBottomHeight: e };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        let t = if glass { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE };
        set(DWMWA_SYSTEMBACKDROP_TYPE, &t as *const _ as _, size_of::<DWM_SYSTEMBACKDROP_TYPE>());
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
    use crate::settings::Tri;

    #[test]
    fn backdrop_needs_22h2() {
        assert!(!backdrop_supported(0) && !backdrop_supported(19045) && !backdrop_supported(22000));
        assert!(backdrop_supported(22621) && backdrop_supported(26100));
    }

    #[test]
    fn glass_only_when_everything_allows_it() {
        let mut s = Settings::default();
        s.appearance.surface = Surface::LiquidGlass;
        // "system" reads the machine's contrast theme; pin it so the test does not depend on it.
        s.accessibility.higher_contrast = Tri::Off;
        assert!(s.appearance.glass_settings, "on by default");
        assert!(wants_glass(&s, 26100, true));
        assert!(!wants_glass(&s, 22000, true), "Windows 11 21H2 and 10 stay solid");
        assert!(!wants_glass(&s, 26100, false), "transparency effects off");
        let mut t = s.clone();
        t.appearance.glass_settings = false;
        assert!(!wants_glass(&t, 26100, true));
        let mut t = s.clone();
        t.accessibility.higher_contrast = Tri::On;
        assert!(!wants_glass(&t, 26100, true));
        let mut t = s.clone();
        t.runtime.safe_mode = true;
        assert!(!wants_glass(&t, 26100, true));
        for k in [Surface::Black, Surface::Acrylic, Surface::CandyGlass] {
            s.appearance.surface = k;
            assert!(!wants_glass(&s, 26100, true), "{k:?}");
        }
    }

    #[test]
    fn colorref_swaps_red_and_blue() {
        assert_eq!(colorref(0x0e0e10).0, 0x100e0e);
        assert_eq!(colorref(0x123456).0, 0x563412);
    }

    #[test]
    fn hex_is_css_ready() {
        assert_eq!(hex(0, 95, 184), "#005fb8");
        assert_eq!(hex(255, 255, 255), "#ffffff");
    }
}
