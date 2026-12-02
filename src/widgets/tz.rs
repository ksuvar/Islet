//! Cities -> Windows time zones (and coordinates for sun times), and city wall clocks through the Windows
//! time zone database (`EnumDynamicTimeZoneInformation` + `SystemTimeToTzSpecificLocalTimeEx`), so DST rules
//! come from Windows Update. A place not in the table is matched against the Windows zone names
//! ("(UTC+03:00) Istanbul"), or given as a zone id ("Tokyo Standard Time").

use super::time::Dt;
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, EnumDynamicTimeZoneInformation, GetDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx};

/// (names, Windows zone id, latitude, longitude).
pub const CITIES: &[(&[&str], &str, f64, f64)] = &[
    (&["new york", "nyc", "newyork"], "Eastern Standard Time", 40.71, -74.01),
    (&["washington", "washington dc"], "Eastern Standard Time", 38.9, -77.04),
    (&["boston"], "Eastern Standard Time", 42.36, -71.06),
    (&["miami"], "Eastern Standard Time", 25.76, -80.19),
    (&["atlanta"], "Eastern Standard Time", 33.75, -84.39),
    (&["toronto"], "Eastern Standard Time", 43.65, -79.38),
    (&["montreal"], "Eastern Standard Time", 45.5, -73.57),
    (&["chicago"], "Central Standard Time", 41.88, -87.63),
    (&["dallas"], "Central Standard Time", 32.78, -96.8),
    (&["houston"], "Central Standard Time", 29.76, -95.37),
    (&["mexico city", "mexico"], "Central Standard Time (Mexico)", 19.43, -99.13),
    (&["denver"], "Mountain Standard Time", 39.74, -104.99),
    (&["phoenix"], "US Mountain Standard Time", 33.45, -112.07),
    (&["los angeles", "la"], "Pacific Standard Time", 34.05, -118.24),
    (&["san francisco", "sf"], "Pacific Standard Time", 37.77, -122.42),
    (&["seattle"], "Pacific Standard Time", 47.61, -122.33),
    (&["vancouver"], "Pacific Standard Time", 49.28, -123.12),
    (&["anchorage"], "Alaskan Standard Time", 61.22, -149.9),
    (&["honolulu", "hawaii"], "Hawaiian Standard Time", 21.31, -157.86),
    (&["sao paulo"], "E. South America Standard Time", -23.55, -46.63),
    (&["rio de janeiro", "rio"], "E. South America Standard Time", -22.91, -43.17),
    (&["buenos aires"], "Argentina Standard Time", -34.6, -58.38),
    (&["santiago"], "Pacific SA Standard Time", -33.45, -70.67),
    (&["bogota"], "SA Pacific Standard Time", 4.71, -74.07),
    (&["lima"], "SA Pacific Standard Time", -12.05, -77.04),
    (&["london", "londra"], "GMT Standard Time", 51.51, -0.13),
    (&["dublin"], "GMT Standard Time", 53.35, -6.26),
    (&["lisbon", "lizbon"], "GMT Standard Time", 38.72, -9.14),
    (&["reykjavik"], "Greenwich Standard Time", 64.15, -21.94),
    (&["paris"], "Romance Standard Time", 48.86, 2.35),
    (&["brussels", "bruksel"], "Romance Standard Time", 50.85, 4.35),
    (&["madrid"], "Romance Standard Time", 40.42, -3.7),
    (&["barcelona"], "Romance Standard Time", 41.39, 2.17),
    (&["berlin"], "W. Europe Standard Time", 52.52, 13.4),
    (&["amsterdam"], "W. Europe Standard Time", 52.37, 4.9),
    (&["rome", "roma"], "W. Europe Standard Time", 41.9, 12.5),
    (&["milan", "milano"], "W. Europe Standard Time", 45.46, 9.19),
    (&["vienna", "viyana"], "W. Europe Standard Time", 48.21, 16.37),
    (&["zurich"], "W. Europe Standard Time", 47.38, 8.54),
    (&["stockholm"], "W. Europe Standard Time", 59.33, 18.07),
    (&["oslo"], "W. Europe Standard Time", 59.91, 10.75),
    (&["munich", "munih"], "W. Europe Standard Time", 48.14, 11.58),
    (&["warsaw", "varsova"], "Central European Standard Time", 52.23, 21.01),
    (&["prague", "prag"], "Central Europe Standard Time", 50.08, 14.44),
    (&["budapest", "budapeste"], "Central Europe Standard Time", 47.5, 19.04),
    (&["athens", "atina"], "GTB Standard Time", 37.98, 23.73),
    (&["bucharest", "bukres"], "GTB Standard Time", 44.43, 26.1),
    (&["helsinki"], "FLE Standard Time", 60.17, 24.94),
    (&["kyiv", "kiev", "kiyev"], "FLE Standard Time", 50.45, 30.52),
    (&["istanbul"], "Turkey Standard Time", 41.01, 28.98),
    (&["ankara"], "Turkey Standard Time", 39.93, 32.86),
    (&["izmir"], "Turkey Standard Time", 38.42, 27.14),
    (&["antalya"], "Turkey Standard Time", 36.9, 30.7),
    (&["bursa"], "Turkey Standard Time", 40.19, 29.06),
    (&["cairo", "kahire"], "Egypt Standard Time", 30.04, 31.24),
    (&["johannesburg"], "South Africa Standard Time", -26.2, 28.05),
    (&["lagos"], "W. Central Africa Standard Time", 6.52, 3.38),
    (&["nairobi"], "E. Africa Standard Time", -1.29, 36.82),
    (&["moscow", "moskova"], "Russian Standard Time", 55.76, 37.62),
    (&["dubai"], "Arabian Standard Time", 25.2, 55.27),
    (&["riyadh", "riyad"], "Arab Standard Time", 24.71, 46.68),
    (&["doha"], "Arab Standard Time", 25.29, 51.53),
    (&["tehran", "tahran"], "Iran Standard Time", 35.69, 51.39),
    (&["baku"], "Azerbaijan Standard Time", 40.41, 49.87),
    (&["tbilisi", "tiflis"], "Georgian Standard Time", 41.72, 44.79),
    (&["karachi"], "Pakistan Standard Time", 24.86, 67.0),
    (&["delhi", "new delhi", "yeni delhi"], "India Standard Time", 28.61, 77.21),
    (&["mumbai"], "India Standard Time", 19.08, 72.88),
    (&["bangalore", "bengaluru"], "India Standard Time", 12.97, 77.59),
    (&["dhaka"], "Bangladesh Standard Time", 23.81, 90.41),
    (&["bangkok"], "SE Asia Standard Time", 13.76, 100.5),
    (&["jakarta", "cakarta"], "SE Asia Standard Time", -6.2, 106.85),
    (&["singapore", "singapur"], "Singapore Standard Time", 1.35, 103.82),
    (&["kuala lumpur"], "Singapore Standard Time", 3.14, 101.69),
    (&["beijing", "pekin"], "China Standard Time", 39.9, 116.4),
    (&["shanghai", "sanghay"], "China Standard Time", 31.23, 121.47),
    (&["hong kong"], "China Standard Time", 22.32, 114.17),
    (&["taipei"], "Taipei Standard Time", 25.03, 121.57),
    (&["seoul", "seul"], "Korea Standard Time", 37.57, 126.98),
    (&["tokyo"], "Tokyo Standard Time", 35.68, 139.69),
    (&["osaka"], "Tokyo Standard Time", 34.69, 135.5),
    (&["sydney", "sidney"], "AUS Eastern Standard Time", -33.87, 151.21),
    (&["melbourne"], "AUS Eastern Standard Time", -37.81, 144.96),
    (&["brisbane"], "E. Australia Standard Time", -27.47, 153.03),
    (&["perth"], "W. Australia Standard Time", -31.95, 115.86),
    (&["adelaide"], "Cen. Australia Standard Time", -34.93, 138.6),
    (&["auckland"], "New Zealand Standard Time", -36.85, 174.76),
];

