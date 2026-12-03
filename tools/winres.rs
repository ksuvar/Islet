//! Writes a compiled Windows resource file (.res) with the app icon and a VERSIONINFO block, so build.rs needs
//! neither rc.exe nor an extra crate. link.exe takes the .res as an input like an object file.
//! Shared by `build.rs` (islet.exe) and `setup/build.rs` (the setup) through `#[path]`.

use std::path::Path;

pub struct Info<'a> {
    pub version: &'a str,
    pub description: &'a str,
    pub original_filename: &'a str,
}

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const LANG_EN_US: u16 = 0x0409;

/// Builds the .res bytes from a .ico file (icon group 1, its images 1..n) and `info`.
pub fn build(ico: &[u8], info: &Info) -> Vec<u8> {
    let mut out = Vec::new();
    // A .res file starts with an empty entry that marks the 32-bit format.
    entry(&mut out, 0, 0, 0, 0, &[]);
    let u16_at = |i: usize| u16::from_le_bytes([ico[i], ico[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([ico[i], ico[i + 1], ico[i + 2], ico[i + 3]]);
    assert!(ico.len() >= 6 && u16_at(2) == 1, "not an .ico file");
    let count = u16_at(4) as usize;
    let mut group = vec![0, 0, 1, 0];
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for n in 0..count {
        let e = 6 + n * 16;
        let (size, offset) = (u32_at(e + 8) as usize, u32_at(e + 12) as usize);
        entry(&mut out, RT_ICON, n as u16 + 1, 0x1010, LANG_EN_US, &ico[offset..offset + size]);
        // GRPICONDIRENTRY: the ICONDIRENTRY's first 12 bytes, then the resource id instead of the offset.
        group.extend_from_slice(&ico[e..e + 12]);
        group.extend_from_slice(&(n as u16 + 1).to_le_bytes());
    }
    entry(&mut out, RT_GROUP_ICON, 1, 0x1030, LANG_EN_US, &group);
    entry(&mut out, RT_VERSION, 1, 0x0030, LANG_EN_US, &version_info(info));
    out
}

/// Writes the .res to `out` and tells cargo to link it into the binaries of this package.
pub fn embed(ico_path: &Path, info: &Info, out: &Path) {
    println!("cargo:rerun-if-changed={}", ico_path.display());
    let ico = std::fs::read(ico_path).expect("read icon");
    std::fs::write(out, build(&ico, info)).expect("write .res");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

fn pad4(v: &mut Vec<u8>) {
    while v.len() % 4 != 0 {
        v.push(0);
    }
}

/// RESOURCEHEADER with numeric type and name, then the data padded to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, flags: u16, lang: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    for id in [kind, name] {
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&lang.to_le_bytes());
    out.extend_from_slice(&[0; 8]); // Version, Characteristics
    out.extend_from_slice(data);
    pad4(out);
}

fn wide(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

/// One version-info node: wLength, wValueLength, wType, key, value, children (all 4-byte aligned).
fn node(key: &str, text: bool, value: &[u8], value_len: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0, 0];
    v.extend_from_slice(&value_len.to_le_bytes());
    v.extend_from_slice(&(text as u16).to_le_bytes());
    v.extend_from_slice(&wide(key));
    pad4(&mut v);
    v.extend_from_slice(value);
    for c in children {
        pad4(&mut v);
        v.extend_from_slice(c);
    }
    let n = v.len() as u16;
    v[..2].copy_from_slice(&n.to_le_bytes());
    v
}

/// "1.2.3" (pre-release suffix ignored) -> (major << 16 | minor, patch << 16).
pub fn version_words(v: &str) -> (u32, u32) {
    let mut p = v.split(['.', '-', '+']).map(|x| x.parse::<u32>().unwrap_or(0) & 0xFFFF);
    let (a, b, c) = (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0));
    (a << 16 | b, c << 16)
}

fn version_info(info: &Info) -> Vec<u8> {
    let (ms, ls) = version_words(info.version);
    let mut fixed = Vec::new();
    // VS_FIXEDFILEINFO: signature, struct version, file and product version, flags mask, flags, OS
    // (VOS_NT_WINDOWS32), type (VFT_APP), subtype, date.
    for d in [0xFEEF04BD, 0x0001_0000, ms, ls, ms, ls, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0u32] {
        fixed.extend_from_slice(&d.to_le_bytes());
    }
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "The Islet Authors"),
        ("FileDescription", info.description),
        ("FileVersion", info.version),
        ("InternalName", info.original_filename.trim_end_matches(".exe")),
        ("LegalCopyright", "Copyright The Islet Authors. GPL-3.0-or-later"),
        ("OriginalFilename", info.original_filename),
        ("ProductName", "Islet Desktop"),
        ("ProductVersion", info.version),
    ]
    .iter()
    .map(|(k, v)| node(k, true, &wide(v), v.encode_utf16().count() as u16 + 1, &[]))
    .collect();
    let table = node("040904b0", true, &[], 0, &strings);
    let sfi = node("StringFileInfo", true, &[], 0, &[table]);
    let translation = [LANG_EN_US.to_le_bytes(), 1200u16.to_le_bytes()].concat();
    let var = node("Translation", false, &translation, 4, &[]);
    let vfi = node("VarFileInfo", true, &[], 0, &[var]);
    node("VS_VERSION_INFO", false, &fixed, fixed.len() as u16, &[sfi, vfi])
}
