//! Tiny blocking HTTP(S) GET over WinHTTP for the network widgets. Call it only on a job thread
//! (`kit::Job`), never on the UI thread. Every request opens and closes its own session: nothing stays
//! resident between refreshes. Successful bodies can be cached in memory for a while (`get_cached`), so
//! two instances of a widget (island + desktop) share one download.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Networking::WinHttp::*;
use windows::core::{HSTRING, PCWSTR, w};

/// Largest body we read; feeds and quotes are a few KB.
const MAX_BODY: usize = 2 << 20;

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
    /// Time to the response headers.
    pub ms: u32,
}

/// (https, host, port, path+query) of an `http(s)://` URL; `None` for anything else.
pub fn split(url: &str) -> Option<(bool, &str, u16, &str)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://")?)
    };
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if auth.contains(['@', '?', '#']) {
        return None; // no credentials in URLs; a query needs a path
    }
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) => (h, p.parse().ok()?),
        None => (auth, if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return None;
    }
    Some((secure, host, port, path))
}

/// Percent-encodes a query value (UTF-8, RFC 3986 unreserved kept).
pub fn enc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// Closes a WinHTTP handle on drop.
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

fn nonnull(p: *mut core::ffi::c_void) -> Result<H, String> {
    if p.is_null() { Err(windows::core::Error::from_thread().message()) } else { Ok(H(p)) }
}

/// One GET (`head` = only status and timing, body skipped). Redirects are followed by WinHTTP.
pub fn get(url: &str, head: bool) -> Result<Reply, String> {
    let (secure, host, port, path) = split(url).ok_or("bad url")?;
    let t0 = Instant::now();
    unsafe {
        let s = nonnull(WinHttpOpen(w!("Islet/0.1"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        let _ = WinHttpSetTimeouts(s.0, 5000, 5000, 5000, 10000);
        let flags = 3u32.to_ne_bytes(); // WINHTTP_DECOMPRESSION_FLAG_ALL (gzip + deflate)
        let _ = WinHttpSetOption(Some(s.0), WINHTTP_OPTION_DECOMPRESSION, Some(&flags));
        let c = nonnull(WinHttpConnect(s.0, &HSTRING::from(host), port, 0))?;
        let verb = if head { w!("HEAD") } else { w!("GET") };
        let f = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let r = nonnull(WinHttpOpenRequest(c.0, verb, &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), f))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0).map_err(|e| e.message())?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut()).map_err(|e| e.message())?;
        let ms = t0.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let (mut code, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut code as *mut u32 as _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| e.message())?;
        let mut body = Vec::new();
        if !head {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let mut n = 0u32;
                WinHttpReadData(r.0, buf.as_mut_ptr() as _, buf.len() as u32, &mut n).map_err(|e| e.message())?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n as usize]);
                if body.len() > MAX_BODY {
                    return Err("response too large".into());
                }
            }
        }
        Ok(Reply { status: code as u16, body, ms })
    }
}

static CACHE: Mutex<Option<HashMap<String, (Instant, std::sync::Arc<Vec<u8>>)>>> = Mutex::new(None);

/// GET with a 2xx body cached for `ttl` (shared by every widget instance). Non-2xx is an error.
pub fn get_cached(url: &str, ttl: Duration) -> Result<std::sync::Arc<Vec<u8>>, String> {
    {
        let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let m = g.get_or_insert_with(HashMap::new);
        m.retain(|_, (t, _)| t.elapsed() < Duration::from_secs(3600));
        if let Some((t, b)) = m.get(url)
            && t.elapsed() < ttl
        {
            return Ok(b.clone());
        }
    }
    let r = get(url, false)?;
    if !(200..300).contains(&r.status) {
        return Err(format!("HTTP {}", r.status));
    }
    let body = std::sync::Arc::new(r.body);
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(url.to_string(), (Instant::now(), body.clone()));
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_urls() {
        assert_eq!(split("https://api.example.com/v1/x?a=1"), Some((true, "api.example.com", 443, "/v1/x?a=1")));
        assert_eq!(split("http://host:8080"), Some((false, "host", 8080, "/")));
        assert_eq!(split("https://host?q=1"), None);
        assert_eq!(split("ftp://host/"), None);
        assert_eq!(split("https://user:pw@host/"), None);
        assert_eq!(split("https:///x"), None);
    }

    #[test]
    fn encodes_query_values() {
        assert_eq!(enc("São Paulo"), "S%C3%A3o%20Paulo");
        assert_eq!(enc("a-b_c.d~"), "a-b_c.d~");
        assert_eq!(enc("x&y=z"), "x%26y%3Dz");
    }
}
