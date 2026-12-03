//! The island: one topmost, non-activating window per selected monitor, morphing continuously between
//! Resting / Hud / Notice / Slim / Handle / Card with springs. Each frame the window is resized to the drawn
//! shape (plus the strip to the screen edge).
//!
//! Input ("the island never steals clicks", ARCHITECTURE.md):
//! - Pointer far away: the window is hit-testable but nothing can click it; it only senses the pointer
//!   arriving (WM_MOUSEMOVE). That arms Raw Input (`hover.rs`) and makes every closed window click-through
//!   (`WS_EX_TRANSPARENT`). While armed, hover is decided by geometry on every raw packet (`sample`), the
//!   open timer and a 250 ms watchdog while a card is open. Leaving the band around the windows disarms.
//!   If Raw Input cannot be registered, closed windows stay click-through for the session (hover-open is lost,
//!   clicks never are).
//! - Resting pill, slim strip, HUDs and notices are click-through; the card opens when the pointer rests
//!   (`hover::Intent`, +200 ms over maximized windows); any button press cancels.
//! - The open card is interactive inside its shape only (window region); a click outside closes it and
//!   still reaches the window below. Presses capture the pointer (drags continue outside the card).
//! - The fullscreen handle and the pill in Bar mode take clicks (click = open).
//! - Keys only when a tab asks for focus (`IslandHandle::request_focus`); Esc closes.
//! - Drag & drop (`dnd.rs`): files over the pill open the card (Files tab), tabs get `Tab::drag`.
//! - Per-monitor mode (`fullscreen.rs`): normal, slim strip, fullscreen handle, hidden (+ game events).
//!
//! Features never touch this module directly: they queue commands through `ctx.island` (`IslandHandle`).

pub mod activity;
pub mod bar;
pub mod dnd;
pub mod fullscreen;
pub mod hover;
pub mod shape;
pub mod tabs;

use crate::app::{self, Ctx, UiMsg};
use crate::event::{Action, Event, Notice};
use crate::gfx::anim::{Spring, smoothstep};
use crate::gfx::a11y::{self, Access, Role};
use crate::gfx::draw::Edge;
use crate::gfx::material::{self, Backdrop, Material};
use crate::gfx::{Canvas, Color, Font, Gpu, Rect, Surface};
use crate::huds::{HudView, PrivacyDot, privacy as dot};
use crate::services::audio;
use crate::settings::{self, FloatingBehaviour, LayoutMode, OpenOn, Settings};
use crate::trace;
use crate::window::{self, Input, Key};
use activity::{Activity, Arbiter};
use bar::{Bar, BarItem};
use dnd::{DragData, DragKind};
use fullscreen::{Facts, Foreground, Mode, Watch};
use hover::{Intent, band, in_rect};
use shape::{Cfg, HANDLE, NOTICE, PILL_H, PILL_W, SIDE_PILL, SLIM_H, State, TABBAR_H};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;
use tabs::{Pointer, PointerKind, Tab};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const CLASS: PCWSTR = w!("Islet.Island");
/// `Event::Custom` sent after the island re-checked the foreground window (focus, minimize, move, maximize).
pub const SHELL_CHANGED: &str = "shell.changed";
const T_OPEN: &str = "island.open";
const T_WATCH: &str = "island.watch";
const T_HUD: &str = "island.hud";
const T_NOTICE: &str = "island.notice";
const T_PIN: &str = "island.pin";
const T_OLED: &str = "island.oled";
const TAB_CELL: f32 = 36.0;
const GEAR: usize = usize::MAX;
/// Raw input stays registered while the pointer is within this many DIPs of an island window.
const BAND: (f32, f32) = (48.0, 64.0);
/// Pointer speeds in DIP/ms: above REST it is passing over the pill, above FLING (make way) it is rushing in.
const REST: f32 = 0.4;
const FLING: f32 = 1.5;

