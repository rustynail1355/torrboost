//! Запрос по http и https наружу: общая основа для модулей, которым нужен чужой сервер.
//!
//! Ответ читается по мере прихода, поэтому годится и для видео. Ждущий запрос обрывает `stop`: его
//! спрашивают несколько раз в секунду, и выключение модуля чужого сервера не ждёт. В тексте ошибок
//! нет адреса запроса: в нём бывает ключ, а ошибки идут в журнал.

mod body;
mod socks;
mod url;
mod wire;

use body::Body;
pub use socks::Socks;
use std::io::{self, BufReader, Read, Write};
use std::net::{IpAddr, Ipv6Addr, UdpSocket};
use std::time::{Duration, Instant};
use ts_contract::OWN_HEADER;
pub use url::{Url, escape};
use wire::{Conn, Wire};

/// `true` — ответ больше не нужен.
pub type Stop<'a> = Box<dyn FnMut() -> bool + Send + 'a>;

pub struct Ask<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
    /// На весь ответ вместе с телом; `Duration::MAX` — без срока.
    pub time: Duration,
    /// Сколько ждать сервер, который замолчал.
    pub silence: Duration,
    /// Только домашние адреса: задан прокси на всё, а через него модули не умеют.
    pub home_only: bool,
    /// Только интернет: адрес прислал тот, кому домашние устройства недоступны. Проверяется адрес, с которым
    /// соединяемся, и у каждого перенаправления: имя вида `192.168.1.1.nip.io` домой не проведёт.
    pub web_only: bool,
    /// Идти через этот прокси, а не напрямую. `home_only` тогда не действует: в сеть выходит прокси.
    pub socks: Option<&'a Socks>,
}

impl<'a> Ask<'a> {
    pub fn get(url: &'a str) -> Ask<'a> {
        let (time, silence) = (Duration::from_secs(60), Duration::from_secs(30));
        Ask { method: "GET", url, headers: &[], body: &[], time, silence, home_only: false, web_only: false, socks: None }
    }
}

pub struct Reply<'a> {
    pub code: u16,
    /// Слова после кода, как их прислал сервер.
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Body<'a>,
}

impl Reply<'_> {
    pub fn header(&self, name: &str) -> Option<&str> {
        field(&self.headers, name)
    }

    /// Тело целиком; больше `max` — ошибка.
    pub fn bytes(self, max: usize) -> io::Result<Vec<u8>> {
        let mut out = vec![];
        self.body.take(max as u64 + 1).read_to_end(&mut out)?;
        if out.len() > max { Err(bad("the answer is too long")) } else { Ok(out) }
    }
}

const HEAD: u64 = 64 << 10;
const MOVES: usize = 5;

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn field<'h>(all: &'h [(String, String)], name: &str) -> Option<&'h str> {
    all.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
}

/// Отправляет запрос и ждёт начала ответа. Код ответа не проверяет. Перенаправления проходит сам, но
/// только у GET и HEAD: с https на http и из интернета домой не идёт.
pub fn send<'a>(ask: &Ask, stop: Stop<'a>) -> io::Result<Reply<'a>> {
    go(ask, None, stop)
}

/// Большое тело запроса: читается по мере отправки, идёт следом за `Ask::body`.
pub struct Long<'b> {
    pub from: &'b mut dyn Read,
    /// Сколько байт осталось отправить. После ошибки 0 значит, что запрос ушёл целиком: сервер мог его выполнить.
    pub left: u64,
    /// Сколько ждать ответа, когда всё отправлено. До этого действует `Ask::silence`.
    pub answer: Duration,
}

impl Long<'_> {
    /// `Err` — не прочиталось тело, `Some` — его не принял сервер.
    fn send(&mut self, to: &mut impl Write) -> io::Result<Option<io::Error>> {
        let mut part = vec![0; PART.min(self.left as usize)];
        while self.left > 0 {
            let max = (part.len() as u64).min(self.left) as usize;
            let n = self.from.read(&mut part[..max])?;
            if n == 0 {
                return Err(bad("the body is shorter than promised"));
            }
            let last = n as u64 == self.left;
            if let Err(e) = to.write_all(&part[..n]).and_then(|()| if last { to.flush() } else { Ok(()) }) {
                return Ok(Some(e));
            }
            self.left -= n as u64;
        }
        Ok(None)
    }
}

/// То же для POST с большим телом. Если сервер отказал, не дослушав, возвращает его ответ.
pub fn send_from<'a>(ask: &Ask, body: &mut Long, stop: Stop<'a>) -> io::Result<Reply<'a>> {
    if matches!(ask.method, "GET" | "HEAD") {
        return Err(bad("this request has no body")); // перенаправление потребовало бы прочитать тело ещё раз
    }
    go(ask, Some(body), stop)
}

const PART: usize = 64 << 10;
/// Соединение оборвалось посреди тела: столько ждём отказ, который сервер успел прислать.
const REFUSAL: Duration = Duration::from_secs(5);

