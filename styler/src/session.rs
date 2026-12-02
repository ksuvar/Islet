//! One styling session per shell host, from `SetSite` until Islet detaches or its process ends.
//!
//! Threads:
//! - XAML UI thread(s): `OnVisualTreeChange` records the element (tree.rs) and styles it right away when a
//!   rule matches. Restyle / revert jobs are queued on that thread's DispatcherQueue (XAML objects are
//!   thread-affine). Work there is a few property calls per matched element; nothing ever waits.
//!   Elements on a thread without a DispatcherQueue are never styled: we could not revert them.
//! - our worker thread: advises the tree callback (not allowed on the UI thread), then waits on Islet's
//!   process handle + the config event. On Islet's exit or a detach it reverts every change (on each UI
//!   thread, waiting up to 5 s), unadvises, writes the report and drops its pin on this module. The module
//!   then unloads once XAML Diagnostics lets go of it too; until then it stays inert (no thread, no hooks).
//!
//! Every property we touch records its original first (ledger.rs) so the shell returns to stock exactly.

use crate::ledger::{Ledger, Original, Record};
use crate::rules::{self, Config, Spec};
use crate::tree::Tree;
use crate::xamlom::*;
use crate::{Live, debug, guard, proto};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::{Duration, Instant};
use windows::System::{DispatcherQueue, DispatcherQueueHandler};
use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, E_FAIL, E_INVALIDARG, HANDLE, HMODULE, S_OK, WAIT_OBJECT_0};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{FreeLibraryAndExitThread, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW};
use windows::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile};
use windows::Win32::System::Threading::{GetCurrentThreadId, INFINITE, WaitForMultipleObjects};
use windows_core::{BSTR, HRESULT, IUnknown, Interface, PCWSTR, Result, implement};

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// UI-thread jobs queued and not finished: the module must not unload under them.
static INFLIGHT: AtomicIsize = AtomicIsize::new(0);
const MAX_ERRORS: usize = 64;

fn state() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn active() -> bool {
    state().is_some()
}

/// Sent to Islet in the REPORT slot (logged there): which rules found their element, what failed.
#[derive(Default, Serialize)]
struct Report {
    matched: BTreeSet<String>,
    errors: Vec<String>,
    /// Properties currently changed (to be reverted).
    styled: usize,
}

struct State {
    vts: IVisualTreeService2,
    config: Option<Config>,
    stopping: bool,
    tree: Tree,
    ledger: Ledger,
    /// Per UI thread: its DispatcherQueue, or None when it has none (never styled).
    queues: HashMap<u32, Option<DispatcherQueue>>,
    report: Report,
    /// Base of the shared section; the REPORT slot is written only under the STATE lock (one writer).
    view: usize,
}

// The diagnostics service is called only from the threads XAML allows (each element's UI thread, and the
// worker for advise/unadvise); the lock just guards our bookkeeping.
unsafe impl Send for State {}

