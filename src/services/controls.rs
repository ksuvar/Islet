//! System switches behind the Controls tab: Wi-Fi / Bluetooth radios (Windows.Devices.Radios, Wi-Fi also via
//! wlanapi), night light, do not disturb (focus sessions), power mode overlay (powrprof), brightness (WMI for built-in
//! panels, SDR content brightness for HDR displays (`hdr`), DDC/CI for other external monitors) and output mute.
//! Runs on the shared service thread; nothing is loaded until the tab is shown (`Cmd::Refresh`) and everything
//! is released when it hides (`Cmd::Release`). State goes back to the UI as `Event::Custom(STATE, State)`.
//! A control the system does not offer reports `None` and an i18n key in [`Why`] saying why; every failure is
//! logged with its HRESULT / RadioAccessStatus.

mod hdr;
#[cfg(test)]
mod probe;
mod wlan;

use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Devices::Radios::*;
use windows::Foundation::TypedEventHandler;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW};
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::Wmi::*;
use windows::core::*;

pub const ID: &str = "controls";
/// `Event::Custom` name carrying a serialized [`State`].
pub const STATE: &str = "controls.state";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub night_light: Option<bool>,
    pub focus: Option<bool>,
    /// Index into [`power::MODES`] (0 = best efficiency, 1 = balanced, 2 = best performance).
    pub power: Option<usize>,
    /// Name of the active power plan when it is not Balanced (e.g. "Ultimate Performance"): Windows' power
    /// mode has no effect then, so the tile shows the plan and opens Settings instead of cycling.
    pub plan: Option<String>,
    /// 0..1
    pub brightness: Option<f32>,
    pub why: Why,
}

/// i18n keys for tiles that are unavailable (`None` = available).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Why {
    pub wifi: Option<String>,
    pub bluetooth: Option<String>,
    pub night_light: Option<String>,
    pub focus: Option<String>,
    pub power: Option<String>,
}

/// The reasons for the tiles whose state is `None` (radios are decided in `read_radios`).
fn reasons(st: &mut State) {
    let why = |key: &str, none: bool| none.then(|| key.to_string());
    st.why.night_light = why("ctl.why.night_light", st.night_light.is_none());
    st.why.focus = why("ctl.why.focus", st.focus.is_none());
    st.why.power = if st.plan.is_some() { Some("ctl.why.plan".into()) } else { why("ctl.why.power", st.power.is_none()) };
}

#[derive(Debug, Clone, Copy)]
pub enum Cmd {
    Refresh,
    Release,
    Wifi(bool),
    Bluetooth(bool),
    NightLight(bool),
    Focus(bool),
    PowerNext,
    Mute(bool),
}

pub fn send(c: Cmd) {
    call::<Controls>(ID, move |s| s.cmd(c));
}

static BRIGHT: AtomicU32 = AtomicU32::new(0);
static BRIGHT_QUEUED: AtomicBool = AtomicBool::new(false);

/// Sets the brightness (0..1). Calls made while one is still being applied fold into the latest value
/// (DDC/CI takes tens of ms per monitor, a slider drag sends far more).
pub fn set_brightness(v: f32) {
    BRIGHT.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    if !BRIGHT_QUEUED.swap(true, Ordering::AcqRel) {
        call::<Controls>(ID, |s| s.apply_brightness());
    }
}

struct Hdr {
    d: hdr::Display,
    at: Anchor,
    /// Setting the white level failed once: logged, then left alone until the display set changes.
    failed: bool,
}

/// (slider, display level) when the displays were read. A display keeps its own level at that slider position
/// and still reaches 0 and 1 at the ends, so the first drag does not jump a display that differs from the slider.
type Anchor = (f32, f32);

