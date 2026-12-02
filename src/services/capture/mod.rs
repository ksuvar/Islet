//! Capture and tools: screenshots of every monitor (Pictures\Screenshots + shelf), the Windows snipping
//! tool, screen recording (Videos\Islet, REC pill with the purple privacy dot), launcher slots, the colour
//! picker, the export-folder watcher (render pill + done HUD), the night-light warning for colour apps and
//! media info for dropped files.
//!
//! `Capture` is a UI-thread `Feature`; the heavy parts (Windows.Graphics.Capture, Media Foundation, WASAPI,
//! directory watching) run on threads that exist only while they work and report back with
//! `Event::Custom("capture.*")`. Nothing here wakes up while idle.
//!
//! Entry points: `Action::Screenshot`, `Action::ScreenRecord`, `Action::ColorPick`, `Action::Launcher(n)`
//! (hotkeys) and the settings/launcher actions `Action::Ipc("capture.screenshot" | "capture.record" |
//! "capture.snip" | "capture.colour_pick" | "capture.mirror")`. Other tabs that receive dropped files can
//! show media info with `capture::tools::media_info(path, ctx.sender.clone())` (needs this feature for the
//! notice). Captures reach the shelf as `Event::Argv(["--shelf", path])`, the same path as the CLI.
//! Anti-cheat rule: no capture of any kind while a fullscreen game is in front.

pub mod apps;
pub mod camera;
pub mod exports;
pub mod record;
pub mod screen;
pub mod tools;

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::huds::HudView;
use crate::i18n::t;
use crate::island::activity::Activity;
use crate::settings::touched;
use exports::{Export, Watcher};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const T_SHOT: &str = "capture.shot";
const T_SNIP: &str = "capture.snip";
const T_REC: &str = "capture.rec_tick";
const T_EXPORT: &str = "capture.export_tick";
/// Lets the card finish closing before the screen is captured.
const CLOSE_MS: u32 = 350;
/// Privacy dot colour for screen capture (purple).
pub const SCREEN_DOT: Color = crate::huds::privacy::PURPLE;
const REC_RED: Color = Color::rgb(0xFF453A);

#[derive(Default)]
pub struct Capture {
    rec: Option<record::Recording>,
    shooting: bool,
    /// The island was hidden for a screenshot and comes back when it is saved.
    unhide: bool,
    watcher: Option<Watcher>,
    watched: String,
    export: Option<Export>,
    hook: Option<tools::ForegroundHook>,
    /// Colour apps already warned about (exe, when): once an hour each.
    warned: Vec<(String, Instant)>,
    /// A fullscreen game is in front: no capture of any kind (anti-cheat rules).
    game: bool,
}

fn notice(id: &str, icon: char, title: impl Into<String>, body: impl Into<String>, tab: Option<&'static str>) -> Notice {
    Notice { id: id.into(), icon, title: title.into(), body: body.into(), ms: 3500, tab }
}

