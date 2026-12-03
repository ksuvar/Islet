//! AI agents and script endpoints.
//!
//! Local HTTP routes (127.0.0.1:`tools.port`, browsers refused by `services::http`):
//! - `POST /agent?source=<id>[&event=<name>]`: hook payloads from the connected agents (`connectors.rs`) and
//!   custom agents named in `agents.custom`; normalized by `payload.rs`, tagged with the window to focus
//!   (`procs.rs`) and delivered as `Event::Agent`. The Agents tab (`island/tabs/agents.rs`) keeps the sessions.
//!   Registered while `agents.show`, `agents.tab` or `agents.limits` is on.
//!   `event=StatusLine` from Claude Code is its status line input: only `rate_limits` is kept (`usage.rs`).
//! - `POST /notify` `{"title", "body", "icon"?: "E7F4", "seconds"?: 5, "id"?}` (or a plain-text title): a notice.
//! - `POST /tile` `{"id"?, "title", "text"?, "progress"?: 0..1 or 0..100, "icon"?, "ttl"?: seconds, "clear"?}`:
//!   a live tile on the resting pill (priority 10) until cleared or `ttl` (default 10 min) runs out.
//!   Both while `tools.notify_endpoint` is on.
//! - CLI through argv forwarding: `islet.exe --tile <title> [<text>] [--id X] [--progress P] [--icon HEX]
//!   [--ttl S] [--clear]` and `islet.exe --shelf <file>...` (sent on as `Event::Custom("shelf.add",
//!   {"paths": [...]})` for the Files tab).
//! - Settings IPC `agents.connect` / `agents.disconnect` with a connector id (`connectors::CONNECTORS`).
//!
//! Safe mode: the HTTP server is off (`services::http`), connectors are left as they are.

pub mod connectors;
pub mod model;
pub mod payload;
pub mod procs;
pub mod usage;

use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::island::activity::Activity;
use crate::services::http::{self, Request, Response, Scope};
use crate::settings;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Agent ids the hooks report as (`source=`), besides the user's custom names.
const SOURCES: &[&str] = &["claude", "codex", "gemini", "antigravity", "hermes", "cursor", "opencode", "aider", "copilot", "qwen", "t3"];
const TILE_TIMER: &str = "agents.tile";
/// Hook bodies can carry whole files (Write tool input, tool results).
const MAX_AGENT_BODY: usize = 2 << 20;

/// Lower-case custom agent names allowed on `/agent` (copied from settings for the HTTP thread).
static CUSTOM: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Window/host per session, so the process lookup runs once per session, not per tool call.
static HOSTS: Mutex<Option<HashMap<String, procs::Host>>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Display name of an agent id (connector names are factual product names).
pub fn display_name(id: &str) -> String {
    match id {
        "gemini" => "Gemini CLI".into(),
        "antigravity" => "Antigravity".into(),
        _ => connectors::CONNECTORS.iter().find(|(c, _)| *c == id).map(|(_, n)| n.to_string()).unwrap_or_else(|| id.to_string()),
    }
}

/// `source` is a known or allowed agent id.
fn allowed(source: &str) -> bool {
    let ok = !source.is_empty() && source.len() <= 32 && source.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok && (SOURCES.contains(&source) || lock(&CUSTOM).iter().any(|c| c == source))
}

fn empty_ok(ev: Option<Event>) -> Response {
    // Empty 200: every agent reads it as "no decision" (Claude parses a JSON body as hook output).
    Response { status: 200, content_type: "application/json", body: Vec::new(), event: ev, file: None }
}

fn handle_agent(req: &Request) -> Response {
    let source = req.param("source").unwrap_or_default().to_ascii_lowercase();
    if !allowed(&source) {
        return Response::text(403, "unknown agent: add its name under Settings > AI agents > Custom agents");
    }
    if source == "claude" && req.param("event") == Some("StatusLine") {
        return usage::status_line(req);
    }
    let body = if req.body.iter().all(u8::is_ascii_whitespace) {
        Value::Null
    } else {
        match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(_) => return Response::text(400, "body must be JSON"),
        }
    };
    let Some(mut ev) = payload::normalize(&source, req.param("event"), &body) else { return empty_ok(None) };
    let key = format!("{source}:{}", ev.session);
    let cached = (!ev.session.is_empty()).then(|| lock(&HOSTS).as_ref().and_then(|m| m.get(&key).cloned())).flatten();
    let host = cached.unwrap_or_else(|| {
        let h = procs::peer_pid(req.peer).map(procs::host_of).unwrap_or_default();
        if !ev.session.is_empty() {
            let mut g = lock(&HOSTS);
            let m = g.get_or_insert_with(HashMap::new);
            if m.len() >= 64 {
                m.clear();
            }
            m.insert(key.clone(), h.clone());
        }
        h
    });
    if ev.kind == "end" {
        if let Some(m) = lock(&HOSTS).as_mut() {
            m.remove(&key);
        }
    }
    if ev.session.is_empty() {
        // Agents without session ids (Aider): one session per terminal.
        ev.session = format!("pid{}", host.pid);
    }
    (ev.hwnd, ev.pid, ev.host) = (host.hwnd, host.pid, host.app.to_string());
    empty_ok(Some(Event::Agent(ev)))
}

