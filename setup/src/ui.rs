//! The one installer window: destination folder with a "..." button, "Desktop shortcut" and "Start with
//! Windows" check boxes (plus WebView2 when it is missing), an "Options" group (Islet taskbar, Glass look:
//! both off, passed to Islet as first-run flags, never settings.json), the license line, a status line and
//! Install / Cancel, which become Launch / Close when done. Standard controls with the Windows 11 colours,
//! light or dark like the Windows apps theme, per-monitor DPI v2. The work runs on a worker thread.

use crate::install::{self, Options};
use crate::text::t;
use std::cell::RefCell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const ID_DIR_LABEL: i32 = 100;
const ID_DIR: i32 = 101;
const ID_BROWSE: i32 = 102;
const ID_DESKTOP: i32 = 103;
const ID_STARTUP: i32 = 104;
const ID_WEBVIEW: i32 = 105;
const ID_LICENSE: i32 = 106;
const ID_STATUS: i32 = 107;
const ID_TASKBAR: i32 = 108;
const ID_GLASS: i32 = 109;
const ID_OPTIONS: i32 = 111;
const BOXES: [i32; 5] = [ID_DESKTOP, ID_STARTUP, ID_WEBVIEW, ID_TASKBAR, ID_GLASS];
/// Text labels of the check boxes are `id + LABEL` (clicking one toggles its box).
const LABEL: i32 = 10;
const WM_STEP: u32 = WM_APP + 1;
const WM_DONE: u32 = WM_APP + 2;
const STEPS: [&str; 3] = ["closing", "copying", "getting_webview"];
/// Client width in DIP.
const W: i32 = 480;

#[derive(PartialEq)]
enum Phase {
    Ready,
    Working,
    Done,
}

struct State {
    dpi: u32,
    dark: bool,
    font: HFONT,
    link_font: HFONT,
    bg: HBRUSH,
    edit_bg: HBRUSH,
    webview_missing: bool,
    phase: Phase,
    error: bool,
    dir: String,
    /// This Windows runs the Glass look; otherwise its box stays disabled.
    glass_ok: bool,
    /// Ticked "Options" as first-run tokens: passed on Launch, else saved for Islet's next start.
    first_run: Vec<&'static str>,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

/// Windows "apps" theme is dark.
fn apps_dark() -> bool {
    let (mut v, mut n) = (1u32, 4u32);
    let key = w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n)) };
    r.is_ok() && v == 0
}

fn windows_build() -> u32 {
    let mut buf = [0u16; 16];
    let mut len = 32u32;
    let k = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, k, w!("CurrentBuildNumber"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) };
    if r.is_err() { 0 } else { String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]).parse().unwrap_or(0) }
}

/// uxtheme's unnamed exports (by ordinal, Windows 10 1903+): SetPreferredAppMode(AllowDark) for the
/// process and AllowDarkModeForWindow per control, so themed controls draw dark.
fn allow_dark(hwnd: Option<HWND>) {
    if windows_build() < 18362 {
        return;
    }
    unsafe {
        let Ok(ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        match hwnd {
            None => {
                if let Some(f) = GetProcAddress(ux, PCSTR(135 as *const u8)) {
                    let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                    f(1);
                }
            }
            Some(h) => {
                if let Some(f) = GetProcAddress(ux, PCSTR(133 as *const u8)) {
                    let f: unsafe extern "system" fn(HWND, BOOL) -> BOOL = std::mem::transmute(f);
                    let _ = f(h, TRUE);
                }
            }
        }
    }
}

fn item(hwnd: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id).unwrap_or_default() }
}

fn set_text(hwnd: HWND, id: i32, s: &str) {
    let w = wide(s);
    unsafe {
        let _ = SetWindowTextW(item(hwnd, id), PCWSTR(w.as_ptr()));
    }
}

