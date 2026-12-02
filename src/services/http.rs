//! Shared tiny HTTP/1.1 server (std::net, blocking, no async runtime) for the notify endpoint, agent hooks,
//! and the phone features.
//!
//! - `route(Scope::Local, "POST", "/notify", max_body, handler)` registers a handler for a path prefix. The
//!   handler runs on the server thread, returns a [`Response`], and may attach an `Event` that is delivered
//!   to the UI thread. `unroute` removes it.
//! - Local scope: bound to `127.0.0.1:<tools.port>` (default 47900) lazily, when the first local route is
//!   registered, and closed again when the last one goes. Browsers are refused: any `Origin` or
//!   `Sec-Fetch-*` header gets 403, and `Host` must be `127.0.0.1:<port>` / `localhost:<port>` (DNS rebinding).
//! - LAN scope (only built with the `phone` Cargo feature; opt-in): bound to `0.0.0.0:<panels.lan_port>` only while a LAN route exists.
//!   Phones ARE browsers, so the browser check does not apply there: LAN handlers must authenticate every
//!   request themselves (pairing token) and never act on an unauthenticated one.
//! - Limits: 16 KB of request head, per-route body limit, no chunked bodies, one request per connection, and
//!   an overall deadline per connection (`deadline`: 10 s plus 1 s per 256 KB of declared body), so a client
//!   trickling bytes cannot hold the server. No thread waits in accept(): a listening socket signals an event
//!   (`WSAEventSelect`) that the shared system wait thread turns into non-blocking accepts. Local connections
//!   are served one at a time on a short-lived "http" thread that ends when no connection is queued;
//!   LAN connections get a short-lived thread each (at most `LAN_CONNS`), so a phone upload never blocks the
//!   phone's next request.
//! - LAN connections may be wrapped (`set_lan_wrap`: the phone feature's TLS + network checks) and are
//!   kept alive between requests (idle `KEEP_IDLE`, at most `KEEP_MAX` requests), so a phone's trackpad does
//!   not pay a handshake per move. `Response::file` streams a file instead of buffering it.
//!   shortcut: request bodies are buffered (per-route `max_body`); stream them if a route needs more.
//! - A closed listener releases its port at once (the socket is closed when the listener is dropped).
//! - Off entirely in safe mode.

use crate::event::{Event, Sender};
use crate::settings::Settings;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::collections::VecDeque;
#[cfg(feature = "phone")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_HEAD: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Concurrent LAN connections (one thread each).
#[cfg(feature = "phone")]
const LAN_CONNS: usize = 8;
#[cfg(feature = "phone")]
static LAN_LIVE: AtomicUsize = AtomicUsize::new(0);
/// Keep-alive on the LAN: how long an idle connection waits for its next request, and how many it serves.
const KEEP_IDLE: Duration = Duration::from_secs(5);
const KEEP_MAX: usize = 200;

/// A connection requests are read from and responses written to: plain TCP, or a wrapped (TLS) stream.
pub trait Conn: Read + Write + Send {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()>;
}

impl Conn for TcpStream {
    fn set_read_timeout(&self, d: Option<Duration>) -> std::io::Result<()> {
        TcpStream::set_read_timeout(self, d)
    }
}

/// Turns an accepted LAN socket into a [`Conn`] (TLS handshake, network checks) or refuses it (`Err`).
/// Runs on the connection's own thread.
#[cfg(feature = "phone")]
pub type LanWrap = Arc<dyn Fn(TcpStream) -> std::io::Result<Box<dyn Conn>> + Send + Sync>;

