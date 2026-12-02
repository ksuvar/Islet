//! The FPS counter's one-time permission: real-time ETW sessions need admin rights or membership in the
//! built-in "Performance Log Users" group. When the user asks for it (Settings -> Gaming), Windows' own
//! `net.exe` adds the signed-in user to that group through a UAC prompt; nothing else runs elevated and
//! Islet itself never does. The group applies from the next sign-in.

use crate::event::{Event, Sender};
use windows::Win32::Foundation::*;
use windows::Win32::Security::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::*;

/// Event::Custom name; payload: true = added, false = cancelled or failed.
pub const RESULT: &str = "gaming.permission";

fn group_sid() -> Vec<u8> {
    let mut buf = vec![0u8; 68]; // SECURITY_MAX_SID_SIZE
    let mut n = buf.len() as u32;
    let ok = unsafe { CreateWellKnownSid(WinBuiltinPerfLoggingUsersSid, None, Some(PSID(buf.as_mut_ptr() as _)), &mut n) };
    if ok.is_err() {
        buf.clear();
    }
    buf
}

/// This process can start a trace session now (an elevated admin token, or the group is in the token).
pub fn allowed() -> bool {
    let mut sid = group_sid();
    let mut member = BOOL(0);
    let in_group = !sid.is_empty() && unsafe { CheckTokenMembership(None, PSID(sid.as_mut_ptr() as _), &mut member) }.is_ok() && member.as_bool();
    in_group || unsafe { IsUserAnAdmin() }.as_bool()
}

/// The group's local (translated) name, e.g. "Performance Log Users".
fn group_name() -> Option<String> {
    let mut sid = group_sid();
    if sid.is_empty() {
        return None;
    }
    let (mut name, mut dom) = ([0u16; 256], [0u16; 256]);
    let (mut n, mut d) = (name.len() as u32, dom.len() as u32);
    let mut used = SID_NAME_USE::default();
    unsafe { LookupAccountSidW(None, PSID(sid.as_mut_ptr() as _), Some(PWSTR(name.as_mut_ptr())), &mut n, Some(PWSTR(dom.as_mut_ptr())), &mut d, &mut used) }.ok()?;
    Some(String::from_utf16_lossy(&name[..n as usize]))
}

/// `net localgroup` arguments, `op` = "/add" or "/delete"; None when a name could break the quoting.
pub fn net_args(group: &str, domain: &str, user: &str, op: &str) -> Option<String> {
    let bad = |s: &str| s.is_empty() || s.contains(['"', '\0', '\r', '\n']);
    if bad(group) || bad(user) || domain.contains(['"', '\0', '\r', '\n']) {
        return None;
    }
    let who = if domain.is_empty() { user.to_string() } else { format!("{domain}\\{user}") };
    Some(format!("localgroup \"{group}\" \"{who}\" {op}"))
}

/// Written when Islet added the user to the group, so uninstall can take them out again (`undo`).
fn marker() -> std::path::PathBuf {
    crate::log::data_dir().join("perf-log-users.added")
}

/// Asks (UAC) to add the signed-in user to the group, on a short-lived thread; the answer arrives as
/// `Event::Custom(RESULT, bool)`.
pub fn request(out: Sender) {
    let spawned = std::thread::Builder::new().name("gaming-perm".into()).spawn(move || {
        let ok = run_net("/add");
        crate::log_info!("gaming: performance log users request: {ok}");
        if ok && let Err(e) = std::fs::write(marker(), b"") {
            crate::log_warn!("gaming: {}: {e}", marker().display());
        }
        out.send(Event::Custom(RESULT, serde_json::Value::Bool(ok)));
    });
    if let Err(e) = spawned {
        crate::log_warn!("gaming: permission thread not started: {e}");
    }
}

/// Uninstall: when Islet added the user to the group, asks (UAC) to remove them again. Blocks up to a
/// minute, so not on the UI thread. The marker goes either way: a "no" is not asked again.
pub fn undo() {
    if !marker().is_file() {
        return;
    }
    let ok = run_net("/delete");
    crate::log_info!("uninstall: performance log users removed: {ok}");
    let _ = std::fs::remove_file(marker());
}

fn run_net(op: &str) -> bool {
    let env = |k| std::env::var(k).unwrap_or_default();
    let Some(args) = group_name().and_then(|g| net_args(&g, &env("USERDOMAIN"), &env("USERNAME"), op)) else { return false };
    let mut sys = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut sys)) } as usize;
    if n == 0 || n >= sys.len() {
        return false;
    }
    let net = HSTRING::from(format!("{}\\net.exe", String::from_utf16_lossy(&sys[..n])));
    let args = HSTRING::from(args);
    unsafe {
        // ShellExecuteEx wants an STA on its thread.
        let co = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(net.as_ptr()),
            lpParameters: PCWSTR(args.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        let mut ok = false;
        // Fails with ERROR_CANCELLED when the user says no to the prompt.
        if ShellExecuteExW(&mut sei).is_ok() && !sei.hProcess.is_invalid() {
            let _ = WaitForSingleObject(sei.hProcess, 60_000);
            let mut code = 1u32;
            ok = GetExitCodeProcess(sei.hProcess, &mut code).is_ok() && code == 0;
            let _ = CloseHandle(sei.hProcess);
        }
        if co {
            CoUninitialize();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn net_arguments_are_quoted_and_checked() {
        assert_eq!(net_args("Performance Log Users", "PC", "Sam", "/add").as_deref(), Some("localgroup \"Performance Log Users\" \"PC\\Sam\" /add"));
        assert_eq!(net_args("Group", "", "Sam", "/delete").as_deref(), Some("localgroup \"Group\" \"Sam\" /delete"));
        assert_eq!(net_args("Group", "PC", "a\" /delete \"b", "/add"), None);
        assert_eq!(net_args("", "PC", "Sam", "/add"), None);
        assert_eq!(net_args("Group", "PC", "", "/add"), None);
    }
}
