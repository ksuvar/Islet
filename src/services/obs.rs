//! OBS Studio over obs-websocket v5 (built into OBS 28+): a REC / LIVE pill with elapsed time and the
//! program scene, notices when recording / streaming starts or stops, and the record / stream hotkeys
//! (`Action::ObsRecord` / `Action::ObsStream`, registered by the keys feature).
//!
//! The connection runs on its own thread ([`ws::Worker`]) only while `streaming.obs` is on: with
//! `obs_auto_connect` it reconnects with back-off (2 s .. 30 s) while OBS is closed; without it, it connects
//! when asked (hotkey, Settings "Connect") and ends when OBS closes. The password is kept DPAPI-encrypted
//! (`obs_password_dpapi`, this Windows user only); the plain input field is cleared as soon as it is set.

use super::ws::{self, Conn, Link, Worker};
use crate::app::{Ctx, Feature};
use crate::event::{Action, Event, Notice, Sender};
use crate::gfx::{Canvas, Color, Font, Rect};
use crate::island::activity::Activity;
use crate::settings::{Settings, touched};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io;
use std::time::{Duration, Instant};

const ID: &str = "streaming.obs";
const TICK: &str = "streaming.obs_tick";
const RED: Color = Color::rgb(0xE81123);

/// obs-websocket authentication string: base64(sha256(base64(sha256(password + salt)) + challenge)).
pub fn auth(password: &str, salt: &str, challenge: &str) -> String {
    use sha2::{Digest, Sha256};
    let secret = ws::b64(&Sha256::digest(format!("{password}{salt}")));
    ws::b64(&Sha256::digest(format!("{secret}{challenge}")))
}

/// DPAPI-encrypts `plain` for the current Windows user, as base64 ("" on failure).
pub fn protect(plain: &str) -> String {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData};
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: plain.len() as u32, pbData: plain.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        if let Err(e) = CryptProtectData(&input, windows::core::w!("Islet"), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out) {
            crate::log_warn!("obs: password not encrypted: {e}");
            return String::new();
        }
        let enc = ws::b64(std::slice::from_raw_parts(out.pbData, out.cbData as usize));
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        enc
    }
}

/// Reverses [`protect`] ("" when it cannot: another user, another PC, damaged value).
pub fn unprotect(enc: &str) -> String {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData};
    let Some(data) = ws::b64_decode(enc).filter(|d| !d.is_empty()) else { return String::new() };
    unsafe {
        let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        if CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out).is_err() {
            crate::log_warn!("obs: saved password could not be decrypted");
            return String::new();
        }
        let plain = String::from_utf8_lossy(std::slice::from_raw_parts(out.pbData, out.cbData as usize)).into_owned();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        plain
    }
}

/// What the UI shows; sent as `Event::Custom("obs.state", ..)`. Times are elapsed ms when sent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ObsState {
    pub connected: bool,
    pub rec: bool,
    pub paused: bool,
    pub rec_ms: u64,
    pub live: bool,
    pub live_ms: u64,
    pub scene: String,
    /// "" | "auth" (password missing or rejected) | "unreachable" (could not connect / connection lost).
    pub error: String,
}

/// Elapsed output time that can pause.
#[derive(Default)]
struct Clock {
    acc: Duration,
    start: Option<Instant>,
}

impl Clock {
    fn ms(&self, now: Instant) -> u64 {
        (self.acc + self.start.map_or(Duration::ZERO, |s| now - s)).as_millis() as u64
    }
    fn set(&mut self, ms: u64, running: bool, now: Instant) {
        self.acc = Duration::from_millis(ms);
        self.start = running.then_some(now);
    }
    fn pause(&mut self, now: Instant) {
        self.acc = Duration::from_millis(self.ms(now));
        self.start = None;
    }
    fn resume(&mut self, now: Instant) {
        self.start.get_or_insert(now);
    }
}

/// Connection-thread view of OBS, fed with every message's `d`.
#[derive(Default)]
struct Tracker {
    s: ObsState,
    rec: Clock,
    live: Clock,
}

