//! Small tools: colour under the cursor, clipboard text, the night-light warning for colour-critical apps
//! (a foreground WinEvent hook, out of context, only while the warning is on) and media info for dropped
//! files (Windows.Storage properties on a short-lived thread).

use crate::event::{Event, Sender};
use std::cell::RefCell;
use std::path::PathBuf;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{EVENT_SYSTEM_FOREGROUND, GetCursorPos, GetWindowThreadProcessId, WINEVENT_OUTOFCONTEXT};
use windows::core::*;

// ---- colour picker ------------------------------------------------------------------------------------

/// The screen pixel under the cursor as (r, g, b). Physical px (the process is per-monitor DPI aware).
pub fn pixel_under_cursor() -> Option<(u8, u8, u8)> {
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p).ok()?;
        let dc = GetDC(None);
        let c = GetPixel(dc, p.x, p.y);
        ReleaseDC(None, dc);
        (c.0 != u32::MAX).then(|| rgb(c))
    }
}

/// COLORREF (0x00BBGGRR) -> (r, g, b).
fn rgb(c: COLORREF) -> (u8, u8, u8) {
    (c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8)
}

pub fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// Puts `text` on the clipboard (owner `hwnd`).
pub fn set_clipboard(hwnd: HWND, text: &str) -> bool {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::CF_UNICODETEXT;
    let w: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = GlobalAlloc(GMEM_MOVEABLE, w.len() * 2).ok().is_some_and(|mem| {
            let p = GlobalLock(mem) as *mut u16;
            if p.is_null() {
                let _ = GlobalFree(Some(mem));
                return false;
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
            let _ = GlobalUnlock(mem);
            // On success the clipboard owns the memory.
            let set = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(mem.0))).is_ok();
            if !set {
                let _ = GlobalFree(Some(mem));
            }
            set
        });
        let _ = CloseClipboard();
        ok
    }
}

// ---- night light --------------------------------------------------------------------------------------

/// Apps whose users judge colour (lower-case exe names; `*` = prefix).
const COLOUR_APPS: &[&str] = &[
    "photoshop.exe",
    "lightroom.exe",
    "illustrator.exe",
    "indesign.exe",
    "afterfx.exe",
    "adobe premiere pro.exe",
    "resolve.exe",
    "captureone.exe",
    "photo.exe",
    "affinity photo*",
    "affinity designer*",
    "krita.exe",
    "gimp*",
    "darktable.exe",
    "rawtherapee.exe",
    "figma.exe",
    "blender.exe",
];

pub fn is_colour_app(exe: &str) -> bool {
    let e = exe.to_ascii_lowercase();
    COLOUR_APPS.iter().any(|a| match a.strip_suffix('*') {
        Some(prefix) => e.starts_with(prefix),
        None => e == *a,
    })
}

/// Night light's state blob (CloudStore): byte 18 is 0x15 while it is on.
pub fn night_light_on_blob(data: &[u8]) -> bool {
    data.get(18) == Some(&0x15)
}

pub fn night_light_on() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    let key = w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\CloudStore\\Store\\DefaultAccount\\Current\\default$windows.data.bluelightreduction.bluelightreductionstate\\windows.data.bluelightreduction.bluelightreductionstate"
    );
    let mut buf = [0u8; 256];
    let mut len = buf.len() as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("Data"), RRF_RT_REG_BINARY, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    r == ERROR_SUCCESS && night_light_on_blob(&buf[..len as usize])
}

thread_local! {
    /// Where the foreground hook reports colour apps (UI thread only).
    static HOOK_OUT: RefCell<Option<Sender>> = const { RefCell::new(None) };
}

/// File name of the process that owns `hwnd` (query-limited access only).
fn exe_of(hwnd: HWND) -> Option<String> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 520];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])).file_name().map(|f| f.to_string_lossy().into_owned())
    }
}

unsafe extern "system" fn on_foreground(_: HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    let Some(exe) = exe_of(hwnd).filter(|e| is_colour_app(e)) else { return };
    HOOK_OUT.with(|o| {
        if let Some(s) = o.borrow().as_ref() {
            s.send(Event::Custom("capture.colour_app", exe.into()));
        }
    });
}

