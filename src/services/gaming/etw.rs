//! FPS source: a real-time ETW session in our own process with the Microsoft-Windows-DXGI and
//! Microsoft-Windows-DxgKrnl present events (the PresentMon method). Completely passive: no game process is
//! opened, injected or hooked; Windows itself reports every present to the session.
//!
//! The session runs only while someone wants it (the strip showing FPS, or a short probe that classifies a
//! fullscreen window) and is stopped as soon as nobody does; its consumer thread ends with it.
//! Starting a session needs admin rights or membership in "Performance Log Users" (`perm.rs`).

use super::frames::{self, Frames};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU8, Ordering};
use windows::Win32::Foundation::*;
use windows::Win32::System::Diagnostics::Etw::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::*;

const NAME: &str = "Islet.Gaming";
const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
/// DXGI "Events" keyword (Present_Start and friends).
const KW_DXGI: u64 = 0x2;
/// DxgKrnl "Present" keyword: present, flip and history events only (not the scheduler firehose).
const KW_DXGKRNL: u64 = 0x800_0000;

/// Who wants the session (bit mask).
pub const FOR_STRIP: u8 = 1;
pub const FOR_PROBE: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    Running,
    /// No permission (not admin, not in Performance Log Users, or not signed in again since).
    Denied,
    Failed,
}

static STATE: AtomicU8 = AtomicU8::new(0);
/// Present timestamps per process id, filled by the consumer thread.
static STORE: Mutex<Option<HashMap<u32, Frames>>> = Mutex::new(None);

thread_local! {
    /// UI thread: who wants the session, and its control handle while it runs.
    static WANT: Cell<u8> = const { Cell::new(0) };
    static HANDLE: Cell<u64> = const { Cell::new(0) };
}

pub fn state() -> State {
    match STATE.load(Ordering::Relaxed) {
        1 => State::Running,
        2 => State::Denied,
        3 => State::Failed,
        _ => State::Off,
    }
}

fn set_state(s: State) {
    STATE.store(s as u8, Ordering::Relaxed);
}

/// (QPC now, QPC ticks per second).
fn qpc() -> (i64, i64) {
    static FREQ: OnceLock<i64> = OnceLock::new();
    let freq = *FREQ.get_or_init(|| {
        let mut f = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut f);
        }
        f.max(1)
    });
    let mut now = 0;
    unsafe {
        let _ = QueryPerformanceCounter(&mut now);
    }
    (now, freq)
}

/// Mean FPS of process `pid` over its last second of presents; None when it did not present lately or the
/// session is not running.
pub fn fps(pid: u32) -> Option<f32> {
    let (now, freq) = qpc();
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let map = g.as_mut()?;
    // Forget processes that stopped presenting (closed windows, finished games).
    map.retain(|_, f| now - f.newest < 5 * freq);
    map.get(&pid)?.fps(now, freq, freq, 3 * freq)
}

/// Turns `who`'s interest on or off; the session starts with the first and stops with the last.
/// Returns the state after the change (Denied when the permission is missing).
pub fn want(who: u8, on: bool) -> State {
    let before = WANT.get();
    let after = if on { before | who } else { before & !who };
    WANT.set(after);
    match (before != 0, after != 0) {
        (false, true) => start(),
        (true, false) => stop(),
        _ => {}
    }
    state()
}

/// EVENT_TRACE_PROPERTIES followed by room for the session name (StartTrace copies it there).
#[repr(C)]
struct Props {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 32],
}

fn props() -> Props {
    let mut b = Props { p: EVENT_TRACE_PROPERTIES::default(), name: [0; 32] };
    b.p.Wnode.BufferSize = size_of::<Props>() as u32;
    b.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    b.p.Wnode.ClientContext = 1; // QPC timestamps
    b.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    b.p.FlushTimer = 1; // seconds: events reach us at most ~1 s late
    b.p.BufferSize = 32; // KB
    b.p.MinimumBuffers = 4;
    b.p.MaximumBuffers = 16;
    b.p.LoggerNameOffset = std::mem::offset_of!(Props, name) as u32;
    b
}

fn stop_by_name() {
    let mut p = props();
    unsafe {
        let _ = ControlTraceW(CONTROLTRACE_HANDLE::default(), &HSTRING::from(NAME), &mut p.p, EVENT_TRACE_CONTROL_STOP);
    }
}

fn start() {
    let name = HSTRING::from(NAME);
    let mut h = CONTROLTRACE_HANDLE::default();
    let mut p = props();
    let mut r = unsafe { StartTraceW(&mut h, &name, &mut p.p) };
    if r == ERROR_ALREADY_EXISTS {
        // Left over from a crashed run: real-time sessions outlive their process.
        stop_by_name();
        p = props();
        r = unsafe { StartTraceW(&mut h, &name, &mut p.p) };
    }
    if r != ERROR_SUCCESS {
        let denied = r == ERROR_ACCESS_DENIED;
        crate::log_warn!("gaming: ETW session not started ({})", r.0);
        set_state(if denied { State::Denied } else { State::Failed });
        return;
    }
    let level = TRACE_LEVEL_INFORMATION as u8;
    let code = EVENT_CONTROL_CODE_ENABLE_PROVIDER.0;
    let ok = unsafe {
        let a = EnableTraceEx2(h, &DXGI, code, level, KW_DXGI, 0, 0, None);
        let b = EnableTraceEx2(h, &DXGKRNL, code, level, KW_DXGKRNL, 0, 0, None);
        a == ERROR_SUCCESS || b == ERROR_SUCCESS
    };
    if !ok {
        crate::log_warn!("gaming: ETW providers not enabled");
        stop_by_name();
        set_state(State::Failed);
        return;
    }
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = Some(HashMap::new());
    HANDLE.set(h.Value);
    set_state(State::Running);
    let spawned = std::thread::Builder::new().name("gaming-etw".into()).spawn(consume);
    if let Err(e) = spawned {
        crate::log_warn!("gaming: ETW thread not started: {e}");
        stop();
        set_state(State::Failed);
        return;
    }
    crate::log_info!("gaming: ETW session started");
}

fn stop() {
    if HANDLE.replace(0) != 0 {
        // Ends ProcessTrace on the consumer thread, which then closes its handle and exits.
        stop_by_name();
        crate::log_info!("gaming: ETW session stopped");
    }
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if state() == State::Running {
        set_state(State::Off);
    }
}

/// Quitting: stop whatever runs.
pub fn shutdown() {
    WANT.set(0);
    stop();
}

/// The consumer thread: blocks in ProcessTrace until the session stops.
fn consume() {
    let mut name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    let mut lf = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_mut_ptr()), ..Default::default() };
    lf.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
    lf.Anonymous2.EventRecordCallback = Some(on_event);
    unsafe {
        let t = OpenTraceW(&mut lf);
        if t.Value == u64::MAX {
            crate::log_warn!("gaming: ETW OpenTrace failed");
            return;
        }
        let _ = ProcessTrace(&[t], None, None);
        let _ = CloseTrace(t);
    }
}

unsafe extern "system" fn on_event(r: *mut EVENT_RECORD) {
    let Some(r) = (unsafe { r.as_ref() }) else { return };
    let h = &r.EventHeader;
    let dxgi = h.ProviderId == DXGI;
    if !dxgi && h.ProviderId != DXGKRNL {
        return;
    }
    let Some(src) = frames::source(dxgi, h.EventDescriptor.Id) else { return };
    let mut g = STORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(map) = g.as_mut() {
        let keep = 2 * qpc().1;
        map.entry(h.ProcessId).or_default().push(src, h.TimeStamp, keep);
    }
}
