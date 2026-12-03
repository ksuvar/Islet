//! App core: the `Feature` trait, `Ctx`, the message loop, named timers, event dispatch and the frame
//! scheduler. Idle = blocked in `GetMessageW` (0 % CPU); frames run only while something animates or asked
//! for one (`ctx.request_frame()`), paced by `Present(1)` (vsync).
//!
//! Register a feature with ONE line in `register_all()`.

use crate::event::{Action, Event, Sender, WM_APP_WAKE};
use crate::gfx::{self, Gpu};
use crate::island::{self, Island, IslandHandle};
use crate::settings::{self, Settings};
use crate::shell;
use crate::trace;
use crate::window;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

/// Every feature (HUD, widget host, taskbar, service consumer...) implements this.
pub trait Feature {
    fn id(&self) -> &'static str;
    fn init(&mut self, _ctx: &mut Ctx) {}
    fn on_event(&mut self, _ctx: &mut Ctx, _ev: &Event) {}
    /// Called once per frame while the frame scheduler runs; return true to keep animating.
    fn tick(&mut self, _ctx: &mut Ctx, _dt: f32) -> bool {
        false
    }
    fn shutdown(&mut self, _ctx: &mut Ctx) {}
}

pub fn register_all() -> Vec<Box<dyn Feature>> {
    let mut f: Vec<Box<dyn Feature>> = vec![
        Box::new(crate::settings_ui::SettingsUi),
        Box::new(crate::services::gaming::Gaming::default()),
        Box::new(crate::services::capture::Capture::default()),
        Box::new(crate::gfx::material::Surfaces::default()),
        Box::new(crate::island::tabs::clipboard::ClipboardHistory::default()),
        Box::new(crate::services::agents::Agents::default()),
        Box::new(crate::island::tabs::agents_usage::Usage),
        Box::new(crate::services::hotkeys::Hotkeys::default()),
        Box::new(crate::services::actions::Actions),
        #[cfg(feature = "phone")]
        Box::new(crate::services::phone::PhoneLink::default()),
        Box::new(crate::services::obs::Obs::default()),
        Box::new(crate::services::chat::Chat::default()),
        Box::new(crate::services::styler::Styler::default()),
        Box::new(crate::services::wallpaper::Wallpaper::default()),
        Box::new(crate::services::update::Updater::default()),
        Box::new(crate::settings_ui::open_anim::OpenAnim::default()),
        Box::new(crate::uninstall::Uninstall),
        Box::new(crate::first_run::FirstRun),
        // more features: one line each
    ];
    crate::huds::register(&mut f);
    crate::taskbar::register(&mut f);
    crate::widgets::register(&mut f);
    f
}

/// Win32 messages turned into work for the loop (queued by window procedures on the UI thread).
pub(crate) enum UiMsg {
    Island(HWND, window::Input),
    /// Input on a `window::Window` (feature windows, the Bar).
    Window(HWND, window::Input),
    /// OLE drag over an island window (screen px); data on Enter/Drop.
    Drag(HWND, island::dnd::DragKind, POINT, Option<Rc<island::dnd::DragData>>),
    /// Foreground / minimize / location WinEvents (coalesced).
    Shell,
    /// Raw mouse input arrived; the button-down bits are in `RAW`.
    Raw,
    Timer(usize),
    Tray(u32),
    Argv(Vec<String>),
    Display,
    /// The message window moved to another DPI: reload the tray icon at the new size.
    TrayDpi,
    SystemSettings,
    TaskbarCreated,
    /// WM_CLOSE on the message window (taskkill without /F, scripts) or the session ending: quit cleanly.
    Close,
    /// A system message for features (`Event::WinMsg`).
    WinMsg(u32, usize, isize, Vec<u8>),
}

thread_local! {
    static QUEUE: RefCell<Vec<UiMsg>> = const { RefCell::new(Vec::new()) };
    static WAKE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// Raw-input button-down bits since the last `UiMsg::Raw` (None = no message queued).
    static RAW: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
    /// Settings changed but not saved yet (the 400 ms save timer): written at once if the session ends.
    static UNSAVED: RefCell<Option<Settings>> = const { RefCell::new(None) };
}

