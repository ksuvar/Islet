//! The web tab's floating browser: a small rounded window with a toolbar on top (its own tiny WebView2
//! page: grip, Back, address, pop out, "+ Add site", minimize, close) and the site's WebView2 below.
//! It is created on open and destroyed on close; closing the controllers ends the browser processes.
//! Everything runs on the UI thread (WebView2 calls back there).
//!
//! Modes: anchored under the card (the tab holds the card open; closes when another app takes the
//! foreground or the tab hides), popped out (stays open by itself), minimized (hidden but alive, so music
//! keeps playing; clicking a card brings it back). The tab hears about every change as
//! `Event::Custom("web.state", {url})` and `"web.closed"`; "+ Add site" sends `"web.pin", {url, title}`
//! after saving the page's favicon to [`icon_path`]; a pinned site's favicon seen for the first time is
//! saved too and announced as `"web.icon"`.

use super::{ext, host, normalize, resolve};
use crate::event::{Event, Sender};
use crate::i18n::t;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::path::PathBuf;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, FaviconChangedEventHandler, GetFaviconCompletedHandler,
    HistoryChangedEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler, ProfileAddBrowserExtensionCompletedHandler, SourceChangedEventHandler,
    WebMessageReceivedEventHandler,
};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CLASS: PCWSTR = w!("Islet.WebWindow");
/// Window size and toolbar height in DIPs.
const SIZE: (i32, i32) = (480, 720);
const BAR: i32 = 44;
/// Posted by the toolbar's grip: start a window move (outside the WebView2 callback).
const WM_DRAG: u32 = WM_APP + 0x57;
pub const BLANK: &str = "about:blank";
const TOOLBAR: &str = include_str!("toolbar.html");

