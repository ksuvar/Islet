//! Batteries: this PC (GetSystemPowerStatus, updated on WM_POWERBROADCAST) and Bluetooth devices that
//! report a level (the Bluetooth battery device property, read with CfgMgr32 on a job thread). Devices
//! are re-read every 60 s, only while visible.

use super::Widget;
use super::kit::{self, Job, PAD, Refresh};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use std::time::Duration;

const TAG: &str = "wb.batteries";
const ROWS: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    pub name: String,
    pub percent: u8,
    pub charging: bool,
}

/// This PC's battery, `None` on desktops.
fn pc() -> Option<Level> {
    use windows::Win32::System::Power::*;
    let mut s = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut s) }.ok()?;
    // 128 = no system battery, 255 = unknown.
    (s.BatteryFlag & 128 == 0 && s.BatteryLifePercent <= 100).then(|| Level {
        name: t("wb.batteries.pc").into(),
        percent: s.BatteryLifePercent,
        charging: s.ACLineStatus == 1,
    })
}

/// Device nodes of one physical device share a container id; one of them carries the battery level and
/// the shortest name is the device's own (service nodes append "Hands-Free", "Avrcp Transport"...).
pub fn group(nodes: Vec<(u128, String, Option<u8>)>) -> Vec<Level> {
    let mut out: Vec<(u128, Level)> = Vec::new();
    for (container, name, pct) in nodes {
        match out.iter_mut().find(|(c, _)| *c == container) {
            Some((_, l)) => {
                if !name.is_empty() && (l.name.is_empty() || name.len() < l.name.len()) {
                    l.name = name;
                }
                if let Some(p) = pct {
                    l.percent = p;
                }
            }
            None => out.push((container, Level { name, percent: pct.unwrap_or(u8::MAX), charging: false })),
        }
    }
    let mut v: Vec<Level> = out.into_iter().map(|(_, l)| l).filter(|l| l.percent <= 100 && !l.name.is_empty()).collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// Splits a REG_MULTI_SZ-style UTF-16 list.
pub fn multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

fn bluetooth() -> Vec<Level> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Devices::Properties::*;
    use windows::Win32::Foundation::DEVPROPKEY;
    use windows::core::{GUID, HSTRING};
    const BATTERY: DEVPROPKEY = DEVPROPKEY { fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5), pid: 2 };
    unsafe fn prop(inst: u32, key: &DEVPROPKEY) -> Option<Vec<u8>> {
        let (mut ty, mut size) = (DEVPROPTYPE(0), 0u32);
        let _ = unsafe { CM_Get_DevNode_PropertyW(inst, key, &mut ty, None, &mut size, 0) };
        if size == 0 || size > 4096 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        (unsafe { CM_Get_DevNode_PropertyW(inst, key, &mut ty, Some(buf.as_mut_ptr()), &mut size, 0) } == CR_SUCCESS).then_some(buf)
    }
    let mut nodes = Vec::new();
    let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    for e in ["BTHENUM", "BTHLE", "BTHLEDevice"] {
        let e = HSTRING::from(e);
        unsafe {
            let mut len = 0u32;
            if CM_Get_Device_ID_List_SizeW(&mut len, &e, flags) != CR_SUCCESS || len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize];
            if CM_Get_Device_ID_ListW(&e, &mut buf, flags) != CR_SUCCESS {
                continue;
            }
            for id in multi_sz(&buf) {
                let mut inst = 0u32;
                if CM_Locate_DevNodeW(&mut inst, &HSTRING::from(id.as_str()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
                    continue;
                }
                let Some(c) = prop(inst, &DEVPKEY_Device_ContainerId).filter(|b| b.len() == 16) else { continue };
                let container = u128::from_le_bytes(c.try_into().unwrap_or([0; 16]));
                let pct = prop(inst, &BATTERY).and_then(|b| b.first().copied());
                let name = prop(inst, &DEVPKEY_Device_FriendlyName)
                    .or_else(|| prop(inst, &DEVPKEY_NAME))
                    .map(|b| {
                        let w: Vec<u16> = b.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
                        multi_sz(&w).into_iter().next().unwrap_or_default()
                    })
                    .unwrap_or_default();
                nodes.push((container, name, pct));
            }
        }
    }
    group(nodes)
}

