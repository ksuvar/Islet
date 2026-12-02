//! Synced lyrics from LRCLIB (lrclib.net, free, no key): one HTTPS search per song on a short-lived
//! thread (WinHTTP), only while the lyrics option is on and the drawer asks. The result comes back as
//! `Event::Custom(EVENT, {"key": .., "lines": [[seconds, "text"], ..], "status": "ok" | "none"})`.

use crate::event::{Event, Sender};
use serde_json::{Value, json};

pub const EVENT: &str = "music.lyrics";
const HOST: &str = "lrclib.net";
const MAX_BODY: usize = 4 << 20;

/// Starts a lookup; the answer (or `"status": "none"`) arrives as an event tagged with `key`.
pub fn fetch(out: Sender, key: String, title: String, artist: String, duration: f64) {
    let spawned = std::thread::Builder::new().name("lyrics".into()).spawn(move || {
        let q = format!("/api/search?track_name={}&artist_name={}", encode(&clean_title(&title)), encode(&artist));
        let lines = match get(&q) {
            Ok(body) => serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| pick(v.as_array()?, duration).map(parse_lrc))
                .unwrap_or_default(),
            Err(e) => {
                crate::log_warn!("lyrics: request failed: {e}");
                Vec::new()
            }
        };
        let status = if lines.is_empty() { "none" } else { "ok" };
        out.send(Event::Custom(EVENT, json!({ "key": key, "status": status, "lines": lines })));
    });
    if let Err(e) = spawned {
        crate::log_warn!("lyrics: thread not started: {e}");
    }
}

/// Music videos (a browser playing a clip) get no lyrics.
pub fn is_video(title: &str) -> bool {
    let t = title.to_lowercase();
    ["official video", "music video", "official mv", "[mv]", "(mv)", "m/v", "lyric video", "lyrics video", "visualizer", "official clip", "videoclip"]
        .iter()
        .any(|w| t.contains(w))
}

