//! Ticker: stocks and crypto from Yahoo Finance's public chart endpoint (no key). `widgets.ticker` holds
//! one entry per line: "AAPL", "BTC" (well-known coins map to "<COIN>-USD"), or an alert "BTC>70000" /
//! "ETH<2000" that pushes a notice when the price crosses it (re-armed once it crosses back).
//! Refreshes every 60 s, only while visible; alerts are checked whenever prices arrive.

use super::Widget;
use super::http;
use super::kit::{self, Job, PAD, Refresh};
use super::weather::unavailable;
use crate::app::Ctx;
use crate::event::{Event, Notice};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::time::Duration;

const TAG: &str = "wb.ticker";
const MAX_ROWS: usize = 4;
const COINS: &[&str] = &["BTC", "ETH", "SOL", "XRP", "BNB", "DOGE", "ADA", "TRX", "DOT", "LTC", "AVAX", "LINK", "TON", "SHIB", "XLM", "BCH", "XMR", "ATOM", "NEAR", "PEPE"];

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub symbol: String,
    /// (above, level): alert when price > level (above) or < level.
    pub alert: Option<(bool, f64)>,
}

/// "btc > 70,000" -> Entry { "BTC", Some((true, 70000)) }.
pub fn parse_entry(s: &str) -> Option<Entry> {
    let s = s.trim();
    let (sym, alert) = match s.find(['>', '<']) {
        Some(i) => {
            let level: f64 = s[i + 1..].trim().replace([',', '_', ' '], "").parse().ok()?;
            (&s[..i], Some((s.as_bytes()[i] == b'>', level)))
        }
        None => (s, None),
    };
    let symbol = sym.trim().to_ascii_uppercase();
    let ok = !symbol.is_empty() && symbol.len() <= 16 && symbol.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.=^".contains(&b));
    ok.then_some(Entry { symbol, alert })
}

/// What we ask Yahoo for.
pub fn yahoo_symbol(s: &str) -> String {
    if COINS.contains(&s) { format!("{s}-USD") } else { s.to_string() }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub price: f64,
    /// Change since the previous close, percent.
    pub change: f64,
}

pub fn parse_chart(b: &[u8]) -> Option<Quote> {
    let v: serde_json::Value = serde_json::from_slice(b).ok()?;
    let m = v.get("chart")?.get("result")?.get(0)?.get("meta")?;
    let price = m.get("regularMarketPrice")?.as_f64()?;
    let prev = m.get("chartPreviousClose").or_else(|| m.get("previousClose")).and_then(|x| x.as_f64()).filter(|p| *p > 0.0);
    Some(Quote { price, change: prev.map_or(0.0, |p| (price - p) / p * 100.0) })
}

