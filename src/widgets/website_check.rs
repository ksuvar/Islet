//! Website check: up to three sites from `widgets.sites` ("example.com, https://status.example.org"),
//! each asked once a minute (HEAD, GET when HEAD is refused), only while visible. Shows status and
//! response time.

use super::Widget;
use super::http;
use super::kit::{self, Job, PAD, Refresh};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::time::Duration;

const TAG: &str = "wb.sites";

/// "example.com, http://x.org/health" -> up to three http(s) URLs.
pub fn parse_sites(s: &str) -> Vec<String> {
    s.split([',', ';', ' ', '\n', '\t'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(|x| if x.contains("://") { x.to_string() } else { format!("https://{x}") })
        .filter(|u| http::split(u).is_some())
        .take(3)
        .collect()
}

/// Host shown for a URL.
pub fn host(url: &str) -> &str {
    http::split(url).map_or(url, |(_, h, _, _)| h.strip_prefix("www.").unwrap_or(h))
}

/// (status, ms) or `None` when unreachable.
type Check = Option<(u16, u32)>;

fn check(url: &str) -> Check {
    let r = http::get(url, true).ok()?;
    if r.status == 405 || r.status == 501 {
        let g = http::get(url, false).ok()?;
        return Some((g.status, g.ms));
    }
    Some((r.status, r.ms))
}

pub struct WebsiteCheck {
    sites: Vec<String>,
    results: Vec<Check>,
    job: Job<Vec<Check>>,
    refresh: Refresh,
}

impl Default for WebsiteCheck {
    fn default() -> Self {
        Self { sites: Vec::new(), results: Vec::new(), job: Job::default(), refresh: Refresh::new(TAG, Duration::from_secs(60)) }
    }
}

impl WebsiteCheck {
    fn fetch(&mut self, ctx: &Ctx) {
        let sites = self.sites.clone();
        if !sites.is_empty() {
            self.job.run(ctx, TAG, move || sites.iter().map(|s| check(s)).collect());
        }
    }
}

impl Widget for WebsiteCheck {
    fn id(&self) -> &'static str {
        "website_check"
    }
    fn name(&self) -> &'static str {
        "wb.website_check"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.sites = parse_sites(&ctx.settings().widgets.sites);
        if self.refresh.shown(ctx, visible) {
            self.fetch(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some(res) = self.job.take(ev, TAG) {
            self.results = res;
            self.refresh.mark();
            ctx.request_frame();
        }
        if self.refresh.fired(ev) {
            self.fetch(ctx);
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.sites")
        {
            let s = parse_sites(&ctx.settings().widgets.sites);
            if s != self.sites {
                self.sites = s;
                self.results.clear();
                if self.refresh.visible {
                    self.fetch(ctx);
                }
                ctx.request_frame();
            }
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, t("wb.website_check"), alpha);
        if self.sites.is_empty() {
            kit::status(c, r, t("wb.sites.setup"), alpha);
            return;
        }
        let w = r.w - 2.0 * PAD;
        for (i, site) in self.sites.iter().enumerate() {
            let y = r.y + 30.0 + i as f32 * 26.0;
            let res = self.results.get(i).copied();
            let (dot, right) = match res {
                None => (c.pal.fg3, String::new()),
                Some(None) => (Color::rgb(0xE5534B), t("wb.sites.down").to_string()),
                Some(Some((s, ms))) if s < 400 => (Color::rgb(0x3FB950), format!("{ms} ms")),
                Some(Some((s, _))) if s < 500 => (Color::rgb(0xE3A008), s.to_string()),
                Some(Some((s, _))) => (Color::rgb(0xE5534B), s.to_string()),
            };
            c.fill_circle(r.x + PAD + 4.0, y + 11.0, 4.0, dot.alpha(alpha));
            c.text(host(site), Rect::new(r.x + PAD + 14.0, y, w - 14.0 - 56.0, 22.0), Font::ui(13.0), c.pal.fg.alpha(alpha));
            c.text(&right, Rect::new(r.r() - PAD - 56.0, y, 56.0, 22.0), Font::ui(11.0).right(), c.pal.fg2.alpha(alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sites() {
        assert_eq!(
            parse_sites("example.com, http://x.org/health; a.dev b.dev"),
            vec!["https://example.com", "http://x.org/health", "https://a.dev"]
        );
        assert!(parse_sites("").is_empty());
        assert!(parse_sites("ftp://files.example.com").is_empty());
        assert_eq!(host("https://www.example.com/x"), "example.com");
        assert_eq!(host("http://x.org:8080/health"), "x.org");
    }
}