pub(crate) fn post(m: UiMsg) {
    let first = QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        q.push(m);
        q.len() == 1
    });
    // Sent messages (WM_COPYDATA, WM_DISPLAYCHANGE, ...) run inside GetMessageW without making it return;
    // a posted wake-up guarantees the loop drains the queue.
    if first {
        unsafe {
            let _ = PostMessageW(Some(HWND(WAKE.get() as _)), WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }
}

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Named timer: give memory back after transient work. Features call `schedule_trim(ctx, ms)`.
pub const TRIM: &str = "app.trim";

pub fn schedule_trim(ctx: &mut Ctx, ms: u32) {
    ctx.timers.set(TRIM, ms, false);
}

/// Named timer: the next attempt to re-create a lost GPU device (back-off).
const GPU_RETRY: &str = "app.gpu_retry";

/// WARP (CPU) rendering: the user's choice, and always in safe mode.
fn warp(s: &Settings) -> bool {
    s.general.cpu_rendering || s.runtime.safe_mode
}

/// The GPU stack on hardware, or on WARP when the hardware device cannot be created (driver update, TDR).
fn new_gpu(warp: bool, generation: u32) -> Result<Gpu> {
    Gpu::new(warp, generation).or_else(|e| {
        if warp {
            return Err(e);
        }
        crate::log_warn!("gpu: hardware device failed ({e}); using WARP");
        Gpu::new(true, generation)
    })
}

/// Drops D2D caches and trims the working set (contract: after settings close / card closed for 30 s).
fn trim(gpu: &Gpu) {
    unsafe {
        if let Ok(d) = gpu.dc.GetDevice() {
            d.ClearResources(0);
        }
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        // Coalesces and decommits free heap blocks, so private bytes drop too, not only the working set.
        let _ = windows::Win32::System::Memory::HeapCompact(windows::Win32::System::Memory::GetProcessHeap().unwrap_or_default(), Default::default());
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
    crate::trace!("trim");
}

/// Named timers on the message window. One-shot timers are killed when they fire.
pub struct Timers {
    hwnd: HWND,
    /// (name, repeat, Win32 timer id). Every `set` takes a fresh id, so a WM_TIMER that was already queued
    /// for a killed or restarted timer can never fire under a name.
    slots: Vec<(&'static str, bool, usize)>,
    next: usize,
}

impl Timers {
    /// (Re)starts `name`. Keep periods >= 1 s unless something is visibly animating.
    pub fn set(&mut self, name: &'static str, ms: u32, repeat: bool) {
        self.kill(name);
        self.next += 1;
        self.slots.push((name, repeat, self.next));
        unsafe { SetTimer(Some(self.hwnd), self.next, ms.max(1), None) };
    }

    pub fn kill(&mut self, name: &'static str) {
        if let Some(i) = self.slots.iter().position(|s| s.0 == name) {
            let id = self.slots.swap_remove(i).2;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), id);
            }
        }
    }

    pub fn is_set(&self, name: &'static str) -> bool {
        self.slots.iter().any(|s| s.0 == name)
    }

    fn fired(&mut self, id: usize) -> Option<&'static str> {
        let &(name, repeat, _) = self.slots.iter().find(|s| s.2 == id)?;
        if !repeat {
            self.kill(name);
        }
        Some(name)
    }
}

/// What features get: settings, the event sender, timers, the GPU, the island command queue.
pub struct Ctx {
    settings: Settings,
    changed: Vec<String>,
    pub sender: Sender,
    pub timers: Timers,
    pub gpu: Rc<Gpu>,
    pub island: IslandHandle,
    /// Hidden message window: owner for menus, target of timers and wake-ups.
    pub hwnd: HWND,
    /// Run a frame soon (requested, or something still animates).
    frame: bool,
    /// Someone asked for a redraw since the last frame: every island window draws, not only moving ones.
    redraw: bool,
    quit: bool,
    /// A feature saw a lost GPU device (`device_lost`).
    lost: bool,
    local: VecDeque<Event>,
}

impl Ctx {
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Mutates settings; `path` (e.g. "appearance.surface", or a section "island") is announced in
    /// `Event::SettingsChanged` and the file is saved shortly after.
    pub fn update_settings(&mut self, path: &str, f: impl FnOnce(&mut Settings)) {
        f(&mut self.settings);
        self.changed.push(path.to_string());
    }

