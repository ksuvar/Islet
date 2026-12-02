//! Agent sessions as the island shows them: needs you / working / done, title, status line, elapsed time,
//! project folder and the window to focus. Pure state (no Win32), fed with normalized `AgentEvent`s.

use crate::event::AgentEvent;
use std::time::{Duration, Instant};

/// Most sessions kept; the oldest finished ones go first.
const MAX: usize = 32;
/// A working session without a word for this long is treated as finished (the agent was killed).
const STALE: Duration = Duration::from_secs(30 * 60);
/// Finished and idle sessions are forgotten after this long.
const FORGET: Duration = Duration::from_secs(12 * 3600);

/// Ordered by urgency (the pill and the list show the most urgent first).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    NeedsYou,
    Working,
    Done,
    /// Opened but no prompt yet: not shown.
    Idle,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Waiting for permission to use a tool ("" = a question / input).
    Ask(String),
    Editing(String),
    Running(String),
    Reading(String),
    Using(String),
    Thinking,
    /// Turn finished; `text` = the agent's last words when it sent them.
    Finished,
}

#[derive(Clone, Debug)]
pub struct Session {
    /// agent + ':' + session id.
    pub key: String,
    pub agent: String,
    pub host: String,
    pub title: String,
    pub state: State,
    pub status: Status,
    pub cwd: String,
    /// The last tool seen (named in "Allow <tool>?" when a permission request does not say).
    pub tool: String,
    pub started: Instant,
    pub finished: Option<Instant>,
    pub updated: Instant,
    pub hwnd: isize,
    pub pid: u32,
}

impl Session {
    /// Run time: until now while busy, frozen when finished.
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.finished.unwrap_or(now).saturating_duration_since(self.started)
    }

    /// Last component of the working folder.
    pub fn folder(&self) -> &str {
        self.cwd.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("")
    }
}

/// What an event changed that the island should announce.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    None,
    /// Something visible changed.
    Updated,
    /// The session just started waiting for the user.
    NeedsYou,
    /// The session just finished a turn it was working on.
    Done,
}

#[derive(Default)]
pub struct Sessions {
    pub list: Vec<Session>,
}

/// "C:\\src\\shop\\cart.rs" -> "cart.rs"; "cargo test --all" stays.
fn short(detail: &str) -> String {
    if detail.contains(' ') && !detail.contains(['\\', '/']) {
        return detail.to_string();
    }
    detail.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or(detail).to_string()
}

/// Status line for a tool about to run.
fn tool_status(tool: &str, detail: &str) -> Status {
    let t = tool.to_ascii_lowercase();
    let d = short(detail);
    if ["edit", "write", "multiedit", "notebookedit", "replace", "write_file", "apply_patch", "create", "str_replace"].iter().any(|k| t == *k)
        || (t.contains("edit") || t.contains("write") || t.contains("patch")) && !d.is_empty()
    {
        Status::Editing(d)
    } else if ["bash", "shell", "run_command", "run_shell_command", "powershell", "terminal", "exec", "local_shell"].iter().any(|k| t == *k) {
        Status::Running(detail.to_string())
    } else if (t == "read" || t.contains("read") || t == "view") && !d.is_empty() {
        Status::Reading(d)
    } else if tool.is_empty() {
        Status::Thinking
    } else {
        Status::Using(tool.to_string())
    }
}

