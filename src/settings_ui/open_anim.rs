//! The settings window grows out of the island and shrinks back into it.
//!
//! Open: the window is created cloaked (`DWMWA_CLOAK`) on the island's monitor. A short-lived overlay window
//! (topmost, click-through, our own DComp surface on the shared GPU) draws a rounded rectangle that springs
//! from the island's rect to the window's visible frame, blending from the island colour to the page
//! background. When it has landed and WebView2 painted its first frame (a script injected into the page
//! reports it), the window is uncloaked under the overlay and the overlay fades out. Close plays it in
//! reverse: the overlay fades in over the window, the window is destroyed, the shape shrinks into the island
//! and fades. The WebView2 window itself is never resized per frame.
//!
//! No move (plain fade at the window's rect) with reduced motion, without an island to grow from (hidden,
//! fullscreen handle) or when the island is on another monitor. Safe mode: no cloak, no overlay at all.
//! Chromium stops drawing windows it thinks are hidden, a cloaked one included, so the settings WebView2 runs
//! with native occlusion tracking off ([`BROWSER_ARGS`]). A close before the reveal destroys the window still
//! cloaked and shrinks the shape from where it is.
//! Between phases and after the last one nothing runs (no timer, no frames); the overlay is released.

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event};
use crate::gfx::anim::{Spring, SpringCfg, reduce_motion, smoothstep};
use crate::gfx::{Color, Rect};
use crate::settings::Settings;
use crate::window::{Opts, Window};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAK, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, MonitorFromRect};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, IsIconic, IsWindow, IsWindowVisible};
use windows::core::BOOL;

/// `Event::Custom` from `open`: the settings window was just created cloaked (payload = HWND as integer).
pub(super) const OPENING: &str = "settings_ui.opening";
/// `Event::Custom` from the window procedure: the user asked to close the window.
pub(super) const CLOSING: &str = "settings_ui.closing";
/// The page's first frame is on screen (action sent by [`PAINT_JS`]).
const PAINTED: &str = "settings_ui.painted";
/// Uncloak anyway if the page never reports.
const T_REVEAL: &str = "settings_ui.reveal";
const REVEAL_MS: u32 = 1500;
const OWNER: &str = "settings_ui.open_anim";
/// Overlay fade in / out, seconds.
const FADE_IN: f32 = 0.10;
const FADE_OUT: f32 = 0.15;
/// WebView2 browser arguments for the settings window: keep drawing while the window is cloaked.
pub(super) const BROWSER_ARGS: &str = "--disable-features=CalculateNativeWinOcclusion";
/// Windows 11 window corner radius, DIPs.
const WIN_RADIUS: f32 = 8.0;

/// Runs in the page before its own scripts: after the first settings message has been rendered (two
/// animation frames later) it tells Rust once per document.
pub(super) const PAINT_JS: &str = r#"(() => {
  const w = window.chrome && window.chrome.webview;
  if (!w) return;
  const f = (e) => {
    if (!e.data || e.data.op !== "settings") return;
    w.removeEventListener("message", f);
    requestAnimationFrame(() => requestAnimationFrame(() => w.postMessage(JSON.stringify({ op: "action", name: "settings_ui.painted" }))));
  };
  w.addEventListener("message", f);
})();"#;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// The animator runs this session: the settings window is created cloaked and its close is deferred to us.
pub(super) fn active() -> bool {
    ACTIVE.get()
}

pub(super) fn cloak(h: HWND, on: bool) {
    let v = BOOL(on as i32);
    unsafe {
        let _ = DwmSetWindowAttribute(h, DWMWA_CLOAK, &v as *const _ as _, size_of::<BOOL>() as u32);
    }
}

