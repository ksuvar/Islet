//! Calendar arithmetic for the widgets (pure: proleptic Gregorian, no time zones) plus the few Windows calls
//! that turn it into "now" and localized names. `Dt` is a wall-clock time; `secs()` counts seconds since
//! 1970-01-01 00:00 of that same wall clock (so it is unix time only when the `Dt` is UTC).

use crate::settings::TimeFormat;
use windows::Win32::Foundation::SYSTEMTIME;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Dt {
    pub y: i32,
    pub mo: u32,
    pub d: u32,
    pub h: u32,
    pub mi: u32,
    pub s: u32,
}

/// Days since 1970-01-01 (H. Hinnant's algorithm).
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((yoe + era * 400 + if m <= 2 { 1 } else { 0 }) as i32, m, d)
}

pub fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Dt {
    pub const fn date(y: i32, mo: u32, d: u32) -> Self {
        Self { y, mo, d, h: 0, mi: 0, s: 0 }
    }
    pub const fn at(self, h: u32, mi: u32) -> Self {
        Self { h, mi, s: 0, ..self }
    }
    pub fn days(&self) -> i64 {
        days_from_civil(self.y, self.mo, self.d)
    }
    pub fn secs(&self) -> i64 {
        self.days() * 86400 + (self.h * 3600 + self.mi * 60 + self.s) as i64
    }
    pub fn from_secs(t: i64) -> Self {
        let (days, rem) = (t.div_euclid(86400), t.rem_euclid(86400) as u32);
        let (y, mo, d) = civil_from_days(days);
        Self { y, mo, d, h: rem / 3600, mi: rem / 60 % 60, s: rem % 60 }
    }
    pub fn add_secs(&self, s: i64) -> Self {
        Self::from_secs(self.secs() + s)
    }
    pub fn add_days(&self, n: i64) -> Self {
        Self::from_secs(self.secs() + n * 86400)
    }
    /// Midnight of the same day.
    pub fn day_start(&self) -> Self {
        Self::date(self.y, self.mo, self.d)
    }
    /// 0 = Monday .. 6 = Sunday.
    pub fn weekday(&self) -> u32 {
        (self.days() + 3).rem_euclid(7) as u32
    }
    /// Day of the year, 1-based.
    pub fn yday(&self) -> u32 {
        (self.days() - days_from_civil(self.y, 1, 1)) as u32 + 1
    }
    /// ISO 8601 week number.
    pub fn iso_week(&self) -> u32 {
        // The Thursday of this week decides the year; its yday decides the week.
        let thu = self.add_days(3 - self.weekday() as i64);
        (thu.yday() - 1) / 7 + 1
    }
    /// Parses "YYYY-MM-DD".
    pub fn parse_date(s: &str) -> Option<Self> {
        let mut it = s.trim().splitn(3, '-');
        let y = it.next()?.parse().ok()?;
        let m: u32 = it.next()?.parse().ok()?;
        let d: u32 = it.next()?.parse().ok()?;
        ((1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)).then_some(Self::date(y, m, d))
    }

    fn st(&self) -> SYSTEMTIME {
        SYSTEMTIME {
            wYear: self.y as u16,
            wMonth: self.mo as u16,
            wDayOfWeek: ((self.weekday() + 1) % 7) as u16,
            wDay: self.d as u16,
            wHour: self.h as u16,
            wMinute: self.mi as u16,
            wSecond: self.s as u16,
            wMilliseconds: 0,
        }
    }
    fn from_st(s: &SYSTEMTIME) -> Self {
        Self { y: s.wYear as i32, mo: s.wMonth as u32, d: s.wDay as u32, h: s.wHour as u32, mi: s.wMinute as u32, s: s.wSecond as u32 }
    }
}

/// Unix seconds now.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// UTC wall clock -> local wall clock (Windows time zone rules for that date, DST included).
pub fn utc_to_local(utc: Dt) -> Dt {
    let mut out = SYSTEMTIME::default();
    match unsafe { windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime(None, &utc.st(), &mut out) } {
        Ok(()) => Dt::from_st(&out),
        Err(_) => utc,
    }
}

/// Local wall clock -> UTC wall clock.
pub fn local_to_utc(local: Dt) -> Dt {
    let mut out = SYSTEMTIME::default();
    match unsafe { windows::Win32::System::Time::TzSpecificLocalTimeToSystemTimeEx(None, &local.st(), &mut out) } {
        Ok(()) => Dt::from_st(&out),
        Err(_) => local,
    }
}

pub fn now_local() -> Dt {
    utc_to_local(Dt::from_secs(unix_now()))
}

