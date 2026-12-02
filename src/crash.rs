//! Crash safety: crash reports in `%APPDATA%\Islet\crash\`, the crash-loop counter, the `--watchdog`
//! companion process and the native task dialog it (and the shell styler) shows.
//!
//! The watchdog is `islet.exe --watchdog <pid> <msg hwnd> <lang> <process handle> <event handle>`, started
//! by the main process. It uses no GPU and no COM: it waits on the main process handle and a "clean quit"
//! event, both inherited from the main process (so an exit during start-up, before the watchdog ran, is
//! still seen). Hang detection uses `IsHungAppWindow` on the main message window every 30 s (two hung
//! samples in a row = no message pumped for > 30 s). That costs the main process nothing; a heartbeat it
//! had to send would wake it. A hang counts as a crash only if it is still hung when the user answers.

use crate::i18n::t;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, IDCANCEL, IDCLOSE, IsHungAppWindow, SM_SHUTTINGDOWN};
use windows::core::*;

/// Abnormal exits within `LOOP_SECS` that make the next start safe mode.
const LOOP_EXITS: usize = 3;
const LOOP_SECS: u64 = 120;
/// Flag file: the next start runs in safe mode (consumed by `take_safe_next`).
const SAFE_NEXT: &str = "safe-next";
/// The crash-loop counter (unix times), next to the reports but not one of them.
const EXITS: &str = "exits.txt";
const RESTART: i32 = 100;
const RESTART_SAFE: i32 = 101;

pub fn dir() -> PathBuf {
    let d = crate::log::data_dir().join("crash");
    let _ = fs::create_dir_all(&d);
    d
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Records an event at `now` (unix s) in `times`, forgetting ones older than `window` s;
/// true once `count` events fall inside the window.
pub fn note(times: &mut Vec<u64>, now: u64, window: u64, count: usize) -> bool {
    times.retain(|&t| t <= now && now - t < window);
    times.push(now);
    times.len() >= count
}

/// The last `n` lines of `s`.
fn tail(s: &str, n: usize) -> &str {
    let s = s.strip_suffix('\n').unwrap_or(s);
    s.rmatch_indices('\n').nth(n.saturating_sub(1)).map_or(s, |(i, _)| &s[i + 1..])
}

/// Writes `crash\<time>.txt`: `reason` on the first line, then the last 200 log lines.
pub fn report(reason: &str) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let name = format!("{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.txt", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let log = fs::read_to_string(crate::log::path()).unwrap_or_default();
    let text = format!("{reason}\r\nIslet {}\r\n\r\n{}\r\n", env!("CARGO_PKG_VERSION"), tail(&log, 200));
    let _ = fs::write(dir().join(name), text);
}

/// First line of a report in `dir` written in the last 15 s (the panic hook's message), if any.
fn recent_reason(dir: &Path) -> Option<String> {
    let newest = fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt") && e.file_name() != EXITS)
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()?;
    if newest.0.elapsed().unwrap_or(Duration::MAX) > Duration::from_secs(15) {
        return None;
    }
    fs::read_to_string(newest.1).ok()?.lines().next().map(String::from)
}

/// Counts an abnormal exit; on the third within 2 minutes the next start is safe mode. Returns that.
fn note_exit() -> bool {
    let p = dir().join(EXITS);
    let mut times: Vec<u64> = fs::read_to_string(&p).unwrap_or_default().split_whitespace().filter_map(|s| s.parse().ok()).collect();
    let looped = note(&mut times, now(), LOOP_SECS, LOOP_EXITS);
    if looped {
        times.clear();
        let _ = fs::write(dir().join(SAFE_NEXT), "");
    }
    let _ = fs::write(&p, times.iter().map(u64::to_string).collect::<Vec<_>>().join(" "));
    looped
}

/// True (once) when a crash loop asked for this start to be safe mode.
pub fn take_safe_next() -> bool {
    fs::remove_file(dir().join(SAFE_NEXT)).is_ok()
}

fn event_name(pid: u32) -> HSTRING {
    HSTRING::from(format!("Local\\Islet.Watchdog.{pid}"))
}

/// Starts a new Islet (`--safe`: safe mode). The caller must not hold the single-instance mutex any more.
pub fn spawn_islet(safe: bool) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut c = Command::new(exe);
    if safe {
        c.arg("--safe");
    }
    if let Err(e) = c.spawn() {
        crate::log_warn!("watchdog: restart failed: {e}");
    }
}

/// The clean-quit event of this process's watchdog (0 = none).
static QUIT: AtomicIsize = AtomicIsize::new(0);

