//! "Uninstall Islet" from the tray menu and Settings > About (IPC action `uninstall`).
//! One confirm dialog (with "Also delete my settings"), then `leftovers` (AI agent hooks, the Performance Log
//! Users membership, the extracted styler DLL, downloaded updates) and:
//! - installed copy (this exe's folder is the Settings > Apps entry's InstallLocation): run the entry's
//!   UninstallString with `/KEEPSETTINGS=0|1` (not silent, so its result shows) and quit; the setup waits for
//!   Islet to close and runs `islet.exe --uninstall-cleanup` itself too, for Settings > Apps.
//! - portable copy: remove the Run value if it is exactly ours, quit, and let a hidden `cmd` delete our own
//!   files (and the data folder when chosen) once islet.exe is unlocked.
//!
//! Quitting goes through `Action::Quit`, the normal clean quit that restores the taskbar, wallpaper, shell
//! styling and hidden Windows flyouts. Nothing outside Islet's own files and folders is ever deleted.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::i18n::t;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::IDCANCEL;
use windows::core::*;

const CONFIRMED: &str = "uninstall.confirmed";
/// Settings > Apps entry written by the setup (setup/src/logic.rs `UNINSTALL_KEY`).
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Islet";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_ONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const SETUP_NAME: &str = "islet-setup.exe";
/// Command-line switch: `islet.exe --uninstall-cleanup` runs `leftovers` and exits (the setup calls it).
pub const CLEANUP_ARG: &str = "--uninstall-cleanup";

/// Set once the user confirmed: a second dialog or IPC call cannot start a second uninstall.
static STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
pub struct Uninstall;

impl Feature for Uninstall {
    fn id(&self) -> &'static str {
        "uninstall"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Action(Action::Ipc(name, _)) if name == "uninstall" => ask(ctx),
            Event::Custom(CONFIRMED, v) => {
                if let Some(delete_settings) = v.as_bool() {
                    run(ctx, delete_settings);
                }
            }
            _ => {}
        }
    }
}

/// Shows the dialog off the UI thread (owned by the settings window when it is open); on Uninstall the slow
/// `leftovers` run there too (a UAC prompt can wait), then `Event::Custom(CONFIRMED, delete_settings)`.
fn ask(ctx: &mut Ctx) {
    if STARTED.load(Ordering::Acquire) {
        return;
    }
    let Some(dir) = exe_dir() else { return };
    let installed = matches!(current_plan(&dir, false), Plan::Installed { .. });
    // A portable copy next to an installed one shares %APPDATA%\Islet: its settings stay.
    let shared = !installed && other_install();
    let body = match (installed, shared) {
        (true, _) => t("uninstall.body_installed").to_string(),
        (false, false) => t("uninstall.body_portable").replace("{dir}", &dir),
        (false, true) => format!("{} {}", t("uninstall.body_portable").replace("{dir}", &dir), t("uninstall.body_shared")),
    };
    let tx = ctx.sender.clone();
    crate::settings_ui::dialog_thread(
        move |owner| confirm(owner, &body, !shared).map(|delete| delete.to_string()),
        move |answer| {
            if let Some(a) = answer
                && !STARTED.swap(true, Ordering::AcqRel)
            {
                leftovers();
                tx.send(Event::Custom(CONFIRMED, serde_json::Value::Bool(a == "true" && !shared)));
            }
        },
    );
}

/// What Islet added outside its own folders: the AI agent hooks, the Performance Log Users membership (asks
/// through UAC, only when Islet added it), downloaded updates and the extracted styler DLL. Safe to run twice.
pub fn leftovers() {
    use crate::services::agents::connectors;
    if let Some(home) = connectors::home() {
        let o = connectors::disconnect_all(&home);
        crate::log_info!("uninstall: agent hooks removed {:?}, skipped {:?}", o.changed, o.skipped);
    }
    crate::services::gaming::perm::undo();
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("Islet-update"));
    if let Some(bin) = crate::services::styler::styler_dll::extract_dir() {
        let _ = std::fs::remove_dir_all(&bin);
        if let Some(parent) = bin.parent() {
            let _ = std::fs::remove_dir(parent);
        }
        // Still loaded in a shell host: Windows removes it at the next sign-in.
        if bin.exists() {
            run_once(&bin);
        }
    }
}

