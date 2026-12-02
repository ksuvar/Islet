//! Phone link: send to phone / receive from phone and PC Deck, served by us to the phone's browser.
//!
//! - Opt-in: the LAN server runs only while `panels.phone_link` is on, one of `panels.send_to_phone` /
//!   `panels.deck_enabled` is on, and not in safe mode. It listens through `services::http` (LAN scope,
//!   `panels.lan_port`) with every connection wrapped in TLS (`tls.rs`, Schannel, self-signed certificate per
//!   install) and answered only on Private-profile networks from private peer addresses (`net.rs`).
//! - Pairing and auth (`auth.rs`): QR / 6-digit code -> approval on the PC (Deck tab) -> per-phone token.
//! - Files (`files.rs`): the phone lists what the shelf and the Deck tab share, downloads by one-time ticket,
//!   uploads (chunked) into `Downloads\Islet`, which are then put on the shelf (`--shelf` argv event).
//!   Shelf contract: the shelf feature announces its files with `Event::Custom("shelf.files", [paths])`;
//!   anything may share files with `Event::Custom("phone.send", [paths])`.
//! - PC Deck (`pc.rs`): Now (media), Pad (pointer + keyboard via SendInput), Apps, Modes, PC (power).
//! - The phone web app (`web/`) is embedded; nothing is fetched from the internet.
//! - Idle cost: no timers, no threads besides the HTTP listener while it is on; the phone polls.

pub mod api;
pub mod auth;
pub mod files;
pub mod net;
pub mod pc;
pub mod tls;

use crate::app::{Ctx, Feature};
use crate::event::{Event, MediaState, Notice};
use crate::i18n::t;
use crate::services::http::{self, Scope};
use crate::settings::{Settings, touched};
use auth::{Code, Limiter, PendState, Pending, Phone};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A chunked upload in progress.
pub struct Upload {
    pub id: String,
    pub name: String,
    pub part: PathBuf,
    pub next: u64,
    pub total: u64,
    pub at: Instant,
}

/// State shared by the UI thread and the connection threads.
pub struct Shared {
    pub running: bool,
    pub files_on: bool,
    pub deck_on: bool,
    pub clip_on: bool,
    pub phones: Vec<Phone>,
    pub pending: Vec<Pending>,
    pub code: Option<Code>,
    /// Files shared from the Deck tab / `phone.send`, and the shelf's files.
    pub sent: Vec<PathBuf>,
    pub shelf: Vec<PathBuf>,
    pub tickets: Vec<(String, PathBuf, Instant)>,
    pub uploads: Vec<Upload>,
    pub media: Option<MediaState>,
    pub vol: (f32, bool),
    pub apps: Option<Arc<Vec<(String, PathBuf)>>>,
    pub limiter: Limiter,
    /// Last request per phone id.
    pub seen: Vec<(String, Instant)>,
    /// Why the server is not reachable ("" = fine).
    pub problem: &'static str,
}

static SHARED: Mutex<Option<Shared>> = Mutex::new(None);

pub fn with<R>(f: impl FnOnce(&mut Shared) -> R) -> R {
    let mut g = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| Shared {
        running: false,
        files_on: false,
        deck_on: false,
        clip_on: false,
        phones: Vec::new(),
        pending: Vec::new(),
        code: None,
        sent: Vec::new(),
        shelf: Vec::new(),
        tickets: Vec::new(),
        uploads: Vec::new(),
        media: None,
        vol: (0.0, false),
        apps: None,
        limiter: Limiter::default(),
        seen: Vec::new(),
        problem: "",
    }))
}

impl Shared {
    /// Files a phone sees: shared ones first, then the shelf, without duplicates or vanished files.
    pub fn listed(&self) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = Vec::new();
        for p in self.sent.iter().chain(&self.shelf) {
            if !v.contains(p) && p.is_file() {
                v.push(p.clone());
            }
        }
        v
    }
}

/// What the Deck tab shows.
pub struct Status {
    pub on: bool,
    pub problem: &'static str,
    pub url: Option<String>,
    pub code: String,
    /// (id, "name (address)") of phones waiting for approval.
    pub pending: Vec<(String, String)>,
    /// (id, name, active in the last minute).
    pub phones: Vec<(String, String, bool)>,
    pub shared: usize,
}

/// The server should run for these settings.
pub fn wanted(s: &Settings) -> bool {
    !s.runtime.safe_mode && s.panels.phone_link && (s.panels.send_to_phone || s.panels.deck_enabled)
}