    /// Validated set-by-path (used by the settings UI). On error nothing changes.
    pub fn set_setting(&mut self, path: &str, value: serde_json::Value) -> std::result::Result<(), String> {
        if self.settings.get_path(path).as_ref() == Some(&value) {
            return Ok(());
        }
        self.settings.set_path(path, value)?;
        self.changed.push(path.to_string());
        Ok(())
    }

    /// Render one more frame soon (the island and every feature `tick`).
    pub fn request_frame(&mut self) {
        self.frame = true;
        self.redraw = true;
    }

    /// Runs `f` and tells whether it called `request_frame` (hosts of their own windows use this to see which
    /// child asked); a request made before `f` stays pending.
    pub fn asked_frame(&mut self, f: impl FnOnce(&mut Ctx)) -> bool {
        let before = std::mem::take(&mut self.redraw);
        f(self);
        let asked = self.redraw;
        self.redraw |= before;
        asked
    }

    /// True once per requested redraw (the island takes it at the start of a frame).
    pub(crate) fn take_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }

    /// Dispatches `ev` on this thread right after the current event.
    pub fn emit(&mut self, ev: Event) {
        self.local.push_back(ev);
    }

    #[allow(dead_code)] // for features (e.g. an "exit" action of their own)
    pub fn quit(&mut self) {
        self.quit = true;
    }

    /// Drawing a feature window failed with a device-lost error (`gfx::is_device_lost`): the app re-creates
    /// the GPU (with back-off) and sends `Event::GpuReset`.
    #[allow(dead_code)] // for feature windows
    pub fn device_lost(&mut self) {
        self.lost = true;
    }
}

struct App {
    ctx: Ctx,
    island: Island,
    features: Vec<Box<dyn Feature>>,
    rx: mpsc::Receiver<Event>,
    services: crate::services::Services,
    tray: Option<shell::Tray>,
    last_frame: Option<Instant>,
    /// Last GPU re-creation and how many came right after another (back-off).
    gpu_reset: Option<Instant>,
    gpu_fails: u32,
    /// Quit to restart (Some(safe mode)).
    restart: Option<bool>,
    /// Explorer's taskbar process and its recent restarts (unix s), for `Event::ShellRestarted`.
    shell_pid: u32,
    shell_restarts: Vec<u64>,
}

unsafe extern "system" fn msg_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match m {
        WM_APP_WAKE => {}
        WM_INPUT => {
            // Coalesced: one sample per loop pass however fast the mouse reports.
            let downs = island::hover::read(lp);
            match RAW.get() {
                Some(d) => RAW.set(Some(d | downs)),
                None => {
                    RAW.set(Some(downs));
                    post(UiMsg::Raw);
                }
            }
            return unsafe { DefWindowProcW(h, m, wp, lp) };
        }
        WM_TIMER => post(UiMsg::Timer(wp.0)),
        shell::WM_APP_TRAY => post(UiMsg::Tray((lp.0 & 0xffff) as u32)),
        WM_COPYDATA => {
            return match shell::parse_copydata(lp) {
                Some(args) => {
                    post(UiMsg::Argv(args));
                    LRESULT(1)
                }
                None => LRESULT(0),
            };
        }
        WM_DISPLAYCHANGE => post(UiMsg::Display),
        // Only the tray icon follows the DPI of this window; the island handles its own.
        WM_DPICHANGED => post(UiMsg::TrayDpi),
        WM_SETTINGCHANGE | WM_THEMECHANGED => post(UiMsg::SystemSettings),
        // Never let DefWindowProc destroy the message window: closing it means quitting.
        WM_CLOSE => post(UiMsg::Close),
        WM_QUERYENDSESSION => return LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                // The process may be terminated as soon as this returns: no dialog, keep the last change.
                crate::crash::release_watchdog();
                if let Some(s) = UNSAVED.take() {
                    let _ = settings::save(&s);
                }
                crate::log_info!("session ending");
                post(UiMsg::Close);
            }
        }
        _ if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => post(UiMsg::TaskbarCreated),
        WM_HOTKEY | WM_CLIPBOARDUPDATE | WM_POWERBROADCAST | WM_DEVICECHANGE | WM_WTSSESSION_CHANGE | 0xC000..=0xFFFF => {
            post(UiMsg::WinMsg(m, wp.0, lp.0, payload(m, wp, lp)));
            return unsafe { DefWindowProcW(h, m, wp, lp) };
        }
        _ => return unsafe { DefWindowProcW(h, m, wp, lp) },
    }
    LRESULT(0)
}