fn run(ctx: &mut Ctx, delete_settings: bool) {
    let (Some(dir), Ok(exe)) = (exe_dir(), std::env::current_exe()) else { return };
    match current_plan(&dir, !delete_settings) {
        Plan::Installed { program, args } => {
            use std::os::windows::process::CommandExt;
            crate::log_info!("uninstall: running the installed uninstaller");
            // Not our folder as its working directory, or the setup could not remove it.
            if let Err(e) = std::process::Command::new(&program).raw_arg(&args).current_dir(std::env::temp_dir()).spawn() {
                crate::log_warn!("uninstall: setup did not start: {e}");
                notice(ctx, "uninstall.failed", t("uninstall.failed_body").to_string());
                STARTED.store(false, Ordering::Release);
                return;
            }
        }
        Plan::Portable => {
            crate::log_info!("uninstall: portable copy, removing our own files");
            let (files, remove_dir) = portable_files(&exe);
            let files: Vec<&str> = files.iter().map(String::as_str).collect();
            let mut dirs = vec![];
            if delete_settings {
                dirs.push(crate::log::data_dir().display().to_string());
            }
            // After the quit the shell hosts let go of the DLL, so the cleanup can take it.
            dirs.extend(crate::services::styler::styler_dll::extract_dir().map(|d| d.display().to_string()));
            if !cleanup_later(&dir, &files, remove_dir, &dirs) {
                crate::log_warn!("uninstall: cleanup not started");
                notice(ctx, "uninstall.manual", t("uninstall.manual_body").replace("{dir}", &dir));
                STARTED.store(false, Ordering::Release);
                return;
            }
            remove_run_value(&exe);
        }
    }
    ctx.emit(Event::Action(Action::Quit));
}

fn notice(ctx: &mut Ctx, title: &'static str, body: String) {
    ctx.island.push_notice(Notice { id: title.into(), icon: '\u{E7BA}', title: t(title).into(), body, ms: 8000, tab: None });
}

fn exe_dir() -> Option<String> {
    Some(std::env::current_exe().ok()?.parent()?.display().to_string())
}

/// Same folder by name, or the same folder on disk (8.3 names, subst or mapped drives, junctions).
fn same_on_disk(a: &str, b: &str) -> bool {
    let canon = |s: &str| std::fs::canonicalize(s.trim().trim_matches('"')).ok();
    same_dir(a, b) || canon(a).is_some_and(|x| Some(x) == canon(b))
}

fn current_plan(dir: &str, keep_settings: bool) -> Plan {
    plan(dir, reg_sz(UNINSTALL_KEY, "InstallLocation").as_deref(), reg_sz(UNINSTALL_KEY, "UninstallString").as_deref(), keep_settings, same_on_disk)
}

/// An installed Islet exists (in another folder than this exe).
fn other_install() -> bool {
    reg_sz(UNINSTALL_KEY, "InstallLocation").is_some_and(|d| Path::new(&d).join("islet.exe").is_file())
}

// ---- pure decision logic (unit tested) ----------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub enum Plan {
    /// Run `program` (the kept setup) with `args`.
    Installed { program: String, args: String },
    /// No matching Settings > Apps entry: Islet cleans up after itself.
    Portable,
}

/// Folder paths compared the way Windows does: case-insensitive, `/` = `\`, no trailing separator or quotes.
pub fn same_dir(a: &str, b: &str) -> bool {
    let n = |s: &str| s.trim().trim_matches('"').replace('/', "\\").trim_end_matches('\\').to_lowercase();
    !n(a).is_empty() && n(a) == n(b)
}

