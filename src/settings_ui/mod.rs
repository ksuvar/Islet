//! Settings window: a normal top-level window hosting WebView2 (webview2-com), created when opened and
//! destroyed (with its WebView2 processes) when closed. The page is served from the embedded asset table
//! below on `https://islet.local/` (WebResourceRequested; nothing touches the network or the disk).
//!
//! Pages: `web/pages/<id>.js`, one file per sidebar entry, plus ONE line in `pages!` (that line embeds the
//! file and fixes its place in the sidebar, whose order the contract fixes). Shared code: `web/app.js`
//! (IPC, page registry, sidebar, search), `web/controls.js` (setting rows), `web/app.css`.
//!
//! IPC (JSON strings both ways):
//!   page -> Rust  `{op:"get"}` | `{op:"set", path, value}` | `{op:"action", name, arg}`
//!   Rust -> page  `{op:"settings", settings, strings, meta}` (reply to get)
//!                 `{op:"changed", settings, paths}` (after any change, from anywhere)
//!                 `{op:"error", path, error}` (a rejected set)
//! Actions become `Event::Action(Action::Ipc(name, arg))` for whichever feature owns them.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Sender};
use serde_json::{Value, json};
use std::cell::RefCell;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler, WebMessageReceivedEventHandler, WebResourceRequestedEventHandler};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH, WHITE_BRUSH};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CLASS: PCWSTR = w!("Islet.Settings");
const ORIGIN: &str = "https://islet.local/";

macro_rules! assets {
    ($($path:literal => $mime:literal),* $(,)?) => { &[$(($path, $mime, include_bytes!(concat!("web/", $path)) as &[u8])),*] };
}

/// Shared files of the settings page.
const FILES: &[(&str, &str, &[u8])] = assets![
    "index.html" => "text/html; charset=utf-8",
    "app.css" => "text/css; charset=utf-8",
    "app.js" => "text/javascript; charset=utf-8",
    "controls.js" => "text/javascript; charset=utf-8",
];

macro_rules! pages {
    ($($id:literal),* $(,)?) => { &[$(($id, include_bytes!(concat!("web/pages/", $id, ".js")) as &[u8])),*] };
}

/// Settings pages in sidebar order. The contract fixes this order in every language; never sort it.
/// Add a page: `web/pages/<id>.js` (it calls `Islet.page("<id>", ...)`) + one line here.
const PAGES: &[(&str, &[u8])] = pages![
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
        let ids: Vec<&str> = PAGES.iter().map(|(id, _)| *id).collect();
        return Some(("application/json", serde_json::to_vec(&ids).unwrap_or_default().into()));
    }
    if let Some(id) = path.strip_prefix("pages/").and_then(|p| p.strip_suffix(".js")) {
        return PAGES.iter().find(|(i, _)| *i == id).map(|(_, b)| ("text/javascript; charset=utf-8", (*b).into()));
    }
    FILES.iter().find(|(p, _, _)| *p == path).map(|(_, m, b)| (*m, (*b).into()))
}

