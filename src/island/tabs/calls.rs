//! Calls tab: call timer (while any app uses the microphone), mute, speaker / microphone pickers (make an
//! endpoint the Windows default), the meeting clock, and the camera mirror slot. Call state comes from
//! `huds::calls`; the pickers use `services::mic`.
//!
//! Camera slot: the shared camera component (the mirror) owns the camera; this tab only reserves its place and
//! asks for it with `Event::Custom("camera.mirror", {"open": true})`. Until that component exists the slot
//! is a placeholder.

use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Action, Event};
use crate::gfx::controls::{Button, Change, Tooltip};
use crate::gfx::{Canvas, Font, Rect};
use crate::huds::calls::{self, GREEN};
use crate::i18n::t;
use crate::services::mic;
use crate::settings::{Settings, TimeFormat};

const W: f32 = 520.0;
const H: f32 = 150.0;
const TICK: &str = "calls.tab";

pub struct Calls {
    mute: Button,
    speaker: Button,
    microphone: Button,
    camera: Rect,
    camera_hover: bool,
    time_format: TimeFormat,
    meeting_clock: bool,
}

impl Default for Calls {
    fn default() -> Self {
        Self {
            mute: Button::icon('\u{E720}', t("calls.mute")),
            speaker: Button::text(t("calls.speaker")),
            microphone: Button::text(t("calls.microphone")),
            camera: Rect::default(),
            camera_hover: false,
            time_format: TimeFormat::System,
            meeting_clock: true,
        }
    }
}

/// Local wall-clock "14:05" / "2:05 PM". shortcut: `System` uses 24 h; read the locale when it matters.
fn clock(fmt: TimeFormat) -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    match fmt {
        TimeFormat::Twelve => format!("{}:{:02} {}", (st.wHour + 11) % 12 + 1, st.wMinute, if st.wHour < 12 { "AM" } else { "PM" }),
        _ => format!("{:02}:{:02}", st.wHour, st.wMinute),
    }
}

/// The default endpoint's name, shortened for a button.
fn default_name(capture: bool) -> Option<String> {
    let n = mic::endpoints(capture).into_iter().find(|e| e.2)?.1;
    Some(if n.chars().count() > 22 { format!("{}…", n.chars().take(21).collect::<String>()) } else { n })
}

impl Calls {
    fn refresh_devices(&mut self) {
        self.speaker.label = default_name(false).unwrap_or_else(|| t("calls.speaker").into());
        self.microphone.label = default_name(true).unwrap_or_else(|| t("calls.microphone").into());
    }

    fn pick(&mut self, ctx: &mut Ctx, capture: bool) {
        let list = mic::endpoints(capture);
        let items: Vec<(u32, String)> =
            list.iter().enumerate().map(|(i, (_, n, def))| (i as u32 + 1, if *def { format!("✓  {n}") } else { format!("     {n}") })).collect();
        let none = [(u32::MAX, t("calls.no_devices").to_string())];
        let items = if items.is_empty() { &none[..] } else { &items[..] };
        let refs: Vec<(u32, &str)> = items.iter().map(|(i, s)| (*i, s.as_str())).collect();
        let sel = crate::shell::popup_menu(ctx.hwnd, &refs) as usize;
        if let Some((id, ..)) = sel.checked_sub(1).and_then(|i| list.get(i)) {
            mic::set_default(id);
        }
        self.refresh_devices();
    }

    fn read_settings(&mut self, s: &Settings) {
        self.time_format = s.widgets.time_format;
        self.meeting_clock = s.calls.meeting_clock;
    }
}