/// A copy of what `lp` points to for forwarded messages that carry a pointer (valid only during the call).
fn payload(m: u32, wp: WPARAM, lp: LPARAM) -> Vec<u8> {
    const PBT_POWERSETTINGCHANGE: usize = 0x8013;
    let p = lp.0 as *const u8;
    if p.is_null() {
        return Vec::new();
    }
    unsafe {
        let len = match m {
            // POWERBROADCAST_SETTING: GUID, DataLength, Data[DataLength].
            WM_POWERBROADCAST if wp.0 == PBT_POWERSETTINGCHANGE => 20 + (p.add(16) as *const u32).read_unaligned() as usize,
            // DBT_* events (>= 0x8000) point to a DEV_BROADCAST_HDR-led struct; dbch_size first.
            WM_DEVICECHANGE if wp.0 >= 0x8000 => (p as *const u32).read_unaligned() as usize,
            _ => 0,
        };
        std::slice::from_raw_parts(p, len.min(4096)).to_vec()
    }
}

fn create_msg_window() -> Result<HWND> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSW { lpfnWndProc: Some(msg_proc), hInstance: inst, lpszClassName: shell::MSG_CLASS, ..Default::default() };
        RegisterClassW(&wc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(w!("TaskbarCreated")), Ordering::Relaxed);
        // A hidden top-level window (not HWND_MESSAGE) so it receives broadcasts and can own menus.
        let h = CreateWindowExW(WS_EX_TOOLWINDOW, shell::MSG_CLASS, w!("Islet"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst), None)?;
        WAKE.set(h.0 as isize);
        Ok(h)
    }
}

/// Runs Islet until it quits. `Some(safe)` asks the caller to start a new instance once the single-instance
/// mutex is released (`Action::Restart`).
pub fn run(args: Vec<String>) -> Result<Option<bool>> {
    let mut settings = settings::load();
    // Safe mode is a session flag only (never saved): risky and optional features stay off.
    // A crash loop (3 abnormal exits in 2 minutes, counted by the watchdog) also asks for it.
    let crash_loop = crate::crash::take_safe_next();
    settings.runtime.safe_mode = crash_loop || args.iter().any(|a| a == "--safe");
    crate::i18n::set_language(&settings.general.language);
    // The Run key is the truth (an installer or the user may have changed it).
    settings.general.run_at_startup = shell::startup_enabled();

    let hwnd = create_msg_window()?;
    crate::crash::start_watchdog(hwnd);
    let (tx, rx) = mpsc::channel();
    let sender = Sender::new(tx, hwnd);
    let gpu = Rc::new(new_gpu(warp(&settings), 1)?);
    let mut ctx = Ctx {
        settings,
        changed: Vec::new(),
        sender,
        timers: Timers { hwnd, slots: Vec::new(), next: 0 },
        gpu,
        island: IslandHandle::default(),
        hwnd,
        frame: true,
        redraw: true,
        quit: false,
        lost: false,
        local: VecDeque::new(),
    };
    let island = Island::new(&mut ctx)?;
    let mut app = App {
        ctx,
        island,
        features: register_all(),
        rx,
        services: Default::default(),
        tray: None,
        last_frame: None,
        gpu_reset: None,
        gpu_fails: 0,
        restart: None,
        shell_pid: shell::taskbar_pid(),
        shell_restarts: Vec::new(),
    };
    for f in &mut app.features {
        f.init(&mut app.ctx);
    }
    crate::log_info!("features: {}", app.features.iter().map(|f| f.id()).collect::<Vec<_>>().join(", "));
    app.services.sync(&app.ctx.settings, &app.ctx.sender, &[]);
    app.tray = Some(shell::Tray::new(hwnd));
    if app.ctx.settings.runtime.safe_mode {
        app.ctx.island.push_notice(crate::event::Notice {
            id: "app.safe_mode".into(),
            icon: '\u{E7BA}',
            title: crate::i18n::t("notice.safe_mode").into(),
            body: crate::i18n::t(if crash_loop { "notice.crash_loop_body" } else { "notice.safe_mode_body" }).into(),
            ms: 6000,
            tab: None,
        });
    }
    let args: Vec<String> = args.into_iter().filter(|a| a != "--safe").collect();
    if !args.is_empty() {
        app.ctx.emit(Event::Argv(args));
    }
    schedule_trim(&mut app.ctx, 5000);
    crate::log_info!("islet {} started (trace={})", env!("CARGO_PKG_VERSION"), crate::log::tracing());
    app.run_loop();
    app.shutdown();
    Ok(app.restart)
}