#[allow(dead_code)]
pub(crate) enum Cmd {
    Notice(Notice),
    Hud(&'static str, Box<dyn HudView>, u32),
    Activity(&'static str, Option<Box<dyn Activity>>),
    OpenTab(&'static str),
    Open,
    Close,
    Toggle,
    Hidden(Option<bool>),
    Focus(bool),
    Hold(bool),
    DragOut(Vec<PathBuf>),
    BarItem(&'static str, bool, Option<Box<dyn BarItem>>),
    ImeCaret(Rect),
    Dot(Option<PrivacyDot>),
}

/// What features get in `ctx.island`: a command queue plus a read-only snapshot.
#[derive(Default)]
pub struct IslandHandle {
    pub(crate) cmds: Vec<Cmd>,
    open: bool,
    hidden: bool,
    tab: &'static str,
    card: Option<(RECT, HWND)>,
    anchor: Option<RECT>,
}

#[allow(dead_code)] // the feature-facing API; not every call has a caller in the foundation
impl IslandHandle {
    pub fn push_notice(&mut self, n: Notice) {
        tabs::notifications::record(&n);
        self.cmds.push(Cmd::Notice(n));
    }
    /// Shows (or refreshes, same id) a HUD for `ms` milliseconds.
    pub fn show_hud(&mut self, id: &'static str, view: Box<dyn HudView>, ms: u32) {
        self.cmds.push(Cmd::Hud(id, view, ms));
    }
    pub fn set_activity(&mut self, id: &'static str, a: Box<dyn Activity>) {
        self.cmds.push(Cmd::Activity(id, Some(a)));
    }
    pub fn clear_activity(&mut self, id: &'static str) {
        self.cmds.push(Cmd::Activity(id, None));
    }
    /// Switches the card to tab `id` and opens it.
    pub fn open_tab(&mut self, id: &'static str) {
        self.cmds.push(Cmd::OpenTab(id));
    }
    pub fn open(&mut self) {
        self.cmds.push(Cmd::Open);
    }
    pub fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
    pub fn toggle(&mut self) {
        self.cmds.push(Cmd::Toggle);
    }
    /// `None` toggles.
    pub fn set_hidden(&mut self, hidden: Option<bool>) {
        self.cmds.push(Cmd::Hidden(hidden));
    }
    /// Keyboard focus for the open card (a text field or a focused slider): keys then reach `Tab::key` and
    /// Esc closes. `false` (or the card closing) hands focus back to the window that had it.
    pub fn request_focus(&mut self, on: bool) {
        self.cmds.push(Cmd::Focus(on));
    }
    /// Keeps the card open while the pointer is away (a popup or dialog of the tab is up).
    pub fn hold_open(&mut self, on: bool) {
        self.cmds.push(Cmd::Hold(on));
    }
    /// Drags files out of the card (shell drag: Explorer, browsers, mail...). Modal until dropped.
    pub fn drag_out(&mut self, paths: Vec<PathBuf>) {
        self.cmds.push(Cmd::DragOut(paths));
    }
    /// Bar mode: adds/replaces (Some) or removes (None) item `id` in the bar's left or right zone.
    pub fn set_bar_item(&mut self, id: &'static str, left: bool, item: Option<Box<dyn BarItem>>) {
        self.cmds.push(Cmd::BarItem(id, left, item));
    }
    /// Places the IME composition window at a focused text field's caret (card-local DIPs,
    /// `TextInput::caret_rect()`).
    pub fn ime_caret(&mut self, caret: Rect) {
        self.cmds.push(Cmd::ImeCaret(caret));
    }
    /// The privacy dot (mic / camera / screen in use) on the resting pill and left of the tabs; None hides it.
    pub fn set_privacy_dot(&mut self, d: Option<PrivacyDot>) {
        self.cmds.push(Cmd::Dot(d));
    }
    /// A card is open (or opening) on some monitor.
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn is_hidden(&self) -> bool {
        self.hidden
    }
    pub fn current_tab(&self) -> &'static str {
        self.tab
    }
    /// Screen rect (physical px) of the open card as last drawn; anchor popups with `window::popup_rect`.
    pub fn card_rect(&self) -> Option<RECT> {
        self.card.map(|c| c.0)
    }
    /// Screen rect (physical px) of the open card, else of the main monitor's pill or strip, as last drawn;
    /// None while the island is hidden or only shows the fullscreen handle.
    pub fn anchor_rect(&self) -> Option<RECT> {
        if self.hidden { None } else { self.anchor }
    }
    /// The open card's window (owner for feature popups, `window::Opts::parent`).
    pub fn card_hwnd(&self) -> Option<HWND> {
        self.card.map(|c| c.1)
    }
}

struct HudSlot {
    id: &'static str,
    view: Box<dyn HudView>,
}

struct Win {
    hwnd: HWND,
    surface: Surface,
    monitor: HMONITOR,
    mon: RECT,
    primary: bool,
    /// Physical px per DIP (monitor DPI x appearance.size).
    k: f32,
    surf: (f32, f32),
    origin: (i32, i32),
    w: Spring,
    h: Spring,
    r: Spring,
    card: Spring,
    fade: Spring,
    /// Vertical body offset: flush with the edge (slim/handle) or slid away (make way).
    top: Spring,
    state: State,
    /// Last non-card state (what the pill shows while the card fades in/out).
    small: State,
    open: bool,
    pinned: bool,
    entered: bool,
    hover: bool,
    /// Window rect (screen px).
    rect: RECT,
    /// Where hovering counts: the window rect, or where it rests while slid away.
    home: RECT,
    shown: bool,
    mode: Mode,
    /// A maximized window is under the island (+200 ms open delay).
    zoomed: bool,
    away: bool,
    /// WS_EX_TRANSPARENT currently set.
    through: bool,
    /// Window region of the open card (rounded rect px, radius px, ears px).
    rgn: Option<(RECT, i32, Option<RECT>)>,
    card_origin: (f32, f32),
}

pub struct Island {
    wins: Vec<Win>,
    tabs: Vec<Box<dyn Tab>>,
    visible_tabs: Vec<usize>,
    tab: usize,
    acts: Arbiter,
    hud: Option<HudSlot>,
    notices: VecDeque<Notice>,
    notice: Option<Notice>,
    material: Box<dyn Material>,
    cfg: Cfg,
    hidden: bool,
    tab_hover: Option<usize>,
    t0: Instant,
    /// Burn-in offset of the content (OLED). The body never moves: a notch must stay on the screen edge.
    shift: (f32, f32),
    /// Biggest card (DIPs at open size 100 %) the surfaces were sized for.
    max_card: (f32, f32),
    msg_hwnd: HWND,
    intent: Intent,
    /// Raw input registered.
    armed: bool,
    /// Raw input registration failed: never retried; closed windows stay click-through.
    raw_failed: bool,
    /// A button went down away from the pill and is still held: a drag may come in, so closed windows
    /// take input (OLE finds drop targets by hit-testing).
    drag_in: bool,
    captured: Option<usize>,
    /// Window to give focus back to.
    focus: Option<HWND>,
    hold: bool,
    drag: Option<Rc<DragData>>,
    watch: Watch,
    fg: Foreground,
    game: Option<String>,
    bar: Option<Bar>,
    bar_shown: bool,
    bar_items: Vec<(bool, &'static str, Box<dyn BarItem>)>,
    /// (image path, display name) of the focused app, for the Bar.
    app_name: (String, String),
    dot: Option<PrivacyDot>,
    dot_hover: bool,
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    // Alt+F4 while a card field has focus: the island owns its windows; Esc closes the card.
    if m == WM_CLOSE {
        return LRESULT(0);
    }
    if m == WM_GETOBJECT
        && let Some(r) = a11y::get_object(h, wp, lp)
    {
        return r;
    }
    match window::translate(h, m, wp, lp) {
        Some(Input::App(..)) | None => unsafe { DefWindowProcW(h, m, wp, lp) },
        Some(i) => {
            app::post(UiMsg::Island(h, i));
            LRESULT(0)
        }
    }
}

fn monitors() -> Vec<(HMONITOR, RECT, bool, String)> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<(HMONITOR, RECT, bool, String)>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut mi as *mut _ as *mut MONITORINFO) }.as_bool() {
            let name = String::from_utf16_lossy(&mi.szDevice).trim_end_matches('\0').to_string();
            out.push((m, mi.monitorInfo.rcMonitor, mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0, name));
        }
        TRUE
    }
    let mut v: Vec<(HMONITOR, RECT, bool, String)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

fn destroy(hwnd: HWND) {
    dnd::revoke(hwnd);
    a11y::forget(hwnd);
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
}

impl Island {
    pub fn new(ctx: &mut Ctx) -> Result<Self> {
        unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into(),
                lpszClassName: CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            RegisterClassW(&wc);
        }
        let s = ctx.settings();
        let tabs = tabs::all_tabs();
        let mut me = Self {
            wins: Vec::new(),
            visible_tabs: Vec::new(),
            tab: 0,
            tabs,
            acts: Arbiter::default(),
            hud: None,
            notices: VecDeque::new(),
            notice: None,
            material: material::make(s),
            cfg: Cfg::from(s),
            hidden: false,
            tab_hover: None,
            t0: Instant::now(),
            shift: (0.0, 0.0),
            max_card: (0.0, 0.0),
            msg_hwnd: ctx.hwnd,
            intent: Intent::default(),
            armed: false,
            raw_failed: false,
            drag_in: false,
            captured: None,
            focus: None,
            hold: false,
            drag: None,
            watch: Watch::start(),
            fg: Foreground::default(),
            game: None,
            bar: None,
            bar_shown: false,
            bar_items: Vec::new(),
            app_name: Default::default(),
            dot: None,
            dot_hover: false,
        };
        me.refresh_tabs(s);
        let last = s.island.last_tab.clone();
        if let Some(i) = me.tabs.iter().position(|t| t.id() == last) {
            me.tab = i;
        }
        me.rebuild_windows(ctx)?;
        me.sync_oled(ctx);
        me.snapshot(ctx);
        Ok(me)
    }

    fn refresh_tabs(&mut self, s: &Settings) {
        self.visible_tabs = (0..self.tabs.len()).filter(|&i| self.tabs[i].enabled(s)).collect();
        if !self.visible_tabs.contains(&self.tab) {
            self.tab = self.visible_tabs.first().copied().unwrap_or(0);
        }
    }

    fn snapshot(&self, ctx: &mut Ctx) {
        ctx.island.open = self.wins.iter().any(|w| w.open);
        ctx.island.hidden = self.hidden;
        ctx.island.tab = self.tabs.get(self.tab).map(|t| t.id()).unwrap_or("");
        if !ctx.island.open {
            ctx.island.card = None;
        }
    }