struct Host {
    hwnd: HWND,
    sender: Sender,
    bar: Option<(ICoreWebView2Controller, ICoreWebView2)>,
    page: Option<(ICoreWebView2Controller, ICoreWebView2)>,
    /// Where the page goes once its WebView is ready.
    pending: String,
    popped: bool,
    hidden: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
    /// Hosts of the pinned sites (their favicons are cached when first seen).
    static PINNED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

type W62 = w62::core::Result<()>;

fn w62h(h: HWND) -> w62::Win32::Foundation::HWND {
    w62::Win32::Foundation::HWND(h.0)
}

fn e62(e: w62::core::Error) -> Error {
    Error::new(HRESULT(e.code().0), e.message())
}

/// Where the favicon of `host` is kept (`%APPDATA%\Islet\WebTab\icons`).
pub fn icon_path(host: &str) -> PathBuf {
    let name: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
    ext::root().join("icons").join(format!("{name}.png"))
}

pub fn set_pinned(hosts: Vec<String>) {
    PINNED.with(|p| *p.borrow_mut() = hosts);
}

fn hwnd() -> Option<HWND> {
    HOST.with(|h| h.borrow().as_ref().map(|h| h.hwnd))
}

fn page() -> Option<ICoreWebView2> {
    HOST.with(|h| h.borrow().as_ref().and_then(|h| h.page.as_ref().map(|p| p.1.clone())))
}

/// Shown under the card (the tab keeps the card open meanwhile).
pub fn anchored() -> bool {
    HOST.with(|h| h.borrow().as_ref().is_some_and(|h| !h.popped && !h.hidden))
}

pub fn close() {
    if let Some(h) = hwnd() {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

/// The tab hides: an anchored window goes with it; a popped out or minimized one stays.
pub fn close_anchored() {
    if anchored() {
        close();
    }
}

fn source(wv: &ICoreWebView2) -> String {
    let mut p = w62::core::PWSTR::null();
    if unsafe { wv.Source(&mut p) }.is_err() {
        return String::new();
    }
    webview2_com::CoTaskMemPWSTR::from(p).to_string()
}

fn title(wv: &ICoreWebView2) -> String {
    let mut p = w62::core::PWSTR::null();
    if unsafe { wv.DocumentTitle(&mut p) }.is_err() {
        return String::new();
    }
    webview2_com::CoTaskMemPWSTR::from(p).to_string()
}

pub fn current_url() -> Option<String> {
    page().map(|wv| source(&wv)).filter(|u| u != BLANK)
}

/// Opens the window (or brings it back) on `url`; `None` ("Add a site") focuses the address field (a new
/// window starts blank).
pub fn open(anchor: RECT, owner: HWND, sender: &Sender, url: Option<&str>, exts: &[String]) -> Result<()> {
    if let Some(h) = hwnd() {
        let unpop = HOST.with(|x| {
            let mut x = x.borrow_mut();
            let x = x.as_mut()?;
            x.hidden = false;
            Some(!x.popped)
        });
        unsafe {
            if unpop == Some(true) {
                let r = place(anchor, owner);
                let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER);
            }
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
        match url {
            // Already on that site (maybe deeper in it): just bring the window back.
            Some(u) if current_url().is_some_and(|c| host(&c).eq_ignore_ascii_case(host(u))) => {}
            Some(u) => {
                if let Some(wv) = page() {
                    unsafe { wv.Navigate(&w62::core::HSTRING::from(u)).map_err(e62)? };
                }
                HOST.with(|x| x.borrow_mut().as_mut().map(|x| x.pending = u.to_string()));
            }
            None => focus_address(),
        }
        push_state();
        return Ok(());
    }
    create(anchor, owner, sender, url.unwrap_or(BLANK), exts)
}

fn place(anchor: RECT, owner: HWND) -> RECT {
    let k = unsafe { GetDpiForWindow(owner) }.max(96) as i32;
    crate::window::popup_rect(anchor, SIZE.0 * k / 96, SIZE.1 * k / 96, 8 * k / 96)
}

fn create(anchor: RECT, owner: HWND, sender: &Sender, url: &str, exts: &[String]) -> Result<()> {
    let r = place(anchor, owner);
    unsafe {
        let inst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst, lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc); // fails harmlessly after the first time
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            CLASS,
            &HSTRING::from(t("tab.web")),
            WS_POPUP | WS_CLIPCHILDREN | WS_BORDER,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            Some(owner),
            None,
            Some(inst),
            None,
        )?;
        let dark = BOOL(crate::shell::apps_dark() as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, size_of::<BOOL>() as u32);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        HOST.with(|h| *h.borrow_mut() = Some(Host { hwnd, sender: sender.clone(), bar: None, page: None, pending: url.to_string(), popped: false, hidden: false }));

        let exts: Vec<ext::Ext> = exts.iter().filter_map(|e| ext::parse(e)).collect();
        let options = webview2_com::CoreWebView2EnvironmentOptions::default();
        options.set_are_browser_extensions_enabled(!exts.is_empty());
        let options: ICoreWebView2EnvironmentOptions = options.into();
        let sender = sender.clone();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
            hr?;
            let env = env.ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_POINTER))?;
            let bar = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl| {
                hr?;
                attach_bar(hwnd, ctl.ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_POINTER))?)
            }));
            env.CreateCoreWebView2Controller(w62h(hwnd), &bar)?;
            let page = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl| {
                hr?;
                attach_page(hwnd, ctl.ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_POINTER))?, &exts, &sender)
            }));
            env.CreateCoreWebView2Controller(w62h(hwnd), &page)
        }));
        let r = CreateCoreWebView2EnvironmentWithOptions(w62::core::PCWSTR::null(), &w62::core::HSTRING::from(ext::root().as_os_str()), &options, &handler);
        if let Err(e) = r {
            crate::log_warn!("web: WebView2 unavailable: {e}");
            let _ = DestroyWindow(hwnd);
            return Err(e62(e));
        }
    }
    crate::log_info!("web window opened");
    Ok(())
}

/// Toolbar on top, page below (client px).
fn layout(h: HWND) {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    let bar = BAR * unsafe { GetDpiForWindow(h) }.max(96) as i32 / 96;
    let rect = |top: i32, bottom: i32| w62::Win32::Foundation::RECT { left: 0, top, right: r.right, bottom: bottom.max(top) };
    let (b, p) = HOST.with(|x| x.borrow().as_ref().map(|x| (x.bar.as_ref().map(|b| b.0.clone()), x.page.as_ref().map(|p| p.0.clone()))).unwrap_or_default());
    unsafe {
        if let Some(b) = b {
            let _ = b.SetBounds(rect(0, bar));
        }
        if let Some(p) = p {
            let _ = p.SetBounds(rect(bar, r.bottom));
        }
    }
}

/// Is `hwnd` still the window being set up? Otherwise the controller is closed (closed while starting).
fn alive(hwnd: HWND, ctl: &ICoreWebView2Controller) -> bool {
    let ok = self::hwnd() == Some(hwnd);
    if !ok {
        unsafe {
            let _ = ctl.Close();
        }
    }
    ok
}