/// The level for a display anchored at `(m, l)` when the slider is at `v`: linear through (0,0), (m,l), (1,1).
fn follow(v: f32, (m, l): Anchor) -> f32 {
    let v = v.clamp(0.0, 1.0);
    let r = if v <= m {
        if m > 0.0 { v * l / m } else { l }
    } else if m < 1.0 {
        l + (v - m) * (1.0 - l) / (1.0 - m)
    } else {
        l
    };
    r.clamp(0.0, 1.0)
}

#[derive(Default)]
pub struct Controls {
    out: Option<Sender>,
    loaded: bool,
    /// Radios with their StateChanged token (None when the event could not be registered).
    radios: Vec<(Radio, Option<i64>)>,
    radio_access: Option<RadioAccessStatus>,
    wmi: Option<IWbemServices>,
    /// HDR displays dimmed through the SDR white level (the built-in panel stays on WMI when that works).
    hdr: Vec<Hdr>,
    /// Windows refused do not disturb once this session: the tile stays unavailable (no retry loop).
    focus_refused: bool,
    ddc: Vec<PHYSICAL_MONITOR>,
    /// DDC/CI monitors that answer, with their brightness range (lo, hi) and slider anchor.
    ddc_ok: Vec<(HANDLE, u32, u32, Anchor)>,
    state: State,
}

impl super::Service for Controls {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        // A queued set dropped while the service was off must not block the next one.
        BRIGHT_QUEUED.store(false, Ordering::Release);
        Ok(())
    }
    fn stop(&mut self) {
        self.release();
    }
}

impl Controls {
    fn cmd(&mut self, c: Cmd) {
        match c {
            Cmd::Refresh => {
                self.load();
                self.state.night_light = night_light::get();
                self.state.focus = focus::get().filter(|_| !self.focus_refused);
                self.state.plan = power::plan();
                self.state.power = power::get();
                self.state.brightness = self.read_brightness();
                self.read_radios();
            }
            Cmd::Release => return self.release(),
            Cmd::Wifi(on) => self.set_radio(RadioKind::WiFi, on),
            Cmd::Bluetooth(on) => self.set_radio(RadioKind::Bluetooth, on),
            Cmd::NightLight(on) => {
                log(night_light::set(on), "night light");
                self.state.night_light = night_light::get();
            }
            Cmd::Focus(on) => {
                let ok = focus::set(on).inspect_err(|e| crate::log_warn!("controls: do not disturb: {e}")).is_ok();
                // Read back from the shell's own focus state, so a write it ignored shows up here.
                self.state.focus = focus::get();
                if !ok || self.state.focus != Some(on) {
                    crate::log_warn!("controls: do not disturb reads {:?} after asking for {on}", self.state.focus);
                    // Windows did not take it: show the tile as unavailable instead of failing again.
                    self.state.focus = None;
                    self.focus_refused = true;
                }
            }
            Cmd::PowerNext => {
                log(power::cycle(), "power mode");
                self.state.plan = power::plan();
                self.state.power = power::get();
            }
            Cmd::Mute(on) => return log(mute(on), "mute"),
        }
        self.send();
    }

    fn send(&mut self) {
        reasons(&mut self.state);
        if let (Some(out), Ok(v)) = (&self.out, serde_json::to_value(&self.state)) {
            out.send(Event::Custom(STATE, v));
        }
    }

