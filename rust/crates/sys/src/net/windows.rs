use super::{BATCH, Event, PACKET, Socket, plain, wrapped};
use std::io;
use std::mem::MaybeUninit;
use std::net::{Ipv4Addr, SocketAddr};
use std::os::windows::io::AsRawSocket;
use windows_sys::Win32::Networking::WinSock::{POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM, WSAPOLLFD, WSAPoll};

pub fn in_progress(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::WouldBlock
}

/// Сколько другая сторона не подтверждает отправленное, здесь не узнать. И незачем: Windows закрывает такое соединение сама
/// примерно через 20 с.
pub fn unheard(_: &Socket) -> Option<std::time::Duration> {
    None
}

/// Для проверок, только в Linux.
#[doc(hidden)]
pub fn deaf(_: &std::net::TcpStream) -> bool {
    false
}

pub struct Poll {
    list: Vec<WSAPOLLFD>,
    id: Vec<u64>,
}

impl Poll {
    pub fn new() -> io::Result<Poll> {
        Ok(Poll { list: vec![], id: vec![] })
    }

    fn put(&mut self, s: &Socket, id: u64, write: bool) {
        let fd = s.as_raw_socket() as usize;
        let e = WSAPOLLFD { fd, events: POLLRDNORM | if write { POLLWRNORM } else { 0 }, revents: 0 };
        match self.list.iter().position(|x| x.fd == fd) {
            Some(i) => (self.list[i], self.id[i]) = (e, id),
            None => {
                self.list.push(e);
                self.id.push(id);
            }
        }
    }

    pub fn add(&mut self, s: &Socket, id: u64, write: bool) {
        self.put(s, id, write);
    }

    pub fn add_udp(&mut self, u: &Udp, id: u64) {
        self.put(&u.s, id, false);
    }

    pub fn set(&mut self, s: &Socket, id: u64, write: bool) {
        self.put(s, id, write);
    }

    pub fn del(&mut self, s: &Socket) {
        let fd = s.as_raw_socket() as usize;
        if let Some(i) = self.list.iter().position(|x| x.fd == fd) {
            self.list.swap_remove(i);
            self.id.swap_remove(i);
        }
    }

    pub fn wait(&mut self, out: &mut Vec<Event>, ms: i32) {
        out.clear();
        if self.list.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(ms.max(0) as u64));
            return;
        }
        let n = unsafe { WSAPoll(self.list.as_mut_ptr(), self.list.len() as u32, ms) };
        if n <= 0 {
            return;
        }
        for (e, &id) in self.list.iter().zip(&self.id).filter(|(e, _)| e.revents != 0) {
            let bad = e.revents & (POLLERR | POLLHUP | POLLNVAL) != 0;
            out.push(Event { id, read: e.revents & POLLRDNORM != 0 || bad, write: e.revents & POLLWRNORM != 0 });
        }
    }
}

pub struct Udp {
    s: Socket,
    v6: bool,
    buf: Vec<[u8; PACKET]>,
    got: Vec<(SocketAddr, usize)>,
}

impl Udp {
    /// Понимает ли порт адреса IPv6.
    pub fn v6(&self) -> bool {
        self.v6
    }

    pub(super) fn new(s: Socket, v6: bool) -> Udp {
        Udp { s, v6, buf: vec![[0; PACKET]; BATCH], got: vec![] }
    }

    pub fn port(&self) -> u16 {
        self.s.local_addr().ok().and_then(|a| a.as_socket()).map_or(0, |a| a.port())
    }

    pub fn room(&self) -> usize {
        self.s.recv_buffer_size().unwrap_or(0)
    }

    pub fn recv(&mut self) -> usize {
        self.got.clear();
        // Предел попыток: отказы чужих портов приходят сюда же ошибками.
        for _ in 0..4 * BATCH {
            if self.got.len() == BATCH {
                break;
            }
            let b = &mut self.buf[self.got.len()];
            let raw = unsafe { std::slice::from_raw_parts_mut(b.as_mut_ptr() as *mut MaybeUninit<u8>, b.len()) };
            match self.s.recv_from(raw) {
                Ok((n, a)) => {
                    if let Some(a) = a.as_socket() {
                        self.got.push((plain(a), n));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {}
            }
        }
        self.got.len()
    }

    pub fn packet(&mut self, i: usize) -> (SocketAddr, &mut [u8]) {
        let (from, n) = self.got.get(i).copied().unwrap_or(((Ipv4Addr::UNSPECIFIED, 0).into(), 0));
        (from, &mut self.buf[i][..n])
    }

    pub fn send(&mut self, buf: &[u8], list: &[(usize, usize, SocketAddr)]) -> usize {
        for &(a, b, to) in list {
            let _ = self.s.send_to(&buf[a..b], &wrapped(to, self.v6).into());
        }
        list.len()
    }
}
