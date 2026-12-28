//! Соединение, которое можно оборвать: ждём короткими отрезками и между ними спрашиваем `stop`.

use crate::url::Url;
use crate::{Stop, bad, home};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use ts_sys::net::{Event, Poll, Socket};

const TICK: Duration = Duration::from_millis(200);
/// На один адрес; у имени их бывает несколько.
const CONNECT: Duration = Duration::from_secs(10);
const ADDRESSES: usize = 6;

pub struct Wire<'a> {
    s: Socket,
    poll: Poll,
    events: Vec<Event>,
    until: Option<Instant>,
    silence: Duration,
    stop: Stop<'a>,
    /// Когда последний раз спрашивали `stop`.
    asked: Instant,
}

fn stopped() -> io::Error {
    io::Error::new(ErrorKind::ConnectionAborted, "the request is cancelled")
}

fn late() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "the server does not answer")
}

impl<'a> Wire<'a> {
    /// `fits` — можно ли соединяться с таким адресом.
    pub fn open(
        host: &str,
        port: u16,
        until: Option<Instant>,
        silence: Duration,
        fits: impl Fn(IpAddr) -> bool + Send + 'static,
        home_only: bool,
        mut stop: Stop<'a>,
    ) -> io::Result<(Wire<'a>, IpAddr)> {
        // Имя из интернета не спрашиваем вовсе: запрос DNS увидел бы провайдер, от которого прячет прокси.
        if home_only && !home_name(host) {
            return Err(bad("network.proxy is set, only home servers are available"));
        }
        let (tx, rx) = channel();
        let host = host.to_string();
        // Поиск имени и соединение не прервать, поэтому они в своём потоке: не дождались — он закончит сам.
        let end = until.into_iter().chain([Instant::now() + silence]).min().unwrap_or_else(Instant::now);
        let gone = Arc::new(AtomicBool::new(false));
        let given_up = gone.clone();
        let go_on = move || !given_up.load(Relaxed) && Instant::now() < end;
        let job = move || {
            let _ = tx.send(connect(&host, port, |ip| fits(ip) && (!home_only || home(ip)), go_on));
        };
        std::thread::Builder::new().name("connect".into()).stack_size(512 << 10).spawn(job)?;
        let s: io::Result<TcpStream> = loop {
            match rx.recv_timeout(TICK) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Disconnected) => break Err(late()),
                Err(RecvTimeoutError::Timeout) if stop() => break Err(stopped()),
                Err(RecvTimeoutError::Timeout) if Instant::now() > end => break Err(late()),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        gone.store(true, Relaxed);
        let s = s?;
        let _ = s.set_nodelay(true);
        let ip = s.peer_addr()?.ip();
        // Не таймауты сокета: в Windows после них его состояние не определено.
        s.set_nonblocking(true)?;
        let (s, mut poll) = (Socket::from(s), Poll::new()?);
        poll.add(&s, 0, false);
        Ok((Wire { s, poll, events: vec![], until, silence, stop, asked: Instant::now() }, ip))
    }

