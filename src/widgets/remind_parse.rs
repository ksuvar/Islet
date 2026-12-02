//! Natural-language reminder input: "20m milk", "1h30m stretch", "in 5 min tea", "19:30 call mum",
//! "9pm bins", "tomorrow 9:00 stand-up", "friday 18:00 pay rent", "call mum at 19:30", and the Turkish
//! forms ("20dk süt", "yarın 9:00 toplantı", "cuma 18:00 kira"). Pure, tested.

use super::time::Dt;

const WEEKDAYS: &[&[&str]] = &[
    &["monday", "mon", "pazartesi", "pzt"],
    &["tuesday", "tue", "tues", "salı", "sali"],
    &["wednesday", "wed", "çarşamba", "carsamba", "çar"],
    &["thursday", "thu", "thur", "thurs", "perşembe", "persembe", "per"],
    &["friday", "fri", "cuma"],
    &["saturday", "sat", "cumartesi", "cmt"],
    &["sunday", "sun", "pazar"],
];

fn unit_secs(u: &str) -> Option<i64> {
    Some(match u {
        "s" | "sec" | "secs" | "second" | "seconds" | "sn" | "saniye" => 1,
        "m" | "min" | "mins" | "minute" | "minutes" | "dk" | "dak" | "dakika" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" | "sa" | "saat" => 3600,
        "d" | "day" | "days" | "gün" | "gun" => 86400,
        _ => return None,
    })
}

/// "20m", "1h30m", "90dk" -> seconds.
fn compact_duration(t: &str) -> Option<i64> {
    let (mut total, mut i) = (0i64, 0);
    let cs: Vec<char> = t.chars().collect();
    while i < cs.len() {
        let st = i;
        while i < cs.len() && cs[i].is_ascii_digit() {
            i += 1;
        }
        let n: i64 = cs[st..i].iter().collect::<String>().parse().ok()?;
        let us = i;
        while i < cs.len() && cs[i].is_alphabetic() {
            i += 1;
        }
        total += n * unit_secs(&cs[us..i].iter().collect::<String>())?;
    }
    (total > 0).then_some(total)
}

/// "19:30", "7.15", "9pm", "9:30am" -> (hour, minute). `next` is the following token ("9 pm").
fn clock(t: &str, next: Option<&str>) -> Option<((u32, u32), bool)> {
    let (body, suffix, used_next) = match t.strip_suffix("am").or_else(|| t.strip_suffix("pm")) {
        Some(b) => (b, &t[b.len()..], false),
        None => match next {
            Some(n @ ("am" | "pm")) => (t, n, true),
            _ => (t, "", false),
        },
    };
    let (h, m) = match body.split_once([':', '.']) {
        Some((h, m)) if m.len() == 2 => (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?),
        None if !suffix.is_empty() => (body.parse::<u32>().ok()?, 0),
        _ => return None,
    };
    let h = match suffix {
        "am" if (1..=12).contains(&h) => h % 12,
        "pm" if (1..=12).contains(&h) => h % 12 + 12,
        "" => h,
        _ => return None,
    };
    (h < 24 && m < 60).then_some(((h, m), used_next))
}

#[derive(Default)]
struct When {
    dur: i64,
    day: Option<i64>,
    weekday: Option<u32>,
    clock: Option<(u32, u32)>,
}

/// Reads time words from the front of `toks`; returns how many were used.
fn take(toks: &[String], w: &mut When) -> usize {
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i].as_str();
        let next = toks.get(i + 1).map(|s| s.as_str());
        let filler = matches!(t, "in" | "at" | "on" | "@" | "sonra");
        if filler && i + 1 < toks.len() {
            i += 1;
            continue;
        }
        if let Some(d) = compact_duration(t) {
            w.dur += d;
            i += 1;
        } else if let (Ok(n), Some(u)) = (t.parse::<i64>(), next.and_then(unit_secs)) {
            w.dur += n * u;
            i += 2;
        } else if let Some((c, used_next)) = clock(t, next) {
            w.clock = Some(c);
            i += if used_next { 2 } else { 1 };
        } else if matches!(t, "tomorrow" | "tmrw" | "yarın" | "yarin") {
            w.day = Some(1);
            i += 1;
        } else if matches!(t, "today" | "tonight" | "bugün" | "bugun") {
            w.day = Some(0);
            i += 1;
        } else if let Some(d) = WEEKDAYS.iter().position(|names| names.contains(&t)) {
            w.weekday = Some(d as u32);
            i += 1;
        } else {
            break;
        }
    }
    // A trailing filler with nothing after it belongs to the text.
    while i > 0 && matches!(toks[i - 1].as_str(), "in" | "at" | "on") {
        i -= 1;
    }
    i
}

