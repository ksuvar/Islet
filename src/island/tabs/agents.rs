//! Agents tab + the agent pill activity. Sessions come from `services::agents` (`Event::Agent`, posted by the
//! agents' hooks to `/agent`). Header: status chips "● N needs you / ● N working / ● N done", pager, Clear.
//! Rows: agent tile with a badge (! needs you, ✓ done), title, status line, elapsed time, project folder; a
//! working row has a thin moving progress line. Click a row = focus its terminal / app window.
//! Needs-you: notice (+ optional sound); done: notice (after 1.5 s, unless it went back to work).
//! Idle cost: nothing runs while no event arrives; the 1 s clock only ticks while the tab is visible.

use super::{Pointer, PointerKind, Tab};
use crate::app::Ctx;
use crate::event::{Event, Notice};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::activity::Activity;
use crate::services::agents::model::{Change, Session, Sessions, State, Status, fmt_elapsed};
use crate::services::agents::{display_name, procs};
use std::time::{Duration, Instant};

const W: f32 = 520.0;
const HEAD: f32 = 36.0;
const ROW: f32 = 52.0;
const GAP: f32 = 6.0;
const PER_PAGE: usize = 3;
const TICK: &str = "agents.tick";
const DONE: &str = "agents.done_notice";

const AMBER: Color = Color::rgb(0xFFB900);
const GREEN: Color = Color::rgb(0x6CCB5F);
const BLUE: Color = Color::rgb(0x4CC2FF);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Pager,
    Clear,
    Row(usize),
}

#[derive(Clone, Copy, PartialEq)]
enum Tone {
    Plain,
    Amber,
    Green,
}

/// Glyph, text and colour of a session's status line.
fn status_line(s: &Session, now: Instant) -> (char, String, Tone) {
    match &s.status {
        Status::Ask(tool) if tool.is_empty() => ('\u{EA8F}', t("agents.question").into(), Tone::Amber),
        Status::Ask(tool) => ('\u{EA8F}', t("agents.allow").replace("{tool}", tool), Tone::Amber),
        Status::Editing(f) => ('\u{E70F}', t("agents.editing").replace("{file}", f), Tone::Plain),
        Status::Running(c) => ('\u{E756}', t("agents.running").replace("{cmd}", c), Tone::Plain),
        Status::Reading(f) => ('\u{E8A5}', t("agents.reading").replace("{file}", f), Tone::Plain),
        Status::Using(tool) => ('\u{E90F}', t("agents.using").replace("{tool}", tool), Tone::Plain),
        Status::Thinking => ('\u{E712}', t("agents.thinking").into(), Tone::Plain),
        Status::Finished => {
            let ago = s.finished.map(|f| now.saturating_duration_since(f)).unwrap_or_default();
            let text = if ago < Duration::from_secs(60) { t("agents.finished_now").into() } else { t("agents.finished_ago").replace("{t}", &fmt_elapsed(ago)) };
            ('\u{E73E}', text, Tone::Green)
        }
    }
}

/// A stable colour per agent (or host app) for its tile.
fn tint(s: &Session) -> Color {
    const P: [Color; 6] = [Color::rgb(0xE8845C), Color::rgb(0x4CC2FF), Color::rgb(0x9C8CFF), Color::rgb(0x6CCB5F), Color::rgb(0xF2B84B), Color::rgb(0xE86FA8)];
    let id = if s.host.is_empty() { &s.agent } else { &s.host };
    P[id.bytes().fold(7usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize)) % P.len()]
}

fn agent_name(s: &Session) -> String {
    display_name(if s.host.is_empty() { &s.agent } else { &s.host })
}

/// What the closed pill shows (compared to avoid re-setting the activity on every hook).
#[derive(Clone, PartialEq)]
struct PillState {
    needs_you: bool,
    glyph: char,
    line: String,
    tint: Color,
    /// Other busy sessions.
    more: usize,
    /// Window / process to focus on a Bar-mode click.
    target: (isize, u32),
}

struct AgentPill(PillState);

