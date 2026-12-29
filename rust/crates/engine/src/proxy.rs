//! Прокси: SOCKS5, SOCKS4 и HTTP (CONNECT). Разговор с ним — [`Knock`]: он не ждёт сети сам, поэтому годится
//! и сетевому потоку для пиров, и временным потокам для трекеров.
use crate::disk::lock;
use crate::search::Helpers;
use std::io::{Error, ErrorKind, Read, Result, Write};
use std::net::{IpAddr, SocketAddr as Addr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ts_contract as api;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Socks5,
    Socks4,
    Http,
    /// HTTP, но разговор с самим прокси зашифрован.
    Https,
}

/// Прокси не ответил — столько к нему не звоним.
const REST: Duration = Duration::from_secs(3);

pub struct Proxy {
    kind: Kind,
    pub mode: api::ProxyMode,
    /// Имя или адрес без скобок и порт.
    host: String,
    port: u16,
    user: Option<(Vec<u8>, Vec<u8>)>,
    /// Адрес прокси для сетевого потока и ищут ли его сейчас.
    at: Mutex<(Option<Addr>, bool)>,
    /// Когда прокси последний раз не ответил и когда об этом писали в журнал.
    lost: Mutex<(Option<Instant>, Option<Instant>)>,
}

/// Куда идти через прокси: имя он узнаёт сам.
pub enum To<'a> {
    Name(&'a str, u16),
    Ip(Addr),
}

/// Сколько ждать: всего и пока собеседник молчит.
#[derive(Clone, Copy)]
pub struct Wait {
    pub till: Instant,
    pub silence: Duration,
}

/// Соединение, которое не ждёт дольше общего срока, даже если собеседник шлёт по байту.
pub struct Timed {
    c: TcpStream,
    wait: Wait,
}

impl Timed {
    /// `ours` — адрес, назначенный для пиров: с него и звоним.
    pub fn connect(a: &Addr, ours: Option<IpAddr>, wait: Wait) -> Result<Timed> {
        let left = wait.till.saturating_duration_since(Instant::now()).min(Duration::from_secs(8));
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Timed::over(ts_sys::net::connect(*a, ours, left)?, wait)
    }

    pub fn over(c: TcpStream, wait: Wait) -> Result<Timed> {
        c.set_write_timeout(Some(wait.silence))?;
        Ok(Timed { c, wait })
    }
}

impl Read for Timed {
    fn read(&mut self, b: &mut [u8]) -> Result<usize> {
        let left = self.wait.till.saturating_duration_since(Instant::now()).min(self.wait.silence);
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        self.c.set_read_timeout(Some(left))?;
        self.c.read(b)
    }
}

impl Write for Timed {
    fn write(&mut self, b: &[u8]) -> Result<usize> {
        self.c.write(b)
    }

    fn flush(&mut self) -> Result<()> {
        self.c.flush()
    }
}

pub trait Stream: Read + Write {}
impl<T: Read + Write> Stream for T {}

/// `%41` в имени и пароле: так пишут `@`, `:` и `/`.
fn plain(s: &str) -> Vec<u8> {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let code = b.get(i + 1..i + 3).filter(|_| b[i] == b'%').and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    out
}

pub fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - c.len()));
        (0..4).for_each(|i| out.push(if i <= c.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' }));
    }
    out
}

