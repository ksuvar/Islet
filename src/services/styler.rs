//! Shell styler host (ARCHITECTURE.md "Shell styling"): attaches `islet_styler.dll` (crate `styler/`) to
//! Windows 11's `ShellExperienceHost.exe` / `StartMenuExperienceHost.exe` with the documented
//! `InitializeXamlDiagnosticsEx`, and keeps it fed with Islet's surface, accent and the enabled panels.
//!
//! Per attached host: an unnamed section + auto-reset event (`proto.rs`, shared with the DLL) and a
//! SYNCHRONIZE handle to Islet, duplicated into the host. A new config = write the CONFIG slot + set the
//! event; detach = a config with `"detach": true`. If Islet dies, the DLL sees the process handle signal and
//! reverts itself. Nothing here polls: work happens on settings changes, Explorer restarts, a game leaving
//! the front, and a few one-shot retries while a host has not started yet.
//!
//! Only these two hosts, verified by full path under `%windir%\SystemApps\` (anti-cheat allow-list). Never in
//! safe mode, never on Windows 10, no new attach while a game is in front.

#[path = "../../styler/src/proto.rs"]
mod proto;
#[path = "styler_dll.rs"]
pub mod styler_dll;

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::gfx::draw::Color;
use crate::i18n::t;
use crate::settings::{self, Settings, Surface};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::Win32::System::Memory::*;
use windows::Win32::System::SystemInformation::{GetSystemWindowsDirectoryW, OSVERSIONINFOW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowThreadProcessId};
use windows::core::{GUID, HRESULT, PCWSTR, s, w};

const RETRY: &str = "styler.retry";
const ATTACHED: &str = "styler.attached";
const ANSWER: &str = "styler.answer";
const ENDED: &str = "styler.ended";
/// The DLL waits up to 5 s for its revert; a new session in the same host is refused until then.
const REVERT_GRACE: Duration = Duration::from_secs(6);
/// One-shot retries while a wanted host is not running yet (start-up races); then wait for the next trigger.
const BACKOFF_MS: [u32; 3] = [5_000, 30_000, 120_000];
const SELECTORS: &str = include_str!("../../styler/selectors.json");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Shell,
    Start,
}

impl Kind {
    const ALL: [Kind; 2] = [Kind::Shell, Kind::Start];

    /// (package folder under SystemApps, exe name).
    fn path(self) -> (&'static str, &'static str) {
        match self {
            Kind::Shell => ("ShellExperienceHost_cw5n1h2txyewy", "ShellExperienceHost.exe"),
            Kind::Start => ("Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy", "StartMenuExperienceHost.exe"),
        }
    }
}

/// Which host `path` is, only if it is exactly `<windir>\SystemApps\<package>\<exe>` (case-insensitive).
fn host_kind(path: &str, windir: &str) -> Option<Kind> {
    let windir = windir.trim_end_matches('\\');
    Kind::ALL.into_iter().find(|k| {
        let (dir, exe) = k.path();
        path.eq_ignore_ascii_case(&format!("{windir}\\SystemApps\\{dir}\\{exe}"))
    })
}

/// Panel ids (as in `selectors.json`) the user wants styled.
fn panels(s: &Settings) -> Vec<&'static str> {
    let a = &s.appearance;
    [
        (a.style_notification_center, "notification_center"),
        (a.style_calendar, "calendar"),
        (a.style_quick_settings, "quick_settings"),
        (a.style_media_flyout, "media_flyout"),
        (a.style_toasts, "toasts"),
        (a.style_start, "start"),
    ]
    .into_iter()
    .filter_map(|(on, id)| on.then_some(id))
    .collect()
}

fn wanted(s: &Settings) -> bool {
    s.appearance.style_panels && !s.runtime.safe_mode && windows11() && !panels(s).is_empty()
}

fn needs(s: &Settings, k: Kind) -> bool {
    panels(s).iter().any(|p| (*p == "start") == (k == Kind::Start))
}

/// Windows 11 (build 22000+); the settings page hides the styler rows elsewhere.
pub fn windows11() -> bool {
    windows_core::link!("ntdll.dll" "system" fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32);
    let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
    unsafe { RtlGetVersion(&mut v) == 0 && v.dwMajorVersion >= 10 && v.dwBuildNumber >= 22000 }
}

/// The styler can run here: Windows 11 and `islet_styler.dll` next to islet.exe or embedded in it (a separate
/// build, see `styler/Cargo.toml`, `tools/build.ps1` and `styler_dll.rs`).
pub fn available() -> bool {
    windows11() && styler_dll::present()
}

