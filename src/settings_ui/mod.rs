//! Settings window: a normal top-level window hosting WebView2 (webview2-com), created when opened and
//! destroyed (with its WebView2 processes) when closed. The page is served from the embedded asset table
//! below on `https://islet.local/` (WebResourceRequested; nothing touches the network or the disk).
//!
//! Pages: `web/pages/<id>.js`, one file per sidebar entry, plus ONE line in `pages!` (that line embeds the
//! file and fixes its place in the sidebar, whose order the contract fixes). Shared code: `web/app.js`
//! (IPC, page registry, sidebar, search), `web/controls.js` (setting rows), `web/app.css`.
//!
//! IPC (JSON strings both ways):
//!   page -> Rust  `{op:"get"}` | `{op:"set", path, value}` | `{op:"action", name, arg, id?}`
//!   Rust -> page  `{op:"settings", settings, strings, meta}` (reply to get)
//!                 `{op:"changed", settings, paths}` (after any change, from anywhere)
//!                 `{op:"error", path, error}` (a rejected set)
//!                 `{op:"reply", id, value}` (answer to a `settings_ui.*` / `about.*` action, see `native.rs`)
//!                 `{op:"status", key, text, tone}` (a feature reporting on an action, see [`status`])
//! Other actions become `Event::Action(Action::Ipc(name, arg))` for whichever feature owns them.
//!
//! Action status: a feature that handles an action from the page answers with
//! `settings_ui::status("agents.claude", "Connected", "ok")` on the UI thread, or from any thread with
//! `sender.send(Event::Custom("settings_ui.status", json!({"key": .., "text": .., "tone": "ok"|"warn"|"error"|""})))`.
//! Keys the pages listen on: `agents.<connector id>` (also asked with action `agents.status`, arg = id, when
//! the AI agents page opens), `streaming.obs` (action `streaming.obs_connect`),
//! `widgets.place` (action `widgets.locate`). A row that sent an action shows
//! "Working..." until its key reports, and clears it after 15 s without an answer.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Sender};
use serde_json::{Value, json};
use std::cell::RefCell;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler, WebMessageReceivedEventHandler, WebResourceRequestedEventHandler};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

mod native;
mod theme;
pub mod open_anim;

const CLASS: PCWSTR = w!("Islet.Settings");
const ORIGIN: &str = "https://islet.local/";
/// A picker answered (`{id, value}`), from [`dialog_thread`].
const PICKED: &str = "settings_ui.picked";

/// Every file of `web/`, packed by `build.rs` like a translation folder (`i18n::unpack`).
static WEB_PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/settings_web.bin"));

thread_local! {
    /// `web/` unpacked while the settings window is open (dropped in WM_DESTROY).
    static WEB: RefCell<Option<Vec<(String, String)>>> = const { RefCell::new(None) };
}

/// A file below `web/` (`pages/about.js`).
fn web_file(path: &str) -> Option<Vec<u8>> {
    WEB.with(|w| w.borrow_mut().get_or_insert_with(|| crate::i18n::unpack(WEB_PACKED)).iter().find(|(n, _)| n == path).map(|(_, b)| b.as_bytes().to_vec()))
}

macro_rules! assets {
    ($($path:literal => $mime:literal),* $(,)?) => { &[$(($path, $mime)),*] };
}

/// Shared files of the settings page.
const FILES: &[(&str, &str)] = assets![
    "index.html" => "text/html; charset=utf-8",
    "app.css" => "text/css; charset=utf-8",
    "app.js" => "text/javascript; charset=utf-8",
    "controls.js" => "text/javascript; charset=utf-8",
    "preview.js" => "text/javascript; charset=utf-8",
    "islet.svg" => "image/svg+xml",
];

macro_rules! pages {
    ($($id:literal),* $(,)?) => { &[$($id),*] };
}

/// Settings pages in sidebar order. The contract fixes this order in every language; never sort it.
/// Add a page: `web/pages/<id>.js` (it calls `Islet.page("<id>", ...)`) + one line here.
const PAGES: &[&str] = pages![
    "general",
    "accessibility",
    "appearance",
    "island",
    "taskbar",
    "panels",
    "widgets",
    "wallpaper",
    "calls",
    "streaming",
    "gaming",
    "agents",
    "tools",
    "keys",
    "about",
];

