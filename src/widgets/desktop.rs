//! Desktop widgets: every entry of `widgets.desktop` (dragged off the island's Widgets tab) and the day clock
//! (`widgets.day_clock_desktop`) in its own small window on the desktop. Positions are kept per monitor
//! (device name + px offset from its top-left) and saved after a drag; `widgets.lock_desktop` stops dragging.
//! Layer (`widgets.desktop_layer`): Normal = at the bottom of the z-order, over the wallpaper and under every
//! app window; Behind icons = a child of the shell's wallpaper window (no input reaches it there, so it is
//! configured from Settings). Safe mode always uses Normal. Right-click: lock, layer, remove, settings.
//!
//! Redraws happen only when a widget's `stamp()` changes: checked after every event and on a one-shot timer
//! at the next minute boundary, also when a widget calls `ctx.request_frame()` while handling an event or the
//! look changes, and every frame (the app's frame loop, at the monitor's rate) while one is `animating()`.
//! A host whose monitor is covered by a maximized or fullscreen window is hidden for its widget
//! (`shown(false)`: no polling, no drawing) until the desktop shows again (`island::SHELL_CHANGED`).
//! No timer runs while no desktop widget can be seen.

use super::{Widget, time};
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::gfx::a11y::{Access, Role};
use crate::gfx::material;
use crate::gfx::{Color, Rect};
use crate::i18n::t;
use crate::island::tabs::{Pointer, PointerKind};
use crate::settings::{DesktopLayer, DesktopWidget};
use crate::window::{self, Input, Opts, Window};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::*;

const OWNER: &str = "desktop_widgets";
const MINUTE: &str = "desktop_widgets.minute";
const DAY_CLOCK: &str = "day_clock";

/// Where a host sits: monitor device name and px offset from that monitor's top-left.
#[derive(Clone, Debug, PartialEq)]
struct Spot {
    id: String,
    monitor: String,
    /// None = the default spot.
    pos: Option<(f32, f32)>,
    /// Index into `widgets.desktop` (None = the default-placed day clock).
    entry: Option<usize>,
}

/// The hosts `widgets.*` asks for: the saved entries, plus the day clock when it is on and has no entry.
fn plan(list: &[DesktopWidget], day_clock: bool) -> Vec<Spot> {
    let mut v: Vec<Spot> = list.iter().enumerate().map(|(i, d)| Spot { id: d.id.clone(), monitor: d.monitor.clone(), pos: Some((d.x, d.y)), entry: Some(i) }).collect();
    if day_clock && !list.iter().any(|d| d.id == DAY_CLOCK) {
        v.push(Spot { id: DAY_CLOCK.into(), monitor: String::new(), pos: None, entry: None });
    }
    v
}

/// Window rect for a `w` x `h` px host at offset `pos` on monitor `mon`, kept fully on it. No offset means
/// the default spot: centred, a fifth of the way down.
fn place_on(mon: RECT, pos: Option<(f32, f32)>, w: i32, h: i32) -> RECT {
    let (mw, mh) = (mon.right - mon.left, mon.bottom - mon.top);
    let (x, y) = match pos {
        Some((x, y)) if x.is_finite() && y.is_finite() => (x as i32, y as i32),
        _ => ((mw - w) / 2, mh / 5),
    };
    let x = mon.left + x.clamp(0, (mw - w).max(0));
    let y = mon.top + y.clamp(0, (mh - h).max(0));
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// (device name, monitor rect) of every monitor; the primary first.
fn monitors() -> Vec<(String, RECT)> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<(String, RECT, bool)>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(m, &mut mi.monitorInfo) }.as_bool() {
            let n = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
            out.push((String::from_utf16_lossy(&mi.szDevice[..n]), mi.monitorInfo.rcMonitor, mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0));
        }
        TRUE
    }
    let mut v: Vec<(String, RECT, bool)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v.sort_by_key(|m| !m.2);
    v.into_iter().map(|(n, r, _)| (n, r)).collect()
}

/// The monitor named `name`, else the primary.
fn monitor(mons: &[(String, RECT)], name: &str) -> (String, RECT) {
    mons.iter().find(|m| m.0 == name).or(mons.first()).cloned().unwrap_or_default()
}

