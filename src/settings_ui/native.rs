//! Native helpers the settings page asks for with `{op:"action", name:"settings_ui.*" | "about.*", id}`:
//! display list, running apps (app picker), file / folder dialogs, live footprint, log export, Windows
//! build and text scale. Everything here runs only while the settings window is open, on request.

use serde_json::{Value, json};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Displays as `{device, w, h, primary}` (pixels), in Windows' enumeration order.
pub fn monitors() -> Value {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<Value>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
            let r = mi.monitorInfo.rcMonitor;
            let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
            out.push(json!({
                "device": String::from_utf16_lossy(&mi.szDevice[..n]),
                "w": r.right - r.left,
                "h": r.bottom - r.top,
                "primary": mi.monitorInfo.dwFlags & 1 != 0,
            }));
        }
        TRUE
    }
    let mut out: Vec<Value> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut out as *mut _ as isize));
    }
    out.into()
}

/// Full path of a process image (PROCESS_QUERY_LIMITED_INFORMATION only: never opens a process further).
fn image_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// Apps with a visible top-level window right now: `{exe, path, title}`, one per executable, sorted.
pub fn running_apps() -> Value {
    unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<(u32, String)>) };
        unsafe {
            let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
            if IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).is_err() && !ex.contains(WS_EX_TOOLWINDOW) {
                let mut cloaked = 0u32;
                let _ = windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(h, windows::Win32::Graphics::Dwm::DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
                let mut t = [0u16; 256];
                let n = GetWindowTextW(h, &mut t);
                if cloaked == 0 && n > 0 {
                    let mut pid = 0;
                    GetWindowThreadProcessId(h, Some(&mut pid));
                    out.push((pid, String::from_utf16_lossy(&t[..n as usize])));
                }
            }
        }
        TRUE
    }
    let mut wins: Vec<(u32, String)> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut wins as *mut _ as isize));
    }
    let me = std::process::id();
    let mut seen = std::collections::HashSet::new();
    let mut apps: Vec<(String, String, String)> = Vec::new();
    for (pid, title) in wins {
        if pid == me {
            continue;
        }
        let Some(path) = image_path(pid) else { continue };
        let exe = path.rsplit('\\').next().unwrap_or(&path).to_string();
        if seen.insert(exe.to_lowercase()) {
            apps.push((exe, path, title));
        }
    }
    apps.sort_by_key(|a| a.0.to_lowercase());
    apps.into_iter().map(|(exe, path, title)| json!({"exe": exe, "path": path, "title": title})).collect::<Vec<_>>().into()
}

