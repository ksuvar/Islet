//! Where `islet_styler.dll` comes from. An installed Islet has it next to islet.exe and uses that copy. The
//! portable single exe carries it inside (build.rs, `ISLET_EMBED_STYLER`): the first time panel styling attaches
//! it is written to `%LOCALAPPDATA%\Islet\bin\islet_styler-<sha256 prefix>.dll`, and the file's SHA-256 is
//! checked against the embedded bytes before it is used. Copies with another hash are removed. When the exe
//! carries the DLL, a file next to it is used only if its SHA-256 matches the embedded bytes (a portable exe in
//! Downloads must not load whatever DLL happens to sit beside it).

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/styler_embed.rs"));

const PREFIX: &str = "islet_styler-";

fn next_to_exe() -> Option<PathBuf> {
    std::env::current_exe().ok().map(|e| e.with_file_name("islet_styler.dll")).filter(|p| p.is_file())
}

/// `%LOCALAPPDATA%\Islet\bin`, where the embedded DLL is extracted (uninstall removes it).
pub fn extract_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|p| PathBuf::from(p).join("Islet").join("bin"))
}

/// A styler DLL exists (next to the exe or embedded); nothing is written.
pub fn present() -> bool {
    !EMBEDDED.is_empty() || next_to_exe().is_some()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn file_name(hash: &str) -> String {
    format!("{PREFIX}{}.dll", &hash[..16])
}

/// An extracted copy (or a half-written temp file) that is not `keep`.
fn stale(name: &str, keep: &str) -> bool {
    name.starts_with(PREFIX) && (name.ends_with(".dll") || name.ends_with(".tmp")) && name != keep
}

/// The DLL to attach: the copy next to the exe (verified when one is embedded), else the embedded one
/// extracted and verified.
pub fn path() -> Result<PathBuf, String> {
    if EMBEDDED.is_empty() {
        return next_to_exe().ok_or_else(|| "islet_styler.dll is missing".into());
    }
    let hash = sha256_hex(EMBEDDED);
    if let Some(p) = next_to_exe() {
        if std::fs::read(&p).is_ok_and(|b| sha256_hex(&b) == hash) {
            return Ok(p);
        }
        crate::log_warn!("styler: {} does not match the embedded DLL; using the embedded one", p.display());
    }
    let dir = extract_dir().ok_or("LOCALAPPDATA is not set")?;
    let name = file_name(&hash);
    let file = dir.join(&name);
    let verified = |f: &Path| std::fs::read(f).is_ok_and(|b| sha256_hex(&b) == hash);
    if !verified(&file) {
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, EMBEDDED).and_then(|_| std::fs::rename(&tmp, &file)).map_err(|e| format!("{}: {e}", file.display()))?;
        if !verified(&file) {
            return Err(format!("{} does not match the embedded DLL", file.display()));
        }
    }
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        if stale(&e.file_name().to_string_lossy(), &name) {
            // A copy the shell still has loaded cannot be deleted; the next start tries again.
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let h = sha256_hex(b"abc");
        assert_eq!(h, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let keep = file_name(&h);
        assert_eq!(keep, "islet_styler-ba7816bf8f01cfea.dll");
        assert!(!stale(&keep, &keep));
        assert!(stale("islet_styler-0123456789abcdef.dll", &keep));
        assert!(stale("islet_styler-ba7816bf8f01cfea.tmp", &keep));
        assert!(!stale("islet_styler.dll", &keep));
        assert!(!stale("other.dll", &keep));
        assert!(!stale("islet_styler-0123.txt", &keep));
    }
}
