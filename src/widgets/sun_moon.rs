//! Sun & moon: today's sunrise, sunset and daylight for `widgets.place` (a city the table knows; otherwise
//! the main city of the PC's time zone), and tonight's moon phase, all computed offline (`astro.rs`).

use super::Widget;
use super::astro::{self, Sun};
use super::time::{self, Dt};
use crate::app::Ctx;
use crate::event::Event;
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::i18n::t;
use crate::settings::TimeFormat;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

const PHASES: [&str; 8] = ["w.moon.new", "w.moon.waxing_crescent", "w.moon.first_quarter", "w.moon.waxing_gibbous", "w.moon.full", "w.moon.waning_gibbous", "w.moon.last_quarter", "w.moon.waning_crescent"];

#[derive(Default)]
pub struct SunMoon {
    place: String,
    tf: TimeFormat,
}

/// UTC hours on `day` -> local wall clock.
fn local_at(day: Dt, utc_hours: f64) -> Dt {
    let utc = day.day_start().add_secs((utc_hours * 3600.0).round() as i64);
    time::utc_to_local(utc)
}

/// The moon disc: dark circle, lit part bounded by the terminator ellipse (northern-hemisphere view).
fn moon(c: &Canvas, cx: f32, cy: f32, rad: f32, phase: f64, a: f32) {
    let p = c.pal;
    c.fill_circle(cx, cy, rad, p.fg3.alpha(a * 0.35));
    let lit = astro::illumination(phase);
    if lit < 0.02 {
        c.stroke_rrect(Rect::new(cx - rad, cy - rad, 2.0 * rad, 2.0 * rad), rad, p.fg3.alpha(a), 1.0);
        return;
    }
    let waxing = phase < 0.5;
    // Terminator half-width: rad at new/full, 0 at the quarters.
    let tx = (rad as f64 * (1.0 - 2.0 * lit).abs()) as f32;
    let gibbous = lit > 0.5;
    unsafe {
        let Ok(path) = c.gpu.d2f.CreatePathGeometry() else { return };
        let Ok(sink) = path.Open() else { return };
        let top = Vector2 { x: cx, y: cy - rad };
        let bottom = Vector2 { x: cx, y: cy + rad };
        let arc = |to: Vector2, rx: f32, cw: bool| D2D1_ARC_SEGMENT {
            point: to,
            size: D2D_SIZE_F { width: rx.max(0.01), height: rad },
            rotationAngle: 0.0,
            sweepDirection: if cw { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
            arcSize: D2D1_ARC_SIZE_SMALL,
        };
        sink.BeginFigure(top, D2D1_FIGURE_BEGIN_FILLED);
        // Lit limb: the right half while waxing, the left half while waning.
        sink.AddArc(&arc(bottom, rad, waxing));
        // Back up along the terminator: bulging towards the dark side when gibbous.
        sink.AddArc(&arc(top, tx, if waxing { gibbous } else { !gibbous }));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        if sink.Close().is_ok() {
            c.dc.FillGeometry(&path, c.brush(Color::rgb(0xF2EFE6).alpha(a)), None);
        }
    }
}

impl Widget for SunMoon {
    fn id(&self) -> &'static str {
        "sun_moon"
    }
    fn name(&self) -> &'static str {
        "w.sun_moon.name"
    }
    fn size(&self) -> (f32, f32) {
        super::TILE
    }
    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        if let Event::SettingsChanged(p) = ev
            && crate::settings::touched(p, "widgets")
        {
            let w = &ctx.settings().widgets;
            (self.place, self.tf) = (w.place.clone(), w.time_format);
        }
    }
    fn stamp(&self) -> u64 {
        super::hash_of(&(time::unix_now() / 3600, &self.place))
    }
    fn draw(&mut self, c: &mut Canvas, r: Rect, a: f32) {
        let p = c.pal;
        let now = time::now_local();
        let x = r.x + 14.0;
        match super::tz::coords(&self.place) {
            Some((lat, lon, _)) => match astro::sun(now.yday(), lat, lon) {
                Sun::RiseSet(rise, set) => {
                    let (rl, sl) = (local_at(now, rise), local_at(now, set));
                    let row = |y: f32, arrow: char, s: &str| {
                        c.icon('\u{E706}', Rect::new(x, y, 18.0, 22.0), 14.0, p.fg2.alpha(a));
                        c.text(&arrow.to_string(), Rect::new(x + 12.0, y - 4.0, 10.0, 14.0), Font::ui(9.0).bold(), p.fg2.alpha(a));
                        c.text(s, Rect::new(x + 26.0, y, 90.0, 22.0), Font::mono(15.0).semibold(), p.fg.alpha(a));
                    };
                    row(r.y + 14.0, '↑', &time::hm(rl, self.tf));
                    row(r.y + 42.0, '↓', &time::hm(sl, self.tf));
                    let day = time::span(((set - rise) * 3600.0) as i64);
                    c.text(&t("w.sun_moon.daylight").replace("{d}", &day), Rect::new(x, r.y + 74.0, 130.0, 20.0), Font::ui(11.0), p.fg2.alpha(a));
                }
                s => {
                    let key = if s == Sun::PolarDay { "w.sun_moon.polar_day" } else { "w.sun_moon.polar_night" };
                    c.text(t(key), Rect::new(x, r.y + 30.0, 130.0, 24.0), Font::ui(13.0).semibold(), p.fg.alpha(a));
                }
            },
            None => super::text::wrapped(c, t("w.sun_moon.no_place"), Rect::new(x, r.y + 16.0, 130.0, 70.0), 12.0, 400, p.fg2.alpha(a)),
        }
        let phase = astro::moon_phase(time::unix_now());
        moon(c, r.r() - 52.0, r.y + 42.0, 22.0, phase, a);
        c.text(t(PHASES[astro::phase_index(phase)]), Rect::new(r.r() - 112.0, r.y + 72.0, 100.0, 20.0), Font::ui(11.0).semibold().right(), p.fg2.alpha(a));
    }
}