impl Tracker {
    /// Applies one event (op 5) or request response (op 7); true when the state may have changed.
    fn apply(&mut self, d: &Value, now: Instant) -> bool {
        let (ev, resp) = (&d["eventData"], &d["responseData"]);
        let state = ev["outputState"].as_str().unwrap_or_default();
        match (d["eventType"].as_str(), d["requestType"].as_str()) {
            (Some("RecordStateChanged"), _) => match state {
                "OBS_WEBSOCKET_OUTPUT_STARTED" => {
                    (self.s.rec, self.s.paused) = (true, false);
                    self.rec.set(0, true, now);
                }
                "OBS_WEBSOCKET_OUTPUT_STOPPED" => (self.s.rec, self.s.paused) = (false, false),
                "OBS_WEBSOCKET_OUTPUT_PAUSED" => {
                    self.s.paused = true;
                    self.rec.pause(now);
                }
                "OBS_WEBSOCKET_OUTPUT_RESUMED" => {
                    self.s.paused = false;
                    self.rec.resume(now);
                }
                _ => return false,
            },
            (Some("StreamStateChanged"), _) => match state {
                "OBS_WEBSOCKET_OUTPUT_STARTED" => {
                    self.s.live = true;
                    self.live.set(0, true, now);
                }
                "OBS_WEBSOCKET_OUTPUT_STOPPED" => self.s.live = false,
                _ => return false,
            },
            (Some("CurrentProgramSceneChanged"), _) => self.s.scene = ev["sceneName"].as_str().unwrap_or_default().into(),
            (_, Some("GetRecordStatus")) => {
                (self.s.rec, self.s.paused) = (resp["outputActive"].as_bool() == Some(true), resp["outputPaused"].as_bool() == Some(true));
                self.rec.set(resp["outputDuration"].as_u64().unwrap_or(0), self.s.rec && !self.s.paused, now);
            }
            (_, Some("GetStreamStatus")) => {
                self.s.live = resp["outputActive"].as_bool() == Some(true);
                self.live.set(resp["outputDuration"].as_u64().unwrap_or(0), self.s.live, now);
            }
            (_, Some("GetCurrentProgramScene")) => {
                let name = resp["sceneName"].as_str().or(resp["currentProgramSceneName"].as_str());
                self.s.scene = name.unwrap_or_default().into();
            }
            _ => return false,
        }
        true
    }

    fn snapshot(&self, now: Instant) -> ObsState {
        ObsState { rec_ms: self.rec.ms(now), live_ms: self.live.ms(now), ..self.s.clone() }
    }
}

fn request(kind: &str) -> String {
    json!({"op": 6, "d": {"requestType": kind, "requestId": kind}}).to_string()
}

fn send_state(out: &Sender, s: ObsState) {
    out.send(Event::Custom("obs.state", serde_json::to_value(s).unwrap_or_default()));
}

/// One connection until it closes. `identified` turns true once OBS accepted us.
fn session(link: &Link, c: &mut Conn, password: &str, out: &Sender, identified: &mut bool) -> io::Result<()> {
    let mut t = Tracker::default();
    loop {
        let text = match c.next() {
            Ok(t) => t,
            // 4009 = AuthenticationFailed.
            Err(_) if c.closed == Some(4009) => return Err(io::ErrorKind::PermissionDenied.into()),
            Err(e) => return Err(e),
        };
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        let d = &v["d"];
        match v["op"].as_u64() {
            // Hello -> Identify (events: General 1 | Scenes 4 | Outputs 64).
            Some(0) => {
                let mut id = json!({"rpcVersion": 1, "eventSubscriptions": 1 | 4 | 64});
                if let Some(a) = d.get("authentication") {
                    if password.is_empty() {
                        return Err(io::ErrorKind::PermissionDenied.into());
                    }
                    id["authentication"] = auth(password, a["salt"].as_str().unwrap_or_default(), a["challenge"].as_str().unwrap_or_default()).into();
                }
                c.send(&json!({"op": 1, "d": id}).to_string())?;
            }
            // Identified.
            Some(2) => {
                *identified = true;
                link.publish(Some(c));
                t.s.connected = true;
                send_state(out, t.snapshot(Instant::now()));
                for r in ["GetRecordStatus", "GetStreamStatus", "GetCurrentProgramScene"] {
                    c.send(&request(r))?;
                }
            }
            Some(5 | 7) if t.apply(d, Instant::now()) => send_state(out, t.snapshot(Instant::now())),
            _ => {}
        }
    }
}