/// When a connection must be done: `TIMEOUT` plus 1 s per 256 KB of body.
fn deadline(start: Instant, body: usize) -> Instant {
    start + TIMEOUT + Duration::from_secs((body / (256 * 1024)) as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// 127.0.0.1 only, browsers refused.
    Local,
    /// All interfaces, for phones on the same network; handlers authenticate.
    #[cfg(feature = "phone")]
    Lan,
}

/// Every scope this build has, in listener order.
const SCOPES: &[Scope] = &[
    Scope::Local,
    #[cfg(feature = "phone")]
    Scope::Lan,
];

impl Scope {
    /// Connections carry several requests (keep-alive): the LAN only.
    fn keeps_alive(self) -> bool {
        #[cfg(feature = "phone")]
        return self == Scope::Lan;
        #[cfg(not(feature = "phone"))]
        false
    }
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
    /// Streamed as the body instead of `body` (404 when it cannot be opened).
    pub file: Option<std::path::PathBuf>,
}

#[allow(dead_code)] // for route handlers
impl Response {
    pub fn json(status: u16, v: &serde_json::Value) -> Self {
        Self { status, content_type: "application/json", body: v.to_string().into_bytes(), event: None, file: None }
    }
    pub fn text(status: u16, s: &str) -> Self {
        Self { status, content_type: "text/plain; charset=utf-8", body: s.as_bytes().to_vec(), event: None, file: None }
    }
    pub fn bytes(content_type: &'static str, body: Vec<u8>) -> Self {
        Self { status: 200, content_type, body, event: None, file: None }
    }
    /// Streams the file at `path` (read when the response is written, never buffered whole).
    pub fn file(content_type: &'static str, path: std::path::PathBuf) -> Self {
        Self { file: Some(path), ..Self::bytes(content_type, Vec::new()) }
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

/// A bound socket. Dropping it unregisters the wait (after a running accept callback returns) and closes it.
struct Listener {
    port: u16,
    _wait: super::wait::Wait,
    _sock: Arc<TcpListener>,
}

#[derive(Default)]
struct State {
    routes: Vec<Arc<Route>>,
    out: Option<Sender>,
    enabled: bool,
    ports: (u16, u16),
    local: Option<Listener>,
    #[cfg(feature = "phone")]
    lan: Option<Listener>,
    #[cfg(feature = "phone")]
    lan_wrap: Option<LanWrap>,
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

/// Sets (or clears) the wrapper every new LAN connection goes through (TLS, network checks).
#[cfg(feature = "phone")]
pub fn set_lan_wrap(w: Option<LanWrap>) {
    with(|s| s.lan_wrap = w);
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
    for &scope in SCOPES {
        let port = match scope {
            Scope::Local => s.ports.0,
            #[cfg(feature = "phone")]
            Scope::Lan => s.ports.1,
        };
        let want = s.enabled && port != 0 && s.out.is_some() && s.routes.iter().any(|r| r.scope == scope);
        let slot = match scope {
            Scope::Local => &mut s.local,
            #[cfg(feature = "phone")]
            Scope::Lan => &mut s.lan,
        };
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
        let port = l.port;
        drop(l);
        crate::log_info!("http: {scope:?} listener on {port} closed");
    }
}

/// Local connections waiting for the serving thread, and whether that thread runs.
type Queue = Mutex<(VecDeque<TcpStream>, bool)>;

fn bind(scope: Scope, port: u16) -> Option<Listener> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{FD_ACCEPT, SOCKET, WSAEVENT, WSAEventSelect};
    let ip = if scope == Scope::Local { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
    let sock = match TcpListener::bind((ip, port)) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            crate::log_warn!("http: cannot listen on {ip}:{port}: {e}");
            return None;
        }
    };
    let queue: Arc<Queue> = Arc::default();
    let s = sock.clone();
    let wait = super::wait::Wait::new(move || accept_all(scope, port, &s, &queue));
    let wait = match wait {
        Ok(w) if unsafe { WSAEventSelect(SOCKET(sock.as_raw_socket() as usize), Some(WSAEVENT(w.event.0 as isize)), FD_ACCEPT as i32) } == 0 => w,
        _ => {
            crate::log_warn!("http: cannot watch {ip}:{port}");
            return None;
        }
    };
    crate::log_info!("http: {scope:?} listener on {ip}:{port}");
    Some(Listener { port, _wait: wait, _sock: sock })
}

/// On the system wait thread when the socket signals: takes every pending connection without blocking.
/// LAN ones get their own thread; local ones queue for the single serving thread (started when idle).
#[cfg_attr(not(feature = "phone"), allow(unused_variables))] // `scope` only picks the LAN path
fn accept_all(scope: Scope, port: u16, sock: &TcpListener, queue: &Arc<Queue>) {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{SOCKET, WSAEventSelect};
    while let Ok((c, peer)) = sock.accept() {
        // An accepted socket inherits the listener's event selection and non-blocking mode: undo both.
        unsafe { WSAEventSelect(SOCKET(c.as_raw_socket() as usize), None, 0) };
        if c.set_nonblocking(false).is_err() {
            continue;
        }
        #[cfg(feature = "phone")]
        if scope == Scope::Lan {
            serve_lan(port, c);
            continue;
        }
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        q.0.push_back(c);
        if q.1 {
            continue;
        }
        let q2 = queue.clone();
        let started = std::thread::Builder::new().name("http".into()).spawn(move || serve_queue(port, &q2));
        match started {
            Ok(_) => q.1 = true,
            Err(e) => {
                crate::log_warn!("http: thread not started for {peer}: {e}");
                q.0.clear();
            }
        }
    }
}

/// The local serving thread: one connection at a time, ends when the queue is empty.
fn serve_queue(port: u16, queue: &Queue) {
    loop {
        let next = {
            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
            let c = q.0.pop_front();
            q.1 = c.is_some();
            c
        };
        let Some(mut c) = next else { return };
        if let Ok(peer) = c.peer_addr() {
            let _ = c.set_write_timeout(Some(TIMEOUT));
            serve(Scope::Local, port, &mut c, peer);
        }
    }
}

/// Parsed request line + headers.
#[derive(Debug, PartialEq)]
struct Head {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    /// HTTP/1.1 (keep-alive by default).
    http11: bool,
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
    Ok(Head { method: method.to_string(), target: target.to_string(), headers, http11: version == "HTTP/1.1" })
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

/// Writes `r` (streaming `r.file`). Returns false when the connection cannot carry another request.
fn write_response(c: &mut dyn Conn, r: &Response, keep: bool) -> bool {
    let file = r.file.as_ref().map(|p| std::fs::File::open(p).and_then(|f| f.metadata().map(|m| (f, m.len()))));
    if let Some(Err(_)) = file {
        return write_response(c, &Response::text(404, "not found"), keep);
    }
    let len = match &file {
        Some(Ok((_, n))) => *n,
        _ => r.body.len() as u64,
    };
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: {}\r\n\r\n",
        r.status,
        reason(r.status),
        r.content_type,
        len,
        if keep { "keep-alive" } else { "close" }
    );
    let mut ok = c.write_all(head.as_bytes()).is_ok();
    ok = ok
        && match file {
            Some(Ok((f, n))) => std::io::copy(&mut f.take(n), c).is_ok_and(|w| w == n),
            _ => c.write_all(&r.body).is_ok(),
        };
    ok && c.flush().is_ok()
}

fn fail(c: &mut dyn Conn, status: u16, why: &str) {
    write_response(c, &Response::text(status, why), false);
}

/// A LAN connection on its own thread. When `LAN_CONNS` are busy it is closed at once: this runs on the
/// shared wait thread, and writing a reply to a client that does not read would stall it.
#[cfg(feature = "phone")]
fn serve_lan(port: u16, mut c: TcpStream) {
    if LAN_LIVE.fetch_add(1, Ordering::AcqRel) >= LAN_CONNS {
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
        return;
    }
    let r = std::thread::Builder::new().name("http-lan-conn".into()).spawn(move || {
        let _ = c.set_write_timeout(Some(TIMEOUT));
        if let Ok(peer) = c.peer_addr() {
            match with(|s| s.lan_wrap.clone()) {
                Some(w) => {
                    if let Ok(mut conn) = w(c) {
                        serve(Scope::Lan, port, conn.as_mut(), peer);
                    }
                }
                None => serve(Scope::Lan, port, &mut c, peer),
            }
        }
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
    });
    if r.is_err() {
        LAN_LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// `read` that fails with TimedOut once `until` has passed, however slowly the bytes trickle in.
fn read_until(c: &mut dyn Conn, buf: &mut [u8], until: Instant) -> std::io::Result<usize> {
    let left = until.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    c.set_read_timeout(Some(left))?;
    c.read(buf)
}

/// Serves requests on one connection: one on the local scope, several (keep-alive) on the LAN.
fn serve(scope: Scope, port: u16, c: &mut dyn Conn, peer: SocketAddr) {
    let mut buf = Vec::with_capacity(1024);
    for n in 0..KEEP_MAX {
        let keep = serve_one(scope, port, c, peer, &mut buf, n > 0);
        if !keep || !scope.keeps_alive() {
            break;
        }
    }
}

/// Reads one request (`buf` holds bytes already received), routes it, writes the response, delivers the
/// event. `again` = a kept-alive connection waiting for its next request (idle timeout ends it silently).
/// Returns whether the connection may carry another request.
fn serve_one(scope: Scope, port: u16, c: &mut dyn Conn, peer: SocketAddr, buf: &mut Vec<u8>, again: bool) -> bool {
    let start = Instant::now();
    // Head: read until the blank line, at most MAX_HEAD bytes.
    let mut chunk = [0u8; 2048];
    let head_until = if again { start + KEEP_IDLE } else { deadline(start, 0) };
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            fail(c, 431, "request head too large");
            return false;
        }
        match read_until(c, &mut chunk, head_until) {
            Ok(0) => return false,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) if again && buf.is_empty() => return false,
            Err(_) => {
                fail(c, 408, "timeout");
                return false;
            }
        }
    };
    let head = match parse_head(&buf[..end]) {
        Ok(h) => h,
        Err((st, why)) => {
            fail(c, st, why);
            return false;
        }
    };
    let mut body = buf.split_off(end + 4);
    buf.clear();
    if scope == Scope::Local && !local_allowed(&head, port) {
        fail(c, 403, "forbidden");
        return false;
    }
    if head.header("transfer-encoding").is_some() {
        fail(c, 501, "chunked bodies are not supported; send Content-Length");
        return false;
    }
    let (path, query) = head.target.split_once('?').unwrap_or((&head.target, ""));
    let (route, out) = with(|s| (find_route(&s.routes, scope, &head.method, path), s.out.clone()));
    let route = match route {
        Ok(r) => r,
        Err(true) => {
            fail(c, 405, "method not allowed");
            return false;
        }
        Err(false) => {
            fail(c, 404, "not found");
            return false;
        }
    };
    let len = match head.header("content-length").map(|v| v.parse::<usize>()) {
        None => 0,
        Some(Ok(n)) => n,
        Some(Err(_)) => {
            fail(c, 400, "bad content-length");
            return false;
        }
    };
    if len > route.max_body {
        fail(c, 413, "body too large");
        return false;
    }
    if body.len() > len {
        // Bytes of a pipelined next request wait for the next round (keep-alive), or are dropped.
        *buf = body.split_off(len);
    }
    if body.len() < len {
        let (mut got, until) = (body.len(), deadline(start, len));
        body.resize(len, 0);
        while got < len {
            match read_until(c, &mut body[got..], until) {
                Ok(0) | Err(_) => {
                    fail(c, 408, "incomplete body");
                    return false;
                }
                Ok(n) => got += n,
            }
        }
    }
    let wants_close = head.header("connection").is_some_and(|v| v.eq_ignore_ascii_case("close"));
    let req = Request { method: head.method, path: path.to_string(), query: query.to_string(), headers: head.headers, body, peer };
    let mut resp = (route.handler)(&req);
    let keep = scope.keeps_alive() && head.http11 && !wants_close && resp.status < 400;
    let written = write_response(c, &resp, keep);
    if let (Some(ev), Some(out)) = (resp.event.take(), out) {
        out.send(ev);
    }
    keep && written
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

    #[cfg(feature = "phone")]
    #[test]
    fn lan_keeps_alive_and_streams_files() {
        // Registered straight into the table: no listener is bound (no sender configured).
        let file = std::env::temp_dir().join(format!("islet-http-test-{}.txt", std::process::id()));
        std::fs::write(&file, b"hello file").unwrap();
        let f2 = file.clone();
        with(|s| {
            s.routes.push(Arc::new(Route { scope: Scope::Lan, method: "GET", prefix: "/t-ka", max_body: 0, handler: Arc::new(|_: &Request| Response::text(200, "one")) }));
            s.routes.push(Arc::new(Route { scope: Scope::Lan, method: "GET", prefix: "/t-file", max_body: 0, handler: Arc::new(move |_: &Request| Response::file("text/plain", f2.clone())) }));
        });
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut client = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (mut srv, peer) = l.accept().unwrap();
        // Two pipelined requests, the second asks to close.
        client.write_all(b"GET /t-ka HTTP/1.1\r\nHost: x\r\n\r\nGET /t-file HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap();
        serve(Scope::Lan, 1, &mut srv, peer);
        drop(srv);
        let mut out = String::new();
        client.read_to_string(&mut out).unwrap();
        assert!(out.contains("Connection: keep-alive\r\n\r\none"), "{out}");
        assert!(out.ends_with("Content-Length: 10\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\nhello file"), "{out}");
        with(|s| s.routes.retain(|r| !r.prefix.starts_with("/t-")));
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn routes_by_prefix() {
        let r = |method, prefix| Arc::new(Route { scope: Scope::Local, method, prefix, max_body: 0, handler: Arc::new(|_: &Request| Response::text(200, "")) });
        let routes = vec![r("POST", "/agent"), r("POST", "/agent/claude"), r("GET", "/tile")];
        assert_eq!(find_route(&routes, Scope::Local, "POST", "/agent/codex").unwrap().prefix, "/agent");
        assert_eq!(find_route(&routes, Scope::Local, "POST", "/agent/claude/x").unwrap().prefix, "/agent/claude");
        assert!(find_route(&routes, Scope::Local, "POST", "/agents").is_err_and(|e| !e));
        assert!(find_route(&routes, Scope::Local, "GET", "/agent").is_err_and(|e| e));
        #[cfg(feature = "phone")]
        assert!(find_route(&routes, Scope::Lan, "GET", "/tile").is_err());
        assert!(prefix_matches("/", "/anything"));
    }

    /// The thread-less listener: connections signalled through the wait thread are served one after the
    /// other, and dropping the listener frees the port.
    #[test]
    fn listener_serves_without_accept_thread() {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        with(|s| {
            let handler: Handler = Arc::new(|r: &Request| Response::text(200, &r.query));
            s.routes.push(Arc::new(Route { scope: Scope::Local, method: "GET", prefix: "/listener-test", max_body: 0, handler }));
        });
        let l = bind(Scope::Local, port).expect("bound");
        let ask = move |n: u32| {
            let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            write!(c, "GET /listener-test?{n} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").unwrap();
            let mut s = String::new();
            c.read_to_string(&mut s).unwrap();
            s
        };
        for n in 0..3 {
            let r = ask(n);
            assert!(r.starts_with("HTTP/1.1 200") && r.ends_with(&n.to_string()), "{r}");
        }
        // Several at once: queued for the one serving thread.
        let all: Vec<_> = (10..14).map(|n| std::thread::spawn(move || (n, ask(n)))).collect();
        for h in all {
            let (n, r) = h.join().unwrap();
            assert!(r.ends_with(&n.to_string()), "{r}");
        }
        drop(l);
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok(), "port released");
        with(|s| s.routes.retain(|r| r.prefix != "/listener-test"));
    }
}