/// The shell window that draws the wallpaper (desktop icons sit above it), created on request.
// shortcut: the long-standing Progman 0x052C handshake; if a Windows update changes it we fall back to Normal.
fn wallpaper_layer() -> Option<HWND> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).ok()?;
        let _ = SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(1), SMTO_NORMAL, 1000, None);
        // Windows 11 24H2 and later: the wallpaper WorkerW is a child of Progman.
        if let Ok(w) = FindWindowExW(Some(progman), None, w!("WorkerW"), PCWSTR::null()) {
            return Some(w);
        }
        // Earlier: the top-level WorkerW right after the one that hosts the icons (SHELLDLL_DefView).
        unsafe extern "system" fn each(h: HWND, out: LPARAM) -> BOOL {
            unsafe {
                if FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), PCWSTR::null()).is_ok()
                    && let Ok(w) = FindWindowExW(None, Some(h), w!("WorkerW"), PCWSTR::null())
                {
                    *(out.0 as *mut HWND) = w;
                    return FALSE;
                }
            }
            TRUE
        }
        let mut found = HWND::default();
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut HWND as isize));
        (!found.is_invalid()).then_some(found)
    }
}

struct Drag {
    cursor: POINT,
    win: POINT,
    moved: bool,
}

struct Host {
    spot: Spot,
    widget: Box<dyn Widget>,
    win: Window,
    k: f32,
    /// Size in DIPs as last placed.
    size: (f32, f32),
    stamp: u64,
    drag: Option<Drag>,
    /// Parent window when on the wallpaper layer.
    parent: Option<HWND>,
    /// The desktop under it can be seen (its monitor is not covered by a maximized or fullscreen window).
    visible: bool,
}

#[derive(Default)]
pub struct Desktop {
    hosts: Vec<Host>,
    plan: Vec<Spot>,
    layer: Option<DesktopLayer>,
    /// The frame loop runs for an animating widget.
    ticking: bool,
}

impl Desktop {
    fn layer(ctx: &Ctx) -> DesktopLayer {
        if ctx.settings().runtime.safe_mode { DesktopLayer::Normal } else { ctx.settings().widgets.desktop_layer }
    }

    /// Re-creates the hosts when the wanted set (or the layer) changed; otherwise just re-sizes them.
    fn sync(&mut self, ctx: &mut Ctx) {
        let w = &ctx.settings().widgets;
        let want = plan(&w.desktop, w.day_clock_desktop);
        let layer = Self::layer(ctx);
        if want != self.plan || self.layer != Some(layer) {
            self.rebuild(ctx, want, layer);
        } else {
            for i in 0..self.hosts.len() {
                if self.hosts[i].widget.desktop_size() != self.hosts[i].size {
                    self.place(i);
                    self.draw(ctx, i);
                }
            }
        }
        self.arm(ctx);
    }

    fn rebuild(&mut self, ctx: &mut Ctx, want: Vec<Spot>, layer: DesktopLayer) {
        for mut h in self.hosts.drain(..) {
            if h.visible {
                h.widget.shown(ctx, false);
            }
        }
        self.plan = want.clone();
        self.layer = Some(layer);
        let parent = if layer == DesktopLayer::BehindIcons && !want.is_empty() { wallpaper_layer() } else { None };
        if layer == DesktopLayer::BehindIcons && parent.is_none() && !want.is_empty() {
            crate::log_warn!("desktop widgets: no wallpaper layer, using Normal");
        }
        let all = Event::SettingsChanged(vec![String::new()]);
        for spot in want {
            let Some(mut widget) = super::make(&spot.id) else { continue };
            let win = match Window::new(&ctx.gpu, Opts { owner: OWNER, topmost: false, click_through: false, parent: None }) {
                Ok(w) => w,
                Err(e) => {
                    crate::log_warn!("desktop widgets: window failed: {e}");
                    continue;
                }
            };
            if let Some(p) = parent {
                attach(win.hwnd, p);
            }
            widget.on_event(ctx, &all);
            widget.shown(ctx, true);
            let access = Access { name: t(widget.name()).into(), role: Role::Group, value: None };
            crate::gfx::a11y::set(win.hwnd, Some(access));
            self.hosts.push(Host { spot, widget, win, k: 1.0, size: (0.0, 0.0), stamp: 0, drag: None, parent, visible: true });
            let i = self.hosts.len() - 1;
            self.place(i);
            self.draw(ctx, i);
        }
        self.cover(ctx);
        if self.hosts.is_empty() {
            crate::app::schedule_trim(ctx, 2000);
        }
    }