fn resolve(w: &When, now: Dt) -> Option<Dt> {
    if w.clock.is_none() && w.day.is_none() && w.weekday.is_none() {
        return (w.dur > 0).then(|| now.add_secs(w.dur));
    }
    let (h, m) = w.clock.unwrap_or((9, 0));
    let today = now.day_start();
    let at = |days: i64| today.add_days(days).at(h, m);
    Some(match (w.day, w.weekday) {
        (Some(d), _) => at(d),
        (None, Some(wd)) => {
            let delta = (wd as i64 - now.weekday() as i64).rem_euclid(7);
            let t = at(delta);
            if t <= now { at(delta + 7) } else { t }
        }
        (None, None) => {
            let t = at(0);
            if t <= now { at(1) } else { t }
        }
    })
}

/// (when, text) for a reminder typed as `input` at local time `now`; None when no time was found.
pub fn parse(input: &str, now: Dt) -> Option<(Dt, String)> {
    let words: Vec<&str> = input.split_whitespace().collect();
    let toks: Vec<String> = words.iter().map(|s| s.to_lowercase()).collect();
    let mut w = When::default();
    let n = take(&toks, &mut w);
    if n > 0 {
        return Some((resolve(&w, now)?, words[n..].join(" ")));
    }
    // "call mum at 19:30": time words at the end instead.
    for st in 1..toks.len() {
        let mut w = When::default();
        if take(&toks[st..], &mut w) == toks.len() - st {
            let mut text = words[..st].to_vec();
            while text.last().is_some_and(|t| matches!(t.to_lowercase().as_str(), "at" | "in" | "on")) {
                text.pop();
            }
            return Some((resolve(&w, now)?, text.join(" ")));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // Wednesday 2026-12-02 10:00.
    const NOW: Dt = Dt::date(2026, 12, 2).at(10, 0);

    fn p(s: &str) -> (Dt, String) {
        parse(s, NOW).unwrap_or_else(|| panic!("no time in {s:?}"))
    }

    #[test]
    fn durations() {
        assert_eq!(p("20m milk"), (NOW.add_secs(1200), "milk".into()));
        assert_eq!(p("1h30m stretch"), (NOW.add_secs(5400), "stretch".into()));
        assert_eq!(p("in 5 min tea"), (NOW.add_secs(300), "tea".into()));
        assert_eq!(p("2 hours Pick up Ali"), (NOW.add_secs(7200), "Pick up Ali".into()));
        assert_eq!(p("20dk süt"), (NOW.add_secs(1200), "süt".into()));
        assert_eq!(p("45m").1, "");
    }

    #[test]
    fn clock_times() {
        assert_eq!(p("19:30 call mum"), (Dt::date(2026, 12, 2).at(19, 30), "call mum".into()));
        assert_eq!(p("9:15 standup").0, Dt::date(2026, 12, 3).at(9, 15), "already past today");
        assert_eq!(p("9pm bins"), (Dt::date(2026, 12, 2).at(21, 0), "bins".into()));
        assert_eq!(p("7 pm bins").0, Dt::date(2026, 12, 2).at(19, 0));
        assert_eq!(p("12am x").0, Dt::date(2026, 12, 3).at(0, 0));
        assert_eq!(p("call mum at 19:30"), (Dt::date(2026, 12, 2).at(19, 30), "call mum".into()));
    }

    #[test]
    fn days() {
        assert_eq!(p("tomorrow 9:00 stand-up"), (Dt::date(2026, 12, 3).at(9, 0), "stand-up".into()));
        assert_eq!(p("Tomorrow dentist"), (Dt::date(2026, 12, 3).at(9, 0), "dentist".into()));
        assert_eq!(p("yarın 9:00 toplantı"), (Dt::date(2026, 12, 3).at(9, 0), "toplantı".into()));
        assert_eq!(p("friday 18:00 pay rent"), (Dt::date(2026, 12, 4).at(18, 0), "pay rent".into()));
        assert_eq!(p("wed 9:00 x").0, Dt::date(2026, 12, 9).at(9, 0), "today's time has passed: next week");
        assert_eq!(p("cuma 18:00 kira").0, Dt::date(2026, 12, 4).at(18, 0));
    }

    #[test]
    fn no_time() {
        assert_eq!(parse("buy milk", NOW), None);
        assert_eq!(parse("", NOW), None);
        assert_eq!(parse("meet in the park", NOW), None);
    }
}