    fn load(&mut self) {
        if std::mem::replace(&mut self.loaded, true) {
            return;
        }
        // Unpackaged full-trust apps get Allowed here; an empty list then means the PC has no such radio
        // (no adapter, or its driver or service is off). The log line says which case the user is in.
        self.radio_access = Radio::RequestAccessAsync()
            .and_then(wait)
            .inspect_err(|e| crate::log_warn!("controls: Radio::RequestAccessAsync: {e}"))
            .ok();
        let list = Radio::GetRadiosAsync()
            .and_then(wait)
            .map(|v| v.into_iter().collect::<Vec<_>>())
            .inspect_err(|e| crate::log_warn!("controls: Radio::GetRadiosAsync: {e}"))
            .unwrap_or_default();
        crate::log_info!(
            "controls: RadioAccessStatus {:?}, radios (kind, state): {:?}",
            self.radio_access.map(|s| s.0),
            list.iter().map(|r| (r.Kind().map(|k| k.0).unwrap_or(-1), r.State().map(|s| s.0).unwrap_or(-1))).collect::<Vec<_>>()
        );
        for r in list {
            if !matches!(r.Kind(), Ok(RadioKind::WiFi | RadioKind::Bluetooth)) {
                continue;
            }
            let h = TypedEventHandler::new(|_: Ref<Radio>, _: Ref<IInspectable>| {
                call::<Controls>(ID, |s| {
                    s.read_radios();
                    s.send();
                });
                Ok(())
            });
            // A radio whose change event cannot be registered still switches; it is re-read after each set.
            let t = r.StateChanged(&h).inspect_err(|e| crate::log_warn!("controls: Radio.StateChanged: {e}")).ok();
            self.radios.push((r, t));
        }
        self.wmi = wmi::connect().inspect_err(|e| crate::log_info!("controls: no WMI brightness ({e})")).ok();
        if self.wmi.as_ref().is_none_or(|w| wmi::get(w).is_err()) {
            self.wmi = None;
        }
        let now = self.hdr_now();
        self.load_displays(now);
    }

    /// Displays dimmed through the SDR white level right now.
    fn hdr_now(&self) -> Vec<hdr::Display> {
        let wmi = self.wmi.is_some();
        hdr::displays().into_iter().filter(|d| d.hdr && !(d.internal && wmi)).collect()
    }

    /// (Re)builds the HDR and DDC/CI lists and anchors every display at its current level.
    fn load_displays(&mut self, hdr: Vec<hdr::Display>) {
        self.release_ddc();
        if !hdr.is_empty() {
            crate::log_info!("controls: {} HDR display(s) use SDR content brightness", hdr.len());
        }
        let skip: Vec<[u16; 32]> = hdr.iter().map(|d| d.gdi).collect();
        self.ddc = ddc::monitors(&skip);
        let ddc: Vec<_> = self.ddc.iter().filter_map(|m| ddc::range(m.hPhysicalMonitor).map(|r| (m.hPhysicalMonitor, r))).collect();
        let hdr: Vec<_> = hdr
            .into_iter()
            .map(|d| (d, hdr::get(&d).inspect_err(|e| crate::log_warn!("controls: SDR white level: {e}")).ok().map(hdr::from_level)))
            .collect();
        // The slider shows the first level read_brightness finds; that display follows it 1:1.
        let master = self
            .wmi
            .as_ref()
            .and_then(|w| wmi::get(w).ok())
            .or_else(|| hdr.iter().find_map(|h| h.1))
            .or_else(|| ddc.first().map(|d| ddc::level(d.1)));
        let at = |l: Option<f32>| match (master, l) {
            (Some(m), Some(l)) => (m, l),
            _ => (0.0, 0.0), // unknown: follow the slider as is
        };
        self.hdr = hdr.into_iter().map(|(d, l)| Hdr { d, at: at(l), failed: false }).collect();
        self.ddc_ok = ddc.into_iter().map(|(h, r)| (h, r.0, r.2, at(Some(ddc::level(r))))).collect();
    }

    fn release_ddc(&mut self) {
        self.ddc_ok.clear();
        if !self.ddc.is_empty() {
            unsafe {
                let _ = DestroyPhysicalMonitors(&self.ddc);
            }
            self.ddc.clear();
        }
    }

    fn release(&mut self) {
        for (r, t) in self.radios.drain(..) {
            if let Some(t) = t {
                let _ = r.RemoveStateChanged(t);
            }
        }
        self.radio_access = None;
        self.wmi = None;
        self.hdr.clear();
        self.release_ddc();
        self.loaded = false;
    }