/// (content type, bytes) for a path below `ORIGIN`; `pages.json` lists the page ids in order.
fn asset(path: &str) -> Option<(&'static str, std::borrow::Cow<'static, [u8]>)> {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let path = if path.is_empty() { "index.html" } else { path };
    if path == "pages.json" {
        return Some(("application/json", serde_json::to_vec(PAGES).unwrap_or_default().into()));
    }
    if let Some(id) = path.strip_prefix("pages/").and_then(|p| p.strip_suffix(".js")) {
        return PAGES.iter().find(|i| **i == id).and_then(|_| web_file(path)).map(|b| ("text/javascript; charset=utf-8", b.into()));
    }
    FILES.iter().find(|(p, _)| *p == path).and_then(|(_, m)| web_file(path).map(|b| (*m, b.into())))
}

struct Host {
    hwnd: HWND,
    sender: Sender,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
    /// Glass: transient backdrop behind a transparent page (`theme::wants_glass`).
    glass: bool,
    /// The close animation is covering the window; it is about to be destroyed.
    closing: bool,
}

thread_local! {
    static HOST: RefCell<Option<Host>> = const { RefCell::new(None) };
}

fn w62(h: HWND) -> w62::Win32::Foundation::HWND {
    w62::Win32::Foundation::HWND(h.0)
}

fn client_rect(h: HWND) -> w62::Win32::Foundation::RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(h, &mut r);
    }
    w62::Win32::Foundation::RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

/// Sends a JSON message to the page (no-op when the window is closed or still loading).
pub fn post(v: &Value) {
    HOST.with(|h| {
        if let Some(wv) = h.borrow().as_ref().and_then(|h| h.webview.clone()) {
            unsafe {
                let _ = wv.PostWebMessageAsJson(&w62::core::HSTRING::from(v.to_string()));
            }
        }
    });
}