/// "#RRGGBB" -> "#AARRGGBB" (XAML colour syntax).
fn argb(rgb: u32, alpha: f32) -> String {
    format!("#{:02X}{:06X}", (alpha.clamp(0.0, 1.0) * 255.0).round() as u8, rgb & 0xFF_FFFF)
}

/// The `{var}`s `selectors.json` uses, from the island's surface (same fills as gfx/material/solid.rs).
/// `system(light)` is the Windows accent in its shade for light or dark surfaces (the default "system" accent).
fn vars(s: &Settings, system: impl Fn(bool) -> Option<Color>) -> Value {
    let light_surface = s.appearance.surface == Surface::PureWhite;
    let rgb = |c: Color| [c.r, c.g, c.b].iter().fold(0u32, |a, v| (a << 8) | (v.clamp(0.0, 1.0) * 255.0).round() as u32);
    let user = crate::gfx::material::user_accent(s).or_else(|| system(light_surface)).map_or(0xFFFFFF, rgb);
    // (fill, fill alpha, rim, rim alpha, accent, light, acrylic tint opacity or None for solid)
    let (fill, fa, rim, ra, accent, light, acrylic) = match s.appearance.surface {
        Surface::PureBlack => (0x000000, 1.0, 0xFFFFFF, 0.0, user, false, None),
        Surface::Graphite => (0x1C1C1F, 1.0, 0xFFFFFF, 0.08, user, false, None),
        Surface::PureWhite => (0xFFFFFF, 1.0, 0x000000, 0.08, if user == 0xFFFFFF { 0x111111 } else { user }, true, None),
        Surface::Acrylic => (0x1C1C21, 0.86, 0xFFFFFF, 0.16, user, false, Some(0.86)),
        Surface::LiquidGlass => (0x101014, 0.5, 0xFFFFFF, 0.2, user, false, Some(0.25)),
        Surface::Rose => (0x2A1418, 1.0, 0xF3A6B5, 0.5, 0xF28DA0, false, None),
        Surface::Lavender => (0x1C1828, 1.0, 0xC9B8FF, 0.5, 0xB39DFF, false, None),
        Surface::Peach => (0x2A1A12, 1.0, 0xFFC4A0, 0.5, 0xFFAB7A, false, None),
        Surface::Sakura => (0x26161D, 1.0, 0xFFC8DC, 0.5, 0xFF9EC2, false, None),
        Surface::CandyGlass => (0x231A2E, 1.0, 0xD6C2FF, 0.5, 0x9FD8FF, false, None),
        Surface::Black => (0x000000, 1.0, 0xFFFFFF, 0.12, user, false, None),
    };
    json!({
        "material": if acrylic.is_some() { "acrylic" } else { "solid" },
        "surface": argb(fill, fa),
        "tint": argb(fill, 1.0),
        "tint_opacity": acrylic.unwrap_or(1.0),
        "stroke": argb(rim, ra),
        "accent": argb(accent, 1.0),
        "radius": "8",
        "theme": if light { "Light" } else { "Dark" },
    })
}

/// `%APPDATA%\Islet\styler-selectors.json` overrides the shipped table (selectors can be fixed for a new
/// Windows build without a new Islet).
fn selectors() -> Value {
    let path = crate::log::data_dir().join("styler-selectors.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        match serde_json::from_str::<Value>(&text) {
            Ok(v) if v["version"] == 1 => return v,
            _ => crate::log_warn!("styler: {} is not a version 1 selectors file; using the built-in one", path.display()),
        }
    }
    serde_json::from_str(SELECTORS).unwrap_or_default()
}

fn config(s: &Settings, selectors: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({ "detach": false, "panels": panels(s), "vars": vars(s, crate::gfx::material::windows_accent), "selectors": selectors })).unwrap_or_default()
}

/// One attached shell host. Drop closes our side; the DLL holds its own duplicates.
struct Host {
    pid: u32,
    kind: Kind,
    process: HANDLE,
    section: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    event: HANDLE,
    /// Sends `ENDED` when the host process exits (Windows restarts the shell hosts on its own).
    ended: Option<super::wait::Wait>,
}

impl Host {
    fn send(&self, cfg: &[u8]) {
        unsafe {
            if !proto::write(self.view.Value as *mut u8, proto::CONFIG, cfg) {
                crate::log_warn!("styler: config too large ({} bytes)", cfg.len());
                return;
            }
            let _ = SetEvent(self.event);
        }
    }

