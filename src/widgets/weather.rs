//! Weather and Plain weather (Open-Meteo, no key). `widgets.place`: "" = the city of the Windows time
//! zone, "lat,lon" = coordinates ("use my location" stores these via Windows.Devices.Geolocation), anything
//! else = a place name looked up with Open-Meteo geocoding. Refreshes every 15 min, only while visible.
//! `resolve` is shared with the air-quality widget.

use super::http;
use super::kit::{self, Job, PAD, Refresh};
use super::Widget;
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::island::tabs::{Pointer, PointerKind};
use crate::settings::{TempUnit, WeatherLook, touched};
use std::time::Duration;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

const TAG: &str = "wb.weather";
const LOC_TAG: &str = "wb.weather.locate";
const W: f32 = 164.0;
const H: f32 = 120.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

/// "41.01,28.95" (what "use my location" stores) -> coordinates.
pub fn coords(s: &str) -> Option<(f64, f64)> {
    let (a, b) = s.split_once(',')?;
    let (lat, lon) = (a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?);
    ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some((lat, lon))
}

/// The city of an IANA time zone id ("America/New_York" -> "New York"); `None` for "UTC", "Etc/GMT+3"...
pub fn tz_city(id: &str) -> Option<String> {
    let (area, city) = id.rsplit_once('/')?;
    (!area.starts_with("Etc") && !city.is_empty()).then(|| city.replace('_', " "))
}

pub fn parse_place(b: &[u8]) -> Option<Place> {
    let v: serde_json::Value = serde_json::from_slice(b).ok()?;
    let r = v.get("results")?.get(0)?;
    Some(Place { name: r.get("name")?.as_str()?.to_string(), lat: r.get("latitude")?.as_f64()?, lon: r.get("longitude")?.as_f64()? })
}

/// Blocking (job threads only): `widgets.place` -> a place with coordinates.
pub fn resolve(place: &str) -> Result<Place, String> {
    if let Some((lat, lon)) = coords(place) {
        return Ok(Place { name: t("wb.my_location").into(), lat, lon });
    }
    let query = match place.split(',').next().map(str::trim).filter(|s| !s.is_empty()) {
        Some(q) => q.to_string(),
        None => windows::Globalization::Calendar::new()
            .and_then(|c| c.GetTimeZone())
            .ok()
            .and_then(|z| tz_city(&z.to_string_lossy()))
            .ok_or_else(|| t("wb.no_place").to_string())?,
    };
    let lang = crate::i18n::current().split('-').next().unwrap_or("en");
    let url = format!("https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language={lang}&format=json", http::enc(&query));
    let body = http::get_cached(&url, Duration::from_secs(24 * 3600)).map_err(unavailable)?;
    parse_place(&body).ok_or_else(|| t("wb.place_not_found").to_string())
}

/// Logs a network error and returns the user-facing text.
pub fn unavailable(e: String) -> String {
    crate::log_warn!("widgets: {e}");
    t("wb.unavailable").to_string()
}

/// Settings > Widgets "Use my location" (IPC `widgets.locate`): the same lookup as the tile's pin, with the
/// result reported on the settings row (`widgets.place`). Idle: nothing runs until the button is pressed.
#[derive(Default)]
pub struct Locator {
    job: Job<Result<(f64, f64), String>>,
}

const SETTINGS_LOC_TAG: &str = "wb.weather.locate.settings";

impl crate::app::Feature for Locator {
    fn id(&self) -> &'static str {
        "widgets.locate"
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::Action(crate::event::Action::Ipc(name, _)) = ev
            && name == "widgets.locate"
        {
            self.job.run(ctx, SETTINGS_LOC_TAG, locate);
        }
        match self.job.take(ev, SETTINGS_LOC_TAG) {
            Some(Ok((lat, lon))) => {
                let place = format!("{lat:.4},{lon:.4}");
                crate::settings_ui::status("widgets.place", &place, "ok");
                ctx.update_settings("widgets.place", |s| s.widgets.place = place);
            }
            Some(Err(e)) => crate::settings_ui::status("widgets.place", &e, "error"),
            None => {}
        }
    }
}

