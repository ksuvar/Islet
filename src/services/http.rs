//! Shared tiny HTTP/1.1 server (std::net, blocking, no async runtime) for the notify endpoint, agent hooks,
//! and the phone features.
//!
//! - `route(Scope::Local, "POST", "/notify", max_body, handler)` registers a handler for a path prefix. The
//!   handler runs on the server thread, returns a [`Response`], and may attach an `Event` that is delivered
//!   to the UI thread. `unroute` removes it.
//! - Local scope: bound to `127.0.0.1:<tools.port>` (default 47900) lazily, when the first local route is
//!   registered, and closed again when the last one goes. Browsers are refused: any `Origin` or
//!   `Sec-Fetch-*` header gets 403, and `Host` must be `127.0.0.1:<port>` / `localhost:<port>` (DNS rebinding).
//! - LAN scope (opt-in, phone features): bound to `0.0.0.0:<panels.lan_port>` only while a LAN route exists.
//!   Phones ARE browsers, so the browser check does not apply there: LAN handlers must authenticate every
//!   request themselves (pairing token) and never act on an unauthenticated one.
//! - Limits: 16 KB of request head, per-route body limit, no chunked bodies, one request per connection, and
//!   an overall deadline per connection (`deadline`: 10 s plus 1 s per 256 KB of declared body), so a client
//!   trickling bytes cannot hold the server. Local connections are served one at a time on the accept thread;
//!   LAN connections get a short-lived thread each (at most `LAN_CONNS`), so a phone upload never blocks the
//!   phone's next request.
//!   shortcut: plain HTTP with buffered bodies; the phone features add TLS / streaming here when they need it.
//! - A listener whose port is still held by a closing one retries the bind for a few seconds on its thread.
//! - Off entirely in safe mode.

use crate::event::{Event, Sender};
use crate::settings::Settings;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Concurrent LAN connections (one thread each).
const LAN_CONNS: usize = 8;
static LAN_LIVE: AtomicUsize = AtomicUsize::new(0);

/// When a connection must be done: `TIMEOUT` plus 1 s per 256 KB of body.
fn deadline(start: Instant, body: usize) -> Instant {
    start + TIMEOUT + Duration::from_secs((body / (256 * 1024)) as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// 127.0.0.1 only, browsers refused.
    Local,
    /// All interfaces, for phones on the same network; handlers authenticate.
    Lan,
}

#[allow(dead_code)] // fields are for route handlers
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    /// Path without the query string, e.g. "/notify".
    pub path: String,
    /// Raw query string after '?', "" when absent.
    pub query: String,
    /// Header names are lower-case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub peer: SocketAddr,
}

#[allow(dead_code)] // for route handlers
impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Body parsed as JSON.
    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }

    /// First query parameter `name` (not percent-decoded).
    pub fn param(&self, name: &str) -> Option<&str> {
        self.query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v)
    }
}

pub struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
    /// Delivered to the UI thread after the response is written.
    pub event: Option<Event>,
}

#[allow(dead_code)] // for route handlers
impl Response {
    pub fn json(status: u16, v: &serde_json::Value) -> Self {
        Self { status, content_type: "application/json", body: v.to_string().into_bytes(), event: None }
    }
    pub fn text(status: u16, s: &str) -> Self {
        Self { status, content_type: "text/plain; charset=utf-8", body: s.as_bytes().to_vec(), event: None }
    }
    pub fn bytes(content_type: &'static str, body: Vec<u8>) -> Self {
        Self { status: 200, content_type, body, event: None }
    }
    /// `{"ok":true}` that delivers `ev` to the UI thread.
    pub fn event(ev: Event) -> Self {
        Self { event: Some(ev), ..Self::json(200, &serde_json::json!({"ok": true})) }
    }
}

type Handler = Arc<dyn Fn(&Request) -> Response + Send + Sync>;

struct Route {
    scope: Scope,
    method: &'static str,
    prefix: &'static str,
    max_body: usize,
    handler: Handler,
}

