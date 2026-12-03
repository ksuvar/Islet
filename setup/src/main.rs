#![cfg_attr(not(test), windows_subsystem = "windows")]
//! islet-setup: Islet's per-user installer (one window, no admin rights) and uninstaller.
//!   islet-setup.exe                 the setup window
//!   islet-setup.exe /S [/D=<dir>]   silent install or in-place upgrade, then starts Islet (used by updates;
//!                                   never passes the first-run choices)
//!   islet-setup.exe /uninstall [/S] [/KEEPSETTINGS=0|1]
//!                                   Settings > Apps; asks whether to keep settings unless /S or /KEEPSETTINGS

mod install;
mod logic;
mod text;
mod ui;
mod webview;

use text::t;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, w};

fn message(text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(text), w!("Islet Desktop"), style) }
}

fn silent_install(dir: Option<String>) -> i32 {
    let dir = match logic::validate_dir(&dir.unwrap_or_else(install::default_dir), &install::windir()) {
        Ok(d) => d,
        Err(_) => return 2,
    };
    let (desktop, startup) = install::previous_choices();
    // A file still in use is moved aside (install::put), so a slow quit does not stop the upgrade.
    install::close_islet(std::time::Duration::from_secs(15));
    let r = install::install(&install::Options { dir: dir.clone(), desktop, startup });
    // Start Islet either way: the old version is still there when the upgrade failed.
    let _ = install::launch(&dir, &[]);
    if r.is_ok() { 0 } else { 1 }
}

fn uninstall(dir: &str, silent: bool, keep_settings: Option<bool>) -> i32 {
    // The copy in the install folder that started us is about to exit.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let keep = keep_settings.unwrap_or(silent) || keep_settings.is_none() && {
        let q = format!("{}\n\n{}", t("keep_settings"), t("keep_settings_body"));
        match message(&q, MB_YESNOCANCEL | MB_ICONQUESTION) {
            IDCANCEL => {
                install::delete_self_later();
                return 1;
            }
            r => r == IDYES,
        }
    };
    if !install::close_islet(std::time::Duration::from_secs(15)) {
        if !silent {
            message(t("not_closed"), MB_OK | MB_ICONWARNING);
        }
        install::delete_self_later();
        return 1;
    }
    let r = install::uninstall(dir, keep);
    if !silent {
        match &r {
            Ok(()) => message(t("removed"), MB_OK | MB_ICONINFORMATION),
            Err(e) => message(e, MB_OK | MB_ICONWARNING),
        };
    }
    install::delete_self_later();
    if r.is_ok() { 0 } else { 1 }
}

fn main() {
    let args = logic::parse_args(&std::env::args().skip(1).collect::<Vec<_>>());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let code = if let Some(dir) = &args.uninstall_from {
        uninstall(dir, args.silent, args.keep_settings)
    } else if args.uninstall {
        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.display().to_string())).unwrap_or_default();
        if install::relaunch_from_temp(&dir, args.silent, args.keep_settings) { 0 } else { 1 }
    } else if args.silent {
        silent_install(args.dir)
    } else {
        ui::run(args.dir)
    };
    std::process::exit(code);
}
