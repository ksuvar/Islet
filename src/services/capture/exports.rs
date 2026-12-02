//! Export-folder watcher: an overlapped `ReadDirectoryChangesW` for every folder in `tools.export_folders`,
//! completed on the shared system wait thread (no thread of its own, 0 % CPU while nothing is written).
//! A file being written reports `capture.export` (its path), at most twice a second per file; the UI side
//! (`Export`) follows its growth with a 1 s timer only while the pill shows.

use crate::event::{Event, Sender};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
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

/// `Event::Custom` from the wait thread after a completed read: call [`Watcher::rearm`] on the main thread.
/// Reads are issued only there, because Windows cancels a thread's pending I/O when that thread exits, and a
/// pool wait thread may exit.
pub const REARM: &str = "capture.export_rearm";

/// The running watcher: one overlapped read per folder, completed on the shared system wait thread
/// (no thread of its own). Dropping it cancels the reads.
pub struct Watcher {
    dirs: Vec<(super::super::wait::Wait, Arc<Mutex<Dir>>)>,
}

impl Watcher {
    pub fn start(dirs: Vec<PathBuf>, out: Sender) -> Option<Watcher> {
        let sent: Arc<Mutex<HashMap<PathBuf, Instant>>> = Arc::default();
        let mut w = Watcher { dirs: Vec::new() };
        for p in dirs {
            let Some(d) = Dir::open(p) else { continue };
            let ev = d.ov.hEvent;
            let d = Arc::new(Mutex::new(d));
            let (d2, sent, out) = (d.clone(), sent.clone(), out.clone());
            match super::super::wait::Wait::on(ev, move || completed(&d2, &sent, &out)) {
                Ok(wait) if lock(&d).arm() => w.dirs.push((wait, d)),
                _ => crate::log_warn!("capture: cannot watch {}", lock(&d).path.display()),
            }
        }
        (!w.dirs.is_empty()).then_some(w)
    }

    /// Issues the next read for every folder whose read completed (main thread, see [`REARM`]).
    pub fn rearm(&self) {
        for (_, d) in &self.dirs {
            let mut d = lock(d);
            if !d.armed {
                d.arm();
            }
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        for (wait, d) in self.dirs.drain(..) {
            // Unregister first, so the cancelled read's signal is left for GetOverlappedResult below.
            drop(wait);
            let d = lock(&d);
            if !d.armed {
                continue;
            }
            unsafe {
                let _ = CancelIoEx(d.h, Some(&*d.ov));
                let mut b = 0u32;
                // Wait for the cancelled read so the kernel is done with the buffer before it is freed.
                let _ = GetOverlappedResult(d.h, &*d.ov, &mut b, true);
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Dir {
    path: PathBuf,
    h: HANDLE,
    ov: Box<OVERLAPPED>,
    buf: Box<[u32; 4096]>,
    /// A read is issued (and must be cancelled and waited for before the buffer is freed).
    armed: bool,
}

// SAFETY: the handles are process-wide; the OVERLAPPED and buffer are boxed and only touched under the Mutex.
unsafe impl Send for Dir {}

impl Dir {
    fn open(path: PathBuf) -> Option<Dir> {
        let h = unsafe {
            CreateFileW(
                &HSTRING::from(path.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;
        // Manual reset: the wait thread sees it once per completion because `arm` resets it for the next read.
        let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else {
            unsafe {
                let _ = CloseHandle(h);
            }
            return None;
        };
        Some(Dir { path, h, ov: Box::new(OVERLAPPED { hEvent: ev, ..Default::default() }), buf: Box::new([0; 4096]), armed: false })
    }

    fn arm(&mut self) -> bool {
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let len = size_of_val(&*self.buf) as u32;
        unsafe {
            let _ = ResetEvent(self.ov.hEvent);
            self.armed = ReadDirectoryChangesW(self.h, self.buf.as_mut_ptr() as _, len, false, filter, None, Some(&mut *self.ov), None).is_ok();
        }
        self.armed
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

impl Drop for Dir {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.ov.hEvent);
            let _ = CloseHandle(self.h);
        }
    }
}

/// On the wait thread when a folder's read completed: report written files (at most twice a second each),
/// then ask the main thread to read again.
fn completed(d: &Mutex<Dir>, sent: &Mutex<HashMap<PathBuf, Instant>>, out: &Sender) {
    let mut d = lock(d);
    let mut bytes = 0u32;
    // A failed read (e.g. too many changes at once) reports nothing; the next read still follows.
    if unsafe { GetOverlappedResult(d.h, &*d.ov, &mut bytes, false) }.is_err() {
        bytes = 0;
    }
    let now = Instant::now();
    let mut sent = lock(sent);
    for p in d.names(bytes as usize) {
        if ignored(&p) || sent.get(&p).is_some_and(|t| now.duration_since(*t) < Duration::from_millis(500)) {
            continue;
        }
        sent.insert(p.clone(), now);
        out.send(Event::Custom("capture.export", p.to_string_lossy().into()));
    }
    sent.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
    // Manual-reset event: reset it so the wait thread does not fire again for this completion.
    unsafe {
        let _ = ResetEvent(d.ov.hEvent);
    }
    d.armed = false;
    out.send(Event::Custom(REARM, serde_json::Value::Null));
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

    /// The thread-less watcher reports a written file, keeps watching after a report, and stops cleanly.
    #[test]
    fn watcher_reports_files_from_the_wait_thread() {
        let dir = std::env::temp_dir().join(format!("islet-exports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let w = Watcher::start(vec![dir.clone()], Sender::new(tx, HWND::default())).expect("watching");
        let next = || loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("an event") {
                Event::Custom("capture.export", v) => break v.as_str().unwrap_or_default().to_string(),
                Event::Custom(REARM, _) => w.rearm(),
                _ => continue,
            }
        };
        std::fs::write(dir.join("a.mp4"), b"x").unwrap();
        assert!(next().ends_with("a.mp4"));
        std::fs::write(dir.join("b.mov"), b"y").unwrap();
        assert!(next().ends_with("b.mov"));
        drop(w);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