pub fn is_open() -> bool {
    HOST.with(|h| h.borrow().is_some())
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_SIZE => {
            HOST.with(|host| {
                if let Some(c) = host.borrow().as_ref().and_then(|x| x.controller.clone()) {
                    unsafe {
                        let _ = c.SetBounds(client_rect(h));
                    }
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            crate::shell::set_window_icons(h);
            // Take the size Windows suggests for the new DPI; WM_SIZE then re-fits the WebView.
            if let Some(r) = unsafe { (lp.0 as *const RECT).as_ref() } {
                unsafe {
                    let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            if let Some(mmi) = unsafe { (lp.0 as *mut MINMAXINFO).as_mut() } {
                let k = unsafe { GetDpiForWindow(h) }.max(96) as i32;
                mmi.ptMinTrackSize = POINT { x: 640 * k / 96, y: 480 * k / 96 };
            }
            LRESULT(0)
        }
        // The close animation destroys the window when it has covered it (`open_anim`).
        WM_CLOSE if open_anim::active() => {
            let sender = HOST.with(|x| {
                x.borrow_mut().as_mut().map(|x| {
                    x.closing = true;
                    x.sender.clone()
                })
            });
            match sender {
                Some(s) => s.send(Event::Custom(open_anim::CLOSING, Value::Null)),
                None => unsafe {
                    let _ = DestroyWindow(h);
                },
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            WEB.with(|w| w.borrow_mut().take());
            // Dropping the controller releases the WebView2 browser processes.
            let host = HOST.with(|x| x.borrow_mut().take());
            let closed_sender = host.as_ref().map(|h| h.sender.clone());
            if let Some(c) = host.and_then(|h| h.controller) {
                unsafe {
                    let _ = c.Close();
                }
            }
            crate::log_info!("settings window closed");
            if let Some(s) = closed_sender {
                s.send(Event::Custom("settings_ui.closed", Value::Null));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(h, m, wp, lp) },
    }
}

/// Opens (or brings back) the window; returns the new window when one was created, cloaked if `cloaked`.
fn open(sender: &Sender, anchor: Option<RECT>, cloaked: bool, glass: bool) -> Result<Option<HWND>> {
    if let Some((hwnd, closing)) = HOST.with(|h| h.borrow().as_ref().map(|x| (x.hwnd, x.closing))) {
        unsafe {
            if !closing {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
                return Ok(None);
            }
            // Reopened while the close animation covers it: finish the close now and open a new one.
            let _ = DestroyWindow(hwnd);
        }
    }
    unsafe {
        let inst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
        let dark = crate::shell::apps_dark();
        let bg = class_brush(dark, glass);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: crate::shell::app_icon(crate::shell::icon_size(false, 96)),
            hbrBackground: bg,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // Centred on the island's monitor, at its DPI.
        let r = open_anim::initial_rect(anchor);
        let title = HSTRING::from(crate::i18n::t("settings.title"));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            &title,
            WS_OVERLAPPEDWINDOW,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(inst),
            None,
        )?;
        SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, bg.0 as isize);
        crate::shell::set_window_icons(hwnd);
        theme::apply(hwnd, dark, glass);
        if cloaked {
            open_anim::cloak(hwnd, true);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        HOST.with(|x| *x.borrow_mut() = Some(Host { hwnd, sender: sender.clone(), controller: None, webview: None, glass, closing: false }));

        let data = crate::log::data_dir().join("WebView2");
        let sender = sender.clone();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |hr, env| {
            hr?;
            let env = env.ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_POINTER))?;
            let env2 = env.clone();
            let ctl_handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |hr, ctl| {
                hr?;
                let ctl = ctl.ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_POINTER))?;
                attach(hwnd, &env2, ctl, sender)
            }));
            env.CreateCoreWebView2Controller(w62(hwnd), &ctl_handler)
        }));
        let options = webview2_com::CoreWebView2EnvironmentOptions::default();
        options.set_additional_browser_arguments(open_anim::BROWSER_ARGS.into());
        let options: ICoreWebView2EnvironmentOptions = options.into();
        let r = CreateCoreWebView2EnvironmentWithOptions(w62::core::PCWSTR::null(), &w62::core::HSTRING::from(data.as_os_str()), &options, &handler);
        if let Err(e) = r {
            crate::log_warn!("settings: WebView2 unavailable: {e}");
            crate::services::update::webview2_missing();
            let _ = DestroyWindow(hwnd);
            return Ok(None);
        }
        crate::log_info!("settings window opened");
        Ok(Some(hwnd))
    }
}

/// Answers a request for `https://islet.local/...` from the embedded assets (404 otherwise).
fn serve(env: &ICoreWebView2Environment, args: &ICoreWebView2WebResourceRequestedEventArgs) -> w62::core::Result<()> {
    use w62::core::Interface;
    unsafe {
        let mut uri = w62::core::PWSTR::null();
        args.Request()?.Uri(&mut uri)?;
        let uri = webview2_com::CoTaskMemPWSTR::from(uri).to_string();
        let found = uri.strip_prefix(ORIGIN).and_then(asset);
        let (status, reason, mime, body) = match &found {
            Some((mime, body)) => (200, "OK", *mime, &body[..]),
            None => (404, "Not Found", "text/plain", &b"not found"[..]),
        };
        // The stream crosses from windows 0.101 to webview2-com's windows 0.62: same COM object, same IID.
        let stream = windows::Win32::UI::Shell::SHCreateMemStream(Some(body)).ok_or_else(|| w62::core::Error::from(w62::Win32::Foundation::E_OUTOFMEMORY))?;
        let stream = w62::Win32::System::Com::IStream::from_raw(windows::core::Interface::into_raw(stream));
        let headers = format!("Content-Type: {mime}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'");
        let resp = env.CreateWebResourceResponse(&stream, status, &w62::core::HSTRING::from(reason), &w62::core::HSTRING::from(headers))?;
        args.SetResponse(&resp)
    }
}

