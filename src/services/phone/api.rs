//! The phone server's routes (LAN scope, behind TLS). Everything under `/api` except pairing needs a phone
//! token (`x-islet-token`); file routes also need `panels.send_to_phone`, Deck routes `panels.deck_enabled`.
//! Static files of the phone app are public (they contain nothing about this PC).

use super::auth::{self, PendState, Pending};
use super::{files, pc, with};
use crate::event::Event;
use crate::services::http::{Request, Response};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// (method, path prefix, body limit). Longest prefix wins, so uploads get their own, larger limit.
pub const ROUTES: &[(&str, &str, usize)] = &[("GET", "/", 0), ("POST", "/api", 1 << 20), ("POST", "/api/upload", CHUNK + 1024)];

/// Upload chunk size the phone app uses (it slices files; nothing larger is ever buffered).
pub const CHUNK: usize = 8 << 20;
const TICKET_TTL: Duration = Duration::from_secs(60);
const UPLOAD_TTL: Duration = Duration::from_secs(10 * 60);

macro_rules! web {
    ($($name:literal => $mime:literal),* $(,)?) => { &[$(($name, $mime, include_bytes!(concat!("web/", $name)) as &[u8])),*] };
}

const WEB: &[(&str, &str, &[u8])] = web![
    "index.html" => "text/html; charset=utf-8",
    "app.js" => "text/javascript; charset=utf-8",
    "app.css" => "text/css; charset=utf-8",
    "manifest.webmanifest" => "application/manifest+json",
    "icon.svg" => "image/svg+xml",
];

pub fn handle(r: &Request) -> Response {
    let ip = r.peer.ip();
    if with(|s| s.limiter.is_blocked(ip, Instant::now())) {
        return Response::text(429, "too many attempts");
    }
    match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/api/pair") => pair(r),
        ("GET", "/api/pair") => pair_status(r),
        ("GET", p) if p.starts_with("/dl/") => download(p),
        ("GET", p) if !p.starts_with("/api") => static_file(p),
        _ => match authed(r) {
            Ok(id) => {
                with(|s| {
                    s.seen.retain(|(x, _)| *x != id);
                    s.seen.push((id, Instant::now()));
                });
                api(r)
            }
            Err(resp) => resp,
        },
    }
}

fn static_file(p: &str) -> Response {
    if p == "/strings.json" {
        // The phone app's strings ("pw.*") in the PC's language.
        let all = crate::i18n::strings();
        let pw: serde_json::Map<String, Value> = all.as_object().into_iter().flatten().filter(|(k, _)| k.starts_with("pw.")).map(|(k, v)| (k.clone(), v.clone())).collect();
        return Response::json(200, &Value::Object(pw));
    }
    let name = if p == "/" { "index.html" } else { p.trim_start_matches('/') };
    match WEB.iter().find(|(n, _, _)| *n == name) {
        Some((_, mime, body)) => Response::bytes(mime, body.to_vec()),
        None => Response::text(404, "not found"),
    }
}

/// The approved phone's id for this request's token, or 401 (counted against the address).
fn authed(r: &Request) -> Result<String, Response> {
    let token = r.header("x-islet-token").unwrap_or_default();
    with(|s| match auth::find(&s.phones, token) {
        Some(p) => Ok(p.id.clone()),
        None => {
            s.limiter.fail(r.peer.ip(), Instant::now());
            Err(Response::text(401, "not paired"))
        }
    })
}

fn ok(v: Value) -> Response {
    Response::json(200, &v)
}

fn bad() -> Response {
    Response::text(400, "bad request")
}

fn off() -> Response {
    Response::text(403, "turned off on the PC")
}

fn param(r: &Request, k: &str) -> String {
    files::url_decode(r.param(k).unwrap_or_default())
}

