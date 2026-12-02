//! The XAML Diagnostics interfaces we use (Windows SDK `xamlOM.idl`; not in the `windows` crate).
//! Vtable order must match the IDL exactly, so unused methods are declared too. BSTR fields are raw
//! pointers: in-structs belong to the caller, out-structs are freed by us (`free_chain`).

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::c_void;
use windows::Win32::Foundation::RECT;
use windows_core::{BOOL, HRESULT, IUnknown, PCWSTR, interface};

pub const ADD: i32 = 0;
/// `BaseValueSourceLocal` in `BaseValueSource`.
pub const SOURCE_LOCAL: i32 = 4;
/// `MetadataBit::IsValueBindingExpression`.
pub const VALUE_IS_BINDING: i64 = 0x10;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SourceInfo {
    pub FileName: *const u16,
    pub LineNumber: u32,
    pub ColumnNumber: u32,
    pub CharPosition: u32,
    pub Hash: *const u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ParentChildRelation {
    pub Parent: u64,
    pub Child: u64,
    pub ChildIndex: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VisualElement {
    pub Handle: u64,
    pub SrcInfo: SourceInfo,
    pub Type: *const u16,
    pub Name: *const u16,
    pub NumChildren: u32,
}

#[repr(C)]
pub struct PropertyChainSource {
    pub Handle: u64,
    pub TargetType: *mut u16,
    pub Name: *mut u16,
    pub Source: i32,
    pub SrcInfo: SourceInfo,
}

#[repr(C)]
pub struct PropertyChainValue {
    pub Index: u32,
    pub Type: *mut u16,
    pub DeclaringType: *mut u16,
    pub ValueType: *mut u16,
    pub ItemType: *mut u16,
    pub Value: *mut u16,
    pub Overridden: BOOL,
    pub MetadataBits: i64,
    pub PropertyName: *mut u16,
    pub PropertyChainIndex: u32,
}

#[interface("AA7A8931-80E4-4FEC-8F3B-553F87B4966E")]
pub unsafe trait IVisualTreeServiceCallback: IUnknown {
    pub fn OnVisualTreeChange(&self, relation: ParentChildRelation, element: VisualElement, mutation: i32) -> HRESULT;
}

#[interface("BAD9EB88-AE77-4397-B948-5FA2DB0A19EA")]
pub unsafe trait IVisualTreeServiceCallback2: IVisualTreeServiceCallback {
    pub fn OnElementStateChanged(&self, element: u64, state: i32, context: PCWSTR) -> HRESULT;
}

#[interface("A593B11A-D17F-48BB-8F66-83910731C8A5")]
pub unsafe trait IVisualTreeService: IUnknown {
    pub fn AdviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    pub fn UnadviseVisualTreeChange(&self, callback: *mut c_void) -> HRESULT;
    pub fn GetEnums(&self, count: *mut u32, enums: *mut *mut c_void) -> HRESULT;
    pub fn CreateInstance(&self, type_name: *const u16, value: *const u16, instance: *mut u64) -> HRESULT;
    pub fn GetPropertyValuesChain(
        &self,
        instance: u64,
        source_count: *mut u32,
        sources: *mut *mut PropertyChainSource,
        value_count: *mut u32,
        values: *mut *mut PropertyChainValue,
    ) -> HRESULT;
    pub fn SetProperty(&self, instance: u64, value: u64, index: u32) -> HRESULT;
    pub fn ClearProperty(&self, instance: u64, index: u32) -> HRESULT;
    pub fn GetCollectionCount(&self, instance: u64, size: *mut u32) -> HRESULT;
    pub fn GetCollectionElements(&self, instance: u64, start: u32, count: *mut u32, values: *mut *mut c_void) -> HRESULT;
    pub fn AddChild(&self, parent: u64, child: u64, index: u32) -> HRESULT;
    pub fn RemoveChild(&self, parent: u64, index: u32) -> HRESULT;
    pub fn ClearChildren(&self, parent: u64) -> HRESULT;
}

#[interface("130F5136-EC43-4F61-89C7-9801A36D2E95")]
pub unsafe trait IVisualTreeService2: IVisualTreeService {
    pub fn GetPropertyIndex(&self, object: u64, name: PCWSTR, index: *mut u32) -> HRESULT;
    pub fn GetProperty(&self, object: u64, index: u32, value: *mut u64) -> HRESULT;
    pub fn ReplaceResource(&self, dictionary: u64, key: u64, value: u64) -> HRESULT;
    pub fn RenderTargetBitmap(&self, handle: u64, options: i32, max_w: u32, max_h: u32, bitmap: *mut *mut c_void) -> HRESULT;
}

#[interface("18C9E2B6-3F43-4116-9F2B-FF935D7770D2")]
pub unsafe trait IXamlDiagnostics: IUnknown {
    pub fn GetDispatcher(&self, dispatcher: *mut *mut c_void) -> HRESULT;
    pub fn GetUiLayer(&self, layer: *mut *mut c_void) -> HRESULT;
    pub fn GetApplication(&self, app: *mut *mut c_void) -> HRESULT;
    pub fn GetIInspectableFromHandle(&self, handle: u64, instance: *mut *mut c_void) -> HRESULT;
    pub fn GetHandleFromIInspectable(&self, instance: *mut c_void, handle: *mut u64) -> HRESULT;
    pub fn HitTest(&self, rect: RECT, count: *mut u32, handles: *mut *mut u64) -> HRESULT;
    pub fn RegisterInstance(&self, instance: *mut c_void, handle: *mut u64) -> HRESULT;
    pub fn GetInitializationData(&self, data: *mut *mut u16) -> HRESULT;
}

/// A BSTR / zero-terminated string we do not own, as text.
pub fn text(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe { PCWSTR(p).to_string().unwrap_or_default() }
}

/// A BSTR we own: text, then freed.
pub fn take_bstr(p: *mut u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let b = unsafe { windows_core::BSTR::from_raw(p) };
    String::from_utf16_lossy(&b)
}

/// Frees the arrays `GetPropertyValuesChain` returned, strings included.
///
/// # Safety
/// The pointers and counts come from one successful call and are not used afterwards.
pub unsafe fn free_chain(sources: *mut PropertyChainSource, ns: u32, values: *mut PropertyChainValue, nv: u32) {
    use windows::Win32::System::Com::CoTaskMemFree;
    unsafe {
        for s in slice(sources, ns) {
            for p in [s.TargetType, s.Name, s.SrcInfo.FileName as *mut u16, s.SrcInfo.Hash as *mut u16] {
                take_bstr(p);
            }
        }
        for v in slice(values, nv) {
            for p in [v.Type, v.DeclaringType, v.ValueType, v.ItemType, v.Value, v.PropertyName] {
                take_bstr(p);
            }
        }
        CoTaskMemFree(Some(sources as *const c_void));
        CoTaskMemFree(Some(values as *const c_void));
    }
}

/// A COM-returned array as a slice (empty for null).
///
/// # Safety
/// `p` is null or points to `n` initialised items that outlive the slice.
pub unsafe fn slice<'a, T>(p: *const T, n: u32) -> &'a [T] {
    if p.is_null() { &[] } else { unsafe { std::slice::from_raw_parts(p, n as usize) } }
}