/// Local wall clock -> unix seconds.
pub fn local_unix(local: Dt) -> i64 {
    local_to_utc(local).secs()
}

pub fn unix_local(t: i64) -> Dt {
    utc_to_local(Dt::from_secs(t))
}

/// "13:42" / "1:42 PM" (pure; `System` is resolved by `hm`).
pub fn hm_fixed(t: Dt, twelve: bool) -> String {
    if twelve {
        let h = if t.h % 12 == 0 { 12 } else { t.h % 12 };
        format!("{h}:{:02} {}", t.mi, if t.h < 12 { "AM" } else { "PM" })
    } else {
        format!("{:02}:{:02}", t.h, t.mi)
    }
}

/// Hours and minutes in the user's chosen format (`System` = the Windows short time format).
pub fn hm(t: Dt, f: TimeFormat) -> String {
    match f {
        TimeFormat::Twelve => hm_fixed(t, true),
        TimeFormat::TwentyFour => hm_fixed(t, false),
        TimeFormat::System => {
            use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};
            let mut buf = [0u16; 64];
            let n = unsafe { GetTimeFormatEx(windows::core::PCWSTR::null(), TIME_NOSECONDS, Some(&t.st()), windows::core::PCWSTR::null(), Some(&mut buf)) };
            if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { hm_fixed(t, false) }
        }
    }
}

/// Windows date picture ("dddd", "MMMM", "ddd", "d MMMM yyyy"...) in Islet's UI language.
pub fn date_fmt(t: Dt, picture: &str) -> String {
    use windows::Win32::Globalization::{ENUM_DATE_FORMATS_FLAGS, GetDateFormatEx};
    use windows::core::{HSTRING, PCWSTR};
    let lang = HSTRING::from(crate::i18n::current());
    let pic = HSTRING::from(picture);
    let mut buf = [0u16; 128];
    let mut call = |loc: PCWSTR| unsafe { GetDateFormatEx(loc, ENUM_DATE_FORMATS_FLAGS(0), Some(&t.st()), &pic, Some(&mut buf), PCWSTR::null()) };
    let mut n = call(PCWSTR(lang.as_ptr()));
    if n <= 1 {
        n = call(PCWSTR::null());
    }
    if n > 1 { String::from_utf16_lossy(&buf[..n as usize - 1]) } else { String::new() }
}

/// "5 min", "1 h 20 min", "3 d".
pub fn span(secs: i64) -> String {
    let m = (secs.max(0) + 59) / 60;
    match m {
        m if m < 60 => format!("{m} min"),
        m if m < 48 * 60 && m % 60 == 0 => format!("{} h", m / 60),
        m if m < 48 * 60 => format!("{} h {} min", m / 60, m % 60),
        m => format!("{} d", m / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_roundtrip_and_weekday() {
        for z in [-800_000i64, -1, 0, 1, 10_957, 20_424, 2_000_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(Dt::date(2026, 12, 2).weekday(), 2); // a Wednesday
        assert_eq!(Dt::date(2024, 2, 29).add_days(1), Dt::date(2024, 3, 1));
        assert_eq!(Dt::from_secs(Dt::date(2026, 1, 1).at(13, 5).secs()), Dt::date(2026, 1, 1).at(13, 5));
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2000, 2), 29);
    }

    #[test]
    fn iso_weeks() {
        assert_eq!(Dt::date(2026, 12, 2).iso_week(), 49);
        assert_eq!(Dt::date(2027, 1, 1).iso_week(), 53); // Friday: still week 53 of 2026
        assert_eq!(Dt::date(2024, 12, 30).iso_week(), 1);
        assert_eq!(Dt::date(2026, 1, 1).yday(), 1);
    }

    #[test]
    fn parse_and_format() {
        assert_eq!(Dt::parse_date("2026-07-14"), Some(Dt::date(2026, 7, 14)));
        assert_eq!(Dt::parse_date("2026-02-30"), None);
        assert_eq!(Dt::parse_date("soon"), None);
        assert_eq!(hm_fixed(Dt::date(2026, 1, 1).at(0, 5), true), "12:05 AM");
        assert_eq!(hm_fixed(Dt::date(2026, 1, 1).at(13, 42), true), "1:42 PM");
        assert_eq!(hm_fixed(Dt::date(2026, 1, 1).at(9, 3), false), "09:03");
        assert_eq!(span(60), "1 min");
        assert_eq!(span(3600 + 1200), "1 h 20 min");
        assert_eq!(span(3 * 86400), "3 d");
    }
}
