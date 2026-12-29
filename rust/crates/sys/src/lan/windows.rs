use super::Card;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use windows_sys::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, ERROR_NO_DATA};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_DNS_SERVER, GAA_FLAG_SKIP_MULTICAST, GetAdaptersAddresses,
    IF_TYPE_SOFTWARE_LOOPBACK, IP_ADAPTER_ADDRESSES_LH,
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};

pub fn cards() -> io::Result<Vec<Card>> {
    Ok(all(0, read)?.unwrap_or_default())
}

/// Роутер карты, у которой адрес `own`.
pub fn gateway(own: Ipv4Addr) -> Option<Ipv4Addr> {
    let find = |first| {
        let mut at: *const IP_ADAPTER_ADDRESSES_LH = first;
        while let Some(a) = unsafe { at.as_ref() } {
            at = a.Next;
            let (mut ours, mut u) = (false, a.FirstUnicastAddress);
            while let Some(x) = unsafe { u.as_ref() } {
                u = x.Next;
                ours |= address(x.Address.lpSockaddr) == Some(own.into());
            }
            let mut g = a.FirstGatewayAddress;
            while let Some(x) = unsafe { g.as_ref() }.filter(|_| ours) {
                g = x.Next;
                if let Some(IpAddr::V4(ip)) = address(x.Address.lpSockaddr).filter(|ip| !ip.is_unspecified()) {
                    return Some(ip);
                }
            }
        }
        None
    };
    all(GAA_FLAG_INCLUDE_GATEWAYS, find).ok()??
}

/// Спрашивает у системы список карт; `None` — карт нет.
fn all<T>(more: u32, take: impl Fn(*const IP_ADAPTER_ADDRESSES_LH) -> T) -> io::Result<Option<T>> {
    let flags = GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST | GAA_FLAG_SKIP_DNS_SERVER | more;
    // u64 — ради выравнивания. Список мог вырасти, пока мы выделяли под него место.
    let (mut buf, mut size) = (vec![0u64; 2048], 0);
    for _ in 0..4 {
        size = (buf.len() * 8) as u32;
        let first = buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH;
        match unsafe { GetAdaptersAddresses(AF_UNSPEC as u32, flags, std::ptr::null(), first, &mut size) } {
            0 => return Ok(Some(take(first))),
            ERROR_NO_DATA => return Ok(None),
            ERROR_BUFFER_OVERFLOW => buf = vec![0; size as usize / 8 + 1024],
            e => return Err(io::Error::from_raw_os_error(e as i32)),
        }
    }
    Err(io::Error::other(format!("список сетевых карт не помещается в {size} байт")))
}

fn read(first: *const IP_ADAPTER_ADDRESSES_LH) -> Vec<Card> {
    let mut out = vec![];
    let mut at = first;
    while let Some(a) = unsafe { at.as_ref() } {
        at = a.Next;
        if a.OperStatus != IfOperStatusUp || a.IfType == IF_TYPE_SOFTWARE_LOOPBACK {
            continue;
        }
        let mut addrs = vec![];
        let mut u = a.FirstUnicastAddress;
        while let Some(x) = unsafe { u.as_ref() } {
            u = x.Next;
            addrs.extend(address(x.Address.lpSockaddr).map(|ip| (ip, x.OnLinkPrefixLength)));
        }
        let index = match unsafe { a.Anonymous1.Anonymous.IfIndex } {
            0 => a.Ipv6IfIndex,
            i => i,
        };
        if !addrs.is_empty() && index > 0 {
            out.push(Card { name: text(a.FriendlyName), index, addrs });
        }
    }
    out
}

fn address(a: *const SOCKADDR) -> Option<IpAddr> {
    match unsafe { a.as_ref() }?.sa_family {
        AF_INET => {
            let a = unsafe { std::ptr::read_unaligned(a as *const SOCKADDR_IN) };
            Some(Ipv4Addr::from(u32::from_be(unsafe { a.sin_addr.S_un.S_addr })).into())
        }
        AF_INET6 => {
            let a = unsafe { std::ptr::read_unaligned(a as *const SOCKADDR_IN6) };
            Some(Ipv6Addr::from(unsafe { a.sin6_addr.u.Byte }).into())
        }
        _ => None,
    }
}

fn text(p: *const u16) -> String {
    let len = if p.is_null() { 0 } else { (0..256).take_while(|i| unsafe { *p.add(*i) } != 0).count() };
    if len == 0 { "сеть".into() } else { String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }) }
}

pub fn host_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// Windows на адрес группы не пускает.
pub fn group_place(to: SocketAddr) -> SocketAddr {
    let any: IpAddr = if to.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    SocketAddr::new(any, to.port())
}
