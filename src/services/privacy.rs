//! Who uses the microphone, camera or screen capture right now, from the Windows privacy "ConsentStore"
//! (HKCU\...\CapabilityAccessManager\ConsentStore\<capability>\[NonPackaged\]<app>: LastUsedTimeStart /
//! LastUsedTimeStop; Stop == 0 while in use). Event-driven: `RegNotifyChangeKeyValue` on each capability key
//! (subtree) signals an event the system wait thread turns into a rescan here; nothing is polled.
//!
//! Sends `Event::Custom("privacy", Usage)` (JSON) whenever the set changes; ignored apps
//! (`island.sensor_ignore`, by name or exe, case-insensitive) are left out. Our own exe is left out of screen
//! capture: the Glass backdrop is a capture session that stays open while the island shows. Our own recorder
//! reports with `Event::Custom("capture.rec_state", bool)` instead (handled in `huds::privacy`).

use super::wait::Wait;
use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use serde::{Deserialize, Serialize};
use windows::Win32::System::Registry::*;
use windows::core::{HSTRING, PWSTR, Result};

pub const ID: &str = "privacy";
const ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
/// (capability key, field). Screen capture keys exist on Windows 11 builds that track it; absent keys are skipped.
const CAPS: &[(&str, Cap)] = &[
    ("microphone", Cap::Mic),
    ("webcam", Cap::Camera),
    ("graphicsCaptureProgrammatic", Cap::Screen),
    ("graphicsCaptureWithoutBorder", Cap::Screen),
];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cap {
    Mic,
    Camera,
    Screen,
}

/// Apps (display names) using each sensor right now.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub mic: Vec<String>,
    pub camera: Vec<String>,
    pub screen: Vec<String>,
}

impl Usage {
    pub fn from_event(v: &serde_json::Value) -> Usage {
        serde_json::from_value(v.clone()).unwrap_or_default()
    }
}

/// Display name of a ConsentStore app key: packaged "Publisher.AppName_hash" -> "AppName",
/// non-packaged "C:#Program Files#Zoom#bin#Zoom.exe" -> "Zoom".
pub fn app_name(key: &str) -> String {
    if key.contains('#') {
        let file = key.rsplit('#').next().unwrap_or(key);
        let stem = file.strip_suffix(".exe").or_else(|| file.strip_suffix(".EXE")).unwrap_or(file);
        return stem.to_string();
    }
    let family = key.split('_').next().unwrap_or(key);
    family.rsplit('.').next().unwrap_or(family).to_string()
}

/// True when `key` (an app key) matches an ignore entry by display name or exe file name.
pub fn ignored(key: &str, ignore: &[String]) -> bool {
    let name = app_name(key).to_lowercase();
    let file = key.rsplit('#').next().unwrap_or(key).to_lowercase();
    ignore.iter().map(|i| i.trim().to_lowercase()).any(|i| !i.is_empty() && (i == name || i == file || i == format!("{name}.exe")))
}

/// In use = started at some point and not stopped since.
fn in_use(start: u64, stop: u64) -> bool {
    start != 0 && stop == 0
}

struct Watch {
    cap: Cap,
    key: HKEY,
    wait: Wait,
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.key);
        }
    }
}

fn open(path: &str) -> Option<HKEY> {
    let mut k = HKEY::default();
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(path), Some(0), KEY_READ, &mut k) };
    r.is_ok().then_some(k)
}

fn subkeys(k: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = [0u16; 512];
    for i in 0.. {
        let mut n = buf.len() as u32;
        let r = unsafe { RegEnumKeyExW(k, i, Some(PWSTR(buf.as_mut_ptr())), &mut n, None, None, None, None) };
        if r.is_err() {
            break;
        }
        out.push(String::from_utf16_lossy(&buf[..n as usize]));
    }
    out
}

fn qword(k: HKEY, sub: &str, name: &str) -> u64 {
    let mut v = 0u64;
    let mut n = 8u32;
    let r = unsafe {
        RegGetValueW(k, &HSTRING::from(sub), &HSTRING::from(name), RRF_RT_REG_QWORD, None, Some(&mut v as *mut u64 as *mut _), Some(&mut n))
    };
    if r.is_ok() { v } else { 0 }
}

/// App keys under one capability key that are in use (packaged ones, then NonPackaged\*).
fn scan_key(k: HKEY) -> Vec<String> {
    let mut out = Vec::new();
    for sub in subkeys(k) {
        if sub == "NonPackaged" {
            for np in open_sub(k, &sub).map(|n| subkeys(n.0)).unwrap_or_default() {
                let path = format!("NonPackaged\\{np}");
                if in_use(qword(k, &path, "LastUsedTimeStart"), qword(k, &path, "LastUsedTimeStop")) {
                    out.push(np);
                }
            }
        } else if in_use(qword(k, &sub, "LastUsedTimeStart"), qword(k, &sub, "LastUsedTimeStop")) {
            out.push(sub);
        }
    }
    out
}

