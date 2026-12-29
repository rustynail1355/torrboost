//! Домашняя сеть: сетевые карты этой машины, её имя и рассылка «всем, кто слушает».

use socket2::{Domain, InterfaceIndexOrAddress, Protocol, Socket, Type};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6, UdpSocket};

#[cfg(unix)]
#[path = "lan/unix.rs"]
mod os;
#[cfg(windows)]
#[path = "lan/windows.rs"]
mod os;

/// Работающая сетевая карта, кроме внутренней (`lo`).
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub name: String,
    pub index: u32,
    /// Адреса и длина маски.
    pub addrs: Vec<(IpAddr, u8)>,
}

impl Card {
    /// Это сосед по карте, а не кто-то дальше.
    pub fn near(&self, from: IpAddr) -> bool {
        self.addrs.iter().any(|&(ip, bits)| same_net(ip, from, bits))
    }
}

pub fn same_net(a: IpAddr, b: IpAddr, bits: u8) -> bool {
    let (a, b, len) = match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => (u32::from(a) as u128, u32::from(b) as u128, 32),
        (IpAddr::V6(a), IpAddr::V6(b)) => (u128::from(a), u128::from(b), 128),
        _ => return false,
    };
    bits > 0 && (a ^ b).checked_shr(len - u32::from(bits).min(len)).unwrap_or(0) == 0
}

/// Порт открыт только этому же компьютеру; пусто — всем.
pub fn only_here(listen: &[IpAddr]) -> bool {
    !listen.is_empty() && listen.iter().all(|ip| ip.to_canonical().is_loopback())
}

/// Сеть внутри этого компьютера: контейнеры, виртуальные машины. Телевизора там нет.
pub fn inside(name: &str) -> bool {
    let name = name.to_lowercase();
    // «vEthernet (Внешний)» в Windows с Hyper-V — настоящая сеть, остальные vEthernet внутренние.
    let windows = ["vethernet (default switch)", "vethernet (wsl", "vethernet (nat"];
    let first = ["veth", "docker", "virbr", "cni", "flannel", "vmnet"];
    // Docker зовёт свои сети br-0123456789ab, а br-lan в OpenWrt — это и есть домашняя.
    let docker = name.strip_prefix("br-").is_some_and(|x| x.len() == 12 && x.bytes().all(|b| b.is_ascii_hexdigit()));
    docker || windows.iter().any(|p| name.starts_with(p)) || !name.starts_with("vethernet") && first.iter().any(|p| name.starts_with(p))
}

/// Карты, через которые можно обратиться сразу ко всей сети.
pub fn cards() -> io::Result<Vec<Card>> {
    os::cards()
}

/// Роутер, через который ходит в интернет наш адрес `us`; «любой» — тот, что выберет система. У туннеля VPN адреса
/// роутера нет, а Android приложениям его не говорит: там берём первый адрес нашей сети, обычно это он.
pub fn gateway(us: Ipv4Addr) -> Option<Ipv4Addr> {
    let own = own(us)?;
    os::gateway(own).or_else(|| first(own))
}

/// Адрес этой машины, с которого она ходит в интернет.
pub fn own(us: Ipv4Addr) -> Option<Ipv4Addr> {
    let s = UdpSocket::bind((us, 0)).ok()?;
    s.connect((Ipv4Addr::new(1, 1, 1, 1), 9)).ok()?; // пакетов не шлёт, только выбирает дорогу
    if let IpAddr::V4(own) = s.local_addr().ok()?.ip() { Some(own) } else { None }
}

fn first(own: Ipv4Addr) -> Option<Ipv4Addr> {
    let [a, b, c, _] = own.octets();
    Some(Ipv4Addr::new(a, b, c, 1)).filter(|g| own.is_private() && *g != own)
}

/// Имя компьютера; пусто — система его не знает.
pub fn host_name() -> String {
    // Так зовут себя все телефоны на Android.
    os::host_name().filter(|n| n != "localhost").unwrap_or_default()
}