/// Controller ready: size it, serve the assets, wire IPC, load the page.
fn attach(hwnd: HWND, env: &ICoreWebView2Environment, ctl: ICoreWebView2Controller, sender: Sender) -> w62::core::Result<()> {
    // The window may have been closed while WebView2 was starting.
    if !HOST.with(|h| h.borrow().as_ref().is_some_and(|x| x.hwnd == hwnd)) {
        unsafe {
            let _ = ctl.Close();
        }
        return Ok(());
    }
    unsafe {
        use w62::core::Interface;
        ctl.SetBounds(client_rect(hwnd))?;
        page_background(&ctl);
        // A file dropped on the window would navigate to it (and the page would be lost): drops are off, and
        // any navigation away from our origin is cancelled below.
        if let Ok(c4) = ctl.cast::<ICoreWebView2Controller4>() {
            let _ = c4.SetAllowExternalDrop(false);
        }
        let wv = ctl.CoreWebView2()?;
        if let Ok(s) = wv.Settings() {
            let _ = s.SetAreDevToolsEnabled(cfg!(debug_assertions));
            let _ = s.SetAreDefaultContextMenusEnabled(cfg!(debug_assertions));
            let _ = s.SetIsStatusBarEnabled(false);
        }
        let _ = wv.AddScriptToExecuteOnDocumentCreated(&w62::core::HSTRING::from(open_anim::PAINT_JS), None::<&ICoreWebView2AddScriptToExecuteOnDocumentCreatedCompletedHandler>);
        let mut token = 0i64;
        wv.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(|_wv, args| {
                if let Some(args) = args {
                    let mut uri = w62::core::PWSTR::null();
                    if args.Uri(&mut uri).is_err() || !webview2_com::CoTaskMemPWSTR::from(uri).to_string().starts_with(ORIGIN) {
                        args.SetCancel(true)?;
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.AddWebResourceRequestedFilter(&w62::core::HSTRING::from(format!("{ORIGIN}*")), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        let env = env.clone();
        wv.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args
                    && let Err(e) = serve(&env, &args)
                {
                    crate::log_warn!("settings: serving a page file failed: {e}");
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_wv, args| {
                if let Some(args) = args {
                    // Only our own page may drive settings.
                    let mut src = w62::core::PWSTR::null();
                    if args.Source(&mut src).is_err() || !webview2_com::CoTaskMemPWSTR::from(src).to_string().starts_with(ORIGIN) {
                        return Ok(());
                    }
                    let mut p = w62::core::PWSTR::null();
                    if args.TryGetWebMessageAsString(&mut p).is_ok() {
                        let s = webview2_com::CoTaskMemPWSTR::from(p).to_string();
                        sender.send(Event::Ipc(s));
                    }
                }
                Ok(())
            })),
            &mut token,
        )?;
        wv.Navigate(&w62::core::HSTRING::from(format!("{ORIGIN}index.html")))?;
        HOST.with(|h| {
            if let Some(h) = h.borrow_mut().as_mut() {
                h.controller = Some(ctl.clone());
                h.webview = Some(wv);
            }
        });
    }
    Ok(())
}

fn snapshot(ctx: &Ctx) -> Value {
    serde_json::to_value(ctx.settings()).unwrap_or(Value::Null)
}

/// Tells the page how an action went (see the module doc); no-op while the window is closed.
pub fn status(key: &str, text: &str, tone: &str) {
    post(&json!({"op": "status", "key": key, "text": text, "tone": tone}));
}

/// A stock brush (never freed). Black is transparent where the frame is extended, so the glass backdrop
/// shows before the page has loaded; otherwise close to the page base so there is no white flash.
fn class_brush(dark: bool, glass: bool) -> HBRUSH {
    HBRUSH(unsafe { GetStockObject(if dark || glass { BLACK_BRUSH } else { WHITE_BRUSH }) }.0)
}

/// Transparent over the glass backdrop; otherwise the page base colour (`theme::base`).
fn page_background(ctl: &ICoreWebView2Controller) {
    use w62::core::Interface;
    if let Ok(c2) = ctl.cast::<ICoreWebView2Controller2>() {
        let c = theme::base(crate::shell::apps_dark());
        let a = if glass() { 0 } else { 255 };
        unsafe {
            let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: a, R: (c >> 16) as u8, G: (c >> 8) as u8, B: c as u8 });
        }
    }
}

fn glass() -> bool {
    HOST.with(|h| h.borrow().as_ref().is_some_and(|x| x.glass))
}

fn wants_glass(ctx: &Ctx) -> bool {
    theme::wants_glass(ctx.settings(), native::os_build(), theme::transparency_effects())
}

/// Light/dark and accent for the page (`meta` on load, `{op:"theme"}` when Windows changes them).
fn theme_json() -> Value {
    json!({"dark": crate::shell::apps_dark(), "accent": theme::accent(), "glass": glass()})
}

/// Re-applies light/dark and solid/glass to the open window (Windows theme, surface or option changed).
/// `force` also re-sends the theme when only Windows changed (accent, light/dark).
fn restyle(ctx: &Ctx, force: bool) {
    let want = wants_glass(ctx);
    let Some(h) = HOST.with(|x| x.borrow_mut().as_mut().filter(|x| force || x.glass != want).map(|x| {
        x.glass = want;
        x.hwnd
    })) else {
        return;
    };
    let dark = crate::shell::apps_dark();
    theme::apply(h, dark, want);
    unsafe {
        SetClassLongPtrW(h, GCLP_HBRBACKGROUND, class_brush(dark, want).0 as isize);
        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, true);
    }
    if let Some(c) = HOST.with(|h| h.borrow().as_ref().and_then(|x| x.controller.clone())) {
        page_background(&c);
    }
    post(&json!({"op": "theme", "theme": theme_json()}));
}

