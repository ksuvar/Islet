//! Downloads live activity (priority 10): while a browser downloads into the Downloads folder the pill shows
//! the file and how much has arrived; a finished download says so in a notice. Fed by `services::downloads`.

use crate::app::{Ctx, Feature};
use crate::event::{Event, Notice};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::activity::Activity;

/// "12.4 MB".
pub fn fmt_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{b} B") } else { format!("{v:.1} {}", UNITS[u]) }
}

struct DownloadPill {
    name: String,
    bytes: u64,
    more: usize,
}

impl Activity for DownloadPill {
    fn priority(&self) -> u8 {
        10
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let pad = r.h / 2.0;
        let col = if p.accent == Color::WHITE { p.fg } else { p.accent };
        c.icon('\u{E896}', Rect::new(r.x + pad - 8.0, r.y, 24.0, r.h), 14.0, col);
        let size = if self.more > 0 { format!("+{} · {}", self.more, fmt_bytes(self.bytes)) } else { fmt_bytes(self.bytes) };
        let f = Font::mono(11.0).right();
        let sw = c.measure(&size, f).0 + 4.0;
        c.text(&size, Rect::new(r.r() - pad - sw + 4.0, r.y, sw, r.h), f, p.fg2);
        let x = r.x + pad + 20.0;
        c.text(&self.name, Rect::new(x, r.y, r.r() - pad - sw - x - 4.0, r.h), Font::ui(12.0), p.fg);
    }
}

#[derive(Default)]
pub struct Downloads {
    shown: bool,
}

impl Feature for Downloads {
    fn id(&self) -> &'static str {
        "downloads"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        let Event::Custom("downloads", v) = ev else { return };
        let active: Vec<(String, u64)> = serde_json::from_value(v["active"].clone()).unwrap_or_default();
        match active.first() {
            Some((name, bytes)) => {
                let (name, bytes) = (name.clone(), *bytes);
                ctx.island.set_activity("downloads", Box::new(DownloadPill { name, bytes, more: active.len() - 1 }));
                self.shown = true;
            }
            None if self.shown => {
                ctx.island.clear_activity("downloads");
                self.shown = false;
            }
            None => {}
        }
        if let Some(done) = v["done"].as_str() {
            ctx.island.push_notice(Notice {
                id: format!("downloads.{done}"),
                icon: '\u{E896}',
                title: t("downloads.done").into(),
                body: done.into(),
                ms: 3000,
                tab: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bytes() {
        assert_eq!(super::fmt_bytes(999), "999 B");
        assert_eq!(super::fmt_bytes(1536), "1.5 KB");
        assert_eq!(super::fmt_bytes(13_000_000), "12.4 MB");
    }
}