pub struct Batteries {
    pc: Option<Level>,
    devices: Vec<Level>,
    loaded: bool,
    job: Job<Vec<Level>>,
    refresh: Refresh,
}

impl Default for Batteries {
    fn default() -> Self {
        Self { pc: None, devices: Vec::new(), loaded: false, job: Job::default(), refresh: Refresh::new(TAG, Duration::from_secs(60)) }
    }
}

/// Our own battery picture (outline, level fill, terminal nub).
fn draw_battery(c: &Canvas, r: Rect, l: &Level, alpha: f32) {
    let body = Rect::new(r.x, r.y, r.w - 2.5, r.h);
    c.stroke_rrect(body, 2.5, c.pal.fg2.alpha(alpha), 1.0);
    c.fill_rrect(Rect::new(body.r() + 0.5, r.cy() - 2.5, 2.0, 5.0), 1.0, c.pal.fg2.alpha(alpha));
    let col = if l.charging {
        Color::rgb(0x3FB950)
    } else if l.percent <= 15 {
        kit::level_color(1.0)
    } else {
        c.pal.fg
    };
    let inner = body.inset(2.0, 2.0);
    c.fill_rrect(Rect::new(inner.x, inner.y, (inner.w * l.percent as f32 / 100.0).max(1.0), inner.h), 1.0, col.alpha(alpha));
}

impl Widget for Batteries {
    fn id(&self) -> &'static str {
        "batteries"
    }
    fn name(&self) -> &'static str {
        "wb.batteries"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        if visible {
            self.pc = pc();
        }
        if self.refresh.shown(ctx, visible) {
            self.job.run(ctx, TAG, bluetooth);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some(d) = self.job.take(ev, TAG) {
            self.devices = d;
            self.loaded = true;
            self.refresh.mark();
            ctx.request_frame();
        }
        if self.refresh.fired(ev) {
            self.pc = pc();
            self.job.run(ctx, TAG, bluetooth);
        }
        // WM_POWERBROADCAST / PBT_APMPOWERSTATUSCHANGE: plugged in, unplugged, level step.
        if let Event::WinMsg { msg: 0x0218, wparam: 0x000A, .. } = ev
            && self.refresh.visible
        {
            self.pc = pc();
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, t("wb.batteries"), alpha);
        let all: Vec<&Level> = self.pc.iter().chain(self.devices.iter()).take(ROWS).collect();
        if all.is_empty() {
            kit::status(c, r, if self.loaded { t("wb.batteries.none") } else { t("wb.loading") }, alpha);
            return;
        }
        let w = r.w - 2.0 * PAD;
        for (i, l) in all.iter().enumerate() {
            let y = r.y + 28.0 + i as f32 * 21.0;
            draw_battery(c, Rect::new(r.x + PAD, y + 5.0, 22.0, 11.0), l, alpha);
            c.text(&l.name, Rect::new(r.x + PAD + 30.0, y, w - 30.0 - 38.0, 21.0), Font::ui(12.0), c.pal.fg.alpha(alpha));
            c.text(&format!("{}%", l.percent), Rect::new(r.r() - PAD - 38.0, y, 38.0, 21.0), Font::ui(12.0).weight(500).right(), c.pal.fg2.alpha(alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_device_nodes() {
        let nodes = vec![
            (1, "Headphones Hands-Free".to_string(), Some(80)),
            (1, "Headphones".to_string(), None),
            (2, "Mouse".to_string(), None),
            (3, "Keyboard".to_string(), Some(40)),
            (3, String::new(), None),
        ];
        let g = group(nodes);
        assert_eq!(g, vec![
            Level { name: "Headphones".into(), percent: 80, charging: false },
            Level { name: "Keyboard".into(), percent: 40, charging: false },
        ]);
        assert_eq!(multi_sz(&[72, 105, 0, 0, 66, 0, 0]), vec!["Hi", "B"]);
    }
}
