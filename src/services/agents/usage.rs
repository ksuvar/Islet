//! Plan usage limits of coding agents, from documented local sources only (nothing is sent anywhere, no
//! credentials are read):
//! - Codex: its session logs `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*.jsonl` (default `~/.codex`). Each turn
//!   writes `{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent",
//!   "window_minutes","resets_at"},"secondary":{..}}}}`; we read the tail of the newest file, read-only, on a
//!   short-lived thread, and only when its write time changed.
//!   Older Codex versions wrote `resets_in_seconds` instead of `resets_at`.
//! - Claude Code: the JSON its status line command gets on stdin (`rate_limits.five_hour` / `seven_day` with
//!   `used_percentage` and `resets_at`, claude.ai subscribers only). The opt-in `claude_limits` connector sets
//!   `statusLine` to post that JSON to `/agent?source=claude&event=StatusLine`; only `rate_limits` is kept.
//!   The command throws curl's output away (`-o NUL`), so the row stays empty and whatever answers on the port
//!   (an error page, or another program while Islet is not running) cannot put text or links in it.
//! - Gemini CLI and the others have no documented local source for plan limits, so they are not shown.

use crate::event::{Event, Sender};
use crate::services::http::{Request, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// How much of the newest Codex log we read from the end (token_count lines follow every turn).
const TAIL: u64 = 256 * 1024;
/// The reader thread's answer: `Option<Limits>` as JSON.
pub const CODEX_EVENT: &str = "agents.usage.codex";

/// The last log read: (path, write time, result). An unchanged file is not read again.
static LAST: Mutex<Option<(PathBuf, SystemTime, Option<Limits>)>> = Mutex::new(None);
/// A reader thread is running.
static BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// Window length in minutes (300 = 5 hours, 10080 = a week); 0 = unknown.
    pub minutes: u32,
    /// Percent used, 0..100 (can go past 100).
    pub used: f32,
    /// Unix seconds when the window resets.
    pub resets_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    pub windows: Vec<Window>,
    /// Unix seconds the numbers are from (Codex: the log's write time; Claude: when its status line sent them).
    /// Use on claude.ai or in the ChatGPT app counts too but is not seen, so older numbers can be too low.
    pub at: i64,
}

impl Limits {
    /// Windows that have not reset yet (Claude Code drops them the same way).
    pub fn live(&self, now: i64) -> Vec<&Window> {
        self.windows.iter().filter(|w| w.resets_at.is_none_or(|r| r > now)).collect()
    }

    /// The most used live window's percent.
    pub fn peak(&self, now: i64) -> Option<f32> {
        self.live(now).iter().map(|w| w.used).reduce(f32::max)
    }
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// 0 = normal, 1 = amber (80 %), 2 = red (95 %).
pub fn level(used: f32) -> u8 {
    if used >= 95.0 {
        2
    } else if used >= 80.0 {
        1
    } else {
        0
    }
}

/// Seconds until a reset as (days, hours, minutes), rounded up to the minute.
pub fn split(secs: i64) -> (i64, i64, i64) {
    let m = (secs.max(0) + 59) / 60;
    (m / 1440, m % 1440 / 60, m % 60)
}

/// Claude Code's `rate_limits` object (status line input), received at `at`. `None` when it holds no window.
pub fn from_claude(rl: &Value, at: i64) -> Option<Limits> {
    let windows: Vec<Window> = [("five_hour", 300), ("seven_day", 10080)]
        .iter()
        .filter_map(|(k, minutes)| {
            let w = rl.get(k)?;
            Some(Window { minutes: *minutes, used: w.get("used_percentage")?.as_f64()? as f32, resets_at: w.get("resets_at").and_then(Value::as_i64) })
        })
        .collect();
    (!windows.is_empty()).then_some(Limits { windows, at })
}

/// One Codex `RateLimitWindow`; legacy `resets_in_seconds` counts from `base` (the log file's write time).
fn codex_window(w: &Value, base: i64) -> Option<Window> {
    let resets_at = w.get("resets_at").and_then(Value::as_i64).or_else(|| w.get("resets_in_seconds").and_then(Value::as_i64).map(|s| base + s));
    Some(Window { minutes: w.get("window_minutes").and_then(Value::as_u64).unwrap_or(0) as u32, used: w.get("used_percent")?.as_f64()? as f32, resets_at })
}

/// The last rate-limit snapshot in the text of a Codex session log (or its tail), written at `base`.
pub fn from_codex_log(text: &str, base: i64) -> Option<Limits> {
    text.lines().rev().filter(|l| l.contains("\"rate_limits\"")).find_map(|l| {
        let v: Value = serde_json::from_str(l).ok()?;
        let p = v.get("payload").filter(|p| p.get("type").and_then(Value::as_str) == Some("token_count"))?;
        let rl = p.get("rate_limits").filter(|r| r.is_object())?;
        // shortcut: only the main "codex" bucket (or an unnamed one); per-model buckets are skipped until asked for.
        if rl.get("limit_id").and_then(Value::as_str).is_some_and(|id| id != "codex") {
            return None;
        }
        let windows: Vec<Window> = ["primary", "secondary"].iter().filter_map(|k| codex_window(rl.get(k)?, base)).collect();
        (!windows.is_empty()).then_some(Limits { windows, at: base })
    })
}

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| super::connectors::home().map(|h| h.join(".codex")))
}