/// `{code, name}` -> a pending request the PC user must approve.
fn pair(r: &Request) -> Response {
    let ip = r.peer.ip();
    let now = Instant::now();
    let Some(v) = r.json() else { return bad() };
    let code = v["code"].as_str().unwrap_or_default().trim().replace(' ', "");
    let name = auth::clean_name(v["name"].as_str().unwrap_or_default());
    with(|s| {
        if !s.limiter.pair_attempt(ip, now) {
            return Response::text(429, "too many attempts");
        }
        let valid = s.code.as_ref().is_some_and(|c| c.valid(now) && auth::ct_eq(c.code.as_bytes(), code.as_bytes()));
        if !valid {
            s.limiter.fail(ip, now);
            return Response::text(403, "wrong or expired code");
        }
        s.pending.retain(|p| p.state == PendState::Waiting && now.duration_since(p.at) < auth::PENDING_TTL);
        if s.pending.len() >= auth::MAX_PENDING {
            return Response::text(429, "too many requests waiting");
        }
        // One use per code: the next phone needs the next code.
        s.code = Some(auth::Code::new(now));
        let p = Pending { id: auth::short_id(), name: name.clone(), peer: ip, poll: auth::secret(), token: auth::secret(), at: now, state: PendState::Waiting };
        let resp = json!({"id": p.id, "poll": p.poll});
        s.pending.push(p);
        Response { event: Some(Event::Custom("phone.pending", Value::String(name))), ..ok(resp) }
    })
}

/// `?id=&poll=` -> waiting / approved (with the token, once) / denied.
fn pair_status(r: &Request) -> Response {
    let (id, poll) = (param(r, "id"), param(r, "poll"));
    with(|s| {
        let Some(i) = s.pending.iter().position(|p| p.id == id && auth::ct_eq(p.poll.as_bytes(), poll.as_bytes())) else {
            s.limiter.fail(r.peer.ip(), Instant::now());
            return Response::text(404, "unknown request");
        };
        match s.pending[i].state {
            PendState::Waiting if s.pending[i].at.elapsed() < auth::PENDING_TTL => ok(json!({"state": "waiting"})),
            PendState::Approved => {
                let p = s.pending.remove(i);
                ok(json!({"state": "approved", "token": p.token, "id": p.id}))
            }
            _ => {
                s.pending.remove(i);
                ok(json!({"state": "denied"}))
            }
        }
    })
}

/// `/dl/<ticket>/<name>`: a one-time download link made by `/api/ticket`.
fn download(p: &str) -> Response {
    let ticket = p.trim_start_matches("/dl/").split('/').next().unwrap_or_default().to_string();
    let file = with(|s| {
        s.tickets.retain(|(_, _, t)| t.elapsed() < TICKET_TTL);
        let i = s.tickets.iter().position(|(k, _, _)| auth::ct_eq(k.as_bytes(), ticket.as_bytes()))?;
        Some(s.tickets.remove(i).1)
    });
    match file {
        Some(f) => Response::file(files::mime(&f), f),
        None => Response::text(404, "link expired"),
    }
}

