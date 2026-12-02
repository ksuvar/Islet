//! Default microphone: mute state (event-driven, IAudioEndpointVolumeCallback on the default capture endpoint,
//! rebound on default-device changes) and the global mute. Muting applies to the default console AND
//! communications capture endpoints, so call apps that use the communications device are muted too.
//! Sends `Event::Custom("mic", {"muted": bool, "initial": bool})`; `initial` = first reading after binding.
//!
//! Also: the endpoint list and "make default" for the Calls tab pickers (`endpoints`, `set_default`;
//! UI thread, synchronous, cheap).

use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use windows::Win32::Foundation::{E_FAIL, PROPERTYKEY};
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::core::*;

pub const ID: &str = "mic";

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    Toggle,
    Set(bool),
}

pub fn send(c: Cmd) {
    call::<Mic>(ID, move |m| m.cmd(c));
}

pub fn event(muted: bool, initial: bool) -> Event {
    Event::Custom("mic", serde_json::json!({ "muted": muted, "initial": initial }))
}

/// (muted, initial) from an `Event::Custom("mic", ..)` payload.
pub fn parse(v: &serde_json::Value) -> (bool, bool) {
    (v["muted"].as_bool().unwrap_or(false), v["initial"].as_bool().unwrap_or(false))
}

#[implement(IAudioEndpointVolumeCallback)]
/// The sender and the last mute state reported (level changes from call apps' gain control also land in
/// `OnNotify`, many per second; only mute changes may wake the UI thread).
struct VolumeCb(Sender, std::sync::atomic::AtomicBool);

impl IAudioEndpointVolumeCallback_Impl for VolumeCb_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if let Some(d) = unsafe { data.as_ref() } {
            let m = d.bMuted.as_bool();
            if self.1.swap(m, std::sync::atomic::Ordering::Relaxed) != m {
                self.0.send(event(m, false));
            }
        }
        Ok(())
    }
}

#[implement(IMMNotificationClient)]
struct DeviceCb;

impl IMMNotificationClient_Impl for DeviceCb_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> Result<()> {
        Ok(())
    }
    fn OnDeviceAdded(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDeviceRemoved(&self, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _: &PCWSTR) -> Result<()> {
        if flow == eCapture && role == eConsole {
            call::<Mic>(ID, |m| m.rebind());
        }
        Ok(())
    }
    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> Result<()> {
        Ok(())
    }
}

struct Bound {
    ep: IAudioEndpointVolume,
    cb: IAudioEndpointVolumeCallback,
}

impl Drop for Bound {
    fn drop(&mut self) {
        unsafe {
            let _ = self.ep.UnregisterControlChangeNotify(&self.cb);
        }
    }
}

#[derive(Default)]
pub struct Mic {
    out: Option<Sender>,
    en: Option<(IMMDeviceEnumerator, IMMNotificationClient)>,
    bound: Option<Bound>,
}

impl super::Service for Mic {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let cb: IMMNotificationClient = DeviceCb.into();
            en.RegisterEndpointNotificationCallback(&cb)?;
            self.en = Some((en, cb));
        }
        self.rebind();
        Ok(())
    }

    fn stop(&mut self) {
        self.bound = None;
        if let Some((en, cb)) = self.en.take() {
            unsafe {
                let _ = en.UnregisterEndpointNotificationCallback(&cb);
            }
        }
    }
}

impl Mic {
    fn rebind(&mut self) {
        let (Some((en, _)), Some(out)) = (&self.en, &self.out) else { return };
        drop(self.bound.take());
        let r = unsafe {
            en.GetDefaultAudioEndpoint(eCapture, eConsole).and_then(|d| d.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)).and_then(|ep| {
                let muted = ep.GetMute()?.as_bool();
                let cb: IAudioEndpointVolumeCallback = VolumeCb(out.clone(), muted.into()).into();
                ep.RegisterControlChangeNotify(&cb)?;
                out.send(event(muted, true));
                Ok(Bound { ep, cb })
            })
        };
        self.bound = r.inspect_err(|e| crate::log_warn!("mic: no capture device ({e})")).ok();
    }

    fn cmd(&mut self, c: Cmd) {
        let (Some((en, _)), Some(b)) = (&self.en, &self.bound) else { return };
        let r = unsafe {
            let mute = match c {
                Cmd::Toggle => !b.ep.GetMute().map(|m| m.as_bool()).unwrap_or(false),
                Cmd::Set(m) => m,
            };
            // The console default first (its callback reports the change), then the communications one.
            b.ep.SetMute(mute, std::ptr::null()).and_then(|_| {
                let comm = en.GetDefaultAudioEndpoint(eCapture, eCommunications)?;
                let cons = en.GetDefaultAudioEndpoint(eCapture, eConsole)?;
                if take(comm.GetId()?)? != take(cons.GetId()?)? {
                    comm.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)?.SetMute(mute, std::ptr::null())?;
                }
                Ok(())
            })
        };
        if let Err(e) = r {
            crate::log_warn!("mic: {c:?} failed: {e}");
        }
    }
}