fn file_name(p: &str) -> String {
    PathBuf::from(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// "0:42", "1:02:05".
pub fn clock(secs: u64) -> String {
    if secs >= 3600 { format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60) } else { format!("{}:{:02}", secs / 60, secs % 60) }
}

impl Capture {
    /// Starts/stops the export watcher and the foreground hook to match the settings.
    fn sync(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings();
        let folders = s.tools.export_folders.clone();
        if folders != self.watched || (self.watcher.is_none() && !folders.trim().is_empty()) {
            self.watcher = None;
            self.watcher = Watcher::start(exports::folders(&folders), ctx.sender.clone());
            self.watched = folders;
        }
        // Hooks stay off in safe mode.
        let want_hook = s.tools.night_light_warning && !s.runtime.safe_mode;
        if want_hook != self.hook.is_some() {
            self.hook = if want_hook { tools::ForegroundHook::new(ctx.sender.clone()) } else { None };
        }
    }

    fn blocked(&self, ctx: &mut Ctx) -> bool {
        if self.game {
            ctx.island.push_notice(notice("capture.game", '\u{E7FC}', t("capture.game_title"), t("capture.game_body"), None));
        }
        self.game
    }

    fn screenshot(&mut self, ctx: &mut Ctx) {
        if self.shooting || self.blocked(ctx) {
            return;
        }
        self.shooting = true;
        // Keep the island (card, pill, notices) out of the picture: hide it until the files are saved.
        if ctx.island.is_hidden() {
            self.shoot(ctx);
        } else {
            self.unhide = true;
            ctx.island.set_hidden(Some(true));
            ctx.timers.set(T_SHOT, CLOSE_MS, false);
        }
    }

    fn shoot(&mut self, ctx: &mut Ctx) {
        let out = ctx.sender.clone();
        let stem = t("capture.file_screenshot");
        let spawned = std::thread::Builder::new().name("capture.shot".into()).spawn(move || {
            unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
            }
            let dir = screen::known_folder(&windows::Win32::UI::Shell::FOLDERID_Screenshots);
            let (mut paths, mut error) = (Vec::new(), None);
            for (mon, _) in screen::monitors() {
                let Some(dir) = dir.as_ref() else { break };
                let path = screen::unique(dir, stem, "png");
                match screen::shot(mon).and_then(|(w, h, px)| screen::save_png(&path, w, h, &px)) {
                    Ok(()) => paths.push(path),
                    Err(e) => {
                        crate::log_warn!("capture: screenshot failed: {e}");
                        error = Some(e.message().to_string());
                    }
                }
            }
            if dir.is_none() {
                error = Some("no Screenshots folder".into());
            }
            unsafe { windows::Win32::System::Com::CoUninitialize() };
            out.send(Event::Custom("capture.shot_done", json!({ "paths": paths, "error": error })));
        });
        if spawned.is_err() {
            self.shot_finished(ctx);
        }
    }

    fn shot_finished(&mut self, ctx: &mut Ctx) {
        self.shooting = false;
        if std::mem::take(&mut self.unhide) {
            ctx.island.set_hidden(Some(false));
        }
    }

    fn to_shelf(ctx: &mut Ctx, paths: &[String]) -> Option<&'static str> {
        if !ctx.settings().panels.captures_to_shelf {
            return None;
        }
        for p in paths {
            ctx.emit(Event::Argv(vec!["--shelf".into(), p.clone()]));
        }
        Some("files")
    }

    fn toggle_record(&mut self, ctx: &mut Ctx) {
        if let Some(r) = &self.rec {
            r.stop();
            return;
        }
        if self.blocked(ctx) {
            return;
        }
        let Some(dir) = screen::known_folder(&windows::Win32::UI::Shell::FOLDERID_Videos).map(|v| v.join("Islet")) else { return };
        if let Err(e) = std::fs::create_dir_all(&dir) {
            crate::log_warn!("capture: {}: {e}", dir.display());
            return;
        }
        let s = ctx.settings();
        let Some(r) = record::Recording::start(screen::unique(&dir, t("capture.file_recording"), "mp4"), s.panels.record_mic, s.panels.record_pc_sound, ctx.sender.clone()) else { return };
        ctx.island.set_activity("capture.rec", Box::new(RecPill { started: r.started }));
        ctx.timers.set(T_REC, 1000, true);
        self.rec = Some(r);
        ctx.emit(Event::Custom("capture.rec_state", true.into()));
        if ctx.island.is_open() {
            ctx.island.close();
        }
    }

    fn pick_colour(&mut self, ctx: &mut Ctx) {
        if self.blocked(ctx) {
            return;
        }
        let Some(c) = tools::pixel_under_cursor() else { return };
        let hex = tools::hex(c);
        let copied = tools::set_clipboard(ctx.hwnd, &hex);
        let col = Color::rgba(c.0 as f32 / 255.0, c.1 as f32 / 255.0, c.2 as f32 / 255.0, 1.0);
        ctx.island.show_hud("capture.colour", Box::new(ColourHud { col, hex, copied }), 2500);
    }

    fn launch_slot(&self, ctx: &Ctx, i: usize) {
        if let Some(target) = ctx.settings().panels.launcher_slots.get(i) {
            apps::launch(target);
        }
    }

    fn track_export(&mut self, ctx: &mut Ctx, path: PathBuf) {
        let Ok(m) = std::fs::metadata(&path) else { return };
        if !m.is_file() {
            return;
        }
        let now = Instant::now();
        match &mut self.export {
            Some(e) if e.path == path => e.update(m.len(), now),
            _ => self.export = Some(Export::new(path, m.len(), now)),
        }
        if !ctx.timers.is_set(T_EXPORT) {
            ctx.timers.set(T_EXPORT, 1000, true);
        }
        self.show_export(ctx);
    }

    fn export_tick(&mut self, ctx: &mut Ctx) {
        let now = Instant::now();
        let Some(e) = &mut self.export else {
            ctx.timers.kill(T_EXPORT);
            return;
        };
        match std::fs::metadata(&e.path) {
            Ok(m) => e.update(m.len(), now),
            Err(_) => {
                // Renamed or removed (a temp file): the final name reports itself.
                self.export = None;
                ctx.island.clear_activity("capture.export");
                ctx.timers.kill(T_EXPORT);
                return;
            }
        }
        if e.done(now) {
            let secs = e.render_secs();
            let hud = DoneHud { name: file_name(&e.path.to_string_lossy()), detail: format!("{} · {}", exports::human_size(e.size as f64), clock(secs)) };
            self.export = None;
            ctx.timers.kill(T_EXPORT);
            ctx.island.clear_activity("capture.export");
            ctx.island.show_hud("capture.export_done", Box::new(hud), 4000);
            return;
        }
        self.show_export(ctx);
    }

    fn show_export(&self, ctx: &mut Ctx) {
        let Some(e) = &self.export else { return };
        let now = Instant::now();
        let pill = ExportPill {
            size: exports::human_size(e.size as f64),
            speed: format!("{}/s", exports::human_size(e.speed(now))),
            time: clock(now.duration_since(e.started).as_secs()),
        };
        ctx.island.set_activity("capture.export", Box::new(pill));
    }
}

