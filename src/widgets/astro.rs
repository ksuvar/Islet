//! Sunrise / sunset (the almanac sunrise equation, official zenith 90.833°, about a minute of accuracy)
//! and the moon's phase (mean synodic month from a known new moon). Pure functions, tested.

use std::f64::consts::PI;

fn rad(d: f64) -> f64 {
    d * PI / 180.0
}
fn deg(r: f64) -> f64 {
    r * 180.0 / PI
}

/// What the sun does on a day at a place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sun {
    /// Sunrise and sunset in UTC hours of that date (may be < 0 or >= 24 far east/west).
    RiseSet(f64, f64),
    PolarDay,
    PolarNight,
}

/// `yday` = day of the year (1-based); `lat`/`lon` in degrees (east and north positive).
pub fn sun(yday: u32, lat: f64, lon: f64) -> Sun {
    let lng_hour = lon / 15.0;
    let zenith = rad(90.833);
    let at = |rising: bool| -> Result<f64, Sun> {
        let t = yday as f64 + ((if rising { 6.0 } else { 18.0 }) - lng_hour) / 24.0;
        let m = 0.9856 * t - 3.289;
        let l = (m + 1.916 * rad(m).sin() + 0.020 * rad(2.0 * m).sin() + 282.634).rem_euclid(360.0);
        let mut ra = deg((0.91764 * rad(l).tan()).atan()).rem_euclid(360.0);
        ra += (l / 90.0).floor() * 90.0 - (ra / 90.0).floor() * 90.0;
        let ra = ra / 15.0;
        let sin_dec = 0.39782 * rad(l).sin();
        let cos_dec = sin_dec.asin().cos();
        let cos_h = (zenith.cos() - sin_dec * rad(lat).sin()) / (cos_dec * rad(lat).cos());
        if cos_h > 1.0 {
            return Err(Sun::PolarNight);
        }
        if cos_h < -1.0 {
            return Err(Sun::PolarDay);
        }
        let h = if rising { 360.0 - deg(cos_h.acos()) } else { deg(cos_h.acos()) } / 15.0;
        let local_mean = h + ra - 0.06571 * t - 6.622;
        Ok(local_mean - lng_hour)
    };
    match (at(true), at(false)) {
        (Ok(r), Ok(s)) => {
            // Keep sunset after sunrise in the same UTC day frame.
            let (r, mut s) = (r.rem_euclid(24.0), s.rem_euclid(24.0));
            if s < r {
                s += 24.0;
            }
            Sun::RiseSet(r, s)
        }
        (Err(e), _) | (_, Err(e)) => e,
    }
}

/// Moon phase as a fraction of the synodic month: 0 = new, 0.25 = first quarter, 0.5 = full, 0.75 = last quarter.
pub fn moon_phase(unix: i64) -> f64 {
    const SYNODIC: f64 = 29.530588853;
    const NEW_2000: f64 = 947182440.0; // 2000-01-06 18:14 UTC
    ((unix as f64 - NEW_2000) / 86400.0 / SYNODIC).rem_euclid(1.0)
}

/// 0..8: new, waxing crescent, first quarter, waxing gibbous, full, waning gibbous, last quarter, waning crescent.
pub fn phase_index(f: f64) -> usize {
    ((f * 8.0 + 0.5).floor() as usize) % 8
}

/// Lit fraction of the disc.
pub fn illumination(f: f64) -> f64 {
    (1.0 - (2.0 * PI * f).cos()) / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::time::Dt;

    #[test]
    fn istanbul_in_december() {
        // 2026-12-02: sunrise ~08:10 and sunset ~17:37 local (UTC+3).
        let Sun::RiseSet(r, s) = sun(Dt::date(2026, 12, 2).yday(), 41.01, 28.98) else { panic!() };
        assert!((r - 5.17).abs() < 0.1, "rise {r}");
        assert!((s - 14.62).abs() < 0.1, "set {s}");
    }

    #[test]
    fn polar_cases_and_west() {
        assert_eq!(sun(Dt::date(2026, 6, 21).yday(), 78.2, 15.6), Sun::PolarDay); // Svalbard
        assert_eq!(sun(Dt::date(2026, 12, 21).yday(), 78.2, 15.6), Sun::PolarNight);
        // New York, 2026-06-21: sunrise ~05:25 EDT (09:25 UTC), sunset ~20:31 EDT (00:31 UTC next day).
        let Sun::RiseSet(r, s) = sun(Dt::date(2026, 6, 21).yday(), 40.71, -74.0) else { panic!() };
        assert!((r - 9.42).abs() < 0.1, "rise {r}");
        assert!((s - 24.52).abs() < 0.1, "set {s}");
    }

    #[test]
    fn moon() {
        let full = Dt::date(2024, 1, 25).at(17, 54).secs();
        let new = Dt::date(2024, 2, 9).at(22, 59).secs();
        assert!((moon_phase(full) - 0.5).abs() < 0.03, "{}", moon_phase(full));
        let n = moon_phase(new);
        assert!(n < 0.03 || n > 0.97, "{n}");
        assert_eq!(phase_index(0.5), 4);
        assert_eq!(phase_index(0.98), 0);
        // 2026-12-02 is just after the last quarter (Dec 1).
        assert_eq!(phase_index(moon_phase(Dt::date(2026, 12, 2).at(12, 0).secs())), 6);
        assert!(illumination(0.5) > 0.99 && illumination(0.0) < 0.01);
    }
}