/// The foreground hook; unhooked on drop. Create on the UI thread (it delivers through its message loop).
pub struct ForegroundHook(HWINEVENTHOOK);

impl ForegroundHook {
    pub fn new(out: Sender) -> Option<Self> {
        HOOK_OUT.with(|o| *o.borrow_mut() = Some(out));
        let h = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT) };
        (!h.is_invalid()).then_some(Self(h))
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWinEvent(self.0);
        }
        HOOK_OUT.with(|o| *o.borrow_mut() = None);
    }
}

// ---- media info ---------------------------------------------------------------------------------------

/// "1920 × 1080 · 3:24 · 182.4 MB" from whatever is known (0 = unknown).
pub fn describe(w: u32, h: u32, secs: f64, size: u64) -> String {
    let mut parts = Vec::new();
    if w > 0 && h > 0 {
        parts.push(format!("{w} × {h}"));
    }
    if secs >= 0.5 {
        let s = secs.round() as u64;
        parts.push(if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) });
    }
    parts.push(super::exports::human_size(size as f64));
    parts.join(" · ")
}

/// Reads resolution / length / size of `path` on a short-lived thread; replies `capture.media_info`
/// ({name, info}). Usable by any tab that receives dropped files.
pub fn media_info(path: PathBuf, out: Sender) {
    let _ = std::thread::Builder::new().name("capture.mediainfo".into()).spawn(move || {
        use windows::Storage::StorageFile;
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let read = || -> Result<String> {
            let f = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
            let size = f.GetBasicPropertiesAsync()?.join()?.Size()?;
            let p = f.Properties()?;
            if let Ok(v) = p.GetVideoPropertiesAsync().and_then(|a| a.join()) {
                let secs = v.Duration().map(|d| d.duration as f64 / 1e7).unwrap_or(0.0);
                if v.Width().unwrap_or(0) > 0 && secs > 0.0 {
                    return Ok(describe(v.Width()?, v.Height()?, secs, size));
                }
            }
            if let Ok(i) = p.GetImagePropertiesAsync().and_then(|a| a.join())
                && i.Width().unwrap_or(0) > 0
            {
                return Ok(describe(i.Width()?, i.Height()?, 0.0, size));
            }
            if let Ok(m) = p.GetMusicPropertiesAsync().and_then(|a| a.join()) {
                return Ok(describe(0, 0, m.Duration().map(|d| d.duration as f64 / 1e7).unwrap_or(0.0), size));
            }
            Ok(describe(0, 0, 0.0, size))
        };
        match read() {
            Ok(info) => {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                out.send(Event::Custom("capture.media_info", serde_json::json!({ "name": name, "info": info })));
            }
            Err(e) => crate::log_warn!("capture: media info for {}: {e}", path.display()),
        }
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_apps() {
        assert_eq!(rgb(COLORREF(0x00332211)), (0x11, 0x22, 0x33));
        assert_eq!(hex((255, 8, 0)), "#FF0800");
        assert!(is_colour_app("Photoshop.exe"));
        assert!(is_colour_app("gimp-2.10.exe"));
        assert!(is_colour_app("Affinity Photo 2.exe"));
        assert!(!is_colour_app("notepad.exe"));
        assert!(!is_colour_app("photoshopper.exe"));
    }

    #[test]
    fn night_light_blob() {
        let mut d = vec![0u8; 40];
        assert!(!night_light_on_blob(&d));
        d[18] = 0x15;
        assert!(night_light_on_blob(&d));
        d[18] = 0x13;
        assert!(!night_light_on_blob(&d));
        assert!(!night_light_on_blob(&[0x15; 5]));
    }

    #[test]
    fn media_description() {
        assert_eq!(describe(1920, 1080, 204.2, 182_400_000), "1920 × 1080 · 3:24 · 182.4 MB");
        assert_eq!(describe(0, 0, 3725.0, 5_000_000), "1:02:05 · 5.0 MB");
        assert_eq!(describe(4000, 3000, 0.0, 6_100_000), "4000 × 3000 · 6.1 MB");
    }
}