    fn read_radios(&mut self) {
        let state = |k: RadioKind| {
            let mut v = self.radios.iter().filter(|(r, _)| r.Kind().ok() == Some(k)).filter_map(|(r, _)| r.State().ok()).peekable();
            v.peek().is_some().then(|| v.any(|s| s == RadioState::On))
        };
        // Radios this process may not switch would look available and then ignore clicks.
        let denied = self.denied();
        let bluetooth = if denied { None } else { state(RadioKind::Bluetooth) };
        // No usable Wi-Fi radio for this process: ask the Native Wifi API (documented, works unpackaged).
        let (wifi, switch_off) = match state(RadioKind::WiFi).filter(|_| !denied) {
            Some(on) => (Some(on), false),
            None => match wlan::get().inspect_err(|e| crate::log_info!("controls: wlanapi: {e}")).ok().flatten() {
                Some(wlan::Wifi::On(on)) => (Some(on), false),
                Some(wlan::Wifi::HardwareOff) => (None, true),
                None => (None, false),
            },
        };
        let reason = |none: &str| if denied { "ctl.why.radio_denied".to_string() } else { none.to_string() };
        self.state.why.wifi = wifi.is_none().then(|| if switch_off { "ctl.why.wifi_switch".to_string() } else { reason("ctl.why.no_wifi") });
        self.state.why.bluetooth = bluetooth.is_none().then(|| reason("ctl.why.no_bluetooth"));
        (self.state.wifi, self.state.bluetooth) = (wifi, bluetooth);
    }

    fn denied(&self) -> bool {
        self.radio_access.is_some_and(|s| s != RadioAccessStatus::Allowed)
    }

    fn set_radio(&mut self, kind: RadioKind, on: bool) {
        self.load();
        let to = if on { RadioState::On } else { RadioState::Off };
        let mut done = false;
        let denied = self.denied();
        for (r, _) in self.radios.iter().filter(|(r, _)| !denied && r.Kind().ok() == Some(kind)) {
            match r.SetStateAsync(to).and_then(wait) {
                Ok(RadioAccessStatus::Allowed) => done = true,
                Ok(s) => crate::log_warn!("controls: radio {:?} refused, RadioAccessStatus {}", r.Name().unwrap_or_default(), s.0),
                Err(e) => crate::log_warn!("controls: radio {:?} SetStateAsync: {e}", r.Name().unwrap_or_default()),
            }
        }
        // Radios refused, failed or listed nothing: Wi-Fi still has the documented wlanapi path.
        if !done && kind == RadioKind::WiFi {
            log(wlan::set(on), "Wi-Fi (wlanapi WlanSetInterface)");
        } else if !done {
            crate::log_warn!("controls: radio kind {} not switched (RadioAccessStatus {:?})", kind.0, self.radio_access.map(|s| s.0));
        }
        self.read_radios();
    }

    fn read_brightness(&mut self) -> Option<f32> {
        if let Some(w) = &self.wmi
            && let Ok(v) = wmi::get(w)
        {
            return Some(v);
        }
        self.hdr
            .iter()
            .find_map(|h| hdr::get(&h.d).inspect_err(|e| crate::log_warn!("controls: SDR white level: {e}")).ok().map(hdr::from_level))
            .or_else(|| self.ddc_ok.iter().find_map(|m| ddc::get(m.0)))
    }