impl App {
    fn run_loop(&mut self) {
        let mut msg = MSG::default();
        'outer: loop {
            unsafe {
                if !self.ctx.frame {
                    // Idle: sleep until a message arrives.
                    if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        break 'outer;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            self.pump();
            if self.ctx.quit {
                break;
            }
            if self.ctx.frame {
                self.frame();
            }
        }
    }

    /// Drains window-procedure messages, service events and locally emitted events until quiet.
    fn pump(&mut self) {
        loop {
            let mut any = false;
            for m in QUEUE.with(|q| std::mem::take(&mut *q.borrow_mut())) {
                any = true;
                self.on_ui(m);
            }
            while let Ok(e) = self.rx.try_recv() {
                any = true;
                self.dispatch(e);
            }
            while let Some(e) = self.ctx.local.pop_front() {
                any = true;
                self.dispatch(e);
            }
            if !any {
                break;
            }
        }
    }

    fn on_ui(&mut self, m: UiMsg) {
        match m {
            UiMsg::Island(h, input) => self.island.input(&mut self.ctx, h, input),
            UiMsg::Window(hwnd, input) => match window::owner(hwnd) {
                Some(island::bar::OWNER) => self.island.bar_input(&mut self.ctx, input),
                Some(owner) => self.dispatch(Event::Window(window::WindowInput { owner, hwnd: hwnd.0 as isize, input })),
                None => {}
            },
            UiMsg::Drag(h, kind, pt, data) => self.island.drag(&mut self.ctx, h, kind, pt, data),
            UiMsg::Shell => self.island.shell_changed(&mut self.ctx),
            UiMsg::Raw => {
                let downs = RAW.take().unwrap_or(0);
                self.island.raw(&mut self.ctx, downs);
            }
            UiMsg::Timer(id) => {
                if let Some(name) = self.ctx.timers.fired(id) {
                    self.dispatch(Event::Timer(name));
                }
            }
            UiMsg::Tray(WM_LBUTTONUP) => self.dispatch(Event::Action(Action::ToggleCard)),
            UiMsg::Tray(WM_RBUTTONUP) => {
                if let Some(a) = shell::main_menu(self.ctx.hwnd, self.ctx.island.is_hidden(), &self.ctx.settings) {
                    self.dispatch(Event::Action(a));
                }
            }
            UiMsg::Tray(_) => {}
            UiMsg::Argv(args) => self.dispatch(Event::Argv(args)),
            UiMsg::Display => {
                self.island.display_changed(&mut self.ctx);
                if let Some(t) = &mut self.tray {
                    t.refresh();
                }
            }
            UiMsg::TrayDpi => {
                if let Some(t) = &mut self.tray {
                    t.refresh();
                }
            }
            UiMsg::SystemSettings => {
                if let Some(t) = &mut self.tray {
                    t.refresh();
                }
                self.island.system_settings_changed(&mut self.ctx);
                // Accent / light-dark / theme changes for features that follow Windows (e.g. the styler).
                self.dispatch(Event::Custom("system.settings", serde_json::Value::Null));
            }
            UiMsg::TaskbarCreated => {
                if let Some(t) = &mut self.tray {
                    t.add();
                }
                self.island.shell_restarted(&mut self.ctx);
                let pid = shell::taskbar_pid();
                if pid != 0 && pid != self.shell_pid {
                    self.shell_pid = pid;
                    // The new taskbar may sit above our topmost windows and change the work area.
                    self.island.display_changed(&mut self.ctx);
                    let repeated = crate::crash::note(&mut self.shell_restarts, crate::crash::now(), 120, 2);
                    crate::log_info!("shell: explorer restarted (pid {pid}, repeated={repeated})");
                    self.ctx.island.push_notice(crate::event::Notice {
                        id: "app.shell_restarted".into(),
                        icon: '\u{E72C}',
                        title: crate::i18n::t("notice.shell_restarted").into(),
                        body: crate::i18n::t("notice.shell_restarted_body").into(),
                        ms: 4000,
                        tab: None,
                    });
                    self.dispatch(Event::ShellRestarted { repeated });
                }
            }
            UiMsg::Close => self.dispatch(Event::Action(Action::Quit)),
            UiMsg::WinMsg(msg, wparam, lparam, data) => self.dispatch(Event::WinMsg { msg, wparam, lparam, data }),
        }
        self.flush();
    }

    fn dispatch(&mut self, ev: Event) {
        match &ev {
            Event::Action(Action::Quit) => self.ctx.quit = true,
            Event::Action(Action::PlayPause) => crate::services::media::control(crate::services::media::Cmd::PlayPause),
            Event::Action(Action::NextTrack) => crate::services::media::control(crate::services::media::Cmd::Next),
            Event::Action(Action::PrevTrack) => crate::services::media::control(crate::services::media::Cmd::Prev),
            Event::Action(Action::Ipc(name, _)) if name == "quit" => self.ctx.quit = true,
            Event::Action(Action::Restart(safe)) => {
                self.restart = Some(*safe);
                self.ctx.quit = true;
            }
            Event::Action(Action::Ipc(name, arg)) if name == "restart" => {
                self.restart = Some(arg == "safe" || arg == &serde_json::Value::Bool(true));
                self.ctx.quit = true;
            }
            Event::Timer(GPU_RETRY) => self.recreate_gpu(),
            Event::Argv(args) if args.is_empty() || args.iter().any(|a| a == "--settings") => {
                self.ctx.emit(Event::Action(Action::OpenSettings));
            }
            Event::Timer(TRIM) => trim(&self.ctx.gpu),
            Event::Timer("settings.save") => {
                UNSAVED.take();
                if let Err(e) = settings::save(&self.ctx.settings) {
                    crate::log_warn!("settings: save failed: {e}");
                }
            }
            Event::SettingsChanged(paths) => {
                if settings::touched(paths, "general.language") {
                    crate::i18n::set_language(&self.ctx.settings.general.language);
                }
                if settings::touched(paths, "general.run_at_startup") {
                    let on = self.ctx.settings.general.run_at_startup;
                    if on != shell::startup_enabled() {
                        shell::set_startup(on);
                    }
                }
                self.services.sync(&self.ctx.settings, &self.ctx.sender, paths);
            }
            _ => {}
        }
        self.island.on_event(&mut self.ctx, &ev);
        for f in &mut self.features {
            f.on_event(&mut self.ctx, &ev);
        }
        self.flush();
    }

    /// Applies queued island commands and turns settings mutations into a save + SettingsChanged.
    fn flush(&mut self) {
        for _ in 0..8 {
            let cmds = std::mem::take(&mut self.ctx.island.cmds);
            if cmds.is_empty() {
                break;
            }
            self.island.apply(&mut self.ctx, cmds);
        }
        if !self.ctx.changed.is_empty() {
            let mut paths = std::mem::take(&mut self.ctx.changed);
            paths.dedup();
            self.ctx.timers.set("settings.save", 400, false);
            UNSAVED.set(Some(self.ctx.settings.clone()));
            self.ctx.emit(Event::SettingsChanged(paths));
        }
        if std::mem::take(&mut self.ctx.lost) {
            self.device_lost();
        }
    }

    /// The GPU device is gone. Re-create it at once, unless the last re-creation was moments ago (a broken
    /// driver, a surface that cannot bind): then retry later with a growing delay instead of every frame.
    fn device_lost(&mut self) {
        if self.ctx.timers.is_set(GPU_RETRY) {
            return;
        }
        if self.gpu_reset.is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
            self.retry_gpu_later();
        } else {
            self.gpu_fails = 0;
            self.recreate_gpu();
        }
    }

