//! A small iCalendar (RFC 5545) reader for the Today widget: VEVENTs with SUMMARY, DTSTART/DTEND (date,
//! floating, UTC or TZID), DURATION, RRULE (DAILY/WEEKLY/MONTHLY/YEARLY with INTERVAL, COUNT, UNTIL, BYDAY),
//! EXDATE and STATUS:CANCELLED. `upcoming` expands repeats into the next occurrences.
//!
//! shortcut: TZID times are taken as local wall clock (no IANA zone table); fine for calendars kept in the
//! user's own zone, off by the zone difference otherwise. Upgrade with a TZID -> Windows zone map if needed.

use super::time::Dt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub freq: Freq,
    pub interval: u32,
    pub count: Option<u32>,
    pub until: Option<Dt>,
    /// Weekdays, 0 = Monday.
    pub byday: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub summary: String,
    pub location: String,
    /// Local wall clock.
    pub start: Dt,
    /// Seconds from start to end (all-day events: whole days).
    pub dur: i64,
    pub all_day: bool,
    pub rule: Option<Rule>,
    pub exdates: Vec<Dt>,
}

/// One concrete occurrence.
#[derive(Clone, Debug, PartialEq)]
pub struct Occ {
    pub start: Dt,
    pub end: Dt,
    pub all_day: bool,
    pub summary: String,
}

