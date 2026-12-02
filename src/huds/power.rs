//! Power-setting notifications on the message window (`RegisterPowerSettingNotification`), shared by the
//! brightness and battery HUDs. The app forwards WM_POWERBROADCAST with the POWERBROADCAST_SETTING copied
//! into `Event::WinMsg::data`.

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_WINDOW_HANDLE, PBT_POWERSETTINGCHANGE, WM_POWERBROADCAST};
use windows::core::GUID;

/// Registered power settings; unregistered on drop or `set(.., &[])`.
#[derive(Default)]
pub struct Power(Vec<HPOWERNOTIFY>);

impl Power {
    pub fn active(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn set(&mut self, hwnd: HWND, guids: &[GUID]) {
        for h in self.0.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
        for g in guids {
            match unsafe { RegisterPowerSettingNotification(HANDLE(hwnd.0), g, DEVICE_NOTIFY_WINDOW_HANDLE) } {
                Ok(h) => self.0.push(h),
                Err(e) => crate::log_warn!("power: register {g:?} failed: {e}"),
            }
        }
    }
}

impl Drop for Power {
    fn drop(&mut self) {
        for h in self.0.drain(..) {
            unsafe {
                let _ = UnregisterPowerSettingNotification(h);
            }
        }
    }
}

/// (setting, first DWORD of its data) from a forwarded WM_POWERBROADCAST / PBT_POWERSETTINGCHANGE.
pub fn setting(msg: u32, wparam: usize, data: &[u8]) -> Option<(GUID, u32)> {
    if msg != WM_POWERBROADCAST || wparam != PBT_POWERSETTINGCHANGE as usize || data.len() < 24 {
        return None;
    }
    let g = GUID::from_u128(u128::from_be_bytes({
        // GUID memory layout: Data1..Data3 little-endian, Data4 as bytes.
        let d = &data[..16];
        [d[3], d[2], d[1], d[0], d[5], d[4], d[7], d[6], d[8], d[9], d[10], d[11], d[12], d[13], d[14], d[15]]
    }));
    let v = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    Some((g, v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_power_setting() {
        let g = GUID::from_u128(0x8ffee2c6_2d01_46be_adb9_398addc5b4ff);
        let mut d = Vec::new();
        d.extend(g.data1.to_le_bytes());
        d.extend(g.data2.to_le_bytes());
        d.extend(g.data3.to_le_bytes());
        d.extend(g.data4);
        d.extend(4u32.to_le_bytes());
        d.extend(73u32.to_le_bytes());
        assert_eq!(setting(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE as usize, &d), Some((g, 73)));
        assert_eq!(setting(WM_POWERBROADCAST, 10, &d), None);
        assert_eq!(setting(WM_POWERBROADCAST, PBT_POWERSETTINGCHANGE as usize, &d[..20]), None);
    }
}