/// The `want` newest leaf folders `depth` levels below `dir` (names sort by date: YYYY/MM/DD).
fn newest_dirs(dir: &Path, depth: usize, want: usize, out: &mut Vec<PathBuf>) {
    let mut subs: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    subs.sort();
    for d in subs.into_iter().rev() {
        if out.len() >= want {
            return;
        }
        if depth == 0 {
            out.push(d);
        } else {
            newest_dirs(&d, depth - 1, want, out);
        }
    }
}

/// The most recently written session log in the two newest day folders (a resumed old session writes to
/// its old file; shortcut: older than two days is missed, which only matters for long-idle resumes).
fn newest_log(sessions: &Path) -> Option<(PathBuf, SystemTime)> {
    let mut days = Vec::new();
    newest_dirs(sessions, 2, 2, &mut days);
    days.iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".jsonl"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .max_by_key(|(_, t)| *t)
}

/// The tail of the log at `path` (read-only), or the last result when the file has not been written since.
fn read_log(path: &Path, modified: SystemTime) -> Option<Limits> {
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, m, l)) = last.as_ref()
        && p == path
        && *m == modified
    {
        return l.clone();
    }
    let read = || -> Option<Limits> {
        let mut f = std::fs::File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        let base = modified.duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        // A cut first line fails to parse and is skipped.
        from_codex_log(&String::from_utf8_lossy(&buf), base)
    };
    let l = read();
    *last = Some((path.to_path_buf(), modified, l.clone()));
    l
}

/// Codex's latest limits from its newest session log under `sessions` (`None` when Codex is not used).
fn codex_in(sessions: &Path) -> Option<Limits> {
    let (path, modified) = newest_log(sessions)?;
    read_log(&path, modified)
}

/// Reads Codex's limits on a short-lived thread (the folder walk and file read stay off the UI thread) and
/// answers with `Event::Custom(CODEX_EVENT, Option<Limits>)`. A call while a read runs is dropped.
pub fn codex(out: Sender) {
    if BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("agents.usage".into()).spawn(move || {
        let l = codex_home().and_then(|h| codex_in(&h.join("sessions")));
        BUSY.store(false, Ordering::Release);
        out.send(Event::Custom(CODEX_EVENT, serde_json::to_value(l).unwrap_or_default()));
    });
    if let Err(e) = spawned {
        BUSY.store(false, Ordering::Release);
        crate::log_warn!("agents: usage reader not started: {e}");
    }
}