impl Tab for Calls {
    fn id(&self) -> &'static str {
        "calls"
    }

    fn icon(&self) -> char {
        '\u{E7F6}'
    }

    fn title(&self) -> &'static str {
        "calls.title"
    }

    fn enabled(&self, s: &Settings) -> bool {
        s.calls.call_tab
    }

    fn size(&self) -> (f32, f32) {
        (W, H)
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Timer(TICK) => ctx.request_frame(),
            Event::SettingsChanged(p) if crate::settings::touched(p, "calls") || crate::settings::touched(p, "widgets.time_format") => {
                self.read_settings(ctx.settings());
            }
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        if visible {
            self.read_settings(ctx.settings());
            self.refresh_devices();
            ctx.timers.set(TICK, 1000, true);
        } else {
            ctx.timers.kill(TICK);
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let x = r.x + 20.0;
        let left_w = W - 196.0 - 20.0;
        let start = calls::call_start();
        let (timer, col) = match start {
            Some(s) => (calls::fmt_elapsed(s.elapsed()), GREEN),
            None => ("0:00".to_string(), p.fg3),
        };
        c.text(&timer, Rect::new(x, r.y + 6.0, left_w, 44.0), Font::mono(32.0), col.alpha(a));
        let status = match start {
            Some(_) => format!("{} · {}", t("calls.in_call"), calls::call_apps().join(", ")),
            None => t("calls.no_call").to_string(),
        };
        c.text(&status, Rect::new(x, r.y + 52.0, left_w, 20.0), Font::ui(12.5), p.fg2.alpha(a));
        let mut line = clock(self.time_format);
        if self.meeting_clock
            && let Some(m) = calls::meeting()
            && let Some(min) = calls::minutes_left(m.end, calls::now_unix())
        {
            let title = if m.title.is_empty() { t("calls.meeting_untitled").to_string() } else { m.title };
            line = format!("{line} · {}", t("calls.meeting_ends").replace("{title}", &title).replace("{m}", &min.to_string()));
        }
        c.text(&line, Rect::new(x, r.y + 72.0, left_w, 20.0), Font::ui(12.5), p.fg2.alpha(a));

        let muted = calls::muted();
        self.mute.icon = Some(if muted { '\u{EC54}' } else { '\u{E720}' });
        self.mute.label = t(if muted { "calls.unmute" } else { "calls.mute" }).into();
        self.mute.accent = muted;
        let by = r.y + 104.0;
        self.mute.draw(c, Rect::new(x, by, 32.0, 32.0), a);
        let bw = (left_w - 44.0 - 8.0) / 2.0;
        self.speaker.draw(c, Rect::new(x + 44.0, by, bw, 32.0), a);
        self.microphone.draw(c, Rect::new(x + 52.0 + bw, by, bw, 32.0), a);

        // Camera slot (placeholder for the shared camera component).
        self.camera = Rect::new(r.x + W - 196.0, r.y + 8.0, 176.0, H - 16.0);
        let cam = self.camera;
        if p.oled {
            c.stroke_rrect(cam.inset(0.5, 0.5), 8.0, p.fg3.alpha(a), 1.0);
        } else {
            c.fill_rrect(cam, 8.0, p.control.alpha(a * if self.camera_hover { 1.4 } else { 1.0 }));
            c.stroke_rrect(cam.inset(0.5, 0.5), 8.0, p.hairline.alpha(a), 1.0);
        }
        c.icon('\u{E722}', Rect::new(cam.x, cam.cy() - 26.0, cam.w, 32.0), 22.0, p.fg2.alpha(a));
        c.text(t("calls.camera"), Rect::new(cam.x, cam.cy() + 8.0, cam.w, 20.0), Font::ui(12.0).center(), p.fg2.alpha(a));
        if self.camera_hover {
            Tooltip::draw(c, Rect::new(cam.cx() - 8.0, cam.b() - 8.0, 16.0, 8.0), t("calls.camera_hint"), a);
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let (m, sp, mi) = (self.mute.pointer(p), self.speaker.pointer(p), self.microphone.pointer(p));
        let mut redraw = m.redraw() || sp.redraw() || mi.redraw();
        if m == Change::Commit(1.0) {
            ctx.emit(Event::Action(Action::MicMute));
        }
        if sp == Change::Commit(1.0) {
            self.pick(ctx, false);
        }
        if mi == Change::Commit(1.0) {
            self.pick(ctx, true);
        }
        let over = p.kind != PointerKind::Leave && self.camera.contains(p.x, p.y);
        if over != self.camera_hover {
            self.camera_hover = over;
            redraw = true;
        }
        if over && p.kind == PointerKind::Up {
            ctx.emit(Event::Custom("camera.mirror", serde_json::json!({ "open": true })));
        }
        redraw
    }
}
