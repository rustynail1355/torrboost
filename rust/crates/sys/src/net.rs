//! Сеть качалки: ожидание сразу многих соединений и пакеты uTP пачками. В Linux и Android —
//! epoll, recvmmsg и sendmmsg, в Windows — WSAPoll и обычный приём.

pub use socket2::Socket;
use socket2::{Domain, Protocol, Type};
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::Duration;

#[cfg(unix)]
#[path = "net/unix.rs"]
mod os;
#[cfg(windows)]
#[path = "net/windows.rs"]
mod os;

pub use os::{Poll, Udp, deaf, unheard};

/// Столько пакетов забираем и отправляем за раз.
pub const BATCH: usize = 64;
/// Больше пакет uTP не бывает.
pub const PACKET: usize = 2048;

/// Что случилось с соединением. Отказ виден как `read` без `write`: чтение вернёт ошибку.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub id: u64,
    pub read: bool,
    pub write: bool,
}

/// С какого своего адреса звонить на `to`, если для пиров назначен `ours`. `None` — выбирает система: адрес не назначен
/// или он «любой». Ошибка — с назначенного туда не попасть: IPv4 и IPv6 друг друга не видят. Звонить тогда нельзя, иначе
/// система взяла бы другую сеть.
/// Назначен адрес самой машины (127.*, `::1`) — сеть этим не выбирают, только закрываются от входящих: с него звоним лишь
/// самой машине, в интернет с него не выйти. И наоборот: до 127.* Windows с адреса карты не соединяет (ошибка 10049), а
/// наружу такой звонок не выходит, поэтому его не привязываем.
pub fn source(ours: Option<IpAddr>, to: IpAddr) -> io::Result<Option<IpAddr>> {
    let Some(ours) = ours.map(|ip| ip.to_canonical()).filter(|ip| !ip.is_unspecified()) else { return Ok(None) };
    let same = ours.is_ipv4() == to.is_ipv4();
    if ours.is_loopback() || to.is_loopback() {
        return Ok((same && ours.is_loopback() && to.is_loopback()).then_some(ours));
    }
    if same { Ok(Some(ours)) } else { Err(io::ErrorKind::AddrNotAvailable.into()) }
}

fn caller(to: SocketAddr, from: Option<IpAddr>) -> io::Result<Socket> {
    let s = Socket::new(Domain::for_address(to), Type::STREAM, Some(Protocol::TCP))?;
    if let Some(ip) = from {
        s.bind(&SocketAddr::new(ip, 0).into())?;
    }
    Ok(s)
}

/// Соединение с адреса, назначенного для пиров ([`source`]); ждёт его не дольше `wait`.
pub fn connect(to: SocketAddr, ours: Option<IpAddr>, wait: Duration) -> io::Result<TcpStream> {
    let from = source(ours, to.ip())?;
    if from.is_none() {
        return TcpStream::connect_timeout(&to, wait);
    }
    let s = caller(to, from)?;
    s.connect_timeout(&to.into(), wait)?;
    Ok(s.into())
}

/// Начинает соединение и не ждёт его: готовность придёт событием `write`. `ours` — адрес, назначенный для пиров ([`source`]).
pub fn dial(to: SocketAddr, ours: Option<IpAddr>) -> io::Result<Socket> {
    let s = caller(to, source(ours, to.ip())?)?;
    s.set_nonblocking(true)?;
    match s.connect(&to.into()) {
        Err(e) if !os::in_progress(&e) => Err(e),
        _ => Ok(s),
    }
}

/// Адрес без обёртки: IPv4, который система показала внутри IPv6, снова становится IPv4.
pub fn plain(a: SocketAddr) -> SocketAddr {
    SocketAddr::new(a.ip().to_canonical(), a.port())
}

/// Адрес такого вида, какой понимает этот порт: порту IPv6 адрес IPv4 нужен в обёртке.
fn wrapped(a: SocketAddr, v6: bool) -> SocketAddr {
    match a.ip() {
        IpAddr::V4(ip) if v6 => SocketAddr::new(ip.to_ipv6_mapped().into(), a.port()),
        _ => a,
    }
}

/// Порт для пиров: приём TCP и пакеты uTP на одном номере. Номер 0 — любой свободный; `[::]` — и IPv6, и
/// IPv4. `buffer` — сколько байт пакетов просим систему держать, пока мы заняты.
pub fn peer_port(at: SocketAddr, buffer: usize) -> io::Result<(Socket, Udp)> {
    let open = |t, p, port: u16| {
        let s = Socket::new(Domain::for_address(at), t, Some(p))?;
        if at.is_ipv6() {
            s.set_only_v6(!at.ip().is_unspecified())?;
        }
        // В Windows этот флаг разрешил бы занять чужой порт.
        #[cfg(unix)]
        s.set_reuse_address(t == Type::STREAM)?;
        s.set_nonblocking(true)?;
        s.bind(&SocketAddr::new(at.ip(), port).into())?;
        io::Result::Ok(s)
    };
    let tcp = open(Type::STREAM, Protocol::TCP, at.port())?;
    let port = tcp.local_addr()?.as_socket().map_or(at.port(), |a| a.port());
    let udp = open(Type::DGRAM, Protocol::UDP, port)?;
    let _ = udp.set_recv_buffer_size(buffer);
    let _ = udp.set_send_buffer_size(1 << 20);
    tcp.listen(64)?;
    Ok((tcp, Udp::new(udp, at.is_ipv6())))
}

