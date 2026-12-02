//! What an approved phone can do to the PC (PC Deck): pointer and keyboard through `SendInput` (only while
//! the user drives it from the phone), app launching from the Start menu's shortcuts, lock / sleep /
//! shut down / restart, and reading the copied text (skipping password-manager copies).

use std::path::{Path, PathBuf};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Relative pointer move (pointer speed / acceleration apply, like a touchpad).
pub fn move_by(dx: i32, dy: i32) {
    send(&[mouse(dx.clamp(-2000, 2000), dy.clamp(-2000, 2000), 0, MOUSEEVENTF_MOVE)]);
}

/// Wheel in 1/120 notches: `dy` > 0 scrolls up, `dx` > 0 right.
pub fn scroll(dx: i32, dy: i32) {
    let mut v = Vec::new();
    if dy != 0 {
        v.push(mouse(0, 0, dy.clamp(-2400, 2400), MOUSEEVENTF_WHEEL));
    }
    if dx != 0 {
        v.push(mouse(0, 0, dx.clamp(-2400, 2400), MOUSEEVENTF_HWHEEL));
    }
    send(&v);
}

/// `button` = "l" | "r" | "m"; `how` = "click" | "down" | "up" | "double".
pub fn button(button: &str, how: &str) {
    let (down, up) = match button {
        "r" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        "m" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
        _ => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
    };
    let seq: &[MOUSE_EVENT_FLAGS] = match how {
        "down" => &[down],
        "up" => &[up],
        "double" => &[down, up, down, up],
        _ => &[down, up],
    };
    send(&seq.iter().map(|f| mouse(0, 0, 0, *f)).collect::<Vec<_>>());
}

/// Media / browser / volume keys: sent by virtual key (they have no dependable scan code).
fn vk_only(vk: u16) -> bool {
    (0xA6..=0xB7).contains(&vk)
}

/// One key event. Scan codes are sent (with the virtual key) so games reading raw scan codes see them too.
fn key(vk: u16, up: bool) -> INPUT {
    let sc = if vk_only(vk) { 0 } else { unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) } };
    let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
    if sc & 0xff00 == 0xe000 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: (sc & 0xff) as u16, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

/// Keys allowed from a phone: VK 0x08..=0xFE, every keyboard key and no mouse buttons. The Windows keys are
/// included, so an approved phone can send Win+L (the Deck's Lock button does).
fn allowed_vk(vk: u16) -> bool {
    (0x08..=0xFE).contains(&vk)
}

/// Presses `combo` together (modifiers first) and releases in reverse, e.g. [Alt, Tab].
pub fn combo(vks: &[u16]) {
    let vks: Vec<u16> = vks.iter().copied().filter(|v| allowed_vk(*v)).take(4).collect();
    let mut v: Vec<INPUT> = vks.iter().map(|k| key(*k, false)).collect();
    v.extend(vks.iter().rev().map(|k| key(*k, true)));
    send(&v);
}

/// Key down or up alone (held keys in game mode).
pub fn key_state(vk: u16, down: bool) {
    if allowed_vk(vk) {
        send(&[key(vk, !down)]);
    }
}

/// Types text as Unicode characters (any layout, any language). Newlines become Enter.
pub fn type_text(s: &str) {
    let mut v = Vec::new();
    for ch in s.chars().take(2000) {
        if ch == '\n' {
            v.push(key(VK_RETURN.0, false));
            v.push(key(VK_RETURN.0, true));
            continue;
        }
        if ch.is_control() {
            continue;
        }
        let mut b = [0u16; 2];
        for u in ch.encode_utf16(&mut b) {
            for up in [false, true] {
                let flags = KEYEVENTF_UNICODE | if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
                v.push(INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: *u, dwFlags: flags, time: 0, dwExtraInfo: 0 } } });
            }
        }
    }
    send(&v);
}

/// Lock, sleep, shutdown or restart. Called on the UI thread after the response went out.
pub fn power(what: &str) {
    use windows::Win32::System::Shutdown::*;
    unsafe {
        match what {
            "lock" => {
                let _ = LockWorkStation();
            }
            "sleep" => {
                windows::Win32::System::Power::SetSuspendState(0, 0, 0);
            }
            "shutdown" | "restart" => {
                enable_shutdown_privilege();
                let flags = if what == "restart" { EWX_REBOOT } else { EWX_SHUTDOWN | EWX_POWEROFF };
                if let Err(e) = ExitWindowsEx(flags, SHTDN_REASON_MAJOR_OTHER | SHTDN_REASON_FLAG_PLANNED) {
                    crate::log_warn!("phone: {what} failed: {e}");
                }
            }
            _ => {}
        }
    }
}

fn enable_shutdown_privilege() {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::*;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_err() {
            return;
        }
        let mut luid = LUID::default();
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut luid).is_ok() {
            let tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
            let _ = AdjustTokenPrivileges(tok, false, Some(&tp), 0, None, None);
        }
        let _ = CloseHandle(tok);
    }
}

/// Start menu shortcuts (all users + this user, two folder levels), by display name, without uninstallers
/// and duplicates. Phones see the names and launch by index.
pub fn apps() -> Vec<(String, PathBuf)> {
    use windows::Win32::UI::Shell::{FOLDERID_CommonPrograms, FOLDERID_Programs, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for id in [&FOLDERID_Programs, &FOLDERID_CommonPrograms] {
        let dir = unsafe {
            match SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
                Ok(p) => {
                    let s = p.to_string().unwrap_or_default();
                    windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
                    PathBuf::from(s)
                }
                Err(_) => continue,
            }
        };
        collect_links(&dir, 0, &mut out);
    }
    out.sort_by_key(|(n, _)| n.to_lowercase());
    out.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    out.truncate(400);
    out
}

fn collect_links(dir: &Path, depth: u32, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if depth < 2 {
                collect_links(&p, depth + 1, out);
            }
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk") || x.eq_ignore_ascii_case("url")) {
            let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            if !skip_app(&name) {
                out.push((name, p));
            }
        }
    }
}

/// Uninstallers, readmes and help links are not apps.
fn skip_app(name: &str) -> bool {
    let n = name.to_lowercase();
    n.is_empty() || ["uninstall", "readme", "read me", "help", "documentation", "release notes", "website"].iter().any(|w| n.contains(w))
}

/// Opens a shortcut (UI thread, so the shell launch has an STA).
pub fn launch(p: &Path) {
    crate::shell::open_path(p);
}

/// The text on the clipboard, unless the copying app marked it private (same rule as the clipboard tab).
pub fn copied_text() -> Option<String> {
    if crate::island::tabs::clipboard::sensitive() {
        return None;
    }
    let t = crate::gfx::controls::clipboard_text()?;
    let t: String = t.chars().take(20_000).collect();
    (!t.trim().is_empty()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_keys_and_apps() {
        assert!(allowed_vk(0x41) && allowed_vk(VK_RETURN.0) && allowed_vk(VK_MEDIA_PLAY_PAUSE.0));
        assert!(!allowed_vk(0x01) && !allowed_vk(0x02) && !allowed_vk(0x00) && !allowed_vk(0xFF));
        assert!(vk_only(VK_VOLUME_UP.0) && !vk_only(0x41));
        assert!(skip_app("Uninstall Foo") && skip_app("Foo Help") && !skip_app("Notepad"));
    }
}
