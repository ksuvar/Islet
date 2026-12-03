//! Install, upgrade and uninstall: files, shortcuts (IShellLinkW + AppUserModelID), the Run key and the
//! Settings > Apps entry. Everything is per user (HKCU, %LOCALAPPDATA%, the user's Start menu): no admin.

use crate::logic::{self, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

mod payload {
    include!(concat!(env!("OUT_DIR"), "/payload.rs"));
}

pub const VERSION: &str = env!("ISLET_VERSION");
/// Must match the AppUserModelID Islet sets on its process (main.rs), so pins and the running app group.
pub const AUMID: &str = "Islet.App";
const LICENSE: &str = include_str!("../../LICENSE");
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
/// Islet's message window class (shell.rs `MSG_CLASS`): WM_CLOSE there quits Islet cleanly.
const MSG_CLASS: PCWSTR = w!("Islet.Msg");
/// Files the installer owns inside the install folder (uninstall removes exactly these).
const FILES: &[&str] = &["islet.exe", "islet_styler.dll", "LICENSE.txt", logic::SETUP_NAME];

pub struct Options {
    pub dir: String,
    pub desktop: bool,
    pub startup: bool,
}

pub fn license() -> &'static str {
    LICENSE
}

pub fn has_payload() -> bool {
    !payload::EXE.is_empty()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

pub fn windir() -> String {
    std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())
}

/// %APPDATA%\Islet: settings, logs, crash reports and WebView2 data (log.rs `data_dir`).
pub fn data_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_RoamingAppData).map(|p| p.join("Islet"))
}

fn start_menu_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs).map(|p| p.join("Islet Desktop.lnk"))
}

/// "Uninstall Islet Desktop" next to the app shortcut in Start; runs the kept installer with `/uninstall`.
fn uninstall_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs).map(|p| p.join("Uninstall Islet Desktop.lnk"))
}

fn desktop_link() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop).map(|p| p.join("Islet Desktop.lnk"))
}

/// The target path of a shortcut, or None when it cannot be read.
fn link_target(link: &Path) -> Option<String> {
    if !link.is_file() {
        return None;
    }
    unsafe {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(link.as_os_str()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        sl.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32).ok()?;
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
}

/// The shortcuts 0.1.0 made before the rename (Start menu and desktop) that point into `dir`. Install and
/// uninstall remove them, so an upgrade does not leave two of each. Links the user made, or ones to a
/// portable copy, stay.
fn old_links(dir: &str) -> Vec<PathBuf> {
    let start = known_folder(&FOLDERID_Programs).map(|p| [p.join("Islet.lnk"), p.join("Uninstall Islet.lnk")]);
    let desk = known_folder(&FOLDERID_Desktop).map(|p| p.join("Islet.lnk"));
    start.into_iter().flatten().chain(desk).filter(|l| link_target(l).is_some_and(|t| logic::in_dir(&t, dir))).collect()
}

/// A desktop shortcut exists: the current one, or a 0.1.0 one that points into `dir`.
fn has_desktop_link(dir: &str) -> bool {
    desktop_link().is_some_and(|p| p.is_file()) || known_folder(&FOLDERID_Desktop).is_some_and(|d| old_links(dir).contains(&d.join("Islet.lnk")))
}

fn reg_get(key: &str, name: &str) -> Option<String> {
    let (k, n) = (wide(key), wide(name));
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    if r.is_err() {
        return None;
    }
    buf.truncate((len as usize / 2).saturating_sub(1));
    Some(String::from_utf16_lossy(&buf))
}

fn reg_set(key: &str, name: &str, v: &Value) -> Result<()> {
    let (k, n) = (wide(key), wide(name));
    let r = unsafe {
        match v {
            Value::Str(s) => {
                let w = wide(s);
                RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_SZ.0, Some(w.as_ptr() as _), (w.len() * 2) as u32)
            }
            Value::Dword(d) => RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_DWORD.0, Some(d as *const u32 as _), 4),
        }
    };
    r.ok()
}

fn reg_delete_value(key: &str, name: &str) {
    let (k, n) = (wide(key), wide(name));
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()));
    }
}