impl State {
    fn flush(&mut self) {
        self.report.styled = self.ledger.len();
        let bytes = serde_json::to_vec(&self.report).unwrap_or_default();
        unsafe {
            if !proto::write(self.view as *mut u8, proto::REPORT, &bytes) {
                proto::write(self.view as *mut u8, proto::REPORT, br#"{"errors":["report too large"]}"#);
            }
        }
    }

    fn error(&mut self, e: String) {
        debug(&e);
        if self.report.errors.len() < MAX_ERRORS {
            self.report.errors.push(e);
            self.flush();
        }
    }

    /// The (property, value) pairs the rules give element `h`; empty when it must not be styled.
    fn jobs_for(&mut self, h: u64) -> Vec<(String, Spec)> {
        let State { config, tree, queues, report, stopping, .. } = self;
        let (false, Some(cfg), Some(n)) = (*stopping, config.as_ref(), tree.get(h)) else { return Vec::new() };
        if !matches!(queues.get(&n.thread), Some(Some(_))) {
            return Vec::new();
        }
        let under = |s: &rules::Sel| tree.has_ancestor(h, |a| s.hit(&a.ty, &a.name));
        let mut out = Vec::new();
        let mut new = false;
        for r in cfg.matching(&n.ty, &n.name, &under) {
            new |= report.matched.insert(r.id.clone());
            out.extend(r.set.iter().cloned());
        }
        if new {
            self.flush();
        }
        out
    }
}

/// Starts a session for a new diagnostics site (from `SetSite`, on the thread XAML calls it on).
pub fn start(site: &IUnknown) -> Result<()> {
    let diag: IXamlDiagnostics = site.cast()?;
    let vts: IVisualTreeService2 = site.cast()?;
    let mut raw = null_mut();
    unsafe { diag.GetInitializationData(&mut raw).ok()? };
    let init = take_bstr(raw);
    let [process, section, event] = proto::parse_init(&init).ok_or(windows_core::Error::from(E_INVALIDARG))?;
    let close = || unsafe {
        for h in [process, section, event] {
            let _ = CloseHandle(HANDLE(h as _));
        }
    };
    let mut g = state();
    if g.is_some() {
        // The previous session is still reverting; Islet retries shortly. Its handles are ours to close.
        drop(g);
        close();
        return Err(E_ACCESSDENIED.into());
    }
    let view = unsafe { MapViewOfFile(HANDLE(section as _), FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, proto::SIZE) };
    let pin = pin_module();
    if view.Value.is_null() || pin.is_none() {
        if !view.Value.is_null() {
            unsafe { UnmapViewOfFile(view).ok() };
        }
        drop(g);
        close();
        return Err(E_FAIL.into());
    }
    *g = Some(State {
        vts: vts.clone(),
        config: None,
        stopping: false,
        tree: Tree::default(),
        ledger: Ledger::default(),
        queues: HashMap::new(),
        report: Report::default(),
        view: view.Value as usize,
    });
    drop(g);
    let cb: IVisualTreeServiceCallback2 = Callback(Live::new()).into();
    let w = Worker { vts, cb, process, section, event, view: view.Value as usize };
    let pin = pin.unwrap_or_default().0 as usize;
    let spawned = std::thread::Builder::new().name("islet_styler".into()).spawn(move || run(w, pin));
    if spawned.is_err() {
        *state() = None;
        unsafe { UnmapViewOfFile(view).ok() };
        close();
        return Err(E_FAIL.into());
    }
    Ok(())
}

/// A reference on this module held by the worker; dropped by FreeLibraryAndExitThread at the very end.
fn pin_module() -> Option<HMODULE> {
    let mut m = HMODULE::default();
    let addr = pin_module as *const () as *const u16;
    unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, PCWSTR(addr), &mut m).ok()? };
    Some(m)
}

struct Worker {
    vts: IVisualTreeService2,
    cb: IVisualTreeServiceCallback2,
    process: usize,
    section: usize,
    event: usize,
    view: usize,
}

// Moved once to the worker thread, which is the only user of these.
unsafe impl Send for Worker {}

fn run(w: Worker, pin: usize) {
    let clean = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || w.session())).unwrap_or(false);
    if clean && INFLIGHT.load(Ordering::SeqCst) == 0 {
        // shortcut: a just-finished UI job may still be returning through its delegate's Release; a short
        // grace period covers that instead of tracking the delegate's last instruction.
        std::thread::sleep(Duration::from_millis(200));
        unsafe { FreeLibraryAndExitThread(HMODULE(pin as _), 0) }
    }
    // Otherwise a job may still run our code later: keep the pin, stay loaded and inert.
}