/// Status for the Deck tab; makes a fresh pairing code when the old one expired.
pub fn status(s: &Settings) -> Status {
    let now = Instant::now();
    with(|sh| {
        if sh.running && !sh.code.as_ref().is_some_and(|c| c.valid(now)) {
            sh.code = Some(Code::new(now));
        }
        sh.pending.retain(|p| p.state != PendState::Waiting || now.duration_since(p.at) < auth::PENDING_TTL);
        let code = sh.code.as_ref().map(|c| c.code.clone()).unwrap_or_default();
        let url = net::qr_addr().filter(|_| sh.running).map(|ip| format!("https://{ip}:{}/#pair={code}", s.panels.lan_port));
        Status {
            on: wanted(s),
            problem: if sh.running && url.is_none() { "phone.no_private_network" } else { sh.problem },
            url,
            code,
            pending: sh.pending.iter().filter(|p| p.state == PendState::Waiting).map(|p| (p.id.clone(), format!("{} ({})", p.name, p.peer))).collect(),
            phones: sh
                .phones
                .iter()
                .map(|p| (p.id.clone(), p.name.clone(), sh.seen.iter().any(|(id, t)| *id == p.id && now.duration_since(*t) < Duration::from_secs(60))))
                .collect(),
            shared: sh.listed().len(),
        }
    })
}

/// Approve or deny a pending phone (Deck tab). Approval stores the phone's token hash in the settings.
pub fn answer(ctx: &mut Ctx, id: &str, allow: bool) {
    let phone = with(|sh| {
        let p = sh.pending.iter_mut().find(|p| p.id == id && p.state == PendState::Waiting)?;
        p.state = if allow { PendState::Approved } else { PendState::Denied };
        allow.then(|| Phone { id: p.id.clone(), name: p.name.clone(), hash: auth::sha256_hex(p.token.as_bytes()) })
    });
    if let Some(p) = phone {
        crate::log_info!("phone: approved a phone");
        ctx.update_settings("panels.deck_phones", |s| {
            s.panels.deck_phones.retain(|e| Phone::parse(e).is_some());
            s.panels.deck_phones.push(p.to_setting());
            let n = s.panels.deck_phones.len();
            if n > auth::MAX_PHONES {
                s.panels.deck_phones.drain(..n - auth::MAX_PHONES);
            }
        });
    }
}

/// Forget an approved phone: its token stops working at once.
pub fn forget(ctx: &mut Ctx, id: &str) {
    ctx.update_settings("panels.deck_phones", |s| s.panels.deck_phones.retain(|e| Phone::parse(e).is_none_or(|p| p.id != id)));
    with(|sh| sh.phones.retain(|p| p.id != id));
}

/// Share files with phones (Deck tab drop, `phone.send`).
pub fn share(paths: &[PathBuf]) {
    with(|sh| {
        for p in paths.iter().filter(|p| p.is_file()) {
            sh.sent.retain(|x| x != p);
            sh.sent.insert(0, p.clone());
        }
        sh.sent.truncate(50);
    });
}

pub fn clear_shared() {
    with(|sh| sh.sent.clear());
}

/// The phone feature: keeps the shared state in step with settings and events, runs the server.
#[derive(Default)]
pub struct PhoneLink {
    /// Creating credentials (first start makes an RSA key) runs off the UI thread; the generation drops
    /// a result that arrives after the server was turned off again.
    generation: Arc<std::sync::atomic::AtomicU32>,
}

impl PhoneLink {
    fn sync(&mut self, ctx: &mut Ctx) {
        let s = ctx.settings();
        let want = wanted(s);
        let phones: Vec<Phone> = s.panels.deck_phones.iter().filter_map(|e| Phone::parse(e)).collect();
        let (files_on, deck_on, clip_on) = (s.panels.send_to_phone, s.panels.deck_enabled, s.panels.send_to_phone && s.panels.copied_text_on_phone);
        let was = with(|sh| {
            sh.phones = phones;
            (sh.files_on, sh.deck_on, sh.clip_on) = (files_on, deck_on, clip_on);
            std::mem::replace(&mut sh.running, want)
        });
        if want == was {
            return;
        }
        let generation = self.generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
        if !want {
            stop();
            return;
        }
        with(|sh| sh.problem = "phone.starting");
        let gen_now = self.generation.clone();
        let out = ctx.sender.clone();
        let started = std::thread::Builder::new().name("phone-start".into()).spawn(move || {
            let creds = tls::load_or_create().and_then(tls::Creds::new);
            if gen_now.load(std::sync::atomic::Ordering::Acquire) != generation {
                return; // turned off meanwhile
            }
            match creds {
                Ok(c) => {
                    net::refresh();
                    start(Arc::new(c));
                    with(|sh| sh.problem = "");
                }
                Err(e) => {
                    crate::log_warn!("phone: TLS unavailable: {e}");
                    with(|sh| sh.problem = "phone.tls_failed");
                }
            }
            out.send(Event::Custom("phone.changed", serde_json::Value::Null));
        });
        if started.is_err() {
            with(|sh| sh.problem = "phone.tls_failed");
        }
    }
}

