//! "Next audio output" (`keys.next_audio_output`, tray "Switch audio output"): makes the next active render
//! endpoint the Windows default.
//!
//! Windows has no documented API that changes the system default endpoint (Windows.Media.Devices only reads
//! it). The only way that works is the undocumented `IPolicyConfig` COM interface, which the Windows sound
//! settings use themselves; it is isolated here behind the cargo feature `audio-policy-config` (on by
//! default). Without it the action opens Settings > Sound instead. Runs once per key press on the UI thread.

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::*;

/// What happened, for the notice.
pub enum Switched {
    /// The new default output's name.
    To(String),
    /// Zero or one active output: nothing to switch to.
    Only,
    /// Built without `audio-policy-config`: Settings > Sound was opened.
    OpenedSettings,
}

/// The endpoint after `current` in `ids` (wrapping); the first one when `current` is not listed.
fn next_of(ids: &[String], current: &str) -> Option<usize> {
    if ids.len() < 2 {
        return None;
    }
    Some(ids.iter().position(|i| i == current).map_or(0, |i| (i + 1) % ids.len()))
}

fn id_of(d: &IMMDevice) -> Result<String> {
    unsafe {
        let p = d.GetId()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(s)
    }
}

fn name_of(d: &IMMDevice) -> String {
    unsafe { d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default() }
}

pub fn next() -> Result<Switched> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let devices: Vec<IMMDevice> = (0..all.GetCount()?).filter_map(|i| all.Item(i).ok()).collect();
        let ids: Vec<String> = devices.iter().map(|d| id_of(d).unwrap_or_default()).collect();
        let current = en.GetDefaultAudioEndpoint(eRender, eConsole).and_then(|d| id_of(&d)).unwrap_or_default();
        let Some(n) = next_of(&ids, &current) else { return Ok(Switched::Only) };
        if !set_default(&ids[n])? {
            return Ok(Switched::OpenedSettings);
        }
        Ok(Switched::To(name_of(&devices[n])))
    }
}

/// Makes `id` the default for every role. Ok(false) = not available in this build.
#[cfg(feature = "audio-policy-config")]
fn set_default(id: &str) -> Result<bool> {
    // CLSID_PolicyConfigClient / IID_IPolicyConfig (Windows 7 and later; the vtable is stable since then).
    const CLSID: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
    const IID: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);
    /// IUnknown (3) + GetMixFormat .. SetPropertyValue (10): SetDefaultEndpoint(PCWSTR, ERole).
    const SET_DEFAULT_ENDPOINT: usize = 13;
    type SetFn = unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, ERole) -> HRESULT;
    unsafe {
        let unk: IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_ALL)?;
        let mut p = std::ptr::null_mut();
        unk.query(&IID, &mut p).ok()?;
        // Owns the reference QueryInterface added; released on drop.
        let cfg = IUnknown::from_raw(p);
        let vtbl = *(p as *const *const usize);
        let set: SetFn = std::mem::transmute(*vtbl.add(SET_DEFAULT_ENDPOINT));
        let id = HSTRING::from(id);
        for role in [eConsole, eMultimedia, eCommunications] {
            set(cfg.as_raw(), PCWSTR(id.as_ptr()), role).ok()?;
        }
        Ok(true)
    }
}

#[cfg(not(feature = "audio-policy-config"))]
fn set_default(_id: &str) -> Result<bool> {
    crate::shell::open_path(std::path::Path::new("ms-settings:sound"));
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::next_of;

    #[test]
    fn picks_the_next_output() {
        let ids: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(next_of(&ids, "a"), Some(1));
        assert_eq!(next_of(&ids, "c"), Some(0));
        assert_eq!(next_of(&ids, "gone"), Some(0));
        assert_eq!(next_of(&ids[..1], "a"), None);
        assert_eq!(next_of(&[], ""), None);
    }
}