impl Activity for AgentPill {
    fn priority(&self) -> u8 {
        40
    }
    fn pill_width(&self) -> f32 {
        260.0
    }
    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let (p, s) = (c.pal, &self.0);
        let size = (r.w.min(r.h) - 12.0).clamp(14.0, 24.0);
        let tile = if r.w < r.h {
            Rect::new(r.cx() - size / 2.0, r.y + (r.w - size) / 2.0, size, size)
        } else {
            Rect::new(r.x + (r.h - size) / 2.0 + 2.0, r.cy() - size / 2.0, size, size)
        };
        c.fill_rrect(tile, 6.0, s.tint.alpha(if p.oled { 0.0 } else { 0.22 }));
        c.stroke_rrect(tile, 6.0, s.tint.alpha(0.8), 1.0);
        c.icon('\u{E756}', tile, size * 0.55, s.tint);
        let dot = if s.needs_you { AMBER } else { BLUE };
        c.fill_circle(tile.r() - 1.0, tile.b() - 1.0, 3.5, dot);
        if r.w < r.h * 2.0 {
            return; // upright side pill: tile only
        }
        let mut right = r.r() - r.h / 2.0;
        if s.more > 0 {
            let more = t("agents.more").replace("{n}", &s.more.to_string());
            let mw = c.measure(&more, Font::ui(11.0)).0;
            c.text(&more, Rect::new(right - mw, r.y, mw, r.h), Font::ui(11.0), p.fg2);
            right -= mw + 6.0;
        }
        let tx = tile.r() + 8.0;
        let col = if s.needs_you { AMBER } else { p.fg };
        c.icon(s.glyph, Rect::new(tx, r.y, 14.0, r.h), 11.0, col);
        c.text(&s.line, Rect::new(tx + 18.0, r.y, (right - tx - 18.0).max(0.0), r.h), Font::ui(12.0).semibold(), col);
    }
    fn on_click(&mut self, _ctx: &mut Ctx) -> bool {
        procs::focus(self.0.target.0, self.0.target.1)
    }
}

#[derive(Default)]
pub struct AgentsTab {
    sessions: Sessions,
    page: usize,
    hover: Option<Hit>,
    visible: bool,
    reduce_motion: bool,
    /// Hit rects from the last draw.
    hits: Vec<(Hit, Rect)>,
    pill: Option<PillState>,
    /// Finished sessions to announce once the done timer fires.
    pending_done: Vec<String>,
}

impl AgentsTab {
    fn pages(&self) -> usize {
        self.sessions.visible().len().div_ceil(PER_PAGE).max(1)
    }

    fn rows_on_page(&self) -> usize {
        self.sessions.visible().len().saturating_sub(self.page * PER_PAGE).min(PER_PAGE)
    }

    fn update_pill(&mut self, ctx: &mut Ctx) {
        let now = Instant::now();
        let busy = self.sessions.visible().iter().filter(|s| s.state <= State::Working).count();
        let next = ctx.settings().agents.show.then(|| self.sessions.most_urgent()).flatten().map(|s| {
            let (glyph, line, _) = status_line(s, now);
            PillState { needs_you: s.state == State::NeedsYou, glyph, line, tint: tint(s), more: busy.saturating_sub(1), target: (s.hwnd, s.pid) }
        });
        if next != self.pill {
            match &next {
                Some(p) => ctx.island.set_activity("agents", Box::new(AgentPill(p.clone()))),
                None => ctx.island.clear_activity("agents"),
            }
            self.pill = next;
        }
    }

    fn sync_tick(&self, ctx: &mut Ctx) {
        if self.visible && !self.sessions.visible().is_empty() {
            if !ctx.timers.is_set(TICK) {
                ctx.timers.set(TICK, 1000, true);
            }
        } else {
            ctx.timers.kill(TICK);
        }
    }

    fn notice(&self, ctx: &mut Ctx, s: &Session, needs_you: bool) {
        let (_, line, _) = status_line(s, Instant::now());
        let title = t(if needs_you { "agents.notice_needs" } else { "agents.notice_done" }).replace("{agent}", &agent_name(s));
        ctx.island.push_notice(Notice {
            id: format!("agents.{}", s.key),
            icon: if needs_you { '\u{EA8F}' } else { '\u{E73E}' },
            title,
            body: if s.title.is_empty() { line } else { format!("{} · {line}", s.title) },
            ms: if needs_you { 6000 } else { 4000 },
            tab: Some("agents"),
        });
    }

    fn on_agent(&mut self, ctx: &mut Ctx, ev: &crate::event::AgentEvent) {
        let a = &ctx.settings().agents;
        if !(a.show || a.tab) {
            return;
        }
        let (needs, sound, done) = (a.notify_needs_you, a.needs_you_sound, a.notify_done);
        let now = Instant::now();
        let pruned = self.sessions.prune(now);
        let change = self.sessions.apply(ev, now);
        let key = format!("{}:{}", ev.agent, ev.session);
        match change {
            Change::NeedsYou => {
                self.pending_done.retain(|k| *k != key);
                if let Some(s) = self.sessions.list.iter().find(|s| s.key == key).cloned()
                    && needs
                {
                    self.notice(ctx, &s, true);
                    if sound {
                        play_sound();
                    }
                }
            }
            Change::Done if done => {
                if !self.pending_done.contains(&key) {
                    self.pending_done.push(key);
                }
                ctx.timers.set(DONE, 1500, false);
            }
            _ => {}
        }
        if change != Change::None || pruned {
            self.page = self.page.min(self.pages() - 1);
            self.update_pill(ctx);
            if self.visible {
                self.sync_tick(ctx);
                ctx.request_frame();
            }
        }
    }