impl Sessions {
    /// Applies one event at `now`.
    pub fn apply(&mut self, ev: &AgentEvent, now: Instant) -> Change {
        let key = format!("{}:{}", ev.agent, ev.session);
        let i = match self.list.iter().position(|s| s.key == key) {
            Some(i) => i,
            None if ev.kind == "end" => return Change::None,
            None => {
                self.make_room();
                self.list.push(Session {
                    key,
                    agent: ev.agent.clone(),
                    host: String::new(),
                    title: String::new(),
                    state: State::Idle,
                    status: Status::Thinking,
                    cwd: String::new(),
                    tool: String::new(),
                    started: now,
                    finished: None,
                    updated: now,
                    hwnd: 0,
                    pid: 0,
                });
                self.list.len() - 1
            }
        };
        if ev.kind == "end" {
            let was_shown = self.list[i].state != State::Idle;
            self.list.remove(i);
            return if was_shown { Change::Updated } else { Change::None };
        }
        let s = &mut self.list[i];
        s.updated = now;
        if !ev.cwd.is_empty() {
            s.cwd = ev.cwd.clone();
        }
        if !ev.host.is_empty() {
            s.host = ev.host.clone();
        }
        if ev.hwnd != 0 || ev.pid != 0 {
            (s.hwnd, s.pid) = (ev.hwnd, ev.pid);
        }
        if !ev.title.is_empty() {
            s.title = ev.title.clone();
        }
        let before = (s.state, s.status.clone(), s.title.clone());
        // A busy state entered from rest starts the clock.
        let busy = |s: &mut Session| {
            if s.state >= State::Done {
                s.started = now;
                s.finished = None;
            }
            s.state = State::Working;
        };
        let change = match ev.kind.as_str() {
            "start" => Change::None,
            "prompt" => {
                s.state = State::Done; // a new prompt always restarts the clock
                busy(s);
                s.status = Status::Thinking;
                if s.title.is_empty() && !ev.text.is_empty() {
                    s.title = ev.text.chars().take(80).collect();
                }
                Change::Updated
            }
            "tool" => {
                busy(s);
                if !ev.tool.is_empty() {
                    s.tool = ev.tool.clone();
                }
                s.status = tool_status(&ev.tool, &ev.detail);
                Change::Updated
            }
            "working" => {
                if s.state == State::NeedsYou {
                    s.status = Status::Thinking;
                }
                busy(s);
                Change::Updated
            }
            "needs_input" => {
                if !ev.tool.is_empty() {
                    s.tool = ev.tool.clone();
                }
                let was = s.state;
                if was >= State::Done {
                    s.started = now;
                    s.finished = None;
                }
                s.state = State::NeedsYou;
                // A permission prompt names the tool the agent was about to use.
                let asks_permission = !ev.tool.is_empty() || ev.text.to_ascii_lowercase().contains("permission") || matches!(&s.status, Status::Running(_) | Status::Editing(_) | Status::Using(_))
                    || matches!(&s.status, Status::Ask(t) if !t.is_empty());
                s.status = Status::Ask(if asks_permission { s.tool.clone() } else { String::new() });
                if was == State::NeedsYou { Change::Updated } else { Change::NeedsYou }
            }
            "done" => {
                let was = s.state;
                s.state = State::Done;
                s.status = Status::Finished;
                if s.finished.is_none() {
                    s.finished = Some(now);
                }
                if matches!(was, State::Working | State::NeedsYou) { Change::Done } else { Change::Updated }
            }
            _ => Change::None,
        };
        if s.title.is_empty() && s.state != State::Idle {
            s.title = s.folder().to_string();
        }
        match change {
            Change::Updated if before == (s.state, s.status.clone(), s.title.clone()) => Change::None,
            c => c,
        }
    }

    fn make_room(&mut self) {
        while self.list.len() >= MAX {
            // Oldest finished/idle first, else the oldest of all.
            let i = self
                .list
                .iter()
                .enumerate()
                .filter(|(_, s)| s.state >= State::Done)
                .min_by_key(|(_, s)| s.updated)
                .or_else(|| self.list.iter().enumerate().min_by_key(|(_, s)| s.updated))
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.list.remove(i);
        }
    }

    /// Ends stale work and forgets old sessions. Returns true if anything visible changed.
    pub fn prune(&mut self, now: Instant) -> bool {
        let n = self.list.len();
        let mut changed = false;
        for s in &mut self.list {
            if s.state <= State::Working && now.saturating_duration_since(s.updated) > STALE {
                s.state = State::Done;
                s.status = Status::Finished;
                s.finished = Some(s.updated);
                changed = true;
            }
        }
        self.list.retain(|s| s.state < State::Done || now.saturating_duration_since(s.updated) < FORGET);
        changed || self.list.len() != n
    }

    /// The "Clear" button: forgets finished sessions.
    pub fn clear_done(&mut self) {
        self.list.retain(|s| s.state < State::Done);
    }

    /// Shown sessions, most urgent first, then most recent.
    pub fn visible(&self) -> Vec<&Session> {
        let mut v: Vec<&Session> = self.list.iter().filter(|s| s.state != State::Idle).collect();
        v.sort_by(|a, b| a.state.cmp(&b.state).then(b.updated.cmp(&a.updated)));
        v
    }

    /// (needs you, working, done).
    pub fn counts(&self) -> (usize, usize, usize) {
        let n = |st| self.list.iter().filter(|s| s.state == st).count();
        (n(State::NeedsYou), n(State::Working), n(State::Done))
    }

    /// What the pill shows: the most urgent busy session.
    pub fn most_urgent(&self) -> Option<&Session> {
        self.visible().into_iter().find(|s| s.state <= State::Working)
    }
}