fn common(ctl: &ICoreWebView2Controller, wv: &ICoreWebView2) {
    use w62::core::Interface;
    unsafe {
        if let Ok(c2) = ctl.cast::<ICoreWebView2Controller2>() {
            let (r, g, b) = if crate::shell::apps_dark() { (32, 32, 32) } else { (243, 243, 243) };
            let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: r, G: g, B: b });
        }
        if let Ok(s) = wv.Settings() {
            let _ = s.SetIsStatusBarEnabled(false);
            let _ = s.SetAreDevToolsEnabled(cfg!(debug_assertions));
        }
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

fn toolbar_html(focus: bool) -> String {
    let mut s = TOOLBAR
        .replace("{{theme}}", if crate::shell::apps_dark() { "dark" } else { "light" })
        .replace("{{autofocus}}", if focus { "autofocus" } else { "" })
        .replace("{{lang}}", &html_escape(crate::i18n::current()));
    for (k, key) in [
        ("drag", "web.drag"),
        ("back", "web.back"),
        ("address", "web.address"),
        ("popout", "web.popout"),
        ("add_site", "web.add_site"),
        ("pinned", "web.pinned"),
        ("minimize", "web.minimize"),
        ("close", "web.close"),
    ] {
        s = s.replace(&format!("{{{{{k}}}}}"), &html_escape(t(key)));
    }
    s
}

