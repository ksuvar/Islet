//! Embeds setup.manifest, takes the app version from the root Cargo.toml and points `payload.rs` at the
//! files to install: `$ISLET_PAYLOAD_DIR/islet.exe` and `islet_styler.dll` (set by tools/build.ps1). Without
//! the variable both are empty and the setup refuses to install (cargo check / cargo test still work).
//! Also links the app icon and version info (`tools/winres.rs`); `ui.rs` loads icon 1 for its window.

use std::path::{Path, PathBuf};

#[path = "../tools/winres.rs"]
mod winres;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    println!("cargo:rerun-if-changed=setup.manifest");
    println!("cargo:rerun-if-changed=../Cargo.toml");
    println!("cargo:rerun-if-changed=../LICENSE");
    println!("cargo:rerun-if-env-changed=ISLET_PAYLOAD_DIR");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", dir.join("setup.manifest").display());
    }
    let root = std::fs::read_to_string(dir.join("../Cargo.toml")).expect("read ../Cargo.toml");
    let ver = version(&root).expect("no version in ../Cargo.toml");
    println!("cargo:rustc-env=ISLET_VERSION={ver}");

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    // The name tools/build.ps1 publishes (dist\IsletSetup-<v>.exe).
    let file_name = format!("IsletSetup-{ver}.exe");
    let info = winres::Info { version: &ver, description: "Islet Desktop Setup", original_filename: &file_name };
    winres::embed(&dir.join("../assets/islet.ico"), &info, &out.join("setup.res"));
    let payload = std::env::var_os("ISLET_PAYLOAD_DIR").map(PathBuf::from);
    let file = |name: &str| -> PathBuf {
        match &payload {
            Some(p) => {
                let f = p.join(name);
                assert!(f.is_file(), "ISLET_PAYLOAD_DIR has no {name}");
                println!("cargo:rerun-if-changed={}", f.display());
                f
            }
            None => {
                let f = out.join(name);
                std::fs::write(&f, b"").expect("write empty payload");
                f
            }
        }
    };
    let (exe, dll) = (file("islet.exe"), file("islet_styler.dll"));
    let lit = |p: &Path| format!("include_bytes!({:?})", p.display().to_string());
    let src = format!("pub const EXE: &[u8] = {};\npub const DLL: &[u8] = {};\n", lit(&exe), lit(&dll));
    std::fs::write(out.join("payload.rs"), src).expect("write payload.rs");
}

/// `version = "x"` of the `[package]` table.
fn version(toml: &str) -> Option<String> {
    let pkg = toml.split("[package]").nth(1)?;
    let pkg = pkg.split("\n[").next()?;
    let line = pkg.lines().find(|l| l.trim_start().starts_with("version"))?;
    Some(line.split('"').nth(1)?.to_string())
}
