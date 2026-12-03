#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Islet: a notch-style island for Windows 10/11. See ARCHITECTURE.md for the module contract.
//! main: the `--watchdog` companion (crash.rs), single instance (argv forwarding), DPI awareness, COM (STA),
//! panic hook -> log + crash report, then `app::run`.

mod app;
mod crash;
mod event;
mod first_run;
mod gfx;
mod huds;
mod i18n;
mod island;
mod links;
mod log;
mod services;
mod settings;
mod settings_ui;
mod shell;
mod taskbar;
mod uninstall;
mod widgets;
mod window;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::core::w;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // The watchdog companion: no log file, GPU or COM until it has something to report.
    if args.first().is_some_and(|a| a == "--watchdog") {
        crash::watchdog(&args[1..]);
        return;
    }
    // The setup's uninstaller: remove what Islet added outside its folders, then exit (uninstall.rs).
    if args.first().is_some_and(|a| a == uninstall::CLEANUP_ARG) {
        uninstall::leftovers();
        return;
    }
    // The styler's one-shot attach helper (services/xaml_attach.rs).
    if let Some(code) = services::xaml_attach::child(&args) {
        std::process::exit(code);
    }
    log::init();
    std::panic::set_hook(Box::new(|p| {
        let reason = format!("panic: {}", p.to_string().replace('\n', " "));
        log_warn!("{reason}");
        crash::report(&reason);
    }));

    // Held for the process lifetime; a second launch forwards its argv and exits.
    let mutex = unsafe { CreateMutexW(None, false, w!("Local\\Islet.SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if shell::forward_argv(&args) {
            return;
        }
        log_warn!("another instance holds the mutex but has no window; starting anyway");
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        services::update::set_app_id();
        // OLE STA: WebView2 and drag & drop (RegisterDragDrop needs OleInitialize). Service threads use MTA.
        if let Err(e) = OleInitialize(None) {
            log_warn!("ole: {e}");
        }
    }
    match app::run(args) {
        Ok(Some(safe)) => {
            // The new instance must not find our mutex and forward its argv to us.
            if let Ok(m) = mutex {
                let _ = unsafe { windows::Win32::Foundation::CloseHandle(m) };
            }
            crash::spawn_islet(safe);
        }
        Ok(None) => {}
        Err(e) => {
            log_warn!("fatal: {e}");
            std::process::exit(1);
        }
    }
}
