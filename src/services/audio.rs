//! Default output volume: event-driven (IAudioEndpointVolumeCallback), follows default-device changes
//! (IMMNotificationClient). Runs on the shared service thread; commands from the UI go through `send()`.

use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::core::*;

const ID: &str = "audio";

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    /// Absolute level 0..1.
    Set(f32),
    /// Relative change (wheel), e.g. +0.02.
    Adjust(f32),
}

pub fn send(c: Cmd) {
    call::<Audio>(ID, move |a| a.cmd(c));
}

#[implement(IAudioEndpointVolumeCallback)]
struct VolumeCb(Sender);

impl IAudioEndpointVolumeCallback_Impl for VolumeCb_Impl {
    fn OnNotify(&self, data: *mut AUDIO_VOLUME_NOTIFICATION_DATA) -> Result<()> {
        if let Some(d) = unsafe { data.as_ref() } {
            self.0.send(Event::Volume { level: d.fMasterVolume, muted: d.bMuted.as_bool(), initial: false });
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
        if flow == eRender && role == eConsole {
            call::<Audio>(ID, |a| a.rebind());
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

fn bind(en: &IMMDeviceEnumerator, out: &Sender) -> Result<Bound> {
    unsafe {
        let ep: IAudioEndpointVolume = en.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        let cb: IAudioEndpointVolumeCallback = VolumeCb(out.clone()).into();
        ep.RegisterControlChangeNotify(&cb)?;
        let level = ep.GetMasterVolumeLevelScalar()?;
        let muted = ep.GetMute()?.as_bool();
        out.send(Event::Volume { level, muted, initial: true });
        Ok(Bound { ep, cb })
    }
}

#[derive(Default)]
pub struct Audio {
    out: Option<Sender>,
    en: Option<(IMMDeviceEnumerator, IMMNotificationClient)>,
    bound: Option<Bound>,
}

impl super::Service for Audio {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        unsafe {
            let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev_cb: IMMNotificationClient = DeviceCb.into();
            en.RegisterEndpointNotificationCallback(&dev_cb)?;
            self.en = Some((en, dev_cb));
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

impl Audio {
    fn rebind(&mut self) {
        let (Some((en, _)), Some(out)) = (&self.en, &self.out) else { return };
        drop(self.bound.take()); // unregister from the old device first
        self.bound = bind(en, out).inspect_err(|e| crate::log_warn!("audio: no output device ({e})")).ok();
        crate::log_info!("audio: bound to the default output={}", self.bound.is_some());
    }

    fn cmd(&mut self, c: Cmd) {
        let Some(b) = &self.bound else { return };
        let r = unsafe {
            match c {
                Cmd::Set(v) => b.ep.SetMasterVolumeLevelScalar(v.clamp(0.0, 1.0), std::ptr::null()),
                Cmd::Adjust(d) => b
                    .ep
                    .GetMasterVolumeLevelScalar()
                    .and_then(|v| b.ep.SetMasterVolumeLevelScalar((v + d).clamp(0.0, 1.0), std::ptr::null())),
            }
        };
        if let Err(e) = r {
            crate::log_warn!("audio: {c:?} failed: {e}");
        }
    }
}