/// Новое входящее соединение, если оно есть.
pub fn accept(l: &Socket) -> Option<(Socket, SocketAddr)> {
    let (s, a) = l.accept().ok()?;
    s.set_nonblocking(true).ok()?;
    Some((s, plain(a.as_socket()?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, Ipv6Addr};

    const ANY: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);

    fn port(at: SocketAddr) -> (Socket, Udp) {
        peer_port(at, 1 << 20).unwrap()
    }

    /// Свои адреса, по которым можно проверить порт `[::]`; без IPv6 в системе — ничего.
    fn both() -> Vec<(SocketAddr, IpAddr)> {
        let any = SocketAddr::new(Ipv6Addr::UNSPECIFIED.into(), 0);
        if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
            crate::log!("IPv6 в системе нет, проверен только IPv4");
            return vec![(ANY, Ipv4Addr::LOCALHOST.into())];
        }
        vec![(ANY, Ipv4Addr::LOCALHOST.into()), (any, Ipv4Addr::LOCALHOST.into()), (any, Ipv6Addr::LOCALHOST.into())]
    }

    fn wait(p: &mut Poll, id: u64, f: impl Fn(&Event) -> bool) {
        let mut v = vec![];
        for _ in 0..200 {
            p.wait(&mut v, 20);
            if v.iter().any(|e| e.id == id && f(e)) {
                return;
            }
        }
        panic!("нет события {id}");
    }

    #[test]
    fn tcp_events() {
        both().into_iter().for_each(|(at, to)| talk_tcp(at, to));
    }

    fn talk_tcp(at: SocketAddr, to: IpAddr) {
        let (l, udp) = port(at);
        let port = udp.port();
        let mut p = Poll::new().unwrap();
        p.add(&l, 1, false);
        let mut a = dial(SocketAddr::new(to, port), None).unwrap();
        p.add(&a, 2, true);
        wait(&mut p, 2, |e| e.write);
        assert!(a.take_error().unwrap().is_none());
        wait(&mut p, 1, |e| e.read);
        let (mut b, from) = accept(&l).unwrap();
        assert_eq!(from.ip(), to);
        assert!(accept(&l).is_none());
        p.set(&a, 7, false);
        p.add(&b, 3, false);
        b.write_all(b"hi").unwrap();
        wait(&mut p, 7, |e| e.read);
        assert_eq!(a.read(&mut [0; 8]).unwrap(), 2);
        assert_eq!(a.read(&mut [0; 8]).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        p.del(&a);
        drop(a);
        wait(&mut p, 3, |e| e.read);
        assert_eq!(b.read(&mut [0; 8]).unwrap_or(0), 0);
    }

    #[test]
    fn where_calls_come_from() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        // Назначенный адрес, кому звоним, с какого; «нельзя» — не звоним.
        for (ours, to, from) in [
            ("", "9.9.9.9", ""),
            ("0.0.0.0", "9.9.9.9", ""),
            ("0.0.0.0", "2001:db8::9", ""),
            ("::", "9.9.9.9", ""),
            ("::", "2001:db8::9", ""),
            ("10.8.0.2", "9.9.9.9", "10.8.0.2"),
            ("10.8.0.2", "192.168.1.5", "10.8.0.2"),
            ("::ffff:10.8.0.2", "9.9.9.9", "10.8.0.2"),
            ("10.8.0.2", "2001:db8::9", "нельзя"),
            ("2001:db8::2", "2001:db8::9", "2001:db8::2"),
            ("2001:db8::2", "9.9.9.9", "нельзя"),
            ("127.0.0.2", "127.0.0.1", "127.0.0.2"),
            ("127.0.0.2", "9.9.9.9", ""),
            ("127.0.0.2", "2001:db8::9", ""),
            ("127.0.0.2", "::1", ""),
            ("::1", "9.9.9.9", ""),
            ("10.8.0.2", "127.0.0.1", ""),
            ("2001:db8::2", "127.0.0.1", ""),
        ] {
            let got = source((!ours.is_empty()).then(|| ip(ours)), ip(to));
            let got = got.map_or("нельзя".into(), |ip| ip.map(|ip| ip.to_string()).unwrap_or_default());
            assert_eq!(got, from, "{ours} -> {to}");
        }
    }

    #[test]
    fn refused_connection() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let Ok(a) = dial(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port), None) else { return };
        let mut p = Poll::new().unwrap();
        p.add(&a, 5, true);
        wait(&mut p, 5, |_| true);
        assert!(a.take_error().unwrap().is_some());
    }

    #[test]
    fn udp_batches() {
        both().into_iter().for_each(|(at, to)| send_batches(at, to));
    }

    fn send_batches(at: SocketAddr, ip: IpAddr) {
        let ((_t, mut a), (_u, mut b)) = (port(at), port(at));
        let to = SocketAddr::new(ip, b.port());
        let (mut buf, mut list) = (vec![], vec![]);
        for i in 0..100u8 {
            let at = buf.len();
            buf.resize(at + 20 + i as usize, i);
            list.push((at, buf.len(), to));
        }
        a.send(&buf, &list);
        let mut got = 0u8;
        for _ in 0..200 {
            let n = b.recv();
            for i in 0..n {
                let (from, p) = b.packet(i);
                assert_eq!(from, SocketAddr::new(ip, a.port()));
                assert_eq!((p.len(), p[0]), (20 + got as usize, got));
                got += 1;
            }
            if got == 100 {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("дошло {got} из 100");
    }

    #[test]
    fn busy_port_is_an_error() {
        let (_l, u) = port(ANY);
        assert!(peer_port(SocketAddr::new(ANY.ip(), u.port()), 1 << 20).is_err());
    }
}