    /// Height of the sessions part (the plan limits block goes under it).
    fn base_h(&self) -> f32 {
        match self.rows_on_page() {
            0 => 112.0,
            n => HEAD + n as f32 * (ROW + GAP) - GAP + 10.0,
        }
    }

    fn row_rect(r: Rect, i: usize) -> Rect {
        Rect::new(r.x + 12.0, r.y + HEAD + i as f32 * (ROW + GAP), W - 24.0, ROW)
    }

    fn draw_header(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let (n, w, d) = self.sessions.counts();
        let (mut x, y, h) = (r.x + 14.0, r.y + 4.0, 24.0);
        let f = Font::ui(12.5).semibold();
        for (count, key, col) in [(n, "agents.needs_you", AMBER), (w, "agents.working", BLUE), (d, "agents.done", GREEN)] {
            if count == 0 {
                continue;
            }
            let label = t(key).replace("{n}", &count.to_string());
            let tw = c.measure(&label, f).0;
            let chip = Rect::new(x, y, tw + 28.0, h);
            if p.oled {
                c.stroke_rrect(chip, h / 2.0, col.alpha(0.6 * a), 1.0);
            } else {
                c.fill_rrect(chip, h / 2.0, col.alpha(0.16 * a));
            }
            c.fill_circle(x + 11.0, chip.cy(), 3.5, col.alpha(a));
            c.text(&label, Rect::new(x + 19.0, y, tw + 4.0, h), f, col.alpha(a));
            x = chip.r() + 6.0;
        }
        let total = self.sessions.visible().len();
        if total > PER_PAGE {
            let first = self.page * PER_PAGE + 1;
            let label = t("agents.pager").replace("{a}", &first.to_string()).replace("{b}", &(first + self.rows_on_page() - 1).to_string()).replace("{n}", &total.to_string());
            let tw = c.measure(&label, Font::ui(12.5)).0;
            let pr = Rect::new(x + 2.0, y, tw + 12.0, h);
            if self.hover == Some(Hit::Pager) {
                c.fill_rrect(pr, 4.0, p.control.alpha(a));
            }
            c.text(&label, pr.inset(6.0, 0.0), Font::ui(12.5), p.fg2.alpha(a));
            self.hits.push((Hit::Pager, pr));
        }
        if d > 0 {
            let label = t("agents.clear");
            let tw = c.measure(label, Font::ui(12.5)).0;
            let cr = Rect::new(r.x + W - 14.0 - tw - 12.0, y, tw + 12.0, h);
            if self.hover == Some(Hit::Clear) {
                c.fill_rrect(cr, 4.0, p.control.alpha(a));
            }
            c.text(label, cr.inset(6.0, 0.0), Font::ui(12.5), if self.hover == Some(Hit::Clear) { p.fg } else { p.fg2 }.alpha(a));
            self.hits.push((Hit::Clear, cr));
        }
    }