fn hwnd() -> Option<HWND> {
    HOST.with(|h| h.borrow().as_ref().map(|x| x.hwnd))
}

static DIALOG_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs a modal file / folder picker on a short-lived STA thread, owned by the settings window when it is
/// open. A dialog on the UI thread would run a nested modal loop there and freeze the island, HUDs, timers
/// and hotkeys until it closes. `show` gets the owner; `done` gets its result on the dialog thread (send an
/// event from there). One dialog at a time: a second request while one is open answers `None` right away.
pub fn dialog_thread(show: impl FnOnce(Option<HWND>) -> Option<String> + Send + 'static, done: impl FnOnce(Option<String>) + Send + 'static) {
    use std::sync::atomic::Ordering;
    if DIALOG_OPEN.swap(true, Ordering::AcqRel) {
        return done(None);
    }
    let owner = hwnd().map(|h| h.0 as isize);
    let spawned = std::thread::Builder::new().name("islet-dialog".into()).spawn(move || {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize};
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let path = show(owner.map(|h| HWND(h as _)));
        if com {
            unsafe { CoUninitialize() };
        }
        DIALOG_OPEN.store(false, Ordering::Release);
        done(path);
    });
    if let Err(e) = spawned {
        crate::log_warn!("settings: cannot start the dialog thread: {e}");
        DIALOG_OPEN.store(false, Ordering::Release);
    }
}

/// Widgets the build knows: `[id, translated name]` (empty until widgets are registered).
fn widget_list() -> Value {
    crate::widgets::all_widgets().iter().map(|w| json!([w.id(), crate::i18n::t(w.name())])).collect::<Vec<_>>().into()
}

/// Actions the settings window answers itself (`{op:"reply", id, value}`); false = not ours.
fn native_action(name: &str, arg: &Value, id: &Value, sender: &Sender) -> bool {
    let value = match name {
        "about.footprint" => native::footprint(),
        "about.export_log" => match native::export_log() {
            Ok(p) => json!({"ok": true, "path": p}),
            Err(e) => json!({"ok": false, "error": e}),
        },
        "settings_ui.apps" => native::running_apps(),
        "settings_ui.pick" => {
            let (kind, id, tx) = (arg.as_str().unwrap_or("file").to_string(), id.clone(), sender.clone());
            dialog_thread(move |owner| native::pick(owner, &kind), move |p| tx.send(Event::Custom(PICKED, json!({"id": id, "value": p}))));
            return true;
        }
        "links.open" => crate::links::open(arg.as_str().unwrap_or_default()).into(),
        "settings_ui.open_uri" => native::open_settings_uri(arg.as_str().unwrap_or_default()).into(),
        _ => return false,
    };
    if !id.is_null() {
        post(&json!({"op": "reply", "id": id, "value": value}));
    }
    true
}