/// Splits a registry command line into (program, arguments). The program may be quoted.
pub fn split_command(cmd: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    let (prog, rest) = match cmd.strip_prefix('"') {
        Some(q) => {
            let end = q.find('"')?;
            (&q[..end], &q[end + 1..])
        }
        None => cmd.split_once(' ').unwrap_or((cmd, "")),
    };
    (!prog.is_empty()).then(|| (prog.to_string(), rest.trim().to_string()))
}

/// Installed only when this exe's folder is the entry's InstallLocation and its UninstallString runs
/// the setup kept in that same folder (`same` compares two folders); anything else is a portable copy.
/// Not `/S`: the setup then reports a file it could not remove, or an Islet that did not close.
pub fn plan(exe_dir: &str, location: Option<&str>, uninstall: Option<&str>, keep_settings: bool, same: impl Fn(&str, &str) -> bool) -> Plan {
    let (Some(loc), Some((program, args))) = (location, uninstall.and_then(split_command)) else { return Plan::Portable };
    let p = Path::new(&program);
    let ours = p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(SETUP_NAME))
        && p.parent().is_some_and(|d| same(&d.to_string_lossy(), loc));
    if loc.trim().is_empty() || !same(exe_dir, loc) || !ours {
        return Plan::Portable;
    }
    let args = format!("{args} /KEEPSETTINGS={}", keep_settings as u8).trim_start().to_string();
    Plan::Installed { program, args }
}

/// The files a portable copy owns next to its exe, and whether its folder may go when empty. Only the zip
/// layout (`islet.exe` in a folder named `Islet...`) has the license and DLL beside it; the single
/// `Islet-<v>-portable.exe` often sits in Downloads, where only the exe itself is ours.
pub fn portable_files(exe: &Path) -> (Vec<String>, bool) {
    let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = exe.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if name.eq_ignore_ascii_case("islet.exe") && folder.starts_with("islet") {
        (vec![name, "islet_styler.dll".into(), "LICENSE.txt".into()], true)
    } else {
        (vec![name], false)
    }
}

/// The Run value Islet writes for itself (shell.rs `set_startup`).
pub fn run_value(exe: &str) -> String {
    format!("\"{exe}\"")
}

/// The hidden `cmd /c` line that deletes our files once islet.exe is unlocked (Islet and its watchdog have
/// exited; up to ~30 s), then the folder if `remove_dir` and it is empty, then `dirs` recursively. None when
/// a path could break the quoting (`"` or `%`), or names a folder that is not Islet's own.
pub fn cleanup_command(dir: &str, files: &[&str], remove_dir: bool, dirs: &[String]) -> Option<String> {
    let bad = |s: &str| s.is_empty() || s.contains(['"', '%', '\r', '\n']);
    if bad(dir) || files.iter().any(|f| bad(f) || f.contains(['\\', '/'])) || dirs.iter().any(|d| bad(d) || !own_folder(d)) {
        return None;
    }
    let dir = dir.trim_end_matches('\\');
    let exe = format!("{dir}\\{}", files.first()?);
    let all: Vec<String> = files.iter().map(|f| format!("\"{dir}\\{f}\"")).collect();
    let wait = "ping -n 2 127.0.0.1 >nul";
    let mut c = format!("/d /c for /l %i in (1,1,30) do @(if exist \"{exe}\" ({wait} & del /f /q \"{exe}\" 2>nul))");
    // The styler DLL can stay mapped in the shell host a moment after it detached: one more try.
    c += &format!(" & del /f /q {all} 2>nul & {wait} & del /f /q {all} 2>nul", all = all.join(" "));
    if remove_dir {
        c += &format!(" & rmdir \"{dir}\" 2>nul");
    }
    for d in dirs {
        // WebView2 helpers or a shell host can hold a file a moment longer: one retry.
        c += &format!(" & rmdir /s /q \"{d}\" 2>nul & if exist \"{d}\" ({wait} & rmdir /s /q \"{d}\" 2>nul)");
        if is_bin(d) {
            c += &format!(" & rmdir \"{}\" 2>nul", Path::new(d).parent()?.display());
        }
    }
    Some(c)
}

