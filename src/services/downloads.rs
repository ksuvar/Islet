//! Downloads folder watcher: browsers write `name.crdownload` / `name.part` / ... while downloading and
//! rename it to the final name when done. `ReadDirectoryChangesW` (overlapped, signalled through the system wait
//! thread) reports those changes; nothing is polled.
//!
//! Sends `Event::Custom("downloads", {"active": [[name, bytes], ...], "done": name | null})`, at most once a
//! second while only sizes change (structure changes and completions go out at once).

use super::wait::Wait;
use super::{ServiceCtx, call};
use crate::event::{Event, Sender};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, ERROR_IO_INCOMPLETE, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::CreateEventW;
use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{HSTRING, Result};

pub const ID: &str = "downloads";
const PARTIAL: &[&str] = &[".crdownload", ".part", ".partial", ".download", ".opdownload"];

/// The final name for a browser's in-progress file, or None when `name` is not one.
pub fn partial(name: &str) -> Option<&str> {
    let lower = name.to_ascii_lowercase();
    PARTIAL.iter().find(|x| lower.ends_with(*x) && lower.len() > x.len()).map(|x| &name[..name.len() - x.len()])
}

/// In-progress downloads by file name (pure bookkeeping, fed with directory change records).
#[derive(Default, Debug)]
pub struct Tracker {
    pub active: Vec<(String, u64)>,
    renamed_from: Option<String>,
}

impl Tracker {
    /// Applies one change record. Returns (the active set changed shape, a finished download's final name).
    pub fn apply(&mut self, action: FILE_ACTION, name: &str, size: impl Fn(&str) -> u64) -> (bool, Option<String>) {
        let pos = |t: &Self, n: &str| t.active.iter().position(|(a, _)| a == n);
        match action {
            FILE_ACTION_ADDED | FILE_ACTION_MODIFIED if partial(name).is_some() => {
                let bytes = size(name);
                match pos(self, name) {
                    Some(i) => {
                        self.active[i].1 = bytes;
                        (false, None)
                    }
                    None => {
                        self.active.push((name.to_string(), bytes));
                        (true, None)
                    }
                }
            }
            FILE_ACTION_REMOVED => match pos(self, name) {
                Some(i) => {
                    self.active.remove(i);
                    (true, None)
                }
                None => (false, None),
            },
            FILE_ACTION_RENAMED_OLD_NAME => {
                self.renamed_from = Some(name.to_string());
                (false, None)
            }
            FILE_ACTION_RENAMED_NEW_NAME => {
                let old = self.renamed_from.take().and_then(|o| pos(self, &o));
                match (old, partial(name).is_some()) {
                    (Some(i), true) => {
                        self.active[i].0 = name.to_string();
                        (true, None)
                    }
                    (Some(i), false) => {
                        self.active.remove(i);
                        (true, Some(name.to_string()))
                    }
                    (None, true) => {
                        self.active.push((name.to_string(), size(name)));
                        (true, None)
                    }
                    (None, false) => (false, None),
                }
            }
            _ => (false, None),
        }
    }
}

/// (action, file name) records of a `ReadDirectoryChangesW` buffer.
pub fn records(buf: &[u8]) -> Vec<(FILE_ACTION, String)> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 12 <= buf.len() {
        let u32_at = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let (next, action, len) = (u32_at(at) as usize, u32_at(at + 4), u32_at(at + 8) as usize);
        let Some(name) = buf.get(at + 12..at + 12 + len) else { break };
        let wide: Vec<u16> = name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        out.push((FILE_ACTION(action), String::from_utf16_lossy(&wide)));
        if next == 0 {
            break;
        }
        at += next;
    }
    out
}

struct Watch {
    dir: PathBuf,
    handle: HANDLE,
    /// Auto-reset, owned here (not by the Wait) so it outlives the Wait: a cancelled read signals it after
    /// the Wait is gone, and nothing but `GetOverlappedResult` in `drop` can consume that signal.
    event: HANDLE,
    ov: Box<OVERLAPPED>,
    /// DWORD-aligned, as the API requires.
    buf: Box<[u32; 8192]>,
    wait: Option<Wait>,
    /// A read is issued (cancel and wait for it before the buffer is freed).
    armed: bool,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // Unregister first: a registered wait could take the cancelled read's signal and the wait below would hang.
        self.wait = None;
        unsafe {
            if self.armed {
                // Cancel and wait for the read so the kernel never writes into freed memory.
                let _ = CancelIoEx(self.handle, Some(&*self.ov));
                let mut n = 0;
                let _ = GetOverlappedResult(self.handle, &*self.ov, &mut n, true);
            }
            let _ = CloseHandle(self.handle);
            let _ = CloseHandle(self.event);
        }
    }
}

impl Watch {
    /// Issues the next read. Runs on the service thread only (a thread's pending reads die with it).
    fn arm(&mut self) -> Result<()> {
        *self.ov = OVERLAPPED { hEvent: self.event, ..Default::default() };
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let len = size_of_val(&*self.buf) as u32;
        let r = unsafe { ReadDirectoryChangesW(self.handle, self.buf.as_mut_ptr() as _, len, false, filter, None, Some(&mut *self.ov), None) };
        self.armed = r.is_ok();
        r
    }
}

fn downloads_dir() -> Result<PathBuf> {
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        Ok(PathBuf::from(s.unwrap_or_default()))
    }
}

#[derive(Default)]
pub struct Downloads {
    out: Option<Sender>,
    watch: Option<Watch>,
    track: Tracker,
    sent: Option<Instant>,
}