fn api(r: &Request) -> Response {
    let (files_on, deck_on, clip_on) = with(|s| (s.files_on, s.deck_on, s.clip_on));
    let body = || r.json().unwrap_or(Value::Null);
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/api/hello") => ok(json!({"files": files_on, "deck": deck_on, "clip": clip_on, "pc": pc_name()})),
        ("POST", "/api/forget") => {
            // The phone signs itself out: drop its approval on the PC as well.
            let token = r.header("x-islet-token").unwrap_or_default().to_string();
            let id = with(|s| auth::find(&s.phones, &token).map(|p| p.id.clone()));
            Response { event: id.map(|id| Event::Custom("phone.forget", Value::String(id))), ..ok(json!({"ok": true})) }
        }
        // ---- files ----
        (_, p) if !files_on && (p.starts_with("/api/files") || p.starts_with("/api/ticket") || p.starts_with("/api/upload") || p == "/api/text" || p == "/api/clip") => off(),
        ("GET", "/api/files") => {
            let list = with(|s| s.listed());
            let items: Vec<Value> = list
                .iter()
                .enumerate()
                .map(|(i, p)| json!({"i": i, "name": p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(), "size": p.metadata().map(|m| m.len()).unwrap_or(0)}))
                .collect();
            ok(json!({"files": items}))
        }
        ("POST", "/api/ticket") => {
            let i: usize = param(r, "i").parse().unwrap_or(usize::MAX);
            with(|s| match s.listed().get(i).cloned() {
                Some(p) => {
                    let t = auth::secret();
                    s.tickets.retain(|(_, _, at)| at.elapsed() < TICKET_TTL);
                    s.tickets.push((t.clone(), p.clone(), Instant::now()));
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    ok(json!({"url": format!("/dl/{t}/{}", url_encode(&name))}))
                }
                None => Response::text(404, "no such file"),
            })
        }
        ("POST", "/api/upload") => upload(r),
        ("POST", "/api/text") => {
            let text = String::from_utf8_lossy(&r.body);
            if text.trim().is_empty() {
                return bad();
            }
            let name = format!("Text {}.txt", stamp());
            match files::save_upload(&name, text.as_bytes()) {
                Ok(p) => Response { event: Some(Event::Custom("phone.received", Value::String(p.to_string_lossy().into_owned()))), ..ok(json!({"ok": true})) },
                Err(e) => Response::text(500, &e.to_string()),
            }
        }
        ("GET", "/api/clip") if clip_on => ok(json!({"text": pc::copied_text()})),
        ("GET", "/api/clip") => ok(json!({"text": null})),
        // ---- deck ----
        (_, _) if !deck_on => off(),
        ("GET", "/api/now") => {
            let (m, (vol, muted)) = with(|s| (s.media.clone(), s.vol));
            let now = m.map(|m| {
                json!({"title": m.title, "artist": m.artist, "playing": m.playing, "pos": m.position_now(), "dur": m.duration,
                       "art": m.art.as_ref().map(|a| a.key.to_string()), "prev": m.can_prev, "next": m.can_next})
            });
            ok(json!({"now": now, "vol": vol, "muted": muted}))
        }
        ("GET", "/api/art") => match with(|s| s.media.as_ref().and_then(|m| m.art.clone())) {
            Some(a) => Response::bytes("image/bmp", bmp(a.w, a.h, &a.bgra)),
            None => Response::text(404, "no art"),
        },
        ("POST", "/api/media") => {
            use crate::services::media::{Cmd, control};
            let v = body();
            match v["cmd"].as_str() {
                Some("play") => control(Cmd::PlayPause),
                Some("next") => control(Cmd::Next),
                Some("prev") => control(Cmd::Prev),
                Some("seek") => control(Cmd::Seek(v["to"].as_f64().unwrap_or(0.0).max(0.0))),
                _ => return bad(),
            }
            ok(json!({"ok": true}))
        }
        ("POST", "/api/volume") => {
            let v = body()["v"].as_f64().unwrap_or(-1.0);
            if !(0.0..=1.0).contains(&v) {
                return bad();
            }
            crate::services::audio::send(crate::services::audio::Cmd::Set(v as f32));
            ok(json!({"ok": true}))
        }
        ("POST", "/api/input") => {
            input(&body());
            ok(json!({"ok": true}))
        }
        ("GET", "/api/apps") => {
            let apps = with(|s| s.apps.clone()).unwrap_or_else(|| {
                let a = std::sync::Arc::new(pc::apps());
                with(|s| s.apps = Some(a.clone()));
                a
            });
            ok(json!({"apps": apps.iter().enumerate().map(|(i, (n, _))| json!({"i": i, "name": n})).collect::<Vec<_>>()}))
        }
        ("POST", "/api/launch") => match body()["i"].as_u64() {
            Some(i) => Response { event: Some(Event::Custom("phone.launch", json!(i))), ..ok(json!({"ok": true})) },
            None => bad(),
        },
        ("POST", "/api/power") => {
            let v = body();
            let what = v["do"].as_str().unwrap_or_default();
            // The phone asks first; shut down / restart / sleep also need its explicit confirmation flag.
            if !matches!(what, "lock" | "sleep" | "shutdown" | "restart") || (what != "lock" && v["confirm"] != json!(true)) {
                return bad();
            }
            crate::log_info!("phone: power action {what}");
            Response { event: Some(Event::Custom("phone.power", json!(what))), ..ok(json!({"ok": true})) }
        }
        _ => Response::text(404, "not found"),
    }
}

/// Pointer / keyboard batch from the Pad and Modes tabs.
/// `{m:[dx,dy], s:[dx,dy], b:"l|r|m", h:"click|down|up|double", t:"text", k:[vk...], kd:vk, ku:vk}`.
fn input(v: &Value) {
    let pair = |k: &str| {
        let a = v[k].as_array()?;
        Some((a.first()?.as_f64()? as i32, a.get(1)?.as_f64()? as i32))
    };
    if let Some((dx, dy)) = pair("m") {
        pc::move_by(dx, dy);
    }
    if let Some((dx, dy)) = pair("s") {
        pc::scroll(dx, dy);
    }
    if let Some(b) = v["b"].as_str() {
        pc::button(b, v["h"].as_str().unwrap_or("click"));
    }
    if let Some(t) = v["t"].as_str() {
        pc::type_text(t);
    }
    if let Some(k) = v["k"].as_array() {
        let vks: Vec<u16> = k.iter().filter_map(|x| x.as_u64()).map(|x| x as u16).collect();
        pc::combo(&vks);
    }
    for (key, down) in [("kd", true), ("ku", false)] {
        if let Some(vk) = v[key].as_u64() {
            pc::key_state(vk as u16, down);
        }
    }
}