    /// (Re)creates one window per selected monitor.
    pub fn rebuild_windows(&mut self, ctx: &mut Ctx) -> Result<()> {
        self.release(ctx);
        for w in self.wins.drain(..) {
            destroy(w.hwnd);
        }
        self.bar = None;
        let sel = ctx.settings().island.monitor.clone();
        let all = monitors();
        let chosen: Vec<_> = match sel.as_str() {
            "every" => all.clone(),
            "main" => all.iter().filter(|m| m.2).cloned().collect(),
            name => all.iter().filter(|m| m.3 == name).cloned().collect(),
        };
        // An unplugged specific screen hands the island to the main display.
        let chosen = if chosen.is_empty() { all.iter().filter(|m| m.2).take(1).cloned().collect() } else { chosen };
        for (monitor, mon, primary, name) in chosen {
            // Not click-through yet: far from the pointer the window only senses it arriving (see module doc).
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED,
                    CLASS,
                    w!("Islet Desktop"),
                    WS_POPUP,
                    mon.left,
                    mon.top,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )?
            };
            let surface = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) }.and_then(|_| Surface::new(&ctx.gpu, hwnd, 1, 1, 96.0));
            let surface = surface.inspect_err(|_| destroy(hwnd))?;
            dnd::Target::register(hwnd);
            let (pw, ph) = if self.cfg.side() { SIDE_PILL } else { (PILL_W, PILL_H) };
            self.wins.push(Win {
                hwnd,
                surface,
                monitor,
                mon,
                primary,
                k: 1.0,
                surf: (1.0, 1.0),
                origin: (0, 0),
                w: Spring::new(pw, 0.25),
                h: Spring::new(ph, 0.25),
                r: Spring::new(self.cfg.radius(State::Resting, pw, ph), 0.25),
                card: Spring::new(0.0, 0.002),
                fade: Spring::new(1.0, 0.002),
                top: Spring::new(0.0, 0.25),
                state: State::Resting,
                small: State::Resting,
                open: false,
                pinned: false,
                entered: false,
                hover: false,
                rect: RECT::default(),
                home: RECT::default(),
                shown: false,
                mode: Mode::Normal,
                zoomed: false,
                away: false,
                through: false,
                rgn: None,
                card_origin: (0.0, 0.0),
            });
            crate::log_info!("island: window on {name} {}x{} primary={primary}", mon.right - mon.left, mon.bottom - mon.top);
        }
        let hide = ctx.settings().island.hide_from_captures || self.material.exclude_from_capture();
        for i in 0..self.wins.len() {
            self.layout(i)?;
            unsafe {
                let _ = SetWindowDisplayAffinity(self.wins[i].hwnd, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
            }
        }
        self.shell_changed(ctx);
        ctx.request_frame();
        Ok(())
    }

    fn card_content_size(&self) -> (f32, f32) {
        let (cw, ch) = self.tabs.get(self.tab).map(|t| t.size()).unwrap_or((400.0, 120.0));
        (cw.max(self.tabbar_width()), ch + TABBAR_H)
    }

    fn tabbar_width(&self) -> f32 {
        self.visible_tabs.len() as f32 * TAB_CELL + 16.0 + TAB_CELL + 24.0
    }

    /// Recomputes surface size/origin for window `i` (DPI, size settings, biggest tab).
    fn layout(&mut self, i: usize) -> Result<()> {
        let max_card = self.visible_tabs.iter().fold((NOTICE.0.max(420.0), NOTICE.1), |m, &t| {
            let (w, h) = self.tabs[t].size();
            (m.0.max(w.max(self.tabbar_width())), m.1.max(h + TABBAR_H))
        });
        self.max_card = max_card;
        let max = (max_card.0 * self.cfg.open_k, max_card.1 * self.cfg.open_k);
        let surf = self.cfg.surface_size(max);
        let cfg = &self.cfg;
        let w = &mut self.wins[i];
        let (mut dx, mut dy) = (96u32, 96u32);
        unsafe {
            let _ = GetDpiForMonitor(w.monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        }
        w.k = dx as f32 / 96.0 * cfg.size_k;
        w.surf = surf;
        let (sw, sh) = ((surf.0 * w.k).ceil() as i32, (surf.1 * w.k).ceil() as i32);
        let (mon, mw, mh) = (w.mon, w.mon.right - w.mon.left, w.mon.bottom - w.mon.top);
        use crate::settings::Position::*;
        let ox = match cfg.position {
            Center => mon.left + (mw - sw) / 2,
            Left | LeftSide => mon.left,
            Right | RightSide => mon.right - sw,
        };
        let oy = if cfg.side() {
            ((mon.top as f32 + mh as f32 * cfg.side_frac - sh as f32 / 2.0) as i32).clamp(mon.top, (mon.bottom - sh).max(mon.top))
        } else {
            mon.top
        };
        w.origin = (ox, oy);
        w.surface.resize(sw as u32, sh as u32, 96.0 * w.k)?;
        w.rect = RECT::default(); // force a SetWindowPos on the next frame
        trace!("layout win={i} k={:.2} surface={}x{} origin={},{}", w.k, sw, sh, ox, oy);
        Ok(())
    }

    fn target(&self, w: &Win) -> (State, f32, f32) {
        let st = if w.open {
            State::Card
        } else if self.notice.is_some() {
            State::Notice
        } else if self.hud.is_some() {
            State::Hud
        } else {
            match w.mode {
                Mode::Slim => State::Slim,
                Mode::Handle => State::Handle,
                _ => State::Resting,
            }
        };
        let (bw, bh) = self.dims(st);
        (st, bw, bh)
    }

    fn dims(&self, st: State) -> (f32, f32) {
        match st {
            State::Resting if self.cfg.side() => SIDE_PILL,
            State::Resting => (self.acts.current().map(|a| a.pill_width()).unwrap_or(PILL_W), PILL_H),
            State::Slim => (self.dims(State::Resting).0, SLIM_H),
            State::Handle => HANDLE,
            State::Hud => (self.hud.as_ref().map(|h| h.view.width()).unwrap_or(300.0), PILL_H),
            State::Notice => NOTICE,
            State::Card => {
                let (w, h) = self.card_content_size();
                (w * self.cfg.open_k, h * self.cfg.open_k)
            }
        }
    }

    fn visible(&self, i: usize) -> bool {
        !self.hidden && self.wins[i].mode != Mode::Hidden
    }

    /// Index of the window that hosts the Bar (main monitor).
    fn bar_win(&self) -> Option<usize> {
        self.bar.as_ref()?;
        self.wins.iter().position(|w| w.primary).or((!self.wins.is_empty()).then_some(0))
    }

    /// The closed window takes clicks: fullscreen handle, the pill inside the Bar, or a drag may come in.
    fn interactive(&self, i: usize) -> bool {
        let w = &self.wins[i];
        w.open || w.mode == Mode::Handle || self.bar_win() == Some(i) || self.drag_in
    }

    fn sync_through(&mut self, i: usize) {
        let through = (self.armed || self.raw_failed) && !self.interactive(i);
        let w = &mut self.wins[i];
        if w.through != through {
            window::set_click_through(w.hwnd, through);
            w.through = through;
        }
    }

    fn arm(&mut self, on: bool) {
        if on != self.armed && !(on && self.raw_failed) {
            if hover::register(self.msg_hwnd, on) || !on {
                self.armed = on;
                trace!("raw input {}", if on { "on" } else { "off" });
            } else {
                self.raw_failed = true;
            }
        }
        for i in 0..self.wins.len() {
            self.sync_through(i);
        }
    }

    fn band_of(w: &Win) -> RECT {
        band(w.home, (BAND.0 * w.k) as i32, (BAND.1 * w.k) as i32)
    }

    // ---- hover / open state machine -------------------------------------------------------------------

    /// One pointer sample: hover, hover intent, click-outside, make way, raw input arming, click-through.
    /// `pressed`: a mouse button went down since the last sample.
    fn sample(&mut self, ctx: &mut Ctx, pressed: bool, why: &str) {
        let p = cursor();
        let held = hover::buttons_held();
        let now = self.t0.elapsed().as_millis() as u64;
        let n = self.wins.len();
        let hit = (0..n).find(|&i| self.visible(i) && self.wins[i].shown && in_rect(&self.wins[i].home, p));
        for i in 0..n {
            self.set_hover(i, hit == Some(i), why);
            let w = &self.wins[i];
            let keep = self.hold || self.captured.is_some() || self.drag.is_some();
            if w.open && hit != Some(i) && !keep && ((!w.pinned || w.entered) || pressed) {
                self.close(ctx, i, if pressed { "click-outside" } else { why });
            }
        }

        // Hover intent (only a closed pill opens; the pointer over an open card keeps it blocked).
        let closed = hit.filter(|&i| !self.wins[i].open);
        let (k, delay) = closed.map_or((1.0, 0), |i| (self.wins[i].k, self.cfg.open_delay_ms as u64 + if self.wins[i].zoomed { 200 } else { 0 }));
        let due = self.intent.sample(now, (p.x, p.y), hit.is_some(), pressed || held, REST * k, delay);
        match (closed, due) {
            (Some(i), Some(0)) => {
                ctx.timers.kill(T_OPEN);
                self.open(ctx, i, false, why);
            }
            (Some(_), Some(ms)) if !ctx.timers.is_set(T_OPEN) => ctx.timers.set(T_OPEN, ms as u32, false),
            (Some(_), Some(_)) => {}
            _ => ctx.timers.kill(T_OPEN),
        }

        // Make way: the pill slides up when the pointer rushes at it or a button goes down near it.
        let is = &ctx.settings().island;
        let make_way = is.floating_behaviour == FloatingBehaviour::MakeWay && is.layout_mode == LayoutMode::Floating && !self.cfg.side();
        for i in 0..n {
            let w = &self.wins[i];
            let near = in_rect(&Self::band_of(w), p);
            let away = make_way && !w.open && near && (w.away || pressed || self.intent.speed > FLING * w.k);
            if away != w.away {
                self.wins[i].away = away;
                ctx.request_frame();
            }
        }

        if pressed && hit.is_none() {
            self.drag_in = true;
        }
        if !held {
            self.drag_in = false;
        }
        let near = (0..n).any(|i| self.visible(i) && in_rect(&Self::band_of(&self.wins[i]), p));
        self.arm(near || self.wins.iter().any(|w| w.open) || self.captured.is_some());
    }

    fn set_hover(&mut self, i: usize, inside: bool, why: &str) {
        let w = &mut self.wins[i];
        if inside == w.hover {
            return;
        }
        w.hover = inside;
        let (p, r) = (cursor(), w.home);
        trace!(
            "hover {} win={i} via {why} cursor={},{} rect={},{},{},{}",
            if inside { "enter" } else { "leave" },
            p.x,
            p.y,
            r.left,
            r.top,
            r.right,
            r.bottom
        );
        if inside {
            w.entered = true;
            // Entered: from now on it closes on leave like a hover-opened card (no pin timeout).
            w.pinned = false;
        }
    }

    fn main_win(&self) -> usize {
        let c = cursor();
        self.wins
            .iter()
            .position(|w| in_rect(&w.mon, c))
            .or_else(|| self.wins.iter().position(|w| w.primary))
            .unwrap_or(0)
    }

    fn open(&mut self, ctx: &mut Ctx, i: usize, pinned: bool, why: &str) {
        if i >= self.wins.len() || !self.visible(i) {
            return;
        }
        if ctx.settings().general.open_on == OpenOn::Music
            && let Some(m) = self.tabs.iter().position(|t| t.id() == "music")
            && self.visible_tabs.contains(&m)
        {
            self.tab = m;
        }
        if let Some(tab) = self.notice.as_ref().and_then(|n| n.tab)
            && let Some(t) = self.tabs.iter().position(|x| x.id() == tab)
        {
            self.tab = t;
        }
        self.intent.block();
        let w = &mut self.wins[i];
        w.open = true;
        w.away = false;
        w.pinned = pinned;
        w.entered = w.hover;
        if pinned {
            ctx.timers.set(T_PIN, 6000, false);
        }
        unsafe {
            // Re-assert topmost: another topmost app may have been raised above us since.
            let _ = SetWindowPos(w.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
        ctx.timers.set(T_WATCH, 250, true);
        trace!("open win={i} via {why} pinned={pinned}");
        self.sync_access(i);
        self.arm(true);
        self.snapshot(ctx);
        ctx.request_frame();
    }

    fn close(&mut self, ctx: &mut Ctx, i: usize, why: &str) {
        if !self.wins[i].open {
            return;
        }
        let w = &mut self.wins[i];
        w.open = false;
        w.pinned = false;
        trace!("close win={i} via {why}");
        if self.captured == Some(i) {
            self.captured = None;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        self.set_focus(false);
        self.hold = false;
        self.sync_access(i);
        self.sync_through(i);
        app::schedule_trim(ctx, 30_000);
        self.snapshot(ctx);
        ctx.request_frame();
    }

    /// Drops capture and focus (windows are about to go away).
    fn release(&mut self, ctx: &mut Ctx) {
        for i in 0..self.wins.len() {
            self.close(ctx, i, "rebuild");
        }
        self.arm(false);
    }

    fn set_focus(&mut self, on: bool) {
        unsafe {
            if on {
                let Some(w) = self.wins.iter().find(|w| w.open) else { return };
                if self.focus.is_none() {
                    self.focus = Some(GetForegroundWindow());
                }
                let _ = SetForegroundWindow(w.hwnd);
                let _ = SetFocus(Some(w.hwnd));
                trace!("focus taken");
            } else if let Some(prev) = self.focus.take() {
                let fg = GetForegroundWindow();
                if self.wins.iter().any(|w| w.hwnd == fg) && IsWindow(Some(prev)).as_bool() {
                    let _ = SetForegroundWindow(prev);
                }
                trace!("focus returned");
            }
        }
    }

    fn select_tab(&mut self, ctx: &mut Ctx, t: usize) {
        if t == self.tab || t >= self.tabs.len() {
            return;
        }
        let visible = self.wins.iter().any(|w| w.state == State::Card);
        if visible {
            self.tabs[self.tab].shown(ctx, false);
        }
        self.tab = t;
        if visible {
            self.tabs[t].shown(ctx, true);
        }
        let id = self.tabs[t].id();
        if ctx.settings().island.last_tab != id {
            ctx.update_settings("island.last_tab", |s| s.island.last_tab = id.to_string());
        }
        trace!("tab {id}");
        self.snapshot(ctx);
        ctx.request_frame();
    }

    fn next_notice(&mut self, ctx: &mut Ctx) {
        self.notice = self.notices.pop_front();
        if let Some(n) = &self.notice {
            let ms = if ctx.settings().accessibility.keep_notices_longer { n.ms.saturating_mul(2) } else { n.ms };
            ctx.timers.set(T_NOTICE, ms.max(500), false);
        }
        ctx.request_frame();
    }

    /// Burn-in pixel shift from the material (OLED); re-checked every minute while it shifts.
    /// Returns true when the offset changed.
    fn sync_oled(&mut self, ctx: &mut Ctx) -> bool {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let shift = match self.material.pixel_shift(secs) {
            Some(s) => {
                if !ctx.timers.is_set(T_OLED) {
                    ctx.timers.set(T_OLED, 60_000, true);
                }
                s
            }
            None => {
                ctx.timers.kill(T_OLED);
                (0.0, 0.0)
            }
        };
        std::mem::replace(&mut self.shift, shift) != shift
    }

    /// A new material, or the island was hidden / a game came to the front: live backdrop work pauses.
    fn sync_material(&mut self) {
        self.material.set_paused(self.hidden || self.game.is_some());
    }

    // ---- input ----------------------------------------------------------------------------------------

    /// Mouse button transitions from Raw Input (`hover::read` bits; 0 = moves only).
    pub fn raw(&mut self, ctx: &mut Ctx, downs: u16) {
        self.sample(ctx, downs != 0, "raw");
    }

    pub fn input(&mut self, ctx: &mut Ctx, hwnd: HWND, input: Input) {
        let Some(i) = self.wins.iter().position(|w| w.hwnd == hwnd) else { return };
        let surf_pt = |w: &Win, x: i32, y: i32| ((w.rect.left + x - w.origin.0) as f32 / w.k, (w.rect.top + y - w.origin.1) as f32 / w.k);
        match input {
            Input::Move(x, y) => {
                let p = surf_pt(&self.wins[i], x, y);
                self.material.pointer(Some(p));
                self.sample(ctx, false, "move");
                self.card_pointer(ctx, i, p, PointerKind::Move);
            }
            Input::Leave => {
                self.sample(ctx, false, "leave");
                if !self.wins[i].hover && self.captured.is_none() {
                    self.material.pointer(None);
                    self.card_pointer(ctx, i, (-1.0, -1.0), PointerKind::Leave);
                }
            }
            Input::Down(x, y) => {
                if self.wins[i].open {
                    unsafe { SetCapture(hwnd) };
                    self.captured = Some(i);
                }
                let p = surf_pt(&self.wins[i], x, y);
                self.card_pointer(ctx, i, p, PointerKind::Down);
            }
            Input::Up(x, y) => {
                if self.captured.take().is_some() {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                let p = surf_pt(&self.wins[i], x, y);
                if self.wins[i].open {
                    // Same threshold as the press (card_pointer): a delivered Down always gets its Up.
                    self.card_pointer(ctx, i, p, PointerKind::Up);
                } else if self.interactive(i) && !self.drag_in {
                    // Fullscreen handle or the pill inside the Bar: the activity may handle it, else open.
                    let handled = self.bar_win() == Some(i) && self.notice.is_none() && self.acts.current_mut().is_some_and(|a| a.on_click(ctx));
                    if !handled {
                        self.open(ctx, i, false, "click");
                    }
                }
                self.sample(ctx, false, "up");
            }
            Input::RUp(x, y) => {
                if self.wins[i].open {
                    // The menu makes the hidden message window foreground; hand it back to the user's app.
                    let prev = unsafe { GetForegroundWindow() };
                    let (lx, ly) = self.card_local(i, surf_pt(&self.wins[i], x, y));
                    let tab_menu = ly >= TABBAR_H && self.tabs.get_mut(self.tab).is_some_and(|t| t.context(ctx, lx, ly));
                    let a = if tab_menu { None } else { crate::shell::main_menu(ctx.hwnd, self.hidden, ctx.settings()) };
                    unsafe {
                        if GetForegroundWindow() == ctx.hwnd && prev != ctx.hwnd && IsWindow(Some(prev)).as_bool() {
                            let _ = SetForegroundWindow(prev);
                        }
                    }
                    if let Some(a) = a {
                        ctx.emit(Event::Action(a));
                    }
                }
            }
            Input::Wheel(d) => {
                let d = d as f32 / 120.0 * if self.cfg.reverse_scroll { -1.0 } else { 1.0 };
                let consumed = self.wins[i].open && self.tabs.get_mut(self.tab).is_some_and(|t| t.wheel(ctx, d));
                if !consumed {
                    audio::send(audio::Cmd::Adjust(d * 0.02));
                }
            }
            Input::Key(k) => self.key(ctx, i, k),
            Input::Focus(false) => self.focus = None, // the user moved on; nothing to give back
            Input::Focus(true) | Input::App(..) => {}
            Input::CaptureLost => {
                if self.captured == Some(i) {
                    self.captured = None;
                    self.card_pointer(ctx, i, (-1.0, -1.0), PointerKind::Leave);
                    self.sample(ctx, false, "capture-lost");
                }
            }
            Input::Dpi => {
                if let Err(e) = self.layout(i) {
                    crate::log_warn!("island: layout after DPI change: {e}");
                }
                ctx.request_frame();
            }
        }
    }

    fn key(&mut self, ctx: &mut Ctx, i: usize, k: Key) {
        if !self.wins[i].open {
            return;
        }
        if self.tabs.get_mut(self.tab).is_some_and(|t| t.key(ctx, k)) {
            ctx.request_frame();
        } else if k.vk == VK_ESCAPE.0 {
            self.close(ctx, i, "esc");
        }
        self.sync_access(i);
    }

    /// Tells screen readers what has focus in window `i`: the tab's focused control, else the card itself.
    fn sync_access(&self, i: usize) {
        let w = &self.wins[i];
        let a = w.open.then(|| self.tabs.get(self.tab)).flatten().map(|t| {
            t.access().unwrap_or_else(|| Access { name: crate::i18n::t(t.title()).to_string(), role: Role::Group, value: None })
        });
        a11y::set(w.hwnd, a);
    }

    /// OLE drag over island window `hwnd` (screen px).
    pub fn drag(&mut self, ctx: &mut Ctx, hwnd: HWND, kind: DragKind, pt: POINT, data: Option<Rc<DragData>>) {
        let Some(i) = self.wins.iter().position(|w| w.hwnd == hwnd) else { return };
        if data.is_some() {
            self.drag = data;
        }
        if kind == DragKind::Enter && !self.wins[i].open {
            if self.drag.as_ref().is_some_and(|d| d.offers_files)
                && let Some(t) = self.tabs.iter().position(|t| t.id() == "files")
                && self.visible_tabs.contains(&t)
            {
                self.select_tab(ctx, t);
            }
            self.open(ctx, i, false, "drag");
        }
        if let Some(d) = self.drag.clone() {
            let w = &self.wins[i];
            let p = ((pt.x - w.origin.0) as f32 / w.k, (pt.y - w.origin.1) as f32 / w.k);
            let (x, y) = self.card_local(i, p);
            if let Some(t) = self.tabs.get_mut(self.tab)
                && t.drag(ctx, &tabs::Drag { kind, x, y, data: &d })
            {
                ctx.request_frame();
            }
        }
        if matches!(kind, DragKind::Leave | DragKind::Drop) {
            self.drag = None;
            self.sample(ctx, false, "drag-end");
        }
    }

    /// Visible tab-bar entries with their local hit rects (card-local DIPs).
    fn tabbar(&self) -> Vec<(usize, Rect)> {
        let (cw, _) = self.card_content_size();
        let mut x = (cw - self.tabbar_width()) / 2.0 + 12.0;
        let mut v = Vec::new();
        for &t in &self.visible_tabs {
            v.push((t, Rect::new(x, 4.0, TAB_CELL, TAB_CELL)));
            x += TAB_CELL;
        }
        v.push((GEAR, Rect::new(x + 16.0, 4.0, TAB_CELL, TAB_CELL)));
        v
    }

    /// Surface DIPs -> card-local DIPs (the space of `Tab::draw`'s rect and `Pointer`).
    fn card_local(&self, i: usize, p: (f32, f32)) -> (f32, f32) {
        let (w, k) = (&self.wins[i], self.cfg.open_k);
        ((p.0 - w.card_origin.0) / k, (p.1 - w.card_origin.1) / k)
    }

    fn card_pointer(&mut self, ctx: &mut Ctx, i: usize, p: (f32, f32), kind: PointerKind) {
        let w = &self.wins[i];
        if !w.open || w.card.value < 0.5 {
            return;
        }
        let (lx, ly) = self.card_local(i, p);
        // While a drag is captured the tab gets every move, even over the tab bar or outside the card.
        let in_bar = kind != PointerKind::Leave && ly < TABBAR_H && (self.captured.is_none() || kind == PointerKind::Down);
        let hit = if in_bar { self.tabbar().into_iter().find(|(_, r)| r.contains(lx, ly)).map(|(t, _)| t) } else { None };
        if hit != self.tab_hover {
            self.tab_hover = hit;
            ctx.request_frame();
        }
        let dh = in_bar && self.dot.is_some() && dot::CARD_DOT.contains(lx, ly);
        if dh != self.dot_hover {
            self.dot_hover = dh;
            ctx.request_frame();
        }
        if kind == PointerKind::Up && in_bar {
            match hit {
                Some(GEAR) => ctx.emit(Event::Action(Action::OpenSettings)),
                Some(t) => self.select_tab(ctx, t),
                None => {}
            }
            return;
        }
        let kind = if in_bar { PointerKind::Leave } else { kind };
        if let Some(t) = self.tabs.get_mut(self.tab)
            && t.pointer(ctx, Pointer { x: lx, y: ly, kind })
        {
            ctx.request_frame();
        }
        if kind != PointerKind::Move {
            self.sync_access(i);
        }
    }

    // ---- fullscreen / layout modes / Bar ----------------------------------------------------------------

    /// Foreground, minimize or location change (coalesced WinEvents), display or settings change:
    /// recompute every monitor's mode and the game state.
    pub fn shell_changed(&mut self, ctx: &mut Ctx) {
        fullscreen::take_pending();
        if let Some(fg) = fullscreen::foreground(&self.fg) {
            self.fg = fg;
        }
        let s = ctx.settings().clone();
        let rule = fullscreen::rule(&s, &self.fg.exe);
        let game = fullscreen::is_game(&self.fg);
        let mut game_front = false;
        for i in 0..self.wins.len() {
            let w = &self.wins[i];
            let front = !self.fg.hwnd.is_invalid() && unsafe { MonitorFromWindow(self.fg.hwnd, MONITOR_DEFAULTTONEAREST) } == w.monitor;
            let covers = front && fullscreen::covers(&self.fg, w.monitor, w.mon);
            let probe = POINT { x: w.origin.0 + (w.surf.0 * w.k / 2.0) as i32, y: w.mon.top + 1 };
            let maximized = !self.cfg.side() && !covers && fullscreen::maximized_under(probe);
            let (mode, g) = fullscreen::decide(&s, rule, Facts { front, covers, game, maximized });
            game_front |= g;
            self.wins[i].zoomed = maximized;
            if mode != self.wins[i].mode {
                trace!("mode win={i} {:?} -> {mode:?} exe={}", self.wins[i].mode, self.fg.exe);
                self.wins[i].mode = mode;
                self.show(ctx, i);
            }
        }
        // Hidden for a game or a "hide" rule: no location hook (it would wake us for the game's cursor moves).
        self.watch.follow(if game_front || rule == Some("hide") { 0 } else { self.fg.pid });
        let exe = game_front.then(|| self.fg.exe.clone());
        if exe != self.game {
            if let Some(old) = self.game.take() {
                ctx.emit(Event::GameFullscreen(false, old));
            }
            if let Some(e) = &exe {
                ctx.emit(Event::GameFullscreen(true, e.clone()));
            }
            self.game = exe;
            self.sync_material();
        }
        self.sync_bar(ctx, false);
        // Windows moved, (un)maximized or came to the front: desktop widgets check what still sees the desktop.
        ctx.emit(Event::Custom(SHELL_CHANGED, serde_json::Value::Null));
    }

    /// Applies visibility (user "hide" + per-monitor mode) to window `i`.
    fn show(&mut self, ctx: &mut Ctx, i: usize) {
        let vis = self.visible(i);
        if !vis {
            self.close(ctx, i, "hide");
            self.wins[i].hover = false;
            unsafe {
                let _ = ShowWindow(self.wins[i].hwnd, SW_HIDE);
            }
            self.wins[i].shown = false;
        }
        self.wins[i].rect = RECT::default(); // re-placed (and shown) by the next frame
        self.sync_through(i);
        ctx.request_frame();
    }

    /// Creates/drops the Bar (layout mode), shows it unless its monitor is fullscreen, and redraws it when
    /// `dirty` (items, material) or the focused app changed.
    fn sync_bar(&mut self, ctx: &mut Ctx, mut dirty: bool) {
        if ctx.settings().island.layout_mode != LayoutMode::Bar || ctx.settings().runtime.safe_mode || self.wins.is_empty() {
            self.bar = None;
            return;
        }
        if self.bar.is_none() {
            let i = self.wins.iter().position(|w| w.primary).unwrap_or(0);
            let w = &self.wins[i];
            let h_px = ((PILL_H + 2.0 * self.cfg.gap.max(4.0)) * w.k).ceil() as i32;
            match Bar::new(&ctx.gpu, w.mon, h_px) {
                Ok(b) => {
                    self.bar = Some(b);
                    self.bar_shown = true;
                    dirty = true;
                    // The island must stay above the (topmost) bar: re-place it with HWND_TOPMOST.
                    self.wins.iter_mut().for_each(|w| w.rect = RECT::default());
                    (0..self.wins.len()).for_each(|i| self.sync_through(i));
                    ctx.request_frame();
                }
                Err(e) => {
                    crate::log_warn!("bar: {e}");
                    return;
                }
            }
        }
        let Some(i) = self.bar_win() else { return };
        let vis = self.visible(i) && matches!(self.wins[i].mode, Mode::Normal | Mode::Slim);
        let Some(b) = self.bar.as_mut() else { return };
        if vis != self.bar_shown {
            self.bar_shown = vis;
            dirty = true;
            if let Err(e) = b.show(vis) {
                crate::log_warn!("bar: show: {e}");
            }
        }
        if self.app_name.0 != self.fg.path {
            self.app_name = (self.fg.path.clone(), fullscreen::app_name(&self.fg.path));
            dirty = true;
        }
        if vis
            && dirty
            && let Err(e) = b.draw(&ctx.gpu, &mut *self.material, &self.app_name.1, &self.bar_items)
        {
            crate::log_warn!("bar: draw: {e}");
        }
    }

    /// Input on the Bar window.
    pub fn bar_input(&mut self, ctx: &mut Ctx, input: Input) {
        let Some(b) = self.bar.as_mut() else { return };
        match input {
            Input::App(bar::WM_APPBAR, n, _) if n == windows::Win32::UI::Shell::ABN_POSCHANGED as usize => {
                // A hidden bar has no reservation and must stay hidden.
                if self.bar_shown
                    && let Err(e) = b.reserve()
                {
                    crate::log_warn!("bar: reserve: {e}");
                }
            }
            Input::Up(x, y) => {
                let (lx, ly) = b.local(x, y);
                if let Some(&(_, idx)) = b.hits.iter().find(|(r, _)| r.contains(lx, ly))
                    && let Some(item) = self.bar_items.get_mut(idx)
                {
                    item.2.on_click(ctx);
                    self.sync_bar(ctx, true);
                }
            }
            Input::Dpi => self.shell_restarted(ctx),
            _ => {}
        }
    }

    /// Explorer restarted (TaskbarCreated): AppBars must register again.
    pub fn shell_restarted(&mut self, ctx: &mut Ctx) {
        if self.bar.take().is_some() {
            self.sync_bar(ctx, true);
        }
    }

    // ---- events / commands ----------------------------------------------------------------------------

    pub fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Timer(T_OPEN) => self.sample(ctx, false, "open-timer"),
            Event::Timer(T_WATCH) => {
                self.sample(ctx, false, "watch");
                // Only an open card needs it; a closed pill under a resting pointer gets raw input when it moves.
                if !self.wins.iter().any(|w| w.open) {
                    ctx.timers.kill(T_WATCH);
                }
            }
            Event::Timer(T_PIN) => {
                // Not in the middle of a captured drag or while a field of the card has the keyboard.
                let busy = self.hold || self.captured.is_some() || self.focus.is_some();
                for i in 0..self.wins.len() {
                    if self.wins[i].pinned && !self.wins[i].hover && !busy {
                        self.close(ctx, i, "pin-timeout");
                    }
                }
            }
            Event::Timer(T_HUD) => {
                self.hud = None;
                ctx.request_frame();
            }
            Event::Timer(T_NOTICE) => self.next_notice(ctx),
            Event::Timer(T_OLED) => {
                if self.sync_oled(ctx) {
                    for i in 0..self.wins.len() {
                        self.wins[i].rect = RECT::default();
                    }
                    ctx.request_frame();
                }
            }
            Event::SettingsChanged(paths) => {
                // Section-level paths ("island") cover every key under them (`settings::touched`).
                let any = |k: &str| settings::touched(paths, k);
                if any("appearance") || any("island") || any("accessibility") || any("panels") || any("calls") || any("agents") || any("streaming") {
                    let s = ctx.settings().clone();
                    self.cfg = Cfg::from(&s);
                    self.material = material::make(&s);
                    self.sync_material();
                    self.refresh_tabs(&s);
                    self.sync_oled(ctx);
                    let r = if any("island.monitor") || any("island.position") || any("appearance.shape") {
                        self.rebuild_windows(ctx)
                    } else {
                        (0..self.wins.len()).try_for_each(|i| self.layout(i))
                    };
                    if let Err(e) = r {
                        crate::log_warn!("island: relayout failed: {e}");
                    }
                    let hide = s.island.hide_from_captures || self.material.exclude_from_capture();
                    for w in &self.wins {
                        unsafe {
                            let _ = SetWindowDisplayAffinity(w.hwnd, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
                        }
                    }
                    if any("island.layout_mode") || any("appearance.top_gap") || any("appearance.size") {
                        self.bar = None;
                    }
                    self.sync_bar(ctx, true);
                    ctx.request_frame();
                }
                if any("island") || any("general.slim_strip") || any("gaming") || any("appearance") {
                    self.shell_changed(ctx);
                }
            }
            Event::Action(a) => match a {
                Action::ToggleCard => {
                    let i = self.main_win();
                    if self.wins.get(i).is_some_and(|w| w.open) {
                        self.close(ctx, i, "action");
                    } else {
                        self.open(ctx, i, true, "action");
                    }
                }
                Action::OpenCard => self.open(ctx, self.main_win(), true, "action"),
                Action::CloseCard => {
                    for i in 0..self.wins.len() {
                        self.close(ctx, i, "action");
                    }
                }
                Action::ToggleHidden => self.set_hidden(ctx, !self.hidden),
                _ => {}
            },
            _ => {}
        }
        for t in &mut self.tabs {
            t.on_event(ctx, ev);
        }
    }

    pub fn display_changed(&mut self, ctx: &mut Ctx) {
        if let Err(e) = self.rebuild_windows(ctx) {
            crate::log_warn!("island: rebuild after display change failed: {e}");
        }
    }

    /// System colours / contrast / animation settings changed.
    pub fn system_settings_changed(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings().clone();
        self.cfg = Cfg::from(&s);
        self.material = material::make(&s);
        self.sync_material();
        self.sync_bar(ctx, true);
        ctx.request_frame();
    }

    fn set_hidden(&mut self, ctx: &mut Ctx, hidden: bool) {
        self.hidden = hidden;
        self.sync_material();
        for i in 0..self.wins.len() {
            self.show(ctx, i);
        }
        crate::log_info!("island: hidden={hidden}");
        self.sync_bar(ctx, false);
        self.snapshot(ctx);
        // Features with a pill-only refresh stop it while hidden and start it again when shown.
        ctx.emit(Event::Custom("island.hidden", serde_json::Value::Bool(hidden)));
    }

    pub(crate) fn apply(&mut self, ctx: &mut Ctx, cmds: Vec<Cmd>) {
        for c in cmds {
            match c {
                Cmd::Notice(n) => {
                    // Features that show notices elsewhere (the gamer strip while a game hides us) see each one.
                    ctx.emit(Event::Notice(n.clone()));
                    if self.notice.as_ref().is_some_and(|x| !n.id.is_empty() && x.id == n.id) {
                        self.notice = Some(n);
                        ctx.request_frame();
                    } else {
                        self.notices.retain(|x| n.id.is_empty() || x.id != n.id);
                        self.notices.push_back(n);
                        if self.notice.is_none() {
                            self.next_notice(ctx);
                        }
                    }
                }
                Cmd::Hud(id, view, ms) => {
                    if self.hud.as_ref().is_none_or(|h| h.id != id) {
                        trace!("hud {id}");
                    }
                    self.hud = Some(HudSlot { id, view });
                    ctx.timers.set(T_HUD, ms.max(200), false);
                    ctx.request_frame();
                }
                Cmd::Activity(id, a) => {
                    let before = self.acts.current_id();
                    self.acts.set(id, a);
                    if self.acts.current_id() != before {
                        trace!("activity {:?} -> {:?}", before, self.acts.current_id());
                    }
                    ctx.request_frame();
                }
                Cmd::OpenTab(id) => {
                    if let Some(t) = self.tabs.iter().position(|t| t.id() == id) {
                        self.select_tab(ctx, t);
                    }
                    self.open(ctx, self.main_win(), true, "open_tab");
                }
                Cmd::Open => self.open(ctx, self.main_win(), true, "cmd"),
                Cmd::Close => {
                    for i in 0..self.wins.len() {
                        self.close(ctx, i, "cmd");
                    }
                }
                Cmd::Toggle => self.on_event(ctx, &Event::Action(Action::ToggleCard)),
                Cmd::Hidden(h) => self.set_hidden(ctx, h.unwrap_or(!self.hidden)),
                Cmd::Focus(on) => self.set_focus(on),
                Cmd::Hold(on) => {
                    self.hold = on;
                    if !on {
                        self.sample(ctx, false, "hold-released");
                    }
                }
                Cmd::DragOut(paths) => {
                    let Some(i) = self.wins.iter().position(|w| w.open) else { continue };
                    if self.captured.take().is_some() {
                        unsafe {
                            let _ = ReleaseCapture();
                        }
                    }
                    let hold = std::mem::replace(&mut self.hold, true);
                    if let Err(e) = dnd::drag_out(self.wins[i].hwnd, &paths) {
                        crate::log_warn!("island: drag out: {e}");
                    }
                    self.hold = hold;
                    // OLE's modal loop ate the button release: end the tab's press that started the drag.
                    self.card_pointer(ctx, i, (-1.0, -1.0), PointerKind::Leave);
                    self.sample(ctx, false, "drag-out");
                }
                Cmd::ImeCaret(r) => {
                    let Some(i) = self.wins.iter().position(|w| w.open) else { continue };
                    let (w, ok) = (&self.wins[i], self.cfg.open_k);
                    // card-local DIP -> surface DIP -> screen px -> client px
                    let px = |x: f32, y: f32| {
                        (
                            w.origin.0 + ((w.card_origin.0 + x * ok) * w.k) as i32 - w.rect.left,
                            w.origin.1 + ((w.card_origin.1 + y * ok) * w.k) as i32 - w.rect.top,
                        )
                    };
                    let (x, y) = px(r.x, r.b());
                    window::set_ime_pos(w.hwnd, x, y);
                }
                Cmd::Dot(d) => {
                    self.dot = d;
                    ctx.request_frame();
                }
                Cmd::BarItem(id, left, item) => {
                    self.bar_items.retain(|(_, i, _)| *i != id);
                    if let Some(it) = item {
                        self.bar_items.push((left, id, it));
                    }
                    self.sync_bar(ctx, true);
                }
            }
        }
    }

    // ---- frame ----------------------------------------------------------------------------------------

    /// Steps springs, places every window and renders the ones that changed (all of them after a requested
    /// redraw; otherwise only moving ones or ones with animating content). Returns true while anything animates.
    pub fn frame(&mut self, ctx: &mut Ctx, dt: f32) -> Result<bool> {
        let mut more = false;
        let all = ctx.take_redraw();
        let mut vsync = 1;
        let mut moved = Vec::new();
        // A tab grew past what the surfaces were sized for: re-layout before drawing (no clipping).
        let (cw, ch) = self.card_content_size();
        if cw > self.max_card.0 + 0.5 || ch > self.max_card.1 + 0.5 {
            for i in 0..self.wins.len() {
                self.layout(i)?;
            }
        }
        ctx.island.card = None;
        ctx.island.anchor = None;
        for i in 0..self.wins.len() {
            let (st, tw, th) = self.target(&self.wins[i]);
            let old = self.wins[i].state;
            if st != old {
                trace!("state win={i} {old:?} -> {st:?}");
                if st == State::Card && !self.wins.iter().any(|w| w.state == State::Card) {
                    self.tabs[self.tab].shown(ctx, true);
                }
                let w = &mut self.wins[i];
                w.state = st;
                if st != State::Card && st != w.small {
                    w.small = st;
                    w.fade.snap(0.0);
                    w.fade.set(1.0);
                }
                if old == State::Card && !self.wins.iter().any(|w| w.state == State::Card) {
                    self.tabs[self.tab].shown(ctx, false);
                }
            }
            let anchors = self.visible(i) && matches!(self.wins[i].mode, Mode::Normal | Mode::Slim);
            let cfg = &self.cfg;
            let w = &mut self.wins[i];
            let springs = |w: &Win| [w.w.value, w.h.value, w.r.value, w.card.value, w.fade.value, w.top.value];
            let before = springs(&*w);
            let flush = if matches!(st, State::Slim | State::Handle) { -cfg.gap } else { 0.0 };
            w.w.set(tw);
            w.h.set(th);
            w.r.set(cfg.radius(st, tw, th));
            w.card.set(if st == State::Card { 1.0 } else { 0.0 });
            w.top.set(if w.away { -(th + cfg.gap + 4.0) } else { flush });
            more |= w.w.step(dt, cfg.spring);
            more |= w.h.step(dt, cfg.spring);
            more |= w.r.step(dt, cfg.spring);
            more |= w.card.step(dt, cfg.blend);
            more |= w.fade.step(dt, cfg.blend);
            more |= w.top.step(dt, cfg.spring);
            let mut dirty = all || springs(&*w) != before;

            let base = cfg.body(w.surf, w.w.value.max(1.0), w.h.value.max(1.0));
            let body = base.offset(0.0, w.top.value);
            let (k, origin) = (w.k, w.origin);
            let px = |a: Rect| RECT {
                left: origin.0 + (a.x * k).floor() as i32,
                top: origin.1 + (a.y * k).floor() as i32,
                right: origin.0 + (a.r() * k).ceil() as i32,
                bottom: (origin.1 + (a.b() * k).ceil() as i32).max(origin.1 + (a.y * k).floor() as i32 + 1),
            };
            let rect = px(cfg.window_area(body, w.surf));
            w.home = if w.away { px(cfg.window_area(base.offset(0.0, flush), w.surf)) } else { rect };
            if w.open {
                ctx.island.card = Some((px(body), w.hwnd));
            }
            if anchors && (w.open || (w.primary && ctx.island.anchor.is_none())) {
                ctx.island.anchor = Some(px(body));
            }
            if rect != w.rect && self.visible(i) {
                // About to appear or grow under the pointer: go click-through first (see module doc).
                if !self.armed && in_rect(&band(rect, (BAND.0 * k) as i32, (BAND.1 * k) as i32), cursor()) {
                    self.arm(true);
                }
                let w = &mut self.wins[i];
                let flags = SWP_NOACTIVATE | if w.shown { SET_WINDOW_POS_FLAGS(0) } else { SWP_SHOWWINDOW };
                unsafe {
                    SetWindowPos(w.hwnd, Some(HWND_TOPMOST), rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, flags)?;
                }
                w.shown = true;
                trace!("rect win={i} {},{} {}x{} state={st:?}", rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top);
                w.rect = rect;
                moved.push(i);
                dirty = true;
            }
            self.update_region(i, body);
            let w = &mut self.wins[i];
            w.surface.set_offset((w.origin.0 - w.rect.left) as f32, (w.origin.1 - w.rect.top) as f32);
            let (card, w_open) = (w.card.value, w.open);
            let content = self.material.animating()
                || (card < 1.0 && self.acts.current().is_some_and(|a| a.animating()))
                || ((card > 0.0 || w_open) && self.tabs.get(self.tab).is_some_and(|t| t.animating()));
            // Unchanged windows are not presented at all; the first one that is waits for vsync.
            if (dirty || content) && self.visible(i) {
                self.render(ctx, i, body, vsync)?;
                vsync = 0;
            }
        }
        ctx.gpu.commit();
        if !moved.is_empty() {
            self.sample(ctx, false, "resize");
        }
        let card_visible = self.wins.iter().any(|w| w.card.value > 0.0);
        more |= self.material.animating()
            || self.acts.current().is_some_and(|a| a.animating())
            || (card_visible && self.tabs.get(self.tab).is_some_and(|t| t.animating()));
        Ok(more)
    }

    /// The open card takes clicks only inside its shape (window region); closed windows have none.
    fn update_region(&mut self, i: usize, body: Rect) {
        let w = &self.wins[i];
        let want = w.open.then(|| {
            let (shape, radius, ears) = self.cfg.hit_shape(body, w.r.value);
            let px = |a: Rect| RECT {
                left: w.origin.0 - w.rect.left + (a.x * w.k).floor() as i32,
                top: w.origin.1 - w.rect.top + (a.y * w.k).floor() as i32,
                right: w.origin.0 - w.rect.left + (a.r() * w.k).ceil() as i32,
                bottom: w.origin.1 - w.rect.top + (a.b() * w.k).ceil() as i32,
            };
            (px(shape), (radius * w.k).round() as i32, ears.map(px))
        });
        if want == w.rgn {
            return;
        }
        unsafe {
            let rgn = want.map(|(r, rad, ears)| {
                let g = CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, rad * 2, rad * 2);
                if let Some(e) = ears {
                    let x = CreateRectRgn(e.left, e.top, e.right, e.bottom);
                    let _ = CombineRgn(Some(g), Some(g), Some(x), RGN_OR);
                    let _ = DeleteObject(x.into());
                }
                g
            });
            // The system owns the region from here on, unless the call failed.
            if SetWindowRgn(w.hwnd, rgn, false) == 0
                && let Some(g) = rgn
            {
                let _ = DeleteObject(g.into());
            }
        }
        self.wins[i].rgn = want;
    }

    fn render(&mut self, ctx: &Ctx, i: usize, body: Rect, sync: u32) -> Result<()> {
        let t = self.t0.elapsed().as_secs_f32();
        let pal = self.material.palette();
        let tabbar: Vec<(usize, Rect, char)> =
            self.tabbar().into_iter().map(|(t, r)| (t, r, if t == GEAR { '\u{E713}' } else { self.tabs[t].icon() })).collect();
        let (cw, ch) = self.card_content_size();
        let small_dims = self.dims(self.wins[i].small);
        let Island { wins, tabs, tab, acts, hud, notice, material, cfg, tab_hover, dot: pdot, dot_hover, shift, .. } = self;
        let (shx, shy) = *shift;
        let w = &mut wins[i];
        let (radius, card, fade, small) = (w.r.value, w.card.value, w.fade.value, w.small);
        let (monitor, screen_origin, k) = (w.mon, w.origin, w.k);
        let ok = cfg.open_k;
        let side = cfg.side();
        let origin = if side { (body.cx() - cw * ok / 2.0, body.cy() - ch * ok / 2.0) } else { (body.cx() - cw * ok / 2.0, body.y) };
        let origin = (origin.0 + shx, origin.1 + shy);
        w.card_origin = origin;
        let edge = cfg.edge();
        let (notch, ear) = (cfg.notch, cfg.ear());
        let safe = cfg.safe.then(|| crate::i18n::t("island.safe_badge"));
        // The fullscreen handle is a quiet, semi-transparent bar.
        let surface_alpha = if w.state == State::Handle && card < 0.01 { 0.55 } else { 1.0 };
        let gpu: &Gpu = &ctx.gpu;
        w.surface.draw(gpu, pal, t as f64, sync, |c| {
            let Some(geom) = c.island_geometry(body, radius, notch, ear, edge) else { return };
            let bd = Backdrop { shape: &geom, body, monitor, origin: screen_origin, k, time: t as f64 };
            if surface_alpha < 1.0 {
                c.clip(&geom, surface_alpha, |c| material.paint(c, &bd));
                return;
            }
            material.paint(c, &bd);
            c.clip(&geom, 1.0, |c| {
                // Small content (pill / HUD / notice), fading out as the card opens.
                let sa = (1.0 - card * 2.5).clamp(0.0, 1.0) * fade;
                if sa > 0.01 {
                    let (sw, sh) = small_dims;
                    let r = if side && small == State::Resting {
                        Rect::new(body.x, body.cy() - sh / 2.0, sw, sh)
                    } else if edge == Edge::Top {
                        Rect::new(body.cx() - sw / 2.0, body.y, sw, sh)
                    } else {
                        Rect::new(body.cx() - sw / 2.0, body.cy() - sh / 2.0, sw, sh)
                    }
                    .offset(shx, shy);
                    match small {
                        State::Hud => {
                            if let Some(h) = hud {
                                h.view.draw(c, r, sa);
                            }
                        }
                        State::Notice => {
                            if let Some(n) = notice {
                                draw_notice(c, n, r, sa);
                            }
                        }
                        State::Slim | State::Handle => {}
                        _ => {
                            if let Some(a) = acts.current() {
                                if sa < 0.99 {
                                    // Activities draw opaque; fade them with a layer.
                                    c.clip(&geom, sa, |c| a.draw_pill(c, r, t));
                                } else {
                                    a.draw_pill(c, r, t);
                                }
                            } else if let Some(badge) = safe {
                                c.text(badge, r, Font::ui(12.0).semibold().center(), c.pal.fg2.alpha(sa));
                            }
                            if let Some(d) = pdot {
                                dot::draw_pill(c, r, d, sa);
                            }
                        }
                    }
                }
                // Card: tab bar + active tab, revealed by the growing shape.
                let ca = smoothstep(0.35, 1.0, card);
                if ca > 0.01
                    && let Some(tb) = tabs.get_mut(*tab)
                {
                    tb.draw_backdrop(c, Rect::new(origin.0, origin.1, cw * ok, ch * ok), ca);
                    c.set_transform(ok, origin.0, origin.1);
                    let p = c.pal;
                    for (ti, r, glyph) in &tabbar {
                        let active = *ti == *tab;
                        if *tab_hover == Some(*ti) {
                            c.fill_circle(r.cx(), r.cy(), 15.0, if p.oled { Color::CLEAR } else { p.control.alpha(ca) });
                        }
                        c.icon(*glyph, *r, 16.0, if active { p.fg } else { p.fg2 }.alpha(ca));
                        if active {
                            c.fill_rect(Rect::new(r.cx() - 1.5, r.b() - 0.5, 3.0, 3.0), p.fg.alpha(ca));
                        }
                    }
                    // Safe-mode badge left of the tabs, when the card leaves room for it.
                    if let (Some(badge), Some((_, first, _))) = (safe, tabbar.first())
                        && first.x >= 76.0
                    {
                        let x = if pdot.is_some() { 30.0 } else { 14.0 };
                        c.text(badge, Rect::new(x, first.y, first.x - x - 8.0, first.h), Font::ui(11.0).semibold(), p.accent.alpha(ca));
                    }
                    // Separator before the gear.
                    if let Some((_, g, _)) = tabbar.last() {
                        c.line(g.x - 8.0, g.y + 10.0, g.x - 8.0, g.b() - 10.0, 1.0, p.hairline.alpha(ca));
                    }
                    let (tw, th) = tb.size();
                    tb.draw(c, Rect::new((cw - tw) / 2.0, TABBAR_H, tw, th), ca);
                    if let Some(d) = pdot {
                        dot::draw_card(c, d, *dot_hover, ca);
                    }
                    c.reset_transform();
                }
            });
        })
        .map_err(|e| {
            crate::log_warn!("island: draw failed: {e}");
            e
        })?;
        Ok(())
    }

    /// Device lost: re-create surfaces on the new device.
    /// Every surface is tried; the first error is returned (a failed one fails again when drawn, and the
    /// app retries with a back-off).
    pub fn rebuild_surfaces(&mut self, gpu: &Gpu) -> Result<()> {
        let mut r = Ok(());
        for w in &mut self.wins {
            r = r.and(w.surface.rebuild(gpu));
        }
        if let Some(b) = &mut self.bar {
            r = r.and(b.rebuild(gpu));
        }
        r
    }

    pub fn shutdown(&mut self) {
        self.arm(false);
        self.bar = None;
        for w in self.wins.drain(..) {
            destroy(w.hwnd);
        }
    }
}

fn draw_notice(c: &mut Canvas, n: &Notice, r: Rect, a: f32) {
    let p = c.pal;
    let ir = Rect::new(r.x + 14.0, r.cy() - 20.0, 40.0, 40.0);
    c.fill_circle(ir.cx(), ir.cy(), 20.0, if p.oled { Color::CLEAR } else { p.control.alpha(a) });
    c.icon(if n.icon == '\0' { '\u{EA8F}' } else { n.icon }, ir, 18.0, p.fg.alpha(a));
    let tx = ir.r() + 12.0;
    let tw = r.r() - tx - 22.0;
    c.text(&n.title, Rect::new(tx, r.y + 13.0, tw, 22.0), Font::ui(14.0).semibold(), p.fg.alpha(a));
    c.text(&n.body, Rect::new(tx, r.y + 34.0, tw, 20.0), Font::ui(12.5), p.fg2.alpha(a));
}