/// Outer rect for a new settings window: 900 x 1000 DIPs (shorter on small screens), centred in the work
/// area of the island's monitor (`anchor`), else of the main monitor, at that monitor's DPI.
pub(super) fn initial_rect(anchor: Option<RECT>) -> RECT {
    unsafe {
        let mon = match anchor {
            Some(a) => MonitorFromRect(&a, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
        };
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        centred(mi.rcWork, dx)
    }
}

fn centred(work: RECT, dpi: u32) -> RECT {
    let k = dpi.max(96) as i32;
    let (ww, wh) = (work.right - work.left, work.bottom - work.top);
    let w = (900 * k / 96).min(ww);
    let h = (1000 * k / 96).min(wh - 80 * k / 96).max(480 * k / 96).min(wh);
    let (x, y) = (work.left + (ww - w) / 2, work.top + (wh - h) / 2);
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

/// The visible frame of a window (without the invisible resize borders).
fn frame(h: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32) }.ok()?;
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

fn same_monitor(a: RECT, b: RECT) -> bool {
    unsafe { MonitorFromRect(&a, MONITOR_DEFAULTTONEAREST) == MonitorFromRect(&b, MONITOR_DEFAULTTONEAREST) }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Opening: the shape springs to the window (or, without a move, fades in at it).
    Grow,
    /// Landed; waiting for the page's first frame. Nothing runs.
    Wait,
    /// The window is uncloaked under the overlay, which fades out.
    Reveal,
    /// Closing: the overlay fades in over the window.
    Cover,
    /// The window is gone; the shape springs back to the island.
    Shrink,
    /// Closing: the overlay fades out on the island.
    Fade,
}

#[derive(Debug, PartialEq)]
enum Effect {
    Uncloak,
    Destroy,
    Done,
}

/// The timeline, free of windows (unit-tested). `t`: 0 = island rect, 1 = settings rect.
struct Anim {
    phase: Phase,
    t: Spring,
    alpha: f32,
    clock: f32,
    moves: bool,
    painted: bool,
}

impl Anim {
    fn open(moves: bool) -> Self {
        let t = Spring::new(if moves { 0.0 } else { 1.0 }, 0.002);
        let mut a = Self { phase: Phase::Grow, t, alpha: if moves { 1.0 } else { 0.0 }, clock: 0.0, moves, painted: false };
        a.t.set(1.0);
        a
    }

    fn close(moves: bool) -> Self {
        Self { phase: Phase::Cover, t: Spring::new(1.0, 0.002), alpha: 0.0, clock: 0.0, moves, painted: true }
    }

    fn opening(&self) -> bool {
        matches!(self.phase, Phase::Grow | Phase::Wait | Phase::Reveal)
    }

    /// Not shown yet (the window is still cloaked).
    fn hidden(&self) -> bool {
        matches!(self.phase, Phase::Grow | Phase::Wait)
    }

    /// Closed before the reveal: go back from where the shape is now, without showing the window.
    fn abort_open(&mut self) {
        self.phase = if self.moves { Phase::Shrink } else { Phase::Fade };
        self.t.set(0.0);
        self.clock = 0.0;
    }

    /// Advances by `dt`; returns (keep animating, side effect to apply now).
    fn step(&mut self, dt: f32, cfg: SpringCfg) -> (bool, Option<Effect>) {
        match self.phase {
            Phase::Grow => {
                let moving = self.t.step(dt, cfg);
                self.alpha = (self.alpha + dt / FADE_IN).min(1.0);
                if moving || self.alpha < 1.0 {
                    return (true, None);
                }
                self.phase = Phase::Wait;
                self.step(0.0, cfg)
            }
            Phase::Wait if self.painted => {
                self.phase = Phase::Reveal;
                self.clock = 0.0;
                (true, Some(Effect::Uncloak))
            }
            Phase::Wait => (false, None),
            Phase::Reveal | Phase::Fade => {
                self.clock += dt;
                self.alpha = 1.0 - smoothstep(0.0, FADE_OUT, self.clock);
                if self.alpha > 0.0 { (true, None) } else { (false, Some(Effect::Done)) }
            }
            Phase::Cover => {
                self.alpha = (self.alpha + dt / FADE_IN).min(1.0);
                if self.alpha < 1.0 {
                    return (true, None);
                }
                self.phase = if self.moves { Phase::Shrink } else { Phase::Fade };
                self.t.set(0.0);
                self.clock = 0.0;
                (true, Some(Effect::Destroy))
            }
            Phase::Shrink => {
                if self.t.step(dt, cfg) {
                    return (true, None);
                }
                self.phase = Phase::Fade;
                (true, None)
            }
        }
    }
}

/// Lerp between two screen rects (px, as f32); `t` may overshoot a little (spring), sizes stay positive.
fn lerp_rect(a: RECT, b: RECT, t: f32) -> Rect {
    let l = |x: i32, y: i32| x as f32 + (y - x) as f32 * t;
    let (x0, y0, x1, y1) = (l(a.left, b.left), l(a.top, b.top), l(a.right, b.right), l(a.bottom, b.bottom));
    Rect::new(x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0))
}

