//! Web tab extensions (`panels.web_extensions`): an unpacked extension folder, or a Chrome Web Store id.
//! A store id is fetched once (WinHTTP, on a short-lived thread) as a CRX package, its header is stripped
//! and the zip inside is unpacked with Windows' own `tar.exe` into `%APPDATA%\Islet\WebTab\extensions\<id>`.

use std::path::{Path, PathBuf};

#[derive(Debug, PartialEq)]
pub enum Ext {
    Store(String),
    Folder(PathBuf),
}

/// Store ids are 32 letters a..p.
pub fn is_store_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

pub fn parse(entry: &str) -> Option<Ext> {
    let e = entry.trim().trim_matches('"');
    if e.is_empty() {
        return None;
    }
    // A store URL ends with the id.
    let last = e.trim_end_matches('/').rsplit('/').next().unwrap_or(e).split(['?', '#']).next().unwrap_or_default();
    if is_store_id(last) && (e == last || e.contains("chromewebstore.google.com") || e.contains("chrome.google.com")) {
        return Some(Ext::Store(last.to_string()));
    }
    let p = PathBuf::from(e);
    p.is_absolute().then_some(Ext::Folder(p))
}

pub fn root() -> PathBuf {
    crate::log::data_dir().join("WebTab")
}

pub fn store_dir(id: &str) -> PathBuf {
    root().join("extensions").join(id)
}

/// The folder to load, if it is ready.
pub fn ready(e: &Ext) -> Option<PathBuf> {
    let dir = match e {
        Ext::Store(id) => store_dir(id),
        Ext::Folder(p) => p.clone(),
    };
    dir.join("manifest.json").is_file().then_some(dir)
}

/// The zip inside a CRX (v2 or v3) package.
pub fn crx_zip(b: &[u8]) -> Option<&[u8]> {
    let u32_at = |i: usize| b.get(i..i + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize);
    if b.get(..4)? != b"Cr24" {
        return None;
    }
    let start = match u32_at(4)? {
        3 => 12usize.checked_add(u32_at(8)?)?,
        2 => 16usize.checked_add(u32_at(8)?)?.checked_add(u32_at(12)?)?,
        _ => return None,
    };
    let zip = b.get(start..)?;
    zip.starts_with(b"PK\x03\x04").then_some(zip)
}

/// Downloads and unpacks store extension `id` (blocking; call on a worker thread).
pub fn fetch(id: &str) -> Result<PathBuf, String> {
    if !is_store_id(id) {
        return Err("bad id".into());
    }
    let path = format!("/service/update2/crx?response=redirect&prodversion=130.0&acceptformat=crx3&x=id%3D{id}%26installsource%3Dondemand%26uc");
    let body = get("clients2.google.com", &path).map_err(|e| e.to_string())?;
    let zip = crx_zip(&body).ok_or("not a CRX package")?;
    let dir = store_dir(id);
    let parent = dir.parent().ok_or("no folder")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let tmp = parent.join(format!("{id}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let zip_path = parent.join(format!("{id}.zip"));
    std::fs::write(&zip_path, zip).map_err(|e| e.to_string())?;
    let ok = untar(&zip_path, &tmp);
    let _ = std::fs::remove_file(&zip_path);
    if !ok || !tmp.join("manifest.json").is_file() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("unpacking failed".into());
    }
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::rename(&tmp, &dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// System32 `tar.exe` (bsdtar, Windows 10 1803+). Without `-P` it refuses absolute paths and `..` entries,
/// so a package cannot write outside `to`.
fn untar(zip: &Path, to: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    let sys = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    std::process::Command::new(sys.join("System32").join("tar.exe"))
        .arg("-xf")
        .arg(zip)
        .arg("-C")
        .arg(to)
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// HTTPS GET (WinHTTP follows the store's redirect to the download host), at most 64 MB.
fn get(host: &str, path: &str) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR, w};
    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
    let ok = |p: *mut core::ffi::c_void| if p.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(H(p)) };
    const MAX: usize = 64 << 20;
    unsafe {
        let session = ok(WinHttpOpen(w!("Islet"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 30_000)?;
        let conn = ok(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let req = ok(WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as _), &mut len, std::ptr::null_mut())?;
        if status != 200 {
            return Err(E_FAIL.into());
        }
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail)?;
            if avail == 0 {
                break;
            }
            let at = body.len();
            if at + avail as usize > MAX {
                return Err(E_FAIL.into());
            }
            body.resize(at + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(req.0, body[at..].as_mut_ptr() as _, avail, &mut read)?;
            body.truncate(at + read as usize);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries() {
        let id = "cjpalhdlnbpafiamejdnhcphjbkeiagm";
        assert_eq!(parse(id), Some(Ext::Store(id.into())));
        assert_eq!(parse(&format!("https://chromewebstore.google.com/detail/ublock-origin/{id}")), Some(Ext::Store(id.into())));
        assert_eq!(parse(r"C:\ext\mine"), Some(Ext::Folder(PathBuf::from(r"C:\ext\mine"))));
        assert_eq!(parse("relative\\folder"), None);
        assert_eq!(parse("  "), None);
        assert!(!is_store_id("cjpalhdlnbpafiamejdnhcphjbkeiagz"));
        assert!(!is_store_id("../../../../../../../../../../.."));
    }

    #[test]
    fn strips_crx_headers() {
        let zip = b"PK\x03\x04rest";
        let mut v3 = b"Cr24".to_vec();
        v3.extend(3u32.to_le_bytes());
        v3.extend(5u32.to_le_bytes());
        v3.extend(b"hdr!!");
        v3.extend(zip);
        assert_eq!(crx_zip(&v3), Some(&zip[..]));
        let mut v2 = b"Cr24".to_vec();
        v2.extend(2u32.to_le_bytes());
        v2.extend(2u32.to_le_bytes());
        v2.extend(1u32.to_le_bytes());
        v2.extend(b"kks");
        v2.extend(zip);
        assert_eq!(crx_zip(&v2), Some(&zip[..]));
        // Truncated, oversized and foreign inputs are refused.
        assert_eq!(crx_zip(&v3[..10]), None);
        let mut huge = b"Cr24".to_vec();
        huge.extend(3u32.to_le_bytes());
        huge.extend(u32::MAX.to_le_bytes());
        assert_eq!(crx_zip(&huge), None);
        assert_eq!(crx_zip(b"PK\x03\x04"), None);
    }
}
