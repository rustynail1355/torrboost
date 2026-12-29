use super::{BATCH, Event, PACKET, Socket, plain, wrapped};
use std::io;
use std::mem::{size_of, zeroed};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub fn in_progress(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EINPROGRESS)
}

/// Сколько другая сторона не подтверждает отправленное. Подтверждает сама система, даже если программа там занята. Ноль —
/// всё дошло или ждёт у нас, пока та сторона освободит место. `None` — узнать нельзя.
pub fn unheard(s: &Socket) -> Option<std::time::Duration> {
    // Начало `tcp_info` за годы не менялось: восемь байт, потом числа по четыре. `tcpi_unacked` из них пятое,
    // `tcpi_last_ack_recv` — тринадцатое, в мс.
    const SENT: usize = 2 + 4;
    const AT: usize = 2 + 12;
    let mut v = [0u32; AT + 1];
    let mut len = size_of_val(&v) as libc::socklen_t;
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_INFO, v.as_mut_ptr() as _, &mut len) };
    (r == 0 && len as usize == size_of_val(&v)).then(|| std::time::Duration::from_millis(if v[SENT] > 0 { v[AT] as u64 } else { 0 }))
}

/// Для проверок: всё, что придёт по этому соединению, система выбросит молча, будто дорога пропала. `false` — не умеем.
#[doc(hidden)]
pub fn deaf(s: &std::net::TcpStream) -> bool {
    socket2::SockRef::from(s).attach_filter(&[socket2::SockFilter::new(6, 0, 0, 0)]).is_ok()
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
    v6: bool,
    buf: Vec<[u8; PACKET]>,
    addr: Vec<libc::sockaddr_in6>, // адрес IPv4 короче и тоже помещается
    len: [usize; BATCH],
}

impl Udp {
    /// Понимает ли порт адреса IPv6.
    pub fn v6(&self) -> bool {
        self.v6
    }

    pub(super) fn new(s: Socket, v6: bool) -> Udp {
        Udp { s, v6, buf: vec![[0; PACKET]; BATCH], addr: vec![unsafe { zeroed() }; BATCH], len: [0; BATCH] }
    }

    pub fn port(&self) -> u16 {
        self.s.local_addr().ok().and_then(|a| a.as_socket()).map_or(0, |a| a.port())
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
            (h.msg_name, h.msg_namelen) = (&mut self.addr[i] as *mut _ as _, size_of::<libc::sockaddr_in6>() as _);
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
    pub fn packet(&mut self, i: usize) -> (SocketAddr, &mut [u8]) {
        (read(&self.addr[i]), &mut self.buf[i][..self.len[i]])
    }

    /// Отправляет части `buf`. Чего система не взяла, повторит протокол. Возвращает число вызовов.
    pub fn send(&mut self, buf: &[u8], list: &[(usize, usize, SocketAddr)]) -> usize {
        let (mut at, mut calls) = (0, 0);
        while at < list.len() {
            let part = &list[at..(at + BATCH).min(list.len())];
            let mut iov: [libc::iovec; BATCH] = unsafe { zeroed() };
            let mut msg: [libc::mmsghdr; BATCH] = unsafe { zeroed() };
            let mut to: [libc::sockaddr_in6; BATCH] = unsafe { zeroed() };
            for (i, &(a, b, addr)) in part.iter().enumerate() {
                let size = put(&mut to[i], wrapped(addr, self.v6));
                iov[i] = libc::iovec { iov_base: buf[a..b].as_ptr() as _, iov_len: b - a };
                let h = &mut msg[i].msg_hdr;
                (h.msg_iov, h.msg_iovlen) = (&mut iov[i], 1);
                (h.msg_name, h.msg_namelen) = (&mut to[i] as *mut _ as _, size as _);
            }
            let n = unsafe { libc::sendmmsg(self.s.as_raw_fd(), msg.as_mut_ptr(), part.len() as u32, libc::MSG_DONTWAIT as _) };
            at += n.max(1) as usize;
            calls += 1;
        }
        calls
    }
}

fn read(a: &libc::sockaddr_in6) -> SocketAddr {
    if a.sin6_family as i32 == libc::AF_INET6 {
        return plain((Ipv6Addr::from(a.sin6_addr.s6_addr), u16::from_be(a.sin6_port)).into());
    }
    // Адрес IPv4 система кладёт в начало того же места; выравнивание у него не строже.
    let a = unsafe { &*(a as *const libc::sockaddr_in6 as *const libc::sockaddr_in) };
    (Ipv4Addr::from(u32::from_be(a.sin_addr.s_addr)), u16::from_be(a.sin_port)).into()
}

/// Записывает адрес для системы, возвращает его длину.
fn put(to: &mut libc::sockaddr_in6, a: SocketAddr) -> usize {
    match a {
        SocketAddr::V6(a) => {
            to.sin6_family = libc::AF_INET6 as _;
            to.sin6_port = a.port().to_be();
            to.sin6_addr.s6_addr = a.ip().octets();
            size_of::<libc::sockaddr_in6>()
        }
        SocketAddr::V4(a) => {
            let to = unsafe { &mut *(to as *mut libc::sockaddr_in6 as *mut libc::sockaddr_in) };
            to.sin_family = libc::AF_INET as _;
            to.sin_port = a.port().to_be();
            to.sin_addr.s_addr = u32::from(*a.ip()).to_be();
            size_of::<libc::sockaddr_in>()
        }
    }
}