    fn place(&mut self, i: usize) {
        let mons = monitors();
        let h = &mut self.hosts[i];
        let (_, mon) = monitor(&mons, &h.spot.monitor);
        // Scale of the target monitor: place once at 1 px to let the window pick up its DPI.
        let probe = place_on(mon, h.spot.pos, 1, 1);
        if let Err(e) = h.win.place(probe) {
            crate::log_warn!("desktop widgets: place failed: {e}");
        }
        h.k = h.win.scale();
        h.size = h.widget.desktop_size();
        let r = place_on(mon, h.spot.pos, (h.size.0 * h.k).round() as i32, (h.size.1 * h.k).round() as i32);
        set_rect(h, r);
    }

    fn draw(&mut self, ctx: &mut Ctx, i: usize) {
        let s = ctx.settings();
        let pal = material::dark_palette(s, material::accent(s));
        let h = &mut self.hosts[i];
        h.stamp = h.widget.stamp();
        let r = Rect::new(0.0, 0.0, h.size.0, h.size.1);
        let (bare, widget) = (h.widget.bare(), &mut h.widget);
        let res = h.win.draw(&ctx.gpu, pal, |c| {
            if !bare {
                c.fill_rrect(r, 8.0, Color::rgb(0x202020).alpha(0.9));
                c.stroke_rrect(r.inset(0.5, 0.5), 8.0, c.pal.hairline, 1.0);
            }
            widget.draw(c, r, 1.0);
        });
        if let Err(e) = res {
            if crate::gfx::is_device_lost(&e) {
                ctx.device_lost();
            } else {
                crate::log_warn!("desktop widgets: draw failed: {e}");
            }
        }
    }

    fn restamp(&mut self, ctx: &mut Ctx) {
        for i in 0..self.hosts.len() {
            if self.hosts[i].visible && self.hosts[i].widget.stamp() != self.hosts[i].stamp {
                self.draw(ctx, i);
            }
        }
        // Starts the frame loop; `tick` keeps it going while something visible animates.
        if !self.ticking && self.hosts.iter().any(|h| h.visible && h.widget.animating()) {
            self.ticking = true;
            ctx.request_frame();
        }
    }

    /// Shows or hides each widget for whether its monitor's desktop can be seen.
    fn cover(&mut self, ctx: &mut Ctx) {
        use crate::services::wallpaper::{desktop, policy};
        if self.hosts.is_empty() {
            return;
        }
        let mons = desktop::monitors();
        let covered = policy::covered(&desktop::windows(), &mons);
        for i in 0..self.hosts.len() {
            let mut r = RECT::default();
            unsafe {
                let _ = GetWindowRect(self.hosts[i].win.hwnd, &mut r);
            }
            let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
            let seen = !mons.iter().zip(&covered).any(|(&(l, t, rr, b), &c)| c && cx >= l && cx < rr && cy >= t && cy < b);
            let h = &mut self.hosts[i];
            if seen != h.visible {
                h.visible = seen;
                h.widget.shown(ctx, seen);
                if seen {
                    self.draw(ctx, i);
                }
            }
        }
        self.arm(ctx);
    }

    /// Hands `ev` to every widget; one that asks for a frame (`ctx.request_frame`) gets redrawn.
    fn pass(&mut self, ctx: &mut Ctx, ev: &Event) {
        for h in &mut self.hosts {
            if ctx.asked_frame(|ctx| h.widget.on_event(ctx, ev)) {
                h.stamp = h.stamp.wrapping_add(1);
            }
        }
    }

    /// One-shot timer just after the next minute boundary while any host can be seen.
    fn arm(&self, ctx: &mut Ctx) {
        if !self.hosts.iter().any(|h| h.visible) {
            ctx.timers.kill(MINUTE);
        } else {
            let into = time::unix_now().rem_euclid(60) as u32;
            ctx.timers.set(MINUTE, (60 - into) * 1000 + 50, false);
        }
    }

