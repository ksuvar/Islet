//! Wi-Fi radio through the documented Native Wifi API (wlanapi): the radio state of every PHY of every wireless
//! interface. Used when Windows.Devices.Radios lists no Wi-Fi radio for this process, refuses it or fails.

use windows::Win32::Foundation::{HANDLE, WIN32_ERROR};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::core::*;

fn check(e: u32) -> Result<()> {
    if e == 0 { Ok(()) } else { Err(Error::from(WIN32_ERROR(e).to_hresult())) }
}

struct Client(HANDLE);

impl Drop for Client {
    fn drop(&mut self) {
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

/// (software on, hardware on) of every PHY of every Wi-Fi interface, with the interface each belongs to.
fn phys() -> Result<(Client, Vec<(GUID, u32, bool, bool)>)> {
    unsafe {
        let (mut ver, mut h) = (0u32, HANDLE::default());
        check(WlanOpenHandle(2, None, &mut ver, &mut h))?;
        let c = Client(h);
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        check(WlanEnumInterfaces(c.0, None, &mut list))?;
        let infos = std::slice::from_raw_parts((*list).InterfaceInfo.as_ptr(), (*list).dwNumberOfItems as usize);
        let mut out = Vec::new();
        for g in infos.iter().map(|i| i.InterfaceGuid) {
            let (mut n, mut p) = (0u32, std::ptr::null_mut());
            if let Err(e) = check(WlanQueryInterface(c.0, &g, wlan_intf_opcode_radio_state, None, &mut n, &mut p, None)) {
                crate::log_info!("controls: wlanapi radio state: {e}");
                continue;
            }
            let rs = &*(p as *const WLAN_RADIO_STATE);
            let on = |s: DOT11_RADIO_STATE| s == dot11_radio_state_on;
            for s in &rs.PhyRadioState[..(rs.dwNumberOfPhys as usize).min(64)] {
                out.push((g, s.dwPhyIndex, on(s.dot11SoftwareRadioState), on(s.dot11HardwareRadioState)));
            }
            WlanFreeMemory(p);
        }
        WlanFreeMemory(list as _);
        Ok((c, out))
    }
}

/// What the Wi-Fi tile shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Wifi {
    On(bool),
    /// Every PHY is off at the hardware switch (airplane key or switch): software cannot turn it on.
    HardwareOff,
}

/// None when there is no Wi-Fi interface.
pub fn get() -> Result<Option<Wifi>> {
    let (_c, p) = phys()?;
    Ok(fold(&p.iter().map(|&(_, _, sw, hw)| (sw, hw)).collect::<Vec<_>>()))
}

pub fn fold(phys: &[(bool, bool)]) -> Option<Wifi> {
    if phys.is_empty() {
        None
    } else if !phys.iter().any(|&(_, hw)| hw) {
        Some(Wifi::HardwareOff)
    } else {
        Some(Wifi::On(phys.iter().any(|&(sw, hw)| sw && hw)))
    }
}

/// Sets the software radio state of every PHY (the hardware state is read-only).
pub fn set(on: bool) -> Result<()> {
    let st = if on { dot11_radio_state_on } else { dot11_radio_state_off };
    let (c, p) = phys()?;
    if p.is_empty() {
        return Err(Error::from(windows::Win32::Foundation::ERROR_NOT_FOUND.to_hresult()));
    }
    for (g, i, _, _) in p {
        let s = WLAN_PHY_RADIO_STATE { dwPhyIndex: i, dot11SoftwareRadioState: st, dot11HardwareRadioState: st };
        check(unsafe { WlanSetInterface(c.0, &g, wlan_intf_opcode_radio_state, size_of::<WLAN_PHY_RADIO_STATE>() as u32, (&s as *const WLAN_PHY_RADIO_STATE).cast(), None) })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Wifi, fold};

    #[test]
    fn fold_phys() {
        assert_eq!(fold(&[]), None);
        assert_eq!(fold(&[(false, true), (true, true)]), Some(Wifi::On(true)));
        assert_eq!(fold(&[(false, true)]), Some(Wifi::On(false)));
        assert_eq!(fold(&[(true, false)]), Some(Wifi::HardwareOff), "software on, switch off");
        assert_eq!(fold(&[(true, false), (false, true)]), Some(Wifi::On(false)), "one PHY usable");
    }
}