struct Owned(HKEY);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn open_sub(k: HKEY, sub: &str) -> Option<Owned> {
    let mut o = HKEY::default();
    unsafe { RegOpenKeyExW(k, &HSTRING::from(sub), Some(0), KEY_READ, &mut o) }.is_ok().then_some(Owned(o))
}

#[derive(Default)]
pub struct Privacy {
    out: Option<Sender>,
    watches: Vec<Watch>,
    ignore: Vec<String>,
    last: Option<Usage>,
}

impl super::Service for Privacy {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        self.ignore = ctx.settings.island.sensor_ignore.clone();
        for (name, cap) in CAPS {
            let Some(key) = open(&format!("{ROOT}\\{name}")) else { continue };
            let wait = match Wait::new(|| call::<Privacy>(ID, |p| p.scan())) {
                Ok(w) => w,
                Err(e) => {
                    unsafe {
                        let _ = RegCloseKey(key);
                    }
                    return Err(e);
                }
            };
            self.watches.push(Watch { cap: *cap, key, wait });
        }
        self.scan();
        Ok(())
    }

    fn stop(&mut self) {
        self.watches.clear();
        // Consumers see nothing in use once the indicator is off.
        if self.last.take().is_some_and(|u| u != Usage::default())
            && let Some(o) = &self.out
        {
            o.send(Event::Custom("privacy", serde_json::to_value(Usage::default()).unwrap_or_default()));
        }
    }

    fn settings_changed(&mut self, ctx: &ServiceCtx, paths: &[String]) {
        if crate::settings::touched(paths, "island.sensor_ignore") {
            self.ignore = ctx.settings.island.sensor_ignore.clone();
            self.scan();
        }
    }
}

impl Privacy {
    fn scan(&mut self) {
        let mut u = Usage::default();
        let me = [std::env::current_exe().ok().and_then(|p| Some(p.file_name()?.to_str()?.to_string())).unwrap_or_default()];
        for w in &self.watches {
            // Re-arm first so a change while reading is not lost (one notification per arm).
            let filter = REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_THREAD_AGNOSTIC;
            let r = unsafe { RegNotifyChangeKeyValue(w.key, true, filter, Some(w.wait.event), true) };
            if r.is_err() {
                crate::log_warn!("privacy: notify failed ({r:?})");
            }
            let list = match w.cap {
                Cap::Mic => &mut u.mic,
                Cap::Camera => &mut u.camera,
                Cap::Screen => &mut u.screen,
            };
            for app in scan_key(w.key) {
                let name = app_name(&app);
                let own_capture = w.cap == Cap::Screen && ignored(&app, &me);
                if !own_capture && !ignored(&app, &self.ignore) && !list.contains(&name) {
                    list.push(name);
                }
            }
        }
        if self.last.as_ref() != Some(&u) {
            crate::trace!("privacy: {u:?}");
            if let Some(o) = &self.out {
                o.send(Event::Custom("privacy", serde_json::to_value(&u).unwrap_or_default()));
            }
            self.last = Some(u);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(app_name("Microsoft.WindowsCamera_8wekyb3d8bbwe"), "WindowsCamera");
        assert_eq!(app_name("C:#Program Files#Zoom#bin#Zoom.exe"), "Zoom");
        assert_eq!(app_name("plain"), "plain");
    }

    #[test]
    fn ignore_matches_name_or_exe() {
        let ig = vec!["zoom".to_string(), " Discord.exe ".to_string(), String::new()];
        assert!(ignored("C:#Program Files#Zoom#bin#Zoom.exe", &ig));
        assert!(ignored("C:#Users#x#Discord#Discord.exe", &ig));
        assert!(!ignored("Microsoft.WindowsCamera_8wekyb3d8bbwe", &ig));
        assert!(!ignored("C:#Teams.exe", &[]));
    }

    #[test]
    fn usage_rule() {
        assert!(in_use(5, 0));
        assert!(!in_use(5, 6));
        assert!(!in_use(0, 0));
        let u = Usage { mic: vec!["Zoom".into()], ..Default::default() };
        assert_eq!(Usage::from_event(&serde_json::to_value(&u).unwrap()), u);
        assert_eq!(Usage::from_event(&serde_json::Value::Null), Usage::default());
    }
}
