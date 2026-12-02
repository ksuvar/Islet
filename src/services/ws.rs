//! Minimal WebSocket client (RFC 6455) over a plain `std::net::TcpStream`, for OBS (localhost) and Twitch
//! chat (`ws://irc-ws.chat.twitch.tv:80`). Text messages only; pings are answered, fragments joined.
//! shortcut: no TLS (wss://) and no Sec-WebSocket-Accept check; add both if a non-local secure server is needed.
//!
//! [`Worker`] runs one connection on its own thread (created on demand, gone when dropped) and lets the UI
//! thread write to the live socket and stop it at any time (the socket is shut down, so blocking reads end).

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() { B64[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for b in s.bytes() {
        acc = acc << 6 | B64.iter().position(|&x| x == b)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Not cryptographic: WebSocket keys and masks only need to differ between connections and frames.
fn random() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::SystemTime::now())
}

pub const TEXT: u8 = 1;
const CLOSE: u8 = 8;
const PING: u8 = 9;
const PONG: u8 = 10;

/// One client frame (FIN set, masked with `mask`).
pub fn frame(op: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut f = vec![0x80 | op];
    match payload.len() {
        n if n < 126 => f.push(0x80 | n as u8),
        n if n <= 0xffff => {
            f.push(0x80 | 126);
            f.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            f.push(0x80 | 127);
            f.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    f
}

/// A complete frame at the start of `buf`: (fin, opcode, unmasked payload, bytes used). None = need more.
pub fn parse(buf: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    let (&b0, &b1) = (buf.first()?, buf.get(1)?);
    let (mut at, mut len) = (2, (b1 & 0x7f) as u64);
    if len == 126 {
        len = u16::from_be_bytes(buf.get(2..4)?.try_into().ok()?) as u64;
        at = 4;
    } else if len == 127 {
        len = u64::from_be_bytes(buf.get(2..10)?.try_into().ok()?);
        at = 10;
    }
    let mask: Option<[u8; 4]> = if b1 & 0x80 != 0 {
        at += 4;
        Some(buf.get(at - 4..at)?.try_into().ok()?)
    } else {
        None
    };
    let end = at.checked_add(usize::try_from(len).ok()?)?;
    let mut p = buf.get(at..end)?.to_vec();
    if let Some(m) = mask {
        p.iter_mut().enumerate().for_each(|(i, b)| *b ^= m[i % 4]);
    }
    Some((b0 & 0x80 != 0, b0 & 0x0f, p, end))
}

/// Largest message we accept (OBS scene lists, chat bursts are far smaller).
const MAX: usize = 16 << 20;

pub struct Conn {
    pub s: TcpStream,
    /// Held for every write, here and in [`Worker::send`] (UI thread), so frames never interleave.
    w: Arc<Mutex<()>>,
    buf: Vec<u8>,
    /// Close code sent by the server, once it closed.
    pub closed: Option<u16>,
}

impl Conn {
    /// TCP connect + HTTP upgrade. `protocol` = Sec-WebSocket-Protocol, if the server wants one.
    pub fn connect(host: &str, port: u16, path: &str, protocol: Option<&str>) -> io::Result<Conn> {
        let addr = (host, port).to_socket_addrs()?.next().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))?;
        let mut s = TcpStream::connect_timeout(&addr, Duration::from_secs(3))?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(Duration::from_secs(10)))?;
        // A peer that stops reading must not block a writer (the UI thread, for Worker::send) for long.
        s.set_write_timeout(Some(Duration::from_secs(2)))?;
        let key = b64(&random().to_le_bytes().repeat(2));
        let proto = protocol.map(|p| format!("Sec-WebSocket-Protocol: {p}\r\n")).unwrap_or_default();
        let req = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{proto}\r\n");
        s.write_all(req.as_bytes())?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        let head = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = s.read(&mut chunk)?;
            if n == 0 || buf.len() > 16384 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "no upgrade response"));
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        if !buf.starts_with(b"HTTP/1.1 101") {
            return Err(io::Error::new(io::ErrorKind::InvalidData, String::from_utf8_lossy(&buf[..head.min(40)]).into_owned()));
        }
        buf.drain(..head);
        s.set_read_timeout(None)?;
        Ok(Conn { s, w: Arc::default(), buf, closed: None })
    }

    pub fn send(&mut self, text: &str) -> io::Result<()> {
        send(&self.s, &self.w, text)
    }

    fn write(&self, f: &[u8]) -> io::Result<()> {
        let _g = self.w.lock().unwrap_or_else(|e| e.into_inner());
        (&self.s).write_all(f)
    }

    /// Next text message. Answers pings; a close (or EOF) ends with an error and sets `closed`.
    pub fn next(&mut self) -> io::Result<String> {
        let mut msg: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            while let Some((fin, op, p, used)) = parse(&self.buf) {
                self.buf.drain(..used);
                match op {
                    PING => self.write(&frame(PONG, &p, random().to_le_bytes()[..4].try_into().unwrap_or_default()))?,
                    PONG => {}
                    CLOSE => {
                        self.closed = Some(p.get(..2).map_or(1005, |c| u16::from_be_bytes([c[0], c[1]])));
                        let _ = self.write(&frame(CLOSE, &p[..p.len().min(2)], [0; 4]));
                        return Err(io::Error::new(io::ErrorKind::ConnectionAborted, format!("closed ({})", self.closed.unwrap_or(0))));
                    }
                    _ => {
                        msg.extend_from_slice(&p);
                        if fin {
                            return Ok(String::from_utf8_lossy(&msg).into_owned());
                        }
                    }
                }
            }
            let n = self.s.read(&mut chunk)?;
            if n == 0 {
                self.closed.get_or_insert(1006);
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.buf.extend_from_slice(&chunk[..n]);
            if self.buf.len() + msg.len() > MAX {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
            }
        }
    }
}