fn get_text(hwnd: HWND, id: i32) -> String {
    let mut buf = vec![0u16; 1024];
    let n = unsafe { GetWindowTextW(item(hwnd, id), &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe { SendMessageW(item(hwnd, id), BM_GETCHECK, None, None).0 == BST_CHECKED.0 as isize }
}

fn set_checked(hwnd: HWND, id: i32, on: bool) {
    let v = if on { BST_CHECKED } else { BST_UNCHECKED };
    unsafe { SendMessageW(item(hwnd, id), BM_SETCHECK, Some(WPARAM(v.0 as usize)), None) };
}

fn fonts(dpi: u32) -> (HFONT, HFONT) {
    let px = -((9 * dpi as i32 + 36) / 72);
    let make = |underline: u32| unsafe {
        CreateFontW(px, 0, 0, 0, FW_NORMAL.0 as i32, 0, underline, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"))
    };
    (make(0), make(1))
}

/// Control rects in DIP: (id, x, y, w, h). The rows below the check boxes move down when WebView2 is offered.
fn layout(webview: bool) -> (Vec<(i32, i32, i32, i32, i32)>, i32) {
    let mut v = vec![(ID_DIR_LABEL, 20, 18, W - 40, 20), (ID_DIR, 20, 42, W - 40 - 40, 26), (ID_BROWSE, W - 20 - 34, 42, 34, 26)];
    let mut y = 82;
    for id in [ID_DESKTOP, ID_STARTUP].into_iter().chain(webview.then_some(ID_WEBVIEW)).chain([ID_TASKBAR, ID_GLASS]) {
        if id == ID_TASKBAR {
            v.push((ID_OPTIONS, 20, y + 8, W - 40, 20));
            y += 32;
        }
        // 14 DIP fits the 13 DIP box but not the box's own text, which starts about 16 DIP in.
        v.push((id, 20, y, 14, 20));
        v.push((id + LABEL, 42, y, W - 62, 20));
        y += 28;
    }
    y += 6;
    v.push((ID_LICENSE, 16, y, W - 36, 24));
    y += 30;
    v.push((ID_STATUS, 20, y, W - 40, 36));
    y += 46;
    v.push((IDOK.0, W - 20 - 96 - 8 - 96, y, 96, 30));
    v.push((IDCANCEL.0, W - 20 - 96, y, 96, 30));
    (v, y + 30 + 20)
}

fn place(hwnd: HWND, resize_window: bool) {
    let (dpi, webview, font, link_font) = ST.with(|s| s.borrow().as_ref().map(|s| (s.dpi, s.webview_missing, s.font, s.link_font))).unwrap_or_default();
    let k = |v: i32| v * dpi as i32 / 96;
    let (rects, h) = layout(webview);
    unsafe {
        for (id, x, y, w, hh) in rects {
            let c = item(hwnd, id);
            let _ = MoveWindow(c, k(x), k(y), k(w), k(hh), true);
            let f = if id == ID_LICENSE { link_font } else { font };
            SendMessageW(c, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
        }
        if resize_window {
            let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
            let mut r = RECT { left: 0, top: 0, right: k(W), bottom: k(h) };
            let _ = AdjustWindowRectExForDpi(&mut r, style, false, WINDOW_EX_STYLE(0), dpi);
            let (w, hh) = (r.right - r.left, r.bottom - r.top);
            let mut work = RECT::default();
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut _ as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            let x = work.left + (work.right - work.left - w) / 2;
            let y = work.top + (work.bottom - work.top - hh) / 2;
            let _ = SetWindowPos(hwnd, None, x, y, w, hh, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }
}

fn status(hwnd: HWND, text: &str, error: bool) {
    ST.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.error = error;
        }
    });
    set_text(hwnd, ID_STATUS, text);
}

fn enable_inputs(hwnd: HWND, on: bool) {
    let glass_ok = ST.with(|s| s.borrow().as_ref().is_some_and(|s| s.glass_ok));
    for id in [ID_DIR, ID_BROWSE, IDOK.0, IDCANCEL.0].into_iter().chain(BOXES).chain(BOXES.map(|b| b + LABEL)) {
        let on = on && (glass_ok || (id != ID_GLASS && id != ID_GLASS + LABEL));
        unsafe {
            let _ = EnableWindow(item(hwnd, id), on);
        }
    }
}

fn browse(hwnd: HWND) {
    unsafe {
        let Ok(d): Result<IFileOpenDialog> = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER) else { return };
        let _ = d.SetOptions(FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
        let title = wide(t("pick"));
        let _ = d.SetTitle(PCWSTR(title.as_ptr()));
        if d.Show(Some(hwnd)).is_err() {
            return;
        }
        let Ok(item) = d.GetResult() else { return };
        let Ok(p) = item.GetDisplayName(SIGDN_FILESYSPATH) else { return };
        let mut path = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        // Picking "D:\Tools" installs into "D:\Tools\Islet", so Islet's files never mix with others.
        if !path.trim_end_matches('\\').to_lowercase().ends_with("\\islet") {
            path = format!("{}\\Islet", path.trim_end_matches('\\'));
        }
        set_text(hwnd, ID_DIR, &path);
    }
}

fn start(hwnd: HWND) {
    let dir = match crate::logic::validate_dir(&get_text(hwnd, ID_DIR), &install::windir()) {
        Ok(d) => d,
        Err(key) => return status(hwnd, t(key), true),
    };
    let opts = Options { dir: dir.clone(), desktop: checked(hwnd, ID_DESKTOP), startup: checked(hwnd, ID_STARTUP) };
    let webview = ST.with(|s| s.borrow().as_ref().is_some_and(|s| s.webview_missing)) && checked(hwnd, ID_WEBVIEW);
    let first_run = crate::logic::first_run_tokens(checked(hwnd, ID_TASKBAR), checked(hwnd, ID_GLASS));
    ST.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            s.phase = Phase::Working;
            s.dir = dir;
            s.first_run = first_run;
        }
    });
    enable_inputs(hwnd, false);
    let h = hwnd.0 as isize;
    std::thread::spawn(move || {
        let hwnd = HWND(h as _);
        let step = |i: usize| unsafe {
            let _ = PostMessageW(Some(hwnd), WM_STEP, WPARAM(i), LPARAM(0));
        };
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        step(0);
        let r = if !install::close_islet(std::time::Duration::from_secs(15)) {
            Err(t("not_closed").to_string())
        } else {
            step(1);
            install::install(&opts).map(|()| {
                step(2);
                !webview || crate::webview::install()
            })
        };
        let _ = unsafe { PostMessageW(Some(hwnd), WM_DONE, WPARAM(0), LPARAM(Box::into_raw(Box::new(r)) as isize)) };
    });
}