/// `POST /agent?source=claude&event=StatusLine`: keeps only `rate_limits` (the rest of the status line input
/// has paths and session data we do not need). The answer is empty; the command throws it away anyway.
pub fn status_line(req: &Request) -> Response {
    let rl = req.json().and_then(|mut v| v.get_mut("rate_limits").map(Value::take)).unwrap_or(Value::Null);
    Response { event: Some(Event::Custom("agents.usage", rl)), ..Response::text(200, "") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Fixture lines in the shape Codex writes (see the module doc); not real user data.
    const CODEX: &str = r#"{"timestamp":"2026-01-01T10:00:00.000Z","type":"session_meta","payload":{"id":"x"}}
{"timestamp":"2026-01-01T10:00:01.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":{"primary":{"used_percent":12.0,"window_minutes":300,"resets_at":2000},"secondary":null}}}
{"timestamp":"2026-01-01T10:00:02.000Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{}},"rate_limits":{"limit_id":"codex","primary":{"used_percent":42.5,"window_minutes":300,"resets_at":1000},"secondary":{"used_percent":81.0,"window_minutes":10080,"resets_at":9000}}}}
{"timestamp":"2026-01-01T10:00:03.000Z","type":"event_msg","payload":{"type":"token_count","info":null,"rate_limits":null}}
{"timestamp":"2026-01-01T10:00:04.000Z","type":"response_item","payload":{"type":"message","content":"says \"rate_limits\" in text"}}
"#;

    #[test]
    fn codex_takes_the_last_snapshot() {
        let l = from_codex_log(CODEX, 7).unwrap();
        assert_eq!(l.at, 7);
        assert_eq!(l.windows, vec![Window { minutes: 300, used: 42.5, resets_at: Some(1000) }, Window { minutes: 10080, used: 81.0, resets_at: Some(9000) }]);
        assert_eq!(l.peak(500), Some(81.0));
        // The 5 h window reset at 1000: only the weekly one is left.
        assert_eq!(l.live(1500).len(), 1);
        assert_eq!(l.peak(9500), None);
    }

    #[test]
    fn codex_legacy_and_other_buckets() {
        let legacy = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":5.0,"window_minutes":300,"resets_in_seconds":600}}}}"#;
        assert_eq!(from_codex_log(legacy, 100).unwrap().windows[0].resets_at, Some(700));
        let other = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"limit_id":"other","primary":{"used_percent":5.0}}}}"#;
        assert_eq!(from_codex_log(other, 0), None);
        assert_eq!(from_codex_log("not json\n{\"rate_limits\"", 0), None);
    }

    #[test]
    fn claude_status_line() {
        let v = json!({ "model": {}, "rate_limits": { "five_hour": { "used_percentage": 23.5, "resets_at": 1738425600 }, "seven_day": { "used_percentage": 41.2, "resets_at": 1738857600 } } });
        let l = from_claude(&v["rate_limits"], 5).unwrap();
        assert_eq!((l.windows.len(), l.at), (2, 5));
        assert_eq!((l.windows[0].minutes, l.windows[0].used), (300, 23.5));
        assert_eq!(from_claude(&json!({ "seven_day": { "used_percentage": 3 } }), 0).unwrap().windows[0].minutes, 10080);
        assert_eq!(from_claude(&json!({}), 0), None);
        assert_eq!(from_claude(&Value::Null, 0), None);
        // The round trip the reader thread's event takes.
        assert_eq!(serde_json::from_value::<Option<Limits>>(serde_json::to_value(Some(&l)).unwrap()).unwrap(), Some(l));
    }

    #[test]
    fn levels_and_split() {
        assert_eq!((level(79.9), level(80.0), level(94.9), level(95.0), level(120.0)), (0, 1, 1, 2, 2));
        assert_eq!(split(70 * 60), (0, 1, 10));
        assert_eq!(split(1), (0, 0, 1));
        assert_eq!(split(3 * 86400 + 2 * 3600), (3, 2, 0));
        assert_eq!(split(-5), (0, 0, 0));
    }

    #[test]
    fn newest_folders_and_cache() {
        let d = std::env::temp_dir().join(format!("islet-usage-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for p in ["2025/12/31", "2026/01/01", "2026/01/02", "2026/02/03"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
        }
        let log = d.join("2026/01/02/rollout-a.jsonl");
        std::fs::write(&log, CODEX).unwrap();
        let mut out = Vec::new();
        newest_dirs(&d, 2, 2, &mut out);
        assert_eq!(out, vec![d.join("2026/02/03"), d.join("2026/01/02")]);
        assert_eq!(newest_log(&d).unwrap().0, log);
        // An unchanged write time is served from the cache; a new one is read again.
        let first = codex_in(&d).unwrap();
        let t = std::fs::metadata(&log).unwrap().modified().unwrap();
        std::fs::write(&log, CODEX.replace("42.5", "50.0")).unwrap();
        std::fs::File::options().write(true).open(&log).unwrap().set_modified(t).unwrap();
        assert_eq!(codex_in(&d), Some(first));
        std::fs::File::options().write(true).open(&log).unwrap().set_modified(t + std::time::Duration::from_secs(5)).unwrap();
        assert_eq!(codex_in(&d).unwrap().windows[0].used, 50.0);
        let _ = std::fs::remove_dir_all(&d);
    }
}