/// JSON body, or a plain-text body as `{"title": text}`.
fn body_json(req: &Request) -> Option<Value> {
    req.json().filter(Value::is_object).or_else(|| {
        let t = String::from_utf8_lossy(&req.body).trim().to_string();
        (!t.is_empty()).then(|| json!({ "title": t }))
    })
}

fn handle_notify(req: &Request) -> Response {
    match body_json(req) {
        Some(v) if v.get("title").and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty()) => Response::event(Event::Custom("notify", v)),
        _ => Response::text(400, "send {\"title\": \"...\", \"body\": \"...\"}"),
    }
}

fn handle_tile(req: &Request) -> Response {
    match body_json(req) {
        Some(v) if v.get("clear").and_then(Value::as_bool) == Some(true) || v.get("title").and_then(Value::as_str).is_some() => Response::event(Event::Custom("tile", v)),
        _ => Response::text(400, "send {\"title\": \"...\", \"progress\": 0.5} or {\"id\": \"...\", \"clear\": true}"),
    }
}

fn text_of(v: &Value, key: &str, max: usize) -> String {
    let s = v.get(key).and_then(Value::as_str).unwrap_or_default().trim();
    s.chars().take(max).collect()
}

/// A Segoe Fluent Icons code point given as "E7F4" / "0xE7F4" (private-use area only).
fn icon_of(v: &Value) -> Option<char> {
    let s = v.get("icon")?.as_str()?.trim_start_matches("0x").trim_start_matches("\\u");
    u32::from_str_radix(s, 16).ok().filter(|c| (0xE000..=0xF8FF).contains(c)).and_then(char::from_u32)
}

/// `--tile` / `--shelf` arguments -> events (pure, see tests).
fn argv_events(args: &[String]) -> Vec<Event> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tile" => {
                let mut v = json!({});
                let mut texts = Vec::new();
                i += 1;
                while i < args.len() && !matches!(args[i].as_str(), "--tile" | "--shelf" | "--settings") {
                    let a = args[i].as_str();
                    let next = args.get(i + 1).cloned().unwrap_or_default();
                    match a {
                        "--clear" => v["clear"] = json!(true),
                        "--id" | "--icon" => {
                            v[&a[2..]] = json!(next);
                            i += 1;
                        }
                        "--progress" | "--ttl" => {
                            if let Ok(n) = next.trim_end_matches('%').parse::<f64>() {
                                v[&a[2..]] = json!(n);
                            }
                            i += 1;
                        }
                        _ => texts.push(a.to_string()),
                    }
                    i += 1;
                }
                if let Some(t) = texts.first() {
                    v["title"] = json!(t);
                }
                if let Some(t) = texts.get(1) {
                    v["text"] = json!(t);
                }
                if v.get("title").is_some() || v.get("clear").is_some() {
                    out.push(Event::Custom("tile", v));
                }
            }
            "--shelf" => {
                let mut paths = Vec::new();
                i += 1;
                while i < args.len() && !args[i].starts_with("--") {
                    paths.push(args[i].clone());
                    i += 1;
                }
                if !paths.is_empty() {
                    out.push(Event::Custom("shelf.add", json!({ "paths": paths })));
                }
            }
            _ => i += 1,
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
struct Tile {
    id: String,
    title: String,
    text: String,
    /// 0..1, `None` = no bar.
    progress: Option<f32>,
    icon: char,
    until: Instant,
}

impl Tile {
    fn from_json(v: &Value, now: Instant) -> Tile {
        let progress = v.get("progress").and_then(Value::as_f64).map(|p| if p > 1.0 { p / 100.0 } else { p }.clamp(0.0, 1.0) as f32);
        let ttl = v.get("ttl").and_then(Value::as_f64).unwrap_or(600.0).clamp(1.0, 86_400.0);
        Tile {
            id: text_of(v, "id", 64),
            title: text_of(v, "title", 80),
            text: text_of(v, "text", 120),
            progress,
            icon: icon_of(v).unwrap_or('\u{E9F5}'),
            until: now + Duration::from_secs_f64(ttl),
        }
    }
}

/// The resting pill while a script tile is live: icon, title (+ text), thin progress bar.
struct TilePill(Tile);