/// `...\Islet\bin`, the extracted DLL's folder.
fn is_bin(d: &str) -> bool {
    let p = Path::new(d);
    p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("bin")) && p.parent().and_then(Path::file_name).is_some_and(|n| n.eq_ignore_ascii_case("Islet"))
}

/// A folder the cleanup may delete recursively: named `Islet` or `Islet-update`, or `Islet\bin`, and not a
/// drive root.
fn own_folder(d: &str) -> bool {
    let p = Path::new(d);
    p.parent().is_some_and(|parent| parent.file_name().is_some())
        && (is_bin(d) || p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Islet") || n.eq_ignore_ascii_case("Islet-update")))
}

/// RunOnce line that removes `bin` (and its empty `Islet` parent) at the next sign-in. None when the path
/// could break the quoting or the line is too long for RunOnce (260 characters).
pub fn run_once_command(windir: &str, bin: &str) -> Option<String> {
    if !is_bin(bin) || bin.contains(['"', '%', '\r', '\n']) {
        return None;
    }
    let parent = Path::new(bin).parent()?.display().to_string();
    let c = format!("\"{windir}\\System32\\cmd.exe\" /d /c rmdir /s /q \"{bin}\" & rmdir \"{parent}\"");
    (c.len() < 260).then_some(c)
}

// ---- Windows side -------------------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn windir() -> String {
    std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())
}

fn reg_sz(key: &str, name: &str) -> Option<String> {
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

/// Removes HKCU Run\Islet only when it starts this very exe (another copy may own it).
fn remove_run_value(exe: &Path) {
    let ours = run_value(&exe.display().to_string());
    if reg_sz(RUN_KEY, "Islet").is_some_and(|v| v.trim().eq_ignore_ascii_case(&ours)) {
        let (k, n) = (wide(RUN_KEY), wide("Islet"));
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr())) };
        crate::log_info!("uninstall: run at sign-in removed ({r:?})");
    }
}

fn run_once(bin: &Path) {
    let Some(cmd) = run_once_command(&windir(), &bin.display().to_string()) else { return };
    let (k, n, v) = (wide(RUN_ONCE_KEY), wide("IsletCleanup"), wide(&cmd));
    let r = unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr()), REG_SZ.0, Some(v.as_ptr() as _), (v.len() * 2) as u32) };
    crate::log_info!("uninstall: {} goes at the next sign-in ({r:?})", bin.display());
}

/// Starts the hidden cleanup. False when it could not start (a path it refuses, or no cmd.exe): the
/// caller then tells the user instead of quitting.
fn cleanup_later(dir: &str, files: &[&str], remove_dir: bool, dirs: &[String]) -> bool {
    use std::os::windows::process::CommandExt;
    let windir = windir();
    cleanup_command(dir, files, remove_dir, dirs).is_some_and(|cmd| {
        std::process::Command::new(Path::new(&windir).join("System32").join("cmd.exe"))
            .raw_arg(cmd)
            .current_dir(&windir) // not our folder, so it can be removed
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .is_ok()
    })
}

type TaskDialogIndirectFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;
const UNINSTALL_BUTTON: i32 = 100;