impl super::Service for Downloads {
    fn start(&mut self, ctx: &ServiceCtx) -> Result<()> {
        self.out = Some(ctx.out.clone());
        let dir = downloads_dir()?;
        let handle = unsafe {
            CreateFileW(
                &HSTRING::from(dir.as_os_str()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )?
        };
        let event = match unsafe { CreateEventW(None, false, false, None) } {
            Ok(e) => e,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(handle);
                }
                return Err(e);
            }
        };
        // From here on dropping `w` closes both handles.
        let mut w = Watch { dir, handle, event, ov: Box::default(), buf: Box::new([0; 8192]), wait: None, armed: false };
        w.wait = Some(Wait::on(event, || call::<Downloads>(ID, |d| d.changed()))?);
        w.arm()?;
        self.watch = Some(w);
        Ok(())
    }

    fn stop(&mut self) {
        self.watch = None;
        if !self.track.active.is_empty() {
            self.track = Tracker::default();
            self.send(None);
        }
    }
}

impl Downloads {
    fn changed(&mut self) {
        let Some(w) = &mut self.watch else { return };
        let mut n = 0u32;
        match unsafe { GetOverlappedResult(w.handle, &*w.ov, &mut n, false) } {
            Ok(()) => {}
            // A stale call (the read was re-issued since): nothing completed yet.
            Err(e) if e.code() == ERROR_IO_INCOMPLETE.to_hresult() => return,
            Err(e) => {
                // The read ended without data (folder gone, ...): stop rather than re-read in a loop.
                w.armed = false;
                crate::log_warn!("downloads: read failed: {e}");
                self.watch = None;
                return;
            }
        }
        w.armed = false;
        let bytes = unsafe { std::slice::from_raw_parts(w.buf.as_ptr() as *const u8, (n as usize).min(size_of_val(&*w.buf))) };
        let recs = records(bytes);
        let dir = w.dir.clone();
        if let Err(e) = w.arm() {
            crate::log_warn!("downloads: re-arm failed: {e}");
            self.watch = None;
        }
        let size = |name: &str| std::fs::metadata(dir.join(name)).map(|m| m.len()).unwrap_or(0);
        let (mut shape, mut done) = (false, Vec::new());
        for (action, name) in recs {
            let (s, d) = self.track.apply(action, &name, size);
            shape |= s;
            done.extend(d);
        }
        let due = self.sent.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
        if shape || !done.is_empty() || (due && !self.track.active.is_empty()) {
            if done.is_empty() {
                self.send(None);
            }
            for d in done {
                self.send(Some(d));
            }
        }
    }

    fn send(&mut self, done: Option<String>) {
        self.sent = Some(Instant::now());
        let active: Vec<(String, u64)> = self.track.active.iter().map(|(n, b)| (partial(n).unwrap_or(n).to_string(), *b)).collect();
        if let Some(o) = &self.out {
            o.send(Event::Custom("downloads", serde_json::json!({ "active": active, "done": done })));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_names() {
        assert_eq!(partial("a.zip.crdownload"), Some("a.zip"));
        assert_eq!(partial("a.zip.PART"), Some("a.zip"));
        assert_eq!(partial(".part"), None);
        assert_eq!(partial("a.zip"), None);
    }

    #[test]
    fn chrome_and_firefox_flows() {
        let sz = |_: &str| 10u64;
        let mut t = Tracker::default();
        // Chrome: temp name, renamed to the real partial name, grows, renamed to the final name.
        assert_eq!(t.apply(FILE_ACTION_ADDED, "Unconfirmed 1.crdownload", sz), (true, None));
        t.apply(FILE_ACTION_RENAMED_OLD_NAME, "Unconfirmed 1.crdownload", sz);
        assert_eq!(t.apply(FILE_ACTION_RENAMED_NEW_NAME, "a.zip.crdownload", sz), (true, None));
        assert_eq!(t.apply(FILE_ACTION_MODIFIED, "a.zip.crdownload", |_| 20), (false, None));
        assert_eq!(t.active, vec![("a.zip.crdownload".to_string(), 20)]);
        t.apply(FILE_ACTION_RENAMED_OLD_NAME, "a.zip.crdownload", sz);
        assert_eq!(t.apply(FILE_ACTION_RENAMED_NEW_NAME, "a.zip", sz), (true, Some("a.zip".into())));
        assert!(t.active.is_empty());
        // Firefox placeholder is ignored; a removed partial is a cancel.
        assert_eq!(t.apply(FILE_ACTION_ADDED, "b.iso", sz), (false, None));
        t.apply(FILE_ACTION_ADDED, "b.iso.part", sz);
        assert_eq!(t.apply(FILE_ACTION_REMOVED, "b.iso.part", sz), (true, None));
        assert!(t.active.is_empty());
        // Unrelated renames do nothing.
        t.apply(FILE_ACTION_RENAMED_OLD_NAME, "x.txt", sz);
        assert_eq!(t.apply(FILE_ACTION_RENAMED_NEW_NAME, "y.txt", sz), (false, None));
    }

    #[test]
    fn parses_records() {
        let mut b = Vec::new();
        let name: Vec<u8> = "a.part".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let first_len = 12 + name.len() + 2; // padded to a DWORD boundary
        b.extend((first_len as u32).to_le_bytes());
        b.extend(1u32.to_le_bytes());
        b.extend((name.len() as u32).to_le_bytes());
        b.extend(&name);
        b.extend([0, 0]);
        b.extend(0u32.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.extend("z".encode_utf16().flat_map(|u| u.to_le_bytes()));
        let r = records(&b);
        assert_eq!(r, vec![(FILE_ACTION_ADDED, "a.part".to_string()), (FILE_ACTION_REMOVED, "z".to_string())]);
        assert!(records(&[1, 2, 3]).is_empty());
    }
}