fn handle_ipc(ctx: &mut Ctx, msg: &str) {
    let Ok(v) = serde_json::from_str::<Value>(msg) else {
        crate::log_warn!("settings ipc: not JSON");
        return;
    };
    match v["op"].as_str() {
        Some("get") => post(&json!({
            "op": "settings",
            "settings": snapshot(ctx),
            "strings": crate::i18n::strings(),
            "meta": {
                "version": env!("CARGO_PKG_VERSION"),
                "language": crate::i18n::current(),
                "languages": crate::i18n::LANGUAGES,
                "log": crate::log::path(),
                "settings_file": crate::settings::path(),
                "safe_mode": ctx.settings().runtime.safe_mode,
                "monitors": native::monitors(),
                "widgets": widget_list(),
                "os_build": native::os_build(),
                "text_scale": native::text_scale(),
                "theme": theme_json(),
                "styler": crate::services::styler::available(),
            },
        })),
        Some("set") => {
            let (Some(path), Some(value)) = (v["path"].as_str(), v.get("value")) else { return };
            if let Err(e) = ctx.set_setting(path, value.clone()) {
                crate::log_warn!("settings ipc: rejected {e}");
                post(&json!({"op": "error", "path": path, "error": e, "settings": snapshot(ctx)}));
            }
        }
        Some("action") => {
            let name = v["name"].as_str().unwrap_or_default().to_string();
            if native_action(&name, &v["arg"], &v["id"], &ctx.sender) {
                return;
            }
            ctx.emit(Event::Action(Action::Ipc(name, v.get("arg").cloned().unwrap_or(Value::Null))));
        }
        _ => crate::log_warn!("settings ipc: unknown op"),
    }
}

#[derive(Default)]
pub struct SettingsUi;