    fn retry_gpu_later(&mut self) {
        self.gpu_fails += 1;
        let ms = gpu_backoff_ms(self.gpu_fails);
        crate::log_warn!("gpu: retrying in {ms} ms (attempt {})", self.gpu_fails);
        self.ctx.timers.set(GPU_RETRY, ms, false);
    }

    fn recreate_gpu(&mut self) {
        self.gpu_reset = Some(Instant::now());
        match new_gpu(warp(&self.ctx.settings), self.ctx.gpu.generation + 1) {
            Ok(g) => {
                self.ctx.gpu = Rc::new(g);
                // Every surface is rebuilt; one that failed fails again when drawn and lands here with back-off.
                if let Err(e) = self.island.rebuild_surfaces(&self.ctx.gpu) {
                    crate::log_warn!("gpu: surface rebuild failed: {e}");
                }
                self.ctx.emit(Event::GpuReset);
                self.ctx.request_frame();
            }
            Err(e) => {
                crate::log_warn!("gpu: re-create failed: {e}");
                self.retry_gpu_later();
            }
        }
    }

    fn frame(&mut self) {
        if self.ctx.timers.is_set(GPU_RETRY) {
            // No device to draw with until the retry: stay idle instead of failing every frame.
            self.ctx.frame = false;
            self.last_frame = None;
            return;
        }
        let now = Instant::now();
        let dt = match self.last_frame {
            Some(t) => (now - t).as_secs_f32().clamp(0.0, 1.0 / 20.0),
            None => {
                trace!("frame start");
                1.0 / 60.0
            }
        };
        self.last_frame = Some(now);
        self.ctx.frame = false;
        self.ctx.gpu.vsynced.set(false);
        let mut more = false;
        for f in &mut self.features {
            more |= f.tick(&mut self.ctx, dt);
        }
        match self.island.frame(&mut self.ctx, dt) {
            Ok(m) => more |= m,
            Err(e) if gfx::is_device_lost(&e) => {
                crate::log_warn!("gpu: device lost ({e})");
                self.ctx.lost = true;
            }
            Err(e) => crate::log_warn!("frame: {e}"),
        }
        self.flush();
        if more {
            self.ctx.frame = true;
            // Nothing presented with vsync this frame (no window changed, or only feature windows did):
            // wait for the compositor so the loop stays paced instead of spinning.
            if !self.ctx.gpu.vsynced.get() {
                unsafe {
                    let _ = windows::Win32::Graphics::Dwm::DwmFlush();
                }
            }
        }
        if !self.ctx.frame && self.ctx.local.is_empty() {
            trace!("frame stop");
            self.last_frame = None;
        }
    }