    /// Stores host `i`'s current window position in `widgets.desktop`.
    fn save(&mut self, ctx: &mut Ctx, i: usize) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hosts[i].win.hwnd, &mut r);
        }
        let mons = monitors();
        let centre = POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
        let (name, mon) = mons.iter().find(|m| inside(m.1, centre)).cloned().unwrap_or_else(|| monitor(&mons, ""));
        let entry = DesktopWidget { id: self.hosts[i].spot.id.clone(), monitor: name.clone(), x: (r.left - mon.left) as f32, y: (r.top - mon.top) as f32 };
        let mut list = ctx.settings().widgets.desktop.clone();
        match self.hosts[i].spot.entry {
            Some(e) if e < list.len() => list[e] = entry.clone(),
            _ => list.push(entry.clone()),
        }
        let spot = Spot { id: entry.id, monitor: name, pos: Some((entry.x, entry.y)), entry: Some(self.hosts[i].spot.entry.unwrap_or(list.len() - 1)) };
        // Keep our plan in step so saving does not rebuild the windows.
        self.hosts[i].spot = spot;
        let day = ctx.settings().widgets.day_clock_desktop;
        self.plan = plan(&list, day);
        ctx.update_settings("widgets.desktop", |s| s.widgets.desktop = list);
    }

    fn remove(&mut self, ctx: &mut Ctx, i: usize) {
        let h = &self.hosts[i];
        if let Some(e) = h.spot.entry {
            let mut list = ctx.settings().widgets.desktop.clone();
            if e < list.len() {
                list.remove(e);
            }
            ctx.update_settings("widgets.desktop", |s| s.widgets.desktop = list);
        }
        if h.spot.id == DAY_CLOCK {
            ctx.update_settings("widgets.day_clock_desktop", |s| s.widgets.day_clock_desktop = false);
        }
    }

    /// A widget dragged off the island: a new entry centred under the cursor.
    fn add_at_cursor(&mut self, ctx: &mut Ctx, id: &str) {
        let Some(mut w) = super::make(id) else { return };
        w.on_event(ctx, &Event::SettingsChanged(vec![String::new()]));
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        let mons = monitors();
        let (name, mon) = mons.iter().find(|m| inside(m.1, p)).cloned().unwrap_or_else(|| monitor(&mons, ""));
        let k = system_scale();
        let (w, h) = w.desktop_size();
        let entry = DesktopWidget { id: id.into(), monitor: name, x: (p.x - mon.left) as f32 - w * k / 2.0, y: (p.y - mon.top) as f32 - h * k / 2.0 };
        ctx.update_settings("widgets.desktop", |s| s.widgets.desktop.push(entry));
    }

    fn menu(&mut self, ctx: &mut Ctx, i: usize) {
        let locked = ctx.settings().widgets.lock_desktop;
        let behind = ctx.settings().widgets.desktop_layer == DesktopLayer::BehindIcons;
        let lock = if locked { t("w.desk.unlock") } else { t("w.desk.lock") };
        let layer = if behind { t("w.desk.above_wallpaper") } else { t("w.desk.behind_icons") };
        let mut items = vec![(1, lock), (2, layer), (0, ""), (3, t("w.desk.remove")), (0, ""), (4, t("w.desk.settings"))];
        if ctx.settings().runtime.safe_mode {
            items.remove(1);
        }
        match crate::shell::popup_menu(ctx.hwnd, &items) {
            1 => ctx.update_settings("widgets.lock_desktop", |s| s.widgets.lock_desktop = !locked),
            2 => ctx.update_settings("widgets.desktop_layer", |s| s.widgets.desktop_layer = if behind { DesktopLayer::Normal } else { DesktopLayer::BehindIcons }),
            3 => self.remove(ctx, i),
            4 => ctx.emit(Event::Action(Action::OpenSettings)),
            _ => {}
        }
    }

    fn input(&mut self, ctx: &mut Ctx, hwnd: isize, input: Input) {
        let Some(i) = self.hosts.iter().position(|h| h.win.hwnd.0 as isize == hwnd) else { return };
        let k = self.hosts[i].k;
        let locked = ctx.settings().widgets.lock_desktop;
        let pt = |x: i32, y: i32, kind| Pointer { x: x as f32 / k, y: y as f32 / k, kind };
        let p = match input {
            Input::Move(x, y) => pt(x, y, PointerKind::Move),
            Input::Down(x, y) => pt(x, y, PointerKind::Down),
            Input::Up(x, y) => pt(x, y, PointerKind::Up),
            Input::Leave | Input::CaptureLost => {
                let h = &mut self.hosts[i];
                if h.drag.take().is_some_and(|d| d.moved) {
                    self.save(ctx, i);
                }
                pt(-1, -1, PointerKind::Leave)
            }
            Input::RUp(..) => {
                self.menu(ctx, i);
                return;
            }
            Input::Wheel(d) => {
                if self.hosts[i].widget.wheel(ctx, d as f32 / 120.0) {
                    self.draw(ctx, i);
                }
                return;
            }
            Input::Key(key) => {
                let h = &mut self.hosts[i];
                if key.vk == 0x1B {
                    h.widget.blur(ctx);
                } else {
                    h.widget.key(ctx, key);
                }
                self.caret(i);
                self.draw(ctx, i);
                return;
            }
            Input::Focus(false) => {
                self.hosts[i].widget.blur(ctx);
                self.draw(ctx, i);
                return;
            }
            Input::Dpi => {
                self.place(i);
                self.draw(ctx, i);
                return;
            }
            _ => return,
        };
        let h = &mut self.hosts[i];
        let mut redraw = false;
        match p.kind {
            PointerKind::Down => {
                redraw = h.widget.pointer(ctx, p);
                // A press the widget did not take (no button under it) can drag the window.
                if !redraw && !locked {
                    let mut cursor = POINT::default();
                    let mut r = RECT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut cursor);
                        let _ = GetWindowRect(h.win.hwnd, &mut r);
                    }
                    h.drag = Some(Drag { cursor, win: POINT { x: r.left, y: r.top }, moved: false });
                    h.win.capture(true);
                }
            }
            PointerKind::Move if h.drag.is_some() => {
                let mut c = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut c);
                }
                let d = h.drag.as_mut().unwrap();
                let (dx, dy) = (c.x - d.cursor.x, c.y - d.cursor.y);
                if d.moved || dx.abs() + dy.abs() > 4 {
                    d.moved = true;
                    let (w, hh) = ((h.size.0 * h.k).round() as i32, (h.size.1 * h.k).round() as i32);
                    let (x, y) = (d.win.x + dx, d.win.y + dy);
                    set_rect(h, RECT { left: x, top: y, right: x + w, bottom: y + hh });
                }
            }
            PointerKind::Up if h.drag.is_some() => {
                h.win.capture(false);
                let d = h.drag.take().unwrap();
                if d.moved {
                    // The widget never sees the release of a drag (no accidental click).
                    h.widget.pointer(ctx, Pointer { x: -1.0, y: -1.0, kind: PointerKind::Leave });
                    self.save(ctx, i);
                    self.place(i);
                    self.draw(ctx, i);
                    return;
                }
                redraw = h.widget.pointer(ctx, p);
            }
            _ => redraw = h.widget.pointer(ctx, p),
        }
        if p.kind == PointerKind::Up || p.kind == PointerKind::Down {
            self.caret(i);
        }
        if redraw || self.hosts[i].widget.stamp() != self.hosts[i].stamp {
            self.draw(ctx, i);
        }
    }

    /// A widget showing a caret gets the keyboard (and the IME next to it).
    fn caret(&mut self, i: usize) {
        let h = &self.hosts[i];
        if let Some(c) = h.widget.caret() {
            unsafe {
                let _ = SetForegroundWindow(h.win.hwnd);
                let _ = SetFocus(Some(h.win.hwnd));
            }
            window::set_ime_pos(h.win.hwnd, (c.x * h.k) as i32, (c.b() * h.k) as i32);
        }
    }
}

