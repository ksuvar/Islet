//! The WebView2 Runtime (Islet's settings window and web tab). Windows 11 ships it; on Windows 10 it may be
//! missing. Islet runs without it; this only offers Microsoft's Evergreen bootstrapper.

use std::time::Duration;
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Registry::*;
use windows::core::*;

const CLIENT: &str = r"Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
const BOOTSTRAPPER: &str = "https://go.microsoft.com/fwlink/p/?LinkId=2124703";

fn pv(root: HKEY, key: &str) -> bool {
    let k: Vec<u16> = key.encode_utf16().chain(Some(0)).collect();
    let mut buf = [0u16; 64];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(root, PCWSTR(k.as_ptr()), w!("pv"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    let v = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
    r.is_ok() && !v.is_empty() && v != "0.0.0.0"
}

/// Installed per machine (32- or 64-bit view) or per user.
pub fn installed() -> bool {
    pv(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\WOW6432Node\{CLIENT}")) || pv(HKEY_LOCAL_MACHINE, &format!(r"SOFTWARE\{CLIENT}")) || pv(HKEY_CURRENT_USER, &format!(r"Software\{CLIENT}"))
}

struct H(*mut core::ffi::c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}
fn h(p: *mut core::ffi::c_void) -> Result<H> {
    if p.is_null() { Err(Error::from_thread()) } else { Ok(H(p)) }
}

/// HTTPS GET (redirects followed), at most `max` bytes.
fn get(host: &str, path: &str, max: usize) -> Result<Vec<u8>> {
    unsafe {
        let s = h(WinHttpOpen(w!("Islet Setup"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 30_000);
        let c = h(WinHttpConnect(s.0, &HSTRING::from(host), 443, 0))?;
        let r = h(WinHttpOpenRequest(c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as _), &mut len, std::ptr::null_mut())?;
        if status != 200 {
            return Err(Error::new(windows::Win32::Foundation::E_FAIL, format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n)?;
            if n == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > max {
                return Err(Error::new(windows::Win32::Foundation::E_FAIL, "too large"));
            }
        }
    }
}

/// Downloads Microsoft's Evergreen bootstrapper and runs it silently (per user when not elevated).
/// Blocks; call it off the UI thread. True when the runtime is there afterwards.
pub fn install() -> bool {
    let (host, path) = BOOTSTRAPPER.trim_start_matches("https://").split_once('/').unwrap_or_default();
    let Ok(bytes) = get(host, &format!("/{path}"), 16 << 20) else { return false };
    // A file we write ourselves has no Mark-of-the-Web, so Windows does not check it when it runs: we do.
    if bytes.len() < 64 * 1024 || !bytes.starts_with(b"MZ") {
        return false;
    }
    let exe = std::env::temp_dir().join(format!("MicrosoftEdgeWebview2Setup-{}.exe", std::process::id()));
    if std::fs::write(&exe, &bytes).is_err() {
        return false;
    }
    if !signed_by(&exe, "Microsoft Corporation") {
        let _ = std::fs::remove_file(&exe);
        return false;
    }
    let _ = std::process::Command::new(&exe).args(["/silent", "/install"]).status();
    let _ = std::fs::remove_file(&exe);
    // The bootstrapper may return before the registry key is written.
    for _ in 0..20 {
        if installed() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// True when `file` has a valid Authenticode signature (chain trusted, not revoked) whose signer
/// certificate's display name is `signer`.
fn signed_by(file: &std::path::Path, signer: &str) -> bool {
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::Security::Cryptography::{CERT_NAME_SIMPLE_DISPLAY_TYPE, CertGetNameStringW};
    use windows::Win32::Security::WinTrust::*;
    let path = HSTRING::from(file.as_os_str());
    let mut fi = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(path.as_ptr()), hFile: HANDLE::default(), pgKnownSubject: std::ptr::null_mut() };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut fi },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        let ok = WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as _) == 0 && {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData);
            let sgnr = if prov.is_null() { std::ptr::null_mut() } else { WTHelperGetProvSignerFromChain(prov, 0, false, 0) };
            if sgnr.is_null() || (*sgnr).csCertChain == 0 || (*sgnr).pasCertChain.is_null() {
                false
            } else {
                let mut name = [0u16; 256];
                let n = CertGetNameStringW((*(*sgnr).pasCertChain).pCert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, None, Some(&mut name)) as usize;
                String::from_utf16_lossy(&name[..n.saturating_sub(1)]) == signer
            }
        };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(HWND::default(), &mut action, &mut data as *mut _ as _);
        ok
    }
}