impl Feature for Capture {
    fn id(&self) -> &'static str {
        "capture"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Action(Action::Screenshot) => self.screenshot(ctx),
            Event::Action(Action::ScreenRecord) => self.toggle_record(ctx),
            Event::Action(Action::ColorPick) => self.pick_colour(ctx),
            Event::Action(Action::Launcher(n)) if *n >= 1 => self.launch_slot(ctx, *n as usize - 1),
            Event::Action(Action::Ipc(name, arg)) => match name.as_str() {
                "capture.screenshot" => self.screenshot(ctx),
                "capture.record" => self.toggle_record(ctx),
                "capture.colour_pick" => self.pick_colour(ctx),
                "capture.mirror" => ctx.island.open_tab("camera"),
                "capture.launch" => {
                    if let Some(i) = arg.as_u64() {
                        self.launch_slot(ctx, i as usize);
                    }
                }
                "capture.snip" => {
                    // The snipping overlay must not catch our own card.
                    ctx.island.close();
                    ctx.timers.set(T_SNIP, CLOSE_MS, false);
                }
                _ => {}
            },
            // A game may have come to the front during the close delay.
            Event::Timer(T_SHOT) if self.blocked(ctx) => self.shot_finished(ctx),
            Event::Timer(T_SHOT) => self.shoot(ctx),
            Event::Timer(T_SNIP) => apps::launch("ms-screenclip:"),
            Event::Timer(T_REC) => ctx.request_frame(),
            Event::Timer(T_EXPORT) => self.export_tick(ctx),
            Event::Custom("capture.shot_done", v) => {
                self.shot_finished(ctx);
                let paths: Vec<String> = serde_json::from_value(v["paths"].clone()).unwrap_or_default();
                if paths.is_empty() {
                    let err = v["error"].as_str().unwrap_or_default().to_string();
                    ctx.island.push_notice(notice("capture.shot", '\u{E783}', t("capture.shot_failed"), err, None));
                    return;
                }
                let tab = Self::to_shelf(ctx, &paths);
                let body = if paths.len() == 1 { file_name(&paths[0]) } else { t("capture.shot_many").replace("{n}", &paths.len().to_string()) };
                ctx.island.push_notice(notice("capture.shot", '\u{E722}', t("capture.shot_saved"), body, tab));
            }
            Event::Custom("capture.rec_done", v) => {
                self.rec = None;
                ctx.timers.kill(T_REC);
                ctx.island.clear_activity("capture.rec");
                ctx.emit(Event::Custom("capture.rec_state", false.into()));
                let path = v["path"].as_str().unwrap_or_default().to_string();
                match v["error"].as_str() {
                    Some(err) => ctx.island.push_notice(notice("capture.rec", '\u{E783}', t("capture.rec_failed"), err, None)),
                    None => {
                        let tab = Self::to_shelf(ctx, std::slice::from_ref(&path));
                        ctx.island.push_notice(notice("capture.rec", '\u{E714}', t("capture.rec_saved"), file_name(&path), tab));
                    }
                }
                crate::app::schedule_trim(ctx, 3000);
            }
            Event::Custom("capture.export", Value::String(p)) => self.track_export(ctx, PathBuf::from(p)),
            Event::Custom(exports::REARM, _) => {
                if let Some(w) = &self.watcher {
                    w.rearm();
                }
            }
            Event::Custom("capture.colour_app", Value::String(exe)) => {
                let now = Instant::now();
                self.warned.retain(|(_, at)| now.duration_since(*at) < Duration::from_secs(3600));
                if !self.warned.iter().any(|(e, _)| e.eq_ignore_ascii_case(exe)) && tools::night_light_on() {
                    self.warned.push((exe.clone(), now));
                    ctx.island.push_notice(notice("capture.night_light", '\u{E708}', t("capture.night_title"), t("capture.night_body"), None));
                }
            }
            Event::Custom("capture.media_info", v) if ctx.settings().tools.media_info_on_drop => {
                let (name, info) = (v["name"].as_str().unwrap_or_default(), v["info"].as_str().unwrap_or_default());
                ctx.island.push_notice(notice("capture.media_info", '\u{E946}', name, info, None));
            }
            Event::GameFullscreen(on, _) => {
                self.game = *on;
                if *on && let Some(r) = &self.rec {
                    r.stop();
                    ctx.island.push_notice(notice("capture.game", '\u{E7FC}', t("capture.game_title"), t("capture.game_rec"), None));
                }
            }
            Event::SettingsChanged(p) if touched(p, "tools") => self.sync(ctx),
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        if let Some(r) = self.rec.take() {
            r.finish();
        }
        self.watcher = None;
        self.hook = None;
    }
}

