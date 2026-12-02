//! Pairing and request authentication for phones.
//!
//! - A phone pairs with the 6-digit code shown (and put in the QR) on the PC. The code expires after
//!   `CODE_TTL` and is replaced after every use. A correct code only creates a *pending* request: the PC
//!   user approves or denies it in the Deck tab; nothing is reachable before that.
//! - Approval hands the phone a random 256-bit token once (polled with the request's own secret). Only the
//!   token's SHA-256 is kept (`panels.deck_phones` = "id|name|sha256"); every API request carries the token in
//!   the `x-islet-token` header and is checked against those hashes in constant time.
//! - [`Limiter`]: per address, failed tokens / codes in a sliding window block the address for a while, and
//!   pairing attempts are capped per minute.

use std::net::IpAddr;
use std::time::{Duration, Instant};
use windows::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, BCryptHash};

pub const CODE_TTL: Duration = Duration::from_secs(10 * 60);
/// A pending request the PC user has not answered is dropped after this.
pub const PENDING_TTL: Duration = Duration::from_secs(3 * 60);
pub const MAX_PENDING: usize = 4;
pub const MAX_PHONES: usize = 16;

/// Failures per address inside `WINDOW` before it is blocked for `BLOCK`.
const MAX_FAILS: usize = 8;
/// Pairing attempts per address inside `WINDOW`.
const MAX_PAIRS: usize = 5;
const WINDOW: Duration = Duration::from_secs(60);
const BLOCK: Duration = Duration::from_secs(5 * 60);

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    let st = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    // The system RNG does not fail; if it ever did, refuse to hand out predictable secrets.
    assert!(st.is_ok(), "system RNG failed");
    b
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 256-bit random secret as hex.
pub fn secret() -> String {
    hex(&random_bytes::<32>())
}

/// Short random id (device / request ids, download tickets).
pub fn short_id() -> String {
    hex(&random_bytes::<9>())
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    hex(&out)
}

/// Six digits, uniformly drawn.
pub fn pair_code() -> String {
    loop {
        let n = u32::from_le_bytes(random_bytes::<4>());
        // Rejection sampling keeps every code equally likely.
        if n < u32::MAX - u32::MAX % 1_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A phone approved on this PC.
#[derive(Clone, Debug, PartialEq)]
pub struct Phone {
    pub id: String,
    pub name: String,
    /// SHA-256 (hex) of its token.
    pub hash: String,
}

impl Phone {
    /// Parses a `panels.deck_phones` entry ("id|name|sha256").
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.splitn(3, '|');
        let (id, name, hash) = (it.next()?, it.next()?, it.next()?);
        let ok = !id.is_empty() && id.len() <= 32 && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        ok.then(|| Self { id: id.into(), name: name.into(), hash: hash.to_ascii_lowercase() })
    }

    pub fn to_setting(&self) -> String {
        format!("{}|{}|{}", self.id, self.name, self.hash)
    }
}

/// A display name a phone sent: printable, no separators, at most 40 chars.
pub fn clean_name(s: &str) -> String {
    let n: String = s.chars().filter(|c| !c.is_control() && *c != '|').take(40).collect();
    let n = n.trim();
    if n.is_empty() { "Phone".into() } else { n.into() }
}

/// The approved phone whose token this is.
pub fn find<'a>(phones: &'a [Phone], token: &str) -> Option<&'a Phone> {
    if token.len() != 64 {
        return None;
    }
    let h = sha256_hex(token.as_bytes());
    // Compare against every entry so timing does not tell which one matched.
    phones.iter().fold(None, |hit, p| if ct_eq(p.hash.as_bytes(), h.as_bytes()) { Some(p) } else { hit })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendState {
    Waiting,
    Approved,
    Denied,
}

/// A pairing request waiting for the PC user.
#[derive(Clone, Debug)]
pub struct Pending {
    pub id: String,
    pub name: String,
    pub peer: IpAddr,
    /// What the phone polls with (only it knows it).
    pub poll: String,
    /// Handed out once on approval.
    pub token: String,
    pub at: Instant,
    pub state: PendState,
}

