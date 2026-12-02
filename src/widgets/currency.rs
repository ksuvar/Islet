//! Currency (ECB daily reference rates, no key): `widgets.currencies` = "USD: EUR, INR" (base, then up to
//! three others). Cross rates go through EUR. Refreshes every 6 h, only while visible.

use super::Widget;
use super::http;
use super::kit::{self, Job, PAD, Refresh};
use super::weather::unavailable;
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::collections::HashMap;
use std::time::Duration;

const TAG: &str = "wb.currency";
const URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml";

/// "USD: EUR, INR" -> ("USD", ["EUR", "INR"]); at most three targets, upper-cased, 3-letter codes only.
pub fn parse_setting(s: &str) -> Option<(String, Vec<String>)> {
    let mut codes = s
        .split([':', ',', ' ', ';', '/'])
        .map(|c| c.trim().to_ascii_uppercase())
        .filter(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_alphabetic()));
    let base = codes.next()?;
    let mut out: Vec<String> = Vec::new();
    for c in codes {
        if c != base && !out.contains(&c) && out.len() < 3 {
            out.push(c);
        }
    }
    (!out.is_empty()).then_some((base, out))
}

/// Rates per 1 EUR (EUR itself = 1) and the reference date from the ECB daily XML.
pub fn parse_ecb(xml: &str) -> Option<(String, HashMap<String, f64>)> {
    fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
        let i = tag.find(&format!("{name}="))? + name.len() + 1;
        let q = tag[i..].chars().next()?;
        let rest = &tag[i + 1..];
        Some(&rest[..rest.find(q)?])
    }
    let mut date = String::new();
    let mut rates = HashMap::from([("EUR".to_string(), 1.0)]);
    for tag in xml.split("<Cube").skip(1) {
        let tag = &tag[..tag.find('>').unwrap_or(tag.len())];
        if let Some(d) = attr(tag, "time") {
            date = d.to_string();
        }
        if let (Some(c), Some(r)) = (attr(tag, "currency"), attr(tag, "rate").and_then(|r| r.parse::<f64>().ok()))
            && r > 0.0
        {
            rates.insert(c.to_string(), r);
        }
    }
    (rates.len() > 1).then_some((date, rates))
}

/// Value of 1 `base` in `to`.
pub fn cross(rates: &HashMap<String, f64>, base: &str, to: &str) -> Option<f64> {
    Some(rates.get(to)? / rates.get(base)?)
}

pub struct Currency {
    pair: Option<(String, Vec<String>)>,
    data: Option<(String, HashMap<String, f64>)>,
    err: Option<String>,
    job: Job<Result<(String, HashMap<String, f64>), String>>,
    refresh: Refresh,
}

impl Default for Currency {
    fn default() -> Self {
        Self { pair: None, data: None, err: None, job: Job::default(), refresh: Refresh::new(TAG, Duration::from_secs(6 * 3600)) }
    }
}

impl Currency {
    fn fetch(&mut self, ctx: &Ctx) {
        if self.pair.is_some() {
            self.job.run(ctx, TAG, || {
                let b = http::get_cached(URL, Duration::from_secs(3600)).map_err(unavailable)?;
                parse_ecb(&String::from_utf8_lossy(&b)).ok_or_else(|| unavailable("currency: bad data".into()))
            });
        }
    }
}

impl Widget for Currency {
    fn id(&self) -> &'static str {
        "currency"
    }
    fn name(&self) -> &'static str {
        "wb.currency"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.pair = parse_setting(&ctx.settings().widgets.currencies);
        if self.refresh.shown(ctx, visible) {
            self.fetch(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some(res) = self.job.take(ev, TAG) {
            match res {
                Ok(d) => {
                    self.data = Some(d);
                    self.err = None;
                    self.refresh.mark();
                }
                Err(e) => self.err = Some(e),
            }
            ctx.request_frame();
        }
        if self.refresh.fired(ev) {
            self.fetch(ctx);
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.currencies")
        {
            self.pair = parse_setting(&ctx.settings().widgets.currencies);
            if self.refresh.visible && self.data.is_none() {
                self.fetch(ctx);
            }
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let Some((base, to)) = &self.pair else {
            kit::caption(c, r, t("wb.currency"), alpha);
            kit::status(c, r, t("wb.currency.setup"), alpha);
            return;
        };
        kit::caption(c, r, &format!("1 {base}"), alpha);
        let Some((date, rates)) = &self.data else {
            kit::status(c, r, self.err.as_deref().unwrap_or(t("wb.loading")), alpha);
            return;
        };
        let w = r.w - 2.0 * PAD;
        for (i, code) in to.iter().enumerate() {
            let y = r.y + 30.0 + i as f32 * 24.0;
            c.text(code, Rect::new(r.x + PAD, y, 40.0, 22.0), Font::ui(13.0).semibold(), c.pal.fg2.alpha(alpha));
            let v = cross(rates, base, code).map_or("—".to_string(), kit::num);
            c.text(&v, Rect::new(r.x + PAD + 40.0, y, w - 40.0, 22.0), Font::display(17.0).weight(500).right(), c.pal.fg.alpha(alpha));
        }
        c.text(&format!("ECB · {date}"), Rect::new(r.x + PAD, r.b() - PAD - 12.0, w, 14.0), Font::ui(10.0), c.pal.fg3.alpha(alpha));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_currency_setting() {
        assert_eq!(parse_setting("USD: EUR, INR"), Some(("USD".into(), vec!["EUR".into(), "INR".into()])));
        assert_eq!(parse_setting("try:usd,eur,gbp,jpy"), Some(("TRY".into(), vec!["USD".into(), "EUR".into(), "GBP".into()])));
        assert_eq!(parse_setting("EUR"), None);
        assert_eq!(parse_setting(""), None);
        assert_eq!(parse_setting("USD: USD, EURO, GBP"), Some(("USD".into(), vec!["GBP".into()])));
    }

    #[test]
    fn parses_ecb_xml() {
        let xml = "<?xml version=\"1.0\"?><gesmes:Envelope><Cube>\n<Cube time='2026-12-01'>\n<Cube currency='USD' rate='1.0907'/>\n<Cube currency=\"INR\" rate=\"92.5\"/>\n<Cube currency='JPY' rate='bad'/></Cube></Cube></gesmes:Envelope>";
        let (date, r) = parse_ecb(xml).unwrap();
        assert_eq!(date, "2026-12-01");
        assert_eq!(r.len(), 3);
        assert!((cross(&r, "USD", "EUR").unwrap() - 1.0 / 1.0907).abs() < 1e-9);
        assert!((cross(&r, "USD", "INR").unwrap() - 92.5 / 1.0907).abs() < 1e-9);
        assert_eq!(cross(&r, "USD", "XXX"), None);
        assert!(parse_ecb("<html>nope</html>").is_none());
    }
}
