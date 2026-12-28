use super::{BATCH, Event, PACKET, Socket};
use std::io;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub fn in_progress(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EINPROGRESS)
}

pub struct Poll {
    fd: OwnedFd,
    ev: Vec<libc::epoll_event>,
}

impl Poll {
    pub fn new() -> io::Result<Poll> {
        let fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Poll { fd: unsafe { OwnedFd::from_raw_fd(fd) }, ev: vec![libc::epoll_event { events: 0, u64: 0 }; 64] })
    }

    fn ctl(&self, op: i32, s: &impl AsRawFd, id: u64, write: bool) {
        let events = libc::EPOLLIN | if write { libc::EPOLLOUT } else { 0 };
        let mut e = libc::epoll_event { events: events as u32, u64: id };
        unsafe { libc::epoll_ctl(self.fd.as_raw_fd(), op, s.as_raw_fd(), &mut e) };
    }

    /// Следить за соединением; `write` — сообщить и когда можно писать.
    pub fn add(&mut self, s: &Socket, id: u64, write: bool) {
        self.ctl(libc::EPOLL_CTL_ADD, s, id, write);
    }

    pub fn add_udp(&mut self, u: &Udp, id: u64) {
        self.ctl(libc::EPOLL_CTL_ADD, &u.s, id, false);
    }

    /// Сменить номер или ожидание записи.
    pub fn set(&mut self, s: &Socket, id: u64, write: bool) {
        self.ctl(libc::EPOLL_CTL_MOD, s, id, write);
    }

    pub fn del(&mut self, s: &Socket) {
        self.ctl(libc::EPOLL_CTL_DEL, s, 0, false);
    }

    pub fn wait(&mut self, out: &mut Vec<Event>, ms: i32) {
        out.clear();
        let n = unsafe { libc::epoll_wait(self.fd.as_raw_fd(), self.ev.as_mut_ptr(), self.ev.len() as i32, ms) };
        for e in &self.ev[..n.max(0) as usize] {
            let v = e.events as i32;
            let bad = v & (libc::EPOLLERR | libc::EPOLLHUP) != 0;
            out.push(Event { id: e.u64, read: v & libc::EPOLLIN != 0 || bad, write: v & libc::EPOLLOUT != 0 });
        }
    }
}

pub struct Udp {
    s: Socket,
    buf: Vec<[u8; PACKET]>,
    addr: Vec<libc::sockaddr_in>,
    len: [usize; BATCH],
}

impl Udp {
    pub(super) fn new(s: Socket) -> Udp {
        Udp { s, buf: vec![[0; PACKET]; BATCH], addr: vec![unsafe { zeroed() }; BATCH], len: [0; BATCH] }
    }

    pub fn port(&self) -> u16 {
        self.s.local_addr().ok().and_then(|a| a.as_socket_ipv4()).map_or(0, |a| a.port())
    }

    /// Сколько байт пакетов система согласилась держать, пока мы заняты.
    pub fn room(&self) -> usize {
        self.s.recv_buffer_size().unwrap_or(0) / 2 // Linux показывает вдвое больше: с учётом своих расходов
    }

    /// Забирает пачку пакетов. Меньше `BATCH` — больше пока нет.
    pub fn recv(&mut self) -> usize {
        let mut iov: [libc::iovec; BATCH] = unsafe { zeroed() };
        let mut msg: [libc::mmsghdr; BATCH] = unsafe { zeroed() };
        for i in 0..BATCH {
            iov[i] = libc::iovec { iov_base: self.buf[i].as_mut_ptr() as _, iov_len: PACKET };
            let h = &mut msg[i].msg_hdr;
            (h.msg_iov, h.msg_iovlen) = (&mut iov[i], 1);
            (h.msg_name, h.msg_namelen) = (&mut self.addr[i] as *mut _ as _, size_of::<libc::sockaddr_in>() as u32);
        }
        let n =
            unsafe { libc::recvmmsg(self.s.as_raw_fd(), msg.as_mut_ptr(), BATCH as u32, libc::MSG_DONTWAIT as _, std::ptr::null_mut()) };
        let n = n.max(0) as usize;
        for i in 0..n {
            self.len[i] = msg[i].msg_len as usize;
        }
        n
    }

    /// Пакет `i` из последней пачки и его отправитель.
    pub fn packet(&mut self, i: usize) -> (SocketAddrV4, &mut [u8]) {
        let a = &self.addr[i];
        let from = SocketAddrV4::new(Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)), u16::from_be(a.sin_port));
        (from, &mut self.buf[i][..self.len[i]])
    }

    /// Отправляет части `buf`. Чего система не взяла, повторит протокол. Возвращает число вызовов.
    pub fn send(&mut self, buf: &[u8], list: &[(usize, usize, SocketAddrV4)]) -> usize {
        let (mut at, mut calls) = (0, 0);
        while at < list.len() {
            let part = &list[at..(at + BATCH).min(list.len())];
            let mut iov: [libc::iovec; BATCH] = unsafe { zeroed() };
            let mut msg: [libc::mmsghdr; BATCH] = unsafe { zeroed() };
            let mut to: [libc::sockaddr_in; BATCH] = unsafe { zeroed() };
            for (i, &(a, b, addr)) in part.iter().enumerate() {
                to[i].sin_family = libc::AF_INET as _;
                to[i].sin_port = addr.port().to_be();
                to[i].sin_addr.s_addr = u32::from(*addr.ip()).to_be();
                iov[i] = libc::iovec { iov_base: buf[a..b].as_ptr() as _, iov_len: b - a };
                let h = &mut msg[i].msg_hdr;
                (h.msg_iov, h.msg_iovlen) = (&mut iov[i], 1);
                (h.msg_name, h.msg_namelen) = (&mut to[i] as *mut _ as _, size_of::<libc::sockaddr_in>() as u32);
            }
            let n = unsafe { libc::sendmmsg(self.s.as_raw_fd(), msg.as_mut_ptr(), part.len() as u32, libc::MSG_DONTWAIT as _) };
            at += n.max(1) as usize;
            calls += 1;
        }
        calls
    }
}