/// The current pairing code and when it was made.
#[derive(Clone, Debug)]
pub struct Code {
    pub code: String,
    pub at: Instant,
}

impl Code {
    pub fn new(now: Instant) -> Self {
        Self { code: pair_code(), at: now }
    }
    pub fn valid(&self, now: Instant) -> bool {
        now.duration_since(self.at) < CODE_TTL
    }
}

#[derive(Default)]
pub struct Limiter {
    fails: Vec<(IpAddr, Instant)>,
    pairs: Vec<(IpAddr, Instant)>,
    blocked: Vec<(IpAddr, Instant)>,
}

impl Limiter {
    fn prune(&mut self, now: Instant) {
        self.fails.retain(|(_, t)| now.duration_since(*t) < WINDOW);
        self.pairs.retain(|(_, t)| now.duration_since(*t) < WINDOW);
        self.blocked.retain(|(_, t)| now.duration_since(*t) < BLOCK);
    }

    pub fn is_blocked(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.prune(now);
        self.blocked.iter().any(|(a, _)| *a == ip)
    }

    /// A bad token or code from `ip`.
    pub fn fail(&mut self, ip: IpAddr, now: Instant) {
        self.prune(now);
        self.fails.push((ip, now));
        if self.fails.iter().filter(|(a, _)| *a == ip).count() >= MAX_FAILS && !self.blocked.iter().any(|(a, _)| *a == ip) {
            self.blocked.push((ip, now));
            crate::log_warn!("phone: {ip} blocked for 5 minutes after repeated failures");
        }
    }

    /// Counts a pairing attempt; false when `ip` made too many recently.
    pub fn pair_attempt(&mut self, ip: IpAddr, now: Instant) -> bool {
        self.prune(now);
        if self.pairs.iter().filter(|(a, _)| *a == ip).count() >= MAX_PAIRS {
            return false;
        }
        self.pairs.push((ip, now));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_secrets() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let (a, b) = (secret(), secret());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        let c = pair_code();
        assert!(c.len() == 6 && c.bytes().all(|b| b.is_ascii_digit()));
        assert!(ct_eq(b"abc", b"abc") && !ct_eq(b"abc", b"abd") && !ct_eq(b"ab", b"abc"));
    }

    #[test]
    fn phones_roundtrip_and_tokens_match() {
        let token = secret();
        let p = Phone { id: short_id(), name: clean_name("My|Phone\n"), hash: sha256_hex(token.as_bytes()) };
        assert_eq!(p.name, "MyPhone");
        assert_eq!(Phone::parse(&p.to_setting()), Some(p.clone()));
        assert!(Phone::parse("x|y|short").is_none());
        assert!(Phone::parse(&format!("|y|{}", "a".repeat(64))).is_none());
        let phones = vec![p.clone()];
        assert_eq!(find(&phones, &token), Some(&p));
        assert!(find(&phones, &secret()).is_none());
        assert!(find(&phones, "").is_none());
        assert!(find(&phones, &p.hash).is_none(), "the stored hash is not a token");
        assert_eq!(clean_name("   "), "Phone");
    }

    #[test]
    fn limiter_blocks_and_expires() {
        let ip: IpAddr = "192.168.1.20".parse().unwrap();
        let other: IpAddr = "192.168.1.21".parse().unwrap();
        let t = Instant::now();
        let mut l = Limiter::default();
        for _ in 0..MAX_FAILS - 1 {
            l.fail(ip, t);
        }
        assert!(!l.is_blocked(ip, t));
        l.fail(ip, t);
        assert!(l.is_blocked(ip, t));
        assert!(!l.is_blocked(other, t));
        assert!(!l.is_blocked(ip, t + BLOCK + Duration::from_secs(1)));
        for _ in 0..MAX_PAIRS {
            assert!(l.pair_attempt(ip, t));
        }
        assert!(!l.pair_attempt(ip, t));
        assert!(l.pair_attempt(other, t));
        assert!(l.pair_attempt(ip, t + WINDOW + Duration::from_secs(1)));
    }

    #[test]
    fn codes_expire() {
        let t = Instant::now();
        let c = Code::new(t);
        assert!(c.valid(t));
        assert!(!c.valid(t + CODE_TTL));
    }
}