fn run(link: Link, host: String, port: u16, password: String, auto: bool, out: Sender) {
    let mut wait = 2;
    loop {
        let mut identified = false;
        let r = Conn::connect(&host, port, "/", Some("obswebsocket.json")).and_then(|mut c| session(&link, &mut c, &password, &out, &mut identified));
        link.publish(None);
        if link.stopped() {
            return;
        }
        let auth = matches!(&r, Err(e) if e.kind() == io::ErrorKind::PermissionDenied);
        if let Err(e) = &r {
            crate::log_info!("obs: disconnected ({e})");
        }
        send_state(&out, ObsState { error: if auth { "auth" } else { "unreachable" }.into(), ..Default::default() });
        // A rejected password stays rejected until the settings change (which restarts this thread).
        if !auto || auth {
            return;
        }
        wait = if identified { 2 } else { (wait * 2).min(30) };
        if !link.sleep(Duration::from_secs(wait)) {
            return;
        }
    }
}

/// "1:05" / "1:02:03".
pub fn clock_text(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// The REC / LIVE pill.
struct Pill {
    s: ObsState,
    /// When `s` arrived (elapsed times continue from there unless paused).
    at: Instant,
}

impl Pill {
    fn ms(&self, base: u64, running: bool) -> u64 {
        base + if running { self.at.elapsed().as_millis() as u64 } else { 0 }
    }
}

impl Activity for Pill {
    fn priority(&self) -> u8 {
        60
    }

    fn pill_width(&self) -> f32 {
        if self.s.scene.is_empty() { 200.0 } else { 300.0 }
    }

    fn draw_pill(&self, c: &mut Canvas, r: Rect, _t: f32) {
        let p = c.pal;
        let dot = if self.s.rec && self.s.paused && !self.s.live { p.fg3 } else { RED };
        if r.w < r.h {
            c.fill_circle(r.cx(), r.cy(), 5.0, dot);
            return;
        }
        let pad = r.h / 2.0;
        let mut x = r.x + pad;
        c.fill_circle(x + 4.0, r.cy(), 4.5, dot);
        x += 16.0;
        let label = match (self.s.live, self.s.rec) {
            (true, true) => format!("{} · {}", crate::i18n::t("stream.live"), crate::i18n::t("stream.rec")),
            (true, false) => crate::i18n::t("stream.live").to_string(),
            _ => crate::i18n::t("stream.rec").to_string(),
        };
        let bold = Font::ui(12.0).semibold();
        let w = c.measure(&label, bold).0;
        c.text(&label, Rect::new(x, r.y, w + 2.0, r.h), bold, p.fg);
        x += w + 10.0;
        let ms = if self.s.live { self.ms(self.s.live_ms, true) } else { self.ms(self.s.rec_ms, !self.s.paused) };
        let time = clock_text(ms);
        let mono = Font::mono(12.0);
        let tw = c.measure(&time, mono).0;
        c.text(&time, Rect::new(x, r.y, tw + 2.0, r.h), mono, if self.s.paused && !self.s.live { p.fg3 } else { p.fg });
        x += tw + 12.0;
        let right = r.r() - pad;
        if right - x > 24.0 {
            c.text(&self.s.scene, Rect::new(x, r.y, right - x, r.h), Font::ui(12.0).right(), p.fg2);
        }
    }
}

/// UI side: owns the connection thread, the pill and the hotkey actions.
#[derive(Default)]
pub struct Obs {
    worker: Option<Worker>,
    state: ObsState,
    /// Toggle asked for while not connected; sent once connected.
    pending: Option<&'static str>,
}

fn notice(ctx: &mut Ctx, id: &str, icon: char, title: &'static str, body: &'static str) {
    ctx.island.push_notice(Notice { id: id.into(), icon, title: crate::i18n::t(title).into(), body: crate::i18n::t(body).into(), ms: 3000, tab: None });
}

impl Obs {
    fn start(&mut self, ctx: &Ctx) {
        let s = &ctx.settings().streaming;
        let (host, port, auto, out) = (s.obs_host.trim().to_string(), s.obs_port, s.obs_auto_connect, ctx.sender.clone());
        let password = unprotect(&s.obs_password_dpapi);
        self.worker = None;
        self.worker = Worker::spawn("obs", move |link| run(link, host, port, password, auto, out));
    }

    fn stop(&mut self, ctx: &mut Ctx) {
        self.worker = None;
        self.pending = None;
        self.state = ObsState::default();
        self.show(ctx);
    }

    /// Connection settings changed (or start-up): run the thread when wanted.
    fn sync(&mut self, ctx: &mut Ctx) {
        let s = &ctx.settings().streaming;
        if s.obs && (s.obs_auto_connect || self.worker.is_some()) {
            self.start(ctx);
        } else {
            self.stop(ctx);
        }
    }

    fn toggle(&mut self, ctx: &mut Ctx, kind: &'static str) {
        if !ctx.settings().streaming.obs {
            return notice(ctx, "obs.off", '\u{E7BA}', "stream.obs_off", "stream.obs_off_body");
        }
        if self.state.connected && self.worker.as_ref().is_some_and(|w| w.send(&request(kind))) {
            return;
        }
        self.pending = Some(kind);
        self.start(ctx);
        notice(ctx, "obs.connecting", '\u{E703}', "stream.obs_connecting", "stream.obs_connecting_body");
    }

    /// Pill, 1 s redraw timer while a clock runs.
    fn show(&mut self, ctx: &mut Ctx) {
        let s = &self.state;
        if s.connected && (s.rec || s.live) {
            ctx.island.set_activity(ID, Box::new(Pill { s: s.clone(), at: Instant::now() }));
        } else {
            ctx.island.clear_activity(ID);
        }
        if s.connected && (s.live || (s.rec && !s.paused)) {
            if !ctx.timers.is_set(TICK) {
                ctx.timers.set(TICK, 1000, true);
            }
        } else {
            ctx.timers.kill(TICK);
        }
        ctx.request_frame();
    }

    fn on_state(&mut self, ctx: &mut Ctx, new: ObsState) {
        let old = std::mem::replace(&mut self.state, new);
        let new = self.state.clone();
        if old.connected && new.connected {
            match (old.rec, new.rec, old.live, new.live) {
                (false, true, ..) => notice(ctx, "obs.rec", '\u{E7C8}', "stream.rec_started", "stream.obs"),
                (true, false, ..) => notice(ctx, "obs.rec", '\u{E7C8}', "stream.rec_stopped", "stream.obs"),
                (_, _, false, true) => notice(ctx, "obs.live", '\u{E93E}', "stream.live_started", "stream.obs"),
                (_, _, true, false) => notice(ctx, "obs.live", '\u{E93E}', "stream.live_stopped", "stream.obs"),
                _ => {}
            }
        }
        report(&new);
        if new.connected {
            if let Some(kind) = self.pending.take()
                && let Some(w) = &self.worker
            {
                w.send(&request(kind));
            }
        } else {
            if new.error == "auth" && old.error != "auth" {
                notice(ctx, "obs.error", '\u{E72E}', "stream.obs_auth", "stream.obs_auth_body");
            } else if self.pending.is_some() {
                notice(ctx, "obs.error", '\u{E7BA}', "stream.obs_unreachable", "stream.obs_unreachable_body");
            }
            self.pending = None;
            if !ctx.settings().streaming.obs_auto_connect || new.error == "auth" {
                self.worker = None; // its thread has already returned
            }
        }
        self.show(ctx);
    }
}

/// Answers the settings page's Connect button (status key `streaming.obs`); no-op while it is closed.
fn report(s: &ObsState) {
    let (key, tone) = match (s.connected, s.error.as_str()) {
        (true, _) => ("stream.obs_connected", "ok"),
        (false, "auth") => ("stream.obs_auth", "error"),
        _ => ("stream.obs_unreachable", "error"),
    };
    crate::settings_ui::status("streaming.obs", crate::i18n::t(key), tone);
}

/// Moves a newly typed password into its encrypted slot. True when it did.
fn encrypt_typed_password(ctx: &mut Ctx) -> bool {
    let plain = ctx.settings().streaming.obs_password.clone();
    if plain.is_empty() {
        return false;
    }
    let enc = protect(&plain);
    ctx.update_settings("streaming.obs_password", |s| s.streaming.obs_password.clear());
    ctx.update_settings("streaming.obs_password_dpapi", |s| s.streaming.obs_password_dpapi = enc);
    true
}

fn connection_touched(paths: &[String]) -> bool {
    ["streaming.obs", "streaming.obs_host", "streaming.obs_port", "streaming.obs_password_dpapi", "streaming.obs_auto_connect"].iter().any(|k| touched(paths, k))
}

fn wanted(s: &Settings) -> bool {
    s.streaming.obs && s.streaming.obs_auto_connect
}

impl Feature for Obs {
    fn id(&self) -> &'static str {
        ID
    }

    fn init(&mut self, ctx: &mut Ctx) {
        // A plain password left by an older version or a hand-edited file: encrypt it now (it re-syncs then).
        if !encrypt_typed_password(ctx) && wanted(ctx.settings()) {
            self.start(ctx);
        }
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(paths) => {
                if touched(paths, "streaming.obs_password") && encrypt_typed_password(ctx) {
                    return; // the encrypted value's own change re-syncs
                }
                if connection_touched(paths) {
                    self.sync(ctx);
                }
            }
            Event::Custom("obs.state", v) => {
                // Late messages from a thread that was already replaced or stopped are ignored.
                if self.worker.is_some() {
                    self.on_state(ctx, serde_json::from_value(v.clone()).unwrap_or_default());
                }
            }
            Event::Timer(TICK) => ctx.request_frame(),
            Event::Action(Action::ObsRecord) => self.toggle(ctx, "ToggleRecord"),
            Event::Action(Action::ObsStream) => self.toggle(ctx, "ToggleStream"),
            Event::Action(Action::Ipc(name, _)) if name == "streaming.obs_connect" => {
                if !ctx.settings().streaming.obs {
                    ctx.update_settings("streaming.obs", |s| s.streaming.obs = true);
                }
                if self.state.connected {
                    report(&self.state);
                } else {
                    self.start(ctx);
                }
            }
            Event::Action(Action::Ipc(name, _)) if name == "streaming.obs_forget" => {
                ctx.update_settings("streaming.obs_password_dpapi", |s| s.streaming.obs_password_dpapi.clear());
            }
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        self.worker = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_matches_the_protocol_example() {
        // Values from the obs-websocket v5 protocol documentation.
        let a = auth("supersecretpassword", "lM1GncleQOaCu9lT1yeUZhFYnqhsLLP1G5lAGo3ixaI=", "+IxH4CnCiqpX1rM9scsNynZzbOe4KhDeYcTNS3PDaeY=");
        assert_eq!(a, "1Ct943GAT+6YQUUX47Ia/ncufilbe6+oD6lY+5kaCu4=");
    }

    #[test]
    fn dpapi_roundtrip() {
        let enc = protect("pässword 1");
        assert!(!enc.is_empty() && !enc.contains("pässword"));
        assert_eq!(unprotect(&enc), "pässword 1");
        assert_eq!(unprotect("not base64 *"), "");
        assert_eq!(unprotect(""), "");
    }

    #[test]
    fn tracker_follows_outputs() {
        let t0 = Instant::now();
        let mut t = Tracker::default();
        let resp = |kind: &str, data: Value| json!({"requestType": kind, "responseData": data});
        let ev = |kind: &str, data: Value| json!({"eventType": kind, "eventData": data});
        assert!(t.apply(&resp("GetRecordStatus", json!({"outputActive": true, "outputPaused": false, "outputDuration": 61_000})), t0));
        assert!(t.apply(&resp("GetCurrentProgramScene", json!({"sceneName": "Game"})), t0));
        let s = t.snapshot(t0 + Duration::from_secs(4));
        assert!(s.rec && !s.paused && !s.live);
        assert_eq!((s.rec_ms, s.scene.as_str()), (65_000, "Game"));
        assert!(t.apply(&ev("RecordStateChanged", json!({"outputActive": true, "outputState": "OBS_WEBSOCKET_OUTPUT_PAUSED"})), t0 + Duration::from_secs(9)));
        let s = t.snapshot(t0 + Duration::from_secs(60));
        assert!(s.paused);
        assert_eq!(s.rec_ms, 70_000, "paused clock stands still");
        t.apply(&ev("RecordStateChanged", json!({"outputState": "OBS_WEBSOCKET_OUTPUT_RESUMED"})), t0 + Duration::from_secs(60));
        assert_eq!(t.snapshot(t0 + Duration::from_secs(61)).rec_ms, 71_000);
        assert!(!t.apply(&ev("StreamStateChanged", json!({"outputState": "OBS_WEBSOCKET_OUTPUT_STARTING"})), t0));
        t.apply(&ev("StreamStateChanged", json!({"outputActive": true, "outputState": "OBS_WEBSOCKET_OUTPUT_STARTED"})), t0);
        t.apply(&ev("CurrentProgramSceneChanged", json!({"sceneName": "BRB"})), t0);
        let s = t.snapshot(t0 + Duration::from_millis(1500));
        assert!(s.live && s.live_ms == 1500 && s.scene == "BRB");
        t.apply(&ev("RecordStateChanged", json!({"outputState": "OBS_WEBSOCKET_OUTPUT_STOPPED"})), t0);
        assert!(!t.snapshot(t0).rec);
        assert!(!t.apply(&json!({"eventType": "InputCreated"}), t0));
    }

    #[test]
    fn clock_text_formats() {
        assert_eq!(clock_text(0), "0:00");
        assert_eq!(clock_text(65_400), "1:05");
        assert_eq!(clock_text(3_723_000), "1:02:03");
    }

    /// A fake obs-websocket server: Hello with auth, checks Identify, answers the status requests.
    #[test]
    fn session_identifies_and_reports() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            ws::tests::read_head(&mut c);
            c.write_all(b"HTTP/1.1 101 Switching Protocols\r\n\r\n").unwrap();
            let hello = json!({"op": 0, "d": {"rpcVersion": 1, "authentication": {"salt": "s", "challenge": "c"}}}).to_string();
            c.write_all(&[&[0x81, hello.len() as u8][..], hello.as_bytes()].concat()).unwrap();
            let mut buf = Vec::new();
            let identify = loop {
                let mut b = [0u8; 4096];
                let n = c.read(&mut b).unwrap();
                buf.extend_from_slice(&b[..n]);
                if let Some((_, _, p, _)) = ws::parse(&buf) {
                    break serde_json::from_slice::<Value>(&p).unwrap();
                }
            };
            assert_eq!(identify["op"], 1);
            assert_eq!(identify["d"]["authentication"], auth("pw", "s", "c"));
            let ok = json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}).to_string();
            c.write_all(&[&[0x81, ok.len() as u8][..], ok.as_bytes()].concat()).unwrap();
            let rec = json!({"op": 7, "d": {"requestType": "GetRecordStatus", "responseData": {"outputActive": true, "outputDuration": 5000}}}).to_string();
            c.write_all(&[&[0x81, rec.len() as u8][..], rec.as_bytes()].concat()).unwrap();
            c.write_all(&[0x88, 0x02, 0x03, 0xe8]).unwrap();
            let _ = c.read_to_end(&mut Vec::new()); // keep the socket until the client is done
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let out = Sender::new(tx, windows::Win32::Foundation::HWND::default());
        let (_w, link) = test_link();
        let mut c = Conn::connect("127.0.0.1", port, "/", Some("obswebsocket.json")).unwrap();
        let mut identified = false;
        assert!(session(&link, &mut c, "pw", &out, &mut identified).is_err());
        assert!(identified);
        link.publish(None); // as run() does: the published clone keeps the socket open otherwise
        drop(c);
        let states: Vec<ObsState> = rx.try_iter().filter_map(|e| if let Event::Custom("obs.state", v) = e { serde_json::from_value(v).ok() } else { None }).collect();
        assert!(states[0].connected && !states[0].rec);
        assert!(states.last().unwrap().rec && states.last().unwrap().rec_ms >= 5000);
        server.join().unwrap();
    }

    fn test_link() -> (Worker, Link) {
        let (tx, rx) = std::sync::mpsc::channel();
        let w = Worker::spawn("test", move |l| {
            let _ = tx.send(l);
        })
        .unwrap();
        (w, rx.recv().unwrap())
    }
}