impl Feature for SettingsUi {
    fn id(&self) -> &'static str {
        "settings_ui"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Action(Action::OpenSettings) => match open(&ctx.sender, ctx.island.anchor_rect(), open_anim::active(), wants_glass(ctx)) {
                Ok(Some(h)) if open_anim::active() => ctx.emit(Event::Custom(open_anim::OPENING, json!(h.0 as isize))),
                Ok(_) => {}
                Err(e) => crate::log_warn!("settings: open failed: {e}"),
            },
            Event::Ipc(msg) => handle_ipc(ctx, msg),
            Event::Action(Action::Ipc(name, _)) if name == "about.open_folder" => crate::shell::open_path(&crate::log::data_dir()),
            Event::Custom("settings_ui.closed", _) => crate::app::schedule_trim(ctx, 5000),
            Event::Custom(PICKED, v) if !v["id"].is_null() => post(&json!({"op": "reply", "id": v["id"], "value": v["value"]})),
            Event::Custom("settings_ui.status", v) => status(v["key"].as_str().unwrap_or_default(), v["text"].as_str().unwrap_or_default(), v["tone"].as_str().unwrap_or_default()),
            Event::Custom("system.settings", _) if is_open() => restyle(ctx, true),
            Event::SettingsChanged(paths) if is_open() => {
                post(&json!({"op": "changed", "paths": paths, "settings": snapshot(ctx)}));
                if ["appearance.surface", "appearance.glass_settings", "accessibility.higher_contrast"].iter().any(|p| crate::settings::touched(paths, p)) {
                    restyle(ctx, false);
                }
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        if let Some(h) = HOST.with(|x| x.borrow().as_ref().map(|x| x.hwnd)) {
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn sidebar_order_is_the_contract_order() {
        let ids: Vec<&str> = PAGES.to_vec();
        let contract = [
            "general", "accessibility", "appearance", "island", "taskbar", "panels", "widgets", "wallpaper", "calls", "streaming", "gaming", "agents", "tools", "keys", "about",
        ];
        assert_eq!(ids, contract);
        let strings = crate::i18n::strings();
        for (id, src) in pages() {
            assert!(src.contains(&format!("Islet.page(\"{id}\"")), "pages/{id}.js does not register \"{id}\"");
            assert!(strings.get(format!("section.{id}")).is_some(), "no title for {id}");
        }
        assert!(asset("pages.json").is_some() && asset("").is_some() && asset("pages/about.js").is_some());
        assert!(asset("pages/nope.js").is_none() && asset("../Cargo.toml").is_none());
        assert!(FILES.iter().all(|(p, _)| asset(p).is_some()), "every shared file is packed");
    }

    /// (id, source) of every page, from the packed `web/`.
    fn pages() -> Vec<(&'static str, String)> {
        PAGES.iter().map(|id| (*id, String::from_utf8(web_file(&format!("pages/{id}.js")).unwrap_or_else(|| panic!("pages/{id}.js"))).unwrap())).collect()
    }

    /// Every setting row names a real path with an English label, and every choice offered is accepted
    /// by the schema and has a label.
    #[test]
    fn pages_match_schema_and_strings() {
        let strings = crate::i18n::strings();
        let has = |k: &str| strings.get(k).is_some();
        let defaults = Settings::default();
        let mut rows = 0;
        for (id, src) in pages() {
            let src = src.as_str();
            for (at, _) in src.match_indices("ui.") {
                let rest = &src[at + 3..];
                let name: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
                let Some(args) = rest[name.len()..].strip_prefix("(\"") else { continue };
                let Some(end) = args.find('"') else { continue };
                let path = &args[..end];
                match name.as_str() {
                    "head" => assert!(has(&format!("h.{path}")), "{id}: no heading h.{path}"),
                    "toggle" | "select" | "seg" | "language" | "slider" | "number" | "text" | "password" | "hotkey" | "color" | "swatches"
                    | "wheel" | "list" | "chips" | "appSlot" | "rules" | "gallery" | "json" => {
                        rows += 1;
                        assert!(defaults.get_path(path).is_some(), "{id}: unknown setting {path}");
                        assert!(has(&format!("s.{path}")), "{id}: no label s.{path}");
                    }
                    _ => {}
                }
                // Literal choice lists only (`ui.seg("island.monitor", displays)` builds its list at run time).
                if matches!(name.as_str(), "select" | "seg") && args[end..].starts_with("\", [") {
                    let tail = &args[end..];
                    let (l, r) = (tail.find('[').unwrap(), tail.find(']').unwrap());
                    let values: Vec<String> = serde_json::from_str(&tail[l..=r]).unwrap();
                    let after = tail[r + 1..].trim_start();
                    let prefix = after.strip_prefix(", \"").and_then(|p| p.split('"').next()).filter(|_| !after.starts_with(')')).unwrap_or("c.");
                    for v in values {
                        let mut s = defaults.clone();
                        assert!(s.set_path(path, serde_json::json!(v)).is_ok(), "{id}: {path} rejects \"{v}\"");
                        assert!(has(&format!("{prefix}{v}")), "{id}: no label {prefix}{v}");
                    }
                }
            }
        }
        assert!(rows > 150, "parsed only {rows} rows");
    }

    /// Every setting in the schema is reachable from some page (named as a quoted path in its source).
    #[test]
    fn every_setting_has_a_page() {
        let all: String = pages().into_iter().map(|(_, src)| src).collect();
        let root = serde_json::to_value(Settings::default()).unwrap();
        let mut missing = vec![];
        for (section, fields) in root.as_object().unwrap() {
            for key in fields.as_object().unwrap().keys() {
                let path = format!("{section}.{key}");
                // Remembered state, not options.
                const STATE: &[&str] = &["island.last_tab", "gaming.fps_permission_asked", "keys.welcome_shown", "streaming.obs_password_dpapi", "streaming.chat_pos", "widgets.todos", "widgets.note", "widgets.reminders", "general.update_available", "general.skip_version", "general.update_checked"];
                // Kept in the schema but not offered (see taskbar/mod.rs: no Alt+Tab or tray icon reading).
                const HIDDEN: &[&str] = &["taskbar.alt_tab", "taskbar.alt_tab_style", "taskbar.show_all_tray_icons"];
                // Phone features are behind the `phone` Cargo feature and have no rows.
                const PHONE: &[&str] = &["panels.send_to_phone", "panels.copied_text_on_phone", "panels.deck_tab", "panels.deck_enabled", "panels.phone_link", "panels.lan_port", "panels.deck_phones"];
                if !STATE.contains(&path.as_str()) && !HIDDEN.contains(&path.as_str()) && !PHONE.contains(&path.as_str()) && !all.contains(&format!("\"{path}\"")) {
                    missing.push(path);
                }
            }
        }
        assert!(missing.is_empty(), "settings without a control: {missing:?}");
    }
}
