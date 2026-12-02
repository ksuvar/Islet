//! Stream chat drawer: Twitch (anonymous IRC over WebSocket, `twitch.rs`) and YouTube live chat (no key,
//! `youtube.rs`) in one movable, topmost, non-activating window. Toggled with `Action::StreamChat`
//! (keys.stream_chat, Ctrl+Alt+Shift+C by default) or the Settings button. Connections, the window and the
//! message list exist only while the drawer is open.
//!
//! Look: streaming.chat_background + chat_opacity, chat_text_colour, chat_text_size. `chat_popups`: messages
//! show as separate bubbles that fade out after a while. `chat_overlay`: click-through, no header (turn it
//! off to move or close the drawer with the mouse). The position is kept in `chat_pos`.

pub mod twitch;
pub mod youtube;

use super::ws::Worker;
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Sender};
use crate::gfx::a11y::{self, Access, Role};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::settings::touched;
use crate::window::{Input, Opts, Window};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, ID2D1SolidColorBrush};
use windows::Win32::Graphics::DirectWrite::*;

const OWNER: &str = "streaming.chat";
const FADE_TIMER: &str = "streaming.chat_fade";
/// Drawer size (DIP).
const W: f32 = 340.0;
const H: f32 = 460.0;
const HEADER: f32 = 34.0;
const PAD: f32 = 12.0;
const MAX_LINES: usize = 120;
/// Popup mode: a message stays this long, the last `FADE` of it fading out.
const LIFE: Duration = Duration::from_secs(20);
const FADE: f32 = 0.6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Src {
    Twitch,
    YouTube,
}