    fn draw_row(&self, c: &mut Canvas, s: &Session, rr: Rect, hovered: bool, a: f32, now: Instant) {
        let p = c.pal;
        let col = tint(s);
        // Background.
        if s.state == State::NeedsYou {
            c.fill_rrect(rr, 12.0, AMBER.alpha(if p.oled { 0.0 } else { 0.10 } * a));
            c.stroke_rrect(rr.inset(0.75, 0.75), 11.5, AMBER.alpha(0.7 * a), 1.5);
        } else if p.oled {
            c.stroke_rrect(rr.inset(0.5, 0.5), 11.5, if hovered { p.fg3 } else { p.hairline }.alpha(a), 1.0);
        } else {
            c.fill_rrect(rr, 12.0, p.control.alpha(a));
            if hovered {
                c.fill_rrect(rr, 12.0, p.control.alpha(0.6 * a));
            }
        }
        // Agent tile + badge.
        let tile = Rect::new(rr.x + 8.0, rr.y + 6.0, 40.0, 40.0);
        c.fill_rrect(tile, 10.0, col.alpha(if p.oled { 0.0 } else { 0.18 } * a));
        c.stroke_rrect(tile.inset(0.75, 0.75), 9.5, col.alpha(0.85 * a), 1.5);
        c.icon('\u{E756}', tile, 18.0, col.alpha(a));
        let badge = match s.state {
            State::NeedsYou => Some((AMBER, '!')),
            State::Done => Some((GREEN, '\u{E73E}')),
            _ => None,
        };
        if let Some((bc, g)) = badge {
            let (bx, by) = (tile.r() - 2.0, tile.b() - 2.0);
            c.fill_circle(bx, by, 8.5, Color::BLACK.alpha(a));
            c.fill_circle(bx, by, 7.0, bc.alpha(a));
            let br = Rect::new(bx - 7.0, by - 7.0, 14.0, 14.0);
            if g == '!' {
                c.text("!", br, Font::ui(11.0).bold().center(), Color::BLACK.alpha(a));
            } else {
                c.icon(g, br, 8.0, Color::BLACK.alpha(a));
            }
        }
        // Right column: elapsed, folder.
        let right_w = 130.0;
        let rx = rr.r() - 12.0 - right_w;
        c.text(&fmt_elapsed(s.elapsed(now)), Rect::new(rx, rr.y + 6.0, right_w, 20.0), Font::mono(12.0).right(), p.fg.alpha(a));
        let folder = s.folder();
        if !folder.is_empty() {
            let fw = c.measure(folder, Font::ui(12.0)).0.min(right_w - 18.0);
            c.text(folder, Rect::new(rr.r() - 12.0 - fw, rr.y + 27.0, fw + 1.0, 20.0), Font::ui(12.0).right(), p.fg2.alpha(a));
            c.icon('\u{E8B7}', Rect::new(rr.r() - 12.0 - fw - 18.0, rr.y + 27.0, 14.0, 20.0), 11.0, p.fg2.alpha(a));
        }
        // Title + status line.
        let tx = tile.r() + 12.0;
        let tw = rx - tx - 8.0;
        let title = if s.title.is_empty() { agent_name(s) } else { s.title.clone() };
        c.text(&title, Rect::new(tx, rr.y + 5.0, tw, 22.0), Font::ui(14.0).semibold(), p.fg.alpha(a));
        let (glyph, line, tone) = status_line(s, now);
        let lc = match tone {
            Tone::Amber => AMBER,
            Tone::Green => GREEN,
            Tone::Plain => p.fg2,
        };
        c.icon(glyph, Rect::new(tx, rr.y + 27.0, 14.0, 20.0), 11.0, lc.alpha(a));
        c.text(&line, Rect::new(tx + 18.0, rr.y + 27.0, tw - 18.0, 20.0), Font::ui(12.5), lc.alpha(a));
        // Working: a thin line sweeping along the bottom edge.
        if s.state == State::Working {
            let (x0, x1, y) = (rr.x + 14.0, rr.r() - 14.0, rr.b() - 1.5);
            if self.reduce_motion {
                c.line(x0, y, x1, y, 2.0, col.alpha(0.5 * a));
            } else {
                let seg = (x1 - x0) * 0.3;
                let ph = (c.time * 0.55).fract() as f32;
                let s0 = (x0 - seg + (x1 - x0 + seg) * ph).max(x0);
                let s1 = (x0 + (x1 - x0 + seg) * ph).min(x1);
                if s1 > s0 {
                    c.line(s0, y, s1, y, 2.0, col.alpha(0.9 * a));
                }
            }
        }
    }
}

/// The Windows "notification" sound, asynchronously (never blocks the UI thread).
fn play_sound() {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};
    unsafe {
        let _ = PlaySoundW(windows::core::w!("Notification.Default"), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
    }
}