/// The toolbar: our own page, never navigates away; its buttons post `{op}` messages.
fn attach_bar(hwnd: HWND, ctl: ICoreWebView2Controller) -> W62 {
    if !alive(hwnd, &ctl) {
        return Ok(());
    }
    use w62::core::Interface;
    unsafe {
        let wv = ctl.CoreWebView2()?;
        common(&ctl, &wv);
        if let Ok(c4) = ctl.cast::<ICoreWebView2Controller4>() {
            let _ = c4.SetAllowExternalDrop(false);
        }
        if let Ok(s) = wv.Settings() {
            let _ = s.SetAreDefaultContextMenusEnabled(false);
            let _ = s.SetIsZoomControlEnabled(false);
        }
        let mut token = 0i64;
        wv.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_wv, args| {
                if let Some(args) = args {
                    let mut uri = w62::core::PWSTR::null();
                    args.Uri(&mut uri)?;
                    let uri = webview2_com::CoTaskMemPWSTR::from(uri).to_string();
                    if !uri.starts_with("data:") && !uri.starts_with("about:") {
                        args.SetCancel(true)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_wv, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args {
                    let mut p = w62::core::PWSTR::null();
                    args.WebMessageAsJson(&mut p)?;
                    let msg: Value = serde_json::from_str(&webview2_com::CoTaskMemPWSTR::from(p).to_string()).unwrap_or_default();
                    on_bar(hwnd, &msg);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let focus = HOST.with(|x| x.borrow().as_ref().is_some_and(|x| x.pending == BLANK));
        HOST.with(|x| x.borrow_mut().as_mut().map(|x| x.bar = Some((ctl.clone(), wv.clone()))));
        layout(hwnd);
        // NavigateToString content loads as a `data:` URI, which the handler above lets through.
        wv.NavigateToString(&w62::core::HSTRING::from(toolbar_html(focus)))?;
        if focus {
            let _ = ctl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
        }
    }
    Ok(())
}

/// The site: pop-ups stay in the window, extensions load into its profile, the toolbar follows it.
fn attach_page(hwnd: HWND, ctl: ICoreWebView2Controller, exts: &[ext::Ext], sender: &Sender) -> W62 {
    if !alive(hwnd, &ctl) {
        return Ok(());
    }
    use w62::core::Interface;
    unsafe {
        let wv = ctl.CoreWebView2()?;
        common(&ctl, &wv);
        let mut token = 0i64;
        let nav = wv.clone();
        wv.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args {
                    let mut p = w62::core::PWSTR::null();
                    args.Uri(&mut p)?;
                    let uri = webview2_com::CoTaskMemPWSTR::from(p).to_string();
                    args.SetHandled(true)?;
                    if normalize(&uri).is_some() {
                        nav.Navigate(&w62::core::HSTRING::from(uri))?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(|_wv, _args| {
                push_state();
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(|_wv, _args| {
                push_state();
                Ok(())
            })),
            &mut token,
        )?;
        // Older WebView2 runtimes have no favicon API: cards then show a letter.
        if let Ok(w15) = wv.cast::<ICoreWebView2_15>() {
            let s = sender.clone();
            w15.add_FaviconChanged(
                &FaviconChangedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        cache_pinned_icon(&wv, &s);
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
        if !exts.is_empty()
            && let Ok(profile) = wv.cast::<ICoreWebView2_13>().and_then(|w| w.Profile()).and_then(|p| p.cast::<ICoreWebView2Profile7>())
        {
            for e in exts {
                match ext::ready(e) {
                    Some(dir) => add_extension(&profile, &dir),
                    None => {
                        if let ext::Ext::Store(id) = e {
                            super::fetch_later(id, sender);
                        }
                    }
                }
            }
        }
        let url = HOST.with(|x| {
            let mut x = x.borrow_mut();
            let x = x.as_mut()?;
            x.page = Some((ctl.clone(), wv.clone()));
            Some(x.pending.clone())
        });
        layout(hwnd);
        if let Some(url) = url {
            wv.Navigate(&w62::core::HSTRING::from(url))?;
        }
    }
    Ok(())
}

pub fn add_extension(profile: &ICoreWebView2Profile7, dir: &std::path::Path) {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let done = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(move |hr, _ext| {
        if let Err(e) = hr {
            crate::log_warn!("web: extension {name} not loaded: {e}");
        }
        Ok(())
    }));
    unsafe {
        if let Err(e) = profile.AddBrowserExtension(&w62::core::HSTRING::from(dir.as_os_str()), &done) {
            crate::log_warn!("web: extension not loaded: {e}");
        }
    }
}

/// A store extension finished downloading: load it now if the window is up.
pub fn extension_ready(dir: &std::path::Path) {
    use w62::core::Interface;
    if let Some(p) = page().and_then(|w| w.cast::<ICoreWebView2_13>().ok()).and_then(|w| unsafe { w.Profile() }.ok()).and_then(|p| p.cast::<ICoreWebView2Profile7>().ok()) {
        add_extension(&p, dir);
    }
}

fn is_pinned(url: &str) -> bool {
    let h = host(url).to_ascii_lowercase();
    PINNED.with(|p| p.borrow().contains(&h))
}

/// Toolbar state: address, Back, whether "+ Add site" applies, pinned, popped out.
fn push_state() {
    let Some((bar, page, popped, sender)) = HOST.with(|x| {
        let x = x.borrow();
        let x = x.as_ref()?;
        Some((x.bar.as_ref().map(|b| b.1.clone()), x.page.as_ref().map(|p| p.1.clone()), x.popped, x.sender.clone()))
    }) else {
        return;
    };
    let url = page.as_ref().map(source).filter(|u| u != BLANK).unwrap_or_default();
    let mut back = w62::core::BOOL(0);
    if let Some(p) = &page {
        let _ = unsafe { p.CanGoBack(&mut back) };
    }
    let web = normalize(&url).is_some();
    if let Some(bar) = bar {
        let msg = json!({"op": "state", "url": url, "back": back.as_bool(), "web": web, "pinned": web && is_pinned(&url), "popped": popped});
        unsafe {
            let _ = bar.PostWebMessageAsJson(&w62::core::HSTRING::from(msg.to_string()));
        }
    }
    sender.send(Event::Custom("web.state", json!({ "url": url })));
}

fn focus_address() {
    let bar = HOST.with(|x| x.borrow().as_ref().and_then(|x| x.bar.clone()));
    if let Some((ctl, wv)) = bar {
        unsafe {
            let _ = ctl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
            let _ = wv.PostWebMessageAsJson(&w62::core::HSTRING::from(r#"{"op":"focus"}"#));
        }
    }
}

/// A toolbar button or the address field.
fn on_bar(hwnd: HWND, msg: &Value) {
    let page = HOST.with(|x| x.borrow().as_ref().and_then(|x| x.page.clone()));
    match msg["op"].as_str().unwrap_or_default() {
        "drag" => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_DRAG, WPARAM(0), LPARAM(0));
        },
        "back" => {
            if let Some((_, wv)) = page {
                let _ = unsafe { wv.GoBack() };
            }
        }
        "go" => {
            if let (Some((ctl, wv)), Some(url)) = (page, resolve(msg["text"].as_str().unwrap_or_default())) {
                unsafe {
                    let _ = wv.Navigate(&w62::core::HSTRING::from(url));
                    let _ = ctl.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
            }
        }
        "pop" => {
            HOST.with(|x| x.borrow_mut().as_mut().map(|x| x.popped = !x.popped));
            push_state();
        }
        "pin" => {
            if let Some((_, wv)) = page {
                pin(&wv);
            }
        }
        "min" => {
            HOST.with(|x| x.borrow_mut().as_mut().map(|x| x.hidden = true));
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            push_state();
        }
        "close" => unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        },
        _ => {}
    }
}

/// "+ Add site": saves the favicon, then tells the tab to pin the page.
fn pin(wv: &ICoreWebView2) {
    let url = source(wv);
    let Some(sender) = HOST.with(|x| x.borrow().as_ref().map(|x| x.sender.clone())) else { return };
    if normalize(&url).is_none() {
        return;
    }
    let ev = Event::Custom("web.pin", json!({ "url": url, "title": title(wv) }));
    save_favicon(wv, icon_path(host(&url)), sender, ev);
}

/// The page's favicon for a pinned site that has none yet.
fn cache_pinned_icon(wv: &ICoreWebView2, sender: &Sender) {
    let url = source(wv);
    let h = host(&url).to_ascii_lowercase();
    if normalize(&url).is_none() || !is_pinned(&url) || icon_path(&h).exists() {
        return;
    }
    save_favicon(wv, icon_path(&h), sender.clone(), Event::Custom("web.icon", Value::String(h)));
}

/// Writes the current favicon (PNG) to `path`, then sends `done` (also when there is no favicon).
fn save_favicon(wv: &ICoreWebView2, path: PathBuf, sender: Sender, done: Event) {
    use w62::core::Interface;
    let Ok(wv15) = wv.cast::<ICoreWebView2_15>() else {
        sender.send(done);
        return;
    };
    let (s2, d2) = (sender.clone(), done.clone());
    let handler = GetFaviconCompletedHandler::create(Box::new(move |hr, stream| {
        if let (Ok(()), Some(stream)) = (hr, stream) {
            // Same COM object across the two `windows` versions.
            let stream = unsafe { windows::Win32::System::Com::IStream::from_raw(stream.into_raw()) };
            if let Some(png) = read_stream(&stream).filter(|b| !b.is_empty()) {
                let ok = path.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok()) && std::fs::write(&path, png).is_ok();
                if !ok {
                    crate::log_warn!("web: favicon not saved");
                }
            }
        }
        s2.send(d2);
        Ok(())
    }));
    if unsafe { wv15.GetFavicon(COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG, &handler) }.is_err() {
        sender.send(done);
    }
}

/// Whole stream, at most 1 MB.
fn read_stream(s: &windows::Win32::System::Com::IStream) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let mut n = 0u32;
        let hr = unsafe { s.Read(buf.as_mut_ptr() as _, buf.len() as u32, Some(&mut n)) };
        if hr.is_err() {
            return None;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if n == 0 || out.len() > 1 << 20 {
            break;
        }
    }
    (out.len() <= 1 << 20).then_some(out)
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_SIZE => {
            layout(h);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Some(r) = unsafe { (lp.0 as *const RECT).as_ref() } {
                unsafe {
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            LRESULT(0)
        }
        WM_DRAG => {
            unsafe {
                let _ = ReleaseCapture();
                SendMessageW(h, WM_SYSCOMMAND, Some(WPARAM((SC_MOVE | HTCAPTION) as usize)), None);
            }
            LRESULT(0)
        }
        WM_ACTIVATE if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE => {
            // Another app took the foreground: an anchored window goes away. Our own dialogs do not count.
            let to = HWND(lp.0 as _);
            let ours = !to.is_invalid() && unsafe { GetAncestor(to, GA_ROOTOWNER) } == h;
            if !ours && anchored() {
                unsafe {
                    let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(h);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Some(host) = HOST.with(|d| d.borrow_mut().take()) {
                // Closing the controllers ends the window's browser processes.
                for (c, _) in host.bar.into_iter().chain(host.page) {
                    unsafe {
                        let _ = c.Close();
                    }
                }
                host.sender.send(Event::Custom("web.closed", Value::Null));
                crate::log_info!("web window closed");
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}