    fn wait(&mut self, write: bool, mut act: impl FnMut(&mut Socket) -> io::Result<usize>) -> io::Result<usize> {
        let quiet = Instant::now() + self.silence;
        loop {
            // И когда данные идут: иначе сервер, который шлёт по байту, держал бы нас до конца срока.
            if self.asked.elapsed() >= TICK {
                self.asked = Instant::now();
                if (self.stop)() {
                    return Err(stopped());
                }
            }
            let now = Instant::now();
            if self.until.is_some_and(|t| now > t) || now > quiet {
                return Err(late());
            }
            match act(&mut self.s) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.poll.set(&self.s, 0, write);
                    self.poll.wait(&mut self.events, TICK.as_millis() as i32);
                    // Ждём места для записи, а разбудило пришедшее: крутиться из-за него незачем.
                    if write && self.events.iter().any(|e| !e.write) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                r => return r,
            }
        }
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.wait(false, |s| s.read(b))
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.wait(true, |s| s.write(b))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Имя, которое бывает только дома. `127.1` и `0x7f000001` — тоже адреса, но записанные по-старому: их не берём.
fn home_name(host: &str) -> bool {
    if let Ok(ip) = host.parse() {
        return home(ip);
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    let last = name.rsplit('.').next().unwrap_or("");
    !last.starts_with(|c: char| c.is_ascii_digit())
        && (!name.contains('.')
            || ["local", "lan", "home", "internal", "localhost", "localdomain"].contains(&last)
            || name.ends_with(".home.arpa"))
}

fn connect(host: &str, port: u16, fits: impl Fn(IpAddr) -> bool, go_on: impl Fn() -> bool) -> io::Result<TcpStream> {
    let mut all: Vec<_> = ts_names::find(host, port).map_err(|_| bad("the server name is not found"))?;
    all.sort_by_key(|a| a.is_ipv6()); // IPv6 дома часто не работает, хотя адрес есть
    let mut last = bad("the server address is not allowed");
    for a in all.iter().filter(|a| fits(a.ip())).take(ADDRESSES) {
        if !go_on() {
            return Err(late());
        }
        match TcpStream::connect_timeout(a, CONNECT) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub enum Conn<'a> {
    Plain(Wire<'a>),
    Tls(Box<StreamOwned<ClientConnection, Wire<'a>>>),
    /// Сервер больше не слушает, но мог что-то сказать. Обычное чтение сначала дослало бы недописанное и упало.
    Deaf(Box<StreamOwned<ClientConnection, Wire<'a>>>),
}

impl<'a> Conn<'a> {
    pub fn new(url: &Url, wire: Wire<'a>) -> io::Result<Conn<'a>> {
        if !url.tls {
            return Ok(Conn::Plain(wire));
        }
        let name = ServerName::try_from(url.host.clone()).map_err(|_| bad("wrong server name"))?;
        let c = ClientConnection::new(config()?, name).map_err(io::Error::other)?;
        Ok(Conn::Tls(Box::new(StreamOwned::new(c, wire))))
    }

    /// Сколько теперь ждать сервер, который замолчал.
    pub fn wait_for(&mut self, silence: Duration) {
        match self {
            Conn::Plain(w) => w.silence = silence,
            Conn::Tls(t) | Conn::Deaf(t) => t.sock.silence = silence,
        }
    }

    /// Писать уже некуда: только дочитываем, что пришло.
    pub fn only_listen(self, silence: Duration) -> Conn<'a> {
        let mut c = match self {
            Conn::Tls(t) => Conn::Deaf(t),
            c => c,
        };
        c.wait_for(silence);
        c
    }

    pub fn stop(self) -> Stop<'a> {
        match self {
            Conn::Plain(w) => w.stop,
            Conn::Tls(t) | Conn::Deaf(t) => t.into_parts().1.stop,
        }
    }
}

/// Сертификат проверяется всегда, корневые — из набора Mozilla внутри программы: одинаково на всех системах,
/// включая Android и пустой образ Docker.
fn config() -> io::Result<Arc<ClientConfig>> {
    static SET: OnceLock<Option<Arc<ClientConfig>>> = OnceLock::new();
    let make = || {
        let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        let crypto = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let b = ClientConfig::builder_with_provider(crypto).with_safe_default_protocol_versions().ok()?;
        Some(Arc::new(b.with_root_certificates(roots).with_no_client_auth()))
    };
    SET.get_or_init(make).clone().ok_or_else(|| bad("https is not available"))
}

impl Read for Conn<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(w) => w.read(b),
            // Сам `Wire` такого не возвращает, это rustls: прочитал служебное, а данных ещё нет.
            Conn::Tls(t) => loop {
                match t.read(b) {
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    r => return r,
                }
            },
            Conn::Deaf(t) => loop {
                match t.conn.reader().read(b) {
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    r => return r,
                }
                if t.conn.read_tls(&mut t.sock)? == 0 {
                    return Ok(0);
                }
                t.conn.process_new_packets().map_err(io::Error::other)?;
            },
        }
    }
}

impl Write for Conn<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Conn::Plain(w) => w.write(b),
            Conn::Tls(t) | Conn::Deaf(t) => t.write(b),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Conn::Plain(w) => w.flush(),
            Conn::Tls(t) | Conn::Deaf(t) => t.flush(),
        }
    }
}