/// Lowercase, accents and Turkish letters folded to ASCII, so "İstanbul", "São Paulo" and "Münih" match.
pub fn fold(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            'ı' | 'í' | 'ì' | 'î' | 'ï' => Some('i'),
            'ş' | 'ș' => Some('s'),
            'ğ' => Some('g'),
            'ü' | 'ú' | 'ù' | 'û' => Some('u'),
            'ö' | 'ó' | 'ò' | 'ô' | 'õ' => Some('o'),
            'ç' => Some('c'),
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => Some('a'),
            'é' | 'è' | 'ê' | 'ë' => Some('e'),
            'ñ' => Some('n'),
            '\u{307}' => None, // the dot of a lowercased "İ"
            c => Some(c),
        })
        .collect()
}

/// The table entry for a city name.
pub fn city(name: &str) -> Option<&'static (&'static [&'static str], &'static str, f64, f64)> {
    let n = fold(name);
    CITIES.iter().find(|(names, ..)| names.contains(&n.as_str()))
}

fn w(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())])
}

/// Every Windows time zone (id + display name), read once.
fn zones() -> &'static [(String, String, DYNAMIC_TIME_ZONE_INFORMATION)] {
    thread_local! {
        static Z: &'static [(String, String, DYNAMIC_TIME_ZONE_INFORMATION)] = {
            let mut v = Vec::new();
            for i in 0.. {
                let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
                if unsafe { EnumDynamicTimeZoneInformation(i, &mut z) } != 0 {
                    break;
                }
                let id = w(&z.TimeZoneKeyName);
                let display = display_name(&id).unwrap_or_default();
                v.push((id, display, z));
            }
            Box::leak(v.into_boxed_slice())
        };
    }
    Z.with(|z| *z)
}

