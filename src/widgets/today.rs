//! Today: the date, this month as a mini calendar, and the next events from `widgets.calendar_ics` (an
//! https/webcal link or a .ics file). The feed is fetched on a short-lived thread when the widget is shown
//! and the copy is older than 15 minutes; nothing runs while it is hidden.

use super::Widget;
use super::ics::{self, Event as Ev};
use super::time::{self, Dt};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::TimeFormat;
use std::cell::RefCell;
use std::time::{Duration, Instant};

const FRESH: Duration = Duration::from_secs(15 * 60);
const MAX: usize = 4 << 20;

/// The shared feed copy (every Today instance reads it).
#[derive(Default)]
struct Feed {
    src: String,
    events: Vec<Ev>,
    fetched: Option<Instant>,
    pending: bool,
    error: bool,
}

thread_local! {
    static FEED: RefCell<Feed> = RefCell::new(Feed::default());
}

fn fetch(ctx: &Ctx, src: &str) {
    let fresh = FEED.with(|f| {
        let f = f.borrow();
        f.src == src && (f.pending || f.fetched.is_some_and(|t| t.elapsed() < FRESH))
    });
    if fresh || src.trim().is_empty() {
        return;
    }
    FEED.with(|f| {
        let mut f = f.borrow_mut();
        if f.src != src {
            *f = Feed { src: src.to_string(), ..Default::default() };
        }
        f.pending = true;
    });
    let (tx, src) = (ctx.sender.clone(), src.to_string());
    let _ = std::thread::Builder::new().name("ics".into()).spawn(move || {
        let v = match super::http_get::fetch_text(&src, MAX) {
            Ok(text) => serde_json::json!({ "src": src, "text": text }),
            Err(e) => {
                crate::log_warn!("today: calendar fetch failed: {e}");
                serde_json::json!({ "src": src, "error": e })
            }
        };
        tx.send(Event::Custom("today.ics", v));
    });
}

fn received(v: &serde_json::Value) {
    FEED.with(|f| {
        let mut f = f.borrow_mut();
        if v["src"].as_str() != Some(f.src.as_str()) || !f.pending {
            return; // stale answer, or another instance already took it
        }
        f.pending = false;
        f.fetched = Some(Instant::now());
        match v["text"].as_str() {
            Some(text) => {
                f.events = ics::parse(text, &time::utc_to_local);
                f.error = false;
            }
            None => f.error = true,
        }
    });
}

#[derive(Default)]
pub struct Today {
    src: String,
    tf: TimeFormat,
    visible: bool,
}

impl Widget for Today {
    fn id(&self) -> &'static str {
        "today"
    }
    fn name(&self) -> &'static str {
        "w.today.name"
    }
    fn size(&self) -> (f32, f32) {
        super::WIDE
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if crate::settings::touched(p, "widgets") => {
                let w = &ctx.settings().widgets;
                (self.src, self.tf) = (w.calendar_ics.trim().to_string(), w.time_format);
                if self.visible {
                    fetch(ctx, &self.src);
                }
            }
            Event::Custom("today.ics", v) => received(v),
            // Hosts tick while a widget is visible (tab: 1 s, desktop: each minute); refetch once stale.
            Event::Timer(_) if self.visible => fetch(ctx, &self.src),
            _ => {}
        }
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.visible = visible;
        if visible {
            fetch(ctx, &self.src);
        }
    }

    fn stamp(&self) -> u64 {
        let feed = FEED.with(|f| {
            let f = f.borrow();
            (f.events.len(), f.pending, f.error, f.fetched.map(|t| t.elapsed().as_secs() / 900))
        });
        super::hash_of(&(super::minute_stamp(), feed, &self.src))
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let now = time::now_local();

        // Date block.
        let x0 = r.x + 16.0;
        c.text(&now.d.to_string(), Rect::new(x0, r.y + 10.0, 80.0, 50.0), Font::display(44.0), p.fg.alpha(a));
        c.text(&time::date_fmt(now, "dddd"), Rect::new(x0, r.y + 60.0, 92.0, 18.0), Font::ui(13.0).semibold(), p.fg.alpha(a));
        c.text(&time::date_fmt(now, "MMMM"), Rect::new(x0, r.y + 77.0, 92.0, 16.0), Font::ui(12.0), p.fg2.alpha(a));
        let week = t("w.today.week").replace("{n}", &now.iso_week().to_string());
        c.text(&week, Rect::new(x0, r.y + 93.0, 92.0, 14.0), Font::ui(10.0), p.fg3.alpha(a));

        // Month grid, Monday first.
        let (gx, gy, cw, ch) = (r.x + 112.0, r.y + 8.0, 24.0, 14.0);
        let monday = Dt::date(2024, 1, 1); // a Monday
        for i in 0..7 {
            let name: String = time::date_fmt(monday.add_days(i), "ddd").chars().take(2).collect();
            c.text(&name, Rect::new(gx + i as f32 * cw, gy, cw, ch), Font::ui(9.0).semibold().center(), p.fg3.alpha(a));
        }
        let first = Dt::date(now.y, now.mo, 1);
        let lead = first.weekday();
        for d in 1..=time::days_in_month(now.y, now.mo) {
            let cell = lead + d - 1;
            let cr = Rect::new(gx + (cell % 7) as f32 * cw, gy + ch + 2.0 + (cell / 7) as f32 * ch, cw, ch);
            let today = d == now.d;
            if today {
                c.fill_rrect(cr.center_square(ch + 1.0), (ch + 1.0) / 2.0, p.accent.alpha(a));
            }
            let ink = if today { super::text::ink_on(p.accent) } else if cell % 7 >= 5 { p.fg2 } else { p.fg };
            c.text(&d.to_string(), cr, Font::ui(10.0).center(), ink.alpha(a));
        }

        // Next events.
        let ex = gx + 7.0 * cw + 14.0;
        let ew = r.r() - ex - 12.0;
        c.line(ex - 7.0, r.y + 12.0, ex - 7.0, r.b() - 12.0, 1.0, p.hairline.alpha(a));
        let (events, pending, error) = FEED.with(|f| {
            let f = f.borrow();
            (ics::upcoming(&f.events, now, 14, 4), f.pending, f.error)
        });
        if events.is_empty() {
            let msg = match () {
                _ if self.src.is_empty() => t("w.today.no_calendar"),
                _ if pending => t("w.today.loading"),
                _ if error => t("w.today.error"),
                _ => t("w.today.no_events"),
            };
            super::text::wrapped(c, msg, Rect::new(ex, r.y + 14.0, ew, r.h - 28.0), 12.0, 400, p.fg2.alpha(a));
            return;
        }
        for (i, e) in events.iter().enumerate() {
            let y = r.y + 10.0 + i as f32 * 24.0;
            let when = if e.all_day {
                if e.start.day_start() <= now.day_start() { t("w.today.all_day").to_string() } else { time::date_fmt(e.start, "ddd") }
            } else if e.start.day_start() == now.day_start() {
                time::hm(e.start, self.tf)
            } else {
                format!("{} {}", time::date_fmt(e.start, "ddd"), time::hm(e.start, self.tf))
            };
            let tw = 74.0;
            c.fill_rrect(Rect::new(ex, y + 4.0, 3.0, 14.0), 1.5, p.accent.alpha(a));
            c.text(&when, Rect::new(ex + 9.0, y, tw, 22.0), Font::ui(11.0), p.fg2.alpha(a));
            c.text(&e.summary, Rect::new(ex + 9.0 + tw, y, ew - tw - 9.0, 22.0), Font::ui(12.0).semibold(), p.fg.alpha(a));
        }
    }
}
