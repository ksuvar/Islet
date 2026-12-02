//! The game classifier plugged into `fullscreen::set_game_classifier` (runs on the UI thread whenever the
//! island recomputes its modes). A fullscreen foreground window is a game when:
//! - the built-in list says so (known exes, engine window classes), or
//! - Windows itself lists it as a game (Game Bar's `GameConfigStore`, the same list Game Mode uses), or
//! - "every fullscreen app" is on, or
//! - an ETW probe sees its process present frames like a game (>= 20 fps over ~2 s), browsers and media
//!   players excepted. The probe runs once per process, then the verdict is cached.
//!
//! Only the process id and image name are used; the game is never opened beyond PROCESS_QUERY_LIMITED_INFORMATION
//! (done by `fullscreen::foreground`).

use super::etw;
use crate::app::{self, UiMsg};
use crate::island::fullscreen::{self, Foreground};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use windows::core::*;

/// Fullscreen apps that present every frame but are not games.
const NOT_GAMES: &[&str] = &[
    "chrome.exe", "msedge.exe", "firefox.exe", "opera.exe", "brave.exe", "vivaldi.exe", "arc.exe", "iexplore.exe",
    "applicationframehost.exe", "explorer.exe", "vlc.exe", "mpc-hc64.exe", "mpc-hc.exe", "mpc-be64.exe", "mpv.exe",
    "potplayermini64.exe", "potplayermini.exe", "wmplayer.exe", "microsoft.media.player.exe", "video.ui.exe", "kodi.exe",
    "plex.exe", "powerpnt.exe", "spotify.exe", "discord.exe", "ms-teams.exe", "teams.exe", "zoom.exe", "obs64.exe",
    "mstsc.exe", "msrdc.exe", "vmconnect.exe", "vmware.exe", "virtualboxvm.exe", "steamwebhelper.exe",
];

/// Probe length and the frame rate that counts as a game.
const PROBE_MS: u32 = 2500;
const GAME_FPS: f32 = 20.0;

thread_local! {
    static EVERY_FULLSCREEN: Cell<bool> = const { Cell::new(false) };
    /// pid -> verdict of a finished probe.
    static VERDICT: RefCell<HashMap<u32, bool>> = RefCell::new(HashMap::new());
    /// (pid, exe) being probed and its timer id.
    static PROBING: RefCell<Option<(u32, usize)>> = const { RefCell::new(None) };
    /// Windows' game list (lower-case full paths) and when it was read.
    static KNOWN: RefCell<Option<(Instant, HashSet<String>)>> = const { RefCell::new(None) };
}

/// "Every fullscreen app" counts as a game (the strip shows over all of them). Returns true if it changed.
pub fn set_every_fullscreen(on: bool) -> bool {
    EVERY_FULLSCREEN.replace(on) != on
}

pub fn install() {
    fullscreen::set_game_classifier(is_game);
}

fn is_game(fg: &Foreground) -> bool {
    if fullscreen::default_is_game(fg) {
        return true;
    }
    // Only a window that covers its monitor can be a fullscreen game; everything else is answered cheaply.
    if !covers_its_monitor(fg) {
        return false;
    }
    if EVERY_FULLSCREEN.get() || windows_lists(&fg.path) {
        return true;
    }
    if NOT_GAMES.contains(&fg.exe.as_str()) || fg.pid == 0 {
        return false;
    }
    if let Some(v) = VERDICT.with_borrow(|m| m.get(&fg.pid).copied()) {
        return v;
    }
    probe(fg.pid);
    false
}

fn covers_its_monitor(fg: &Foreground) -> bool {
    if fg.hwnd.is_invalid() {
        return false;
    }
    let mon = unsafe { MonitorFromWindow(fg.hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() && fullscreen::covers(fg, mon, mi.rcMonitor)
}

/// Starts a probe of `pid` unless one runs; the timer callback decides and re-runs the island's mode check.
fn probe(pid: u32) {
    if PROBING.with_borrow(|p| p.is_some()) || etw::state() == etw::State::Denied {
        return;
    }
    if etw::want(etw::FOR_PROBE, true) == etw::State::Denied {
        etw::want(etw::FOR_PROBE, false);
        return;
    }
    // A thread timer: its callback runs on this (UI) thread from DispatchMessage.
    let id = unsafe { SetTimer(None, 0, PROBE_MS, Some(probe_done)) };
    PROBING.set(Some((pid, id)));
}

unsafe extern "system" fn probe_done(_: HWND, _: u32, id: usize, _: u32) {
    unsafe {
        let _ = KillTimer(None, id);
    }
    let Some((pid, _)) = PROBING.take() else { return };
    let fps = etw::fps(pid);
    let game = fps.is_some_and(|f| f >= GAME_FPS);
    VERDICT.with_borrow_mut(|m| {
        if m.len() > 256 {
            m.clear();
        }
        m.insert(pid, game);
    });
    etw::want(etw::FOR_PROBE, false);
    crate::log_info!("gaming: probe pid {pid}: {fps:?} fps, game={game}");
    if game {
        app::post(UiMsg::Shell);
    }
}

/// Windows' own list of games (HKCU\System\GameConfigStore\Children\*\MatchedExeFullPath), re-read after 5 min.
fn windows_lists(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let path = path.to_lowercase();
    KNOWN.with_borrow_mut(|k| {
        if k.as_ref().is_none_or(|(t, _)| t.elapsed() > Duration::from_secs(300)) {
            *k = Some((Instant::now(), read_game_store()));
        }
        k.as_ref().is_some_and(|(_, set)| set.contains(&path))
    })
}

fn read_game_store() -> HashSet<String> {
    let mut out = HashSet::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, w!("System\\GameConfigStore\\Children"), None, KEY_READ, &mut key).is_err() {
            return out;
        }
        for i in 0.. {
            let mut name = [0u16; 256];
            let mut n = name.len() as u32;
            if RegEnumKeyExW(key, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() || i > 4096 {
                break;
            }
            let sub = HSTRING::from_wide(&name[..n as usize]);
            let mut buf = [0u16; 520];
            let mut size = (buf.len() * 2) as u32;
            let r = RegGetValueW(key, &sub, w!("MatchedExeFullPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size));
            if r.is_ok() {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out.insert(String::from_utf16_lossy(&buf[..len]).to_lowercase());
            }
        }
        let _ = RegCloseKey(key);
    }
    out
}