/// Starts `islet.exe --watchdog` for this process; `hwnd` is the message window it checks for hangs.
pub fn start_watchdog(hwnd: HWND) {
    let pid = std::process::id();
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, &event_name(pid)) }) else { return };
    QUIT.store(ev.0 as isize, Ordering::Relaxed);
    let Ok(exe) = std::env::current_exe() else { return };
    let mut me = HANDLE::default();
    unsafe {
        // Inheritable copies for the child only (std's spawn inherits inheritable handles).
        let cur = GetCurrentProcess();
        let access = (PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE).0;
        if DuplicateHandle(cur, cur, cur, &mut me, access, true, DUPLICATE_HANDLE_OPTIONS(0)).is_err() {
            me = HANDLE::default();
        }
        let _ = SetHandleInformation(ev, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT);
    }
    let args = [
        "--watchdog".to_string(),
        pid.to_string(),
        (hwnd.0 as isize).to_string(),
        crate::i18n::current().to_string(),
        (me.0 as isize).to_string(),
        (ev.0 as isize).to_string(),
    ];
    let r = Command::new(exe).args(args).spawn();
    unsafe {
        let _ = SetHandleInformation(ev, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
        if !me.is_invalid() {
            let _ = CloseHandle(me);
        }
    }
    if let Err(e) = r {
        crate::log_warn!("watchdog: not started: {e}");
    }
}

/// Clean quit (also logoff / shutdown): the watchdog exits without a dialog. Call before shutting anything down.
pub fn release_watchdog() {
    let h = QUIT.load(Ordering::Relaxed);
    if h != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(h as _));
        }
    }
}

/// An inherited handle passed as a decimal argument.
fn handle_arg(a: Option<&String>) -> Option<HANDLE> {
    a?.parse::<isize>().ok().filter(|&v| v != 0).map(|v| HANDLE(v as _))
}

