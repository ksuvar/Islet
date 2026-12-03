//! SDR content brightness on displays with HDR on. In HDR mode most monitors ignore DDC/CI brightness and
//! Windows dims SDR content itself: Settings > Display > HDR > "SDR content brightness". Reading it is
//! documented (`DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL`); setting it is not. The set packet below is
//! the one open-source HDR brightness tools use (type 0xFFFFFFEE, header + level + `finalValue`). It lives in
//! this one module, input is clamped to the range Windows' own slider uses, and every failure is only logged.

use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;

/// One active display path.
#[derive(Clone, Copy, PartialEq)]
pub struct Display {
    adapter: LUID,
    target: u32,
    /// GDI device name (`\\.\DISPLAY1`), the same as `MONITORINFOEXW::szDevice`.
    pub gdi: [u16; 32],
    /// The laptop's own panel (WMI brightness works there).
    pub internal: bool,
    /// HDR is on (advanced colour enabled, not just colour management on an SDR display).
    pub hdr: bool,
}

/// Windows' SDR content brightness slider runs from 80 to 480 nits; the level unit is 80 nits = 1000.
pub const MIN_LEVEL: u32 = 1000;
pub const MAX_LEVEL: u32 = 6000;

/// Slider 0..1 to a white level. Windows' slider has 100 steps of 4 nits.
pub fn to_level(v: f32) -> u32 {
    let step = (v.clamp(0.0, 1.0) * 100.0).round() as u32;
    (80 + step * 4) * 1000 / 80
}

/// White level to slider 0..1.
pub fn from_level(level: u32) -> f32 {
    let nits = level.clamp(MIN_LEVEL, MAX_LEVEL) as f32 * 80.0 / 1000.0;
    (nits - 80.0) / 400.0
}

const SET_SDR_WHITE_LEVEL: DISPLAYCONFIG_DEVICE_INFO_TYPE = DISPLAYCONFIG_DEVICE_INFO_TYPE(0xFFFF_FFEE_u32 as i32);

/// The undocumented set packet (28 bytes on x86 and x64).
#[repr(C)]
pub struct SetSdrWhiteLevel {
    pub header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    pub level: u32,
    /// 1 = commit (Windows' slider sends 0 while dragging and 1 at the end).
    pub final_value: u8,
}

pub fn set_packet(d: &Display, level: u32) -> SetSdrWhiteLevel {
    SetSdrWhiteLevel {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: SET_SDR_WHITE_LEVEL,
            size: size_of::<SetSdrWhiteLevel>() as u32,
            adapterId: d.adapter,
            id: d.target,
        },
        level: level.clamp(MIN_LEVEL, MAX_LEVEL),
        final_value: 1,
    }
}

fn header(t: DISPLAYCONFIG_DEVICE_INFO_TYPE, size: usize, adapter: LUID, id: u32) -> DISPLAYCONFIG_DEVICE_INFO_HEADER {
    DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: t, size: size as u32, adapterId: adapter, id }
}

fn win32(e: i32) -> windows::core::Error {
    windows::core::Error::from(WIN32_ERROR(e as u32).to_hresult())
}

/// Active display paths. Empty when the query fails (logged).
pub fn displays() -> Vec<Display> {
    let mut paths: Vec<DISPLAYCONFIG_PATH_INFO> = Vec::new();
    let mut modes: Vec<DISPLAYCONFIG_MODE_INFO> = Vec::new();
    for _ in 0..3 {
        let (mut np, mut nm) = (0u32, 0u32);
        if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) } != ERROR_SUCCESS {
            break;
        }
        paths.resize(np as usize, Default::default());
        modes.resize(nm as usize, Default::default());
        let r = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
        if r == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if r != ERROR_SUCCESS {
            crate::log_warn!("controls: QueryDisplayConfig failed ({:#x})", r.0);
            return Vec::new();
        }
        paths.truncate(np as usize);
        return paths.iter().filter_map(display).collect();
    }
    Vec::new()
}

