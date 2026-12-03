//! Plan limits of coding agents at the bottom of the Agents tab: per provider a name line (with "updated
//! 2 h ago" once the numbers are old) and one line per window with a thin bar, percent and time to reset
//! (amber from 80 %, red from 95 %; nothing when there is no data). With `agents.limits_on_pill` also a small
//! pill activity (priority 5, so music, timers and agents win).
//! Data comes from `services::agents::usage`. Claude Code pushes its numbers (`Event::Custom("agents.usage")`);
//! the Codex log is read off the UI thread at most once a minute, only while the tab is visible, or while the
//! pill option is on and the island is not hidden (`island.hidden`). The pill is only re-set when a shown
//! percent changes, so no extra frames. The block's height depends only on the data, not on the clock: a
//! window that has reset stays as "Reset" until new numbers come.

use crate::app::{Ctx, Feature};
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::activity::Activity;
use crate::services::agents::display_name;
use crate::services::agents::usage::{self, Limits};
use std::cell::RefCell;

const TIMER: &str = "agents.usage";
/// Provider name line and window line heights.
const HEAD: f32 = 20.0;
const LINE: f32 = 18.0;
/// Numbers older than this show their age.
const STALE: i64 = 5 * 60;
const AMBER: Color = Color::rgb(0xFFB900);
const RED: Color = Color::rgb(0xFF6B6B);