fn display_name(id: &str) -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::HSTRING;
    let key = HSTRING::from(format!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Time Zones\\{id}"));
    let mut buf = [0u16; 160];
    let mut len = (buf.len() * 2) as u32;
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &key, windows::core::w!("Display"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as _), Some(&mut len)) }.ok().ok()?;
    Some(w(&buf))
}

/// The Windows zone for a place: table city, zone id, or a zone whose display name mentions it.
pub fn zone_for(place: &str) -> Option<&'static DYNAMIC_TIME_ZONE_INFORMATION> {
    let id = city(place).map(|c| c.1);
    let f = fold(place);
    if f.is_empty() {
        return None;
    }
    zones().iter().find(|(zid, disp, _)| match id {
        Some(id) => zid == id,
        None => fold(zid) == f || fold(disp).contains(&f),
    }).map(|(_, _, z)| z)
}

/// Wall clock of `zone` at unix time `t`.
pub fn wall_clock(zone: &DYNAMIC_TIME_ZONE_INFORMATION, t: i64) -> Option<Dt> {
    let u = Dt::from_secs(t);
    let st = SYSTEMTIME { wYear: u.y as u16, wMonth: u.mo as u16, wDay: u.d as u16, wHour: u.h as u16, wMinute: u.mi as u16, wSecond: u.s as u16, ..Default::default() };
    let mut out = SYSTEMTIME::default();
    unsafe { SystemTimeToTzSpecificLocalTimeEx(Some(zone), &st, &mut out) }.ok()?;
    Some(Dt { y: out.wYear as i32, mo: out.wMonth as u32, d: out.wDay as u32, h: out.wHour as u32, mi: out.wMinute as u32, s: out.wSecond as u32 })
}

/// Windows id of the PC's own time zone.
pub fn local_zone_id() -> String {
    let mut z = DYNAMIC_TIME_ZONE_INFORMATION::default();
    unsafe { GetDynamicTimeZoneInformation(&mut z) };
    w(&z.TimeZoneKeyName)
}

/// Coordinates for sun times: the chosen place if the table knows it, else the first city of the PC's zone.
pub fn coords(place: &str) -> Option<(f64, f64, &'static str)> {
    if let Some(c) = city(place) {
        return Some((c.2, c.3, c.0[0]));
    }
    let id = local_zone_id();
    CITIES.iter().find(|c| c.1 == id).map(|c| (c.2, c.3, c.0[0]))
}

/// "−8h", "+5:30h", "same time" offsets between two wall clocks.
pub fn offset_label(city: Dt, local: Dt) -> String {
    let m = (city.secs() - local.secs()) / 60;
    let m = (m as f64 / 15.0).round() as i64 * 15;
    if m == 0 {
        return "±0".into();
    }
    let sign = if m < 0 { '\u{2212}' } else { '+' };
    let m = m.abs();
    if m % 60 == 0 { format!("{sign}{}h", m / 60) } else { format!("{sign}{}:{:02}h", m / 60, m % 60) }
}

/// Title case for a typed place ("new york" -> "New York").
pub fn pretty(place: &str) -> String {
    place
        .split_whitespace()
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect::<String>()).unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn city_lookup_folds() {
        assert_eq!(city("İstanbul").map(|c| c.1), Some("Turkey Standard Time"));
        assert_eq!(city("  New York ").map(|c| c.1), Some("Eastern Standard Time"));
        assert_eq!(city("São Paulo").map(|c| c.1), Some("E. South America Standard Time"));
        assert_eq!(city("Atlantis"), None);
        assert_eq!(fold("Çarşı Ğ"), "carsi g");
        assert_eq!(pretty("new york"), "New York");
    }

    #[test]
    fn offsets() {
        let l = Dt::date(2026, 12, 2).at(13, 42);
        assert_eq!(offset_label(Dt::date(2026, 12, 2).at(5, 42), l), "\u{2212}8h");
        assert_eq!(offset_label(Dt::date(2026, 12, 2).at(16, 12), l), "+2:30h");
        assert_eq!(offset_label(l, l), "±0");
    }

    #[test]
    fn every_table_zone_is_a_windows_zone_id_shape() {
        for (names, id, lat, lon) in CITIES {
            assert!(!names.is_empty() && names.iter().all(|n| *n == fold(n)), "{names:?} must be folded");
            assert!(id.ends_with("Time") || id.ends_with("(Mexico)"), "{id}");
            assert!(lat.abs() <= 90.0 && lon.abs() <= 180.0);
        }
    }
}
