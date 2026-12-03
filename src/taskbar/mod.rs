//! Islet's own taskbar (Settings > Taskbar): a notch or island bar along the bottom / left / right of every
//! (or the main) display, with Start, pinned + running apps (dock magnification, launch bounce, previews),
//! now playing, quick status, clock and bell; optionally hides Windows' taskbar (restored on exit, on Explorer
//! restarts and by the watchdog after a crash); its own Start menu; Win+1..0.
//!
//! Files: `bar.rs` (bar windows), `dock.rs` (magnification maths), `apps.rs` (window list, pins, launching,
//! WinEvent hooks), `icons.rs`, `preview.rs` (DWM thumbnails), `start.rs`, `status.rs` (clock,
//! network, flyouts, Bar-mode status items), `shellbar.rs` (Windows' taskbar hide/restore).
//!
//! Custom Alt+Tab is intentionally not implemented: Windows offers no documented way to replace its switcher.
//! `RegisterHotKey(Alt+Tab)` is reserved by the shell, and seeing Alt released needs a keyboard hook, which the
//! contract forbids (anti-cheat rules). `taskbar.alt_tab` stays in the schema but is not offered in Settings.
//! Tray icons: the bar shows a chevron that opens Windows' own overflow (reading other processes' notify-icon
//! data would need cross-process memory reads, also forbidden), so `taskbar.show_all_tray_icons` is not offered.
//!
//! Idle cost: nothing runs until a window event, a click or the per-minute clock; frames only while icons move.
//! Off (the default, and always in safe mode): no windows, hooks, hotkeys or timers at all.

mod apps;
mod bar;
mod dock;
mod icons;
mod preview;
mod shellbar;
mod start;
mod status;

use crate::app::{Ctx, Feature};
use crate::event::{Event, MediaState};
use crate::i18n::t;
use crate::settings::{self, Settings, TaskbarPosition};
use apps::{App, Pin, Win};
use bar::{Bar, Hit, Model, Shown};
use icons::Icons;
use preview::Preview;
use status::{Flyout, Status};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{IsZoomed, WM_HOTKEY};

pub use shellbar::restore_after_crash;

pub fn register(f: &mut Vec<Box<dyn Feature>>) {
    f.push(Box::new(Taskbar::default()));
    f.push(Box::new(status::BarStatus::default()));
}

const T_CLOCK: &str = "taskbar.clock";
const T_PREVIEW: &str = "taskbar.preview";
const T_PREVIEW_HIDE: &str = "taskbar.preview_hide";
const T_REHIDE: &str = "taskbar.rehide";
/// RegisterHotKey ids on the message window: Win+1..0.
const HK_WIN: i32 = 0x7A00;

#[derive(Default)]
pub struct Taskbar {
    on: bool,
    bars: Vec<Bar>,
    hooks: Option<apps::Hooks>,
    wins: Vec<Win>,
    apps: Vec<App>,
    order: Vec<String>,
    pins: Vec<Pin>,
    icons: Icons,
    status: Status,
    media: Option<MediaState>,
    /// (app key, seconds) of launch bounces.
    bounces: Vec<(String, f32)>,
    preview: Option<Preview>,
    /// (bar, app) the preview was opened for: that bar stays magnified around it while the preview is up.
    held: Option<(usize, usize)>,
    /// (bar, app) the pointer rests on.
    hover: Option<(usize, usize)>,
    hotkeys: Vec<i32>,
    shell_hidden: bool,
    fg: isize,
    /// Monitors the bars were built for (rebuilt when displays change).
    monitors: Vec<(isize, RECT)>,
    start: Option<start::StartMenu>,
    /// Frames are running for us (asked once with `request_frame`, kept by `tick`).
    ticking: bool,
    /// A game is in front: bar backdrops stay paused.
    game: bool,
}

fn wanted(s: &Settings) -> bool {
    s.taskbar.enabled && !s.runtime.safe_mode
}