    fn apply_brightness(&mut self) {
        BRIGHT_QUEUED.store(false, Ordering::Release);
        let v = f32::from_bits(BRIGHT.load(Ordering::Acquire));
        self.load();
        // HDR may have been switched (Win+Alt+B) while the tab is open: route each display by its current mode.
        let now = self.hdr_now();
        if now.iter().ne(self.hdr.iter().map(|h| &h.d)) {
            self.load_displays(now);
        }
        if let Some(w) = &self.wmi {
            log(wmi::set(w, v), "brightness (WMI)");
        }
        for h in self.hdr.iter_mut().filter(|h| !h.failed) {
            if let Err(e) = hdr::set(&h.d, hdr::to_level(follow(v, h.at))) {
                crate::log_warn!("controls: SDR content brightness: {e} (not tried again for this display)");
                h.failed = true;
            }
        }
        for &(h, lo, hi, at) in &self.ddc_ok {
            unsafe { SetMonitorBrightness(h, lo + ((hi - lo) as f32 * follow(v, at)).round() as u32) };
        }
        self.state.brightness = Some(v);
        // The built-in panel reports through the power setting (huds::brightness); DDC/CI and the SDR white
        // level have no notification.
        if self.wmi.is_none()
            && !(self.ddc_ok.is_empty() && self.hdr.is_empty())
            && let Some(out) = &self.out
        {
            out.send(Event::Custom("brightness", serde_json::json!({ "level": v })));
        }
    }
}

fn log(r: Result<()>, what: &str) {
    if let Err(e) = r {
        crate::log_warn!("controls: {what}: {e}");
    }
}

fn wait<T: RuntimeType + 'static>(op: windows_future::IAsyncOperation<T>) -> Result<T> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = tx.try_send(());
        Ok(())
    }))?;
    if rx.recv_timeout(std::time::Duration::from_secs(3)).is_err() {
        let _ = op.Cancel();
        return Err(Error::from(ERROR_TIMEOUT.to_hresult()));
    }
    op.GetResults()
}

fn mute(on: bool) -> Result<()> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let ep: IAudioEndpointVolume = en.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
        ep.SetMute(on, std::ptr::null())
    }
}

/// Night light has no public API; its state is a small CloudStore blob under HKCU that the shell watches.
/// Only the two known layouts are edited (41 bytes off / 43 bytes on); anything else is left alone.
mod night_light {
    use windows::Win32::System::Registry::*;
    use windows::core::*;

    const KEY: PCWSTR = w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate"
    );

    fn read() -> Option<Vec<u8>> {
        unsafe {
            let mut n = 0u32;
            if RegGetValueW(HKEY_CURRENT_USER, KEY, w!("Data"), RRF_RT_REG_BINARY, None, None, Some(&mut n)).is_err() || n == 0 || n > 4096 {
                return None;
            }
            let mut v = vec![0u8; n as usize];
            RegGetValueW(HKEY_CURRENT_USER, KEY, w!("Data"), RRF_RT_REG_BINARY, None, Some(v.as_mut_ptr() as _), Some(&mut n)).ok().ok()?;
            v.truncate(n as usize);
            Some(v)
        }
    }

    pub fn get() -> Option<bool> {
        is_on(&read()?)
    }

    pub fn set(on: bool) -> Result<()> {
        let Some(v) = read().and_then(|d| toggled(&d, on)) else { return Err(Error::from(windows::Win32::Foundation::E_NOTIMPL)) };
        unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, KEY, w!("Data"), REG_BINARY.0, Some(v.as_ptr() as _), v.len() as u32).ok() }
    }

    pub fn is_on(d: &[u8]) -> Option<bool> {
        match (d.len(), d.get(18)) {
            (43, Some(0x15)) => Some(true),
            (41, Some(0x13)) => Some(false),
            _ => None,
        }
    }

    /// The blob with night light `on`, its change counter bumped so the shell applies it.
    pub fn toggled(d: &[u8], on: bool) -> Option<Vec<u8>> {
        let cur = is_on(d)?;
        let mut v = d.to_vec();
        if cur != on {
            if on {
                v[18] = 0x15;
                v[22] = 0;
                v.splice(23..23, [0x10, 0x00]);
            } else {
                v[18] = 0x13;
                v[22] = 0;
                v.drain(23..25);
            }
        }
        if let Some(b) = v[10..15].iter_mut().find(|b| **b != 0xff) {
            *b += 1;
        }
        Some(v)
    }
}