    fn alive(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) != WAIT_OBJECT_0 }
    }

    /// What the DLL reported (matched rule ids, unmatched/failed selectors), for the log.
    fn report(&self) -> Option<String> {
        unsafe { proto::read(self.view.Value as *const u8, proto::REPORT) }.map(|(_, b)| String::from_utf8_lossy(&b).into_owned())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.ended = None; // unregister before the process handle it waits on closes
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            for h in [self.process, self.section, self.event] {
                let _ = CloseHandle(h);
            }
        }
    }
}

#[derive(Default)]
pub struct Styler {
    hosts: Vec<Host>,
    /// Last config sent (unchanged settings send nothing).
    sent: Vec<u8>,
    /// Explorer kept crashing while attached: off for this session.
    suspended: bool,
    game: bool,
    detached_at: Option<Instant>,
    retries: usize,
    /// Attaches the DLL refused since the last fresh trigger (backs off like `retries`).
    failed: usize,
    /// The DLL's file ACL was set up this session (or that failed and was logged).
    prepared: Option<Option<PathBuf>>,
}

impl Styler {
    fn sync(&mut self, ctx: &mut Ctx) {
        let s = &ctx.settings().clone();
        if !wanted(s) || self.suspended {
            self.detach_all();
            return;
        }
        self.hosts.retain(|h| {
            let alive = h.alive();
            if !alive {
                crate::log_info!("styler: host {} ({:?}) ended", h.pid, h.kind);
            }
            alive
        });
        let cfg = config(s, &selectors());
        if cfg != self.sent {
            self.hosts.iter().for_each(|h| h.send(&cfg));
            self.sent = cfg.clone();
        }
        if self.game {
            return; // the styler stays idle while a game is in front; attach when it leaves
        }
        if let Some(at) = self.detached_at.filter(|at| at.elapsed() < REVERT_GRACE) {
            ctx.timers.set(RETRY, (REVERT_GRACE - at.elapsed()).as_millis() as u32 + 100, false);
            return;
        }
        let missing: Vec<Kind> = Kind::ALL.into_iter().filter(|k| needs(s, *k) && !self.hosts.iter().any(|h| h.kind == *k)).collect();
        if missing.is_empty() {
            self.retries = 0;
            return;
        }
        let Some(dll) = self.dll() else { return };
        let windir = windir();
        let mut found = Vec::new();
        for (pid, exe) in processes() {
            let Some(k) = missing.iter().copied().find(|k| exe.eq_ignore_ascii_case(k.path().1)) else { continue };
            match attach(pid, k, &windir, &dll, &cfg, ctx) {
                Ok(h) => {
                    crate::log_info!("styler: attaching to {pid} ({k:?})");
                    found.push(k);
                    self.hosts.push(h);
                }
                Err(e) => crate::log_warn!("styler: {pid} ({k:?}) not attached: {e}"),
            }
        }
        if missing.iter().any(|k| !found.contains(k)) {
            if let Some(ms) = BACKOFF_MS.get(self.retries) {
                ctx.timers.set(RETRY, *ms, false);
            }
            self.retries += 1;
        } else {
            self.retries = 0;
        }
    }

    /// `islet_styler.dll` (next to islet.exe or extracted, see `styler_dll.rs`), readable by the AppContainer
    /// shell hosts.
    fn dll(&mut self) -> Option<PathBuf> {
        self.prepared
            .get_or_insert_with(|| {
                let dll = styler_dll::path().map_err(|e| crate::log_warn!("styler: {e}; Windows panels stay stock")).ok()?;
                if let Err(e) = grant_app_packages(&dll) {
                    crate::log_warn!("styler: could not open the DLL to app containers ({e}); attaching anyway");
                }
                Some(dll)
            })
            .clone()
    }

    fn detach_all(&mut self) {
        if self.hosts.is_empty() {
            return;
        }
        let msg = br#"{"detach":true}"#;
        for h in self.hosts.drain(..) {
            if let Some(r) = h.report() {
                crate::log_info!("styler: {} ({:?}) report {r}", h.pid, h.kind);
            }
            h.send(msg);
        }
        self.sent.clear();
        self.detached_at = Some(Instant::now());
    }
}