struct Host {
    hwnd: HWND,
    sender: Sender,
    controller: Option<ICoreWebView2Controller>,
    webview: Option<ICoreWebView2>,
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
        WM_DESTROY => {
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

fn open(sender: &Sender) -> Result<()> {
    if let Some(hwnd) = HOST.with(|h| h.borrow().as_ref().map(|x| x.hwnd)) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
        return Ok(());
    }
    unsafe {
        let inst: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
        let dark = crate::shell::apps_dark();
        // A stock brush: never freed, so registering the class on every open leaks nothing.
        let bg = HBRUSH(GetStockObject(if dark { BLACK_BRUSH } else { WHITE_BRUSH }).0);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: crate::shell::app_icon(),
            hbrBackground: bg,
            ..Default::default()
        };
        RegisterClassW(&wc);
        // Size in DIPs of the primary monitor, centred.
        let k = windows::Win32::UI::HiDpi::GetDpiForSystem().max(96) as i32;
        let (w, h) = (900 * k / 96, 1000 * k / 96);
        let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let h = h.min(sh - 80 * k / 96);
        let title = HSTRING::from(crate::i18n::t("settings.title"));
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            &title,
            WS_OVERLAPPEDWINDOW,
            (sw - w) / 2,
            (sh - h) / 2,
            w,
            h,
            None,
            None,
            Some(inst),
            None,
        )?;
        let dark = BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as _, size_of::<BOOL>() as u32);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        HOST.with(|x| *x.borrow_mut() = Some(Host { hwnd, sender: sender.clone(), controller: None, webview: None }));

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
        let r = CreateCoreWebView2EnvironmentWithOptions(
            w62::core::PCWSTR::null(),
            &w62::core::HSTRING::from(data.as_os_str()),
            None::<&ICoreWebView2EnvironmentOptions>,
            &handler,
        );
        if let Err(e) = r {
            crate::log_warn!("settings: WebView2 unavailable: {e}");
            let _ = DestroyWindow(hwnd);
        }
    }
    crate::log_info!("settings window opened");
    Ok(())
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
        if let Ok(c2) = ctl.cast::<ICoreWebView2Controller2>() {
            let v = if crate::shell::apps_dark() { 32 } else { 243 };
            let _ = c2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR { A: 255, R: v, G: v, B: v });
        }
        let wv = ctl.CoreWebView2()?;
        if let Ok(s) = wv.Settings() {
            let _ = s.SetAreDevToolsEnabled(cfg!(debug_assertions));
            let _ = s.SetAreDefaultContextMenusEnabled(cfg!(debug_assertions));
            let _ = s.SetIsStatusBarEnabled(false);
        }
        let mut token = 0i64;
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
            Event::Action(Action::OpenSettings) => {
                if let Err(e) = open(&ctx.sender) {
                    crate::log_warn!("settings: open failed: {e}");
                }
            }
            Event::Ipc(msg) => handle_ipc(ctx, msg),
            Event::Action(Action::Ipc(name, _)) if name == "about.open_folder" => crate::shell::open_path(&crate::log::data_dir()),
            Event::Custom("settings_ui.closed", _) => crate::app::schedule_trim(ctx, 5000),
            Event::SettingsChanged(paths) if is_open() => post(&json!({"op": "changed", "paths": paths, "settings": snapshot(ctx)})),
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
        let ids: Vec<&str> = PAGES.iter().map(|(id, _)| *id).collect();
        let contract = [
            "general", "accessibility", "appearance", "island", "taskbar", "panels", "widgets", "wallpaper", "calls", "streaming", "gaming", "agents", "tools", "keys", "about",
        ];
        assert_eq!(ids, contract);
        let strings = crate::i18n::strings();
        for (id, src) in PAGES {
            let src = std::str::from_utf8(src).unwrap();
            assert!(src.contains(&format!("Islet.page(\"{id}\"")), "pages/{id}.js does not register \"{id}\"");
            assert!(strings.get(format!("section.{id}")).is_some(), "no title for {id}");
        }
        assert!(asset("pages.json").is_some() && asset("").is_some() && asset("pages/about.js").is_some());
        assert!(asset("pages/nope.js").is_none() && asset("../Cargo.toml").is_none());
    }

    /// Every setting row names a real path with an English label, and every choice offered is accepted
    /// by the schema and has a label.
    #[test]
    fn pages_match_schema_and_strings() {
        let strings = crate::i18n::strings();
        let has = |k: &str| strings.get(k).is_some();
        let defaults = Settings::default();
        let mut rows = 0;
        for (id, src) in PAGES {
            let src = std::str::from_utf8(src).unwrap();
            for (at, _) in src.match_indices("ui.") {
                let rest = &src[at + 3..];
                let name: String = rest.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
                let Some(args) = rest[name.len()..].strip_prefix("(\"") else { continue };
                let Some(end) = args.find('"') else { continue };
                let path = &args[..end];
                match name.as_str() {
                    "head" => assert!(has(&format!("h.{path}")), "{id}: no heading h.{path}"),
                    "toggle" | "select" | "language" | "slider" | "number" | "text" | "password" | "hotkey" | "color" | "list" | "json" => {
                        rows += 1;
                        assert!(defaults.get_path(path).is_some(), "{id}: unknown setting {path}");
                        assert!(has(&format!("s.{path}")), "{id}: no label s.{path}");
                    }
                    _ => {}
                }
                if name == "select" {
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
}