/// The folder of a previous install (from the Settings > Apps entry).
pub fn installed_dir() -> Option<String> {
    reg_get(logic::UNINSTALL_KEY, "InstallLocation").filter(|d| Path::new(d).join("islet.exe").is_file())
}

/// Where the window starts: the previous install, else %LOCALAPPDATA%\Programs\Islet.
pub fn default_dir() -> String {
    installed_dir().unwrap_or_else(|| {
        let base = known_folder(&FOLDERID_UserProgramFiles).or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Programs")));
        base.unwrap_or_else(|| PathBuf::from("C:\\Islet")).join("Islet").display().to_string()
    })
}

/// Previous choices for a silent upgrade (desktop shortcut, Run key); a first silent install uses the defaults.
pub fn previous_choices() -> (bool, bool) {
    let Some(dir) = installed_dir() else {
        return (true, true);
    };
    (has_desktop_link(&dir), reg_get(RUN_KEY, "Islet").is_some())
}

/// Asks a running Islet to quit (WM_CLOSE on its message window: it restores the taskbar, wallpaper and
/// shell styling itself) and waits for it. False = it is still running after `wait`.
pub fn close_islet(wait: Duration) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(MSG_CLASS, PCWSTR::null()) else { return true };
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let proc = OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok();
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        let ok = match proc {
            Some(h) => {
                let r = WaitForSingleObject(h, wait.as_millis() as u32);
                let _ = CloseHandle(h);
                r == WAIT_OBJECT_0
            }
            None => {
                let t = Instant::now();
                while FindWindowW(MSG_CLASS, PCWSTR::null()).is_ok() && t.elapsed() < wait {
                    std::thread::sleep(Duration::from_millis(100));
                }
                FindWindowW(MSG_CLASS, PCWSTR::null()).is_err()
            }
        };
        // Its watchdog companion exits right after a clean quit; give it a moment to release islet.exe.
        std::thread::sleep(Duration::from_millis(300));
        ok
    }
}

/// Writes `bytes` to `path`. A file still in use (the styler DLL inside the shell, a watchdog that has not
/// exited yet) can be renamed but not overwritten: it is moved aside to `<name>.old` and removed later.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("new");
    std::fs::write(&tmp, bytes)?;
    let mut last = None;
    for _ in 0..20 {
        match std::fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    let old = path.with_extension(format!("{}.old", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    let _ = std::fs::remove_file(&old);
    if std::fs::rename(path, &old).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

/// Removes `*.old` / `*.new` leftovers of earlier upgrades (best effort; still-loaded files stay).
fn sweep(dir: &Path) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_lowercase();
        if FILES.iter().any(|f| n == format!("{f}.new") || n.starts_with(&format!("{}.", f)) && n.ends_with(".old")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Plain shortcut to `exe args`, without Islet's AppUserModelID (the uninstall link must not group with Islet).
fn plain_shortcut(link: &Path, exe: &Path, args: &str, icon: &Path, dir: &Path) -> Result<()> {
    unsafe {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(&HSTRING::from(exe.as_os_str()))?;
        sl.SetArguments(&HSTRING::from(args))?;
        sl.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        sl.SetDescription(&HSTRING::from(crate::text::t("uninstall_link")))?;
        sl.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        let file: IPersistFile = sl.cast()?;
        file.Save(&HSTRING::from(link.as_os_str()), true)
    }
}

fn shortcut(link: &Path, exe: &Path, dir: &Path) -> Result<()> {
    unsafe {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        sl.SetPath(&HSTRING::from(exe.as_os_str()))?;
        sl.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        sl.SetDescription(w!("Islet Desktop"))?;
        sl.SetIconLocation(&HSTRING::from(exe.as_os_str()), 0)?;
        let store: IPropertyStore = sl.cast()?;
        let mut id = wide(AUMID);
        let pv = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 { vt: VT_LPWSTR, Anonymous: PROPVARIANT_0_0_0 { pwszVal: PWSTR(id.as_mut_ptr()) }, ..Default::default() }),
            },
        };
        // System.AppUserModel.ID; the store copies the string, so `id` may be our own buffer.
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3), pid: 5 };
        store.SetValue(&key, &pv)?;
        store.Commit()?;
        let file: IPersistFile = sl.cast()?;
        file.Save(&HSTRING::from(link.as_os_str()), true)
    }
}

