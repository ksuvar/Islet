//! A tiny blocking HTTPS GET over WinHTTP for widget data (calendar feeds). Call it on a short-lived thread.

use windows::Win32::Networking::WinHttp::*;
use windows::core::*;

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

/// GETs `url` (http/https, redirects followed) and returns the body, at most `max` bytes.
pub fn get(url: &str, max: usize) -> Result<Vec<u8>> {
    let wurl: Vec<u16> = url.encode_utf16().collect();
    let mut host = [0u16; 256];
    let mut path = vec![0u16; 4096];
    let mut uc = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wurl, 0, &mut uc)?;
        let secure = uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;
        let host = HSTRING::from_wide(&host[..uc.dwHostNameLength as usize]);
        // The path component includes the query when no separate extra-info buffer is given.
        let path = HSTRING::from_wide(&path[..uc.dwUrlPathLength as usize]);
        let session = h(WinHttpOpen(w!("Islet"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000);
        let conn = h(WinHttpConnect(session.0, &host, uc.nPort, 0))?;
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let req = h(WinHttpOpenRequest(conn.0, w!("GET"), &path, PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as _), &mut len, std::ptr::null_mut())?;
        if status != 200 {
            return Err(Error::new(windows::Win32::Foundation::E_FAIL, format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n)?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > max {
                return Err(Error::new(windows::Win32::Foundation::E_FAIL, "response too large"));
            }
        }
        Ok(body)
    }
}

/// An ICS source as typed in settings: `webcal://` and `http(s)://` are fetched, anything else is a file path.
pub fn fetch_text(src: &str, max: usize) -> std::result::Result<String, String> {
    let src = src.trim();
    let bytes = if let Some(rest) = src.strip_prefix("webcal://") {
        get(&format!("https://{rest}"), max).map_err(|e| e.message())?
    } else if src.starts_with("http://") || src.starts_with("https://") {
        get(src, max).map_err(|e| e.message())?
    } else {
        let p = std::path::Path::new(src.trim_matches('"'));
        if std::fs::metadata(p).map(|m| m.len() as usize > max).unwrap_or(false) {
            return Err("file too large".into());
        }
        std::fs::read(p).map_err(|e| e.to_string())?
    };
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