impl Activity for TilePill {
    fn priority(&self) -> u8 {
        10
    }
    fn pill_width(&self) -> f32 {
        260.0
    }
    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let t = &self.0;
        let ir = Rect::new(r.x + r.h / 2.0 - 4.0, r.y, 24.0, r.h);
        c.icon(t.icon, ir, 14.0, p.fg);
        let tx = ir.r() + 4.0;
        let tw = r.r() - r.h / 2.0 - tx;
        let line = if t.text.is_empty() { t.title.clone() } else { format!("{} · {}", t.title, t.text) };
        let ty = if t.progress.is_some() { r.cy() - 11.0 } else { r.cy() - 9.0 };
        c.text(&line, Rect::new(tx, ty, tw, 18.0), Font::ui(12.0).semibold(), p.fg);
        if let Some(f) = t.progress {
            let (y, x1) = (r.cy() + 9.0, tx + tw);
            let col = if p.accent == Color::WHITE { p.fg } else { p.accent };
            c.line(tx, y, x1, y, 2.0, p.fg3.alpha(0.5));
            if f > 0.0 {
                c.line(tx, y, tx + (x1 - tx) * f, y, 2.0, col);
            }
        }
    }
}

#[derive(Default)]
pub struct Agents {
    /// (agent route, notify + tile routes) currently registered.
    routes: (bool, bool),
    tiles: Vec<Tile>,
    /// `tools.port` the connected agents' hooks post to (0 before init).
    port: u16,
}

impl Agents {
    fn sync_routes(&mut self, ctx: &Ctx) {
        let s = ctx.settings();
        *lock(&CUSTOM) = s.agents.custom.iter().map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty()).collect();
        let want = (s.agents.show || s.agents.tab || s.agents.limits, s.tools.notify_endpoint);
        if want.0 != self.routes.0 {
            if want.0 {
                http::route(Scope::Local, "POST", "/agent", MAX_AGENT_BODY, handle_agent);
            } else {
                http::unroute(Scope::Local, "POST", "/agent");
            }
        }
        if want.1 != self.routes.1 {
            if want.1 {
                http::route(Scope::Local, "POST", "/notify", 16 * 1024, handle_notify);
                http::route(Scope::Local, "POST", "/tile", 16 * 1024, handle_tile);
            } else {
                http::unroute(Scope::Local, "POST", "/notify");
                http::unroute(Scope::Local, "POST", "/tile");
            }
        }
        self.routes = want;
        // The hooks carry the port: point connected agents at the new one.
        let port = s.tools.port;
        if self.port != 0 && self.port != port {
            let out = connectors::home().map(|h| connectors::repoint(&h, port)).unwrap_or_default();
            crate::log_info!("agents: port {} -> {port}: changed {:?}, skipped {:?}", self.port, out.changed, out.skipped);
        }
        self.port = port;
    }

    fn connector(&mut self, ctx: &mut Ctx, id: &str, add: bool) {
        let name = display_name(id);
        let port = ctx.settings().tools.port;
        let res = connectors::home().ok_or_else(|| "no home folder".to_string()).and_then(|h| connectors::run(id, &h, port, add));
        let (title, body) = match &res {
            Ok(o) => {
                crate::log_info!("agents: {} {id}: changed {:?}, skipped {:?}", if add { "connect" } else { "disconnect" }, o.changed, o.skipped);
                let key = if add { "agents.connected" } else { "agents.disconnected" };
                let body = match o.skipped.first() {
                    Some((p, why)) => format!("{}: {why}", p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default()),
                    None if o.changed.is_empty() => crate::i18n::t("agents.unchanged").to_string(),
                    None if add && (id == "codex" || id == "t3") => crate::i18n::t("agents.codex_trust").to_string(),
                    None => String::new(),
                };
                (crate::i18n::t(key).replace("{agent}", &name), body)
            }
            Err(e) => {
                crate::log_warn!("agents: {id}: {e}");
                (crate::i18n::t("agents.connect_failed").replace("{agent}", &name), e.clone())
            }
        };
        match &res {
            Ok(_) => report_state(id, port),
            Err(_) => crate::settings_ui::status(&format!("agents.{id}"), &title, "error"),
        }
        ctx.island.push_notice(Notice { id: "agents.connector".into(), icon: '\u{E756}', title, body, ms: 5000, tab: None });
    }

    fn show_tile(&mut self, ctx: &mut Ctx) {
        let now = Instant::now();
        self.tiles.retain(|t| t.until > now);
        match self.tiles.last() {
            Some(t) => {
                ctx.island.set_activity("tile", Box::new(TilePill(t.clone())));
                let next = self.tiles.iter().map(|t| t.until).min().unwrap_or(now);
                ctx.timers.set(TILE_TIMER, next.saturating_duration_since(now).as_millis().clamp(1000, u32::MAX as u128) as u32, false);
            }
            None => {
                ctx.island.clear_activity("tile");
                ctx.timers.kill(TILE_TIMER);
            }
        }
    }

    fn tile(&mut self, ctx: &mut Ctx, v: &Value) {
        let t = Tile::from_json(v, Instant::now());
        self.tiles.retain(|x| x.id != t.id);
        if v.get("clear").and_then(Value::as_bool) != Some(true) {
            self.tiles.push(t);
        }
        self.show_tile(ctx);
    }
}