/// The island's resting fill, from the material in use (tinted themes, glass, white...).
fn island_color(s: &Settings) -> Color {
    crate::gfx::material::make(s).fill()
}

/// The page base colour (`--base` in app.css), also under the glass look: its dark tint is close to it.
fn page_color() -> Color {
    Color::rgb(super::theme::base(crate::shell::apps_dark()))
}

struct Run {
    anim: Anim,
    win: Window,
    /// The settings window.
    target: HWND,
    island: RECT,
    window: RECT,
    from: Color,
    to: Color,
}

#[derive(Default)]
pub struct OpenAnim {
    run: Option<Run>,
}

impl OpenAnim {
    /// Starts a run between the island and `window`; false when the overlay cannot be made.
    fn start(&mut self, ctx: &mut Ctx, target: HWND, window: RECT, opening: bool) -> bool {
        self.stop(ctx);
        let s = ctx.settings();
        let island = ctx.island.anchor_rect().filter(|a| !reduce_motion(s) && same_monitor(*a, window));
        let moves = island.is_some();
        let island = island.unwrap_or(window);
        let (from, to) = (island_color(s), page_color());
        let area = RECT { left: island.left.min(window.left), top: island.top.min(window.top), right: island.right.max(window.right), bottom: island.bottom.max(window.bottom) };
        let win = Window::new(&ctx.gpu, Opts { owner: OWNER, topmost: true, click_through: true, parent: None }).and_then(|mut w| w.place(area).map(|_| w));
        let win = match win {
            Ok(w) => w,
            Err(e) => {
                crate::log_warn!("settings: open animation unavailable: {e}");
                return false;
            }
        };
        let anim = if opening { Anim::open(moves) } else { Anim::close(moves) };
        self.run = Some(Run { anim, win, target, island, window, from, to });
        ctx.request_frame();
        true
    }

    /// Ends the run at once, leaving the settings window in its final state (shown, or gone when closing).
    fn stop(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(T_REVEAL);
        let Some(r) = self.run.take() else { return };
        if r.anim.opening() {
            cloak(r.target, false);
        } else if r.anim.phase == Phase::Cover {
            unsafe {
                let _ = DestroyWindow(r.target);
            }
        }
        crate::app::schedule_trim(ctx, 5000);
    }

    fn draw(&mut self, ctx: &Ctx) -> windows::core::Result<()> {
        let Some(r) = self.run.as_mut() else { return Ok(()) };
        let k = r.win.scale();
        let origin = (r.island.left.min(r.window.left) as f32, r.island.top.min(r.window.top) as f32);
        let t = r.anim.t.value;
        let (u, px) = (t.clamp(0.0, 1.0), lerp_rect(r.island, r.window, t));
        let body = Rect::new((px.x - origin.0) / k, (px.y - origin.1) / k, px.w / k, px.h / k);
        // The pill's own roundness (half its height, capped like a card's corners) to the window's.
        let start = ((r.island.bottom - r.island.top).min(r.island.right - r.island.left) as f32 / k / 2.0).min(24.0);
        let radius = start + (WIN_RADIUS - start) * u;
        let color = r.from.lerp(r.to, u).alpha(r.anim.alpha);
        let pal = crate::gfx::material::dark_palette(ctx.settings(), Color::WHITE);
        r.win.draw(&ctx.gpu, pal, |c| c.fill_rrect(body, radius, color))
    }
}