/// `?up=<id>&name=<name>&off=<offset>&total=<size>`, body = the next chunk. The file is assembled in a
/// hidden part file in the inbox and renamed to a free name when complete.
fn upload(r: &Request) -> Response {
    let (up, name) = (param(r, "up"), param(r, "name"));
    let (Ok(off), Ok(total)) = (param(r, "off").parse::<u64>(), param(r, "total").parse::<u64>()) else { return bad() };
    if up.len() < 8 || up.len() > 64 || !up.bytes().all(|b| b.is_ascii_alphanumeric()) || off + r.body.len() as u64 > total {
        return bad();
    }
    let inbox = match files::inbox() {
        Ok(d) => d,
        Err(e) => return Response::text(500, &e.to_string()),
    };
    let part = inbox.join(format!(".islet-{up}.part"));
    // Bookkeeping under the lock; file work outside it.
    let expected = with(|s| {
        s.uploads.retain(|u| {
            let keep = u.at.elapsed() < UPLOAD_TTL;
            if !keep {
                let _ = std::fs::remove_file(&u.part);
            }
            keep
        });
        if off == 0 {
            if s.uploads.len() >= 8 {
                return None;
            }
            s.uploads.retain(|u| u.id != up);
            s.uploads.push(super::Upload { id: up.clone(), name: name.clone(), part: part.clone(), next: 0, total, at: Instant::now() });
        }
        s.uploads.iter().find(|u| u.id == up && u.next == off && u.total == total).map(|u| u.name.clone())
    });
    let Some(final_name) = expected else { return Response::text(409, "upload out of order; start again") };
    use std::io::Write;
    let w = std::fs::OpenOptions::new().create(off == 0).truncate(off == 0).append(off > 0).write(true).open(&part).and_then(|mut f| f.write_all(&r.body));
    if let Err(e) = w {
        with(|s| s.uploads.retain(|u| u.id != up));
        let _ = std::fs::remove_file(&part);
        return Response::text(500, &e.to_string());
    }
    let next = off + r.body.len() as u64;
    if next < total {
        with(|s| {
            if let Some(u) = s.uploads.iter_mut().find(|u| u.id == up) {
                u.next = next;
                u.at = Instant::now();
            }
        });
        return ok(json!({"next": next}));
    }
    with(|s| s.uploads.retain(|u| u.id != up));
    let dir = part.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let safe = files::safe_name(&final_name, "upload");
    for _ in 0..3 {
        let dest = files::unique_in(&dir, &safe, |p| p.exists());
        // MoveFileEx without REPLACE_EXISTING never overwrites a file that appeared meanwhile.
        if move_new(&part, &dest) {
            return Response { event: Some(Event::Custom("phone.received", Value::String(dest.to_string_lossy().into_owned()))), ..ok(json!({"done": true})) };
        }
    }
    let _ = std::fs::remove_file(&part);
    Response::text(500, "could not save")
}

fn move_new(from: &std::path::Path, to: &std::path::Path) -> bool {
    use windows::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
    let (a, b) = (windows::core::HSTRING::from(from.as_os_str()), windows::core::HSTRING::from(to.as_os_str()));
    unsafe { MoveFileExW(&a, &b, MOVEFILE_WRITE_THROUGH).is_ok() }
}

fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// "2026-12-02 14.05.09" (local time), for names of received text.
fn stamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02} {:02}.{:02}.{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn pc_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into())
}