fn monitors() -> Vec<(isize, RECT, bool)> {
    unsafe extern "system" fn cb(m: HMONITOR, _: HDC, r: *mut RECT, lp: LPARAM) -> windows::core::BOOL {
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let primary = unsafe { GetMonitorInfoW(m, &mut mi) }.as_bool() && mi.dwFlags & 1 != 0;
        unsafe { (*(lp.0 as *mut Vec<(isize, RECT, bool)>)).push((m.0 as isize, *r, primary)) };
        TRUE
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// The apps a bar on `monitor` shows: pins always, running apps only with a window there.
fn bar_apps(apps: &[App], wins: &[Win], monitor: isize, per_screen: bool) -> Vec<App> {
    if !per_screen {
        return apps.to_vec();
    }
    apps.iter()
        .filter_map(|a| {
            let ws: Vec<usize> = a.wins.iter().copied().filter(|&i| wins[i].monitor == monitor).collect();
            (a.pin.is_some() || !ws.is_empty()).then(|| App { wins: ws, ..a.clone() })
        })
        .collect()
}

impl Taskbar {
    /// Brings everything in line with the settings (idempotent).
    fn apply(&mut self, ctx: &mut Ctx) {
        let want = wanted(ctx.settings());
        if want && !self.on {
            self.start(ctx);
        } else if !want && self.on {
            self.stop(ctx);
            return;
        }
        if !self.on {
            return;
        }
        let s = ctx.settings().clone();
        if s.taskbar.hide_windows_taskbar != self.shell_hidden {
            self.shell_hidden = s.taskbar.hide_windows_taskbar;
            if self.shell_hidden { shellbar::hide() } else { shellbar::restore() }
        }
        apps::follow_moves(s.taskbar.hide_over_maximized || (s.taskbar.per_screen_apps && s.taskbar.every_screen));
        self.sync_hotkeys(ctx);
        self.pins = s.taskbar.pinned.iter().map(|p| Pin::resolve(p)).collect();
        self.build_bars(ctx);
        self.rescan(ctx);
    }

    fn start(&mut self, ctx: &mut Ctx) {
        self.on = true;
        crate::log_info!("taskbar: on");
        if ctx.settings().taskbar.pinned.is_empty() {
            // First start: begin with the user's Windows taskbar pins.
            let pins = apps::windows_pins();
            if !pins.is_empty() {
                ctx.update_settings("taskbar.pinned", |s| s.taskbar.pinned = pins);
            }
        }
        self.hooks = Some(apps::Hooks::start(ctx.sender.clone()));
        self.status.start(ctx, T_CLOCK);
    }

    fn stop(&mut self, ctx: &mut Ctx) {
        self.on = false;
        crate::log_info!("taskbar: off");
        self.bars.clear();
        self.monitors.clear();
        self.preview = None;
        self.start = None;
        self.hooks = None;
        self.status.stop(ctx);
        for t in [T_PREVIEW, T_PREVIEW_HIDE, T_REHIDE] {
            ctx.timers.kill(t);
        }
        self.unregister_hotkeys(ctx);
        if self.shell_hidden {
            shellbar::restore();
            self.shell_hidden = false;
        }
        self.wins.clear();
        self.apps.clear();
        self.icons.clear();
        crate::app::schedule_trim(ctx, 2000);
    }

    fn unregister_hotkeys(&mut self, ctx: &Ctx) {
        for id in self.hotkeys.drain(..) {
            unsafe {
                let _ = UnregisterHotKey(Some(ctx.hwnd), id);
            }
        }
    }

    fn sync_hotkeys(&mut self, ctx: &Ctx) {
        self.unregister_hotkeys(ctx);
        let s = &ctx.settings().taskbar;
        let mut want: Vec<(i32, HOT_KEY_MODIFIERS, u32)> = Vec::new();
        if s.win_number {
            want.extend((0..10).map(|i| (HK_WIN + i, MOD_WIN | MOD_NOREPEAT, if i == 9 { b'0' } else { b'1' + i as u8 } as u32)));
        }
        for (id, m, vk) in want {
            match unsafe { RegisterHotKey(Some(ctx.hwnd), id, m, vk) } {
                Ok(()) => self.hotkeys.push(id),
                Err(e) => crate::log_warn!("taskbar: hotkey {id:#x} not available ({e})"),
            }
        }
    }

    fn build_bars(&mut self, ctx: &mut Ctx) {
        self.bars.clear();
        self.preview = None;
        let s = ctx.settings().clone();
        let mons = monitors();
        self.monitors = mons.iter().map(|m| (m.0, m.1)).collect();
        for (h, _, primary) in mons {
            if !(s.taskbar.every_screen || primary) {
                continue;
            }
            match Bar::new(&ctx.gpu, h, &s) {
                Ok(mut b) => {
                    b.set_paused(self.game);
                    self.bars.push(b)
                }
                Err(e) => crate::log_warn!("taskbar: bar window: {e}"),
            }
        }
        let m = bar::metrics(&s);
        let reserve = !s.taskbar.hide_over_maximized && !(s.taskbar.autohide_when_side && s.taskbar.position != TaskbarPosition::Bottom);
        for b in &mut self.bars {
            b.reserve(reserve, &m);
        }
    }

    /// Re-reads windows and redraws (after clicks, pin changes, settings).
    fn rescan(&mut self, ctx: &mut Ctx) {
        self.scan(ctx, true);
    }

    /// Re-reads windows; redraws only when `force` or something the bars show changed (window events are
    /// frequent: title spinners, drags).
    fn scan(&mut self, ctx: &mut Ctx, force: bool) {
        if !self.on {
            return;
        }
        let (before, titles) = (self.view(), self.wins.clone());
        if apps::take_pending() && self.shell_hidden {
            shellbar::hide();
        }
        let now: Vec<(isize, RECT)> = monitors().into_iter().map(|m| (m.0, m.1)).collect();
        let rebuilt = now != self.monitors;
        if rebuilt {
            crate::log_info!("taskbar: displays changed");
            self.build_bars(ctx);
        }
        self.wins = apps::scan();
        self.fg = apps::foreground();
        self.apps = apps::group(&self.pins, &self.wins, &mut self.order);
        // A launched app that shows a window stops bouncing.
        let apps = &self.apps;
        self.bounces.retain(|(k, _)| !apps.iter().any(|a| &a.key == k && !a.wins.is_empty()));
        let s = ctx.settings().clone();
        let per = s.taskbar.per_screen_apps && s.taskbar.every_screen && self.bars.len() > 1;
        let fg = crate::island::fullscreen::foreground(&Default::default());
        let side_hide = s.taskbar.autohide_when_side && s.taskbar.position != TaskbarPosition::Bottom;
        for b in &mut self.bars {
            b.apps = bar_apps(&self.apps, &self.wins, b.monitor, per);
            let on_this = fg.as_ref().filter(|f| unsafe { MonitorFromWindow(f.hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize == b.monitor);
            let full = on_this.is_some_and(|f| crate::island::fullscreen::covers(f, HMONITOR(b.monitor as _), b.mon));
            let maxed = on_this.is_some_and(|f| unsafe { IsZoomed(f.hwnd) }.as_bool());
            let strip = (s.taskbar.hide_over_maximized && maxed) || side_hide;
            b.shown = if full {
                Shown::Gone
            } else if strip && b.pointer.is_none() && !self.preview.as_ref().is_some_and(|p| p.inside) {
                Shown::Strip
            } else {
                Shown::Shown
            };
        }
        if !(force || rebuilt) && before == self.view() {
            // The bars look the same; only an open preview shows titles.
            if titles != self.wins {
                self.refresh_preview(ctx);
            }
            return;
        }
        self.refresh_preview(ctx);
        self.render(ctx);
    }

    /// What the bars draw from the window list (titles are not drawn on the bar).
    fn view(&self) -> (Vec<isize>, isize, Vec<(Vec<App>, Shown)>) {
        (self.wins.iter().map(|w| w.hwnd).collect(), self.fg, self.bars.iter().map(|b| (b.apps.clone(), b.shown)).collect())
    }

    /// Re-aims magnification and draws every bar; starts frames when springs or the region still move.
    fn render(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings().clone();
        let m = bar::metrics(&s);
        let still = crate::gfx::anim::reduce_motion(&s);
        let preview = self.preview.as_ref().is_some_and(|p| p.visible());
        let model = Model { wins: &self.wins, fg: self.fg, status: &self.status, media: self.media.as_ref(), bounces: &self.bounces, settings: &s, preview };
        let held = self.held.filter(|_| preview);
        let mut lost = false;
        for (bi, b) in self.bars.iter_mut().enumerate() {
            b.aim(&ctx.gpu, &m, &model, held.filter(|h| h.0 == bi).map(|h| h.1));
            if still {
                b.dock.snap();
            }
            if let Err(e) = b.render(&ctx.gpu, &mut self.icons, &m, &model) {
                lost |= crate::gfx::is_device_lost(&e);
                crate::log_warn!("taskbar: draw: {e}");
            }
        }
        if lost {
            ctx.device_lost();
        }
        if self.bars.iter().any(|b| !b.dock.settled() || b.region_pending()) {
            self.animate(ctx);
        }
    }

    /// Starts frames (once) for springs and bounces.
    fn animate(&mut self, ctx: &mut Ctx) {
        if !self.ticking {
            self.ticking = true;
            ctx.request_frame();
        }
    }

    fn palette(&self, ctx: &Ctx) -> crate::gfx::material::Palette {
        crate::gfx::material::make(ctx.settings()).palette()
    }

    // ---- previews --------------------------------------------------------------------------------------

    fn show_preview(&mut self, ctx: &mut Ctx, bi: usize, ai: usize) {
        if !ctx.settings().taskbar.previews {
            return;
        }
        let Some(b) = self.bars.get(bi) else { return };
        let Some(app) = b.apps.get(ai) else { return };
        let Some(anchor) = b.screen_rect(Hit::App(ai)) else { return };
        let wins: Vec<(isize, String)> = app.wins.iter().filter_map(|&i| self.wins.get(i)).map(|w| (w.hwnd, w.title.clone())).collect();
        let (key, mon, edge) = (app.key.clone(), b.mon, b.geo.edge);
        self.held = Some((bi, ai));
        if self.preview.is_none() {
            self.preview = Preview::new(&ctx.gpu).inspect_err(|e| crate::log_warn!("taskbar: preview: {e}")).ok();
        }
        let pal = self.palette(ctx);
        if let Some(p) = &mut self.preview
            && let Err(e) = p.show(&ctx.gpu, pal, &key, wins, anchor, mon, edge)
        {
            crate::log_warn!("taskbar: preview: {e}");
        }
    }

    /// Hides the preview; the bar it held magnified springs back.
    fn hide_preview(&mut self, ctx: &mut Ctx) {
        if let Some(p) = &mut self.preview {
            let was = p.visible();
            p.hide();
            if was {
                self.animate(ctx);
            }
        }
    }

    /// Windows changed while a preview is up: show the app's current windows (or close it).
    fn refresh_preview(&mut self, ctx: &mut Ctx) {
        let Some(key) = self.preview.as_ref().filter(|p| p.visible()).map(|p| p.key.clone()) else { return };
        let found = self.bars.iter().enumerate().find_map(|(bi, b)| b.apps.iter().position(|a| a.key == key).map(|ai| (bi, ai)));
        match found {
            Some((bi, ai)) if !self.bars[bi].apps[ai].wins.is_empty() => self.show_preview(ctx, bi, ai),
            _ => self.hide_preview(ctx),
        }
    }

    // ---- clicks ----------------------------------------------------------------------------------------

    fn launch(&mut self, ctx: &mut Ctx, app: &App) {
        apps::launch(&app.launch);
        if !self.bounces.iter().any(|b| b.0 == app.key) && !crate::gfx::anim::reduce_motion(ctx.settings()) {
            self.bounces.push((app.key.clone(), 0.0));
            self.animate(ctx);
        }
    }

    /// Click on an app button (also Win+number with `bar` = None: the main list).
    fn click_app(&mut self, ctx: &mut Ctx, bar: Option<usize>, ai: usize) {
        let app = match bar {
            Some(bi) => self.bars.get(bi).and_then(|b| b.apps.get(ai)).cloned(),
            None => self.apps.get(ai).cloned(),
        };
        let Some(app) = app else { return };
        let hw: Vec<isize> = app.wins.iter().filter_map(|&i| self.wins.get(i)).map(|w| w.hwnd).collect();
        match hw.as_slice() {
            [] => self.launch(ctx, &app),
            [one] if *one == self.fg => apps::minimize(HWND(*one as _)),
            [one] => apps::activate(HWND(*one as _)),
            many => match (bar, many.iter().position(|&h| h == self.fg)) {
                // The app is in front: cycle through its windows.
                (_, Some(i)) => apps::activate(HWND(many[(i + 1) % many.len()] as _)),
                (Some(bi), None) if ctx.settings().taskbar.previews => {
                    ctx.timers.kill(T_PREVIEW);
                    self.show_preview(ctx, bi, ai);
                }
                _ => apps::activate(HWND(many[0] as _)),
            },
        }
    }

    fn app_menu(&mut self, ctx: &mut Ctx, bi: usize, ai: usize) {
        let Some(app) = self.bars.get(bi).and_then(|b| b.apps.get(ai)).cloned() else { return };
        self.hide_preview(ctx);
        let n = app.wins.len();
        let mut items = vec![(2, t("tb.new_window")), (1, t(if app.pin.is_some() { "tb.unpin" } else { "tb.pin" }))];
        if n > 0 {
            items.push((0, ""));
            items.push((3, t(if n > 1 { "tb.close_all" } else { "tb.close" })));
        }
        match crate::shell::popup_menu(ctx.hwnd, &items) {
            1 => self.toggle_pin(ctx, &app),
            2 => self.launch(ctx, &app),
            3 => {
                for &i in &app.wins {
                    if let Some(w) = self.wins.get(i) {
                        apps::close(w.h());
                    }
                }
            }
            _ => {}
        }
    }

    fn toggle_pin(&mut self, ctx: &mut Ctx, app: &App) {
        match &app.pin {
            Some(p) => {
                let p = p.clone();
                ctx.update_settings("taskbar.pinned", |s| s.taskbar.pinned.retain(|x| *x != p));
            }
            None => {
                let id = app.launch.clone();
                ctx.update_settings("taskbar.pinned", |s| {
                    if !s.taskbar.pinned.contains(&id) {
                        s.taskbar.pinned.push(id)
                    }
                });
            }
        }
    }

    fn click(&mut self, ctx: &mut Ctx, bi: usize, h: Hit) {
        match h {
            Hit::Start => self.toggle_start(ctx, bi),
            Hit::App(i) => self.click_app(ctx, Some(bi), i),
            Hit::Art => ctx.island.open_tab("music"),
            Hit::PlayPause => crate::services::media::control(crate::services::media::Cmd::PlayPause),
            Hit::Net => status::open(Flyout::Network),
            Hit::Volume => status::open(Flyout::Quick),
            Hit::Tray => status::open_overflow(),
            Hit::Clock | Hit::Bell => status::open(Flyout::Notifications),
            Hit::Pad | Hit::Divider => {}
        }
    }

    fn toggle_start(&mut self, ctx: &mut Ctx, bi: usize) {
        if !ctx.settings().taskbar.start_menu {
            status::windows_start();
            return;
        }
        if self.start.as_ref().is_some_and(|s| s.visible()) {
            self.start = None;
            crate::app::schedule_trim(ctx, 3000);
            return;
        }
        let Some(b) = self.bars.get(bi) else { return };
        let Some(anchor) = b.screen_rect(Hit::Start) else { return };
        let (mon, edge) = (b.mon, b.geo.edge);
        let pal = self.palette(ctx);
        match start::StartMenu::open(&ctx.gpu, pal, anchor, mon, edge, &self.pins) {
            Ok(mut s) => {
                let _ = s.draw(&ctx.gpu, &mut self.icons);
                self.start = Some(s);
            }
            Err(e) => crate::log_warn!("taskbar: start menu: {e}"),
        }
    }

    fn start_act(&mut self, ctx: &mut Ctx, a: start::Act) {
        match a {
            start::Act::Launch(id) => {
                self.start = None;
                apps::launch(&id);
                crate::app::schedule_trim(ctx, 3000);
            }
            start::Act::TogglePin(id) => {
                let pinned = ctx.settings().taskbar.pinned.contains(&id);
                ctx.update_settings("taskbar.pinned", |s| {
                    if pinned {
                        s.taskbar.pinned.retain(|x| *x != id);
                    } else {
                        s.taskbar.pinned.push(id);
                    }
                });
            }
            start::Act::Close => {
                self.start = None;
                crate::app::schedule_trim(ctx, 3000);
            }
        }
    }

    // ---- input -----------------------------------------------------------------------------------------

    fn bar_input(&mut self, ctx: &mut Ctx, bi: usize, input: crate::window::Input) {
        use crate::window::Input;
        let Some(b) = self.bars.get_mut(bi) else { return };
        match input {
            Input::Move(x, y) => {
                let p = b.local(x, y);
                if !b.over(p.0, p.1) {
                    // Above the body (the room kept for magnified icons and the tooltip): off the bar.
                    if b.pointer.is_some() {
                        self.pointer_left(ctx, bi);
                    }
                    return;
                }
                let first = b.pointer.is_none();
                b.pointer = Some(p);
                ctx.timers.kill(T_REHIDE);
                let hit = b.hit(p.0, p.1);
                let reveal = b.shown == Shown::Strip;
                if reveal {
                    b.shown = Shown::Shown;
                }
                let hover = match hit {
                    Some(Hit::App(i)) if !b.apps[i].wins.is_empty() => Some((bi, i)),
                    _ => None,
                };
                if hover != self.hover {
                    self.hover = hover;
                    match hover {
                        Some((bi, ai)) if self.preview.as_ref().is_some_and(|p| p.visible()) => {
                            ctx.timers.kill(T_PREVIEW_HIDE);
                            self.show_preview(ctx, bi, ai)
                        }
                        Some(_) => ctx.timers.set(T_PREVIEW, 450, false),
                        None => {
                            ctx.timers.kill(T_PREVIEW);
                            ctx.timers.set(T_PREVIEW_HIDE, 300, false);
                        }
                    }
                }
                // One frame re-aims the springs (and redraws hover); frames continue only while they move.
                self.animate(ctx);
                if reveal || first {
                    self.render(ctx);
                }
            }
            Input::Leave => self.pointer_left(ctx, bi),
            Input::Up(x, y) => {
                let p = b.local(x, y);
                if let Some(h) = b.hit(p.0, p.1) {
                    self.click(ctx, bi, h);
                }
            }
            Input::RUp(x, y) => {
                let p = b.local(x, y);
                match b.hit(p.0, p.1) {
                    Some(Hit::App(i)) => self.app_menu(ctx, bi, i),
                    Some(_) | None => {
                        if crate::shell::popup_menu(ctx.hwnd, &[(1, t("tb.settings"))]) == 1 {
                            ctx.emit(Event::Action(crate::event::Action::OpenSettings));
                        }
                    }
                }
            }
            Input::Wheel(d) => {
                let p = b.pointer.unwrap_or_default();
                if b.hit(p.0, p.1) == Some(Hit::Volume) {
                    crate::services::audio::send(crate::services::audio::Cmd::Adjust(d as f32 / 120.0 * 0.02));
                }
            }
            Input::App(bar::WM_APPBAR, n, _) if n == windows::Win32::UI::Shell::ABN_POSCHANGED as usize => {
                let s = ctx.settings().clone();
                let m = bar::metrics(&s);
                let reserve = !s.taskbar.hide_over_maximized;
                b.reserve(reserve, &m);
            }
            Input::App(bar::WM_APPBAR, ..) => self.rescan(ctx),
            Input::Dpi => {
                self.build_bars(ctx);
                self.rescan(ctx);
            }
            _ => {}
        }
    }

    /// The pointer left bar `bi` (or moved above its body): everything springs back.
    fn pointer_left(&mut self, ctx: &mut Ctx, bi: usize) {
        if let Some(b) = self.bars.get_mut(bi) {
            b.pointer = None;
        }
        self.hover = None;
        ctx.timers.kill(T_PREVIEW);
        ctx.timers.set(T_PREVIEW_HIDE, 300, false);
        ctx.timers.set(T_REHIDE, 700, false);
        self.animate(ctx);
    }

    fn hotkey(&mut self, ctx: &mut Ctx, id: i32) {
        if (HK_WIN..HK_WIN + 10).contains(&id) {
            self.rescan(ctx);
            self.click_app(ctx, None, (id - HK_WIN) as usize);
        }
    }
}

impl Feature for Taskbar {
    fn id(&self) -> &'static str {
        "taskbar"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        // A previous run (or its watchdog) may have left Windows' taskbar hidden.
        shellbar::restore_after_crash();
        self.apply(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if matches!(ev, Event::ShellRestarted { .. }) && !self.shell_hidden {
            // A restore that found no Explorer kept its marker; finish it now.
            shellbar::restore_after_crash();
        }
        if self.status.on_event(ctx, ev) {
            self.render(ctx);
        }
        match ev {
            Event::SettingsChanged(p) => {
                if settings::touched(p, "taskbar.pinned") && self.on {
                    self.pins = ctx.settings().taskbar.pinned.iter().map(|p| Pin::resolve(p)).collect();
                    self.rescan(ctx);
                }
                let other = p.iter().any(|x| x != "taskbar.pinned" && settings::touched(std::slice::from_ref(x), "taskbar"));
                // The island's capture options decide whether the Glass backdrop may run (live_allowed).
                let look = ["appearance", "island.glass_in_captures", "island.hide_from_captures"].iter().any(|k| settings::touched(p, k));
                if other || (self.on && look) {
                    self.apply(ctx);
                }
            }
            Event::Media(m) => {
                let had = self.media.is_some();
                self.media = m.clone();
                if self.on && (had || self.media.is_some()) {
                    self.render(ctx);
                }
            }
            Event::GameFullscreen(on, _) => {
                self.game = *on;
                for b in &mut self.bars {
                    b.set_paused(*on);
                }
            }
            _ if !self.on => {}
            Event::Custom(apps::CHANGED, _) => self.scan(ctx, false),
            Event::Window(w) if w.owner == bar::OWNER => {
                if let Some(bi) = self.bars.iter().position(|b| w.is(b.win.hwnd)) {
                    self.bar_input(ctx, bi, w.input);
                }
            }
            Event::Window(w) if w.owner == preview::OWNER => {
                let Some(p) = &mut self.preview else { return };
                let (redraw, act) = p.input(w.input);
                if p.inside {
                    ctx.timers.kill(T_PREVIEW_HIDE);
                } else if matches!(w.input, crate::window::Input::Leave) {
                    ctx.timers.set(T_PREVIEW_HIDE, 300, false);
                }
                if redraw {
                    let pal = self.palette(ctx);
                    if let Some(p) = &mut self.preview {
                        let _ = p.draw(&ctx.gpu, pal);
                    }
                }
                match act {
                    Some(preview::Act::Activate(h)) => {
                        self.hide_preview(ctx);
                        apps::activate(HWND(h as _));
                    }
                    Some(preview::Act::Close(h)) => apps::close(HWND(h as _)),
                    None => {}
                }
            }
            Event::Window(w) if w.owner == start::OWNER => {
                let Some(s) = &mut self.start else { return };
                let (redraw, act) = s.input(w.input);
                if redraw && let Some(s) = &mut self.start {
                    let _ = s.draw(&ctx.gpu, &mut self.icons);
                }
                if let Some(a) = act {
                    self.start_act(ctx, a);
                }
            }
            Event::Timer(T_PREVIEW) => {
                if let Some((bi, ai)) = self.hover {
                    self.show_preview(ctx, bi, ai);
                    // The name tooltip gives way to the preview.
                    self.render(ctx);
                }
            }
            Event::Timer(T_PREVIEW_HIDE) => {
                if self.hover.is_none() && !self.preview.as_ref().is_some_and(|p| p.inside) {
                    self.hide_preview(ctx);
                    ctx.timers.set(T_REHIDE, 400, false);
                }
            }
            Event::Timer(T_REHIDE) => self.rescan(ctx),
            Event::WinMsg { msg: WM_HOTKEY, wparam, .. } if self.hotkeys.contains(&(*wparam as i32)) => self.hotkey(ctx, *wparam as i32),
            Event::ShellRestarted { .. } => {
                if self.shell_hidden {
                    shellbar::hide();
                }
                self.build_bars(ctx);
                self.rescan(ctx);
            }
            Event::GpuReset => {
                for b in &mut self.bars {
                    let _ = b.rebuild(&ctx.gpu);
                }
                if let Some(p) = &mut self.preview {
                    let _ = p.rebuild(&ctx.gpu);
                }
                self.start = None;
                self.render(ctx);
            }
            _ => {}
        }
    }

    fn tick(&mut self, ctx: &mut Ctx, dt: f32) -> bool {
        if !self.on || !self.ticking {
            return false;
        }
        let mut more = false;
        for b in &mut self.bars {
            more |= b.dock.step(dt);
            more |= b.material_animating();
        }
        for (_, t) in &mut self.bounces {
            *t += dt;
        }
        self.bounces.retain(|(_, t)| *t < dock::BOUNCE_SECS);
        more |= !self.bounces.is_empty();
        // Rendering re-aims at the pointer; a still pointer over settled icons draws no more frames.
        self.render(ctx);
        self.ticking = more || self.bars.iter().any(|b| !b.dock.settled() || b.region_pending());
        self.ticking
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        if self.on {
            self.stop(ctx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(key: &str, hwnd: isize, monitor: isize) -> Win {
        Win { hwnd, title: String::new(), key: key.into(), id: key.into(), exe: String::new(), monitor }
    }

    #[test]
    fn per_screen_apps_keep_pins() {
        let wins = vec![win("a", 1, 10), win("b", 2, 20), win("a", 3, 20)];
        let apps = vec![
            App { key: "p".into(), pin: Some("p".into()), launch: "p".into(), name: String::new(), icon: String::new(), wins: vec![] },
            App { key: "a".into(), pin: None, launch: "a".into(), name: String::new(), icon: String::new(), wins: vec![0, 2] },
            App { key: "b".into(), pin: None, launch: "b".into(), name: String::new(), icon: String::new(), wins: vec![1] },
        ];
        let m10 = bar_apps(&apps, &wins, 10, true);
        assert_eq!(m10.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["p", "a"]);
        assert_eq!(m10[1].wins, [0]);
        let m20 = bar_apps(&apps, &wins, 20, true);
        assert_eq!(m20.iter().map(|a| a.key.as_str()).collect::<Vec<_>>(), ["p", "a", "b"]);
        assert_eq!(bar_apps(&apps, &wins, 10, false).len(), 3);
    }

    #[test]
    fn off_in_safe_mode() {
        let mut s = Settings::default();
        assert!(!wanted(&s), "off by default");
        s.taskbar.enabled = true;
        assert!(wanted(&s));
        s.runtime.safe_mode = true;
        assert!(!wanted(&s));
    }
}