/// `islet.exe --watchdog <pid> <hwnd> <lang> [<process handle> <event handle>]`: waits for the main
/// process, then offers a restart. Without inherited handles it opens them by pid / name.
pub fn watchdog(args: &[String]) {
    let (Some(pid), Some(hwnd)) = (args.first().and_then(|a| a.parse::<u32>().ok()), args.get(1).and_then(|a| a.parse::<isize>().ok())) else {
        return;
    };
    crate::i18n::set_language(args.get(2).map_or("en", String::as_str));
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let opened = || OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE, false, pid).ok();
        let Some(proc) = handle_arg(args.get(3)).or_else(opened) else { return };
        let Some(quit) = handle_arg(args.get(4)).or_else(|| OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &event_name(pid)).ok()) else { return };
        let hwnd = HWND(hwnd as _);
        // Waiting from here on: give the pages the loader touched back (contract: < 2 MB).
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        let mut hung = 0;
        // Some(exit code) = exited abnormally, None = hung.
        let code = loop {
            match WaitForMultipleObjects(&[proc, quit], false, 30_000) {
                WAIT_OBJECT_0 => {
                    let mut code = 0u32;
                    let _ = GetExitCodeProcess(proc, &mut code);
                    if code == 0 || GetSystemMetrics(SM_SHUTTINGDOWN) != 0 {
                        return;
                    }
                    break Some(code);
                }
                WAIT_TIMEOUT => {
                    hung = if IsHungAppWindow(hwnd).as_bool() { hung + 1 } else { 0 };
                    if hung >= 2 {
                        break None;
                    }
                }
                _ => return, // clean quit, or the handles failed
            }
        };
        crate::log::init();
        // A hang is counted below, once it is still hung after the dialog.
        let looped = code.is_some() && note_exit();
        if code.is_some() {
            // Never leave Windows' taskbar hidden or the desktop without its wallpaper behind a dead Islet.
            crate::taskbar::restore_after_crash();
            crate::services::wallpaper::restore_if_left();
            crate::huds::volume::restore_after_crash();
        }
        let (heading, body, details) = match code {
            Some(c) => {
                crate::log_warn!("watchdog: islet exited with 0x{c:08X} (loop={looped})");
                let code = format!("{}: {}", t("watchdog.detail_code"), code_text(c));
                let details = match recent_reason(&dir()) {
                    Some(r) => format!("{code}\n{}: {r}", t("watchdog.detail_reason")),
                    None => {
                        report(&format!("exit code {}", code_text(c)));
                        code
                    }
                };
                (t("watchdog.crashed"), t("watchdog.crashed_body"), details)
            }
            None => {
                crate::log_warn!("watchdog: islet not responding");
                report("not responding for more than 30 seconds");
                (t("watchdog.hung"), t("watchdog.hang_reason"), String::new())
            }
        };
        let body = if looped { format!("{body} {}", t("watchdog.loop")) } else { body.to_string() };
        let details = format!("{details}\n{}: {}", t("watchdog.detail_log"), crate::log::path().display());
        let buttons = [(RESTART, t("watchdog.restart")), (RESTART_SAFE, t("watchdog.restart_safe"))];
        let choice = ask_details(None, heading, &body, &buttons, Some(details.trim_start()));
        if code.is_none() {
            // The dialog may have stayed up for minutes: end Islet only if it is still hung, or on Restart.
            let still = WaitForSingleObject(proc, 0) == WAIT_TIMEOUT && IsHungAppWindow(hwnd).as_bool();
            if !still && !matches!(choice, RESTART | RESTART_SAFE) {
                crate::log_info!("watchdog: islet recovered");
                return;
            }
            if still && note_exit() {
                crate::log_warn!("watchdog: crash loop, next start is safe mode");
            }
            let _ = TerminateProcess(proc, 1);
            let _ = WaitForSingleObject(proc, 5000);
            crate::taskbar::restore_after_crash();
            crate::services::wallpaper::restore_if_left();
            crate::huds::volume::restore_after_crash();
        }
        match choice {
            RESTART => spawn_islet(false),
            RESTART_SAFE => spawn_islet(true),
            _ => {}
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// `0xC0000005 (access violation)`: the exit code, with its meaning when it is a well-known one.
pub fn code_text(code: u32) -> String {
    let name = match code {
        0xC000_0005 => "access violation",
        0xC000_0409 => "fail fast / stack buffer overrun",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        0xC000_0017 | 0xC000_009A => "out of memory",
        0xC000_001D => "illegal instruction",
        0xC000_0094 => "integer divide by zero",
        0xC000_0135 => "DLL not found",
        0xC000_0139 => "entry point not found",
        0xC000_0142 => "DLL initialization failed",
        0xC000_013A => "Ctrl+C",
        0x8000_0003 => "breakpoint",
        // Neutral: main.rs exits with 1 after a fatal error it logged, and taskkill /f also uses 1.
        1 => "stopped, see the log",
        0xFFFF_FFFF => "ended by another program",
        _ => return format!("0x{code:08X}"),
    };
    format!("0x{code:08X} ({name})")
}

unsafe extern "system" fn on_notify(_: HWND, msg: u32, _: WPARAM, _: LPARAM, _: isize) -> HRESULT {
    if msg == TDN_HYPERLINK_CLICKED.0 as u32 {
        // Explorer directly, not ShellExecute: the watchdog stays COM-free. Explorer opens a file with its
        // default app, and the folder while there is no log yet.
        let explorer = PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("explorer.exe");
        let log = crate::log::path();
        let _ = Command::new(explorer).arg(if log.exists() { log } else { crate::log::data_dir() }).spawn();
    }
    S_OK
}

type TaskDialogIndirectFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

/// Native Windows task dialog: `heading`, `body`, the given command buttons, a Close button and an
/// "Open log" link. Returns the chosen button id (`IDCLOSE` for Close, 0 if no dialog could show).
/// Also for the shell styler's "Explorer keeps restarting" question.
pub fn ask(owner: Option<HWND>, heading: &str, body: &str, buttons: &[(i32, &str)]) -> i32 {
    ask_details(owner, heading, body, buttons, None)
}

/// [`ask`] with technical `details` behind a collapsed "Show details" expander.
/// Stays light: task dialogs have no supported dark mode, and half-dark hacks look broken.
pub fn ask_details(owner: Option<HWND>, heading: &str, body: &str, buttons: &[(i32, &str)], details: Option<&str>) -> i32 {
    // Loaded at run time: TaskDialogIndirect only exists in comctl32 v6 (selected by our manifest), and
    // a static import would stop the exe from starting at all if that ever went wrong.
    let f: TaskDialogIndirectFn = unsafe {
        // System32 only (no exe-folder DLL planting); the manifest's SxS redirection to v6 still applies.
        let Ok(m) = LoadLibraryExW(w!("comctl32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return 0 };
        let Some(f) = GetProcAddress(m, s!("TaskDialogIndirect")) else {
            crate::log_warn!("dialog: comctl32 v6 missing");
            return 0;
        };
        std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogIndirectFn>(f)
    };
    let (title, heading, body) = (wide(t("app.name")), wide(heading), wide(body));
    let footer = wide(&format!("<a href=\"log\">{}</a>", t("watchdog.log_link")));
    let (details, show, hide) = (details.map(wide), wide(t("watchdog.details_show")), wide(t("watchdog.details_hide")));
    let texts: Vec<Vec<u16>> = buttons.iter().map(|(_, s)| wide(s)).collect();
    let btns: Vec<TASKDIALOG_BUTTON> =
        buttons.iter().zip(&texts).map(|((id, _), s)| TASKDIALOG_BUTTON { nButtonID: *id, pszButtonText: PCWSTR(s.as_ptr()) }).collect();
    let cfg = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: owner.unwrap_or_default(),
        dwFlags: TDF_ENABLE_HYPERLINKS | TDF_ALLOW_DIALOG_CANCELLATION,
        dwCommonButtons: TDCBF_CLOSE_BUTTON,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_ERROR_ICON },
        pszMainInstruction: PCWSTR(heading.as_ptr()),
        pszContent: PCWSTR(body.as_ptr()),
        cButtons: btns.len() as u32,
        pButtons: btns.as_ptr(),
        nDefaultButton: buttons.first().map_or(IDCLOSE.0, |b| b.0),
        pszExpandedInformation: details.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
        pszCollapsedControlText: PCWSTR(show.as_ptr()),
        pszExpandedControlText: PCWSTR(hide.as_ptr()),
        pszFooter: PCWSTR(footer.as_ptr()),
        pfCallback: Some(on_notify),
        ..Default::default()
    };
    let mut pressed = 0;
    let hr = unsafe { f(&cfg, &mut pressed, std::ptr::null_mut(), std::ptr::null_mut()) };
    if hr.is_err() {
        crate::log_warn!("dialog: {hr:?}");
        return 0;
    }
    if pressed == IDCANCEL.0 { IDCLOSE.0 } else { pressed }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crash_loop_needs_three_exits_in_two_minutes() {
        let mut v = Vec::new();
        assert!(!note(&mut v, 1000, LOOP_SECS, LOOP_EXITS));
        assert!(!note(&mut v, 1050, LOOP_SECS, LOOP_EXITS));
        assert!(note(&mut v, 1119, LOOP_SECS, LOOP_EXITS), "3 within 119 s");
        let mut v = vec![1000, 1050];
        assert!(!note(&mut v, 1120, LOOP_SECS, LOOP_EXITS), "the first one is 120 s old: out");
        assert_eq!(v, [1050, 1120]);
        // A clock that went backwards drops the future entries instead of counting them.
        let mut v = vec![5000, 5001];
        assert!(!note(&mut v, 1000, LOOP_SECS, LOOP_EXITS));
        assert_eq!(v, [1000]);
        // Explorer: two restarts in two minutes.
        let mut v = Vec::new();
        assert!(!note(&mut v, 10, 120, 2));
        assert!(note(&mut v, 100, 120, 2));
    }

    #[test]
    fn exit_counter_is_not_a_reason() {
        let d = std::env::temp_dir().join(format!("islet-crash-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(EXITS), "1764680000").unwrap();
        assert_eq!(recent_reason(&d), None, "the counter alone is no report");
        fs::write(d.join("2026-01-01_00-00-00.txt"), "panic: boom\r\nIslet 0\r\n").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        fs::write(d.join(EXITS), "1764680000 1764680001").unwrap(); // newer than the report
        assert_eq!(recent_reason(&d).as_deref(), Some("panic: boom"));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn exit_code_names() {
        assert_eq!(code_text(0xC000_0005), "0xC0000005 (access violation)");
        assert_eq!(code_text(0xFFFF_FFFF), "0xFFFFFFFF (ended by another program)");
        assert_eq!(code_text(1), "0x00000001 (stopped, see the log)");
        assert_eq!(code_text(0x1234), "0x00001234");
    }

    #[test]
    fn handle_args() {
        assert_eq!(handle_arg(Some(&"1234".to_string())).map(|h| h.0 as isize), Some(1234));
        assert!(handle_arg(Some(&"0".to_string())).is_none());
        assert!(handle_arg(Some(&"x".to_string())).is_none());
        assert!(handle_arg(None).is_none());
    }

    #[test]
    fn tail_keeps_last_lines() {
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc");
        assert_eq!(tail("a\nb\nc", 2), "b\nc");
        assert_eq!(tail("a\nb", 5), "a\nb");
        assert_eq!(tail("", 200), "");
    }
}
