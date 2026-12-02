//! An auto-reset event whose signal runs a closure on the system wait thread (`RegisterWaitForSingleObject`),
//! so a service can sleep on kernel notifications (registry, directory changes) without a thread of its own.
//! The closure must only queue work (`services::call`); it runs on the shared wait thread.

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::System::Threading::{CreateEventW, RegisterWaitForSingleObject, UnregisterWaitEx, WORKER_THREAD_FLAGS, WT_EXECUTEINWAITTHREAD, WT_EXECUTEONLYONCE};
use windows::core::{PCWSTR, Result};

type Cb = Box<dyn Fn() + Send + Sync>;

pub struct Wait {
    pub event: HANDLE,
    wait: HANDLE,
    /// `event` was created here (closed on drop); false for `Wait::once`.
    own: bool,
    _cb: Box<Cb>,
}

// SAFETY: the handles are process-wide kernel handles and the callback is Send + Sync, so a Wait may be
// dropped on another thread than the one that made it (the HTTP listener state lives in a static Mutex).
unsafe impl Send for Wait {}

unsafe extern "system" fn fired(ctx: *mut core::ffi::c_void, _timeout: u8) {
    let cb = unsafe { &*(ctx as *const Cb) };
    cb();
}

impl Wait {
    pub fn new(f: impl Fn() + Send + Sync + 'static) -> Result<Wait> {
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null())? };
        Self::register(event, true, WT_EXECUTEINWAITTHREAD, Box::new(f)).inspect_err(|_| unsafe {
            let _ = CloseHandle(event);
        })
    }

    /// Runs `f` once when `handle` (owned by the caller, kept open while the Wait lives) signals,
    /// e.g. a process handle when that process ends.
    pub fn once(handle: HANDLE, f: impl Fn() + Send + Sync + 'static) -> Result<Wait> {
        Self::register(handle, false, WT_EXECUTEINWAITTHREAD | WT_EXECUTEONLYONCE, Box::new(f))
    }

    /// Runs `f` every time `handle` (owned by the caller, kept open while the Wait lives) signals. Unlike
    /// [`Wait::new`] the handle outlives the Wait, so overlapped I/O on it can be cancelled and waited for
    /// after the Wait is dropped (nothing else consumes the completion signal then).
    pub fn on(handle: HANDLE, f: impl Fn() + Send + Sync + 'static) -> Result<Wait> {
        Self::register(handle, false, WT_EXECUTEINWAITTHREAD, Box::new(f))
    }

    fn register(event: HANDLE, own: bool, flags: WORKER_THREAD_FLAGS, f: Cb) -> Result<Wait> {
        let cb: Box<Cb> = Box::new(f);
        let mut wait = HANDLE::default();
        let ctx = &*cb as *const Cb as *const core::ffi::c_void;
        unsafe { RegisterWaitForSingleObject(&mut wait, event, Some(fired), Some(ctx), u32::MAX, flags)? };
        Ok(Wait { event, wait, own, _cb: cb })
    }
}

impl Drop for Wait {
    fn drop(&mut self) {
        unsafe {
            // Blocks until a running callback returns, so the closure outlives every call.
            let _ = UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            if self.own {
                let _ = CloseHandle(self.event);
            }
        }
    }
}