impl Proxy {
    pub fn new(p: &api::Proxy) -> Option<Proxy> {
        let (scheme, rest) = p.url.split_once("://")?;
        let (kind, port) = match scheme {
            "socks5" | "socks5h" => (Kind::Socks5, 1080),
            "socks4" | "socks4a" => (Kind::Socks4, 1080),
            "http" => (Kind::Http, 80),
            "https" => (Kind::Https, 443),
            _ => return None,
        };
        let place = rest.trim_end_matches('/');
        let (who, host) = place.rsplit_once('@').map_or((None, place), |(w, h)| (Some(w), h));
        let (host, port) = match host.rsplit_once(':') {
            Some((h, p)) if !p.contains(']') => (h, p.parse().ok()?),
            _ => (host, port),
        };
        let user = who.map(|w| w.split_once(':').unwrap_or((w, ""))).map(|(u, p)| (plain(u), plain(p)));
        let fits = user.as_ref().is_none_or(|(u, p)| u.len() < 256 && p.len() < 256);
        let host = host.trim_matches(['[', ']']).to_string();
        (fits && !host.is_empty()).then_some(Proxy { kind, mode: p.mode, host, port, user, at: Mutex::default(), lost: Mutex::default() })
    }

    /// Пиры идут через прокси.
    pub fn for_peers(&self) -> bool {
        self.mode != api::ProxyMode::Trackers
    }

    /// Пиров сетевой поток ведёт без TLS.
    pub fn can(&self) -> bool {
        !self.for_peers() || self.kind != Kind::Https
    }

    /// Запрос HTTP этот прокси выполняет сам: адрес пишем ему целиком. Туннель на порт 80 многие не дают.
    pub fn asks_itself(&self) -> bool {
        matches!(self.kind, Kind::Http | Kind::Https)
    }

    /// Строка заголовка с именем и паролем.
    pub fn pass(&self) -> String {
        let one = |(u, p): &(Vec<u8>, Vec<u8>)| format!("Proxy-Authorization: Basic {}\r\n", base64(&[u, &b":"[..], p].concat()));
        self.user.as_ref().map(one).unwrap_or_default()
    }

    /// Адрес прокси; пока он неизвестен, узнаёт временный поток.
    pub fn at(self: &Arc<Self>, helpers: &Helpers) -> Option<Addr> {
        if lock(&self.lost).0.is_some_and(|t| t.elapsed() < REST) {
            return None;
        }
        let mut g = lock(&self.at);
        if g.0.is_none() && !g.1 {
            g.1 = true;
            let me = self.clone();
            let job = move || {
                let a = me.find();
                if a.is_none() {
                    crate::log!("прокси {} не найден, пробую дальше", me.host);
                    std::thread::sleep(Duration::from_secs(5));
                }
                *lock(&me.at) = (a, false);
            };
            helpers.run(false, Box::new(job));
        }
        g.0
    }

    /// Прокси не ответил или не пустил: возможно, у имени уже другой адрес.
    pub fn lost(&self) {
        lock(&self.at).0 = None;
        let mut g = lock(&self.lost);
        g.0 = Some(Instant::now());
        if g.1.is_none_or(|t| t.elapsed() > Duration::from_secs(60)) {
            g.1 = g.0;
            crate::log!("прокси {}:{} не отвечает или не принял имя и пароль, пробую дальше", self.host, self.port);
        }
    }

    fn find(&self) -> Option<Addr> {
        let all: Vec<Addr> = ts_names::find(&self.host, self.port).ok()?;
        all.iter().find(|a| a.is_ipv4()).or(all.first()).copied()
    }

    /// Соединение с самим прокси. Адрес для пиров тут ни при чём: наружу выходит прокси, а сам он бывает и на этой машине.
    pub fn dial(&self, wait: Wait) -> Option<Box<dyn Stream>> {
        let c = Timed::connect(&self.find()?, None, wait).ok()?;
        Some(if self.kind == Kind::Https { Box::new(crate::tls::wrap(&self.host, c)?) } else { Box::new(c) })
    }

    /// Соединение с `to` через прокси.
    pub fn tunnel(&self, to: To, wait: Wait) -> Option<Box<dyn Stream>> {
        let mut c = self.dial(wait)?;
        let (mut k, mut out, mut inp) = (Knock::new(self, to)?, vec![], vec![]);
        loop {
            // По одному байту: лишнее принадлежит уже не прокси.
            let r = k.step(&mut inp, &mut out).ok()?;
            c.write_all(&std::mem::take(&mut out)).and_then(|_| c.flush()).ok()?;
            if r {
                return Some(c);
            }
            let mut b = [0];
            if Instant::now() > wait.till || c.read(&mut b).ok()? == 0 {
                return None;
            }
            inp.push(b[0]);
        }
    }
}