/// Alert state: `Some(true)` = just crossed (notify), `Some(false)` = re-armed, `None` = no change.
pub fn check(alert: (bool, f64), price: f64, latched: bool) -> Option<bool> {
    let hit = if alert.0 { price > alert.1 } else { price < alert.1 };
    match (hit, latched) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

type Quotes = Vec<(String, Option<Quote>)>;

fn fetch(symbols: Vec<String>) -> Result<Quotes, String> {
    let mut out = Vec::new();
    let mut failed = 0;
    for s in symbols {
        let url = format!("https://query1.finance.yahoo.com/v8/finance/chart/{}?range=1d&interval=1d", http::enc(&yahoo_symbol(&s)));
        let q = match http::get_cached(&url, Duration::from_secs(50)) {
            Ok(b) => parse_chart(&b),
            Err(e) => {
                crate::log_warn!("ticker {s}: {e}");
                failed += 1;
                None
            }
        };
        out.push((s, q));
    }
    if failed == out.len() && failed > 0 { Err(unavailable("ticker: no quotes".into())) } else { Ok(out) }
}

#[derive(Default)]
pub struct Ticker {
    entries: Vec<Entry>,
    /// Entries (index) whose alert already fired.
    latched: Vec<bool>,
    quotes: Quotes,
    err: Option<String>,
    job: Job<Result<Quotes, String>>,
    refresh: Option<Refresh>,
}

impl Ticker {
    fn read(&mut self, ctx: &Ctx) {
        let e: Vec<Entry> = ctx.settings().widgets.ticker.iter().filter_map(|s| parse_entry(s)).collect();
        if e != self.entries {
            self.latched = vec![false; e.len()];
            self.entries = e;
        }
    }

    /// Distinct symbols, in order, at most `MAX_ROWS` shown (alerts may name more).
    fn symbols(&self) -> Vec<String> {
        let mut s: Vec<String> = Vec::new();
        for e in &self.entries {
            if !s.contains(&e.symbol) {
                s.push(e.symbol.clone());
            }
        }
        s
    }

    fn fetch(&mut self, ctx: &Ctx) {
        let mut s = self.symbols();
        s.truncate(8); // polite to the free endpoint
        if !s.is_empty() {
            self.job.run(ctx, TAG, move || fetch(s));
        }
    }

    fn alerts(&mut self, ctx: &mut Ctx) {
        for (i, e) in self.entries.iter().enumerate() {
            let Some(a) = e.alert else { continue };
            let Some(price) = self.quotes.iter().find(|(s, _)| *s == e.symbol).and_then(|(_, q)| q.as_ref()).map(|q| q.price) else { continue };
            match check(a, price, self.latched[i]) {
                Some(true) => {
                    self.latched[i] = true;
                    ctx.island.push_notice(Notice {
                        id: format!("wb.ticker.{i}"),
                        icon: '\u{EA8F}',
                        title: t("wb.ticker.alert").into(),
                        body: format!("{} {} {} · {}", e.symbol, if a.0 { '>' } else { '<' }, kit::num(a.1), kit::num(price)),
                        ms: 6000,
                        tab: None,
                    });
                }
                Some(false) => self.latched[i] = false,
                None => {}
            }
        }
    }
}

impl Widget for Ticker {
    fn id(&self) -> &'static str {
        "ticker"
    }
    fn name(&self) -> &'static str {
        "wb.ticker"
    }
    fn size(&self) -> (f32, f32) {
        (220.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        self.read(ctx);
        let r = self.refresh.get_or_insert_with(|| Refresh::new(TAG, Duration::from_secs(60)));
        if r.shown(ctx, visible) {
            self.fetch(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Some(res) = self.job.take(ev, TAG) {
            match res {
                Ok(q) => {
                    self.quotes = q;
                    self.err = None;
                    if let Some(r) = &mut self.refresh {
                        r.mark();
                    }
                    self.alerts(ctx);
                }
                Err(e) => self.err = Some(e),
            }
            ctx.request_frame();
        }
        if self.refresh.as_ref().is_some_and(|r| r.fired(ev)) {
            self.fetch(ctx);
        }
        if let Event::SettingsChanged(p) = ev
            && touched(p, "widgets.ticker")
        {
            self.read(ctx);
            if self.refresh.as_ref().is_some_and(|r| r.visible) {
                self.fetch(ctx);
            }
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        kit::caption(c, r, t("wb.ticker"), alpha);
        if self.entries.is_empty() {
            kit::status(c, r, t("wb.ticker.setup"), alpha);
            return;
        }
        if self.quotes.is_empty() {
            kit::status(c, r, self.err.as_deref().unwrap_or(t("wb.loading")), alpha);
            return;
        }
        let w = r.w - 2.0 * PAD;
        for (i, (sym, q)) in self.quotes.iter().take(MAX_ROWS).enumerate() {
            let y = r.y + 28.0 + i as f32 * 21.0;
            c.text(sym, Rect::new(r.x + PAD, y, 64.0, 20.0), Font::ui(12.0).semibold(), c.pal.fg2.alpha(alpha));
            let Some(q) = q else {
                c.text("—", Rect::new(r.x + PAD + 64.0, y, w - 64.0, 20.0), Font::ui(12.0).right(), c.pal.fg3.alpha(alpha));
                continue;
            };
            c.text(&kit::num(q.price), Rect::new(r.x + PAD + 60.0, y, w - 60.0 - 62.0, 20.0), Font::ui(13.0).weight(500).right(), c.pal.fg.alpha(alpha));
            let col = if q.change >= 0.0 { Color::rgb(0x3FB950) } else { Color::rgb(0xE5534B) };
            let arrow = if q.change >= 0.0 { '▲' } else { '▼' };
            c.text(&format!("{arrow} {:.1}%", q.change.abs()), Rect::new(r.r() - PAD - 58.0, y, 58.0, 20.0), Font::ui(11.0).right(), col.alpha(alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_and_alerts() {
        assert_eq!(parse_entry("btc > 70,000"), Some(Entry { symbol: "BTC".into(), alert: Some((true, 70000.0)) }));
        assert_eq!(parse_entry("ETH<2000.5"), Some(Entry { symbol: "ETH".into(), alert: Some((false, 2000.5)) }));
        assert_eq!(parse_entry(" aapl "), Some(Entry { symbol: "AAPL".into(), alert: None }));
        assert_eq!(parse_entry("THYAO.IS"), Some(Entry { symbol: "THYAO.IS".into(), alert: None }));
        assert_eq!(parse_entry("BTC>lots"), None);
        assert_eq!(parse_entry("rm -rf /"), None);
        assert_eq!(parse_entry(""), None);
        assert_eq!(yahoo_symbol("BTC"), "BTC-USD");
        assert_eq!(yahoo_symbol("AAPL"), "AAPL");
        assert_eq!(check((true, 70000.0), 70001.0, false), Some(true));
        assert_eq!(check((true, 70000.0), 70500.0, true), None);
        assert_eq!(check((true, 70000.0), 69000.0, true), Some(false));
        assert_eq!(check((false, 2000.0), 1999.0, false), Some(true));
        assert_eq!(check((false, 2000.0), 2100.0, false), None);
    }

    #[test]
    fn parses_yahoo_chart() {
        let b = br#"{"chart":{"result":[{"meta":{"currency":"USD","symbol":"BTC-USD","regularMarketPrice":59597.9,"chartPreviousClose":59632.45}}],"error":null}}"#;
        let q = parse_chart(b).unwrap();
        assert_eq!(q.price, 59597.9);
        assert!((q.change - (59597.9 - 59632.45) / 59632.45 * 100.0).abs() < 1e-9);
        assert!(parse_chart(br#"{"chart":{"result":null,"error":{"code":"Not Found"}}}"#).is_none());
    }
}
