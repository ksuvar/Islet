//! Export-folder watcher: one thread blocked in `WaitForMultipleObjects` on overlapped
//! `ReadDirectoryChangesW` for every folder in `tools.export_folders` (0 % CPU while nothing is written).
//! A file being written reports `capture.export` (its path), at most twice a second per file; the UI side
//! (`Export`) follows its growth with a 1 s timer only while the pill shows.

use crate::event::{Event, Sender};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::*;

/// No growth for this long = the export finished.
pub const QUIET: Duration = Duration::from_secs(4);

/// "a; b;c" -> existing folders.
pub fn folders(setting: &str) -> Vec<PathBuf> {
    setting.split(';').map(str::trim).filter(|s| !s.is_empty()).map(PathBuf::from).filter(|p| p.is_dir()).collect()
}

/// Files never worth a pill (hidden/temporary names).
pub fn ignored(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    name.is_empty() || name.starts_with('.') || name.starts_with('~') || matches!(ext.as_str(), "tmp" | "temp" | "lock" | "log" | "ini" | "db")
}

/// A file being written: growth, speed and time since it was first seen.
pub struct Export {
    pub path: PathBuf,
    pub started: Instant,
    pub size: u64,
    first: u64,
    grew: Instant,
}

impl Export {
    pub fn new(path: PathBuf, size: u64, now: Instant) -> Self {
        Self { path, started: now, size, first: size, grew: now }
    }

    pub fn update(&mut self, size: u64, now: Instant) {
        if size != self.size {
            self.size = size;
            self.grew = now;
        }
    }

    /// Bytes per second since it was first seen.
    pub fn speed(&self, now: Instant) -> f64 {
        let s = now.duration_since(self.started).as_secs_f64();
        if s < 0.5 { 0.0 } else { self.size.saturating_sub(self.first) as f64 / s }
    }

    /// Seconds from first sight to the last growth (the render time as far as we saw it).
    pub fn render_secs(&self) -> u64 {
        self.grew.duration_since(self.started).as_secs()
    }

    pub fn done(&self, now: Instant) -> bool {
        now.duration_since(self.grew) >= QUIET
    }
}

/// "742 KB", "18.4 MB", "1.27 GB".
pub fn human_size(b: f64) -> String {
    match b {
        _ if b >= 1e9 => format!("{:.2} GB", b / 1e9),
        _ if b >= 1e6 => format!("{:.1} MB", b / 1e6),
        _ => format!("{:.0} KB", (b / 1e3).max(if b > 0.0 { 1.0 } else { 0.0 })),
    }
}