#[derive(PartialEq)]
enum Stage {
    Hello,
    Way,
    Pass,
    Answer,
}

/// Просьба к прокси соединить нас с адресом.
pub struct Knock {
    kind: Kind,
    stage: Stage,
    pass: Option<Vec<u8>>,
    ask: Vec<u8>,
}

impl Knock {
    /// Прокси ещё ничего не ответил или не пустил нас самих: собеседник тут ни при чём.
    /// SOCKS4 и HTTP отвечают один раз, сразу за собеседника, там этого не узнать.
    pub fn alone(&self) -> bool {
        matches!(self.stage, Stage::Way | Stage::Pass)
    }

    /// `None` — такой адрес этому прокси не назвать.
    pub fn new(p: &Proxy, to: To) -> Option<Knock> {
        let port = match to {
            To::Name(_, port) => port,
            To::Ip(a) => a.port(),
        };
        let ask = match (p.kind, &to) {
            (Kind::Socks5, _) => {
                let mut m = vec![5, 1, 0];
                match to {
                    To::Name(n, _) => {
                        m.extend([3, u8::try_from(n.len()).ok()?]);
                        m.extend(n.as_bytes());
                    }
                    To::Ip(a) => match a.ip() {
                        IpAddr::V4(ip) => {
                            m.push(1);
                            m.extend(ip.octets());
                        }
                        IpAddr::V6(ip) => {
                            m.push(4);
                            m.extend(ip.octets());
                        }
                    },
                }
                m.extend(port.to_be_bytes());
                m
            }
            (Kind::Socks4, _) => {
                let (ip, name) = match to {
                    To::Ip(Addr::V4(a)) => (a.ip().octets(), None),
                    To::Ip(Addr::V6(_)) => return None,
                    To::Name(n, _) => ([0, 0, 0, 1], Some(n)), // 4a: имя — в конце
                };
                let user = p.user.as_ref().map_or(&[][..], |u| &u.0);
                let mut m = [&[4, 1][..], &port.to_be_bytes(), &ip, user, &[0]].concat();
                if let Some(n) = name {
                    m.extend(n.as_bytes());
                    m.push(0);
                }
                m
            }
            (Kind::Http | Kind::Https, _) => {
                let to = match to {
                    To::Name(n, _) => format!("{n}:{port}"),
                    To::Ip(a) => a.to_string(),
                };
                format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n{}\r\n", p.pass()).into_bytes()
            }
        };
        let pass = p.user.as_ref().map(|(u, w)| [&[1, u.len() as u8][..], u, &[w.len() as u8], w].concat());
        Some(Knock { kind: p.kind, stage: Stage::Hello, pass, ask })
    }

