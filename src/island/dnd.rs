//! OLE drag & drop for the island windows (the UI thread is an OLE STA, see main.rs).
//! In: an `IDropTarget` per island window reads file paths (CF_HDROP) and text (CF_UNICODETEXT) and queues
//! `UiMsg::Drag`; the island opens the card (Files tab when present) and forwards to `Tab::drag`. OLE finds
//! targets by hit-testing, so a closed island window takes input while the pointer is far away and while a
//! button that went down away from the pill is held (a drag may be coming in); see `island/mod.rs`.
//! Out: [`drag_out`] starts a shell drag of files (CF_HDROP plus the shell formats Explorer and browsers want).
//! Enter/Over only ask which formats are offered (`QueryGetData`): reading CF_HDROP can make the source
//! render the files (an Explorer zip folder extracts them), so the data is read on Drop only.
//! The island only keeps paths, so it answers COPY or LINK, never MOVE (the source would delete the file).

use crate::app::{self, UiMsg};
use std::path::PathBuf;
use std::rc::Rc;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::*;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragKind {
    Enter,
    Over,
    Leave,
    Drop,
}

/// What is being dragged in. On Enter only `offers_files` / `offers_text` are known (the data itself is
/// read on Drop); on Drop `files` / `text` hold it.
#[derive(Debug, Default)]
pub struct DragData {
    pub files: Vec<PathBuf>,
    pub text: Option<String>,
    pub offers_files: bool,
    pub offers_text: bool,
}

thread_local! {
    /// Our own `drag_out` is running: our windows are drop targets too and must ignore it.
    static OUTGOING: Cell<bool> = const { Cell::new(false) };
}

fn fmt(cf: CLIPBOARD_FORMAT) -> FORMATETC {
    FORMATETC { cfFormat: cf.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// Which formats `obj` offers, without rendering them.
fn offers(obj: &IDataObject) -> DragData {
    let has = |cf| unsafe { obj.QueryGetData(&fmt(cf)) } == S_OK;
    DragData { offers_files: has(CF_HDROP), offers_text: has(CF_UNICODETEXT), ..Default::default() }
}

/// UTF-16 text up to the first NUL, never past `units` (foreign data need not be terminated).
fn utf16_until_nul(p: *const u16, units: usize) -> String {
    let s = unsafe { std::slice::from_raw_parts(p, units) };
    let n = s.iter().position(|&c| c == 0).unwrap_or(units);
    String::from_utf16_lossy(&s[..n])
}

fn read(obj: &IDataObject) -> DragData {
    let mut d = offers(obj);
    unsafe {
        if let Ok(mut m) = obj.GetData(&fmt(CF_HDROP)) {
            let drop = HDROP(m.u.hGlobal.0);
            for i in 0..DragQueryFileW(drop, u32::MAX, None) {
                let n = DragQueryFileW(drop, i, None) as usize;
                let mut buf = vec![0u16; n + 1];
                let got = DragQueryFileW(drop, i, Some(&mut buf)) as usize;
                d.files.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
            }
            ReleaseStgMedium(&mut m);
        }
        if let Ok(mut m) = obj.GetData(&fmt(CF_UNICODETEXT)) {
            let p = GlobalLock(m.u.hGlobal) as *const u16;
            if !p.is_null() {
                d.text = Some(utf16_until_nul(p, GlobalSize(m.u.hGlobal) / 2));
                let _ = GlobalUnlock(m.u.hGlobal);
            }
            ReleaseStgMedium(&mut m);
        }
    }
    d
}

// COM requires Send + Sync; it is only ever called on the UI thread (STA), so plain atomics suffice.
#[implement(IDropTarget)]
pub struct Target {
    hwnd: isize,
    accept: AtomicBool,
}

impl Target {
    pub fn register(hwnd: HWND) {
        let t: IDropTarget = Target { hwnd: hwnd.0 as isize, accept: false.into() }.into();
        if let Err(e) = unsafe { RegisterDragDrop(hwnd, &t) } {
            crate::log_warn!("island: drop target not registered: {e}");
        }
    }

    fn effect(&self, eff: *mut DROPEFFECT) {
        unsafe {
            let allowed = *eff;
            *eff = if !self.accept.load(Relaxed) {
                DROPEFFECT_NONE
            } else if allowed.0 & DROPEFFECT_COPY.0 != 0 {
                DROPEFFECT_COPY
            } else if allowed.0 & DROPEFFECT_LINK.0 != 0 {
                DROPEFFECT_LINK
            } else {
                DROPEFFECT_NONE
            };
        }
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, obj: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        let data = obj.ok().map(offers).unwrap_or_default();
        self.accept.store(!OUTGOING.get() && (data.offers_files || data.offers_text), Relaxed);
        self.effect(eff);
        if OUTGOING.get() {
            return Ok(());
        }
        app::post(UiMsg::Drag(HWND(self.hwnd as _), DragKind::Enter, POINT { x: pt.x, y: pt.y }, Some(Rc::new(data))));
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        self.effect(eff);
        if OUTGOING.get() {
            return Ok(());
        }
        app::post(UiMsg::Drag(HWND(self.hwnd as _), DragKind::Over, POINT { x: pt.x, y: pt.y }, None));
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        if OUTGOING.get() {
            return Ok(());
        }
        app::post(UiMsg::Drag(HWND(self.hwnd as _), DragKind::Leave, POINT::default(), None));
        Ok(())
    }
    fn Drop(&self, obj: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, eff: *mut DROPEFFECT) -> Result<()> {
        self.effect(eff);
        if OUTGOING.get() {
            return Ok(());
        }
        let data = obj.ok().map(read).unwrap_or_default();
        app::post(UiMsg::Drag(HWND(self.hwnd as _), DragKind::Drop, POINT { x: pt.x, y: pt.y }, Some(Rc::new(data))));
        Ok(())
    }
}

pub fn revoke(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

/// Drags `paths` out of `hwnd` (modal until dropped or cancelled). Returns the effect the target chose.
pub fn drag_out(hwnd: HWND, paths: &[PathBuf]) -> Result<DROPEFFECT> {
    unsafe {
        let pidls: Vec<_> = paths.iter().map(|p| ILCreateFromPathW(&HSTRING::from(p.as_os_str()))).filter(|p| !p.is_null()).collect();
        if pidls.is_empty() {
            return Err(Error::from(E_INVALIDARG));
        }
        let consts: Vec<_> = pidls.iter().map(|p| *p as *const _).collect();
        let items = SHCreateShellItemArrayFromIDLists(&consts);
        for p in pidls {
            ILFree(Some(p));
        }
        let data: IDataObject = items?.BindToHandler(None, &BHID_DataObject)?;
        OUTGOING.set(true);
        let r = SHDoDragDrop(Some(hwnd), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
        OUTGOING.set(false);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_scan_stops_at_nul_or_size() {
        let t: Vec<u16> = "hi\0junk".encode_utf16().collect();
        assert_eq!(utf16_until_nul(t.as_ptr(), t.len()), "hi");
        let u: Vec<u16> = "abc".encode_utf16().collect(); // not terminated: bounded by the size
        assert_eq!(utf16_until_nul(u.as_ptr(), u.len()), "abc");
        assert_eq!(utf16_until_nul(u.as_ptr(), 0), "");
    }
}