// ---- endpoint pickers (UI thread) ---------------------------------------------------------------------

/// An active endpoint: (device id, friendly name, is the default console device).
pub type Endpoint = (String, String, bool);

const FRIENDLY_NAME: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14 };

/// Active output (`capture = false`) or input endpoints with their names.
pub fn endpoints(capture: bool) -> Vec<Endpoint> {
    let flow = if capture { eCapture } else { eRender };
    let r: Result<Vec<Endpoint>> = unsafe {
        (|| {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let def = en.GetDefaultAudioEndpoint(flow, eConsole).and_then(|d| take(d.GetId()?)).unwrap_or_default();
            let list = en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
            let mut out = Vec::new();
            for i in 0..list.GetCount()? {
                let d = list.Item(i)?;
                let id = take(d.GetId()?)?;
                let name = d.OpenPropertyStore(STGM_READ).and_then(|p| p.GetValue(&FRIENDLY_NAME)).map(|v| v.to_string()).unwrap_or_default();
                let is_def = id == def;
                out.push((id, if name.is_empty() { "?".into() } else { name }, is_def));
            }
            Ok(out)
        })()
    };
    r.inspect_err(|e| crate::log_warn!("mic: endpoint list failed: {e}")).unwrap_or_default()
}

unsafe fn take(p: PWSTR) -> Result<String> {
    let s = unsafe { p.to_string() }.map_err(|_| Error::from(E_FAIL));
    unsafe { CoTaskMemFree(Some(p.0 as _)) };
    s
}

mod policy {
    #![allow(dead_code, non_snake_case)]
    use windows::Win32::Media::Audio::ERole;
    use windows_core::*;

    // The system's audio policy interface (used by the Sound control panel to pick the default device).
    interface_decl! {
        unsafe trait IPolicyConfig(IPolicyConfig_Vtbl, IPolicyConfig_Impl) : IUnknown
            = 0xf8679f50_850a_41cf_9c72_430f290290c8
        {
            unsafe fn GetMixFormat(&self, id: PCWSTR, f: *mut *mut core::ffi::c_void) -> HRESULT;
            unsafe fn GetDeviceFormat(&self, id: PCWSTR, d: i32, f: *mut *mut core::ffi::c_void) -> HRESULT;
            unsafe fn ResetDeviceFormat(&self, id: PCWSTR) -> HRESULT;
            unsafe fn SetDeviceFormat(&self, id: PCWSTR, a: *mut core::ffi::c_void, b: *mut core::ffi::c_void) -> HRESULT;
            unsafe fn GetProcessingPeriod(&self, id: PCWSTR, d: i32, a: *mut i64, b: *mut i64) -> HRESULT;
            unsafe fn SetProcessingPeriod(&self, id: PCWSTR, a: *mut i64) -> HRESULT;
            unsafe fn GetShareMode(&self, id: PCWSTR, m: *mut core::ffi::c_void) -> HRESULT;
            unsafe fn SetShareMode(&self, id: PCWSTR, m: *mut core::ffi::c_void) -> HRESULT;
            unsafe fn GetPropertyValue(&self, id: PCWSTR, k: *const core::ffi::c_void, v: *mut core::ffi::c_void) -> HRESULT;
            unsafe fn SetPropertyValue(&self, id: PCWSTR, k: *const core::ffi::c_void, v: *mut core::ffi::c_void) -> HRESULT;
            unsafe fn SetDefaultEndpoint(&self, id: PCWSTR, role: ERole) -> Result<()>;
            unsafe fn SetEndpointVisibility(&self, id: PCWSTR, v: i32) -> HRESULT;
        }
    }

    pub const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
}

/// Makes `id` the default device for every role (console, multimedia, communications).
pub fn set_default(id: &str) {
    let r: Result<()> = unsafe {
        (|| {
            let p: policy::IPolicyConfig = CoCreateInstance(&policy::CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
            let id = HSTRING::from(id);
            for role in [eConsole, eMultimedia, eCommunications] {
                p.SetDefaultEndpoint(PCWSTR(id.as_ptr()), role)?;
            }
            Ok(())
        })()
    };
    if let Err(e) = r {
        crate::log_warn!("mic: set default endpoint failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn mic_event_roundtrip() {
        let crate::event::Event::Custom(name, v) = super::event(true, false) else { panic!() };
        assert_eq!(name, "mic");
        assert_eq!(super::parse(&v), (true, false));
        assert_eq!(super::parse(&serde_json::Value::Null), (false, false));
    }
}