fn send(mut s: &TcpStream, w: &Mutex<()>, text: &str) -> io::Result<()> {
    let mask = random().to_le_bytes();
    let f = frame(TEXT, text.as_bytes(), [mask[0], mask[1], mask[2], mask[3]]);
    let _g = w.lock().unwrap_or_else(|e| e.into_inner());
    s.write_all(&f)
}

/// The live socket (a clone) and its write lock.
type Slot = Arc<Mutex<Option<(TcpStream, Arc<Mutex<()>>)>>>;

fn lock(s: &Slot) -> std::sync::MutexGuard<'_, Option<(TcpStream, Arc<Mutex<()>>)>> {
    s.lock().unwrap_or_else(|e| e.into_inner())
}

/// UI-side handle of a connection thread. Dropping it stops the thread (it is not joined).
pub struct Worker {
    stop: Arc<AtomicBool>,
    wake: mpsc::Sender<()>,
    sock: Slot,
}

/// What the connection thread holds.
pub struct Link {
    stop: Arc<AtomicBool>,
    wake: mpsc::Receiver<()>,
    sock: Slot,
}

impl Link {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    /// Waits `d` unless stopped first; true = keep going.
    pub fn sleep(&self, d: Duration) -> bool {
        let _ = self.wake.recv_timeout(d);
        !self.stopped()
    }

    /// Makes `c`'s socket writable from the UI thread ([`Worker::send`]); `None` when it closed.
    pub fn publish(&self, c: Option<&Conn>) {
        let mut g = lock(&self.sock);
        *g = c.and_then(|c| Some((c.s.try_clone().ok()?, c.w.clone())));
        if self.stopped()
            && let Some((s, _)) = g.as_ref()
        {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
}

impl Worker {
    pub fn spawn(name: &str, f: impl FnOnce(Link) + Send + 'static) -> Option<Worker> {
        let (tx, rx) = mpsc::channel();
        let (stop, sock) = (Arc::new(AtomicBool::new(false)), Slot::default());
        let link = Link { stop: stop.clone(), wake: rx, sock: sock.clone() };
        match std::thread::Builder::new().name(name.into()).spawn(move || f(link)) {
            Ok(_) => Some(Worker { stop, wake: tx, sock }),
            Err(e) => {
                crate::log_warn!("{name}: thread not started: {e}");
                None
            }
        }
    }

    /// Sends a text message on the live connection; false when there is none.
    pub fn send(&self, text: &str) -> bool {
        lock(&self.sock).as_ref().is_some_and(|(s, w)| send(s, w, text).is_ok())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some((s, _)) = lock(&self.sock).take() {
            let _ = s.shutdown(Shutdown::Both);
        }
        let _ = self.wake.send(());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foo"), "Zm9v");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
        for n in 0..40u8 {
            let v: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37).wrapping_add(n)).collect();
            assert_eq!(b64_decode(&b64(&v)).unwrap(), v);
        }
        assert!(b64_decode("a*b").is_none());
    }