/// Do not disturb through Windows 11 focus sessions, the shell's own documented switch. Windows has no other
/// public do not disturb API, and this one is a Limited Access Feature (unpackaged apps may get
/// E_ACCESSDENIED). `None` when it is not usable; the tile then says why and right click opens Settings.
mod focus {
    use windows::UI::Shell::FocusSessionManager;
    use windows::core::*;

    fn mgr() -> Option<FocusSessionManager> {
        FocusSessionManager::IsSupported()
            .and_then(|ok| if ok { FocusSessionManager::GetDefault() } else { Err(Error::from(windows::Win32::Foundation::E_NOTIMPL)) })
            .inspect_err(|e| crate::log_info!("controls: FocusSessionManager: {e}"))
            .ok()
    }

    pub fn get() -> Option<bool> {
        mgr()?.IsFocusActive().inspect_err(|e| crate::log_info!("controls: IsFocusActive: {e}")).ok()
    }

    pub fn set(on: bool) -> Result<()> {
        let m = mgr().ok_or_else(|| Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        if on { m.TryStartFocusSession().map(|_| ()) } else { m.DeactivateFocus() }
    }
}

/// Power mode = the overlay on the balanced plan (Settings > Power > Power mode), set through powrprof's
/// overlay exports (not in the SDK headers, so loaded at run time from System32).
pub mod power {
    use windows::Win32::System::LibraryLoader::*;
    use windows::core::*;

    /// Best power efficiency, balanced, best performance.
    pub const MODES: [GUID; 3] =
        [GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a), GUID::from_u128(0), GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238)];

    type GetFn = unsafe extern "system" fn(*mut GUID) -> u32;
    type SetFn = unsafe extern "system" fn(GUID) -> u32;

    fn proc(name: PCSTR) -> Option<unsafe extern "system" fn() -> isize> {
        unsafe {
            let h = LoadLibraryExW(w!("powrprof.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            GetProcAddress(h, name)
        }
    }

    /// Windows' Balanced plan, the only plan the power mode overlays apply to.
    const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);

    /// Friendly name of the active plan when it is not Balanced; None on Balanced or when it cannot be read.
    pub fn plan() -> Option<String> {
        use windows::Win32::System::Power::{PowerGetActiveScheme, PowerReadFriendlyName};
        unsafe {
            let mut p: *mut GUID = std::ptr::null_mut();
            if PowerGetActiveScheme(None, &mut p).0 != 0 || p.is_null() {
                return None;
            }
            let g = *p;
            let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(p.cast())));
            if g == BALANCED {
                return None;
            }
            let mut buf = [0u16; 128];
            let mut size = std::mem::size_of_val(&buf) as u32;
            if PowerReadFriendlyName(None, Some(&g), None, None, Some(buf.as_mut_ptr().cast()), &mut size).0 != 0 {
                return Some(String::new());
            }
            Some(String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
        }
    }

    pub fn get() -> Option<usize> {
        let f: GetFn = unsafe { std::mem::transmute(proc(s!("PowerGetEffectiveOverlayScheme"))?) };
        let mut g = GUID::zeroed();
        (unsafe { f(&mut g) } == 0).then(|| index(&g))
    }

    /// Mode index of an overlay GUID; unknown overlays count as balanced.
    pub fn index(g: &GUID) -> usize {
        MODES.iter().position(|m| m == g).unwrap_or(1)
    }

    pub fn cycle() -> Result<()> {
        if plan().is_some() {
            return Err(Error::from(windows::Win32::Foundation::E_NOTIMPL));
        }
        let next = (get().unwrap_or(1) + 1) % MODES.len();
        let p = proc(s!("PowerSetActiveOverlayScheme")).ok_or_else(|| Error::from(windows::Win32::Foundation::E_NOTIMPL))?;
        let f: SetFn = unsafe { std::mem::transmute(p) };
        match unsafe { f(MODES[next]) } {
            0 => Ok(()),
            e => Err(Error::from(windows::Win32::Foundation::WIN32_ERROR(e).to_hresult())),
        }
    }
}