/// Premultiplied top-down BGRA -> 32-bit BMP (every phone browser shows it; art is at most 256 px).
pub fn bmp(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    let size = (w * h * 4) as usize;
    let mut v = Vec::with_capacity(54 + size);
    v.extend_from_slice(b"BM");
    v.extend_from_slice(&((54 + size) as u32).to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&54u32.to_le_bytes());
    v.extend_from_slice(&40u32.to_le_bytes());
    v.extend_from_slice(&(w as i32).to_le_bytes());
    v.extend_from_slice(&(-(h as i32)).to_le_bytes()); // negative height = top-down rows
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&32u16.to_le_bytes());
    v.extend_from_slice(&[0; 24]); // BI_RGB, sizes and palette counts left zero
    v.extend_from_slice(&bgra[..size.min(bgra.len())]);
    v.resize(54 + size, 0);
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn req(method: &str, path: &str, query: &str, token: Option<&str>, body: &[u8]) -> Request {
        let mut headers = vec![];
        if let Some(t) = token {
            headers.push(("x-islet-token".to_string(), t.to_string()));
        }
        Request { method: method.into(), path: path.into(), query: query.into(), headers, body: body.to_vec(), peer: SocketAddr::from(([192, 168, 77, 9], 5000)) }
    }

    #[test]
    fn pairing_needs_code_and_approval_and_tokens_gate_the_api() {
        let now = Instant::now();
        with(|s| {
            s.code = Some(auth::Code { code: "123456".into(), at: now });
            s.files_on = true;
            s.deck_on = false;
            s.limiter = Default::default();
        });
        // Static files are public, the API is not.
        assert_eq!(handle(&req("GET", "/", "", None, b"")).status, 200);
        assert_eq!(handle(&req("GET", "/../Cargo.toml", "", None, b"")).status, 404);
        assert_eq!(handle(&req("GET", "/api/files", "", None, b"")).status, 401);
        assert_eq!(handle(&req("GET", "/api/files", "", Some(&auth::secret()), b"")).status, 401);
        // Wrong code.
        assert_eq!(handle(&req("POST", "/api/pair", "", None, br#"{"code":"000000","name":"x"}"#)).status, 403);
        // Right code -> pending, then approval on the PC.
        let r = handle(&req("POST", "/api/pair", "", None, br#"{"code":"123 456","name":"Test phone"}"#));
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        let (id, poll) = (v["id"].as_str().unwrap().to_string(), v["poll"].as_str().unwrap().to_string());
        let q = format!("id={id}&poll={poll}");
        let st = |q: &str| serde_json::from_slice::<Value>(&handle(&req("GET", "/api/pair", q, None, b"")).body).unwrap_or(Value::Null);
        assert_eq!(st(&q)["state"], "waiting");
        assert!(st(&format!("id={id}&poll=nope")).is_null(), "someone else cannot poll it");
        // The code was used up.
        assert_eq!(handle(&req("POST", "/api/pair", "", None, br#"{"code":"123456","name":"x"}"#)).status, 403);
        let token = with(|s| {
            let p = s.pending.iter_mut().find(|p| p.id == id).unwrap();
            p.state = PendState::Approved;
            s.phones.push(auth::Phone { id: p.id.clone(), name: p.name.clone(), hash: auth::sha256_hex(p.token.as_bytes()) });
            p.token.clone()
        });
        let v = st(&q);
        assert_eq!(v["state"], "approved");
        assert_eq!(v["token"], token.as_str());
        assert!(st(&q).is_null(), "the token is handed out once");
        assert_eq!(handle(&req("GET", "/api/files", "", Some(&token), b"")).status, 200);
        // Deck is off: its routes refuse even an approved phone.
        assert_eq!(handle(&req("POST", "/api/input", "", Some(&token), br#"{"m":[1,1]}"#)).status, 403);
        assert_eq!(handle(&req("POST", "/api/power", "", Some(&token), br#"{"do":"shutdown"}"#)).status, 403);
        // Tickets only point at listed files; unknown tickets do nothing.
        assert_eq!(handle(&req("POST", "/api/ticket", "i=99", Some(&token), b"")).status, 404);
        assert_eq!(handle(&req("GET", "/dl/abc/x", "", None, b"")).status, 404);
        with(|s| {
            s.phones.clear();
            s.pending.clear();
            s.limiter = Default::default();
        });
    }

    #[test]
    fn repeated_failures_block_the_address() {
        let from = |path: &str, token: Option<&str>| {
            let mut r = req("GET", path, "", token, b"");
            r.peer = SocketAddr::from(([192, 168, 77, 10], 5000));
            handle(&r)
        };
        for _ in 0..8 {
            from("/api/hello", Some("x"));
        }
        assert_eq!(from("/", None).status, 429);
    }

    #[test]
    fn encodes_bmp_and_urls() {
        let b = bmp(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(b.len(), 54 + 8);
        assert_eq!(&b[..2], b"BM");
        assert_eq!(&b[54..], &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(url_encode("a b/ç.jpg"), "a%20b%2F%C3%A7.jpg");
    }
}