    #[test]
    fn frames_roundtrip_all_lengths() {
        for n in [0usize, 1, 125, 126, 127, 65535, 65536, 70000] {
            let p: Vec<u8> = (0..n).map(|i| i as u8).collect();
            let f = frame(TEXT, &p, [1, 2, 3, 4]);
            assert_eq!(f[0], 0x81);
            assert!(f[1] & 0x80 != 0, "client frames are masked");
            let (fin, op, back, used) = parse(&f).unwrap();
            assert!(fin);
            assert_eq!((op, used), (TEXT, f.len()));
            assert_eq!(back, p);
            assert!(parse(&f[..f.len() - 1]).is_none() || n == 0, "partial frame waits for more");
        }
    }

    #[test]
    fn parses_server_frames() {
        // RFC 6455 5.7: unmasked "Hello", masked "Hello", fragmented "Hel"+"lo", ping, 256-byte binary.
        assert_eq!(parse(&[0x81, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]).unwrap(), (true, 1, b"Hello".to_vec(), 7));
        assert_eq!(parse(&[0x81, 0x85, 0x37, 0xfa, 0x21, 0x3d, 0x7f, 0x9f, 0x4d, 0x51, 0x58]).unwrap().2, b"Hello");
        assert_eq!(parse(&[0x01, 0x03, 0x48, 0x65, 0x6c]).unwrap(), (false, 1, b"Hel".to_vec(), 5));
        assert_eq!(parse(&[0x80, 0x02, 0x6c, 0x6f]).unwrap(), (true, 0, b"lo".to_vec(), 4));
        assert_eq!(parse(&[0x89, 0x05, 0x48, 0x65, 0x6c, 0x6c, 0x6f]).unwrap().1, PING);
        let mut big = vec![0x82, 0x7e, 0x01, 0x00];
        big.extend(std::iter::repeat_n(7u8, 256));
        assert_eq!(parse(&big).unwrap().3, 260);
        assert!(parse(&[0x81]).is_none());
        assert!(parse(&[0x81, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_none(), "absurd length never overflows");
    }

    /// Test servers: reads an HTTP request head byte by byte (nothing of the frames after it).
    pub fn read_head(c: &mut TcpStream) -> String {
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n") {
            let mut b = [0u8; 1];
            c.read_exact(&mut b).unwrap();
            req.push(b[0]);
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    #[test]
    fn conn_joins_fragments_and_answers_ping() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let req = read_head(&mut c);
            assert!(req.contains("Sec-WebSocket-Protocol: test.json"));
            c.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n").unwrap();
            c.write_all(&[0x01, 0x03, b'H', b'e', b'l', 0x89, 0x01, b'p', 0x80, 0x02, b'l', b'o']).unwrap();
            let mut pong = [0u8; 7];
            c.read_exact(&mut pong).unwrap();
            let (_, op, p, _) = parse(&pong).unwrap();
            assert_eq!((op, p.as_slice()), (PONG, &b"p"[..]));
            let mut hi = [0u8; 8];
            c.read_exact(&mut hi).unwrap();
            assert_eq!(parse(&hi).unwrap().2, b"hi");
            c.write_all(&[0x88, 0x02, 0x0f, 0xa1]).unwrap(); // close 4001
        });
        let mut ws = Conn::connect("127.0.0.1", port, "/", Some("test.json")).unwrap();
        assert_eq!(ws.next().unwrap(), "Hello");
        ws.send("hi").unwrap();
        assert!(ws.next().is_err());
        assert_eq!(ws.closed, Some(4001));
        server.join().unwrap();
    }
}