impl Src {
    fn colour(self) -> Color {
        match self {
            Src::Twitch => Color::rgb(0x9146FF),
            Src::YouTube => Color::rgb(0xFF0033),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Msg {
    pub src: Src,
    pub name: String,
    /// "#RRGGBB" chosen by the viewer (Twitch), or "".
    pub color: String,
    pub text: String,
}

pub fn send_msgs(out: &Sender, msgs: Vec<Msg>) {
    if !msgs.is_empty() {
        out.send(Event::Custom("chat.msgs", serde_json::to_value(msgs).unwrap_or_default()));
    }
}

/// `state`: "live" (receiving), "offline" (YouTube: no broadcast right now), "error" (retrying).
pub fn send_status(out: &Sender, src: Src, state: &str) {
    out.send(Event::Custom("chat.status", json!({"src": src, "state": state})));
}

/// A stable, readable name colour for viewers without one.
fn name_colour(m: &Msg) -> Color {
    if let Some(c) = Color::parse(&m.color) {
        return c;
    }
    const SET: [u32; 8] = [0xFF7A7A, 0xFFB454, 0xE8D44D, 0x7BD88F, 0x5CCFE6, 0x82AAFF, 0xC792EA, 0xF78CB4];
    let h = m.name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    Color::rgb(SET[h as usize % SET.len()])
}

struct Line {
    m: Msg,
    at: Instant,
    /// Laid out for the current width / text size (dropped when either changes, or the GPU resets).
    layout: Option<(IDWriteTextLayout, f32, ID2D1SolidColorBrush)>,
}

/// Popup opacity of a message `age` old (1 = fully shown, 0 = gone).
fn popup_alpha(age: Duration) -> f32 {
    let left = LIFE.as_secs_f32() - age.as_secs_f32();
    (left / FADE).clamp(0.0, 1.0)
}

/// Fading now or within the next timer second.
fn soon_fading(age: Duration) -> bool {
    popup_alpha(age + Duration::from_secs(1)) < 1.0 && popup_alpha(age) > 0.0
}

/// Saved top-left (if any) kept on screen, or the right edge of the main monitor's work area.
fn place(pos: Option<[i32; 2]>, w: i32, h: i32) -> RECT {
    use windows::Win32::Graphics::Gdi::*;
    let pt = pos.map_or(POINT::default(), |[x, y]| POINT { x: x + w / 2, y: y + h / 2 });
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let m = MonitorFromPoint(pt, if pos.is_some() { MONITOR_DEFAULTTONEAREST } else { MONITOR_DEFAULTTOPRIMARY });
        let _ = GetMonitorInfoW(m, &mut mi);
    }
    fit(pos, mi.rcWork, w, h)
}

fn fit(pos: Option<[i32; 2]>, wa: RECT, w: i32, h: i32) -> RECT {
    let [x, y] = pos.unwrap_or([wa.right - w - 24, wa.top + (wa.bottom - wa.top - h) / 2]);
    let x = x.clamp(wa.left, (wa.right - w).max(wa.left));
    let y = y.clamp(wa.top, (wa.bottom - h).max(wa.top));
    RECT { left: x, top: y, right: x + w, bottom: y + h }
}

#[derive(Default)]
pub struct Chat {
    win: Option<Window>,
    rect: RECT,
    twitch: Option<Worker>,
    youtube: Option<Worker>,
    /// Per source: "" (not configured / connecting), "live", "offline", "error".
    status: [String; 2],
    lines: VecDeque<Line>,
    /// Wrapping text format for (size, font).
    format: Option<(IDWriteTextFormat, f32, &'static str)>,
    /// Pointer offset (client px) while the header is dragged.
    drag: Option<(i32, i32)>,
    /// Pressed on the close button.
    closing: bool,
}

impl Chat {
    fn is_open(&self) -> bool {
        self.win.is_some()
    }

    fn connect(&mut self, ctx: &Ctx) {
        let s = &ctx.settings().streaming;
        self.twitch = None;
        self.youtube = None;
        self.status = Default::default();
        if let Some(chan) = twitch::channel(&s.twitch_channel) {
            let out = ctx.sender.clone();
            self.twitch = Worker::spawn("chat.twitch", move |l| twitch::run(l, chan, out));
        }
        if let Some(t) = youtube::target(&s.youtube_channel) {
            let out = ctx.sender.clone();
            self.youtube = Worker::spawn("chat.youtube", move |l| youtube::run(l, t, out));
        }
    }

    fn open(&mut self, ctx: &mut Ctx) {
        let overlay = ctx.settings().streaming.chat_overlay;
        let win = match Window::new(&ctx.gpu, Opts { owner: OWNER, topmost: true, click_through: overlay, parent: None }) {
            Ok(w) => w,
            Err(e) => return crate::log_warn!("chat: window not created: {e}"),
        };
        self.win = Some(win);
        self.connect(ctx);
        self.reposition(ctx);
    }

    fn close(&mut self, ctx: &mut Ctx) {
        if let Some(w) = self.win.take() {
            a11y::set(w.hwnd, None);
        }
        (self.twitch, self.youtube, self.format, self.drag) = (None, None, None, None);
        self.lines.clear();
        self.status = Default::default();
        ctx.timers.kill(FADE_TIMER);
        crate::app::schedule_trim(ctx, 2000);
    }

    fn reposition(&mut self, ctx: &mut Ctx) {
        let Some(win) = self.win.as_mut() else { return };
        let k = win.scale();
        self.rect = place(ctx.settings().streaming.chat_pos, (W * k).round() as i32, (H * k).round() as i32);
        if let Err(e) = win.place(self.rect) {
            crate::log_warn!("chat: place failed: {e}");
        }
        self.redraw(ctx);
    }

    fn header(&self, ctx: &Ctx) -> bool {
        !ctx.settings().streaming.chat_overlay
    }

    fn close_rect() -> Rect {
        Rect::new(W - 6.0 - 28.0, 3.0, 28.0, 28.0)
    }

    fn text_format(&mut self, ctx: &Ctx, font: &'static str) -> Option<IDWriteTextFormat> {
        let size = ctx.settings().streaming.chat_text_size.clamp(8.0, 40.0);
        if let Some((f, s, n)) = &self.format
            && *s == size
            && *n == font
        {
            return Some(f.clone());
        }
        let f = unsafe {
            ctx.gpu
                .dw
                .CreateTextFormat(&windows::core::HSTRING::from(font), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, windows::core::w!(""))
                .ok()?
        };
        unsafe {
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        }
        self.lines.iter_mut().for_each(|l| l.layout = None);
        self.format = Some((f.clone(), size, font));
        Some(f)
    }

    fn redraw(&mut self, ctx: &mut Ctx) {
        if self.win.is_none() {
            return;
        }
        let s = ctx.settings().streaming.clone();
        let pal = crate::gfx::material::dark_palette(ctx.settings(), crate::gfx::material::accent(ctx.settings()));
        let Some(fmt) = self.text_format(ctx, pal.ui_font) else { return };
        let header = self.header(ctx);
        let bg = Color::parse(&s.chat_background).unwrap_or(Color::BLACK).alpha(s.chat_opacity.clamp(0.0, 100.0) / 100.0);
        let fg = Color::parse(&s.chat_text_colour).unwrap_or(Color::WHITE);
        let now = Instant::now();
        let (twitch_on, yt_on) = (twitch::channel(&s.twitch_channel).is_some(), youtube::target(&s.youtube_channel).is_some());
        let empty = match (twitch_on || yt_on, self.status.iter().any(|x| x == "live")) {
            (false, _) => "chat.no_channel",
            (true, true) => "chat.waiting",
            (true, false) if self.status[1] == "offline" && !twitch_on => "chat.yt_offline",
            _ => "chat.connecting",
        };
        let status = self.status.clone();
        let gpu = ctx.gpu.clone();
        let lines = &mut self.lines;
        let win = self.win.as_mut().expect("checked above");
        let r = win.draw(&gpu, pal, |c| {
            let body = Rect::new(0.0, 0.0, W, H);
            if !s.chat_popups {
                c.fill_rrect(body, 8.0, bg);
                c.stroke_rrect(body.inset(0.5, 0.5), 7.5, pal.hairline, 1.0);
            }
            let top = if header {
                let hr = Rect::new(0.0, 0.0, W, HEADER);
                if s.chat_popups {
                    c.fill_rrect(hr, 8.0, bg);
                    c.stroke_rrect(hr.inset(0.5, 0.5), 7.5, pal.hairline, 1.0);
                }
                c.icon('\u{E8BD}', Rect::new(PAD - 4.0, 0.0, 24.0, HEADER), 14.0, pal.fg2);
                c.text(crate::i18n::t("chat.title"), Rect::new(PAD + 24.0, 0.0, 150.0, HEADER), Font::ui(12.0).semibold(), pal.fg);
                let mut x = Chat::close_rect().x - 6.0;
                for (i, (src, on)) in [(Src::YouTube, yt_on), (Src::Twitch, twitch_on)].into_iter().enumerate() {
                    if !on {
                        continue;
                    }
                    let st = &status[1 - i];
                    let label = if src == Src::Twitch { "Twitch" } else { "YouTube" };
                    let w = c.measure(label, Font::ui(11.0)).0;
                    x -= w;
                    c.text(label, Rect::new(x, 0.0, w + 1.0, HEADER), Font::ui(11.0), pal.fg2);
                    let dot = match st.as_str() {
                        "live" => src.colour(),
                        "error" => Color::rgb(0xFFB900),
                        _ => pal.fg3,
                    };
                    c.fill_circle(x - 7.0, HEADER / 2.0, 3.5, dot);
                    x -= 20.0;
                }
                c.icon('\u{E711}', Chat::close_rect(), 12.0, pal.fg2);
                c.line(PAD, HEADER - 0.5, W - PAD, HEADER - 0.5, 1.0, pal.hairline);
                HEADER + 4.0
            } else {
                4.0
            };
            let tw = W - 2.0 * PAD - 12.0;
            let mut y = H - PAD;
            for l in lines.iter_mut().rev() {
                let alpha = if s.chat_popups { popup_alpha(now - l.at) } else { 1.0 };
                if alpha <= 0.0 {
                    break;
                }
                if l.layout.is_none() {
                    l.layout = layout(c, &fmt, &l.m, tw);
                }
                let Some((lay, h, brush)) = &l.layout else { continue };
                let gap = if s.chat_popups { 14.0 } else { 6.0 };
                if y - h - gap < top {
                    break;
                }
                y -= h;
                if s.chat_popups {
                    c.fill_rrect(Rect::new(PAD - 6.0, y - 5.0, W - 2.0 * PAD + 12.0, h + 10.0), 8.0, bg.alpha(alpha));
                }
                c.fill_circle(PAD + 3.0, y + h.min(s.chat_text_size * 1.35) / 2.0, 3.0, l.m.src.colour().alpha(alpha));
                unsafe {
                    brush.SetOpacity(alpha);
                    c.dc.DrawTextLayout(windows_numerics::Vector2 { x: PAD + 12.0, y }, lay, c.brush(fg.alpha(alpha)), D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
                }
                y -= gap;
            }
            if lines.is_empty() && !s.chat_popups {
                c.text(crate::i18n::t(empty), Rect::new(PAD, top, W - 2.0 * PAD, H - top - PAD), Font::ui(12.0).center(), pal.fg2);
            }
        });
        if let Err(e) = r {
            if crate::gfx::is_device_lost(&e) {
                ctx.device_lost();
            } else {
                crate::log_warn!("chat: draw failed: {e}");
            }
        }
        if s.chat_popups && !self.lines.is_empty() {
            if !ctx.timers.is_set(FADE_TIMER) {
                ctx.timers.set(FADE_TIMER, 1000, true);
            }
        } else {
            ctx.timers.kill(FADE_TIMER);
        }
    }

    fn add(&mut self, ctx: &mut Ctx, msgs: Vec<Msg>) {
        let now = Instant::now();
        for m in msgs {
            self.lines.push_back(Line { m, at: now, layout: None });
        }
        while self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
        if let (Some(w), Some(l)) = (&self.win, self.lines.back()) {
            a11y::set(w.hwnd, Some(Access { name: crate::i18n::t("chat.title").into(), role: Role::Group, value: Some(format!("{}: {}", l.m.name, l.m.text)) }));
        }
        self.redraw(ctx);
    }

    fn input(&mut self, ctx: &mut Ctx, i: Input) {
        let Some(win) = &self.win else { return };
        let (hwnd, k) = (win.hwnd, win.scale());
        let on_close = |x: i32, y: i32| Chat::close_rect().contains(x as f32 / k, y as f32 / k);
        match i {
            Input::Down(x, y) if self.header(ctx) => {
                if on_close(x, y) {
                    self.closing = true;
                } else if (y as f32 / k) < HEADER {
                    self.drag = Some((x, y));
                    win.capture(true);
                }
            }
            Input::Move(..) => {
                let Some((dx, dy)) = self.drag else { return };
                let mut p = POINT::default();
                unsafe {
                    use windows::Win32::UI::WindowsAndMessaging::*;
                    let _ = GetCursorPos(&mut p);
                    let _ = SetWindowPos(hwnd, None, p.x - dx, p.y - dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
                }
                let (w, h) = (self.rect.right - self.rect.left, self.rect.bottom - self.rect.top);
                self.rect = RECT { left: p.x - dx, top: p.y - dy, right: p.x - dx + w, bottom: p.y - dy + h };
            }
            Input::Up(x, y) => {
                if self.drag.take().is_some() {
                    win.capture(false);
                    self.save_pos(ctx);
                } else if std::mem::take(&mut self.closing) && on_close(x, y) {
                    self.close(ctx);
                }
            }
            Input::CaptureLost => {
                if self.drag.take().is_some() {
                    self.save_pos(ctx);
                }
            }
            Input::Dpi => self.reposition(ctx),
            _ => {}
        }
    }

    fn save_pos(&mut self, ctx: &mut Ctx) {
        let p = [self.rect.left, self.rect.top];
        ctx.update_settings("streaming.chat_pos", |s| s.streaming.chat_pos = Some(p));
    }
}

/// "name: text" wrapped to `width`, the name semibold in its colour.
fn layout(c: &Canvas, fmt: &IDWriteTextFormat, m: &Msg, width: f32) -> Option<(IDWriteTextLayout, f32, ID2D1SolidColorBrush)> {
    let text: Vec<u16> = format!("{}: {}", m.name, m.text).encode_utf16().collect();
    let name_len = m.name.encode_utf16().count() as u32 + 1;
    let col = name_colour(m);
    unsafe {
        let lay = c.gpu.dw.CreateTextLayout(&text, fmt, width, 10_000.0).ok()?;
        let range = DWRITE_TEXT_RANGE { startPosition: 0, length: name_len };
        let _ = lay.SetFontWeight(DWRITE_FONT_WEIGHT_SEMI_BOLD, range);
        let brush = c.dc.CreateSolidColorBrush(&D2D1_COLOR_F { r: col.r, g: col.g, b: col.b, a: 1.0 }, None).ok()?;
        let _ = lay.SetDrawingEffect(&brush, range);
        let mut tm = DWRITE_TEXT_METRICS::default();
        lay.GetMetrics(&mut tm).ok()?;
        Some((lay, tm.height, brush))
    }
}

fn look_touched(paths: &[String]) -> bool {
    ["streaming.chat_background", "streaming.chat_opacity", "streaming.chat_text_colour", "streaming.chat_text_size", "streaming.chat_popups", "appearance.font", "appearance.accent"]
        .iter()
        .any(|k| touched(paths, k))
}

impl Feature for Chat {
    fn id(&self) -> &'static str {
        OWNER
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Action(Action::StreamChat) => {
                if self.is_open() {
                    self.close(ctx)
                } else {
                    self.open(ctx)
                }
            }
            Event::Action(Action::Ipc(name, _)) if name == "streaming.chat_toggle" => ctx.emit(Event::Action(Action::StreamChat)),
            _ if !self.is_open() => {}
            Event::Custom("chat.msgs", v) => self.add(ctx, serde_json::from_value(v.clone()).unwrap_or_default()),
            Event::Custom("chat.status", v) => {
                let i = if v["src"] == json!(Src::Twitch) { 0 } else { 1 };
                self.status[i] = v["state"].as_str().unwrap_or_default().into();
                self.redraw(ctx);
            }
            Event::SettingsChanged(paths) => {
                if touched(paths, "streaming.twitch_channel") || touched(paths, "streaming.youtube_channel") {
                    self.connect(ctx);
                }
                if touched(paths, "streaming.chat_overlay")
                    && let Some(w) = &self.win
                {
                    w.set_click_through(ctx.settings().streaming.chat_overlay);
                    self.drag = None;
                }
                if look_touched(paths) {
                    self.format = None;
                    self.lines.iter_mut().for_each(|l| l.layout = None);
                }
                // chat_pos is written by our own drag; the window is already there.
                if paths.iter().any(|p| p != "streaming.chat_pos") {
                    self.redraw(ctx);
                }
            }
            Event::Window(wi) if wi.owner == OWNER => self.input(ctx, wi.input),
            Event::Timer(FADE_TIMER) => {
                let now = Instant::now();
                let n = self.lines.len();
                self.lines.retain(|l| popup_alpha(now - l.at) > 0.0);
                if self.lines.len() != n {
                    self.redraw(ctx);
                }
                // Frames (and `tick`) only while a message is about to fade or fading.
                if self.lines.iter().any(|l| soon_fading(now - l.at)) {
                    ctx.request_frame();
                }
            }
            Event::GpuReset => {
                if let Some(w) = self.win.as_mut()
                    && let Err(e) = w.surface.rebuild(&ctx.gpu)
                {
                    crate::log_warn!("chat: surface rebuild failed: {e}");
                }
                self.format = None;
                self.lines.iter_mut().for_each(|l| l.layout = None);
                self.redraw(ctx);
            }
            _ => {}
        }
    }

    fn tick(&mut self, ctx: &mut Ctx, _dt: f32) -> bool {
        let now = Instant::now();
        let fading = self.is_open() && ctx.settings().streaming.chat_popups && self.lines.iter().any(|l| soon_fading(now - l.at));
        if fading {
            self.redraw(ctx);
        }
        fading
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        (self.twitch, self.youtube, self.win) = (None, None, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popups_fade_out() {
        assert_eq!(popup_alpha(Duration::ZERO), 1.0);
        assert_eq!(popup_alpha(LIFE - Duration::from_secs(1)), 1.0);
        let mid = popup_alpha(LIFE - Duration::from_secs_f32(FADE / 2.0));
        assert!((mid - 0.5).abs() < 0.01);
        assert_eq!(popup_alpha(LIFE + Duration::from_secs(1)), 0.0);
    }

    #[test]
    fn drawer_stays_on_screen() {
        let wa = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        assert_eq!(fit(None, wa, 340, 460), RECT { left: 1556, top: 290, right: 1896, bottom: 750 });
        assert_eq!(fit(Some([100, 50]), wa, 340, 460), RECT { left: 100, top: 50, right: 440, bottom: 510 });
        assert_eq!(fit(Some([5000, -300]), wa, 340, 460), RECT { left: 1580, top: 0, right: 1920, bottom: 460 });
    }

    #[test]
    fn name_colours() {
        let m = |c: &str, n: &str| Msg { src: Src::Twitch, name: n.into(), color: c.into(), text: String::new() };
        assert_eq!(name_colour(&m("#1E90FF", "a")), Color::rgb(0x1E90FF));
        assert_eq!(name_colour(&m("", "same")), name_colour(&m("", "same")));
    }

    #[test]
    fn messages_survive_the_event_channel() {
        let v = serde_json::to_value(vec![Msg { src: Src::YouTube, name: "A".into(), color: String::new(), text: "hi".into() }]).unwrap();
        let back: Vec<Msg> = serde_json::from_value(v).unwrap();
        assert_eq!(back[0].src, Src::YouTube);
        assert_eq!(json!(Src::Twitch), json!("Twitch"));
    }
}
