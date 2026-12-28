use super::Card;
use std::ffi::CStr;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub fn cards() -> io::Result<Vec<Card>> {
    let mut list = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let need = (libc::IFF_UP | libc::IFF_MULTICAST) as libc::c_uint;
    let mut out: Vec<Card> = vec![];
    let mut at = list;
    // Одна запись — один адрес карты.
    while let Some(i) = unsafe { at.as_ref() } {
        at = i.ifa_next;
        if i.ifa_flags & need != need || i.ifa_flags & libc::IFF_LOOPBACK as libc::c_uint != 0 {
            continue;
        }
        let Some(ip) = address(i.ifa_addr) else { continue };
        let bits = match address(i.ifa_netmask) {
            Some(IpAddr::V4(m)) => u32::from(m).leading_ones() as u8,
            Some(IpAddr::V6(m)) => u128::from(m).leading_ones() as u8,
            None => {
                if ip.is_ipv4() {
                    32
                } else {
                    128
                }
            }
        };
        let index = unsafe { libc::if_nametoindex(i.ifa_name) };
        // По номеру, а не по имени: eth0:1 — это второй адрес той же eth0.
        match out.iter_mut().find(|c| c.index == index) {
            _ if index == 0 => {} // карту только что вынули
            Some(c) => c.addrs.push((ip, bits)),
            None => {
                let name = unsafe { CStr::from_ptr(i.ifa_name) }.to_string_lossy().into_owned();
                out.push(Card { name, index, addrs: vec![(ip, bits)] });
            }
        }
    }
    unsafe { libc::freeifaddrs(list) };
    Ok(out)
}

fn address(a: *const libc::sockaddr) -> Option<IpAddr> {
    match unsafe { a.as_ref() }?.sa_family as i32 {
        libc::AF_INET => {
            let a = unsafe { std::ptr::read_unaligned(a as *const libc::sockaddr_in) };
            Some(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)).into())
        }
        libc::AF_INET6 => {
            let a = unsafe { std::ptr::read_unaligned(a as *const libc::sockaddr_in6) };
            Some(Ipv6Addr::from(a.sin6_addr.s6_addr).into())
        }
        _ => None,
    }
}

pub fn host_name() -> Option<String> {
    let mut b = [0u8; 256];
    if unsafe { libc::gethostname(b.as_mut_ptr() as _, b.len() - 1) } != 0 {
        return None;
    }
    Some(CStr::from_bytes_until_nul(&b).ok()?.to_string_lossy().into_owned())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn only_this_card(s: &socket2::Socket) {
    use std::os::fd::AsRawFd;
    let off: libc::c_int = 0;
    // Не вышло — лишние пакеты отсеет разбор.
    unsafe { libc::setsockopt(s.as_raw_fd(), libc::IPPROTO_IP, libc::IP_MULTICAST_ALL, &off as *const _ as _, size_of_val(&off) as _) };
}

/// На адресе самой группы: тогда пакеты, посланные лично соседям по порту, остаются им.
pub fn group_place(to: SocketAddr) -> SocketAddr {
    to
}
