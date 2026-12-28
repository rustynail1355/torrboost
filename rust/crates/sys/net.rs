//! Сеть качалки: ожидание сразу многих соединений и пакеты uTP пачками. В Linux и Android —
//! epoll, recvmmsg и sendmmsg, в Windows — WSAPoll и обычный приём.

pub use socket2::Socket;
use socket2::{Domain, Protocol, Type};
use std::io;
use std::net::{Ipv4Addr, SocketAddrV4};

#[cfg(unix)]
#[path = "net/unix.rs"]
mod os;
#[cfg(windows)]
#[path = "net/windows.rs"]
mod os;

pub use os::{Poll, Udp};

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

/// Начинает соединение и не ждёт его: готовность придёт событием `write`.
pub fn dial(to: SocketAddrV4) -> io::Result<Socket> {
    let s = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    s.set_nonblocking(true)?;
    match s.connect(&to.into()) {
        Err(e) if !os::in_progress(&e) => Err(e),
        _ => Ok(s),
    }
}

/// Порт для пиров: приём TCP и пакеты uTP на одном номере. Номер 0 — любой свободный.
pub fn peer_port(port: u16) -> io::Result<(Socket, Udp)> {
    let open = |t, p, port: u16| {
        let s = Socket::new(Domain::IPV4, t, Some(p))?;
        // В Windows этот флаг разрешил бы занять чужой порт.
        #[cfg(unix)]
        s.set_reuse_address(t == Type::STREAM)?;
        s.set_nonblocking(true)?;
        s.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port).into())?;
        io::Result::Ok(s)
    };
    let tcp = open(Type::STREAM, Protocol::TCP, port)?;
    let port = tcp.local_addr()?.as_socket_ipv4().map_or(port, |a| a.port());
    let udp = open(Type::DGRAM, Protocol::UDP, port)?;
    let _ = udp.set_recv_buffer_size(4 << 20);
    let _ = udp.set_send_buffer_size(1 << 20);
    tcp.listen(64)?;
    Ok((tcp, Udp::new(udp)))
}

/// Новое входящее соединение, если оно есть.
pub fn accept(l: &Socket) -> Option<(Socket, SocketAddrV4)> {
    let (s, a) = l.accept().ok()?;
    s.set_nonblocking(true).ok()?;
    Some((s, a.as_socket_ipv4()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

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
        let (l, _udp) = peer_port(0).unwrap();
        let port = l.local_addr().unwrap().as_socket_ipv4().unwrap().port();
        let mut p = Poll::new().unwrap();
        p.add(&l, 1, false);
        let mut a = dial(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).unwrap();
        p.add(&a, 2, true);
        wait(&mut p, 2, |e| e.write);
        assert!(a.take_error().unwrap().is_none());
        wait(&mut p, 1, |e| e.read);
        let (mut b, _) = accept(&l).unwrap();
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
    fn refused_connection() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let Ok(a) = dial(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)) else { return };
        let mut p = Poll::new().unwrap();
        p.add(&a, 5, true);
        wait(&mut p, 5, |_| true);
        assert!(a.take_error().unwrap().is_some());
    }

    #[test]
    fn udp_batches() {
        let ((_t, mut a), (_u, mut b)) = (peer_port(0).unwrap(), peer_port(0).unwrap());
        let to = SocketAddrV4::new(Ipv4Addr::LOCALHOST, b.port());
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
                assert_eq!(from.port(), a.port());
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
        let (l, _u) = peer_port(0).unwrap();
        assert!(peer_port(l.local_addr().unwrap().as_socket_ipv4().unwrap().port()).is_err());
    }
}
