//! Islet <-> islet_styler.dll protocol. This file is compiled into BOTH crates (the app includes it with
//! `#[path]`), so the two sides can never disagree; each side uses half of it.
//!
//! Islet creates an unnamed section of `SIZE` bytes and an auto-reset event, and duplicates them plus a
//! SYNCHRONIZE handle to its own process into the shell host. The three handle values travel in the XAML
//! Diagnostics initialization string (`init_string`). No names, pipes or files: an AppContainer shell host
//! needs no extra access, and nothing outlives the two processes.
//!
//! The section holds two one-way slots, each a seqlock (one writer per slot):
//! `CONFIG` Islet -> styler (JSON, see the styler's `rules::parse_config`; the event is set after a write),
//! `REPORT` styler -> Islet (JSON: matched rule ids, errors), read by Islet when it detaches.

#![allow(dead_code)] // each crate uses half of the protocol

use std::sync::atomic::{AtomicU32, Ordering, fence};

/// The styler's COM class (the XAML Diagnostics "TAP" object implementing IObjectWithSite).
pub const CLSID: u128 = 0x6f1c8a52_3d2e_4b7a_9c41_2b8e5d7f0a13;

pub const SIZE: usize = 64 * 1024;
pub const CONFIG: usize = 0;
pub const REPORT: usize = 1;
const HEADER: usize = 64;
const REPORT_CAP: usize = 8 * 1024;
/// (offset, capacity) per slot.
const SLOTS: [(usize, usize); 2] = [(HEADER, SIZE - HEADER - REPORT_CAP), (SIZE - REPORT_CAP, REPORT_CAP)];

#[repr(C)]
struct Header {
    seq: [AtomicU32; 2],
    len: [AtomicU32; 2],
}

/// Publishes `data` in `slot`. Returns false when it does not fit.
///
/// # Safety
/// `base` points to a zero-initialised or protocol-formatted mapping of `SIZE` bytes, and this side is
/// the only writer of `slot`.
pub unsafe fn write(base: *mut u8, slot: usize, data: &[u8]) -> bool {
    let (off, cap) = SLOTS[slot];
    if data.len() > cap {
        return false;
    }
    let h = unsafe { &*(base as *const Header) };
    let s = h.seq[slot].load(Ordering::Relaxed);
    h.seq[slot].store(s.wrapping_add(1) | 1, Ordering::Relaxed); // odd: write in progress
    fence(Ordering::Release);
    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), base.add(off), data.len()) };
    h.len[slot].store(data.len() as u32, Ordering::Relaxed);
    h.seq[slot].store((s | 1).wrapping_add(1), Ordering::Release); // even again
    true
}

/// Reads `slot`: `(sequence, bytes)`, or None when nothing was written yet or the writer kept it busy.
/// A changed sequence means new content.
///
/// # Safety
/// As for `write`.
pub unsafe fn read(base: *const u8, slot: usize) -> Option<(u32, Vec<u8>)> {
    let (off, cap) = SLOTS[slot];
    let h = unsafe { &*(base as *const Header) };
    for _ in 0..1000 {
        let s1 = h.seq[slot].load(Ordering::Acquire);
        if s1 == 0 {
            return None;
        }
        if s1 & 1 == 1 {
            std::thread::yield_now();
            continue;
        }
        let len = (h.len[slot].load(Ordering::Relaxed) as usize).min(cap);
        let mut out = vec![0u8; len];
        unsafe { std::ptr::copy_nonoverlapping(base.add(off), out.as_mut_ptr(), len) };
        fence(Ordering::Acquire);
        if h.seq[slot].load(Ordering::Relaxed) == s1 {
            return Some((s1, out));
        }
    }
    None
}

/// Handle values (in the shell host) of Islet's process, the section and the event.
pub fn init_string(process: usize, section: usize, event: usize) -> String {
    format!("islet1 {process:x} {section:x} {event:x}")
}

pub fn parse_init(s: &str) -> Option<[usize; 3]> {
    let mut it = s.split(' ');
    if it.next()? != "islet1" {
        return None;
    }
    let mut out = [0usize; 3];
    for v in &mut out {
        *v = usize::from_str_radix(it.next()?, 16).ok().filter(|&h| h != 0)?;
    }
    it.next().is_none().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf() -> Vec<u64> {
        vec![0u64; SIZE / 8] // 8-byte aligned like a real mapping
    }

    #[test]
    fn roundtrip_and_sequence() {
        let mut b = buf();
        let p = b.as_mut_ptr() as *mut u8;
        unsafe {
            assert!(read(p, CONFIG).is_none());
            assert!(write(p, CONFIG, b"{\"a\":1}"));
            let (s1, d) = read(p, CONFIG).unwrap();
            assert_eq!(d, b"{\"a\":1}");
            assert!(read(p, REPORT).is_none(), "slots are independent");
            assert!(write(p, CONFIG, b"{}"));
            let (s2, d) = read(p, CONFIG).unwrap();
            assert_eq!(d, b"{}");
            assert_ne!(s1, s2);
            assert_eq!(s2 & 1, 0);
            assert!(write(p, REPORT, b"r"));
            assert_eq!(read(p, REPORT).unwrap().1, b"r");
            assert_eq!(read(p, CONFIG).unwrap().1, b"{}", "report write leaves config alone");
        }
    }

    #[test]
    fn too_big_and_busy() {
        let mut b = buf();
        let p = b.as_mut_ptr() as *mut u8;
        unsafe {
            assert!(!write(p, REPORT, &vec![b'x'; REPORT_CAP + 1]));
            assert!(read(p, REPORT).is_none());
            assert!(write(p, CONFIG, b"ok"));
            (*(p as *const Header)).seq[CONFIG].store(5, Ordering::Relaxed); // writer died mid-write
            assert!(read(p, CONFIG).is_none());
        }
    }

    #[test]
    fn init_string_parses() {
        let s = init_string(0x1a4, 0x2b0, 0x3c);
        assert_eq!(parse_init(&s), Some([0x1a4, 0x2b0, 0x3c]));
        assert_eq!(parse_init("islet1 1 2"), None);
        assert_eq!(parse_init("islet1 1 2 3 4"), None);
        assert_eq!(parse_init("islet1 1 0 3"), None);
        assert_eq!(parse_init("other 1 2 3"), None);
        assert_eq!(parse_init(""), None);
    }
}
