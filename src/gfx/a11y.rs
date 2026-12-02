//! Minimal UI Automation hook. Each of our windows can expose ONE element to screen readers: what has
//! keyboard focus inside it (the focused slider / toggle / text field, or the open card itself), as name,
//! control type and value. Hosts call [`set`] when focus or the value changes (controls build it with their
//! `access()`); window procedures answer `WM_GETOBJECT` with [`get_object`].
//! shortcut: one element per window, no tree of children; grow into a fragment-root provider when the card
//! needs full UIA navigation.

use std::sync::Mutex;
use windows::Win32::Foundation::*;
use windows::Win32::System::Variant::*;
use windows::Win32::UI::Accessibility::*;
use windows::core::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Button,
    /// A toggle switch.
    Toggle,
    Slider,
    Edit,
    /// A segmented choice.
    Tabs,
    /// A panel (the open card when nothing inside it has focus).
    Group,
}

/// What a screen reader announces for the focused thing.
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub name: String,
    pub role: Role,
    pub value: Option<String>,
}

static ELEMS: Mutex<Vec<(isize, Access)>> = Mutex::new(Vec::new());

fn elems() -> std::sync::MutexGuard<'static, Vec<(isize, Access)>> {
    ELEMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Describes the focused element of `hwnd` (`None` = nothing to expose). Raises focus / value events for
/// listening screen readers when it changed.
pub fn set(hwnd: HWND, a: Option<Access>) {
    let key = hwnd.0 as isize;
    let old = {
        let mut v = elems();
        let i = v.iter().position(|(h, _)| *h == key);
        let old = i.map(|i| v[i].1.clone());
        if old == a {
            return;
        }
        match (i, &a) {
            (Some(i), Some(a)) => v[i].1 = a.clone(),
            (Some(i), None) => {
                v.remove(i);
            }
            (None, Some(a)) => v.push((key, a.clone())),
            (None, None) => {}
        }
        old
    };
    let Some(new) = a else { return };
    unsafe {
        if !UiaClientsAreListening().as_bool() {
            return;
        }
        let p: IRawElementProviderSimple = Provider(key).into();
        match old {
            // Same element, new value: a property change (not a new focus announcement).
            Some(o) if o.name == new.name && o.role == new.role => {
                let (mut was, mut now) = (bstr(o.value.as_deref().unwrap_or("")), bstr(new.value.as_deref().unwrap_or("")));
                let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ValueValuePropertyId, &was, &now);
                // VARIANT has no Drop: free the BSTRs.
                let _ = VariantClear(&mut was);
                let _ = VariantClear(&mut now);
            }
            _ => {
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        }
    }
}

/// `hwnd` is about to be destroyed: drop its element and tell UI Automation to release the providers it
/// handed out for it (otherwise they and their proxies pile up across window rebuilds).
pub fn forget(hwnd: HWND) {
    let key = hwnd.0 as isize;
    elems().retain(|(h, _)| *h != key);
    unsafe {
        UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
    }
}

/// `WM_GETOBJECT` handler: `Some(result)` when `hwnd` exposes an element.
pub fn get_object(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    let key = hwnd.0 as isize;
    if lp.0 as i32 != UiaRootObjectId || !elems().iter().any(|(h, _)| *h == key) {
        return None;
    }
    let p: IRawElementProviderSimple = Provider(key).into();
    Some(unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &p) })
}

fn bstr(s: &str) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BSTR;
        inner.Anonymous.bstrVal = std::mem::ManuallyDrop::new(BSTR::from(s));
    }
    v
}

fn i4(n: i32) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_I4;
        inner.Anonymous.lVal = n;
    }
    v
}

fn boolean(b: bool) -> VARIANT {
    let mut v = VARIANT::default();
    unsafe {
        let inner = &mut *v.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if b { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    v
}

fn control_type(r: Role) -> UIA_CONTROLTYPE_ID {
    match r {
        Role::Button => UIA_ButtonControlTypeId,
        Role::Toggle => UIA_CheckBoxControlTypeId,
        Role::Slider => UIA_SliderControlTypeId,
        Role::Edit => UIA_EditControlTypeId,
        Role::Tabs => UIA_TabControlTypeId,
        Role::Group => UIA_GroupControlTypeId,
    }
}

#[implement(IRawElementProviderSimple)]
struct Provider(isize);

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
    }

    fn GetPatternProvider(&self, _id: UIA_PATTERN_ID) -> Result<IUnknown> {
        // No control patterns: S_OK with a null provider.
        Err(Error::empty())
    }

    #[allow(non_upper_case_globals)] // Win32 constant names in patterns
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
        let Some(a) = elems().iter().find(|(h, _)| *h == self.0).map(|(_, a)| a.clone()) else {
            return Ok(VARIANT::default());
        };
        Ok(match id {
            UIA_NamePropertyId => bstr(&a.name),
            UIA_ControlTypePropertyId => i4(control_type(a.role).0),
            UIA_ValueValuePropertyId => a.value.as_deref().map_or_else(VARIANT::default, bstr),
            UIA_IsKeyboardFocusablePropertyId | UIA_HasKeyboardFocusPropertyId => boolean(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(HWND(self.0 as _)) }
    }
}