/// Drops "(Official Audio)", "[Remastered 2011]", "- Remastered" style tails that break the lookup.
pub fn clean_title(title: &str) -> String {
    let mut t = title.to_string();
    for (open, close) in [('(', ')'), ('[', ']')] {
        // Last group first, so "(feat. X) (Official Audio)" keeps the feat.
        while let Some(a) = t.rfind(open)
            && let Some(b) = t[a..].find(close).map(|b| a + b)
        {
            let inner = t[a + 1..b].to_lowercase();
            if ["official", "audio", "remaster", "lyrics", "explicit", "hd", "4k", "visuali"].iter().any(|w| inner.contains(w)) {
                t.replace_range(a..=b, "");
            } else {
                break;
            }
        }
    }
    if let Some(i) = t.to_lowercase().find(" - remaster") {
        t.truncate(i);
    }
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The best search hit with synced lyrics: closest duration (within 5 s when we know ours).
fn pick(hits: &[Value], duration: f64) -> Option<&str> {
    hits.iter()
        .filter_map(|h| Some((h.get("syncedLyrics")?.as_str()?, h.get("duration").and_then(Value::as_f64).unwrap_or(0.0))))
        .filter(|(s, d)| !s.trim().is_empty() && (duration <= 0.0 || (d - duration).abs() <= 5.0))
        .min_by(|a, b| (a.1 - duration).abs().total_cmp(&(b.1 - duration).abs()))
        .map(|(s, _)| s)
}

/// LRC "[mm:ss.xx] text" lines -> (seconds, text), sorted. Several time tags on one line repeat it.
pub fn parse_lrc(s: &str) -> Vec<(f64, String)> {
    let mut out = Vec::new();
    for line in s.lines() {
        let mut rest = line.trim();
        let mut times = Vec::new();
        while let Some(r) = rest.strip_prefix('[') {
            let Some(end) = r.find(']') else { break };
            let tag = &r[..end];
            rest = &r[end + 1..];
            if let Some((m, sec)) = tag.split_once(':')
                && let (Ok(m), Ok(sec)) = (m.trim().parse::<f64>(), sec.trim().parse::<f64>())
            {
                times.push(m * 60.0 + sec);
            }
        }
        let text = rest.trim();
        out.extend(times.into_iter().map(|t| (t, text.to_string())));
    }
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    out
}

/// Index of the line being sung at `pos` seconds.
pub fn current_line(lines: &[(f64, String)], pos: f64) -> Option<usize> {
    lines.partition_point(|(t, _)| *t <= pos).checked_sub(1)
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Blocking HTTPS GET on `HOST`; 10 s timeouts, body capped at `MAX_BODY`.
fn get(path: &str) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Networking::WinHttp::*;
    use windows::core::{HSTRING, PCWSTR, w};

    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let ok = |h: *mut core::ffi::c_void| if h.is_null() { Err(windows::core::Error::from_thread()) } else { Ok(H(h)) };
    unsafe {
        let ua = HSTRING::from(concat!("Islet/", env!("CARGO_PKG_VERSION")));
        let session = ok(WinHttpOpen(&ua, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 10_000)?;
        let conn = ok(WinHttpConnect(session.0, &HSTRING::from(HOST), INTERNET_DEFAULT_HTTPS_PORT, 0))?;
        let req = ok(WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE))?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;
        let (mut status, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(req.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut status as *mut u32 as _), &mut len, std::ptr::null_mut())?;
        if status != 200 {
            crate::log_warn!("lyrics: HTTP {status}");
            return Err(E_FAIL.into());
        }
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail)?;
            if avail == 0 {
                break;
            }
            let at = body.len();
            if at + avail as usize > MAX_BODY {
                return Err(E_FAIL.into());
            }
            body.resize(at + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(req.0, body[at..].as_mut_ptr() as _, avail, &mut read)?;
            body.truncate(at + read as usize);
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc_parses_and_sorts() {
        let l = parse_lrc("[ar: x]\n[00:12.50] Second\n[00:01.00]First\n[01:02.00][00:30.00] Twice\n\nplain");
        let t: Vec<f64> = l.iter().map(|x| x.0).collect();
        assert_eq!(t, vec![1.0, 12.5, 30.0, 62.0]);
        assert_eq!(l[0].1, "First");
        assert_eq!(l[2].1, "Twice");
        assert_eq!(current_line(&l, 0.5), None);
        assert_eq!(current_line(&l, 12.5), Some(1));
        assert_eq!(current_line(&l, 500.0), Some(3));
    }

    #[test]
    fn videos_and_titles() {
        assert!(is_video("Song (Official Music Video)"));
        assert!(is_video("Song [MV]"));
        assert!(!is_video("Video Games"));
        assert_eq!(clean_title("Song (Official Audio)"), "Song");
        assert_eq!(clean_title("Song [Remastered 2011]"), "Song");
        assert_eq!(clean_title("Song - Remastered 2009"), "Song");
        assert_eq!(clean_title("Song (feat. Someone)"), "Song (feat. Someone)");
        assert_eq!(clean_title("Song (feat. X) (Official Audio)"), "Song (feat. X)");
    }

    #[test]
    fn picks_the_closest_synced_hit() {
        let hits = json!([
            {"duration": 200.0, "syncedLyrics": null, "plainLyrics": "x"},
            {"duration": 230.0, "syncedLyrics": "[00:01.00]far"},
            {"duration": 201.0, "syncedLyrics": "[00:01.00]near"},
        ]);
        let h = hits.as_array().unwrap();
        assert_eq!(pick(h, 200.0), Some("[00:01.00]near"));
        assert_eq!(pick(h, 100.0), None);
        assert!(pick(h, 0.0).is_some());
        assert_eq!(encode("a b&ç"), "a%20b%26%C3%A7");
    }
}
