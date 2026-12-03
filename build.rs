//! Embeds islet.manifest (Common Controls v6) into every binary of the package, tests included, packs the
//! translation folders for `i18n/mod.rs` (every `src/i18n/<lang>/*.json`; a missing file in a language simply
//! falls back to English) and packs the settings page (`src/settings_ui/web`) for `settings_ui/mod.rs`.
//! Also links the app icon and version info (`tools/winres.rs`) and, when `ISLET_EMBED_STYLER` names a built
//! `islet_styler.dll`, embeds it for `services/styler_dll.rs` (the portable single exe).

use std::fmt::Write;
use std::path::Path;

#[path = "tools/winres.rs"]
mod winres;

fn main() {
    println!("cargo:rerun-if-changed=islet.manifest");
    let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{dir}\\islet.manifest");
    }
    i18n(&Path::new(&dir).join("src").join("i18n"));
    web(&Path::new(&dir).join("src").join("settings_ui").join("web"));
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let info = winres::Info { version: env!("CARGO_PKG_VERSION"), description: "Islet Desktop", original_filename: "islet.exe" };
    winres::embed(&Path::new(&dir).join("assets").join("islet.ico"), &info, &out_dir.join("islet.res"));
    styler(&out_dir);
}

/// Writes `$OUT_DIR/styler_embed.rs`: `EMBEDDED` = the DLL `ISLET_EMBED_STYLER` points at, or empty.
fn styler(out_dir: &Path) {
    println!("cargo:rerun-if-env-changed=ISLET_EMBED_STYLER");
    let src = match std::env::var_os("ISLET_EMBED_STYLER") {
        Some(p) => {
            let p = std::path::PathBuf::from(p);
            assert!(p.is_file(), "ISLET_EMBED_STYLER: {} is not a file", p.display());
            println!("cargo:rerun-if-changed={}", p.display());
            format!("include_bytes!({:?})", p.display().to_string())
        }
        None => "&[]".to_string(),
    };
    std::fs::write(out_dir.join("styler_embed.rs"), format!("pub const EMBEDDED: &[u8] = {src};
")).expect("write styler_embed.rs");
}

fn sorted(p: &Path) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(p).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Appends `<prefix><name>\0<contents>\0` for every file below `dir` (sub folders as `sub/name`).
fn collect(dir: &Path, prefix: &str, keep: &dyn Fn(&Path) -> bool, raw: &mut Vec<u8>) {
    for f in sorted(dir) {
        let name = f.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if f.is_dir() {
            collect(&f, &format!("{prefix}{name}/"), keep, raw);
        } else if keep(&f) {
            raw.extend_from_slice(format!("{prefix}{name}").as_bytes());
            raw.push(0);
            raw.extend_from_slice(&std::fs::read(&f).expect("read file to pack"));
            raw.push(0);
        }
    }
}

/// Writes `$OUT_DIR/settings_web.bin`: every file of the settings page, packed like a translation folder.
/// About 160 KB of HTML, CSS and JS that is only unpacked while the settings window is open.
fn web(root: &Path) {
    println!("cargo:rerun-if-changed=src/settings_ui/web");
    let mut raw = Vec::new();
    collect(root, "", &|_| true, &mut raw);
    // The logo for the About page, served as `islet.svg`.
    let logo = root.join("../../../assets/islet.svg");
    println!("cargo:rerun-if-changed={}", logo.display());
    collect_one(&logo, &mut raw);
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    std::fs::write(out_dir.join("settings_web.bin"), pack(&raw)).expect("write packed web");
}

/// Writes `$OUT_DIR/i18n_langs.rs`: `&[(folder, include_bytes!(<packed folder>)), ..]`. A packed folder is
/// `name\0json\0name\0json..`, compressed (see [`pack`]); `i18n::unpack` reverses it. Compressing the 21
/// languages takes about 800 KB off the exe; only English and the active language are ever unpacked.
fn i18n(root: &Path) {
    println!("cargo:rerun-if-changed=src/i18n");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    let mut out = String::from("&[\n");
    for lang in sorted(root) {
        let name = lang.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if !lang.is_dir() {
            continue;
        }
        let mut raw = Vec::new();
        for f in sorted(&lang).iter().filter(|f| f.is_file() && f.extension().is_some_and(|e| e == "json")) {
            collect_one(f, &mut raw);
        }
        let dst = out_dir.join(format!("i18n_{name}.bin"));
        std::fs::write(&dst, pack(&raw)).expect("write packed i18n");
        let _ = writeln!(out, "    ({name:?}, include_bytes!({:?})),", dst.display().to_string());
    }
    out.push(']');
    std::fs::write(out_dir.join("i18n_langs.rs"), out).expect("write i18n_langs.rs");
}

fn collect_one(f: &Path, raw: &mut Vec<u8>) {
    raw.extend_from_slice(f.file_name().and_then(|n| n.to_str()).unwrap_or_default().as_bytes());
    raw.push(0);
    raw.extend_from_slice(&std::fs::read(f).expect("read i18n file"));
    raw.push(0);
}

/// First byte 1 = Windows Compression API buffer (LZMS, `i18n::unpack` uses the same algorithm), 0 = stored
/// as is (compression unavailable on the build host).
fn pack(raw: &[u8]) -> Vec<u8> {
    #[cfg(windows)]
    {
        #[link(name = "cabinet", kind = "raw-dylib")]
        unsafe extern "system" {
            fn CreateCompressor(alg: u32, alloc: *const u8, h: *mut isize) -> i32;
            fn Compress(h: isize, src: *const u8, n: usize, dst: *mut u8, cap: usize, out: *mut usize) -> i32;
            fn CloseCompressor(h: isize) -> i32;
        }
        const LZMS: u32 = 5;
        let mut h = 0isize;
        if unsafe { CreateCompressor(LZMS, std::ptr::null(), &mut h) } != 0 {
            let mut buf = vec![0u8; raw.len() + 4096];
            let mut n = 0usize;
            let ok = unsafe { Compress(h, raw.as_ptr(), raw.len(), buf.as_mut_ptr(), buf.len(), &mut n) } != 0;
            unsafe { CloseCompressor(h) };
            if ok && n < raw.len() {
                buf.truncate(n);
                buf.insert(0, 1);
                return buf;
            }
        }
    }
    [&[0u8][..], raw].concat()
}