#[derive(Default)]
struct State {
    claude: Limits,
    codex: Limits,
    /// The Agents tab is on screen.
    tab: bool,
    /// What the pill shows now: (provider, whole percent).
    pill: Option<Vec<(&'static str, u32)>>,
}

thread_local! {
    // UI thread only: the feature below updates it, the Agents tab draws from it.
    static STATE: RefCell<State> = RefCell::default();
}

/// Providers with data (windows that have reset included, so the height does not change with time).
fn rows() -> Vec<(&'static str, Limits)> {
    STATE.with_borrow(|s| [("claude", &s.claude), ("codex", &s.codex)].into_iter().filter(|(_, l)| !l.windows.is_empty()).map(|(id, l)| (id, l.clone())).collect())
}

fn tone(used: f32, base: Color) -> Color {
    match usage::level(used) {
        0 => base,
        1 => AMBER,
        _ => RED,
    }
}

fn label(minutes: u32) -> String {
    match minutes {
        0 => String::new(),
        10080 => t("usage.weekly").into(),
        m if m % 1440 == 0 => t("usage.days").replace("{n}", &(m / 1440).to_string()),
        m if m % 60 == 0 => t("usage.hours").replace("{n}", &(m / 60).to_string()),
        m => t("usage.minutes").replace("{n}", &m.to_string()),
    }
}

fn until(secs: i64) -> String {
    let (d, h, m) = usage::split(secs);
    let key = if d > 0 { "usage.dur_dh" } else if h > 0 { "usage.dur_hm" } else { "usage.dur_m" };
    t(key).replace("{d}", &d.to_string()).replace("{h}", &h.to_string()).replace("{m}", &m.to_string())
}

fn block_height(rows: &[(&'static str, Limits)]) -> f32 {
    match rows.len() {
        0 => 0.0,
        _ => 8.0 + rows.iter().map(|(_, l)| HEAD + l.windows.len() as f32 * LINE).sum::<f32>(),
    }
}

/// Height of the limits block under the sessions (0 = nothing to show).
pub fn height() -> f32 {
    block_height(&rows())
}

/// Draws the limits block into `r` (full tab width, `height()` tall).
pub fn draw(c: &mut Canvas, r: Rect, a: f32) {
    let now = usage::now();
    let p = c.pal;
    c.line(r.x, r.y + 2.0, r.r(), r.y + 2.0, 1.0, p.hairline.alpha(a));
    let mut y = r.y + 8.0;
    let (label_w, text_w) = (64.0, 132.0);
    for (id, l) in rows() {
        c.text(&display_name(id), Rect::new(r.x, y, r.w * 0.6, HEAD), Font::ui(12.5).semibold(), p.fg.alpha(a));
        if now - l.at >= STALE {
            let age = t("usage.updated").replace("{t}", &until(now - l.at));
            c.text(&age, Rect::new(r.x, y, r.w, HEAD), Font::ui(11.5).right(), p.fg3.alpha(a));
        }
        y += HEAD;
        for w in &l.windows {
            let live = w.resets_at.is_none_or(|at| at > now);
            c.text(&label(w.minutes), Rect::new(r.x, y, label_w - 4.0, LINE), Font::ui(12.0), p.fg2.alpha(a));
            let (bx0, bx1, by) = (r.x + label_w, r.r() - text_w - 10.0, y + LINE / 2.0);
            c.line(bx0, by, bx1, by, 3.0, p.fg3.alpha(0.35 * a));
            let f = (w.used / 100.0).clamp(0.0, 1.0);
            if live && f > 0.0 {
                c.line(bx0, by, bx0 + (bx1 - bx0) * f, by, 3.0, tone(w.used, p.accent).alpha(a));
            }
            let (text, col) = match (live, w.resets_at) {
                (false, _) => (t("usage.reset").to_string(), p.fg3),
                (true, Some(at)) => (format!("{:.0}% · {}", w.used, until(at - now)), tone(w.used, p.fg)),
                (true, None) => (format!("{:.0}%", w.used), tone(w.used, p.fg)),
            };
            c.text(&text, Rect::new(r.r() - text_w, y, text_w, LINE), Font::ui(12.0).right(), col.alpha(a));
            y += LINE;
        }
    }
}

/// The Agents tab became visible or hidden.
pub fn tab_shown(ctx: &mut Ctx, visible: bool) {
    STATE.with_borrow_mut(|s| s.tab = visible);
    sync(ctx);
}

/// Starts or stops the once-a-minute refresh to match the settings, the tab and the island's visibility.
fn sync(ctx: &mut Ctx) {
    let a = &ctx.settings().agents;
    let (on, pill) = (a.limits, a.limits && a.limits_on_pill);
    if !on {
        STATE.with_borrow_mut(|s| (s.claude, s.codex) = Default::default());
    }
    let tab = STATE.with_borrow(|s| s.tab);
    let want = on && (tab || (pill && !ctx.island.is_hidden()));
    if want && (!ctx.timers.is_set(TIMER) || tab) {
        if !ctx.timers.is_set(TIMER) {
            ctx.timers.set(TIMER, 60_000, true);
        }
        usage::codex(ctx.sender.clone());
    } else if !want {
        ctx.timers.kill(TIMER);
    }
    update_pill(ctx);
}

/// New numbers arrived: redraw the tab, update the pill.
fn changed(ctx: &mut Ctx) {
    update_pill(ctx);
    if STATE.with_borrow(|s| s.tab) {
        ctx.request_frame();
    }
}

/// The pill's content: providers with data and their most used window, whole percent.
fn pill_content(on: bool, now: i64) -> Option<Vec<(&'static str, u32)>> {
    let v: Vec<(&'static str, u32)> = STATE.with_borrow(|s| [("claude", &s.claude), ("codex", &s.codex)].into_iter().filter_map(|(id, l)| Some((id, l.peak(now)?.round() as u32))).collect());
    (on && !v.is_empty()).then_some(v)
}

fn update_pill(ctx: &mut Ctx) {
    let a = &ctx.settings().agents;
    let next = pill_content(a.limits && a.limits_on_pill, usage::now());
    if STATE.with_borrow(|s| s.pill == next) {
        return;
    }
    match &next {
        Some(v) => ctx.island.set_activity("agents.usage", Box::new(UsagePill(v.clone()))),
        None => ctx.island.clear_activity("agents.usage"),
    }
    STATE.with_borrow_mut(|s| s.pill = next);
}

struct UsagePill(Vec<(&'static str, u32)>);

impl Activity for UsagePill {
    fn priority(&self) -> u8 {
        5
    }
    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let max = self.0.iter().map(|x| x.1).max().unwrap_or(0);
        if r.w < r.h * 2.0 {
            // Upright side pill: the highest percent only.
            c.text(&format!("{max}%"), r, Font::ui(11.0).semibold().center(), tone(max as f32, p.fg));
            return;
        }
        let f = Font::ui(12.0).semibold();
        let parts: Vec<(String, Color)> = self.0.iter().map(|(id, v)| (format!("{} {v}%", short(id)), tone(*v as f32, p.fg))).collect();
        let gap = 14.0;
        let total = 20.0 + parts.iter().map(|(s, _)| c.measure(s, f).0 + gap).sum::<f32>() - gap;
        let mut x = r.cx() - total / 2.0;
        c.icon('\u{EC4A}', Rect::new(x, r.y, 14.0, r.h), 12.0, tone(max as f32, p.fg2));
        x += 20.0;
        for (s, col) in &parts {
            let w = c.measure(s, f).0;
            c.text(s, Rect::new(x, r.y, w + 2.0, r.h), f, *col);
            x += w + gap;
        }
    }
}

/// Short provider name for the pill (factual product names).
fn short(id: &str) -> &'static str {
    match id {
        "claude" => "Claude",
        _ => "Codex",
    }
}

/// Keeps the pill and the refresh timer going while the tab is closed.
#[derive(Default)]
pub struct Usage;

impl Feature for Usage {
    fn id(&self) -> &'static str {
        "agents.usage"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::Custom("agents.usage", v) if ctx.settings().agents.limits => {
                if let Some(l) = usage::from_claude(v, usage::now()) {
                    STATE.with_borrow_mut(|s| s.claude = l);
                    changed(ctx);
                }
            }
            Event::Custom(usage::CODEX_EVENT, v) if ctx.settings().agents.limits => {
                let l: Limits = serde_json::from_value::<Option<Limits>>(v.clone()).ok().flatten().unwrap_or_default();
                STATE.with_borrow_mut(|s| s.codex = l);
                changed(ctx);
            }
            Event::Timer(TIMER) => usage::codex(ctx.sender.clone()),
            Event::Custom("island.hidden", _) => sync(ctx),
            Event::SettingsChanged(p) if crate::settings::touched(p, "agents") => sync(ctx),
            _ => {}
        }
    }

    fn shutdown(&mut self, ctx: &mut Ctx) {
        ctx.timers.kill(TIMER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::agents::usage::Window;

    #[test]
    fn pill_follows_data_and_setting() {
        STATE.with_borrow_mut(|s| {
            s.codex = Limits { windows: vec![Window { minutes: 300, used: 42.4, resets_at: Some(100) }, Window { minutes: 10080, used: 80.6, resets_at: None }], at: 0 };
            s.claude = Limits::default();
        });
        assert_eq!(pill_content(true, 0), Some(vec![("codex", 81)]));
        assert_eq!(pill_content(false, 0), None);
        // After the 5 h reset the pill shows the weekly window; the tab keeps both lines (same height).
        assert_eq!(pill_content(true, 200), Some(vec![("codex", 81)]));
        assert_eq!(rows()[0].1.windows.len(), 2);
        assert_eq!(height(), 8.0 + HEAD + 2.0 * LINE);
        assert_eq!(block_height(&[]), 0.0);
        assert_eq!(tone(81.0, Color::WHITE), AMBER);
        assert_eq!(tone(96.0, Color::WHITE), RED);
    }
}