/// Asks Windows for the current position (job thread). The user may have location turned off.
fn locate() -> Result<(f64, f64), String> {
    use windows::Devices::Geolocation::*;
    use windows::Foundation::TimeSpan;
    let denied = || t("wb.location_denied").to_string();
    if let Ok(s) = Geolocator::RequestAccessAsync().and_then(|op| op.join())
        && s == GeolocationAccessStatus::Denied
    {
        return Err(denied());
    }
    let s = |n: i64| TimeSpan { duration: n * 10_000_000 };
    let pos = Geolocator::new()
        .and_then(|g| g.GetGeopositionAsyncWithAgeAndTimeout(s(600), s(15)))
        .and_then(|op| op.join())
        .and_then(|p| p.Coordinate())
        .and_then(|c| c.Point())
        .and_then(|p| p.Position())
        .map_err(|e| {
            crate::log_warn!("widgets: location: {e}");
            denied()
        })?;
    Ok((pos.Latitude, pos.Longitude))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sky {
    Clear,
    PartlyCloudy,
    Cloudy,
    Fog,
    Drizzle,
    Rain,
    Snow,
    Thunder,
}

/// WMO weather interpretation code -> what we draw.
pub fn sky(code: u32) -> Sky {
    match code {
        0 => Sky::Clear,
        1 | 2 => Sky::PartlyCloudy,
        3 => Sky::Cloudy,
        45 | 48 => Sky::Fog,
        51..=57 => Sky::Drizzle,
        61..=67 | 80..=82 => Sky::Rain,
        71..=77 | 85 | 86 => Sky::Snow,
        95..=99 => Sky::Thunder,
        _ => Sky::Cloudy,
    }
}

fn sky_name(s: Sky) -> &'static str {
    t(match s {
        Sky::Clear => "wb.sky.clear",
        Sky::PartlyCloudy => "wb.sky.partly_cloudy",
        Sky::Cloudy => "wb.sky.cloudy",
        Sky::Fog => "wb.sky.fog",
        Sky::Drizzle => "wb.sky.drizzle",
        Sky::Rain => "wb.sky.rain",
        Sky::Snow => "wb.sky.snow",
        Sky::Thunder => "wb.sky.thunder",
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Now {
    pub temp: f64,
    pub feels: f64,
    pub code: u32,
    pub day: bool,
    pub hi: f64,
    pub lo: f64,
}

pub fn parse_forecast(b: &[u8]) -> Option<Now> {
    let v: serde_json::Value = serde_json::from_slice(b).ok()?;
    let c = v.get("current")?;
    let d = v.get("daily")?;
    let first = |k: &str| d.get(k)?.get(0)?.as_f64();
    Some(Now {
        temp: c.get("temperature_2m")?.as_f64()?,
        feels: c.get("apparent_temperature").and_then(|x| x.as_f64()).unwrap_or(f64::NAN),
        code: c.get("weather_code")?.as_u64()? as u32,
        day: c.get("is_day").and_then(|x| x.as_u64()).unwrap_or(1) == 1,
        hi: first("temperature_2m_max")?,
        lo: first("temperature_2m_min")?,
    })
}

fn fetch(place: &str, fahrenheit: bool) -> Result<(String, Now), String> {
    let p = resolve(place)?;
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={:.4}&longitude={:.4}&current=temperature_2m,apparent_temperature,weather_code,is_day&daily=temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=1{}",
        p.lat,
        p.lon,
        if fahrenheit { "&temperature_unit=fahrenheit" } else { "" }
    );
    let b = http::get_cached(&url, Duration::from_secs(600)).map_err(unavailable)?;
    Ok((p.name, parse_forecast(&b).ok_or_else(|| unavailable("weather: bad data".into()))?))
}

pub struct Weather {
    /// Plain weather: text only (big temperature + condition), no picture.
    plain: bool,
    data: Option<(String, Now)>,
    err: Option<String>,
    job: Job<Result<(String, Now), String>>,
    loc: Job<Result<(f64, f64), String>>,
    refresh: Refresh,
    place: String,
    fahrenheit: bool,
    look: WeatherLook,
    hover_loc: bool,
}

impl Weather {
    pub fn new(plain: bool) -> Self {
        Self {
            plain,
            data: None,
            err: None,
            job: Job::default(),
            loc: Job::default(),
            refresh: Refresh::new(TAG, Duration::from_secs(15 * 60)),
            place: String::new(),
            fahrenheit: false,
            look: WeatherLook::Minimal,
            hover_loc: false,
        }
    }

    /// Re-reads settings; true when what we fetch changed.
    fn read(&mut self, ctx: &Ctx) -> bool {
        let w = &ctx.settings().widgets;
        let f = w.temp_unit == TempUnit::Fahrenheit;
        self.look = w.weather_look;
        let changed = w.place != self.place || f != self.fahrenheit;
        self.place = w.place.clone();
        self.fahrenheit = f;
        changed
    }

    fn fetch(&mut self, ctx: &Ctx) {
        let (place, f) = (self.place.clone(), self.fahrenheit);
        self.job.run(ctx, TAG, move || fetch(&place, f));
    }

    fn loc_rect() -> Rect {
        Rect::new(W - PAD - 22.0, PAD - 6.0, 26.0, 26.0)
    }
}

/// Background for the colourful look.
fn sky_colors(s: Sky, day: bool) -> (u32, u32) {
    match (s, day) {
        (Sky::Clear, true) => (0x3C82D8, 0x7EC0F5),
        (Sky::Clear, false) => (0x0B1D3A, 0x2A4580),
        (Sky::PartlyCloudy, true) => (0x4A7FB8, 0x9BBBD9),
        (Sky::PartlyCloudy, false) => (0x15233D, 0x3B4B6B),
        (Sky::Cloudy | Sky::Fog, true) => (0x66768A, 0xA4B0BE),
        (Sky::Cloudy | Sky::Fog, false) => (0x252C36, 0x4A5462),
        (Sky::Drizzle | Sky::Rain, _) => (0x2F4A66, 0x5D7B9A),
        (Sky::Snow, _) => (0x6F8BA6, 0xB8C8D8),
        (Sky::Thunder, _) => (0x29254A, 0x544C7A),
    }
}

/// Our own vector weather picture in the square `r`.
pub fn draw_icon(c: &Canvas, s: Sky, day: bool, r: Rect, colourful: bool, alpha: f32) {
    let k = r.w;
    let fg = if colourful { Color::WHITE } else { c.pal.fg };
    let sun = if colourful { Color::rgb(0xFFC83D) } else { fg };
    let drop = if colourful { Color::rgb(0x8EC5FF) } else { fg };
    let cloud_c = if colourful { Color::rgb(0xF2F5F9) } else { fg.alpha(0.85) };
    let orb = |cx: f32, cy: f32, rad: f32| {
        if day {
            c.fill_circle(cx, cy, rad, sun.alpha(alpha));
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (dx, dy) = (a.cos(), a.sin());
                c.line(cx + dx * rad * 1.45, cy + dy * rad * 1.45, cx + dx * rad * 1.95, cy + dy * rad * 1.95, k * 0.055, sun.alpha(alpha));
            }
        } else {
            moon(c, cx, cy, rad * 1.3, if colourful { Color::rgb(0xF4E9C1) } else { fg }, alpha);
        }
    };
    let cloud = |x: f32, y: f32, w: f32| {
        // Three puffs on a flat rounded base; (x, y) = base top-left, w = width.
        let h = w * 0.34;
        c.fill_rrect(Rect::new(x, y, w, h), h / 2.0, cloud_c.alpha(alpha));
        c.fill_circle(x + w * 0.32, y + h * 0.05, w * 0.2, cloud_c.alpha(alpha));
        c.fill_circle(x + w * 0.6, y - h * 0.1, w * 0.26, cloud_c.alpha(alpha));
    };
    let (x, y) = (r.x, r.y);
    match s {
        Sky::Clear => orb(r.cx(), r.cy(), k * 0.2),
        Sky::PartlyCloudy => {
            orb(x + k * 0.62, y + k * 0.36, k * 0.15);
            cloud(x + k * 0.08, y + k * 0.55, k * 0.7);
        }
        Sky::Cloudy => cloud(x + k * 0.1, y + k * 0.5, k * 0.8),
        Sky::Fog => {
            for i in 0..3 {
                let yy = y + k * (0.35 + 0.15 * i as f32);
                let inset = if i == 1 { 0.1 } else { 0.18 };
                c.line(x + k * inset, yy, x + k * (1.0 - inset), yy, k * 0.07, cloud_c.alpha(alpha));
            }
        }
        Sky::Drizzle | Sky::Rain | Sky::Snow | Sky::Thunder => {
            cloud(x + k * 0.1, y + k * 0.36, k * 0.8);
            let base = y + k * 0.68;
            for i in 0..3 {
                let cx = x + k * (0.3 + 0.2 * i as f32);
                match s {
                    Sky::Snow => c.fill_circle(cx, base + k * 0.08 + (i % 2) as f32 * k * 0.08, k * 0.045, Color::WHITE.lerp(fg, 0.2).alpha(alpha)),
                    Sky::Thunder if i == 1 => {
                        let b = if colourful { Color::rgb(0xFFC83D) } else { fg };
                        let pts = [(0.04, 0.0), (-0.05, 0.13), (0.04, 0.13), (-0.04, 0.27)];
                        for w in pts.windows(2) {
                            c.line(cx + w[0].0 * k, base + w[0].1 * k, cx + w[1].0 * k, base + w[1].1 * k, k * 0.05, b.alpha(alpha));
                        }
                    }
                    Sky::Thunder => {}
                    _ => {
                        let len = if s == Sky::Drizzle { 0.08 } else { 0.16 };
                        c.line(cx, base, cx - k * 0.05, base + k * len, k * 0.05, drop.alpha(alpha));
                    }
                }
            }
        }
    }
}

/// A crescent: a disc minus an offset disc (geometry, so it works on any background).
fn moon(c: &Canvas, cx: f32, cy: f32, rad: f32, col: Color, alpha: f32) {
    unsafe {
        let e = |x: f32, y: f32| D2D1_ELLIPSE { point: Vector2 { x, y }, radiusX: rad, radiusY: rad };
        let (Ok(a), Ok(b), Ok(path)) =
            (c.gpu.d2f.CreateEllipseGeometry(&e(cx, cy)), c.gpu.d2f.CreateEllipseGeometry(&e(cx + rad * 0.55, cy - rad * 0.35)), c.gpu.d2f.CreatePathGeometry())
        else {
            return;
        };
        let Ok(sink) = path.Open() else { return };
        if a.CombineWithGeometry(&b, D2D1_COMBINE_MODE_EXCLUDE, None, 0.1, &sink).is_ok() && sink.Close().is_ok() {
            c.fill_geometry(&path.into(), col.alpha(alpha));
        }
    }
}

impl Widget for Weather {
    fn id(&self) -> &'static str {
        if self.plain { "plain_weather" } else { "weather" }
    }
    fn name(&self) -> &'static str {
        if self.plain { "wb.plain_weather" } else { "wb.weather" }
    }
    fn size(&self) -> (f32, f32) {
        (W, H)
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
        if let Some(res) = self.loc.take(ev, LOC_TAG) {
            match res {
                // Saved like a typed place; the settings change below fetches it.
                Ok((lat, lon)) => ctx.update_settings("widgets.place", |s| s.widgets.place = format!("{lat:.4},{lon:.4}")),
                Err(e) => self.err = Some(e),
            }
            ctx.request_frame();
        }
        if self.refresh.fired(ev) {
            self.fetch(ctx);
        }
        if let Event::SettingsChanged(p) = ev
            && (touched(p, "widgets.place") || touched(p, "widgets.temp_unit") || touched(p, "widgets.weather_look"))
        {
            if self.read(ctx) {
                self.data = None;
                self.err = None;
                self.refresh.reset();
                if self.refresh.visible {
                    self.fetch(ctx);
                }
            }
            ctx.request_frame();
        }
    }

    fn pointer(&mut self, ctx: &mut Ctx, p: Pointer) -> bool {
        let over = Self::loc_rect().contains(p.x, p.y) && p.kind != PointerKind::Leave;
        let mut redraw = over != self.hover_loc;
        self.hover_loc = over;
        if over && p.kind == PointerKind::Down && !self.loc.busy() {
            self.err = None;
            self.loc.run(ctx, LOC_TAG, locate);
            redraw = true;
        }
        redraw
    }

    fn draw(&mut self, c: &mut Canvas, r: Rect, alpha: f32) {
        let now = self.data.as_ref().map(|(_, n)| n);
        let colourful = self.look == WeatherLook::Colourful && now.is_some();
        if let (true, Some(n)) = (colourful, now) {
            let (a, b) = sky_colors(sky(n.code), n.day);
            if let Some(br) = c.linear((r.x, r.y), (r.x, r.b()), &[(0.0, Color::rgb(a).alpha(alpha)), (1.0, Color::rgb(b).alpha(alpha))]) {
                c.fill_rrect_with(r, 8.0, &br);
            }
        }
        let (fg, fg2) = if colourful { (Color::WHITE, Color::WHITE.alpha(0.78)) } else { (c.pal.fg, c.pal.fg2) };
        let title = self.data.as_ref().map_or(t("wb.weather"), |(n, _)| n.as_str());
        c.text(title, Rect::new(r.x + PAD, r.y + PAD - 2.0, r.w - 2.0 * PAD - 24.0, 16.0), Font::ui(12.0).semibold(), fg2.alpha(alpha));
        let lr = Self::loc_rect().offset(r.x, r.y);
        let lc = if self.loc.busy() { c.pal.accent } else if self.hover_loc { fg } else { fg2 };
        c.icon('\u{E81D}', lr, 13.0, lc.alpha(alpha));
        let Some(n) = now else {
            let msg = if self.loc.busy() {
                t("wb.locating")
            } else {
                self.err.as_deref().unwrap_or(t("wb.loading"))
            };
            kit::status(c, r, msg, alpha);
            return;
        };
        let s = sky(n.code);
        let hilo = format!("↑{}  ↓{}", kit::temp(n.hi), kit::temp(n.lo));
        if self.plain {
            c.text(&kit::temp(n.temp), Rect::new(r.x + PAD, r.y + 26.0, r.w - 2.0 * PAD, 50.0), Font::display(44.0).weight(300), fg.alpha(alpha));
            c.text(sky_name(s), Rect::new(r.x + PAD, r.y + 78.0, r.w - 2.0 * PAD, 18.0), Font::ui(13.0), fg.alpha(alpha));
            c.text(&hilo, Rect::new(r.x + PAD, r.y + 96.0, r.w - 2.0 * PAD, 16.0), Font::ui(12.0), fg2.alpha(alpha));
        } else {
            draw_icon(c, s, n.day, Rect::new(r.x + PAD - 2.0, r.y + 28.0, 46.0, 46.0), colourful, alpha);
            c.text(&kit::temp(n.temp), Rect::new(r.x + PAD + 52.0, r.y + 28.0, r.w - 2.0 * PAD - 52.0, 46.0), Font::display(32.0), fg.alpha(alpha));
            c.text(sky_name(s), Rect::new(r.x + PAD, r.y + 78.0, r.w - 2.0 * PAD, 18.0), Font::ui(13.0), fg.alpha(alpha));
            let feels = if n.feels.is_finite() { format!("{}  {} {}", hilo, t("wb.feels"), kit::temp(n.feels)) } else { hilo };
            c.text(&feels, Rect::new(r.x + PAD, r.y + 96.0, r.w - 2.0 * PAD, 16.0), Font::ui(12.0), fg2.alpha(alpha));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_open_meteo() {
        let b = br#"{"latitude":41.02,"current":{"time":"2026-12-02T17:00","temperature_2m":7.2,"apparent_temperature":3.4,"weather_code":61,"is_day":1},"daily":{"time":["2026-12-02"],"temperature_2m_max":[7.4],"temperature_2m_min":[5.0]}}"#;
        let n = parse_forecast(b).unwrap();
        assert_eq!(n, Now { temp: 7.2, feels: 3.4, code: 61, day: true, hi: 7.4, lo: 5.0 });
        assert_eq!(sky(n.code), Sky::Rain);
        assert!(parse_forecast(b"{}").is_none());
        assert!(parse_forecast(b"not json").is_none());
        let g = br#"{"results":[{"id":1,"name":"Istanbul","latitude":41.01384,"longitude":28.94966,"country":"T"}]}"#;
        assert_eq!(parse_place(g), Some(Place { name: "Istanbul".into(), lat: 41.01384, lon: 28.94966 }));
        assert_eq!(parse_place(br#"{"generationtime_ms":0.1}"#), None);
    }

    #[test]
    fn place_forms() {
        assert_eq!(coords("41.0082, 28.9784"), Some((41.0082, 28.9784)));
        assert_eq!(coords("Paris"), None);
        assert_eq!(coords("Paris, France"), None);
        assert_eq!(coords("95,10"), None);
        assert_eq!(tz_city("America/New_York").as_deref(), Some("New York"));
        assert_eq!(tz_city("America/Argentina/Buenos_Aires").as_deref(), Some("Buenos Aires"));
        assert_eq!(tz_city("Etc/GMT+3"), None);
        assert_eq!(tz_city("UTC"), None);
        assert_eq!(sky(0), Sky::Clear);
        assert_eq!(sky(2), Sky::PartlyCloudy);
        assert_eq!(sky(86), Sky::Snow);
        assert_eq!(sky(96), Sky::Thunder);
    }
}
