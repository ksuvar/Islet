//! Append-only log at `%APPDATA%\Islet\islet.log` (rotated to `islet.log.1` at 1 MB).
//! `ISLET_TRACE=1` (alias `ADA_TRACE=1`) additionally enables `trace!` lines (island states, window rects, hover, frames).

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static FILE: Mutex<Option<File>> = Mutex::new(None);
static TRACE: AtomicBool = AtomicBool::new(false);
const MAX: u64 = 1 << 20;

/// `%APPDATA%\Islet` (created on first use). Settings, log and WebView2 data live here.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("Islet");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn path() -> PathBuf {
    data_dir().join("islet.log")
}

pub fn init() {
    let on = |k: &str| std::env::var(k).is_ok_and(|v| v == "1");
    TRACE.store(on("ISLET_TRACE") || on("ADA_TRACE"), Ordering::Relaxed);
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = open();
}

fn open() -> Option<File> {
    let p = path();
    if fs::metadata(&p).is_ok_and(|m| m.len() > MAX) {
        let _ = fs::rename(&p, p.with_extension("log.1"));
    }
    OpenOptions::new().create(true).append(true).open(p).ok()
}

pub fn tracing() -> bool {
    TRACE.load(Ordering::Relaxed)
}

pub fn write(level: &str, msg: std::fmt::Arguments) {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    // Formatted before locking: a panic inside an argument's Display then reaches the panic hook (which
    // logs) without this thread already holding the lock.
    let line = format!("{:02}:{:02}:{:02}.{:03} {level} {msg}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
    let mut g = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if g.as_ref().and_then(|f| f.metadata().ok()).is_some_and(|m| m.len() > MAX) {
        *g = None;
        *g = open();
    }
    if let Some(f) = g.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

#[macro_export]
macro_rules! log_info { ($($a:tt)*) => { $crate::log::write("INFO ", format_args!($($a)*)) } }
#[macro_export]
macro_rules! log_warn { ($($a:tt)*) => { $crate::log::write("WARN ", format_args!($($a)*)) } }
/// Only written when `ISLET_TRACE=1`; arguments are not evaluated otherwise.
#[macro_export]
macro_rules! trace { ($($a:tt)*) => { if $crate::log::tracing() { $crate::log::write("TRACE", format_args!($($a)*)) } } }