struct Listener {
    port: u16,
    stop: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    routes: Vec<Arc<Route>>,
    out: Option<Sender>,
    enabled: bool,
    ports: (u16, u16),
    local: Option<Listener>,
    lan: Option<Listener>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

/// Registers `handler` for `method` requests whose path is `prefix` or below it (`/agent` matches
/// `/agent/claude`). Replaces an existing route with the same scope, method and prefix. Binds the
/// listener for `scope` if this is its first route.
#[allow(dead_code)] // for features (notify endpoint, agents, phone)
pub fn route(scope: Scope, method: &'static str, prefix: &'static str, max_body: usize, handler: impl Fn(&Request) -> Response + Send + Sync + 'static) {
    with(|s| {
        s.routes.retain(|r| !(r.scope == scope && r.method == method && r.prefix == prefix));
        s.routes.push(Arc::new(Route { scope, method, prefix, max_body, handler: Arc::new(handler) }));
        reconcile(s);
    });
}

/// Removes a route; the listener closes when its scope has none left.
#[allow(dead_code)] // for features
pub fn unroute(scope: Scope, method: &'static str, prefix: &'static str) {
    with(|s| {
        s.routes.retain(|r| !(r.scope == scope && r.method == method && r.prefix == prefix));
        reconcile(s);
    });
}

/// Ports, safe mode and the event sender from the settings (called by `Services::sync`).
pub fn configure(st: &Settings, out: &Sender) {
    with(|s| {
        s.out = Some(out.clone());
        s.enabled = !st.runtime.safe_mode;
        s.ports = (st.tools.port, st.panels.lan_port);
        reconcile(s);
    });
}

/// Binds / closes / re-binds listeners to match routes, ports and the enabled flag.
fn reconcile(s: &mut State) {
    for scope in [Scope::Local, Scope::Lan] {
        let port = if scope == Scope::Local { s.ports.0 } else { s.ports.1 };
        let want = s.enabled && port != 0 && s.out.is_some() && s.routes.iter().any(|r| r.scope == scope);
        let slot = if scope == Scope::Local { &mut s.local } else { &mut s.lan };
        if slot.as_ref().is_some_and(|l| !want || l.port != port) {
            stop(slot.take(), scope);
        }
        if want && slot.is_none() {
            *slot = bind(scope, port);
        }
    }
}

fn stop(l: Option<Listener>, scope: Scope) {
    if let Some(l) = l {
        l.stop.store(true, Ordering::Release);
        // Unblocks accept(); the thread sees the flag and drops the socket.
        let _ = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, l.port)), Duration::from_millis(500));
        crate::log_info!("http: {scope:?} listener on {} closed", l.port);
    }
}

fn bind(scope: Scope, port: u16) -> Option<Listener> {
    let ip = if scope == Scope::Local { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let name = if scope == Scope::Local { "http" } else { "http-lan" };
    let r = std::thread::Builder::new().name(name.into()).spawn(move || {
        // A listener closed a moment ago may still hold the port until its thread leaves accept().
        let mut tries = 0;
        let sock = loop {
            match TcpListener::bind((ip, port)) {
                Ok(s) => break s,
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && tries < 40 && !flag.load(Ordering::Acquire) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => {
                    crate::log_warn!("http: cannot listen on {ip}:{port}: {e}");
                    return;
                }
            }
        };
        crate::log_info!("http: {scope:?} listener on {ip}:{port}");
        for conn in sock.incoming() {
            if flag.load(Ordering::Acquire) {
                break;
            }
            let Ok(c) = conn else { continue };
            if scope == Scope::Lan {
                serve_lan(port, c);
            } else {
                serve(scope, port, c);
            }
        }
    });
    match r {
        Ok(_) => Some(Listener { port, stop }),
        Err(e) => {
            crate::log_warn!("http: thread not started: {e}");
            None
        }
    }
}

/// Parsed request line + headers.
#[derive(Debug, PartialEq)]
struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
}

/// Parses the head (everything before the blank line). Errors are (status, reason).
fn parse_head(raw: &[u8]) -> Result<Head, (u16, &'static str)> {
    let text = std::str::from_utf8(raw).map_err(|_| (400, "head is not UTF-8"))?;
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err((400, "bad request line"));
    };
    if method.is_empty() || !method.bytes().all(|b| b.is_ascii_uppercase()) || !target.starts_with('/') {
        return Err((400, "bad request line"));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err((505, "HTTP version not supported"));
    }
    let mut headers = Vec::new();
    for l in lines.filter(|l| !l.is_empty()) {
        let (k, v) = l.split_once(':').ok_or((400, "bad header"))?;
        if k.is_empty() || k.contains(' ') || headers.len() >= 64 {
            return Err((400, "bad header"));
        }
        headers.push((k.to_ascii_lowercase(), v.trim().to_string()));
    }
    Ok(Head { method: method.to_string(), target: target.to_string(), headers })
}

