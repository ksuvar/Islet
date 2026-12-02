//! Where an agent runs: the process that opened the hook connection, its parent chain, and the first
//! ancestor with a window (terminal, editor, T3 Code...). Only the TCP table, a Toolhelp snapshot and
//! window enumeration are used: no process is opened.

use std::net::{IpAddr, SocketAddr};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::NetworkManagement::IpHelper::{GetExtendedTcpTable, TCP_TABLE_OWNER_PID_CONNECTIONS};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

const AF_INET: u32 = 2;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Host {
    /// Process owning `hwnd` (0 = not found).
    pub pid: u32,
    pub hwnd: isize,
    /// "t3" when the agent runs inside T3 Code, "" otherwise.
    pub app: &'static str,
}

/// The process on the other end of a loopback connection to us (`peer` = its address).
pub fn peer_pid(peer: SocketAddr) -> Option<u32> {
    let IpAddr::V4(ip) = peer.ip() else { return None };
    let mut size = 0u32;
    unsafe {
        let _ = GetExtendedTcpTable(None, &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS, 0);
        // The table can grow between the two calls.
        size += 64 * 24;
        let mut buf = vec![0u32; size as usize / 4 + 1];
        if GetExtendedTcpTable(Some(buf.as_mut_ptr() as *mut _), &mut size, false, AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS, 0) != 0 {
            return None;
        }
        // MIB_TCPTABLE_OWNER_PID: count, then rows of 6 u32 (state, local addr, local port, remote addr,
        // remote port, pid); addresses and ports in network byte order.
        let n = (buf[0] as usize).min((buf.len() - 1) / 6);
        let want_addr = u32::from_ne_bytes(ip.octets());
        buf[1..1 + n * 6]
            .chunks_exact(6)
            .find(|r| r[1] == want_addr && u16::from_be(r[2] as u16) == peer.port())
            .map(|r| r[5])
    }
}

/// (pid, parent pid, lower-case exe name) of every process.
fn processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            out.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..len]).to_lowercase()));
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

/// `pid` and its ancestors (at most 16, stops on loops).
pub fn ancestry(procs: &[(u32, u32, String)], pid: u32) -> Vec<(u32, &str)> {
    let mut chain: Vec<(u32, &str)> = Vec::new();
    let mut cur = pid;
    while chain.len() < 16 && cur != 0 && !chain.iter().any(|(p, _)| *p == cur) {
        let Some((_, parent, name)) = procs.iter().find(|(p, _, _)| *p == cur) else { break };
        chain.push((cur, name));
        cur = *parent;
    }
    chain
}

/// The app an agent lives in, from its process chain.
pub fn app_of(chain: &[(u32, &str)]) -> &'static str {
    if chain.iter().any(|(_, n)| n.starts_with("t3 code") || n.starts_with("t3code")) { "t3" } else { "" }
}

struct Find {
    pid: u32,
    hwnd: HWND,
}

unsafe extern "system" fn find_proc(h: HWND, lp: LPARAM) -> BOOL {
    let f = unsafe { &mut *(lp.0 as *mut Find) };
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let top = unsafe { IsWindowVisible(h).as_bool() && GetWindow(h, GW_OWNER).is_err() && GetWindowTextLengthW(h) > 0 };
    if pid == f.pid && top {
        f.hwnd = h;
        return false.into();
    }
    true.into()
}

/// A visible, unowned, titled top-level window of `pid`.
pub fn window_of(pid: u32) -> Option<HWND> {
    let mut f = Find { pid, hwnd: HWND::default() };
    unsafe {
        let _ = EnumWindows(Some(find_proc), LPARAM(&mut f as *mut Find as isize));
    }
    (!f.hwnd.is_invalid()).then_some(f.hwnd)
}

/// Where the process `pid` (a hook's sender) should be focused from: the first ancestor with a window.
pub fn host_of(pid: u32) -> Host {
    let procs = processes();
    let chain = ancestry(&procs, pid);
    let app = app_of(&chain);
    chain
        .iter()
        .find_map(|(p, _)| window_of(*p).map(|h| Host { pid: *p, hwnd: h.0 as isize, app }))
        .unwrap_or(Host { app, ..Default::default() })
}

/// Brings the session's window to the front (re-found by process if the window is gone).
pub fn focus(hwnd: isize, pid: u32) -> bool {
    unsafe {
        let mut h = HWND(hwnd as _);
        if hwnd == 0 || !IsWindow(Some(h)).as_bool() {
            match (pid != 0).then(|| window_of(pid)).flatten() {
                Some(w) => h = w,
                None => return false,
            }
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        // We just received the click, so the foreground lock lets us hand the focus over.
        SetForegroundWindow(h).as_bool()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_the_parent_chain() {
        let procs = vec![
            (40, 30, "curl.exe".to_string()),
            (30, 20, "claude.exe".to_string()),
            (20, 10, "node.exe".to_string()),
            (10, 1, "t3 code (beta).exe".to_string()),
            (7, 8, "a.exe".to_string()),
            (8, 7, "b.exe".to_string()),
        ];
        let chain = ancestry(&procs, 40);
        assert_eq!(chain.iter().map(|c| c.0).collect::<Vec<_>>(), [40, 30, 20, 10]);
        assert_eq!(app_of(&chain), "t3");
        assert_eq!(ancestry(&procs, 7).len(), 2, "loops end");
        assert_eq!(app_of(&ancestry(&procs, 30)[..1]), "");
        assert!(ancestry(&procs, 99).is_empty());
    }

    #[test]
    fn finds_the_loopback_peer() {
        // Our own test connection must map back to this process.
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (_srv, peer) = l.accept().unwrap();
        assert_eq!(peer, c.local_addr().unwrap());
        assert_eq!(peer_pid(peer), Some(std::process::id()));
        let me = processes();
        assert!(me.iter().any(|(p, _, _)| *p == std::process::id()));
    }
}