/// Modal Windows file / folder picker owned by the settings window; `kind` = "folder" | "exe" | "video" |
/// "ics" | "file". `None` when cancelled. Runs on `dialog_thread`'s STA thread, never on the UI thread.
pub fn pick(owner: Option<HWND>, kind: &str) -> Option<String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::*;
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut opts = dlg.GetOptions().ok()? | FOS_FORCEFILESYSTEM;
        if kind == "folder" {
            opts |= FOS_PICKFOLDERS;
        }
        dlg.SetOptions(opts).ok()?;
        let spec = match kind {
            "exe" => Some(w!("*.exe;*.lnk;*.url")),
            "video" => Some(w!("*.mp4;*.mkv;*.webm;*.mov;*.wmv;*.avi;*.m4v")),
            "ics" => Some(w!("*.ics")),
            _ => None,
        };
        if let Some(s) = spec {
            let _ = dlg.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: s, pszSpec: s }, COMDLG_FILTERSPEC { pszName: w!("*.*"), pszSpec: w!("*.*") }]);
        }
        dlg.Show(owner).ok()?;
        let p = dlg.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn ft(f: FILETIME) -> u64 {
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

thread_local! {
    /// (wall clock, process CPU time) of the previous footprint sample, 100 ns units.
    static LAST: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

/// CPU percent of the whole machine from two samples (100 ns units); 0 when there is no interval.
pub fn cpu_percent(prev: (u64, u64), now: (u64, u64), cpus: u32) -> f64 {
    let wall = now.0.saturating_sub(prev.0);
    if prev.0 == 0 || wall == 0 {
        return 0.0;
    }
    now.1.saturating_sub(prev.1) as f64 / wall as f64 / cpus.max(1) as f64 * 100.0
}

/// This process only (WebView2 runs in its own processes): `{mb, cpu, threads}`. `mb` = private working
/// set (Task Manager's "Memory"), `cpu` = percent of the machine since the previous call.
pub fn footprint() -> Value {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2};
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    unsafe {
        let me = GetCurrentProcess();
        let mut m = PROCESS_MEMORY_COUNTERS_EX2 { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32, ..Default::default() };
        let bytes = if GetProcessMemoryInfo(me, &mut m as *mut _ as *mut PROCESS_MEMORY_COUNTERS, m.cb).is_ok() {
            if m.PrivateWorkingSetSize > 0 { m.PrivateWorkingSetSize } else { m.WorkingSetSize }
        } else {
            0
        };
        let (mut c, mut e, mut k, mut u) = Default::default();
        let _ = GetProcessTimes(me, &mut c, &mut e, &mut k, &mut u);
        let now = (ft(GetSystemTimeAsFileTime()), ft(k) + ft(u));
        let cpu = cpu_percent(LAST.replace(now), now, GetActiveProcessorCount(0xffff));
        json!({ "mb": (bytes as f64 / 1048576.0 * 10.0).round() / 10.0, "cpu": (cpu * 10.0).round() / 10.0 })
    }
}

/// Copies the log (and the previous one, if rotated) to the Desktop; returns the new file's path.
pub fn export_log() -> std::result::Result<String, String> {
    use windows::Win32::UI::Shell::{FOLDERID_Desktop, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let desk = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None).map_err(|e| e.to_string())?;
        let s = p.to_string().map_err(|e| e.to_string());
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
        s?
    };
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let name = format!("islet-log-{:04}{:02}{:02}-{:02}{:02}{:02}.txt", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let dest = std::path::Path::new(&desk).join(name);
    let log = crate::log::path();
    let mut text = std::fs::read(log.with_extension("log.1")).unwrap_or_default();
    text.extend(std::fs::read(&log).map_err(|e| e.to_string())?);
    std::fs::write(&dest, text).map_err(|e| e.to_string())?;
    Ok(dest.display().to_string())
}

fn reg_dword(root: HKEY, key: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 4u32;
    let r = unsafe { RegGetValueW(root, key, value, RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) };
    (r == ERROR_SUCCESS).then_some(v)
}

/// Windows build number (22000+ = Windows 11); 0 when unknown.
pub fn os_build() -> u32 {
    let mut buf = [0u16; 16];
    let mut n = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"), w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut n))
    };
    if r != ERROR_SUCCESS {
        return 0;
    }
    String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]).trim().parse().unwrap_or(0)
}

/// Windows' "Text size" (Accessibility) in percent, 100..225.
pub fn text_scale() -> u32 {
    reg_dword(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Accessibility"), w!("TextScaleFactor")).unwrap_or(100).clamp(100, 225)
}

/// Opens a Windows Settings page; only `ms-settings:` links are allowed from the page.
pub fn open_settings_uri(uri: &str) -> bool {
    let ok = uri.starts_with("ms-settings:") && uri.len() < 80 && uri[12..].chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
    if ok {
        unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(None, w!("open"), &HSTRING::from(uri), None, None, SW_SHOWNORMAL);
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_percent_math() {
        assert_eq!(cpu_percent((0, 0), (10, 10), 4), 0.0, "first sample has no interval");
        // 1 s wall, 0.5 s CPU on 2 cores = 25 %.
        assert!((cpu_percent((10_000_000, 0), (20_000_000, 5_000_000), 2) - 25.0).abs() < 1e-9);
        assert_eq!(cpu_percent((5, 5), (5, 9), 1), 0.0);
    }

    #[test]
    fn only_settings_links_open() {
        // Rejections never reach ShellExecute.
        assert!(!open_settings_uri("https://example.com"));
        assert!(!open_settings_uri("ms-settings:x&calc"));
        assert!(!open_settings_uri("file:///c:/windows"));
    }
}