/// Joins folded lines (CRLF followed by a space or tab continues the previous line).
fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        match line.strip_prefix([' ', '\t']) {
            Some(rest) if !out.is_empty() => out.last_mut().unwrap().push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push(' '),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// "20261202" / "20261202T093000" / "20261202T093000Z" -> (wall clock, date only, utc).
fn parse_dt(v: &str) -> Option<(Dt, bool, bool)> {
    let v = v.trim();
    let n = |a: usize, b: usize| v.get(a..b)?.parse::<u32>().ok();
    let date = Dt::date(n(0, 4)? as i32, n(4, 6)?, n(6, 8)?);
    if v.len() == 8 {
        return Some((date, true, false));
    }
    if v.as_bytes().get(8) != Some(&b'T') {
        return None;
    }
    let t = date.at(n(9, 11)?, n(11, 13)?);
    let t = Dt { s: n(13, 15).unwrap_or(0), ..t };
    Some((t, false, v.ends_with('Z')))
}

/// "P1D", "PT1H30M", "P1W" -> seconds.
fn parse_duration(v: &str) -> Option<i64> {
    let (neg, v) = match v.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    let v = v.strip_prefix('P')?;
    let (mut total, mut num) = (0i64, String::new());
    for c in v.chars() {
        match c {
            '0'..='9' => num.push(c),
            'T' => {}
            _ => {
                let k = match c {
                    'W' => 604800,
                    'D' => 86400,
                    'H' => 3600,
                    'M' => 60,
                    'S' => 1,
                    _ => return None,
                };
                total += num.parse::<i64>().ok()? * k;
                num.clear();
            }
        }
    }
    Some(if neg { -total } else { total })
}

fn weekday(code: &str) -> Option<u32> {
    // BYDAY entries may carry an ordinal ("1MO", "-1FR"); only the day is used.
    let code = code.trim_start_matches(|c: char| c == '+' || c == '-' || c.is_ascii_digit());
    ["MO", "TU", "WE", "TH", "FR", "SA", "SU"].iter().position(|d| *d == code).map(|i| i as u32)
}

fn parse_rule(v: &str, to_local: &dyn Fn(Dt) -> Dt) -> Option<Rule> {
    let mut r = Rule { freq: Freq::Daily, interval: 1, count: None, until: None, byday: Vec::new() };
    let mut freq = None;
    for part in v.split(';') {
        let (k, val) = part.split_once('=')?;
        match k {
            "FREQ" => {
                freq = Some(match val {
                    "DAILY" => Freq::Daily,
                    "WEEKLY" => Freq::Weekly,
                    "MONTHLY" => Freq::Monthly,
                    "YEARLY" => Freq::Yearly,
                    _ => return None, // HOURLY etc.: not shown
                })
            }
            "INTERVAL" => r.interval = val.parse().ok().filter(|&i| i > 0)?,
            "COUNT" => r.count = val.parse().ok(),
            "UNTIL" => {
                let (t, date, utc) = parse_dt(val)?;
                r.until = Some(if date { t.at(23, 59) } else if utc { to_local(t) } else { t });
            }
            "BYDAY" => r.byday = val.split(',').filter_map(weekday).collect(),
            _ => {}
        }
    }
    r.freq = freq?;
    Some(r)
}

/// Parses every VEVENT. `to_local` converts UTC wall clock to local wall clock.
pub fn parse(text: &str, to_local: &dyn Fn(Dt) -> Dt) -> Vec<Event> {
    let mut out = Vec::new();
    let mut cur: Option<(Event, Option<i64>, bool)> = None; // (event, explicit end secs, cancelled)
    let mut depth = 0; // nested components (VALARM) inside an event
    for line in unfold(text) {
        let Some((head, value)) = line.split_once(':') else { continue };
        let mut params = head.split(';');
        let name = params.next().unwrap_or("").to_ascii_uppercase();
        let params: Vec<&str> = params.collect();
        match (name.as_str(), value) {
            ("BEGIN", "VEVENT") => {
                let e = Event { summary: String::new(), location: String::new(), start: Dt::default(), dur: 0, all_day: false, rule: None, exdates: Vec::new() };
                cur = Some((e, None, false));
                depth = 0;
            }
            ("BEGIN", _) if cur.is_some() => depth += 1,
            ("END", "VEVENT") => {
                if let Some((mut e, end, cancelled)) = cur.take()
                    && !cancelled
                    && e.start.y > 0
                {
                    e.dur = match end {
                        Some(end) => (end - e.start.secs()).max(0),
                        None if e.dur > 0 => e.dur,
                        None if e.all_day => 86400,
                        None => 0,
                    };
                    out.push(e);
                }
            }
            ("END", _) if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            _ => {
                let Some((e, end, cancelled)) = cur.as_mut() else { continue };
                let time = |v: &str| {
                    let (t, date, utc) = parse_dt(v)?;
                    Some((if utc { to_local(t) } else { t }, date || params.contains(&"VALUE=DATE")))
                };
                match name.as_str() {
                    "SUMMARY" => e.summary = unescape(value).trim().to_string(),
                    "LOCATION" => e.location = unescape(value).trim().to_string(),
                    "DTSTART" => {
                        if let Some((t, date)) = time(value) {
                            (e.start, e.all_day) = (t, date);
                        }
                    }
                    "DTEND" => *end = time(value).map(|(t, _)| t.secs()),
                    "DURATION" => e.dur = parse_duration(value).unwrap_or(0).max(0),
                    "RRULE" => e.rule = parse_rule(value, to_local),
                    "EXDATE" => e.exdates.extend(value.split(',').filter_map(|v| time(v).map(|(t, _)| t))),
                    "STATUS" if value.eq_ignore_ascii_case("CANCELLED") => *cancelled = true,
                    _ => {}
                }
            }
        }
    }
    out
}

fn add_months(t: Dt, n: i64) -> Option<Dt> {
    let m0 = t.y as i64 * 12 + t.mo as i64 - 1 + n;
    let (y, mo) = (m0.div_euclid(12) as i32, (m0.rem_euclid(12) + 1) as u32);
    (t.d <= super::time::days_in_month(y, mo)).then_some(Dt { y, mo, ..t })
}

/// Occurrence starts of `e` in order, at most `limit` of them (COUNT and UNTIL respected).
fn starts(e: &Event, until: Dt, limit: usize) -> Vec<Dt> {
    let Some(r) = &e.rule else { return vec![e.start] };
    let end = r.until.map_or(until, |u| u.min(until));
    let mut out = Vec::new();
    let mut n = 0u32; // occurrences counted for COUNT (also the ones before `now`)
    let mut push = |t: Dt, out: &mut Vec<Dt>| -> bool {
        if t > end || r.count.is_some_and(|c| n >= c) || out.len() >= limit {
            return false;
        }
        n += 1;
        out.push(t);
        true
    };
    let iv = r.interval as i64;
    match r.freq {
        Freq::Weekly if !r.byday.is_empty() => {
            let mut days = r.byday.clone();
            days.sort_unstable();
            let monday = e.start.add_days(-(e.start.weekday() as i64));
            'weeks: for w in 0.. {
                for &d in &days {
                    let t = monday.add_days(w * 7 * iv + d as i64);
                    if t < e.start {
                        continue;
                    }
                    if !push(t, &mut out) {
                        break 'weeks;
                    }
                }
            }
        }
        _ => {
            for k in 0.. {
                let t = match r.freq {
                    Freq::Daily => Some(e.start.add_days(k * iv)),
                    Freq::Weekly => Some(e.start.add_days(k * 7 * iv)),
                    Freq::Monthly => add_months(e.start, k * iv),
                    Freq::Yearly => add_months(e.start, k * 12 * iv),
                };
                if k > 4000 {
                    break;
                }
                match t {
                    Some(t) if !push(t, &mut out) => break,
                    _ => {}
                }
            }
        }
    }
    out
}