impl Feature for OpenAnim {
    fn id(&self) -> &'static str {
        OWNER
    }

    fn init(&mut self, ctx: &mut Ctx) {
        ACTIVE.set(!ctx.settings().runtime.safe_mode);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom(OPENING, v) => {
                let h = HWND(v.as_i64().unwrap_or(0) as isize as _);
                let started = frame(h).is_some_and(|f| self.start(ctx, h, f, true));
                if started {
                    ctx.timers.set(T_REVEAL, REVEAL_MS, false);
                } else {
                    cloak(h, false);
                }
            }
            Event::Action(Action::Ipc(name, _)) if name == PAINTED => self.painted(ctx),
            Event::Timer(T_REVEAL) => self.painted(ctx),
            Event::Custom(CLOSING, _) => {
                if self.run.as_ref().is_some_and(|r| !r.anim.opening()) {
                    return; // already closing
                }
                if let Some(r) = self.run.as_mut().filter(|r| r.anim.hidden()) {
                    ctx.timers.kill(T_REVEAL);
                    r.anim.abort_open();
                    unsafe {
                        let _ = DestroyWindow(r.target);
                    }
                    ctx.request_frame();
                    return;
                }
                self.stop(ctx);
                let Some(h) = super::hwnd() else { return };
                let shown = unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() };
                let started = shown && frame(h).is_some_and(|f| self.start(ctx, h, f, false));
                if !started {
                    unsafe {
                        let _ = DestroyWindow(h);
                    }
                }
            }
            // The window went away under a run (shutdown, WebView2 failed): nothing left to reveal. A reopen may
            // already have started a run for a new window, so only a run whose window is gone ends.
            Event::Custom("settings_ui.closed", _) if self.run.as_ref().is_some_and(|r| (r.anim.opening() || r.anim.phase == Phase::Cover) && !unsafe { IsWindow(Some(r.target)) }.as_bool()) => {
                self.run = None;
                self.stop(ctx);
            }
            Event::GpuReset => self.stop(ctx),
            _ => {}
        }
    }

    fn tick(&mut self, ctx: &mut Ctx, dt: f32) -> bool {
        let Some(r) = self.run.as_mut() else { return false };
        let cfg = SpringCfg::ISLAND.tuned(ctx.settings());
        let before = r.anim.phase;
        let (more, effect) = r.anim.step(dt, cfg);
        // Waiting for the page draws nothing (the landed frame stays on screen).
        let draw = more || r.anim.phase != before;
        match effect {
            Some(Effect::Uncloak) => {
                ctx.timers.kill(T_REVEAL);
                cloak(r.target, false);
            }
            Some(Effect::Destroy) => unsafe {
                if IsWindow(Some(r.target)).as_bool() {
                    let _ = DestroyWindow(r.target);
                }
            },
            Some(Effect::Done) => {
                self.run = None;
                crate::app::schedule_trim(ctx, 5000);
                return false;
            }
            None => {}
        }
        if let Err(e) = if draw { self.draw(ctx) } else { Ok(()) } {
            if crate::gfx::is_device_lost(&e) {
                ctx.device_lost();
            }
            self.stop(ctx);
            return false;
        }
        more
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.run = None;
    }
}

