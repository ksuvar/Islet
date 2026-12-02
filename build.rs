//! Embeds islet.manifest (Common Controls v6) into every binary of the package, tests included.

fn main() {
    println!("cargo:rerun-if-changed=islet.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{dir}\\islet.manifest");
    }
}
