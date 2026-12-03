//! Pure parts of the installer (no Windows calls), unit tested: command line, install path checks and the
//! values of the Settings > Apps entry.

/// What the command line asks for.
#[derive(Debug, Default, PartialEq)]
pub struct Args {
    /// `/S`: no window; install (or upgrade) and start Islet, or uninstall without questions.
    pub silent: bool,
    /// `/D=<folder>`: install there instead of the previous or default folder.
    pub dir: Option<String>,
    /// `/uninstall`: started from Settings > Apps (the copy inside the install folder).
    pub uninstall: bool,
    /// `/uninstall-from <folder>`: the temporary copy that does the actual removal.
    pub uninstall_from: Option<String>,
    /// `/KEEPSETTINGS=0|1`: the answer to "keep settings?" given up front (Islet's own Uninstall button asks it).
    pub keep_settings: Option<bool>,
}

pub fn parse_args(args: &[String]) -> Args {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(s) = it.next() {
        let l = s.to_ascii_lowercase();
        if l == "/s" || l == "--silent" {
            a.silent = true;
        } else if l.starts_with("/d=") {
            a.dir = Some(s[3..].trim_matches('"').to_string());
        } else if l == "/uninstall" {
            a.uninstall = true;
        } else if l == "/uninstall-from" {
            a.uninstall_from = it.next().map(|d| d.trim_matches('"').to_string());
        } else if let Some(v) = l.strip_prefix("/keepsettings=") {
            a.keep_settings = match v {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            };
        }
    }
    a
}

/// Checks a folder typed or picked by the user. `windir` is `%WINDIR%` (e.g. `C:\Windows`).
/// Returns the cleaned path (no trailing backslash) or the text key (text.rs) of the reason it cannot be used.
pub fn validate_dir(dir: &str, windir: &str) -> Result<String, &'static str> {
    let d = dir.trim().trim_matches('"').trim_end_matches(['\\', '/']).replace('/', "\\");
    if d.is_empty() {
        return Err("path.empty");
    }
    if d.len() > 200 {
        return Err("path.long");
    }
    let b = d.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    let unc = d.starts_with("\\\\") && d[2..].split('\\').filter(|p| !p.is_empty()).count() >= 3;
    if !drive && !unc {
        return Err(if b.len() == 2 && b[1] == b':' { "path.root" } else { "path.relative" });
    }
    let rest = if drive { &d[3..] } else { &d[2..] };
    if rest.is_empty() {
        return Err("path.root");
    }
    if rest.contains(['<', '>', ':', '"', '|', '?', '*']) || rest.chars().any(|c| (c as u32) < 32) {
        return Err("path.chars");
    }
    if rest.split('\\').any(|p| p.is_empty() || p == "." || p == ".." || p.ends_with(['.', ' '])) {
        return Err("path.chars");
    }
    let lower = d.to_lowercase();
    let win = windir.trim_end_matches('\\').to_lowercase();
    if !win.is_empty() && (lower == win || lower.starts_with(&format!("{win}\\"))) {
        return Err("path.windows");
    }
    Ok(d)
}

/// The "Options" boxes as Islet's first-run tokens (src/first_run.rs): `islet.exe --first-run <tokens>`, or
/// the same tokens in the pending file. Only ticked boxes are passed, so an upgrade never turns anything off.
pub fn first_run_tokens(taskbar: bool, glass: bool) -> Vec<&'static str> {
    [(taskbar, "taskbar=1"), (glass, "glass=1")].into_iter().filter_map(|(on, t)| on.then_some(t)).collect()
}

/// The island's live Glass backdrop needs screen capture (GraphicsCaptureSession, Windows 10 1903, build
/// 18362); older builds fall back to a flat look. Keep in sync with src/gfx/material/capture.rs `supported`.
pub fn glass_supported(build: u32) -> bool {
    build >= 18362
}

pub const PUBLISHER: &str = "The Islet Authors";
pub const ABOUT_URL: &str = "https://github.com/ksuvar/Islet";
/// Registry key (below HKCU) of the Settings > Apps entry.
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Islet";
/// The installer keeps a copy of itself here, inside the install folder, for uninstalling.
pub const SETUP_NAME: &str = "islet-setup.exe";