/// Tells the settings page a connector's state. The tone drives the row's button: "ok" = connected
/// (Disconnect), "off" = installed but not connected (Connect), "missing" = tool not installed (disabled).
fn report_state(id: &str, port: u16) {
    let (key, tone) = match connectors::home().and_then(|h| connectors::state(id, &h, port)) {
        Some(true) => ("agents.state_connected", "ok"),
        Some(false) => ("agents.state_off", "off"),
        None => ("agents.state_missing", "missing"),
    };
    crate::settings_ui::status(&format!("agents.{id}"), crate::i18n::t(key), tone);
}

impl Feature for Agents {
    fn id(&self) -> &'static str {
        "agents"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync_routes(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if settings::touched(p, "agents") || settings::touched(p, "tools") => self.sync_routes(ctx),
            Event::Action(Action::Ipc(name, arg)) if name == "agents.connect" || name == "agents.disconnect" => {
                if let Some(id) = arg.as_str() {
                    self.connector(ctx, id, name == "agents.connect");
                }
            }
            // The settings page asks for each connector's state when it opens.
            Event::Action(Action::Ipc(name, arg)) if name == "agents.status" => {
                if let Some(id) = arg.as_str() {
                    report_state(id, ctx.settings().tools.port);
                }
            }
            Event::Argv(args) => {
                for e in argv_events(args) {
                    ctx.emit(e);
                }
            }
            Event::Custom("notify", v) => {
                let secs = v.get("seconds").and_then(Value::as_f64).unwrap_or(5.0).clamp(1.0, 60.0);
                ctx.island.push_notice(Notice {
                    id: format!("notify.{}", text_of(v, "id", 64)),
                    icon: icon_of(v).unwrap_or('\0'),
                    title: text_of(v, "title", 120),
                    body: Some(text_of(v, "body", 300)).filter(|b| !b.is_empty()).unwrap_or_else(|| text_of(v, "message", 300)),
                    ms: (secs * 1000.0) as u32,
                    tab: None,
                });
            }
            Event::Custom("tile", v) => self.tile(ctx, v),
            Event::Timer(TILE_TIMER) => self.show_tile(ctx),
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        if self.routes.0 {
            http::unroute(Scope::Local, "POST", "/agent");
        }
        if self.routes.1 {
            http::unroute(Scope::Local, "POST", "/notify");
            http::unroute(Scope::Local, "POST", "/tile");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn argv() {
        let ev = argv_events(&args(&["--tile", "Rendering", "shot 4", "--id", "r", "--progress", "40%", "--shelf", "a.png", "b c.txt", "--settings"]));
        assert_eq!(ev.len(), 2);
        let Event::Custom("tile", v) = &ev[0] else { panic!() };
        assert_eq!(v, &json!({ "title": "Rendering", "text": "shot 4", "id": "r", "progress": 40.0 }));
        let Event::Custom("shelf.add", v) = &ev[1] else { panic!() };
        assert_eq!(v["paths"], json!(["a.png", "b c.txt"]));
        let ev = argv_events(&args(&["--tile", "--id", "r", "--clear"]));
        let Event::Custom("tile", v) = &ev[0] else { panic!() };
        assert_eq!(v, &json!({ "id": "r", "clear": true }));
        assert!(argv_events(&args(&["--settings"])).is_empty());
        assert!(argv_events(&args(&["--tile"])).is_empty());
    }

    #[test]
    fn tiles_and_icons() {
        let now = Instant::now();
        let t = Tile::from_json(&json!({ "title": "Export", "progress": 40, "icon": "E896", "ttl": 5 }), now);
        assert_eq!((t.progress, t.icon, t.until), (Some(0.4), '\u{E896}', now + Duration::from_secs(5)));
        assert_eq!(Tile::from_json(&json!({ "title": "x", "progress": 0.25 }), now).progress, Some(0.25));
        assert_eq!(icon_of(&json!({ "icon": "41" })), None, "only icon-font code points");
    }

    #[test]
    fn sources() {
        assert!(allowed("claude"));
        assert!(!allowed("render-farm"));
        lock(&CUSTOM).push("render-farm".into());
        assert!(allowed("render-farm"));
        assert!(!allowed("../x") && !allowed(""));
        assert_eq!(display_name("copilot"), "GitHub Copilot CLI");
        assert_eq!(display_name("render-farm"), "render-farm");
    }
}