fn finish(hwnd: HWND, r: std::result::Result<bool, String>) {
    enable_inputs(hwnd, true);
    match r {
        Ok(webview_ok) => {
            ST.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.phase = Phase::Done;
                }
            });
            status(hwnd, t(if webview_ok { "done" } else { "done_no_webview" }), !webview_ok);
            for id in [ID_DIR, ID_BROWSE].into_iter().chain(BOXES).chain(BOXES.map(|b| b + LABEL)) {
                unsafe {
                    let _ = EnableWindow(item(hwnd, id), false);
                }
            }
            set_text(hwnd, IDOK.0, t("launch"));
            set_text(hwnd, IDCANCEL.0, t("close"));
            unsafe {
                let _ = SetFocus(Some(item(hwnd, IDOK.0)));
            }
        }
        Err(e) => {
            ST.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.phase = Phase::Ready;
                }
            });
            status(hwnd, &e, true);
        }
    }
}

fn open_license() {
    let p = std::env::temp_dir().join("Islet-LICENSE.txt");
    if std::fs::write(&p, crate::install::license()).is_ok() {
        unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(p.as_os_str()), None, None, SW_SHOWNORMAL) };
    }
}

/// Draws the license line (an owner-drawn button: a link that is reachable with Tab and Space/Enter).
fn draw_link(di: &DRAWITEMSTRUCT) {
    let dark = ST.with(|s| s.borrow().as_ref().is_some_and(|s| s.dark));
    let bg = ST.with(|s| s.borrow().as_ref().map(|s| s.bg)).unwrap_or_default();
    unsafe {
        let mut r = di.rcItem;
        FillRect(di.hDC, &r, bg);
        SetBkMode(di.hDC, TRANSPARENT);
        SetTextColor(di.hDC, if dark { rgb(0x99, 0xEB, 0xFF) } else { rgb(0x00, 0x5F, 0xB8) });
        let text = t("license").replace("<a>", "").replace("</a>", "");
        let mut w: Vec<u16> = text.encode_utf16().collect();
        r.left += 4;
        DrawTextW(di.hDC, &mut w, &mut r, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        if di.itemState.0 & ODS_FOCUS.0 != 0 {
            let mut f = di.rcItem;
            let _ = DrawFocusRect(di.hDC, &mut f);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let colors = || ST.with(|s| s.borrow().as_ref().map(|s| (s.dark, s.bg, s.edit_bg, s.error))).unwrap_or_default();
    unsafe {
        match msg {
            WM_COMMAND => {
                let (id, code) = ((wp.0 & 0xFFFF) as i32, (wp.0 >> 16) as u32);
                let phase_done = ST.with(|s| s.borrow().as_ref().map(|s| s.phase == Phase::Done)).unwrap_or(false);
                let working = ST.with(|s| s.borrow().as_ref().map(|s| s.phase == Phase::Working)).unwrap_or(false);
                match id {
                    _ if working => {}
                    x if x == IDOK.0 && phase_done => {
                        let (dir, first_run) = ST.with(|s| s.borrow().as_ref().map(|s| (s.dir.clone(), s.first_run.clone()))).unwrap_or_default();
                        // A file from an earlier setup run must not override these choices at Islet's start.
                        install::save_first_run(&[]);
                        match install::launch(&dir, &first_run) {
                            Ok(()) => {
                                // Passed, so closing the window does not also save them for the next start.
                                ST.with(|s| {
                                    if let Some(s) = s.borrow_mut().as_mut() {
                                        s.first_run.clear();
                                    }
                                });
                                let _ = DestroyWindow(hwnd);
                            }
                            // The window stays; closing it saves the choices for the next start.
                            Err(e) => status(hwnd, &t("launch_failed").replace("{e}", &e.to_string()), true),
                        }
                    }
                    x if x == IDOK.0 => start(hwnd),
                    x if x == IDCANCEL.0 => {
                        let _ = DestroyWindow(hwnd);
                    }
                    ID_BROWSE => browse(hwnd),
                    ID_LICENSE => open_license(),
                    x if BOXES.contains(&(x - LABEL)) && code == STN_CLICKED => {
                        let b = x - LABEL;
                        set_checked(hwnd, b, !checked(hwnd, b));
                        let _ = SetFocus(Some(item(hwnd, b)));
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_STEP => {
                status(hwnd, t(STEPS[wp.0.min(2)]), false);
                LRESULT(0)
            }
            WM_DONE => {
                let r = *Box::from_raw(lp.0 as *mut std::result::Result<bool, String>);
                finish(hwnd, r);
                LRESULT(0)
            }
            WM_DRAWITEM => {
                if let Some(di) = (lp.0 as *const DRAWITEMSTRUCT).as_ref() {
                    draw_link(di);
                }
                LRESULT(1)
            }
            WM_SETCURSOR if HWND(wp.0 as _) == item(hwnd, ID_LICENSE) => {
                SetCursor(LoadCursorW(None, IDC_HAND).ok());
                LRESULT(1)
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let (dark, bg, _, error) = colors();
                let hdc = HDC(wp.0 as _);
                let is_status = HWND(lp.0 as _) == item(hwnd, ID_STATUS);
                let caption = HWND(lp.0 as _) == item(hwnd, ID_OPTIONS);
                let fg = match (is_status && error, caption, dark) {
                    (true, _, true) => rgb(0xFF, 0x99, 0xA4),
                    (true, _, false) => rgb(0xC4, 0x2B, 0x1C),
                    // The group caption in the secondary text colour, so it does not read as a box's label.
                    (false, true, true) => rgb(0x9E, 0x9E, 0x9E),
                    (false, true, false) => rgb(0x5F, 0x5F, 0x5F),
                    (false, false, true) => rgb(0xFF, 0xFF, 0xFF),
                    (false, false, false) => rgb(0x1A, 0x1A, 0x1A),
                };
                SetTextColor(hdc, fg);
                SetBkColor(hdc, if dark { rgb(0x20, 0x20, 0x20) } else { rgb(0xF3, 0xF3, 0xF3) });
                LRESULT(bg.0 as isize)
            }
            WM_CTLCOLOREDIT => {
                let (dark, _, edit_bg, _) = colors();
                let hdc = HDC(wp.0 as _);
                SetTextColor(hdc, if dark { rgb(0xFF, 0xFF, 0xFF) } else { rgb(0x1A, 0x1A, 0x1A) });
                SetBkColor(hdc, if dark { rgb(0x2D, 0x2D, 0x2D) } else { rgb(0xFF, 0xFF, 0xFF) });
                LRESULT(edit_bg.0 as isize)
            }
            WM_ERASEBKGND => {
                let (_, bg, ..) = colors();
                let mut r = RECT::default();
                let _ = GetClientRect(hwnd, &mut r);
                FillRect(HDC(wp.0 as _), &r, bg);
                LRESULT(1)
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                set_icons(hwnd, dpi);
                ST.with(|s| {
                    if let Some(s) = s.borrow_mut().as_mut() {
                        let _ = DeleteObject(s.font.into());
                        let _ = DeleteObject(s.link_font.into());
                        (s.font, s.link_font) = fonts(dpi);
                        s.dpi = dpi;
                    }
                });
                place(hwnd, false);
                if let Some(r) = (lp.0 as *const RECT).as_ref() {
                    let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                // Not while files are being written.
                if !ST.with(|s| s.borrow().as_ref().is_some_and(|s| s.phase == Phase::Working)) {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // Installed but closed without Launch: a running Islet (started from the new shortcut) gets the
                // ticked options now, else it applies them at its next start. Nothing ticked clears an old file.
                if let Some((dir, first_run)) = ST.with(|s| s.borrow_mut().as_mut().filter(|s| s.phase == Phase::Done).map(|s| (s.dir.clone(), std::mem::take(&mut s.first_run)))) {
                    if first_run.is_empty() || !install::islet_running() || install::launch(&dir, &first_run).is_err() {
                        install::save_first_run(&first_run);
                    }
                }
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// Shows the window and runs until it closes. Returns the process exit code.
pub fn run(dir: Option<String>) -> i32 {
    let dark = apps_dark();
    if dark {
        allow_dark(None);
    }
    unsafe {
        let icc = INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_STANDARD_CLASSES };
        let _ = InitCommonControlsEx(&icc);
        let Ok(module) = GetModuleHandleW(None) else { return 1 };
        let inst: HINSTANCE = module.into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: w!("Islet.Setup"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hIcon: LoadIconW(Some(inst), PCWSTR(1 as _)).or_else(|_| LoadIconW(None, IDI_APPLICATION)).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let title = wide(&t("title").replace("{v}", install::VERSION));
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let Ok(hwnd) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("Islet.Setup"), PCWSTR(title.as_ptr()), style, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, None, None, Some(inst), None) else {
            return 1;
        };
        let dpi = GetDpiForWindow(hwnd).max(96);
        set_icons(hwnd, dpi);
        let (font, link_font) = fonts(dpi);
        let (bg, edit_bg) = if dark { (CreateSolidBrush(rgb(0x20, 0x20, 0x20)), CreateSolidBrush(rgb(0x2D, 0x2D, 0x2D))) } else { (CreateSolidBrush(rgb(0xF3, 0xF3, 0xF3)), CreateSolidBrush(rgb(0xFF, 0xFF, 0xFF))) };
        let webview_missing = !crate::webview::installed();
        let glass_ok = crate::logic::glass_supported(windows_build());
        ST.with(|s| {
            *s.borrow_mut() = Some(State { dpi, dark, font, link_font, bg, edit_bg, webview_missing, phase: Phase::Ready, error: false, dir: String::new(), glass_ok, first_run: Vec::new() })
        });
        let d = BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &d as *const _ as _, size_of::<BOOL>() as u32);

        let child = |class: PCWSTR, text: &str, id: i32, style: u32, ex: u32| {
            let w = wide(text);
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(ex),
                class,
                PCWSTR(w.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                0,
                0,
                10,
                10,
                Some(hwnd),
                Some(HMENU(id as usize as _)),
                Some(inst),
                None,
            )
            .unwrap_or_default();
            if dark {
                allow_dark(Some(h));
                let theme = if class == w!("EDIT") { w!("DarkMode_CFD") } else { w!("DarkMode_Explorer") };
                let _ = SetWindowTheme(h, theme, PCWSTR::null());
            }
            h
        };
        let tab = WS_TABSTOP.0;
        child(w!("STATIC"), t("folder"), ID_DIR_LABEL, 0, 0);
        child(w!("EDIT"), &dir.unwrap_or_else(install::default_dir), ID_DIR, tab | ES_AUTOHSCROLL as u32, WS_EX_CLIENTEDGE.0);
        child(w!("BUTTON"), t("browse"), ID_BROWSE, tab | BS_PUSHBUTTON as u32, 0);
        // An upgrade keeps what the user chose before (they may have turned autostart off in Islet).
        let (desktop, startup) = install::previous_choices();
        let mut boxes = vec![(ID_DESKTOP, "desktop", desktop), (ID_STARTUP, "startup", startup)];
        if webview_missing {
            boxes.push((ID_WEBVIEW, "webview", true));
        }
        // Off by default, also on upgrades: an unticked box never turns anything off in Islet.
        let glass = if glass_ok { "glass" } else { "glass_unsupported" };
        boxes.extend([(ID_TASKBAR, "taskbar", false), (ID_GLASS, glass, false)]);
        for (id, key, on) in boxes {
            if id == ID_TASKBAR {
                child(w!("STATIC"), t("options"), ID_OPTIONS, 0, 0);
            }
            // The box keeps its text for screen readers; it is clipped, and the label next to it is drawn in
            // the theme colour (dark themed check boxes draw their own text black).
            child(w!("BUTTON"), t(key), id, tab | BS_AUTOCHECKBOX as u32, 0);
            // SS_NOTIFY | SS_ENDELLIPSIS: one line, so a long translation is never cut in half by the row height.
            child(w!("STATIC"), t(key), id + LABEL, 0x100 | 0x4000, 0);
            set_checked(hwnd, id, on);
            if id == ID_GLASS && !glass_ok {
                let _ = EnableWindow(item(hwnd, id), false);
                let _ = EnableWindow(item(hwnd, id + LABEL), false);
            }
        }
        child(w!("BUTTON"), &t("license").replace("<a>", "").replace("</a>", ""), ID_LICENSE, tab | BS_OWNERDRAW as u32, 0);
        child(w!("STATIC"), "", ID_STATUS, 0, 0);
        child(w!("BUTTON"), t("install"), IDOK.0, tab | BS_DEFPUSHBUTTON as u32, 0);
        child(w!("BUTTON"), t("cancel"), IDCANCEL.0, tab | BS_PUSHBUTTON as u32, 0);
        if !install::has_payload() {
            status(hwnd, t("no_payload"), true);
            let _ = EnableWindow(item(hwnd, IDOK.0), false);
        }
        place(hwnd, true);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetFocus(Some(item(hwnd, IDOK.0)));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        ST.with(|s| {
            if let Some(s) = s.borrow_mut().take() {
                let _ = DeleteObject(s.font.into());
                let _ = DeleteObject(s.link_font.into());
                let _ = DeleteObject(s.bg.into());
                let _ = DeleteObject(s.edit_bg.into());
            }
        });
        0
    }
}

/// Title bar and Alt+Tab icons from icon 1 at the window's DPI (the class icon is sized for the system DPI).
/// shortcut: icons of a previous DPI are not destroyed, fine for a window that lives a minute.
unsafe fn set_icons(hwnd: HWND, dpi: u32) {
    let Ok(inst) = (unsafe { GetModuleHandleW(None) }) else { return };
    for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
        let n = unsafe { GetSystemMetricsForDpi(metric, dpi) };
        if let Ok(i) = unsafe { LoadIconWithScaleDown(Some(inst.into()), PCWSTR(1 as _), n, n) } {
            unsafe { SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(i.0 as isize))) };
        }
    }
}