/// Соединение, которое слышит то, что шлют группе `to` через эту карту, и само шлёт туда же. Порт
/// общий: рядом могут работать avahi, браузер и другие серверы. `ttl` — через сколько роутеров пройдёт пакет.
pub fn group(to: SocketAddr, card: &Card, ttl: u32) -> io::Result<Socket> {
    let s = Socket::new(Domain::for_address(to), Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    #[cfg(unix)]
    let _ = s.set_reuse_port(true); // старые ядра этого не знают, им хватает предыдущей строки
    s.set_nonblocking(true)?;
    match to {
        SocketAddr::V4(to) => {
            let v4 = |(a, _): &(IpAddr, u8)| if let IpAddr::V4(a) = a { Some(*a) } else { None };
            let all: Vec<_> = card.addrs.iter().filter_map(v4).collect();
            // Адрес 169.254… карта берёт себе сама, когда настоящего ей не дали.
            let own = *all.iter().find(|a| !a.is_link_local()).or(all.first()).ok_or(io::ErrorKind::AddrNotAvailable)?;
            s.bind(&os::group_place(to.into()).into())?;
            // Иначе соединение слышит и группы, на которые в других сетях подписались соседи.
            #[cfg(any(target_os = "linux", target_os = "android"))]
            os::only_this_card(&s);
            s.join_multicast_v4_n(to.ip(), &InterfaceIndexOrAddress::Index(card.index))?;
            s.set_multicast_if_v4(&own)?;
            s.set_multicast_ttl_v4(ttl)?;
        }
        SocketAddr::V6(to) => {
            s.set_only_v6(true)?;
            s.bind(&os::group_place(SocketAddrV6::new(*to.ip(), to.port(), 0, card.index).into()).into())?;
            s.join_multicast_v6(to.ip(), card.index)?;
            s.set_multicast_if_v6(card.index)?;
            s.set_multicast_hops_v6(ttl)?;
        }
    }
    Ok(s)
}

/// Один пакет в `buf`, если он есть. Длиннее 9000 байт в домашней сети не бывает: такой пакет обрежет Linux и отбросит Windows.
pub fn hear(s: &Socket, buf: &mut Vec<u8>) -> io::Result<SocketAddr> {
    buf.clear();
    buf.reserve(9000);
    let (n, from) = s.recv_from(buf.spare_capacity_mut())?;
    // recv_from заполнил ровно столько.
    unsafe { buf.set_len(n) };
    from.as_socket().ok_or(io::ErrorKind::InvalidData.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_cards() {
        for c in cards().unwrap() {
            assert!(!c.name.is_empty() && c.index > 0 && !c.addrs.is_empty(), "{c:?}");
            assert!(c.addrs.iter().all(|(a, bits)| !a.is_loopback() && *bits <= if a.is_ipv4() { 32 } else { 128 }), "{c:?}");
        }
        assert!(!host_name().contains('\0'));
    }

    #[test]
    fn gateway_is_at_home() {
        assert_eq!(first([10, 2, 0, 2].into()), Some([10, 2, 0, 1].into()), "туннель VPN");
        assert_eq!((first([10, 2, 0, 1].into()), first([9, 9, 9, 9].into())), (None, None));
        if let Some(g) = gateway(Ipv4Addr::UNSPECIFIED) {
            assert!(!g.is_unspecified() && !g.is_loopback(), "{g}");
        }
    }

    /// Двое на одном порту слышат одно и то же.
    #[test]
    fn group_reaches_everyone() {
        let to: SocketAddr = "239.255.77.77:47771".parse().unwrap();
        // В контейнере без сети карт нет, проверять не на чем.
        let Some(c) = cards().unwrap().into_iter().find(|c| c.addrs.iter().any(|(a, _)| a.is_ipv4())) else { return };
        let Ok(a) = group(to, &c, 1) else { return };
        let b = group(to, &c, 1).unwrap();
        if a.send_to(b"hi", &to.into()).is_err() {
            return;
        }
        for s in [&a, &b] {
            let mut buf = vec![];
            let got = (0..100).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                hear(s, &mut buf).is_ok()
            });
            assert!(got && buf == b"hi");
        }
    }
}
