//! Which local addresses the phone server answers on: only those of adapters whose Windows network profile
//! is Private (or a domain network), so the server is unreachable on public Wi-Fi even though the socket
//! listens on all interfaces. The peer must also be a private / link-local address.
//! The adapter list is read from the Network List Manager + `GetAdaptersAddresses`, cached for 30 s.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A local address on a private-profile network.
#[derive(Clone, Debug)]
pub struct LanAddr {
    pub ip: IpAddr,
    /// The adapter has a default gateway (the network a phone is most likely on).
    pub gateway: bool,
}

static CACHE: Mutex<Option<(Instant, Vec<LanAddr>)>> = Mutex::new(None);
const TTL: Duration = Duration::from_secs(30);

/// Private-profile local addresses (cached).
pub fn private_addrs() -> Vec<LanAddr> {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, v)) = g.as_ref()
        && t.elapsed() < TTL
    {
        return v.clone();
    }
    let v = read_private_addrs();
    *g = Some((Instant::now(), v.clone()));
    v
}

/// Forget the cache (network changed, server restarted).
pub fn refresh() {
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// The address to put in the QR: IPv4 on a private network, preferring one with a gateway.
pub fn qr_addr() -> Option<Ipv4Addr> {
    let v = private_addrs();
    let v4 = |gw: bool| v.iter().filter(|a| a.gateway == gw).find_map(|a| if let IpAddr::V4(ip) = a.ip { Some(ip) } else { None });
    v4(true).or_else(|| v4(false))
}

/// May `peer` talk to us on our local address `local`?
pub fn allowed(local: IpAddr, peer: IpAddr) -> bool {
    let local = canon(local);
    let peer = canon(peer);
    if local.is_loopback() {
        return peer.is_loopback();
    }
    private_peer(peer) && private_addrs().iter().any(|a| canon(a.ip) == local)
}

fn canon(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// RFC 1918, link-local, unique-local IPv6, loopback.
pub fn private_peer(ip: IpAddr) -> bool {
    match canon(ip) {
        IpAddr::V4(a) => a.is_private() || a.is_link_local() || a.is_loopback(),
        IpAddr::V6(a) => a.is_loopback() || (a.segments()[0] & 0xfe00) == 0xfc00 || (a.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Reads NLM categories per adapter and the adapters' unicast addresses.
fn read_private_addrs() -> Vec<LanAddr> {
    use windows::Win32::Networking::NetworkListManager::*;
    use windows::Win32::System::Com::*;
    let mut private = Vec::new();
    unsafe {
        let init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let r: windows::core::Result<()> = (|| {
            let nlm: INetworkListManager = CoCreateInstance(&NetworkListManager, None, CLSCTX_ALL)?;
            let conns = nlm.GetNetworkConnections()?;
            loop {
                let mut one = [None];
                let mut n = 0;
                if conns.Next(&mut one, Some(&mut n)).is_err() || n == 0 {
                    break;
                }
                let Some(c) = one[0].take() else { break };
                let cat = c.GetNetwork().and_then(|n| n.GetCategory());
                if matches!(cat, Ok(NLM_NETWORK_CATEGORY_PRIVATE | NLM_NETWORK_CATEGORY_DOMAIN_AUTHENTICATED))
                    && let Ok(id) = c.GetAdapterId()
                {
                    private.push(id);
                }
            }
            Ok(())
        })();
        if let Err(e) = r {
            crate::log_warn!("phone: network list unavailable: {e}");
        }
        if init {
            CoUninitialize();
        }
    }
    adapters().into_iter().filter(|(guid, _, _)| private.contains(guid)).flat_map(|(_, ips, gw)| ips.into_iter().map(move |ip| LanAddr { ip, gateway: gw })).collect()
}

/// (adapter GUID, unicast addresses, has gateway) of every adapter that is up.
fn adapters() -> Vec<(windows::core::GUID, Vec<IpAddr>, bool)> {
    use windows::Win32::NetworkManagement::IpHelper::*;
    use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
    use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
    let mut out = Vec::new();
    let mut size = 16 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_INCLUDE_GATEWAYS;
    for _ in 0..3 {
        buf.resize((size as usize).div_ceil(8), 0);
        let r = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size) };
        if r == 0 {
            let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while let Some(a) = unsafe { p.as_ref() } {
                p = a.Next;
                if a.OperStatus != IfOperStatusUp {
                    continue;
                }
                let name = unsafe { a.AdapterName.to_string() }.unwrap_or_default();
                let Some(guid) = parse_guid(&name) else { continue };
                let mut ips = Vec::new();
                let mut u = a.FirstUnicastAddress;
                while let Some(ua) = unsafe { u.as_ref() } {
                    u = ua.Next;
                    let sa = ua.Address.lpSockaddr;
                    if sa.is_null() {
                        continue;
                    }
                    unsafe {
                        match (*sa).sa_family {
                            f if f == AF_INET => {
                                let s = &*(sa as *const SOCKADDR_IN);
                                ips.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(s.sin_addr.S_un.S_addr))));
                            }
                            f if f == AF_INET6 => {
                                let s = &*(sa as *const SOCKADDR_IN6);
                                ips.push(IpAddr::V6(Ipv6Addr::from(s.sin6_addr.u.Byte)));
                            }
                            _ => {}
                        }
                    }
                }
                out.push((guid, ips, !a.FirstGatewayAddress.is_null()));
            }
            break;
        }
        if r != windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW.0 {
            break;
        }
    }
    out
}

/// "{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}" -> GUID.
fn parse_guid(s: &str) -> Option<windows::core::GUID> {
    let h = s.trim_start_matches('{').trim_end_matches('}').replace('-', "");
    (h.len() == 32).then(|| u128::from_str_radix(&h, 16).ok()).flatten().map(windows::core::GUID::from_u128)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_must_be_private() {
        for ok in ["192.168.1.5", "10.0.0.2", "172.16.4.4", "169.254.1.1", "127.0.0.1", "fe80::1", "fd00::5", "::ffff:192.168.0.9"] {
            assert!(private_peer(ok.parse().unwrap()), "{ok}");
        }
        for bad in ["8.8.8.8", "172.32.0.1", "100.64.0.1", "2001:db8::1", "::ffff:1.1.1.1"] {
            assert!(!private_peer(bad.parse().unwrap()), "{bad}");
        }
        // Loopback is only reachable from loopback.
        assert!(allowed("127.0.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap()));
        assert!(!allowed("127.0.0.1".parse().unwrap(), "192.168.1.2".parse().unwrap()));
    }

    #[test]
    fn parses_adapter_guids() {
        let g = parse_guid("{4D36E972-E325-11CE-BFC1-08002BE10318}").unwrap();
        assert_eq!(g, windows::core::GUID::from_u128(0x4d36e972_e325_11ce_bfc1_08002be10318));
        assert!(parse_guid("nope").is_none());
    }
}