impl Worker {
    /// The session's life on the worker thread; true when every change was reverted.
    fn session(self) -> bool {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let mut seq = 0;
        let mut advised = false;
        if !self.load(&mut seq) {
            let hr = unsafe { self.vts.AdviseVisualTreeChange(self.cb.as_raw()) };
            advised = hr.is_ok();
            if !advised {
                with(|s| s.error(format!("advise failed: {hr:?}")));
            }
        }
        if advised {
            let handles = [HANDLE(self.process as _), HANDLE(self.event as _)];
            loop {
                let w = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
                if w.0 != WAIT_OBJECT_0.0 + 1 || self.load(&mut seq) {
                    break; // Islet exited (or the wait failed), or it asked us to detach
                }
                post_all(true, None);
            }
        }
        with(|s| s.stopping = true);
        let reverted = post_all(false, Some(Duration::from_secs(5)));
        if advised {
            unsafe {
                let _ = self.vts.UnadviseVisualTreeChange(self.cb.as_raw());
            }
        }
        with(|s| {
            if !reverted {
                s.error("revert did not finish in time".into());
            }
            s.flush();
        });
        *state() = None;
        let Worker { vts, cb, process, section, event, view } = self;
        drop((vts, cb));
        unsafe {
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view as _ });
            for h in [process, section, event] {
                let _ = CloseHandle(HANDLE(h as _));
            }
            CoUninitialize();
        }
        reverted
    }

    /// Takes a new config from Islet if there is one. True = detach.
    fn load(&self, seq: &mut u32) -> bool {
        let Some((s, bytes)) = (unsafe { proto::read(self.view as *const u8, proto::CONFIG) }) else { return false };
        if s == *seq {
            return false;
        }
        *seq = s;
        let mut g = state();
        let Some(st) = g.as_mut() else { return true };
        match rules::parse_config(&bytes) {
            Ok(c) => {
                let detach = c.detach;
                st.report.errors = c.errors.clone();
                st.report.matched.clear();
                st.config = Some(c);
                st.flush();
                detach
            }
            Err(e) => {
                st.error(format!("config: {e}"));
                false
            }
        }
    }
}

fn with(f: impl FnOnce(&mut State)) {
    if let Some(s) = state().as_mut() {
        f(s);
    }
}

