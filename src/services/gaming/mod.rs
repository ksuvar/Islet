//! Gaming: the gamer strip (FPS, CPU, GPU, RAM, network, clock) over fullscreen games, the ETW-backed game
//! classifier, reminders over games and the FPS counter's one-time permission.
//!
//! Anti-cheat rules (ARCHITECTURE.md) are followed to the letter: FPS comes from a passive ETW session in our
//! own process (`etw.rs`), the strip is our own click-through window (`strip.rs`), no game process is
//! opened beyond PROCESS_QUERY_LIMITED_INFORMATION, nothing is injected, hooked or captured.
//!
//! Performance budget: with no game in front and "show it everywhere" off, nothing of this runs: no window,
//! no timer, no ETW session, no PDH query. While the strip shows, one 1 s timer samples the stats.
//!
//! Reminders over games: while a game hides the island, a notice with an id starting with "reminder",
//! "timer" or "focus" shows in the strip for its duration (the island re-emits every `push_notice` as
//! `Event::Notice`).

mod classify;
mod etw;
mod fmt;
mod frames;
pub mod perm;
mod stats;
mod strip;

use crate::app::{self, Ctx, Feature, UiMsg};
use crate::event::{Action, Event, Notice};
use crate::gfx::{Canvas, material};
use crate::i18n::t;
use crate::island::fullscreen;
use crate::island::shape::PILL_H;
use crate::settings::{self, FullscreenGames, Settings, Shape, TimeFormat};
use fmt::Kind;
use strip::{Content, Item, Strip};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const TICK: &str = "gaming.tick";
const NOTICE_END: &str = "gaming.notice";

/// The fullscreen game in front.
struct Game {
    hwnd: isize,
    pid: u32,
    exe: String,
}

#[derive(Default)]
pub struct Gaming {
    game: Option<Game>,
    strip: Option<Strip>,
    sampler: Option<stats::Sampler>,
    /// A reminder shown over the game until `NOTICE_END`.
    notice: Option<Notice>,
}

fn any_item(s: &Settings) -> bool {
    let g = &s.gaming;
    g.fps || g.cpu || g.gpu || g.ram || g.network || g.upload || g.clock
}

/// Reminders and timers reach the player over a game.
fn over_game(n: &Notice) -> bool {
    ["reminder", "timer", "focus"].iter().any(|p| n.id.starts_with(p))
}

impl Gaming {
    /// The island is hidden on the strip's monitor (a game in front that the island makes way for).
    fn island_away(&self, ctx: &Ctx) -> bool {
        self.games_mode(ctx.settings()).is_some_and(|m| m != FullscreenGames::Keep) || ctx.island.is_hidden()
    }

    /// What the game in front gets, with its per-app rule applied; None without a game.
    fn games_mode(&self, s: &Settings) -> Option<FullscreenGames> {
        self.game.as_ref().map(|g| fullscreen::games_mode(s, fullscreen::rule(s, &g.exe)))
    }

    /// The readouts show (a game in front with "FPS strip", or "show it everywhere").
    fn stats_wanted(&self, s: &Settings) -> bool {
        let g = &s.gaming;
        g.gamer_overlay && any_item(s) && (self.games_mode(s) == Some(FullscreenGames::Strip) || g.overlay_everywhere)
    }

    /// The window shows: readouts, or a reminder over a game.
    fn wanted(&self, s: &Settings) -> bool {
        self.stats_wanted(s) || (self.notice.is_some() && self.game.is_some())
    }

    /// Creates or drops the strip (and everything that only runs while it shows) to match the settings.
    fn sync(&mut self, ctx: &mut Ctx) {
        let want = self.wanted(ctx.settings());
        if want && self.strip.is_none() {
            match Strip::new(&ctx.gpu, ctx.settings().island.hide_from_captures) {
                Ok(s) => self.strip = Some(s),
                Err(e) => {
                    crate::log_warn!("gaming: strip window failed: {e}");
                    return;
                }
            }
            self.sampler = Some(stats::Sampler::default());
            ctx.timers.set(TICK, 1000, true);
        } else if !want && self.strip.is_some() {
            self.strip = None;
            self.sampler = None;
            ctx.timers.kill(TICK);
            app::schedule_trim(ctx, 3000);
        }
        let fps = self.stats_wanted(ctx.settings()) && ctx.settings().gaming.fps;
        if etw::want(etw::FOR_STRIP, fps) == etw::State::Denied && fps && !ctx.settings().gaming.fps_permission_asked {
            ctx.update_settings("gaming.fps_permission_asked", |s| s.gaming.fps_permission_asked = true);
            self.say(ctx, '\u{E7BA}', "gaming.notice.permission_title", "gaming.notice.permission_body");
        }
        self.render(ctx);
    }