/// The running watcher thread; dropping it stops the thread.
pub struct Watcher {
    stop: HANDLE,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watcher {
    pub fn start(dirs: Vec<PathBuf>, out: Sender) -> Option<Watcher> {
        if dirs.is_empty() {
            return None;
        }
        let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let s = stop.0 as isize;
        let thread = std::thread::Builder::new().name("capture.exports".into()).spawn(move || watch(&dirs, HANDLE(s as _), &out));
        match thread {
            Ok(t) => Some(Watcher { stop, thread: Some(t) }),
            Err(e) => {
                crate::log_warn!("capture: export watcher not started: {e}");
                unsafe {
                    let _ = CloseHandle(stop);
                }
                None
            }
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        unsafe {
            let _ = SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = CloseHandle(self.stop);
        }
    }
}

struct Dir {
    path: PathBuf,
    h: HANDLE,
    ov: Box<OVERLAPPED>,
    buf: Box<[u32; 4096]>,
}

impl Dir {
    fn arm(&mut self) -> bool {
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let len = size_of_val(&*self.buf) as u32;
        unsafe { ReadDirectoryChangesW(self.h, self.buf.as_mut_ptr() as _, len, false, filter, None, Some(&mut *self.ov), None) }.is_ok()
    }

    /// Paths named in the completed buffer (created / written / renamed-to).
    fn names(&self, bytes: usize) -> Vec<PathBuf> {
        let base = self.buf.as_ptr() as *const u8;
        let mut out = Vec::new();
        let mut off = 0usize;
        while off + size_of::<FILE_NOTIFY_INFORMATION>() <= bytes {
            let info = unsafe { &*(base.add(off) as *const FILE_NOTIFY_INFORMATION) };
            let n = info.FileNameLength as usize / 2;
            let name = unsafe { std::slice::from_raw_parts(info.FileName.as_ptr(), n) };
            if matches!(info.Action, FILE_ACTION_ADDED | FILE_ACTION_MODIFIED | FILE_ACTION_RENAMED_NEW_NAME) {
                out.push(self.path.join(String::from_utf16_lossy(name)));
            }
            if info.NextEntryOffset == 0 {
                break;
            }
            off += info.NextEntryOffset as usize;
        }
        out
    }
}

fn watch(dirs: &[PathBuf], stop: HANDLE, out: &Sender) {
    let mut ds: Vec<Dir> = Vec::new();
    for p in dirs {
        let h = unsafe {
            CreateFileW(
                &HSTRING::from(p.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        };
        let Ok(h) = h else { continue };
        let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else {
            unsafe {
                let _ = CloseHandle(h);
            }
            continue;
        };
        let mut d = Dir { path: p.clone(), h, ov: Box::new(OVERLAPPED { hEvent: ev, ..Default::default() }), buf: Box::new([0; 4096]) };
        if d.arm() {
            ds.push(d);
        } else {
            unsafe {
                let _ = CloseHandle(ev);
                let _ = CloseHandle(h);
            }
        }
    }
    let mut sent: HashMap<PathBuf, Instant> = HashMap::new();
    loop {
        let mut handles = vec![stop];
        handles.extend(ds.iter().map(|d| d.ov.hEvent));
        let i = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) }.0 as usize;
        if i == 0 || i >= handles.len() {
            break;
        }
        let d = &mut ds[i - 1];
        let mut bytes = 0u32;
        let ok = unsafe { GetOverlappedResult(d.h, &*d.ov, &mut bytes, false) }.is_ok();
        unsafe {
            let _ = windows::Win32::System::Threading::ResetEvent(d.ov.hEvent);
        }
        if ok {
            let now = Instant::now();
            for p in d.names(bytes as usize) {
                if ignored(&p) || sent.get(&p).is_some_and(|t| now.duration_since(*t) < Duration::from_millis(500)) {
                    continue;
                }
                sent.insert(p.clone(), now);
                out.send(Event::Custom("capture.export", p.to_string_lossy().into()));
            }
            sent.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
        }
        if !d.arm() {
            break;
        }
    }
    for d in ds {
        unsafe {
            let _ = CancelIoEx(d.h, Some(&*d.ov));
            let mut b = 0u32;
            // Wait for the cancelled read so the kernel is done with the buffer before it is freed.
            let _ = GetOverlappedResult(d.h, &*d.ov, &mut b, true);
            let _ = CloseHandle(d.ov.hEvent);
            let _ = CloseHandle(d.h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_finishes_after_quiet_period() {
        let t0 = Instant::now();
        let mut e = Export::new("a.mp4".into(), 1_000_000, t0);
        e.update(3_000_000, t0 + Duration::from_secs(2));
        assert!((e.speed(t0 + Duration::from_secs(2)) - 1_000_000.0).abs() < 1.0);
        assert!(!e.done(t0 + Duration::from_secs(5)));
        assert!(e.done(t0 + Duration::from_secs(6)));
        e.update(3_000_000, t0 + Duration::from_secs(7));
        assert!(e.done(t0 + Duration::from_secs(7)), "same size is no growth");
    }

    #[test]
    fn names_and_sizes() {
        assert!(ignored(Path::new("C:/x/~render.mp4")));
        assert!(ignored(Path::new("C:/x/a.tmp")));
        assert!(!ignored(Path::new("C:/x/final cut.mov")));
        assert_eq!(human_size(742_000.0), "742 KB");
        assert_eq!(human_size(18_400_000.0), "18.4 MB");
        assert_eq!(human_size(1_270_000_000.0), "1.27 GB");
        assert_eq!(human_size(10.0), "1 KB");
        assert!(folders(" ; ;").is_empty());
    }
}