impl Feature for Styler {
    fn id(&self) -> &'static str {
        "styler"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        if wanted(ctx.settings()) {
            ctx.timers.set(RETRY, 1500, false); // off the start-up path
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if settings::touched(p, "appearance") => {
                (self.retries, self.failed) = (0, 0);
                self.sync(ctx);
            }
            Event::Custom(ENDED, v) => {
                crate::log_info!("styler: host {v} ended; attaching to its successor");
                (self.retries, self.failed) = (0, 0);
                self.sync(ctx);
            }
            Event::Timer(RETRY) => self.sync(ctx),
            // The Windows accent may have changed; sync() sends nothing when the config is unchanged.
            Event::Custom("system.settings", _) if !self.hosts.is_empty() => self.sync(ctx),
            Event::GameFullscreen(on, _) => {
                self.game = *on;
                if !on {
                    self.sync(ctx);
                }
            }
            Event::ShellRestarted { repeated } => {
                if *repeated && !self.hosts.is_empty() {
                    crate::log_warn!("styler: Explorer restarted twice in 2 minutes while attached; suspending");
                    self.suspended = true;
                    self.detach_all();
                    let tx = ctx.sender.clone();
                    let _ = std::thread::Builder::new().name("styler-ask".into()).spawn(move || {
                        let buttons = [(1, t("styler.restart_explorer")), (2, t("styler.keep_off")), (3, t("styler.safe_mode"))];
                        let n = crate::crash::ask(None, t("styler.crash_heading"), t("styler.crash_body"), &buttons);
                        tx.send(Event::Custom(ANSWER, n.into()));
                    });
                } else {
                    (self.retries, self.failed) = (0, 0);
                    self.sync(ctx);
                }
            }
            Event::Custom(ATTACHED, v) => {
                let (pid, hr) = (v["pid"].as_u64().unwrap_or(0) as u32, HRESULT(v["hr"].as_i64().unwrap_or(0) as i32));
                if hr.is_err() {
                    crate::log_warn!("styler: InitializeXamlDiagnosticsEx({pid}) failed: {hr:?}");
                    // shortcut: the handles duplicated into the host leak there (3 per failed attach): closing
                    // them remotely could hit reused handle values if the DLL already closed its copies.
                    self.hosts.retain(|h| h.pid != pid);
                    // E.g. E_ACCESSDENIED while the previous session in that host still reverts: try again later.
                    if let Some(ms) = BACKOFF_MS.get(self.failed) {
                        ctx.timers.set(RETRY, *ms, false);
                    }
                    self.failed += 1;
                }
            }
            Event::Custom(ANSWER, v) => match v.as_i64() {
                Some(1) => restart_explorer(),
                Some(3) => ctx.emit(Event::Action(Action::Restart(true))),
                _ => {}
            },
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.detach_all();
    }
}

fn windir() -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

/// (pid, exe name) of every process (names only; nothing is opened here).
fn processes() -> Vec<(u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// Opens host `pid`, verifies its full path, sets up the shared section and starts the attach on a
/// short-lived thread (`InitializeXamlDiagnosticsEx` blocks while the host loads the DLL).
fn attach(pid: u32, kind: Kind, windir: &str, dll: &std::path::Path, cfg: &[u8], ctx: &Ctx) -> Result<Host, String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE | PROCESS_SYNCHRONIZE, false, pid).map_err(|e| e.to_string())?;
        // Build the Host right away so every early return closes what exists so far.
        let mut host = Host { pid, kind, process, section: HANDLE::default(), view: MEMORY_MAPPED_VIEW_ADDRESS::default(), event: HANDLE::default(), ended: None };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).map_err(|e| e.to_string())?;
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        if host_kind(&path, windir) != Some(kind) {
            return Err(format!("unexpected path {path}"));
        }
        host.section = CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, proto::SIZE as u32, None).map_err(|e| e.to_string())?;
        host.view = MapViewOfFile(host.section, FILE_MAP_ALL_ACCESS, 0, 0, proto::SIZE);
        if host.view.Value.is_null() {
            return Err("MapViewOfFile failed".into());
        }
        host.event = CreateEventW(None, false, false, None).map_err(|e| e.to_string())?;
        if !proto::write(host.view.Value as *mut u8, proto::CONFIG, cfg) {
            return Err("config too large".into());
        }
        let me = GetCurrentProcess();
        let dup = |h: HANDLE, access: u32, opts| {
            let mut out = HANDLE::default();
            DuplicateHandle(me, h, process, &mut out, access, false, opts).map(|_| out.0 as usize)
        };
        let remote = (|| Ok::<_, windows::core::Error>([dup(me, 0x0010_0000 /* SYNCHRONIZE */, DUPLICATE_HANDLE_OPTIONS(0))?, dup(host.section, 0, DUPLICATE_SAME_ACCESS)?, dup(host.event, 0, DUPLICATE_SAME_ACCESS)?]))()
            .map_err(|e| format!("DuplicateHandle: {e}"))?;
        let init = proto::init_string(remote[0], remote[1], remote[2]);
        let tx = ctx.sender.clone();
        host.ended = super::wait::Wait::once(process, move || tx.send(Event::Custom(ENDED, pid.into())))
            .inspect_err(|e| crate::log_warn!("styler: cannot watch host {pid}: {e}"))
            .ok();
        let (dll, tx) = (dll.to_path_buf(), ctx.sender.clone());
        std::thread::Builder::new()
            .name("styler-attach".into())
            .spawn(move || {
                let hr = super::xaml_attach::run(pid, &dll, &init);
                tx.send(Event::Custom(ATTACHED, json!({ "pid": pid, "hr": hr.0 })));
            })
            .map_err(|e| e.to_string())?;
        Ok(host)
    }
}