/// Copies the files, makes the shortcuts, the Run key and the Settings > Apps entry. Islet must be closed
/// (`close_islet`). Errors are user-facing text.
pub fn install(o: &Options) -> std::result::Result<(), String> {
    let fail = |e: &dyn std::fmt::Display| crate::text::t("write_failed").replace("{e}", &e.to_string());
    if !has_payload() {
        return Err(crate::text::t("no_payload").into());
    }
    let dir = PathBuf::from(&o.dir);
    std::fs::create_dir_all(&dir).map_err(|e| fail(&e))?;
    sweep(&dir);
    let exe = dir.join("islet.exe");
    put(&exe, payload::EXE).map_err(|e| fail(&e))?;
    if !payload::DLL.is_empty() {
        put(&dir.join("islet_styler.dll"), payload::DLL).map_err(|e| fail(&e))?;
    }
    put(&dir.join("LICENSE.txt"), LICENSE.as_bytes()).map_err(|e| fail(&e))?;
    // Keep a copy of the installer for uninstalling (Settings > Apps); skip when it already runs from there.
    let me = std::env::current_exe().map_err(|e| fail(&e))?;
    let copy = dir.join(logic::SETUP_NAME);
    if !same_file(&me, &copy) {
        let bytes = std::fs::read(&me).map_err(|e| fail(&e))?;
        put(&copy, &bytes).map_err(|e| fail(&e))?;
    }

    if let Some(l) = start_menu_link() {
        shortcut(&l, &exe, &dir).map_err(|e| fail(&e.message()))?;
    }
    if let Some(l) = uninstall_link() {
        // Not fatal: Settings > Apps still uninstalls.
        let _ = plain_shortcut(&l, &copy, "/uninstall", &exe, &dir);
    }
    if let Some(l) = desktop_link() {
        if o.desktop {
            shortcut(&l, &exe, &dir).map_err(|e| fail(&e.message()))?;
        } else {
            let _ = std::fs::remove_file(l);
        }
    }
    for l in old_links(&o.dir) {
        let _ = std::fs::remove_file(l);
    }
    if o.startup {
        reg_set(RUN_KEY, "Islet", &Value::Str(logic::run_value(&o.dir))).map_err(|e| fail(&e.message()))?;
    } else {
        reg_delete_value(RUN_KEY, "Islet");
    }
    let size: u64 = FILES.iter().filter_map(|f| std::fs::metadata(dir.join(f)).ok()).map(|m| m.len()).sum();
    for (name, v) in logic::uninstall_entry(&o.dir, VERSION, size) {
        reg_set(logic::UNINSTALL_KEY, name, &v).map_err(|e| fail(&e.message()))?;
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Starts Islet; `first_run` = the ticked "Options" (logic::first_run_tokens), passed as `--first-run ...`.
/// A running Islet gets them too: the new process forwards its argv to it and exits.
pub fn launch(dir: &str, first_run: &[&str]) -> std::io::Result<()> {
    let exe = Path::new(dir).join("islet.exe");
    let mut c = std::process::Command::new(&exe);
    if !first_run.is_empty() {
        c.arg("--first-run").args(first_run);
    }
    c.current_dir(dir).spawn().map(drop)
}

pub fn islet_running() -> bool {
    unsafe { FindWindowW(MSG_CLASS, PCWSTR::null()).is_ok() }
}

/// Setup closed without starting Islet: keep the ticked "Options" for its next start (src/first_run.rs applies
/// and removes this file). No ticked box removes a file left by an earlier setup run, so the latest choice
/// wins. Islet owns settings.json, so setup never writes that.
pub fn save_first_run(tokens: &[&str]) {
    let Some(d) = data_dir() else { return };
    let f = d.join("first-run.txt");
    if tokens.is_empty() {
        let _ = std::fs::remove_file(f);
    } else {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(f, tokens.join(" "));
    }
}

/// Removes what `install` made. `keep_settings` = false also deletes %APPDATA%\Islet. Returns the
/// files that could not be removed (user-facing text) as an error; then the Settings > Apps entry stays,
/// so the uninstall can be run again later.
pub fn uninstall(dir: &str, keep_settings: bool) -> std::result::Result<(), String> {
    let path = PathBuf::from(dir);
    let mut failed = vec![];
    islet_cleanup(&path.join("islet.exe"));
    sweep(&path);
    let aside = std::env::temp_dir().join(format!("islet-removed-{}", std::process::id()));
    for f in FILES {
        let p = path.join(f);
        // A file still in use (the styler DLL inside the shell) cannot be deleted but can be moved away.
        if p.exists() && std::fs::remove_file(&p).is_err() && !(std::fs::create_dir_all(&aside).is_ok() && std::fs::rename(&p, aside.join(f)).is_ok()) {
            failed.push(p.display().to_string());
        }
    }
    if !failed.is_empty() {
        // Keep the entry usable: put an uninstaller back where UninstallString points.
        if let Ok(me) = std::env::current_exe() {
            let _ = std::fs::copy(me, path.join(logic::SETUP_NAME));
        }
        return Err(crate::text::t("remove_failed").replace("{e}", &failed.join(", ")));
    }
    // Only an empty folder is removed: the user may have picked a folder that holds other things.
    let _ = std::fs::remove_dir(&path);
    for l in [start_menu_link(), uninstall_link(), desktop_link()].into_iter().flatten().chain(old_links(dir)) {
        let _ = std::fs::remove_file(l);
    }
    // The Run value is removed only when it is this install's own (a portable copy may own it).
    if reg_get(RUN_KEY, "Islet").is_some_and(|v| v.eq_ignore_ascii_case(&logic::run_value(dir))) {
        reg_delete_value(RUN_KEY, "Islet");
    }
    let k = wide(logic::UNINSTALL_KEY);
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()));
    }
    if !keep_settings && let Some(d) = data_dir() {
        // WebView2 helpers can outlive Islet for a moment and hold files under WebView2\: one retry.
        if std::fs::remove_dir_all(&d).is_err() && d.exists() {
            std::thread::sleep(Duration::from_millis(1500));
            let _ = std::fs::remove_dir_all(&d);
        }
    }
    // A file that was still loaded went to `aside`: Windows removes that folder at the next sign-in.
    if let Some(cmd) = aside.is_dir().then(|| logic::run_once_rmdir(&windir(), &aside.display().to_string())).flatten() {
        let _ = reg_set(RUN_ONCE_KEY, "IsletCleanupSetup", &Value::Str(cmd));
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

/// `islet.exe --uninstall-cleanup` (uninstall.rs `leftovers`): removes the AI agent hooks, the Performance
/// Log Users membership Islet added (a UAC prompt), the extracted styler DLL and downloaded updates. Waits up
/// to two minutes, then goes on without it.
fn islet_cleanup(exe: &Path) {
    let Ok(mut child) = std::process::Command::new(exe).arg("--uninstall-cleanup").current_dir(std::env::temp_dir()).spawn() else { return };
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(120) {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Deletes the temporary uninstaller after it exits (a running exe cannot delete itself).
pub fn delete_self_later() {
    use std::os::windows::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return };
    let cmd = format!("/d /c ping -n 3 127.0.0.1 >nul & del /f /q \"{}\"", me.display());
    let _ = std::process::Command::new(Path::new(&windir()).join("System32").join("cmd.exe")).raw_arg(cmd).creation_flags(0x0800_0000).spawn();
}

/// `/uninstall` from Settings > Apps runs the copy inside the install folder, which cannot delete itself:
/// copy it to %TEMP% and let that copy do the work. Returns false if that failed.
pub fn relaunch_from_temp(dir: &str, silent: bool, keep_settings: Option<bool>) -> bool {
    use std::os::windows::process::CommandExt;
    let Ok(me) = std::env::current_exe() else { return false };
    let tmp = std::env::temp_dir().join(format!("islet-uninstall-{}.exe", std::process::id()));
    if std::fs::copy(&me, &tmp).is_err() {
        return false;
    }
    let mut c = std::process::Command::new(&tmp);
    c.raw_arg(format!("/uninstall-from \"{dir}\""));
    if silent {
        c.arg("/S");
    }
    if let Some(k) = keep_settings {
        c.arg(format!("/KEEPSETTINGS={}", k as u8));
    }
    c.spawn().is_ok()
}