/// Built-in panels: `WmiMonitorBrightness` / `WmiSetBrightness` in root\WMI.
mod wmi {
    use super::*;

    pub fn connect() -> Result<IWbemServices> {
        unsafe {
            let loc: IWbemLocator = CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER)?;
            let svc = loc.ConnectServer(&BSTR::from("ROOT\\WMI"), &BSTR::new(), &BSTR::new(), &BSTR::new(), 0, &BSTR::new(), None)?;
            CoSetProxyBlanket(
                &svc,
                windows::Win32::System::Rpc::RPC_C_AUTHN_WINNT,
                windows::Win32::System::Rpc::RPC_C_AUTHZ_NONE,
                PCWSTR::null(),
                RPC_C_AUTHN_LEVEL_CALL,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
            )?;
            Ok(svc)
        }
    }

    fn first(svc: &IWbemServices, q: &str) -> Result<IWbemClassObject> {
        unsafe {
            let en = svc.ExecQuery(&BSTR::from("WQL"), &BSTR::from(q), WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY, None)?;
            let mut o = [None];
            let mut n = 0;
            en.Next(2000, &mut o, &mut n).ok()?;
            o[0].take().ok_or_else(|| Error::from(E_FAIL))
        }
    }

    fn prop(o: &IWbemClassObject, name: PCWSTR) -> Result<VARIANT> {
        let mut v = VARIANT::default();
        unsafe { o.Get(name, 0, &mut v, None, None)? };
        Ok(v)
    }

    pub fn get(svc: &IWbemServices) -> Result<f32> {
        let o = first(svc, "SELECT CurrentBrightness FROM WmiMonitorBrightness WHERE Active=TRUE")?;
        Ok(u32::try_from(&prop(&o, w!("CurrentBrightness"))?)?.min(100) as f32 / 100.0)
    }

    pub fn set(svc: &IWbemServices, v: f32) -> Result<()> {
        unsafe {
            let o = first(svc, "SELECT * FROM WmiMonitorBrightnessMethods WHERE Active=TRUE")?;
            let path = BSTR::try_from(&prop(&o, w!("__PATH"))?)?;
            let mut class = None;
            svc.GetObject(&BSTR::from("WmiMonitorBrightnessMethods"), WBEM_GENERIC_FLAG_TYPE(0), None, Some(&mut class), None)?;
            let class = class.ok_or_else(|| Error::from(E_FAIL))?;
            let mut sig = None;
            class.GetMethod(w!("WmiSetBrightness"), 0, &mut sig, std::ptr::null_mut())?;
            let args = sig.ok_or_else(|| Error::from(E_FAIL))?.SpawnInstance(0)?;
            args.Put(w!("Brightness"), 0, &VARIANT::from((v * 100.0).round() as u8), CIM_UINT8.0)?;
            args.Put(w!("Timeout"), 0, &VARIANT::from(0u32), CIM_UINT32.0)?;
            svc.ExecMethod(&path, &BSTR::from("WmiSetBrightness"), WBEM_GENERIC_FLAG_TYPE(0), None, &args, None, None)
        }
    }
}

/// External monitors over DDC/CI (dxva2).
mod ddc {
    use super::*;