#[derive(Debug, PartialEq)]
pub enum Value {
    Str(String),
    Dword(u32),
}

/// Values of `HKCU\...\Uninstall\Islet`. `size_bytes` = installed files.
pub fn uninstall_entry(dir: &str, version: &str, size_bytes: u64) -> Vec<(&'static str, Value)> {
    let setup = format!("\"{dir}\\{SETUP_NAME}\" /uninstall");
    vec![
        ("DisplayName", Value::Str("Islet Desktop".into())),
        ("DisplayIcon", Value::Str(format!("{dir}\\islet.exe,0"))),
        ("DisplayVersion", Value::Str(version.into())),
        ("Publisher", Value::Str(PUBLISHER.into())),
        ("InstallLocation", Value::Str(dir.into())),
        ("URLInfoAbout", Value::Str(ABOUT_URL.into())),
        ("QuietUninstallString", Value::Str(format!("{setup} /S"))),
        ("UninstallString", Value::Str(setup)),
        // Settings > Apps shows this in KB.
        ("EstimatedSize", Value::Dword(size_bytes.div_ceil(1024).min(u32::MAX as u64) as u32)),
        ("NoModify", Value::Dword(1)),
        ("NoRepair", Value::Dword(1)),
    ]
}

/// The Run key value: the quoted exe path, the same string Islet writes itself (shell.rs).
pub fn run_value(dir: &str) -> String {
    format!("\"{dir}\\islet.exe\"")
}

/// True when `target` (a shortcut's target path) is inside the install folder `dir`. Case-insensitive,
/// like Windows paths; `C:\P\Islet2\islet.exe` is not inside `C:\P\Islet`.
pub fn in_dir(target: &str, dir: &str) -> bool {
    let (t, d) = (target.to_lowercase(), dir.trim_end_matches('\\').to_lowercase());
    !d.is_empty() && t.len() > d.len() && t.starts_with(&d) && t[d.len()..].starts_with('\\')
}