/// Queues a revert (and a re-style when `restyle`) on every UI thread; with `wait`, waits for them all.
/// True when every queued job ran.
fn post_all(restyle: bool, wait: Option<Duration>) -> bool {
    let queues: Vec<(u32, DispatcherQueue)> =
        state().as_ref().map(|s| s.queues.iter().filter_map(|(t, q)| Some((*t, q.clone()?))).collect()).unwrap_or_default();
    let (tx, rx) = mpsc::channel::<()>();
    let mut queued = 0;
    for (tid, q) in queues {
        INFLIGHT.fetch_add(1, Ordering::SeqCst);
        let tx = tx.clone();
        let job = DispatcherQueueHandler::new(move || {
            let _ = guard("ui job", || {
                ui_job(tid, restyle);
                Ok(())
            });
            let _ = tx.send(());
            INFLIGHT.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        });
        match q.TryEnqueue(&job) {
            Ok(true) => queued += 1,
            // That thread is gone, and its elements with it.
            _ => {
                INFLIGHT.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
    let Some(wait) = wait else { return true };
    let end = Instant::now() + wait;
    (0..queued).all(|_| rx.recv_timeout(end.saturating_duration_since(Instant::now())).is_ok())
}

/// On UI thread `tid`: undo our changes there, then (restyle) apply the current rules again.
fn ui_job(tid: u32, restyle: bool) {
    let Some((vts, undo)) = state().as_mut().map(|s| (s.vts.clone(), s.ledger.take_thread(tid))) else { return };
    for r in &undo {
        unsafe {
            let _ = match r.original {
                Original::Unset => vts.ClearProperty(r.element, r.prop),
                Original::Local(v) => vts.SetProperty(r.element, v, r.prop),
            };
        }
    }
    if !restyle {
        return;
    }
    let jobs: Vec<(u64, Vec<(String, Spec)>)> = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let mine = s.tree.on_thread(tid);
        mine.into_iter().map(|h| (h, s.jobs_for(h))).filter(|(_, j)| !j.is_empty()).collect()
    };
    for (h, props) in jobs {
        apply(&vts, h, tid, &props);
    }
}

/// Sets `props` on element `h` (UI thread `tid`), recording each original first. No lock is held while
/// calling into XAML: a property change may synchronously report tree changes back to us.
fn apply(vts: &IVisualTreeService2, h: u64, tid: u32, props: &[(String, Spec)]) {
    for (name, spec) in props {
        let Some(idx) = prop_index(vts, h, name) else {
            with(|s| s.error(format!("{name}: no such property")));
            continue;
        };
        if !state().as_ref().is_some_and(|s| s.ledger.has(h, idx)) {
            // An original we could not restore (unreadable, or a binding) means: leave the property alone.
            let Some(original) = original(vts, h, idx) else { continue };
            let mut g = state();
            let Some(s) = g.as_mut().filter(|s| !s.stopping) else { return };
            s.ledger.remember(Record { element: h, prop: idx, thread: tid, original });
        }
        let r = create(vts, spec).and_then(|v| unsafe { vts.SetProperty(h, v, idx) }.ok());
        if let Err(e) = r {
            with(|s| s.error(format!("{name} = {}: {e}", spec.ty)));
        }
    }
}

fn prop_index(vts: &IVisualTreeService2, h: u64, name: &str) -> Option<u32> {
    let w: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut i = 0;
    unsafe { vts.GetPropertyIndex(h, PCWSTR(w.as_ptr()), &mut i).ok().ok()? };
    Some(i)
}

/// What property `idx` of `h` holds locally now. None = cannot be restored faithfully.
fn original(vts: &IVisualTreeService2, h: u64, idx: u32) -> Option<Original> {
    let (mut ns, mut srcs, mut nv, mut vals) = (0u32, null_mut(), 0u32, null_mut());
    unsafe { vts.GetPropertyValuesChain(h, &mut ns, &mut srcs, &mut nv, &mut vals).ok().ok()? };
    // Some(is_binding) when the property has a local value.
    let local = unsafe {
        let sources = slice(srcs, ns);
        let local = slice(vals, nv)
            .iter()
            .filter(|v| v.Index == idx)
            .find(|v| sources.get(v.PropertyChainIndex as usize).is_some_and(|s| s.Source == SOURCE_LOCAL))
            .map(|v| v.MetadataBits & VALUE_IS_BINDING != 0);
        free_chain(srcs, ns, vals, nv);
        local
    };
    match local {
        None => Some(Original::Unset),
        Some(true) => None,
        Some(false) => {
            let mut v = 0;
            unsafe { vts.GetProperty(h, idx, &mut v).ok().ok()? };
            Some(Original::Local(v))
        }
    }
}

/// Creates `spec` in the shell: an instance from its text value, then its own properties.
fn create(vts: &IVisualTreeService2, spec: &Spec) -> Result<u64> {
    let ty = BSTR::from(spec.ty.as_str());
    let value = if spec.value.is_empty() { BSTR::new() } else { BSTR::from(spec.value.as_str()) };
    let mut h = 0;
    unsafe { vts.CreateInstance(raw(&ty), raw(&value), &mut h).ok()? };
    for (name, child) in &spec.props {
        let c = create(vts, child)?;
        let i = prop_index(vts, h, name).ok_or(windows_core::Error::from(E_INVALIDARG))?;
        unsafe { vts.SetProperty(h, c, i).ok()? };
    }
    Ok(h)
}

/// The BSTR pointer itself (the callee only reads it).
fn raw(b: &BSTR) -> *const u16 {
    unsafe { std::mem::transmute_copy(b) }
}

#[implement(IVisualTreeServiceCallback2)]
struct Callback(#[allow(dead_code)] Live);

impl IVisualTreeServiceCallback_Impl for Callback_Impl {
    unsafe fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, mutation: i32) -> HRESULT {
        let _ = guard("OnVisualTreeChange", || {
            on_change(relation, element, mutation);
            Ok(())
        });
        S_OK
    }
}

impl IVisualTreeServiceCallback2_Impl for Callback_Impl {
    unsafe fn OnElementStateChanged(&self, _element: u64, _state: i32, _context: PCWSTR) -> HRESULT {
        S_OK
    }
}

/// On the element's UI thread.
fn on_change(relation: ParentChildRelation, element: VisualElement, mutation: i32) {
    let h = element.Handle;
    if mutation != ADD {
        // Records of removed elements stay in the ledger: if the element comes back it is still ours to
        // revert, and reverting a detached element is harmless.
        with(|s| s.tree.remove(h));
        return;
    }
    let tid = unsafe { GetCurrentThreadId() };
    let (ty, name) = (text(element.Type), text(element.Name));
    let job = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        if !s.queues.contains_key(&tid) {
            let q = DispatcherQueue::GetForCurrentThread().ok();
            if q.is_none() {
                s.error(format!("thread {tid} has no DispatcherQueue; not styled"));
            }
            s.queues.insert(tid, q);
        }
        s.tree.add(h, relation.Parent, ty, name, tid);
        let j = s.jobs_for(h);
        (!j.is_empty()).then(|| (s.vts.clone(), j))
    };
    if let Some((vts, props)) = job {
        apply(&vts, h, tid, &props);
    }
}