/// Primary-monitor px per DIP (for sizing before a window exists).
fn system_scale() -> f32 {
    unsafe { windows::Win32::UI::HiDpi::GetDpiForSystem() }.max(96) as f32 / 96.0
}

fn inside(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// Makes `h` a child of the wallpaper window `parent` (no layered/topmost styles: children do not take them).
fn attach(h: HWND, parent: HWND) {
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) & !((WS_EX_LAYERED.0 | WS_EX_TOPMOST.0) as isize);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex);
        let st = (GetWindowLongPtrW(h, GWL_STYLE) & !(WS_POPUP.0 as isize)) | WS_CHILD.0 as isize;
        SetWindowLongPtrW(h, GWL_STYLE, st);
        if SetParent(h, Some(parent)).is_err() {
            crate::log_warn!("desktop widgets: attaching to the wallpaper layer failed");
        }
    }
}

/// Moves host `h` to screen rect `r`: below every other window, or inside the wallpaper window.
fn set_rect(h: &mut Host, r: RECT) {
    let mut tl = POINT { x: r.left, y: r.top };
    if let Some(p) = h.parent {
        unsafe {
            let _ = ScreenToClient(p, &mut tl);
        }
    }
    let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
    unsafe {
        let z = if h.parent.is_some() { HWND_TOP } else { HWND_BOTTOM };
        let _ = SetWindowPos(h.win.hwnd, Some(z), tl.x, tl.y, r.right - r.left, r.bottom - r.top, flags);
    }
    if let Err(e) = h.win.surface.resize((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32, 96.0 * h.k) {
        crate::log_warn!("desktop widgets: resize failed: {e}");
    }
}

impl Feature for Desktop {
    fn id(&self) -> &'static str {
        OWNER
    }
    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Window(w) if w.owner == OWNER => {
                self.input(ctx, w.hwnd, w.input);
                return;
            }
            Event::Custom("widgets.to_desktop", v) => {
                if let Some(id) = v["id"].as_str() {
                    self.add_at_cursor(ctx, id);
                }
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "widgets") => {
                self.pass(ctx, ev);
                self.sync(ctx);
                self.restamp(ctx);
                return;
            }
            Event::Timer(MINUTE) => self.arm(ctx),
            Event::Custom(crate::island::SHELL_CHANGED, _) => self.cover(ctx),
            // Accent, theme, contrast or font: every widget draws with the new palette.
            Event::SettingsChanged(_) | Event::Custom("system.settings", _) => {
                for h in &mut self.hosts {
                    h.stamp = h.stamp.wrapping_add(1);
                }
            }
            Event::GpuReset => {
                for h in &mut self.hosts {
                    let _ = h.win.surface.rebuild(&ctx.gpu);
                    h.stamp = h.stamp.wrapping_add(1);
                }
            }
            // Explorer restarted: the wallpaper window (our parent) is gone; build everything again.
            Event::ShellRestarted { .. } => {
                let want = std::mem::take(&mut self.plan);
                let layer = Self::layer(ctx);
                for h in &mut self.hosts {
                    h.parent = None;
                }
                self.rebuild(ctx, want, layer);
                self.arm(ctx);
            }
            _ => {}
        }
        self.pass(ctx, ev);
        self.restamp(ctx);
    }
    fn tick(&mut self, ctx: &mut Ctx, _dt: f32) -> bool {
        if !self.ticking {
            return false;
        }
        let mut more = false;
        for i in 0..self.hosts.len() {
            if self.hosts[i].visible && self.hosts[i].widget.animating() {
                self.draw(ctx, i);
                more = true;
            }
        }
        self.ticking = more;
        more
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(MINUTE);
        for mut h in self.hosts.drain(..) {
            if h.visible {
                h.widget.shown(ctx, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_adds_the_day_clock_once() {
        let saved = vec![DesktopWidget { id: "note".into(), monitor: "M1".into(), x: 10.0, y: 20.0 }];
        let p = plan(&saved, true);
        assert_eq!(p.len(), 2);
        assert_eq!((p[0].id.as_str(), p[0].entry), ("note", Some(0)));
        assert_eq!((p[1].id.as_str(), p[1].entry), (DAY_CLOCK, None));
        assert_eq!(p[1].pos, None);
        let with_clock = vec![DesktopWidget { id: DAY_CLOCK.into(), ..Default::default() }];
        assert_eq!(plan(&with_clock, true).len(), 1, "a saved day clock is not doubled");
        assert!(plan(&[], false).is_empty());
    }

    #[test]
    fn placement_stays_on_the_monitor() {
        let mon = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        assert_eq!(place_on(mon, Some((100.0, 50.0)), 200, 100), RECT { left: 2020, top: 50, right: 2220, bottom: 150 });
        // Off the right/bottom edge (monitor got smaller): pulled back in.
        assert_eq!(place_on(mon, Some((5000.0, 5000.0)), 200, 100), RECT { left: 3640, top: 980, right: 3840, bottom: 1080 });
        assert_eq!(place_on(mon, Some((-50.0, -50.0)), 200, 100).left, 1920);
        // Default spot: centred, a fifth down.
        assert_eq!(place_on(mon, None, 640, 170), RECT { left: 2560, top: 216, right: 3200, bottom: 386 });
        assert!(inside(mon, POINT { x: 1920, y: 0 }) && !inside(mon, POINT { x: 3840, y: 0 }));
    }
}