impl OpenAnim {
    fn painted(&mut self, ctx: &mut Ctx) {
        if let Some(r) = self.run.as_mut().filter(|r| r.anim.opening()) {
            r.anim.painted = true;
            ctx.request_frame();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 60.0;
    const CFG: SpringCfg = SpringCfg::ISLAND;

    /// Steps until the timeline stops; returns the effects in order and the frames taken.
    fn run(a: &mut Anim) -> (Vec<Effect>, usize) {
        let (mut fx, mut n) = (vec![], 0);
        loop {
            let (more, e) = a.step(DT, CFG);
            fx.extend(e);
            n += 1;
            assert!(n < 600, "never stops");
            if !more {
                return (fx, n);
            }
        }
    }

    #[test]
    fn open_waits_for_paint_then_reveals() {
        let mut a = Anim::open(true);
        let (fx, n) = run(&mut a);
        assert!(fx.is_empty() && a.phase == Phase::Wait && a.t.value == 1.0 && a.alpha == 1.0);
        assert!((10..=30).contains(&n), "grow takes about 300 ms, took {n} frames");
        assert_eq!(a.step(DT, CFG), (false, None), "idle while waiting");
        a.painted = true;
        let (fx, _) = run(&mut a);
        assert_eq!(fx, [Effect::Uncloak, Effect::Done]);
        assert_eq!(a.alpha, 0.0);
    }

    #[test]
    fn early_paint_reveals_right_after_landing() {
        let mut a = Anim::open(true);
        a.painted = true;
        assert_eq!(run(&mut a).0, [Effect::Uncloak, Effect::Done]);
    }

    #[test]
    fn no_move_is_a_plain_fade() {
        let mut a = Anim::open(false);
        assert_eq!((a.t.value, a.alpha), (1.0, 0.0));
        a.step(DT, CFG);
        assert_eq!(a.t.value, 1.0, "never moves");
        assert!(a.alpha > 0.0 && a.alpha < 1.0, "fades in");
    }

    #[test]
    fn close_covers_destroys_then_shrinks() {
        let mut a = Anim::close(true);
        assert!(!a.opening());
        let (fx, _) = run(&mut a);
        assert_eq!(fx, [Effect::Destroy, Effect::Done]);
        assert_eq!(a.t.value, 0.0, "landed on the island");
        let mut b = Anim::close(false);
        let (fx, n) = run(&mut b);
        assert_eq!(fx, [Effect::Destroy, Effect::Done]);
        assert!(n < 20 && b.t.value == 1.0, "no move: fade in and out only");
    }

    #[test]
    fn close_before_reveal_goes_back_without_uncloaking() {
        let mut a = Anim::open(true);
        for _ in 0..5 {
            a.step(DT, CFG);
        }
        assert!(a.hidden());
        a.abort_open();
        assert!(!a.opening() && !a.hidden());
        let (fx, _) = run(&mut a);
        assert_eq!(fx, [Effect::Done], "never uncloaks or destroys again");
        assert_eq!(a.t.value, 0.0, "back on the island");
        let mut b = Anim::open(true);
        b.painted = true;
        run(&mut b);
        assert!(!b.hidden(), "after the reveal a close covers the window instead");
    }

    #[test]
    fn rect_lerp_and_placement() {
        let a = RECT { left: 0, top: 0, right: 100, bottom: 20 };
        let b = RECT { left: 100, top: 100, right: 300, bottom: 500 };
        assert_eq!(lerp_rect(a, b, 0.0), Rect::new(0.0, 0.0, 100.0, 20.0));
        assert_eq!(lerp_rect(a, b, 1.0), Rect::new(100.0, 100.0, 200.0, 400.0));
        assert!(lerp_rect(b, a, 1.5).w >= 1.0, "overshoot keeps a positive size");
        let work = RECT { left: 1920, top: 0, right: 1920 + 2560, bottom: 1400 };
        let r = centred(work, 144);
        assert_eq!((r.right - r.left, r.bottom - r.top), (1350, 1280), "1000 DIPs clamped to the work area minus 80");
        assert_eq!((r.left - work.left, work.right - r.right), (605, 605), "centred on its own monitor");
        let tiny = centred(RECT { left: 0, top: 0, right: 600, bottom: 400 }, 96);
        assert!(tiny.right <= 600 && tiny.bottom <= 400 && tiny.left >= 0 && tiny.top >= 0);
    }
}