    /// A notice on the island and, while a game hides it, in the strip.
    fn say(&mut self, ctx: &mut Ctx, icon: char, title: &'static str, body: &'static str) {
        let n = Notice { id: "gaming.fps".into(), icon, title: t(title).into(), body: t(body).into(), ms: 6000, tab: None };
        ctx.island.push_notice(n.clone());
        if self.game.is_some() {
            self.show_notice(ctx, n);
        }
    }

    fn show_notice(&mut self, ctx: &mut Ctx, n: Notice) {
        let ms = if ctx.settings().accessibility.keep_notices_longer { n.ms.saturating_mul(2) } else { n.ms };
        ctx.timers.set(NOTICE_END, ms.max(1500), false);
        self.notice = Some(n);
        self.sync(ctx);
    }

    /// The process whose frames are counted: the game, else (strip shown everywhere) the foreground app.
    fn fps_pid(&self) -> u32 {
        if let Some(g) = &self.game {
            return g.pid;
        }
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
        if pid == std::process::id() { 0 } else { pid }
    }

    fn items(&mut self, s: &Settings) -> Vec<Item> {
        let g = &s.gaming;
        let want = stats::Want { cpu: g.cpu, gpu: g.gpu, ram: g.ram, net: g.network || g.upload };
        let st = self.sampler.as_mut().map(|x| x.sample(want)).unwrap_or_default();
        let unit = s.widgets.net_unit;
        let item = |kind, label: &'static str, value: String, min_chars, load| Item { kind, label, glyph: None, value, min_chars, load };
        let mut v = Vec::new();
        if g.fps {
            let pid = self.fps_pid();
            let f = if pid == 0 { None } else { etw::fps(pid) };
            v.push(item(Kind::Fps, t("gaming.fps"), fmt::fps(f), 3, None));
        }
        if g.cpu {
            let mut val = fmt::pct(st.cpu);
            if let Some(c) = st.temp {
                val = format!("{val} {}", fmt::temp(c, s.widgets.temp_unit));
            }
            let n = if st.temp.is_some() { 8 } else { 4 };
            v.push(item(Kind::Cpu, t("gaming.cpu"), val, n, st.cpu));
        }
        if g.gpu {
            v.push(item(Kind::Gpu, t("gaming.gpu"), fmt::pct(st.gpu), 4, st.gpu));
        }
        if g.ram {
            v.push(item(Kind::Ram, t("gaming.ram"), fmt::pct(st.ram), 4, st.ram));
        }
        if g.network {
            v.push(Item { glyph: Some('\u{E896}'), ..item(Kind::Down, "", fmt::rate(st.down, unit), 8, None) });
        }
        if g.upload {
            v.push(Item { glyph: Some('\u{E898}'), ..item(Kind::Up, "", fmt::rate(st.up, unit), 8, None) });
        }
        if g.clock {
            v.push(item(Kind::Clock, "", clock(s.widgets.time_format), 5, None));
        }
        v
    }

    /// Samples, lays out, places and draws the strip; presents only when something visible changed.
    fn render(&mut self, ctx: &mut Ctx) {
        if self.strip.is_none() {
            return;
        }
        let s = ctx.settings().clone();
        let away = self.island_away(ctx);
        // Shown everywhere, under a visible island: the open card goes over it, so step aside meanwhile.
        // shortcut: the card opening is noticed on the next 1 s tick; an island "card opened" event would make it instant.
        let step_aside = !away && ctx.island.is_open();
        let (mon, k) = self.monitor();
        let mon_w = (mon.right - mon.left) as f32 / k;
        let content = match &self.notice {
            Some(n) if self.game.is_some() => Content::Notice(if n.icon == '\0' { '\u{E823}' } else { n.icon }, n.title.clone(), n.body.clone()),
            _ => Content::Stats(self.items(&s), s.gaming.usage_bars),
        };
        let gpu = ctx.gpu.clone();
        let pal = material::dark_palette(&s, material::accent(&s));
        let c = Canvas::new(&gpu, pal, 0.0);
        let l = strip::layout(&c, content, (mon_w * 0.5).max(160.0));
        let top = if away {
            4.0
        } else {
            let gap = if s.appearance.shape == Shape::Notch { 0.0 } else { s.appearance.top_gap };
            gap + PILL_H * s.appearance.size / 100.0 + 6.0
        };
        let (w_px, h_px) = ((l.w * k).ceil() as i32, (strip::H * k).ceil() as i32);
        let x = mon.left + (mon.right - mon.left - w_px) / 2;
        let y = mon.top + (top * k).round() as i32;
        let rect = RECT { left: x, top: y, right: x + w_px, bottom: y + h_px };
        let Some(st) = self.strip.as_mut() else { return };
        if l.w <= 0.0 || step_aside {
            if !st.hidden {
                st.win.hide();
                st.hidden = true;
                st.drawn.clear();
            }
            return;
        }
        let key = format!("{rect:?}{:?}{}", s.gaming.strip_background, l.key());
        if key == st.drawn && !st.hidden {
            return;
        }
        if rect != st.rect || st.hidden {
            if let Err(e) = st.win.place(rect) {
                crate::log_warn!("gaming: strip place failed: {e}");
                return;
            }
            st.rect = rect;
            st.hidden = false;
        }
        let bg = s.gaming.strip_background;
        match st.win.draw(&gpu, pal, |c| strip::draw(c, &l, bg)) {
            Ok(()) => st.drawn = key,
            Err(e) if crate::gfx::is_device_lost(&e) => ctx.device_lost(),
            Err(e) => crate::log_warn!("gaming: strip draw failed: {e}"),
        }
    }