/// HKCU RunOnce line that removes `folder` (files moved aside because they were still loaded) at the next
/// sign-in. None when the path could break the quoting or the line is too long for RunOnce (260 characters).
pub fn run_once_rmdir(windir: &str, folder: &str) -> Option<String> {
    let name = folder.rsplit('\\').next().unwrap_or("");
    if !name.starts_with("islet-removed-") || folder.contains(['"', '%', '\r', '\n']) {
        return None;
    }
    let c = format!(r#""{windir}\System32\cmd.exe" /d /c rmdir /s /q "{folder}""#);
    (c.len() < 260).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn args() {
        assert_eq!(parse_args(&[]), Args::default());
        let a = parse_args(&s(&["/S", "/D=C:\\Apps\\Islet"]));
        assert!(a.silent && !a.uninstall);
        assert_eq!(a.dir.as_deref(), Some("C:\\Apps\\Islet"));
        let a = parse_args(&s(&["/uninstall-from", "\"D:\\x y\"", "/s"]));
        assert_eq!(a.uninstall_from.as_deref(), Some("D:\\x y"));
        assert!(a.silent);
        assert!(parse_args(&s(&["/UNINSTALL"])).uninstall);
        let a = parse_args(&s(&["/uninstall", "/S", "/KEEPSETTINGS=0"]));
        assert_eq!(a.keep_settings, Some(false));
        assert_eq!(parse_args(&s(&["/keepsettings=1"])).keep_settings, Some(true));
        assert_eq!(parse_args(&s(&["/KEEPSETTINGS=yes"])).keep_settings, None);
    }

    #[test]
    fn first_run_choices() {
        assert!(first_run_tokens(false, false).is_empty());
        assert_eq!(first_run_tokens(true, false), ["taskbar=1"]);
        assert_eq!(first_run_tokens(false, true), ["glass=1"]);
        assert_eq!(first_run_tokens(true, true), ["taskbar=1", "glass=1"]);
        assert!(!glass_supported(0) && !glass_supported(17763) && glass_supported(18362) && glass_supported(19045) && glass_supported(22000) && glass_supported(26100));
    }

    #[test]
    fn install_paths() {
        let w = "C:\\Windows";
        assert_eq!(validate_dir("C:\\Programs\\Islet\\", w), Ok("C:\\Programs\\Islet".into()));
        assert_eq!(validate_dir(" \"D:/Tools/Islet\" ", w), Ok("D:\\Tools\\Islet".into()));
        assert_eq!(validate_dir("\\\\server\\share\\Islet", w), Ok("\\\\server\\share\\Islet".into()));
        assert!(validate_dir("", w).is_err());
        assert!(validate_dir("C:\\", w).is_err());
        assert!(validate_dir("C:", w).is_err());
        assert!(validate_dir("Islet", w).is_err());
        assert!(validate_dir("\\\\server\\share", w).is_err());
        assert!(validate_dir("C:\\a|b", w).is_err());
        assert!(validate_dir("C:\\a\\..\\b", w).is_err());
        assert!(validate_dir("C:\\a:b", w).is_err());
        assert!(validate_dir("C:\\name.", w).is_err());
        assert!(validate_dir("c:\\windows\\Islet", w).is_err());
        assert!(validate_dir("C:\\Windows", w).is_err());
        assert!(validate_dir("C:\\WindowsApps2\\Islet", w).is_ok());
        assert!(validate_dir(&format!("C:\\{}", "a".repeat(240)), w).is_err());
    }

    #[test]
    fn run_once_only_for_our_aside_folder() {
        let t = r"C:\Users\X\AppData\Local\Temp\islet-removed-42";
        assert_eq!(run_once_rmdir(r"C:\Windows", t), Some(format!(r#""C:\Windows\System32\cmd.exe" /d /c rmdir /s /q "{t}""#)));
        assert_eq!(run_once_rmdir(r"C:\Windows", r"C:\Users\X\AppData\Local\Temp"), None);
        assert_eq!(run_once_rmdir(r"C:\Windows", r"C:\100%\islet-removed-1"), None);
        assert_eq!(run_once_rmdir(r"C:\Windows", &format!(r"C:\{}\islet-removed-1", "x".repeat(250))), None);
    }

    #[test]
    fn entry_values() {
        let e = uninstall_entry("C:\\P\\Islet", "1.2.3", 3 * 1024 * 1024 + 1);
        let get = |k: &str| e.iter().find(|(n, _)| *n == k).map(|(_, v)| v);
        assert_eq!(get("DisplayName"), Some(&Value::Str("Islet Desktop".into())));
        assert_eq!(get("DisplayVersion"), Some(&Value::Str("1.2.3".into())));
        assert_eq!(get("Publisher"), Some(&Value::Str("The Islet Authors".into())));
        assert_eq!(get("DisplayIcon"), Some(&Value::Str("C:\\P\\Islet\\islet.exe,0".into())));
        assert_eq!(get("UninstallString"), Some(&Value::Str("\"C:\\P\\Islet\\islet-setup.exe\" /uninstall".into())));
        assert_eq!(get("QuietUninstallString"), Some(&Value::Str("\"C:\\P\\Islet\\islet-setup.exe\" /uninstall /S".into())));
        assert_eq!(get("EstimatedSize"), Some(&Value::Dword(3 * 1024 + 1)));
        assert_eq!(get("NoModify"), Some(&Value::Dword(1)));
        assert_eq!(get("NoRepair"), Some(&Value::Dword(1)));
        assert_eq!(run_value("C:\\P\\Islet"), "\"C:\\P\\Islet\\islet.exe\"");
    }

    #[test]
    fn in_dir_checks_the_folder() {
        assert!(in_dir("C:\\P\\Islet\\islet.exe", "C:\\P\\Islet"));
        assert!(in_dir("c:\\p\\islet\\Uninstall.exe", "C:\\P\\Islet\\"));
        assert!(!in_dir("C:\\P\\Islet2\\islet.exe", "C:\\P\\Islet"));
        assert!(!in_dir("D:\\Portable\\islet.exe", "C:\\P\\Islet"));
        assert!(!in_dir("C:\\P\\Islet", "C:\\P\\Islet"));
        assert!(!in_dir("C:\\x.exe", ""));
    }
}