/// Local scope: refuse anything a browser sent (CSRF from web pages) and foreign Host names (DNS rebinding).
fn local_allowed(h: &Head, port: u16) -> bool {
    let browser = h.headers.iter().any(|(k, _)| k == "origin" || k.starts_with("sec-fetch-"));
    let host = h.header("host").unwrap_or_default().to_ascii_lowercase();
    !browser && (host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}"))
}

/// `prefix` matches `path` itself or anything below it at a '/' boundary.
fn prefix_matches(prefix: &str, path: &str) -> bool {
    path == prefix || (path.starts_with(prefix) && (prefix.ends_with('/') || path.as_bytes()[prefix.len()] == b'/'))
}

/// Longest matching route for scope/method/path. `Err(true)` = the path exists with another method.
fn find_route(routes: &[Arc<Route>], scope: Scope, method: &str, path: &str) -> Result<Arc<Route>, bool> {
    let on_path: Vec<_> = routes.iter().filter(|r| r.scope == scope && prefix_matches(r.prefix, path)).collect();
    on_path
        .iter()
        .filter(|r| r.method == method)
        .max_by_key(|r| r.prefix.len())
        .map(|r| (*r).clone())
        .ok_or(!on_path.is_empty())
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

fn write_response(c: &mut TcpStream, r: &Response) {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        r.status,
        reason(r.status),
        r.content_type,
        r.body.len()
    );
    let _ = c.write_all(head.as_bytes()).and_then(|_| c.write_all(&r.body)).and_then(|_| c.flush());
}

fn fail(c: &mut TcpStream, status: u16, why: &str) {
    write_response(c, &Response::text(status, why));
}