/// "Uninstall Islet?" with an "Also delete my settings" checkbox (off, shown when `ask_settings`),
/// Uninstall / Cancel (default). Some(delete_settings) on Uninstall, None otherwise.
fn confirm(owner: Option<HWND>, body: &str, ask_settings: bool) -> Option<bool> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    // Loaded at run time from System32, like crash::ask (comctl32 v6 via our manifest).
    let f: TaskDialogIndirectFn = unsafe {
        let m = LoadLibraryExW(w!("comctl32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirectFn>(GetProcAddress(m, s!("TaskDialogIndirect"))?)
    };
    let (title, heading, body) = (wide(t("app.name")), wide(t("uninstall.heading")), wide(body));
    let (check, button) = (wide(t("uninstall.delete_settings")), wide(t("uninstall.button")));
    let btns = [TASKDIALOG_BUTTON { nButtonID: UNINSTALL_BUTTON, pszButtonText: PCWSTR(button.as_ptr()) }];
    let mut flags = TDF_ALLOW_DIALOG_CANCELLATION;
    if owner.is_some() {
        flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
    }
    let cfg = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner.unwrap_or_default(),
        dwFlags: flags,
        dwCommonButtons: TDCBF_CANCEL_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_WARNING_ICON },
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(body.as_ptr()),
        cButtons: btns.len() as u32,
        pButtons: btns.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        pszVerificationText: if ask_settings { PCWSTR(check.as_ptr()) } else { PCWSTR::null() },
        ..Default::default()
    };
    let (mut pressed, mut checked) = (0, BOOL(0));
    let hr = unsafe { f(&cfg, &mut pressed, std::ptr::null_mut(), &mut checked) };
    if hr.is_err() {
        crate::log_warn!("uninstall: dialog failed {hr:?}");
        return None;
    }
    (pressed == UNINSTALL_BUTTON).then_some(checked.as_bool())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOC: &str = r"C:\Apps\Islet";
    const CMD: &str = r#""C:\Apps\Islet\islet-setup.exe" /uninstall"#;

    fn p(dir: &str, loc: Option<&str>, cmd: Option<&str>, keep: bool) -> Plan {
        plan(dir, loc, cmd, keep, same_dir)
    }

    #[test]
    fn installed_copy_runs_the_registered_uninstaller() {
        let r = p(r"c:\apps\islet\", Some(LOC), Some(CMD), true);
        assert_eq!(r, Plan::Installed { program: r"C:\Apps\Islet\islet-setup.exe".into(), args: "/uninstall /KEEPSETTINGS=1".into() });
        let r = p(LOC, Some(&format!("{LOC}\\")), Some(CMD), false);
        assert_eq!(r, Plan::Installed { program: r"C:\Apps\Islet\islet-setup.exe".into(), args: "/uninstall /KEEPSETTINGS=0".into() });
        // Another spelling of the same folder (short name, mapped drive): the folder test decides.
        let alias = |a: &str, b: &str| same_dir(a, b) || same_dir(&a.replace("ISLET~1", "Islet"), b);
        assert!(matches!(plan(r"C:\Apps\ISLET~1", Some(LOC), Some(CMD), true, alias), Plan::Installed { .. }));
    }

    #[test]
    fn anything_else_is_portable() {
        assert_eq!(p(r"D:\Tools\Islet", Some(LOC), Some(CMD), true), Plan::Portable, "another folder");
        assert_eq!(p(LOC, None, Some(CMD), true), Plan::Portable, "no entry");
        assert_eq!(p(LOC, Some(LOC), None, true), Plan::Portable, "no uninstall string");
        assert_eq!(p(LOC, Some(LOC), Some(r#""C:\Other\islet-setup.exe" /uninstall"#), true), Plan::Portable, "setup elsewhere");
        assert_eq!(p(LOC, Some(LOC), Some(r#""C:\Apps\Islet\evil.exe" /uninstall"#), true), Plan::Portable, "not our setup");
        assert_eq!(p("", Some(""), Some(CMD), true), Plan::Portable);
    }

    #[test]
    fn commands_and_dirs() {
        assert_eq!(split_command(CMD), Some((r"C:\Apps\Islet\islet-setup.exe".into(), "/uninstall".into())));
        assert_eq!(split_command(r"C:\x\setup.exe /a /b"), Some((r"C:\x\setup.exe".into(), "/a /b".into())));
        assert_eq!(split_command(r#""C:\no end"#), None);
        assert_eq!(split_command(""), None);
        assert!(same_dir("C:/A/b/", r"c:\a\B"));
        assert!(!same_dir(r"C:\A", r"C:\AB"));
        assert_eq!(run_value(r"D:\Islet\islet.exe"), r#""D:\Islet\islet.exe""#);
    }

    #[test]
    fn portable_files_only_in_the_zip_layout() {
        let zip = portable_files(Path::new(r"D:\Tools\Islet-0.1.0\islet.exe"));
        assert_eq!(zip, (vec!["islet.exe".to_string(), "islet_styler.dll".into(), "LICENSE.txt".into()], true));
        // The single exe in Downloads: only the exe, and Downloads itself stays.
        assert_eq!(portable_files(Path::new(r"C:\Users\X\Downloads\Islet-0.1.0-portable.exe")), (vec!["Islet-0.1.0-portable.exe".to_string()], false));
        assert_eq!(portable_files(Path::new(r"C:\Users\X\Downloads\islet.exe")), (vec!["islet.exe".to_string()], false));
    }

    #[test]
    fn cleanup_stays_inside_our_folders() {
        let dirs = vec![r"E:\Data\Roaming\Islet".to_string(), r"E:\Data\Local\Islet\bin".to_string()];
        let c = cleanup_command(r"D:\Tools\Islet\", &["islet.exe", "islet_styler.dll"], true, &dirs).unwrap();
        assert!(c.starts_with("/d /c for /l %i in (1,1,30) do @(if exist \"D:\\Tools\\Islet\\islet.exe\""));
        assert!(c.contains(r#"del /f /q "D:\Tools\Islet\islet.exe" "D:\Tools\Islet\islet_styler.dll" 2>nul"#));
        assert!(c.contains(r#"& rmdir "D:\Tools\Islet" 2>nul"#), "the exe folder only if empty");
        assert!(c.contains(r#"& rmdir /s /q "E:\Data\Roaming\Islet" 2>nul & if exist "E:\Data\Roaming\Islet""#), "{c}");
        assert!(c.ends_with(r#"& rmdir "E:\Data\Local\Islet" 2>nul"#), "the bin folder's parent only if empty: {c}");
        assert_eq!(c.matches("rmdir /s").count(), 4, "only the data and bin folders are removed recursively");
        let single = cleanup_command(r"C:\Users\X\Downloads", &["Islet-0.1.0-portable.exe"], false, &[]).unwrap();
        assert!(!single.contains("rmdir"), "Downloads is never removed: {single}");
        // Paths that could break the quoting or reach other folders are refused.
        assert_eq!(cleanup_command(r"D:\100%\Islet", &["islet.exe"], true, &[]), None);
        assert_eq!(cleanup_command(r#"D:\a"b"#, &["islet.exe"], true, &[]), None);
        assert_eq!(cleanup_command(r"D:\Islet", &[r"..\x.exe"], true, &[]), None);
        assert_eq!(cleanup_command(r"D:\Islet", &["islet.exe"], true, &[r"E:\Data\Documents".into()]), None);
        assert_eq!(cleanup_command(r"D:\Islet", &["islet.exe"], true, &[r"C:\Islet\..".into()]), None);
        assert_eq!(cleanup_command(r"D:\Islet", &["islet.exe"], true, &[r"E:\Data\bin".into()]), None);
        assert_eq!(cleanup_command(r"D:\Islet", &[], true, &[]), None);
        assert!(cleanup_command(r"D:\Islet", &["islet.exe"], true, &[r"C:\Temp\Islet-update".into()]).is_some());
    }

    #[test]
    fn run_once_removes_only_the_bin_folder() {
        let c = run_once_command(r"C:\Windows", r"C:\Users\X\AppData\Local\Islet\bin").unwrap();
        assert_eq!(c, r#""C:\Windows\System32\cmd.exe" /d /c rmdir /s /q "C:\Users\X\AppData\Local\Islet\bin" & rmdir "C:\Users\X\AppData\Local\Islet""#);
        assert_eq!(run_once_command(r"C:\Windows", r"C:\Users\X\AppData\Local\bin"), None);
        assert_eq!(run_once_command(r"C:\Windows", r"C:\100%\Islet\bin"), None);
        assert_eq!(run_once_command(r"C:\Windows", &format!(r"C:\{}\Islet\bin", "x".repeat(250))), None);
    }
}