// ---- pills and HUDs -----------------------------------------------------------------------------------

/// Recording: red dot + elapsed time, purple privacy dot at the edge. Click (Bar mode) stops.
struct RecPill {
    started: Instant,
}

impl Activity for RecPill {
    fn priority(&self) -> u8 {
        60
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let side = r.w < r.h * 2.0;
        let (cx, cy) = if side { (r.cx(), r.y + r.w / 2.0) } else { (r.x + r.h / 2.0 + 2.0, r.cy()) };
        c.fill_circle(cx, cy, 5.0, REC_RED);
        if side {
            return;
        }
        let secs = self.started.elapsed().as_secs();
        c.text(t("capture.rec"), Rect::new(cx + 12.0, r.y, 60.0, r.h), Font::ui(12.0).semibold(), p.fg);
        c.text(&clock(secs), Rect::new(r.r() - r.h / 2.0 - 70.0, r.y, 56.0, r.h), Font::mono(12.0).right(), p.fg2);
        c.fill_circle(r.r() - r.h / 2.0 + 2.0, r.cy(), 3.5, SCREEN_DOT);
    }

    fn on_click(&mut self, ctx: &mut Ctx) -> bool {
        ctx.emit(Event::Action(Action::ScreenRecord));
        true
    }
}

/// A file growing in an export folder: size, speed, time.
struct ExportPill {
    size: String,
    speed: String,
    time: String,
}

impl Activity for ExportPill {
    fn priority(&self) -> u8 {
        10
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        if r.w < r.h * 2.0 {
            c.icon('\u{E714}', Rect::new(r.x, r.y, r.w, r.w), 14.0, p.fg);
            return;
        }
        let pad = r.h / 2.0;
        c.icon('\u{E714}', Rect::new(r.x + pad - 8.0, r.y, 20.0, r.h), 13.0, p.fg);
        c.text(&format!("{} · {}", self.size, self.speed), Rect::new(r.x + pad + 16.0, r.y, r.w - pad * 2.0 - 60.0, r.h), Font::ui(11.5), p.fg);
        c.text(&self.time, Rect::new(r.r() - pad - 44.0, r.y, 44.0, r.h), Font::mono(11.0).right(), p.fg2);
    }
}

struct DoneHud {
    name: String,
    detail: String,
}

impl HudView for DoneHud {
    fn width(&self) -> f32 {
        360.0
    }

    fn draw(&self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        c.icon('\u{E73E}', Rect::new(r.x + pad - 6.0, r.y, 24.0, r.h), 15.0, Color::rgb(0x30D158).alpha(a));
        c.text(&self.name, Rect::new(r.x + pad + 24.0, r.y, r.w - pad * 2.0 - 150.0, r.h), Font::ui(12.0).semibold(), p.fg.alpha(a));
        c.text(&self.detail, Rect::new(r.r() - pad - 120.0, r.y, 120.0, r.h), Font::mono(11.0).right(), p.fg2.alpha(a));
    }
}

/// Picked colour: swatch + hex (+ "Copied").
struct ColourHud {
    col: Color,
    hex: String,
    copied: bool,
}

impl HudView for ColourHud {
    fn width(&self) -> f32 {
        280.0
    }

    fn draw(&self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        let sw = Rect::new(r.x + pad - 4.0, r.cy() - 9.0, 18.0, 18.0);
        c.fill_rrect(sw, 5.0, self.col.alpha(a));
        c.stroke_rrect(sw, 5.0, p.hairline.alpha(a), 1.0);
        c.text(&self.hex, Rect::new(sw.r() + 10.0, r.y, 100.0, r.h), Font::mono(13.0).semibold(), p.fg.alpha(a));
        if self.copied {
            c.text(t("capture.copied"), Rect::new(r.r() - pad - 90.0, r.y, 90.0, r.h), Font::ui(12.0).right(), p.fg2.alpha(a));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn clock_format() {
        assert_eq!(super::clock(42), "0:42");
        assert_eq!(super::clock(3725), "1:02:05");
    }
}