/// A LAN connection on its own thread (or 503 when `LAN_CONNS` are busy).
fn serve_lan(port: u16, mut c: TcpStream) {
    if LAN_LIVE.fetch_add(1, Ordering::AcqRel) >= LAN_CONNS {
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
        let _ = c.set_write_timeout(Some(Duration::from_secs(1)));
        return fail(&mut c, 503, "busy");
    }
    let r = std::thread::Builder::new().name("http-lan-conn".into()).spawn(move || {
        serve(Scope::Lan, port, c);
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
    });
    if r.is_err() {
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `read` that fails with TimedOut once `until` has passed, however slowly the bytes trickle in.
fn read_until(c: &mut TcpStream, buf: &mut [u8], until: Instant) -> std::io::Result<usize> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    c.set_read_timeout(Some(left))?;
    c.read(buf)
}

/// Reads one request, routes it, writes the response, delivers the event.
fn serve(scope: Scope, port: u16, mut c: TcpStream) {
    let start = Instant::now();
    let _ = c.set_write_timeout(Some(TIMEOUT));
    let Ok(peer) = c.peer_addr() else { return };
    // Head: read until the blank line, at most MAX_HEAD bytes.
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return fail(&mut c, 431, "request head too large");
        }
        match read_until(&mut c, &mut chunk, deadline(start, 0)) {
            Ok(0) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return fail(&mut c, 408, "timeout"),
        }
    };
    let head = match parse_head(&buf[..end]) {
        Ok(h) => h,
        Err((st, why)) => return fail(&mut c, st, why),
    };
    if scope == Scope::Local && !local_allowed(&head, port) {
        return fail(&mut c, 403, "forbidden");
    }
    if head.header("transfer-encoding").is_some() {
        return fail(&mut c, 501, "chunked bodies are not supported; send Content-Length");
    }
    let (path, query) = head.target.split_once('?').unwrap_or((&head.target, ""));
    let (route, out) = with(|s| (find_route(&s.routes, scope, &head.method, path), s.out.clone()));
    let route = match route {
        Ok(r) => r,
        Err(true) => return fail(&mut c, 405, "method not allowed"),
        Err(false) => return fail(&mut c, 404, "not found"),
    };
    let len = match head.header("content-length").map(|v| v.parse::<usize>()) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => return fail(&mut c, 400, "bad content-length"),
    };
    if len > route.max_body {
        return fail(&mut c, 413, "body too large");
    }
    let mut body = buf.split_off(end + 4);
    if body.len() > len {
        body.truncate(len); // one request per connection: anything pipelined after it is ignored
    }
    if body.len() < len {
        let (mut got, until) = (body.len(), deadline(start, len));
        body.resize(len, 0);
        while got < len {
            match read_until(&mut c, &mut body[got..], until) {
                Ok(0) | Err(_) => return fail(&mut c, 408, "incomplete body"),
                Ok(n) => got += n,
            }
        }
    }
    let req = Request { method: head.method, path: path.to_string(), query: query.to_string(), headers: head.headers, body, peer };
    let mut resp = (route.handler)(&req);
    write_response(&mut c, &resp);
    if let (Some(ev), Some(out)) = (resp.event.take(), out) {
        out.send(ev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_heads() {
        let h = parse_head(b"POST /notify?x=1 HTTP/1.1\r\nHost: 127.0.0.1:47900\r\nContent-Length: 12\r\nX-A:  b ").unwrap();
        assert_eq!(h.method, "POST");
        assert_eq!(h.target, "/notify?x=1");
        assert_eq!(h.header("host"), Some("127.0.0.1:47900"));
        assert_eq!(h.header("content-length"), Some("12"));
        assert_eq!(h.header("x-a"), Some("b"));
        assert_eq!(parse_head(b"GET / HTTP/2.0").unwrap_err().0, 505);
        assert_eq!(parse_head(b"GET /").unwrap_err().0, 400);
        assert_eq!(parse_head(b"get / HTTP/1.1").unwrap_err().0, 400);
        assert_eq!(parse_head(b"GET http://x/ HTTP/1.1").unwrap_err().0, 400);
        assert_eq!(parse_head(b"GET / HTTP/1.1\r\nno colon").unwrap_err().0, 400);
        assert_eq!(parse_head(b"GET / HTTP/1.1\r\nBad Name: 1").unwrap_err().0, 400);
        assert_eq!(parse_head(&[0xff, 0xfe]).unwrap_err().0, 400);
    }

    #[test]
    fn refuses_browsers_and_foreign_hosts() {
        let h = |extra: &str| parse_head(format!("POST /notify HTTP/1.1\r\nHost: 127.0.0.1:47900{extra}").as_bytes()).unwrap();
        assert!(local_allowed(&h(""), 47900));
        assert!(!local_allowed(&h(""), 47901));
        assert!(!local_allowed(&h("\r\nOrigin: https://evil.example"), 47900));
        assert!(!local_allowed(&h("\r\nSec-Fetch-Site: cross-site"), 47900));
        let other = parse_head(b"POST / HTTP/1.1\r\nHost: evil.example:47900").unwrap();
        assert!(!local_allowed(&other, 47900));
        let lh = parse_head(b"POST / HTTP/1.1\r\nHost: LOCALHOST:47900").unwrap();
        assert!(local_allowed(&lh, 47900));
        let none = parse_head(b"POST / HTTP/1.1").unwrap();
        assert!(!local_allowed(&none, 47900));
    }

    #[test]
    fn slow_client_hits_the_deadline() {
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut srv, _) = l.accept().unwrap();
        client.write_all(b"x").unwrap();
        let mut b = [0u8; 4];
        let until = Instant::now() + Duration::from_millis(200);
        assert_eq!(read_until(&mut srv, &mut b, until).unwrap(), 1);
        // Nothing more arrives: the read stops at the deadline, not after a fresh per-read timeout.
        let t = Instant::now();
        assert!(read_until(&mut srv, &mut b, until).is_err());
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(read_until(&mut srv, &mut b, Instant::now()).is_err_and(|e| e.kind() == std::io::ErrorKind::TimedOut));
        assert_eq!(deadline(t, 0), t + TIMEOUT);
        assert_eq!(deadline(t, 1 << 20), t + TIMEOUT + Duration::from_secs(4));
    }

    #[test]
    fn routes_by_prefix() {
        let r = |method, prefix| Arc::new(Route { scope: Scope::Local, method, prefix, max_body: 0, handler: Arc::new(|_: &Request| Response::text(200, "")) });
        let routes = vec![r("POST", "/agent"), r("POST", "/agent/claude"), r("GET", "/tile")];
        assert_eq!(find_route(&routes, Scope::Local, "POST", "/agent/codex").unwrap().prefix, "/agent");
        assert_eq!(find_route(&routes, Scope::Local, "POST", "/agent/claude/x").unwrap().prefix, "/agent/claude");
        assert!(find_route(&routes, Scope::Local, "POST", "/agents").is_err_and(|e| !e));
        assert!(find_route(&routes, Scope::Local, "GET", "/agent").is_err_and(|e| e));
        assert!(find_route(&routes, Scope::Lan, "GET", "/tile").is_err());
        assert!(prefix_matches("/", "/anything"));
    }
}