    fn shutdown(&mut self) {
        // First, so a slow shutdown is not mistaken for a hang.
        crate::crash::release_watchdog();
        self.services.shutdown();
        for f in &mut self.features {
            f.shutdown(&mut self.ctx);
        }
        if self.ctx.timers.is_set("settings.save") {
            let _ = settings::save(&self.ctx.settings);
        }
        self.tray = None;
        self.island.shutdown();
        crate::log_info!("islet stopped");
    }
}

/// Delay before GPU re-creation attempt `n` (1-based): 0.5 s doubling, at most 30 s.
fn gpu_backoff_ms(n: u32) -> u32 {
    (250u32 << n.clamp(1, 7)).min(30_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_timer_ids_never_fire_a_new_name() {
        // A null hwnd makes these thread timers that are never pumped here; only the bookkeeping is tested.
        let mut t = Timers { hwnd: HWND::default(), slots: Vec::new(), next: 0 };
        t.set("a", 1000, false);
        let old = t.slots[0].2;
        t.kill("a");
        t.set("b", 1000, false);
        assert_eq!(t.fired(old), None, "a WM_TIMER queued for the killed timer is ignored");
        let b = t.slots[0].2;
        assert_eq!(t.fired(b), Some("b"));
        assert!(!t.is_set("b"), "one-shot timers end when they fire");
        t.set("r", 1000, true);
        t.set("r", 500, true); // restart: the old id dies
        let r = t.slots[0].2;
        assert_eq!(t.fired(r - 1), None);
        assert_eq!(t.fired(r), Some("r"));
        assert!(t.is_set("r"));
    }

    #[test]
    fn gpu_backoff_grows_and_caps() {
        assert_eq!(gpu_backoff_ms(1), 500);
        assert_eq!(gpu_backoff_ms(2), 1000);
        assert_eq!(gpu_backoff_ms(7), 30_000);
        assert_eq!(gpu_backoff_ms(40), 30_000);
    }
}