/// The next `n` occurrences that have not ended by `now`, up to `days` ahead, soonest first.
pub fn upcoming(events: &[Event], now: Dt, days: i64, n: usize) -> Vec<Occ> {
    let horizon = now.add_days(days);
    let mut out: Vec<Occ> = Vec::new();
    for e in events {
        for s in starts(e, horizon, 5000) {
            let end = s.add_secs(e.dur);
            let ended = if e.all_day { end <= now.day_start() } else { end <= now && !(e.dur == 0 && s >= now) };
            if ended || s > horizon || e.exdates.contains(&s) {
                continue;
            }
            out.push(Occ { start: s, end, all_day: e.all_day, summary: e.summary.clone() });
        }
    }
    out.sort_by(|a, b| a.start.cmp(&b.start).then(b.all_day.cmp(&a.all_day)));
    out.truncate(n);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAL: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
BEGIN:VEVENT\r\nSUMMARY:Stand-up\r\nDTSTART;TZID=Europe/Istanbul:20261130T093000\r\nDTEND;TZID=Europe/Istanbul:20261130T094500\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO,WE,FR;COUNT=6\r\nEXDATE;TZID=Europe/Istanbul:20261204T093000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nSUMMARY:Dentist\\, Dr. Ay\r\n  with a long\r\n  folded name\r\nDTSTART:20261202T120000Z\r\nDURATION:PT1H\r\n\
BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nSUMMARY:alarm text\r\nEND:VALARM\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nSUMMARY:Holiday\r\nDTSTART;VALUE=DATE:20261203\r\nDTEND;VALUE=DATE:20261205\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nSUMMARY:Cancelled thing\r\nSTATUS:CANCELLED\r\nDTSTART:20261202T150000\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nSUMMARY:Birthday\r\nDTSTART;VALUE=DATE:20000105\r\nRRULE:FREQ=YEARLY\r\nEND:VEVENT\r\n\
END:VCALENDAR\r\n";

    fn plus3(t: Dt) -> Dt {
        t.add_secs(3 * 3600)
    }

    #[test]
    fn parses_events() {
        let ev = parse(CAL, &plus3);
        assert_eq!(ev.len(), 4, "the cancelled one is dropped");
        assert_eq!(ev[1].summary, "Dentist, Dr. Ay with a long folded name");
        assert_eq!(ev[1].start, Dt::date(2026, 12, 2).at(15, 0), "UTC converted");
        assert_eq!(ev[1].dur, 3600);
        assert!(ev[2].all_day);
        assert_eq!(ev[2].dur, 2 * 86400);
        let r = ev[0].rule.as_ref().unwrap();
        assert_eq!((r.freq, r.count, r.byday.clone()), (Freq::Weekly, Some(6), vec![0, 2, 4]));
        assert_eq!(parse_duration("P1DT2H"), Some(93600));
        assert_eq!(parse_duration("P2W"), Some(1209600));
    }

    #[test]
    fn expands_repeats() {
        let ev = parse(CAL, &plus3);
        let now = Dt::date(2026, 12, 2).at(10, 0);
        let next = upcoming(&ev, now, 14, 10);
        let got: Vec<(Dt, &str)> = next.iter().map(|o| (o.start, o.summary.as_str())).collect();
        assert_eq!(
            got,
            vec![
                (Dt::date(2026, 12, 2).at(15, 0), "Dentist, Dr. Ay with a long folded name"),
                (Dt::date(2026, 12, 3), "Holiday"),
                // Friday the 4th is an EXDATE; COUNT=6 from Mon 30 Nov ends on Fri 11 Dec.
                (Dt::date(2026, 12, 7).at(9, 30), "Stand-up"),
                (Dt::date(2026, 12, 9).at(9, 30), "Stand-up"),
                (Dt::date(2026, 12, 11).at(9, 30), "Stand-up"),
            ]
        );
        // Wednesday's stand-up already ended at 09:45.
        let early = upcoming(&ev, Dt::date(2026, 12, 2).at(9, 40), 1, 1);
        assert_eq!(early[0].start, Dt::date(2026, 12, 2).at(9, 30), "still running");
        let bday = upcoming(&ev, Dt::date(2027, 1, 1), 10, 1);
        assert_eq!(bday[0].start, Dt::date(2027, 1, 5));
    }

    #[test]
    fn monthly_skips_short_months() {
        let e = parse("BEGIN:VEVENT\nSUMMARY:Rent\nDTSTART:20260131T090000\nRRULE:FREQ=MONTHLY;UNTIL=20260601T000000Z\nEND:VEVENT\n", &|t| t);
        let all = upcoming(&e, Dt::date(2026, 1, 1), 365, 20);
        let months: Vec<u32> = all.iter().map(|o| o.start.mo).collect();
        assert_eq!(months, vec![1, 3, 5]);
    }
}