/// Registers the LAN routes behind TLS.
fn start(creds: Arc<tls::Creds>) {
    http::set_lan_wrap(Some(Arc::new(move |tcp: std::net::TcpStream| {
        let (local, peer) = (tcp.local_addr()?.ip(), tcp.peer_addr()?.ip());
        if !net::allowed(local, peer) || with(|s| s.limiter.is_blocked(peer, Instant::now())) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let c = tls::accept(&creds, tcp, Duration::from_secs(10))?;
        Ok(Box::new(c) as Box<dyn http::Conn>)
    })));
    for (method, prefix, max) in api::ROUTES {
        http::route(Scope::Lan, method, prefix, *max, move |r| api::handle(r));
    }
    crate::log_info!("phone: link on");
}

fn stop() {
    for (method, prefix, _) in api::ROUTES {
        http::unroute(Scope::Lan, method, prefix);
    }
    http::set_lan_wrap(None);
    with(|sh| {
        sh.pending.clear();
        sh.tickets.clear();
        sh.code = None;
        sh.apps = None;
        sh.problem = "";
        for u in sh.uploads.drain(..) {
            let _ = std::fs::remove_file(&u.part);
        }
    });
    crate::log_info!("phone: link off");
}

impl Feature for PhoneLink {
    fn id(&self) -> &'static str {
        "phone"
    }

    fn init(&mut self, ctx: &mut Ctx) {
        self.sync(ctx);
    }

    fn on_event(&mut self, ctx: &mut Ctx, ev: &Event) {
        match ev {
            Event::SettingsChanged(p) if touched(p, "panels") => self.sync(ctx),
            Event::Media(m) => with(|sh| sh.media = m.clone()),
            Event::Volume { level, muted, .. } => with(|sh| sh.vol = (*level, *muted)),
            Event::Custom("shelf.files", v) => {
                let paths = paths_of(v);
                with(|sh| sh.shelf = paths);
            }
            Event::Custom("phone.send", v) => {
                share(&paths_of(v));
                ctx.island.open_tab("deck");
            }
            Event::Custom("phone.pending", v) => {
                ctx.island.push_notice(Notice {
                    id: "phone.pending".into(),
                    icon: '\u{E8EA}',
                    title: t("phone.notice.pair").into(),
                    body: v.as_str().unwrap_or_default().to_string(),
                    ms: 8000,
                    tab: Some("deck"),
                });
                ctx.request_frame();
            }
            Event::Custom("phone.received", v) => {
                let Some(p) = v.as_str() else { return };
                let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ctx.island.push_notice(Notice { id: "phone.received".into(), icon: '\u{E896}', title: t("phone.notice.received").into(), body: name, ms: 4000, tab: Some("files") });
                ctx.emit(Event::Argv(vec!["--shelf".into(), p.to_string()]));
            }
            Event::Custom("phone.launch", v) => {
                let app = v.as_u64().and_then(|i| with(|sh| sh.apps.as_ref().and_then(|a| a.get(i as usize).map(|x| x.1.clone()))));
                if let Some(p) = app {
                    pc::launch(&p);
                }
            }
            Event::Custom("phone.power", v) => pc::power(v.as_str().unwrap_or_default()),
            Event::Custom("phone.forget", v) => forget(ctx, v.as_str().unwrap_or_default()),
            Event::Custom("phone.changed", _) => ctx.request_frame(),
            _ => {}
        }
    }

    fn shutdown(&mut self, _ctx: &mut Ctx) {
        if with(|sh| std::mem::take(&mut sh.running)) {
            stop();
        }
    }
}

fn paths_of(v: &serde_json::Value) -> Vec<PathBuf> {
    v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).map(PathBuf::from).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_is_opt_in_and_off_in_safe_mode() {
        let mut s = Settings::default();
        assert!(!wanted(&s), "off by default");
        s.panels.phone_link = true;
        assert!(wanted(&s));
        s.panels.send_to_phone = false;
        s.panels.deck_enabled = false;
        assert!(!wanted(&s));
        s.panels.deck_enabled = true;
        assert!(wanted(&s));
        s.runtime.safe_mode = true;
        assert!(!wanted(&s));
    }
}