/// "59s", "4m", "1h 5m".
pub fn fmt_elapsed(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        _ if s % 3600 / 60 == 0 => format!("{}h", s / 3600),
        _ => format!("{}h {}m", s / 3600, s % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(kind: &str, f: impl FnOnce(&mut AgentEvent)) -> AgentEvent {
        let mut e = AgentEvent { agent: "claude".into(), session: "s1".into(), kind: kind.into(), cwd: "C:\\src\\storefront".into(), ..Default::default() };
        f(&mut e);
        e
    }

    #[test]
    fn lifecycle() {
        let t0 = Instant::now();
        let mut m = Sessions::default();
        assert_eq!(m.apply(&ev("start", |_| {}), t0), Change::None);
        assert!(m.visible().is_empty(), "a session without a prompt is not shown");
        assert_eq!(m.apply(&ev("prompt", |e| e.text = "Fix tax rounding at checkout".into()), t0), Change::Updated);
        let s = &m.list[0];
        assert_eq!((s.state, &s.title[..], s.folder()), (State::Working, "Fix tax rounding at checkout", "storefront"));
        m.apply(&ev("tool", |e| (e.tool, e.detail) = ("Edit".into(), "C:\\src\\storefront\\cart.rs".into())), t0 + Duration::from_secs(3));
        assert_eq!(m.list[0].status, Status::Editing("cart.rs".into()));
        m.apply(&ev("tool", |e| (e.tool, e.detail) = ("Bash".into(), "cargo test".into())), t0 + Duration::from_secs(5));
        assert_eq!(m.list[0].status, Status::Running("cargo test".into()));
        // Permission prompt without a tool name: the last tool is asked about.
        assert_eq!(m.apply(&ev("needs_input", |e| e.text = "Claude needs your permission to use Bash".into()), t0 + Duration::from_secs(6)), Change::NeedsYou);
        assert_eq!(m.list[0].status, Status::Ask("Bash".into()));
        assert_eq!(m.counts(), (1, 0, 0));
        assert_eq!(m.apply(&ev("needs_input", |_| {}), t0 + Duration::from_secs(7)), Change::None, "no second notice");
        // Granted: back to work, the clock keeps running.
        m.apply(&ev("working", |_| {}), t0 + Duration::from_secs(9));
        assert_eq!((m.list[0].state, m.list[0].started), (State::Working, t0));
        assert_eq!(m.apply(&ev("done", |_| {}), t0 + Duration::from_secs(59)), Change::Done);
        assert_eq!(m.list[0].elapsed(t0 + Duration::from_secs(500)), Duration::from_secs(59));
        assert_eq!(m.apply(&ev("done", |_| {}), t0 + Duration::from_secs(60)), Change::None, "done twice is quiet");
        assert!(m.most_urgent().is_none());
        // Next prompt restarts the clock, keeps the title.
        m.apply(&ev("prompt", |e| e.text = "and the docs".into()), t0 + Duration::from_secs(100));
        assert_eq!((m.list[0].started, &m.list[0].title[..]), (t0 + Duration::from_secs(100), "Fix tax rounding at checkout"));
        assert_eq!(m.apply(&ev("end", |_| {}), t0 + Duration::from_secs(101)), Change::Updated);
        assert!(m.list.is_empty());
    }

    #[test]
    fn ordering_and_clear() {
        let t0 = Instant::now();
        let mut m = Sessions::default();
        for (i, (id, kind)) in [("a", "done"), ("b", "needs_input"), ("c", "tool"), ("d", "tool")].into_iter().enumerate() {
            let at = t0 + Duration::from_secs(i as u64);
            m.apply(&ev("prompt", |e| e.session = id.into()), at);
            m.apply(&ev(kind, |e| e.session = id.into()), at);
        }
        let order: Vec<_> = m.visible().iter().map(|s| s.key.clone()).collect();
        assert_eq!(order, ["claude:b", "claude:d", "claude:c", "claude:a"]);
        assert_eq!(m.most_urgent().unwrap().key, "claude:b");
        assert_eq!(m.counts(), (1, 2, 1));
        m.clear_done();
        assert_eq!(m.counts(), (1, 2, 0));
        // Stale work ends; old sessions are forgotten.
        assert!(m.prune(t0 + STALE + Duration::from_secs(10)));
        assert_eq!(m.counts(), (0, 0, 3));
        assert!(m.prune(t0 + FORGET + Duration::from_secs(10)));
        assert!(m.list.is_empty());
    }

    #[test]
    fn bounded() {
        let t0 = Instant::now();
        let mut m = Sessions::default();
        for i in 0..(MAX + 5) {
            m.apply(&ev("prompt", |e| e.session = i.to_string()), t0 + Duration::from_secs(i as u64));
        }
        assert_eq!(m.list.len(), MAX);
        assert!(m.list.iter().any(|s| s.key == format!("claude:{}", MAX + 4)));
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_elapsed(Duration::from_secs(59)), "59s");
        assert_eq!(fmt_elapsed(Duration::from_secs(4 * 60 + 5)), "4m");
        assert_eq!(fmt_elapsed(Duration::from_secs(3600)), "1h");
        assert_eq!(fmt_elapsed(Duration::from_secs(3900)), "1h 5m");
        assert_eq!(tool_status("Read", "C:\\a\\b.rs"), Status::Reading("b.rs".into()));
        assert_eq!(tool_status("WebSearch", ""), Status::Using("WebSearch".into()));
        assert_eq!(tool_status("", ""), Status::Thinking);
    }
}