type InitializeXamlDiagnosticsEx = unsafe extern "system" fn(PCWSTR, u32, PCWSTR, PCWSTR, GUID, PCWSTR) -> HRESULT;

/// Calls `InitializeXamlDiagnosticsEx` (Windows.UI.Xaml.dll, System32 only). Runs in the `--xaml-attach`
/// child process (`xaml_attach.rs`), never in the main one.
pub(super) fn initialize(pid: u32, dll: &std::path::Path, init: &str) -> HRESULT {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    unsafe {
        let Ok(m) = LoadLibraryExW(w!("Windows.UI.Xaml.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return E_NOINTERFACE };
        let Some(f) = GetProcAddress(m, s!("InitializeXamlDiagnosticsEx")) else { return E_NOINTERFACE };
        let f: InitializeXamlDiagnosticsEx = std::mem::transmute(f);
        let (dll, init) = (wide(&dll.to_string_lossy()), wide(init));
        let mut hr = E_FAIL;
        // A diagnostics endpoint name can be taken (an earlier session in that host): try the next one.
        for n in 1..=8 {
            let endpoint = wide(&format!("VisualDiagConnection{n}"));
            hr = f(PCWSTR(endpoint.as_ptr()), pid, PCWSTR::null(), PCWSTR(dll.as_ptr()), GUID::from_u128(proto::CLSID), PCWSTR(init.as_ptr()));
            if hr != ERROR_NOT_SUPPORTED.to_hresult() {
                break;
            }
        }
        hr
    }
}

/// Grants "ALL APPLICATION PACKAGES" and "ALL RESTRICTED APPLICATION PACKAGES" read + execute on the DLL:
/// the shell hosts run in an AppContainer and could not load it otherwise.
fn grant_app_packages(dll: &std::path::Path) -> Result<(), String> {
    let path: Vec<u16> = dll.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    unsafe {
        let mut sids = [PSID::default(); 2];
        for (sid, text) in sids.iter_mut().zip([w!("S-1-15-2-1"), w!("S-1-15-2-2")]) {
            ConvertStringSidToSidW(text, sid).map_err(|e| e.to_string())?;
        }
        let entries = sids.map(|sid| EXPLICIT_ACCESS_W {
            grfAccessPermissions: (GENERIC_READ | GENERIC_EXECUTE).0,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: NO_INHERITANCE,
            Trustee: TRUSTEE_W { TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP, ptstrName: windows::core::PWSTR(sid.0 as _), ..Default::default() },
        });
        let mut old: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut r = GetNamedSecurityInfoW(PCWSTR(path.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut old), None, &mut sd);
        let mut new: *mut ACL = std::ptr::null_mut();
        if r == ERROR_SUCCESS {
            r = SetEntriesInAclW(Some(&entries), Some(old), &mut new);
        }
        if r == ERROR_SUCCESS {
            r = SetNamedSecurityInfoW(PCWSTR(path.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new), None);
        }
        for p in [new as *mut _, sd.0, sids[0].0, sids[1].0] {
            if !p.is_null() {
                let _ = LocalFree(Some(HLOCAL(p)));
            }
        }
        if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("{r:?}")) }
    }
}