/// None when the GDI name cannot be read: the display could not be kept off DDC/CI then (dimmed twice).
fn display(p: &DISPLAYCONFIG_PATH_INFO) -> Option<Display> {
    let t = &p.targetInfo;
    let mut name = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: header(DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(), p.sourceInfo.adapterId, p.sourceInfo.id),
        ..Default::default()
    };
    let r = unsafe { DisplayConfigGetDeviceInfo(&mut name.header) };
    if r != 0 {
        crate::log_warn!("controls: display source name: {}", win32(r));
        return None;
    }
    let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
        header: header(DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>(), t.adapterId, t.id),
        ..Default::default()
    };
    let bits = if unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0 { unsafe { color.Anonymous.value } } else { 0 };
    Some(Display {
        adapter: t.adapterId,
        target: t.id,
        gdi: name.viewGdiDeviceName,
        internal: matches!(
            t.outputTechnology,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED | DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
        ),
        hdr: is_hdr(bits),
    })
}

/// advancedColorEnabled (bit 1) without wideColorEnforced (bit 2: colour management on an SDR display).
pub fn is_hdr(bits: u32) -> bool {
    bits & 0b10 != 0 && bits & 0b100 == 0
}

/// The SDR white level (1000 = 80 nits).
pub fn get(d: &Display) -> windows::core::Result<u32> {
    let mut w = DISPLAYCONFIG_SDR_WHITE_LEVEL {
        header: header(DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>(), d.adapter, d.target),
        ..Default::default()
    };
    match unsafe { DisplayConfigGetDeviceInfo(&mut w.header) } {
        0 => Ok(w.SDRWhiteLevel),
        e => Err(win32(e)),
    }
}

pub fn set(d: &Display, level: u32) -> windows::core::Result<()> {
    let p = set_packet(d, level);
    match unsafe { DisplayConfigSetDeviceInfo(&p.header) } {
        0 => Ok(()),
        e => Err(win32(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slider_maps_to_windows_range() {
        assert_eq!(to_level(0.0), 1000, "80 nits");
        assert_eq!(to_level(1.0), 6000, "480 nits");
        assert_eq!(to_level(0.5), 3500, "280 nits");
        assert_eq!(to_level(-3.0), 1000);
        assert_eq!(to_level(7.0), 6000);
        assert_eq!(to_level(0.01), 1050, "one step = 4 nits");
        for i in 0..=100 {
            let v = i as f32 / 100.0;
            assert!((from_level(to_level(v)) - v).abs() < 1e-4, "{v}");
        }
        assert_eq!(from_level(0), 0.0, "out of range readings are clamped");
        assert_eq!(from_level(99_999), 1.0);
    }

    #[test]
    fn set_packet_layout() {
        assert_eq!(size_of::<DISPLAYCONFIG_DEVICE_INFO_HEADER>(), 20);
        assert_eq!(size_of::<SetSdrWhiteLevel>(), 28);
        assert_eq!(std::mem::offset_of!(SetSdrWhiteLevel, level), 20);
        assert_eq!(std::mem::offset_of!(SetSdrWhiteLevel, final_value), 24);
        let d = Display { adapter: LUID { LowPart: 7, HighPart: 1 }, target: 3, gdi: [0; 32], internal: false, hdr: true };
        let p = set_packet(&d, 50_000);
        assert_eq!(p.header.r#type.0 as u32, 0xFFFF_FFEE);
        assert_eq!(p.header.size, 28);
        assert_eq!((p.header.adapterId.LowPart, p.header.adapterId.HighPart, p.header.id), (7, 1, 3));
        assert_eq!(p.level, MAX_LEVEL, "clamped");
        assert_eq!(p.final_value, 1);
        assert_eq!(set_packet(&d, 10).level, MIN_LEVEL);
    }

    #[test]
    fn hdr_bits() {
        assert!(is_hdr(0b0011));
        assert!(!is_hdr(0b0001), "supported but off");
        assert!(!is_hdr(0b0111), "colour management on SDR");
        assert!(!is_hdr(0));
    }
}
