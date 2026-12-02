//! Air quality (Open-Meteo air-quality API, no key) for the weather place: US AQI with its category,
//! PM2.5 and PM10. Refreshes every 30 min, only while visible.

use super::Widget;
use super::http;
use super::kit::{self, Job, PAD, Refresh};
use super::weather::{resolve, unavailable};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Font, Rect};
use crate::i18n::t;
use crate::settings::touched;
use std::time::Duration;

const TAG: &str = "wb.air";

#[derive(Clone, Debug, PartialEq)]
pub struct Air {
    pub aqi: f64,
    pub pm25: f64,
    pub pm10: f64,
}

pub fn parse(b: &[u8]) -> Option<Air> {
    let v: serde_json::Value = serde_json::from_slice(b).ok()?;
    let c = v.get("current")?;
    let f = |k: &str| c.get(k).and_then(|x| x.as_f64());
    Some(Air { aqi: f("us_aqi")?, pm25: f("pm2_5").unwrap_or(f64::NAN), pm10: f("pm10").unwrap_or(f64::NAN) })
}

/// US AQI category key.
pub fn category(aqi: f64) -> &'static str {
    match aqi as u32 {
        0..=50 => "wb.aqi.good",
        51..=100 => "wb.aqi.moderate",
        101..=150 => "wb.aqi.sensitive",
        151..=200 => "wb.aqi.unhealthy",
        201..=300 => "wb.aqi.very_unhealthy",
        _ => "wb.aqi.hazardous",
    }
}

fn fetch(place: &str) -> Result<(String, Air), String> {
    let p = resolve(place)?;
    let url = format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={:.4}&longitude={:.4}&current=us_aqi,pm2_5,pm10",
        p.lat, p.lon
    );
    let b = http::get_cached(&url, Duration::from_secs(1200)).map_err(unavailable)?;
    Ok((p.name, parse(&b).ok_or_else(|| unavailable("air: bad data".into()))?))
}

pub struct AirQuality {
    data: Option<(String, Air)>,
    err: Option<String>,
    job: Job<Result<(String, Air), String>>,
    refresh: Refresh,
    place: Option<String>,
}

impl Default for AirQuality {
    fn default() -> Self {
        Self { data: None, err: None, job: Job::default(), refresh: Refresh::new(TAG, Duration::from_secs(30 * 60)), place: None }
    }
}

impl AirQuality {
    fn read(&mut self, ctx: &Ctx) -> bool {
        let p = &ctx.settings().widgets.place;
        let changed = self.place.as_ref() != Some(p);
        self.place = Some(p.clone());
        changed
    }
    fn fetch(&mut self, ctx: &Ctx) {
        let place = self.place.clone().unwrap_or_default();
        self.job.run(ctx, TAG, move || fetch(&place));
    }
}

impl Widget for AirQuality {
    fn id(&self) -> &'static str {
        "air_quality"
    }
    fn name(&self) -> &'static str {
        "wb.air_quality"
    }
    fn size(&self) -> (f32, f32) {
        (164.0, 120.0)
    }

    fn shown(&mut self, ctx: &mut Ctx, visible: bool) {
        if self.read(ctx) {
            self.refresh.reset();
        }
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
            && touched(p, "widgets.place")
            && self.read(ctx)
        {
            self.data = None;
            self.refresh.reset();
            if self.refresh.visible {
                self.fetch(ctx);
            }
            ctx.request_frame();
        }
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let title = self.data.as_ref().map_or(t("wb.air_quality"), |(n, _)| n.as_str());
        kit::caption(c, r, title, alpha);
        let Some((_, a)) = &self.data else {
            kit::status(c, r, self.err.as_deref().unwrap_or(t("wb.loading")), alpha);
            return;
        };
        let level = (a.aqi / 300.0).clamp(0.0, 1.0) as f32;
        let col = kit::level_color(level);
        let w = r.w - 2.0 * PAD;
        c.text(&format!("{:.0}", a.aqi), Rect::new(r.x + PAD, r.y + 26.0, 70.0, 40.0), Font::display(32.0), c.pal.fg.alpha(alpha));
        c.text("AQI", Rect::new(r.x + PAD + 66.0, r.y + 40.0, w - 66.0, 20.0), Font::ui(12.0), c.pal.fg3.alpha(alpha));
        c.text(t(category(a.aqi)), Rect::new(r.x + PAD, r.y + 66.0, w, 18.0), Font::ui(13.0), col.alpha(alpha));
        kit::bar(c, Rect::new(r.x + PAD, r.y + 88.0, w, 4.0), level, col, alpha);
        if a.pm25.is_finite() {
            let pm = if a.pm10.is_finite() { format!("PM2.5 {:.0} · PM10 {:.0}", a.pm25, a.pm10) } else { format!("PM2.5 {:.0}", a.pm25) };
            c.text(&pm, Rect::new(r.x + PAD, r.y + 96.0, w, 16.0), Font::ui(11.0), c.pal.fg2.alpha(alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_air() {
        let b = br#"{"latitude":41.0,"current":{"time":"2026-12-02T14:00","interval":3600,"us_aqi":41,"european_aqi":27,"pm2_5":8.5,"pm10":15.0}}"#;
        assert_eq!(parse(b), Some(Air { aqi: 41.0, pm25: 8.5, pm10: 15.0 }));
        assert_eq!(parse(br#"{"current":{"us_aqi":null}}"#), None);
        assert_eq!(category(41.0), "wb.aqi.good");
        assert_eq!(category(100.4), "wb.aqi.moderate");
        assert_eq!(category(175.0), "wb.aqi.unhealthy");
        assert_eq!(category(450.0), "wb.aqi.hazardous");
    }
}