fn go<'a>(ask: &Ask, mut more: Option<&mut Long>, mut stop: Stop<'a>) -> io::Result<Reply<'a>> {
    let until = Instant::now().checked_add(ask.time);
    let mut url = Url::new(ask.url).ok_or_else(|| bad("wrong address"))?;
    // Раз ответив из интернета, цепочка перенаправлений домой уже не вернётся.
    let (first, mut far) = (url.place(), ask.web_only);
    for _ in 0..=MOVES {
        // Свои заголовки и пароль — только тому серверу, которому их назначили.
        let own = url.place() == first;
        let len = ask.body.len() as u64 + more.as_ref().map_or(0, |l| l.left);
        let head = request(ask, &url, own, len)?;
        let wire = match ask.socks {
            // Имя узнаёт прокси: куда оно привело, отсюда не видно.
            Some(_) if ask.web_only => return Err(bad("this address is not available through a proxy")),
            Some(p) => {
                // Адрес прокси вписал человек, он бывает и домашним.
                let (mut wire, _) = Wire::open(&p.host, p.port, until, ask.silence, |_| true, false, stop)?;
                p.ask(&mut wire, &url.host, url.port)?;
                wire
            }
            None => {
                let (wire, ip) = Wire::open(&url.host, url.port, until, ask.silence, move |ip| !far || !near(ip), ask.home_only, stop)?;
                far |= !near(ip);
                wire
            }
        };
        let mut conn = Conn::new(&url, wire)?;
        conn.write_all(head.as_bytes())?;
        conn.write_all(ask.body)?;
        let mut cut = None;
        if let Some(long) = &mut more {
            cut = long.send(&mut conn)?;
            match cut {
                Some(_) => conn = conn.only_listen(REFUSAL),
                None => conn.wait_for(long.answer),
            }
        }
        if cut.is_none() {
            conn.flush()?;
        }
        let mut from = BufReader::with_capacity(16 << 10, conn);
        let (code, reason, headers) = body::head(&mut from, HEAD).map_err(|e| cut.unwrap_or(e))?;
        let to =
            field(&headers, "location").filter(|_| matches!(code, 301 | 302 | 303 | 307 | 308) && matches!(ask.method, "GET" | "HEAD"));
        let Some(to) = to else {
            let empty = ask.method == "HEAD" || matches!(code, 204 | 304);
            let body = Body::new(from, &headers, empty)?;
            return Ok(Reply { code, reason, headers, body });
        };
        let next = url.join(to).ok_or_else(|| bad("the server redirects to a wrong address"))?;
        if url.tls && !next.tls {
            return Err(bad("the server redirects from https to http"));
        }
        url = next;
        stop = from.into_inner().stop();
    }
    Err(bad("too many redirects"))
}

fn request(ask: &Ask, url: &Url, own: bool, len: u64) -> io::Result<String> {
    let mut s = format!("{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n{OWN_HEADER}: 1\r\n", ask.method, url.path, url.host_header());
    let mut add = |k: &str, v: &str| {
        s.extend([k, ": ", v, "\r\n"]);
    };
    if own {
        if let Some(who) = url.auth.as_ref().filter(|_| !ask.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization"))) {
            add("Authorization", &format!("Basic {}", url::base64(who)));
        }
        for (k, v) in ask.headers {
            // Перевод строки дописал бы к запросу второй, чужой.
            if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)) || v.contains(char::is_control) {
                return Err(bad("wrong header"));
            }
            add(k, v);
        }
    }
    if !ask.headers.iter().any(|(k, _)| own && k.eq_ignore_ascii_case("user-agent")) {
        add("User-Agent", "TorrServer");
    }
    if len > 0 || ask.method == "POST" {
        add("Content-Length", &len.to_string());
    }
    s.push_str("\r\n");
    Ok(s)
}

/// Адрес внутри дома, этой машины или домашнего VPN.
pub fn home(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_unspecified() || ip.is_loopback() || ip.is_private() || ip.is_link_local() || a == 100 && b & 0xc0 == 64
        }
        IpAddr::V6(ip) => {
            let [.., a, b, c, d] = ip.octets();
            ip == Ipv6Addr::UNSPECIFIED
                || ip.is_loopback()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0] && home([a, b, c, d].into()) // IPv4 через NAT64
        }
    }
}

/// В IPv6 у домашних устройств адреса обычные, из интернета: своих узнаём по общему с нами началу.
pub fn neighbour(ip: IpAddr) -> bool {
    let IpAddr::V6(to) = ip.to_canonical() else { return false };
    let ours = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).and_then(|s| s.connect((to, 9)).and_then(|()| s.local_addr()));
    matches!(ours.map(|a| a.ip()), Ok(IpAddr::V6(us)) if same_net(us, to))
}

fn same_net(a: Ipv6Addr, b: Ipv6Addr) -> bool {
    a.segments()[..4] == b.segments()[..4]
}

fn near(ip: IpAddr) -> bool {
    home(ip) || neighbour(ip)
}

#[cfg(test)]
mod tests;
