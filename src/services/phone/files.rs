//! Files between the PC and phones. Phones never name a PC path: downloads pick an entry of the shared list
//! by index (through a one-time ticket), uploads give only a file *name*, which is reduced to a safe plain
//! name and saved under `Downloads\Islet` without overwriting anything.

use std::path::{Path, PathBuf};

/// Windows device names that cannot be file names, with or without an extension.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6",
    "LPT7", "LPT8", "LPT9", "CONIN$", "CONOUT$",
];

/// A plain, harmless file name from whatever a phone sent: no directories, no drive / stream colons, no
/// control or reserved characters, no leading dots or trailing dots/spaces, no device names, at most 120
/// chars. Empty results become `fallback`.
pub fn safe_name(raw: &str, fallback: &str) -> String {
    // Only the last path component counts, whichever separator the phone used.
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut s: String = base.chars().filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')).collect();
    s = s.trim_start_matches(['.', ' ']).trim_end_matches(['.', ' ']).to_string();
    if s.chars().count() > 120 {
        // Keep the extension when shortening.
        let (stem, ext) = match s.rfind('.') {
            Some(i) if s.len() - i <= 10 => (s[..i].to_string(), s[i..].to_string()),
            _ => (s.clone(), String::new()),
        };
        s = stem.chars().take(120 - ext.chars().count()).collect::<String>() + &ext;
    }
    let stem = s.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    if s.is_empty() || RESERVED.contains(&stem.as_str()) {
        return if s.is_empty() { fallback.to_string() } else { format!("_{s}") };
    }
    s
}

/// `dir\name`, or `dir\stem (2).ext`, `(3)`... when taken. `exists` is injectable for tests.
pub fn unique_in(dir: &Path, name: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let first = dir.join(name);
    if !exists(&first) {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..10_000).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !exists(p)).unwrap_or_else(|| dir.join(format!("{stem} ({}){ext}", crate::services::phone::auth::short_id())))
}

/// `Downloads\Islet` (created on first use).
pub fn inbox() -> std::io::Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let downloads = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).map_err(std::io::Error::other)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        PathBuf::from(s)
    };
    if downloads.as_os_str().is_empty() {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    let dir = downloads.join("Islet");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Saves bytes a phone uploaded as a new file in the inbox (never overwrites). Returns its path.
pub fn save_upload(name: &str, data: &[u8]) -> std::io::Result<PathBuf> {
    let dir = inbox()?;
    let name = safe_name(name, "upload");
    // create_new: a file that appeared between the check and the write is never replaced.
    for _ in 0..3 {
        let p = unique_in(&dir, &name, |p| p.exists());
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
            Ok(mut f) => {
                use std::io::Write;
                if let Err(e) = f.write_all(data).and_then(|_| f.sync_all()) {
                    drop(f);
                    let _ = std::fs::remove_file(&p);
                    return Err(e);
                }
                return Ok(p);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

/// Percent-decodes a query value (`+` = space). Invalid UTF-8 is replaced.
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Content type for a download, from the extension.
pub fn mime(p: &Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_escape_or_misbehave() {
        assert_eq!(safe_name("photo.jpg", "x"), "photo.jpg");
        assert_eq!(safe_name("../../Windows/System32/evil.dll", "x"), "evil.dll");
        assert_eq!(safe_name("..\\..\\boot.ini", "x"), "boot.ini");
        assert_eq!(safe_name("C:\\Users\\a\\x.txt", "x"), "x.txt");
        assert_eq!(safe_name("C:x.txt", "x"), "Cx.txt");
        assert_eq!(safe_name("file.txt:stream", "x"), "file.txtstream");
        assert_eq!(safe_name("..", "x"), "x");
        assert_eq!(safe_name("...hidden", "x"), "hidden");
        assert_eq!(safe_name("trail. . ", "x"), "trail");
        assert_eq!(safe_name("", "upload"), "upload");
        assert_eq!(safe_name("/", "upload"), "upload");
        assert_eq!(safe_name("a\u{0}b\nc", "x"), "abc");
        assert_eq!(safe_name("CON", "x"), "_CON");
        assert_eq!(safe_name("nul.txt", "x"), "_nul.txt");
        assert_eq!(safe_name("com1 .log", "x"), "_com1 .log");
        assert_eq!(safe_name("console.txt", "x"), "console.txt");
        assert_eq!(safe_name("a<b>c|d?e*f\"g", "x"), "abcdefg");
        let long = format!("{}.jpeg", "n".repeat(300));
        let s = safe_name(&long, "x");
        assert_eq!(s.chars().count(), 120);
        assert!(s.ends_with(".jpeg"));
        assert_eq!(safe_name("Fotoğraf 1.heic", "x"), "Fotoğraf 1.heic");
    }

    #[test]
    fn unique_names_never_collide() {
        let dir = Path::new("D:\\in");
        let taken = [dir.join("a.txt"), dir.join("a (2).txt"), dir.join("noext")];
        let exists = |p: &Path| taken.iter().any(|t| t == p);
        assert_eq!(unique_in(dir, "b.txt", exists), dir.join("b.txt"));
        assert_eq!(unique_in(dir, "a.txt", exists), dir.join("a (3).txt"));
        assert_eq!(unique_in(dir, "noext", exists), dir.join("noext (2)"));
    }

    #[test]
    fn decodes_queries() {
        assert_eq!(url_decode("a%20b+c"), "a b c");
        assert_eq!(url_decode("%C4%9F"), "ğ");
        assert_eq!(url_decode("%2e%2e%2f"), "../");
        assert_eq!(url_decode("bad%zz%"), "bad%zz%");
        assert_eq!(url_decode("%4"), "%4");
        // Decoding comes before `safe_name`, so encoded traversal is still reduced to a plain name.
        assert_eq!(safe_name(&url_decode("..%2F..%2Fx.exe"), "u"), "x.exe");
    }
}