/// "Restart Explorer": ends the taskbar's process (Windows starts the shell again), or starts Explorer
/// when there is no taskbar at all.
fn restart_explorer() {
    unsafe {
        if let Ok(tray) = FindWindowW(w!("Shell_TrayWnd"), None) {
            let mut pid = 0;
            GetWindowThreadProcessId(tray, Some(&mut pid));
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
                return;
            }
        }
    }
    let _ = std::process::Command::new(PathBuf::from(windir()).join("explorer.exe")).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: &str = r"C:\Windows";

    #[test]
    fn only_the_two_shell_hosts_by_full_path() {
        let shell = r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\ShellExperienceHost.exe";
        let start = r"c:\windows\systemapps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe";
        assert_eq!(host_kind(shell, WIN), Some(Kind::Shell));
        assert_eq!(host_kind(start, r"C:\Windows\"), Some(Kind::Start));
        assert_eq!(host_kind(r"C:\Temp\ShellExperienceHost.exe", WIN), None);
        assert_eq!(host_kind(r"C:\Windows\SystemApps\Evil\ShellExperienceHost.exe", WIN), None);
        assert_eq!(host_kind(r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\..\x\ShellExperienceHost.exe", WIN), None);
        assert_eq!(host_kind(r"C:\Windows\SystemApps\ShellExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe", WIN), None);
        assert_eq!(host_kind(shell, r"D:\Windows"), None);
        assert_eq!(host_kind(r"C:\Windows\explorer.exe", WIN), None);
    }

    #[test]
    fn panels_and_hosts_follow_settings() {
        let mut s = Settings::default();
        assert_eq!(panels(&s), ["notification_center", "calendar", "quick_settings"]);
        assert!(needs(&s, Kind::Shell) && !needs(&s, Kind::Start));
        s.appearance.style_start = true;
        s.appearance.style_notification_center = false;
        s.appearance.style_calendar = false;
        s.appearance.style_quick_settings = false;
        assert!(!needs(&s, Kind::Shell) && needs(&s, Kind::Start));
        s.runtime.safe_mode = true;
        assert!(!wanted(&s), "never in safe mode");
        s.runtime.safe_mode = false;
        s.appearance.style_panels = false;
        assert!(!wanted(&s));
    }

    #[test]
    fn vars_cover_every_placeholder_and_panel() {
        let sel: Value = serde_json::from_str(SELECTORS).unwrap();
        let text = SELECTORS;
        let mut s = Settings::default();
        for surface in [Surface::Black, Surface::PureWhite, Surface::Acrylic, Surface::LiquidGlass, Surface::Rose] {
            s.appearance.surface = surface;
            let v = vars(&s, |_| None);
            for (i, _) in text.match_indices('{') {
                let key: String = text[i + 1..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if text[i + 1 + key.len()..].starts_with('}') {
                    assert!(v.get(&key).is_some(), "{surface:?}: no var {key}");
                }
            }
            let material = v["material"].as_str().unwrap();
            assert!(sel["values"]["surface"].get(material).is_some(), "no surface variant {material}");
        }
        s.appearance.surface = Surface::PureWhite;
        assert_eq!(vars(&s, |_| None)["theme"], "Light");
        assert_eq!(vars(&s, |_| None)["accent"], "#FF111111", "white accent on white becomes ink");
        s.appearance.surface = Surface::Black;
        s.appearance.accent = "#3366ff".into();
        assert_eq!(vars(&s, |_| None)["accent"], "#FF3366FF");
        assert_eq!(vars(&s, |_| None)["stroke"], "#1FFFFFFF");
        s.appearance.accent = "nonsense".into();
        assert_eq!(vars(&s, |_| None)["accent"], "#FFFFFFFF");
        s.appearance.accent = "system".into();
        assert_eq!(vars(&s, |light| Some(Color::rgb(if light { 0x003E92 } else { 0x99EBFF })))["accent"], "#FF99EBFF");
        s.appearance.surface = Surface::PureWhite;
        assert_eq!(vars(&s, |light| Some(Color::rgb(if light { 0x003E92 } else { 0x99EBFF })))["accent"], "#FF003E92");
        // Every panel we can send has rules, and every rule's panel is one we send.
        let all = ["notification_center", "calendar", "quick_settings", "media_flyout", "toasts", "start"];
        let used: Vec<&str> = sel["rules"].as_array().unwrap().iter().map(|r| r["panel"].as_str().unwrap()).collect();
        assert!(all.iter().all(|p| used.contains(p)) && used.iter().all(|p| all.contains(p)));
        let cfg: Value = serde_json::from_slice(&config(&Settings::default(), &sel)).unwrap();
        assert_eq!(cfg["detach"], false);
        assert_eq!(cfg["selectors"]["version"], 1);
        assert!(cfg.to_string().len() < proto::SIZE - 16 * 1024, "config fits the CONFIG slot");
    }
}
