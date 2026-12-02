//! islet_styler.dll: restyles Windows 11 shell flyouts to match Islet while Islet runs (ARCHITECTURE.md
//! "Shell styling"). Islet loads it into `ShellExperienceHost.exe` / `StartMenuExperienceHost.exe` with the
//! documented `InitializeXamlDiagnosticsEx`; XAML Diagnostics then creates our COM class (`proto::CLSID`,
//! an IObjectWithSite "TAP") and hands it the diagnostics site. See `session.rs` for the life of a session.
//!
//! Never crash the shell: every entry point Windows can call (exports, COM methods, the visual-tree callback,
//! UI-thread jobs, the worker thread) runs behind `catch_unwind`, and this crate builds with
//! panic = "unwind" (its own workspace). Errors are swallowed and reported to Islet, never thrown at XAML.

mod ledger;
mod proto;
mod rules;
mod session;
mod tree;
mod xamlom;

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_POINTER, S_FALSE, S_OK};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, Result, implement};

/// Our COM objects and UI-thread jobs still alive; the module must stay loaded while this is not 0.
static LIVE: AtomicIsize = AtomicIsize::new(0);

/// Counts one live object of ours for as long as it exists.
pub(crate) struct Live;

impl Live {
    pub(crate) fn new() -> Self {
        LIVE.fetch_add(1, Ordering::SeqCst);
        Live
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn live() -> isize {
    LIVE.load(Ordering::SeqCst)
}

/// Runs `f`, turning a panic into E_FAIL (nothing unwinds into the shell).
pub(crate) fn guard<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| {
        debug(&format!("panic in {what}"));
        Err(E_FAIL.into())
    })
}

/// Debugger output only (the shell host cannot write Islet's log; Islet gets the session report instead).
pub(crate) fn debug(msg: &str) {
    windows_core::link!("kernel32.dll" "system" fn OutputDebugStringW(text: windows_core::PCWSTR));
    let w: Vec<u16> = format!("islet_styler: {msg}\n").encode_utf16().chain([0]).collect();
    unsafe { OutputDebugStringW(windows_core::PCWSTR(w.as_ptr())) };
}

#[implement(IClassFactory)]
struct Factory(#[allow(dead_code)] Live);

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        guard("CreateInstance", || unsafe {
            if out.is_null() {
                return Err(E_POINTER.into());
            }
            *out = std::ptr::null_mut();
            if outer.is_some() {
                return Err(CLASS_E_NOAGGREGATION.into());
            }
            let tap: IObjectWithSite = Tap { site: Mutex::new(Site(None)), _live: Live::new() }.into();
            tap.query(iid, out).ok()
        })
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

/// The object XAML Diagnostics creates; `SetSite` starts a session.
#[implement(IObjectWithSite)]
struct Tap {
    site: Mutex<Site>,
    _live: Live,
}

/// The diagnostics site, kept only to answer `GetSite` (XAML calls us from its own threads).
struct Site(Option<IUnknown>);
unsafe impl Send for Site {}

impl IObjectWithSite_Impl for Tap_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        guard("SetSite", || {
            let site = site.cloned();
            self.site.lock().unwrap_or_else(|e| e.into_inner()).0 = site.clone();
            match site {
                Some(s) => session::start(&s),
                None => Ok(()),
            }
        })
    }

    fn GetSite(&self, iid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        guard("GetSite", || unsafe {
            if out.is_null() {
                return Err(E_POINTER.into());
            }
            *out = std::ptr::null_mut();
            match self.site.lock().unwrap_or_else(|e| e.into_inner()).0.as_ref() {
                Some(s) => s.query(iid, out).ok(),
                None => Err(E_FAIL.into()),
            }
        })
    }
}

/// # Safety
/// Called by the XAML Diagnostics loader with valid out pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let r = guard("DllGetClassObject", || unsafe {
        if out.is_null() || clsid.is_null() {
            return Err(E_POINTER.into());
        }
        *out = std::ptr::null_mut();
        if *clsid != GUID::from_u128(proto::CLSID) {
            return Err(CLASS_E_CLASSNOTAVAILABLE.into());
        }
        let f: IClassFactory = Factory(Live::new()).into();
        f.query(iid, out).ok()
    });
    r.map_or_else(|e| e.code(), |_| S_OK)
}

#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if live() == 0 && !session::active() { S_OK } else { S_FALSE }
}