    /// `inp` — что пришло, из него берём прочитанное; `out` — что отправить. `true` — соединено, остаток `inp`
    /// уже от собеседника.
    pub fn step(&mut self, inp: &mut Vec<u8>, out: &mut Vec<u8>) -> Result<bool> {
        let bad = |what: &str| Err(Error::new(ErrorKind::ConnectionRefused, what));
        loop {
            match (&self.stage, self.kind) {
                (Stage::Hello, Kind::Socks5) => {
                    out.extend(if self.pass.is_some() { &[5, 2, 0, 2][..] } else { &[5, 1, 0] });
                    self.stage = Stage::Way;
                }
                (Stage::Hello, _) => {
                    out.append(&mut self.ask);
                    self.stage = Stage::Answer;
                }
                (Stage::Way, _) => {
                    if inp.len() < 2 {
                        return Ok(false);
                    }
                    match (inp[0], inp[1], &mut self.pass) {
                        (5, 0, _) => {
                            out.append(&mut self.ask);
                            self.stage = Stage::Answer;
                        }
                        (5, 2, Some(p)) => {
                            out.append(p);
                            self.stage = Stage::Pass;
                        }
                        _ => return bad("прокси не принял вход"),
                    }
                    inp.drain(..2);
                }
                (Stage::Pass, _) => {
                    if inp.len() < 2 {
                        return Ok(false);
                    }
                    if inp[1] != 0 {
                        return bad("имя или пароль не подошли");
                    }
                    inp.drain(..2);
                    out.append(&mut self.ask);
                    self.stage = Stage::Answer;
                }
                (Stage::Answer, Kind::Socks5) => {
                    if inp.len() < 5 {
                        return Ok(false);
                    }
                    if inp[..2] != [5, 0] {
                        return bad("прокси не соединил");
                    }
                    let n = match inp[3] {
                        1 => 10,
                        3 => 7 + inp[4] as usize,
                        4 => 22,
                        _ => return bad("непонятный ответ"),
                    };
                    return Ok(inp.len() >= n && inp.drain(..n).count() > 0);
                }
                (Stage::Answer, Kind::Socks4) => {
                    if inp.len() < 8 {
                        return Ok(false);
                    }
                    return if inp[1] == 90 { Ok(inp.drain(..8).count() > 0) } else { bad("прокси не соединил") };
                }
                (Stage::Answer, Kind::Http | Kind::Https) => {
                    let Some(i) = inp.windows(4).position(|w| w == b"\r\n\r\n") else {
                        return if inp.len() > 16 << 10 { bad("ответ слишком длинный") } else { Ok(false) };
                    };
                    let ok = inp.starts_with(b"HTTP/1.") && inp.get(8..10) == Some(b" 2");
                    return if ok { Ok(inp.drain(..i + 4).count() > 0) } else { bad("прокси не соединил") };
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::net::{TcpListener, ToSocketAddrs};

    fn proxy(url: &str) -> Option<Proxy> {
        Proxy::new(&api::Proxy { url: url.into(), mode: api::ProxyMode::All })
    }

    #[test]
    fn addresses() {
        let p = proxy("socks5://me%40x:p%3A1@[::1]:9/").unwrap();
        assert_eq!((p.kind, &p.host[..], p.port, p.user), (Kind::Socks5, "::1", 9, Some((b"me@x".to_vec(), b"p:1".to_vec()))));
        let p = proxy("http://u@h").unwrap();
        assert_eq!((p.kind, p.port, &p.pass()[..]), (Kind::Http, 80, "Proxy-Authorization: Basic dTo=\r\n"));
        assert!(proxy("ftp://h").is_none() && proxy("socks5://:1").is_none() && proxy("socks5://h:x").is_none());
        assert_eq!([&b"a"[..], b"ab", b"abc", b""].map(base64), ["YQ==", "YWI=", "YWJj", ""]);
    }

    /// Молчание прокси и отказ во входе — не вина пира, отказ соединить — уже может быть и его.
    #[test]
    fn whose_fault() {
        for (url, answer, alone) in [
            ("socks5://h", &[][..], true),
            ("socks5://u:p@h", &[5, 255], true),
            ("socks5://u:p@h", &[5, 2, 1, 1], true),
            ("socks5://h", &[5, 0], false),
            ("socks4://h", &[], false),
            ("http://h", &[], false),
        ] {
            let mut k = Knock::new(&proxy(url).unwrap(), To::Ip("1.2.3.4:80".parse().unwrap())).unwrap();
            let _ = k.step(&mut answer.to_vec(), &mut vec![]);
            assert_eq!(k.alone(), alone, "{url} {answer:?}");
        }
    }

    #[test]
    fn talk() {
        let ip = || To::Ip("1.2.3.4:80".parse().unwrap());
        // что просим, ответы прокси по очереди, что при этом отправлено
        let run = |url: &str, to: To, answers: &[&[u8]]| {
            let mut k = Knock::new(&proxy(url).unwrap(), to).unwrap();
            let (mut inp, mut out) = (vec![], vec![]);
            let mut r = k.step(&mut inp, &mut out);
            for a in answers {
                for b in *a {
                    assert!(!r.as_ref().unwrap());
                    inp.push(*b);
                    r = k.step(&mut inp, &mut out);
                }
            }
            (r.ok(), out)
        };
        let done = [5, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        assert_eq!(run("socks5://h", ip(), &[&[5, 0], &done]), (Some(true), vec![5, 1, 0, 5, 1, 0, 1, 1, 2, 3, 4, 0, 80]));
        let (ok, out) = run("socks5://u:p@h", To::Name("abc", 443), &[&[5, 2], &[1, 0], &done]);
        assert_eq!((ok, &out[..]), (Some(true), &b"\x05\x02\x00\x02\x01\x01u\x01p\x05\x01\x00\x03\x03abc\x01\xbb"[..]));
        assert_eq!(run("socks5://u:p@h", ip(), &[&[5, 2], &[1, 1]]).0, None);
        assert_eq!(run("socks5://h", ip(), &[&[5, 0], &[5, 5, 0, 1, 0]]).0, None);
        assert_eq!(run("socks4://u@h", ip(), &[&[0, 90, 0, 0, 0, 0, 0, 0]]), (Some(true), b"\x04\x01\0\x50\x01\x02\x03\x04u\0".to_vec()));
        assert_eq!(run("socks4a://h", To::Name("ab", 80), &[]), (Some(false), b"\x04\x01\0\x50\0\0\0\x01\0ab\0".to_vec()));
        assert!(Knock::new(&proxy("socks4://h").unwrap(), To::Ip("[::1]:1".parse().unwrap())).is_none());
        assert_eq!(run("http://h", ip(), &[b"HTTP/1.1 200 OK\r\nA: b\r\n\r\n"]).0, Some(true));
        assert_eq!(run("http://h", ip(), &[b"HTTP/1.1 407 No\r\n\r\n"]).0, None);
    }

    /// Прокси SOCKS5 без пароля: считает соединения и передаёт байты в обе стороны.
    pub fn socks5() -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        socks5_on(TcpListener::bind("127.0.0.1:0").unwrap())
    }

    pub fn socks5_on(l: TcpListener) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
        let port = l.local_addr().unwrap().port();
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = n.clone();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let (mut c, n) = (c.unwrap(), n.clone());
                std::thread::spawn(move || {
                    let (mut b, mut r) = ([0; 10], [0; 3]);
                    c.read_exact(&mut r)?;
                    c.write_all(&[5, 0])?;
                    c.read_exact(&mut b[..5])?;
                    let to = if b[3] == 1 {
                        c.read_exact(&mut b[5..])?;
                        Addr::from(([b[4], b[5], b[6], b[7]], u16::from_be_bytes([b[8], b[9]])))
                    } else {
                        let mut name = vec![0; b[4] as usize + 2];
                        c.read_exact(&mut name)?;
                        let port = name.split_off(name.len() - 2);
                        let name = String::from_utf8_lossy(&name).replace("tracker.test", "127.0.0.1");
                        (name, u16::from_be_bytes([port[0], port[1]])).to_socket_addrs()?.next().unwrap()
                    };
                    let mut d = TcpStream::connect(to)?;
                    n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])?;
                    let (mut c2, mut d2) = (c.try_clone()?, d.try_clone()?);
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut c2, &mut d2);
                        let _ = d2.shutdown(std::net::Shutdown::Both);
                    });
                    let _ = std::io::copy(&mut d, &mut c);
                    c.shutdown(std::net::Shutdown::Both)
                });
            }
        });
        (port, count)
    }
}