impl Tab for AgentsTab {
    fn id(&self) -> &'static str {
        "agents"
    }
    fn icon(&self) -> char {
        '\u{E756}'
    }
    fn title(&self) -> &'static str {
        "tab.agents"
    }
    fn enabled(&self, s: &crate::settings::Settings) -> bool {
        s.agents.tab
    }
    fn size(&self) -> (f32, f32) {
        (W, self.base_h() + super::agents_usage::height())
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Agent(a) => self.on_agent(ctx, a),
            Event::Timer(DONE) => {
                let keys = std::mem::take(&mut self.pending_done);
                let done: Vec<Session> = self.sessions.list.iter().filter(|s| s.state == State::Done && keys.contains(&s.key)).cloned().collect();
                if let Some(s) = done.iter().max_by_key(|s| s.updated) {
                    self.notice(ctx, s, false);
                }
            }
            Event::Timer(TICK) => {
                if self.visible {
                    ctx.request_frame();
                }
            }
            Event::SettingsChanged(p) if crate::settings::touched(p, "agents") => self.update_pill(ctx),
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            self.reduce_motion = crate::gfx::anim::reduce_motion(ctx.settings());
            if self.sessions.prune(Instant::now()) {
                self.update_pill(ctx);
            }
            self.page = self.page.min(self.pages() - 1);
        } else {
            self.hover = None;
        }
        self.sync_tick(ctx);
        super::agents_usage::tab_shown(ctx, visible);
    }

    fn animating(&self) -> bool {
        self.visible && !self.reduce_motion && self.sessions.visible().iter().skip(self.page * PER_PAGE).take(PER_PAGE).any(|s| s.state == State::Working)
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        self.hits.clear();
        let p = c.pal;
        let now = Instant::now();
        let uh = super::agents_usage::height();
        if uh > 0.0 {
            super::agents_usage::draw(c, Rect::new(r.x + 14.0, r.y + self.base_h(), W - 28.0, uh), a);
        }
        if self.sessions.visible().is_empty() {
            c.icon('\u{E756}', Rect::new(r.x, r.y + 14.0, W, 32.0), 24.0, p.fg3.alpha(a));
            c.text(t("agents.empty"), Rect::new(r.x + 20.0, r.y + 50.0, W - 40.0, 22.0), Font::ui(14.0).semibold().center(), p.fg.alpha(a));
            c.text(t("agents.empty_hint"), Rect::new(r.x + 20.0, r.y + 74.0, W - 40.0, 20.0), Font::ui(12.5).center(), p.fg2.alpha(a));
            return;
        }
        self.draw_header(c, r, a);
        let rows: Vec<Session> = self.sessions.visible().into_iter().skip(self.page * PER_PAGE).take(PER_PAGE).cloned().collect();
        for (i, s) in rows.iter().enumerate() {
            let rr = Self::row_rect(r, i);
            self.draw_row(c, s, rr, self.hover == Some(Hit::Row(i)), a, now);
            self.hits.push((Hit::Row(i), rr));
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let hit = if p.kind == PointerKind::Leave { None } else { self.hits.iter().find(|(_, r)| r.contains(p.x, p.y)).map(|(h, _)| *h) };
        let mut redraw = hit != self.hover;
        self.hover = hit;
        if p.kind == PointerKind::Up {
            match hit {
                Some(Hit::Pager) => {
                    self.page = (self.page + 1) % self.pages();
                    redraw = true;
                }
                Some(Hit::Clear) => {
                    self.sessions.clear_done();
                    self.page = self.page.min(self.pages() - 1);
                    self.update_pill(ctx);
                    self.sync_tick(ctx);
                    redraw = true;
                }
                Some(Hit::Row(i)) => {
                    let target = self.sessions.visible().get(self.page * PER_PAGE + i).map(|s| (s.hwnd, s.pid));
                    if let Some((hwnd, pid)) = target
                        && procs::focus(hwnd, pid)
                    {
                        ctx.island.close();
                    }
                }
                None => {}
            }
        }
        redraw
    }

    fn wheel(&mut self, ctx: &mut Ctx, d: f32) -> bool {
        let pages = self.pages();
        if pages < 2 || d == 0.0 {
            return false;
        }
        self.page = if d < 0.0 { (self.page + 1).min(pages - 1) } else { self.page.saturating_sub(1) };
        ctx.request_frame();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::AgentEvent;

    #[test]
    fn status_lines() {
        let now = Instant::now();
        let mut m = Sessions::default();
        let ev = |kind: &str| AgentEvent { agent: "claude".into(), session: "1".into(), kind: kind.into(), tool: "Bash".into(), ..Default::default() };
        m.apply(&ev("prompt"), now);
        m.apply(&ev("needs_input"), now);
        // Wording depends on the language other tests switch; check the parts that do not.
        let (g, line, tone) = status_line(&m.list[0], now);
        assert!(g == '\u{EA8F}' && line.contains("Bash") && tone == Tone::Amber);
        m.apply(&ev("done"), now);
        let (g, soon, tone) = status_line(&m.list[0], now + Duration::from_secs(5));
        assert!(g == '\u{E73E}' && tone == Tone::Green && !soon.contains("5m"));
        assert!(status_line(&m.list[0], now + Duration::from_secs(300)).1.contains("5m"));
        assert_eq!(agent_name(&m.list[0]), "Claude Code");
        m.list[0].host = "t3".into();
        assert_eq!(agent_name(&m.list[0]), "T3 Code");
    }
}