    /// Physical monitors, except those on the displays named in `skip` (GDI device names).
    pub fn monitors(skip: &[[u16; 32]]) -> Vec<PHYSICAL_MONITOR> {
        unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
            unsafe { (*(lp.0 as *mut Vec<HMONITOR>)).push(m) };
            TRUE
        }
        let mut hs: Vec<HMONITOR> = Vec::new();
        let mut out = Vec::new();
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut hs as *mut _ as isize));
            for h in hs {
                let mut mi = MONITORINFOEXW::default();
                mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(h, &mut mi.monitorInfo).as_bool() && skip.contains(&mi.szDevice) {
                    continue;
                }
                let mut n = 0u32;
                if GetNumberOfPhysicalMonitorsFromHMONITOR(h, &mut n).is_err() || n == 0 {
                    continue;
                }
                let mut v = vec![std::mem::zeroed::<PHYSICAL_MONITOR>(); n as usize];
                if GetPhysicalMonitorsFromHMONITOR(h, &mut v).is_ok() {
                    out.extend(v);
                }
            }
        }
        out
    }

    pub fn range(h: HANDLE) -> Option<(u32, u32, u32)> {
        let (mut lo, mut cur, mut hi) = (0, 0, 0);
        (unsafe { GetMonitorBrightness(h, &mut lo, &mut cur, &mut hi) } != 0 && hi > lo).then_some((lo, cur, hi))
    }

    pub fn get(h: HANDLE) -> Option<f32> {
        range(h).map(level)
    }

    /// (lo, cur, hi) from `range` to 0..1.
    pub fn level((lo, cur, hi): (u32, u32, u32)) -> f32 {
        cur.saturating_sub(lo) as f32 / (hi - lo) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off_blob() -> Vec<u8> {
        let mut v = vec![0u8; 41];
        v[0] = 0x02;
        v[10..15].copy_from_slice(&[0xff, 0x41, 0x02, 0x03, 0x04]);
        v[18] = 0x13;
        v[23] = 0xd0;
        v
    }

    #[test]
    fn night_light_blob_round_trip() {
        let off = off_blob();
        assert_eq!(night_light::is_on(&off), Some(false));
        let on = night_light::toggled(&off, true).unwrap();
        assert_eq!(on.len(), 43);
        assert_eq!(night_light::is_on(&on), Some(true));
        assert_eq!(&on[23..26], &[0x10, 0x00, 0xd0], "flag inserted, rest shifted");
        assert_eq!(on[11], 0x42, "first non-0xff counter byte bumped");
        let back = night_light::toggled(&on, false).unwrap();
        assert_eq!(back.len(), 41);
        assert_eq!(night_light::is_on(&back), Some(false));
        assert_eq!(back[23], 0xd0);
        assert_eq!(night_light::toggled(&[0u8; 30], true), None, "unknown layout is left alone");
    }

    #[test]
    fn displays_follow_the_slider_without_jumping() {
        let at = (0.9, 0.4); // slider (built-in panel) at 90 %, external at 40 %
        assert!((follow(0.9, at) - 0.4).abs() < 1e-6, "no jump at the anchor");
        assert!((follow(0.91, at) - 0.46).abs() < 1e-5, "one step moves a little");
        assert!((follow(1.0, at) - 1.0).abs() < 1e-6, "still reaches full");
        assert_eq!(follow(0.0, at), 0.0);
        assert!((follow(0.45, at) - 0.2).abs() < 1e-6);
        for i in 0..=100 {
            let v = i as f32 / 100.0;
            assert!((follow(v, (0.0, 0.0)) - v).abs() < 1e-6, "unknown anchor = as is");
            assert!((follow(v, (0.3, 0.3)) - v).abs() < 1e-6, "the slider's own display follows 1:1");
            assert!(follow(v, at) <= follow((v + 0.01).min(1.0), at), "monotonic");
        }
        assert!((follow(0.5, (0.0, 0.6)) - 0.8).abs() < 1e-6, "anchor at 0");
        assert!((follow(0.5, (1.0, 0.6)) - 0.3).abs() < 1e-6, "anchor at 1");
        assert_eq!(follow(-2.0, at), 0.0);
    }

    #[test]
    fn power_modes() {
        assert_eq!(power::index(&power::MODES[2]), 2);
        assert_eq!(power::index(&GUID::from_u128(42)), 1);
    }

    #[test]
    fn state_json_round_trip() {
        let s = State { wifi: Some(true), power: Some(2), brightness: Some(0.5), ..Default::default() };
        let back: State = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }
}