    /// The strip's monitor (the game's, else the main one) and its px per DIP.
    fn monitor(&self) -> (RECT, f32) {
        unsafe {
            let m = match &self.game {
                Some(g) => MonitorFromWindow(HWND(g.hwnd as _), MONITOR_DEFAULTTOPRIMARY),
                None => MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY),
            };
            let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(m, &mut mi);
            let (mut dx, mut dy) = (96, 96);
            let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            (mi.rcMonitor, dx.max(96) as f32 / 96.0)
        }
    }

    fn sync_classifier(&self, s: &Settings) {
        if classify::set_every_fullscreen(s.gaming.gamer_overlay && s.gaming.overlay_every_fullscreen) {
            // The island already decided with the old answer: ask it again.
            app::post(UiMsg::Shell);
        }
    }
}

fn clock(f: TimeFormat) -> String {
    use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let now = unsafe { GetLocalTime() };
    match f {
        TimeFormat::Twelve => fmt::clock(now.wHour, now.wMinute, true),
        TimeFormat::TwentyFour => fmt::clock(now.wHour, now.wMinute, false),
        TimeFormat::System => {
            let mut buf = [0u16; 64];
            let n = unsafe { GetTimeFormatEx(windows::core::PCWSTR::null(), TIME_NOSECONDS, None, windows::core::PCWSTR::null(), Some(&mut buf)) };
            if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { fmt::clock(now.wHour, now.wMinute, false) }
        }
    }
}

impl Feature for Gaming {
    fn id(&self) -> &'static str {
        "gaming"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        classify::install();
        classify::set_every_fullscreen(ctx.settings().gaming.gamer_overlay && ctx.settings().gaming.overlay_every_fullscreen);
        // The island's first mode check ran before this classifier existed.
        app::post(UiMsg::Shell);
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::GameFullscreen(true, exe) => {
                let hwnd = unsafe { GetForegroundWindow() };
                let mut pid = 0;
                unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
                self.game = Some(Game { hwnd: hwnd.0 as isize, pid, exe: exe.clone() });
                self.sync(ctx);
            }
            Event::GameFullscreen(false, _) => {
                self.game = None;
                self.notice = None;
                ctx.timers.kill(NOTICE_END);
                self.sync(ctx);
            }
            Event::Timer(TICK) => self.render(ctx),
            Event::Timer(NOTICE_END) => {
                self.notice = None;
                self.sync(ctx);
            }
            Event::Notice(n) if self.game.is_some() && over_game(n) => self.show_notice(ctx, n.clone()),
            Event::SettingsChanged(paths) => {
                let any = |k: &str| settings::touched(paths, k);
                if any("gaming") || any("island") || any("widgets") || any("appearance") || any("accessibility") {
                    self.sync_classifier(ctx.settings());
                    if any("island.hide_from_captures") && self.strip.take().is_some() {
                        // Dropped with everything that runs for it; sync re-creates it with the new capture affinity.
                        self.sampler = None;
                        ctx.timers.kill(TICK);
                    }
                    if let Some(s) = &mut self.strip {
                        s.drawn.clear();
                    }
                    self.sync(ctx);
                }
            }
            Event::Action(Action::Ipc(name, _)) if name == "gaming.allow_fps" => {
                if perm::allowed() {
                    self.say(ctx, '\u{E73E}', "gaming.notice.ready_title", "gaming.notice.ready_body");
                } else {
                    perm::request(ctx.sender.clone());
                }
            }
            Event::Custom(perm::RESULT, v) => {
                if v.as_bool() == Some(true) {
                    self.say(ctx, '\u{E73E}', "gaming.notice.allowed_title", "gaming.notice.allowed_body");
                } else {
                    self.say(ctx, '\u{E783}', "gaming.notice.failed_title", "gaming.notice.failed_body");
                }
            }
            Event::GpuReset => {
                if let Some(s) = &mut self.strip {
                    if let Err(e) = s.win.surface.rebuild(&ctx.gpu) {
                        crate::log_warn!("gaming: strip surface rebuild failed: {e}");
                    }
                    s.drawn.clear();
                }
                self.render(ctx);
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        etw::shutdown();
        self.strip = None;
    }
}
