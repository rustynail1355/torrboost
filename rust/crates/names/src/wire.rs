//! Вопрос серверу DNS (RFC 1035): адреса IPv4 и IPv6 сразу, по UDP, а не поместилось — по TCP.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

/// Сколько ждём один сервер.
const WAIT: Duration = Duration::from_secs(2);
/// Адрес IPv4 есть, второй ответ потерялся: многим серверам вопрос об IPv6 не нравится.
const REST: Duration = Duration::from_millis(300);
/// Больше адресов у имени не берём.
const MAX: usize = 32;
const A: u16 = 1;
const AAAA: u16 = 28;

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// Имя, как его пишут в пакете: длина и буквы каждой части.
fn encode(host: &str) -> Option<Vec<u8>> {
    let mut out = vec![];
    for part in host.trim_end_matches('.').split('.') {
        if part.is_empty() || part.len() > 63 || !part.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        out.push(part.len() as u8);
        out.extend(part.bytes());
    }
    out.push(0);
    (out.len() <= 255).then_some(out)
}

/// Место после имени. Содержимое не нужно, поэтому по ссылкам не ходим.
fn skip(p: &[u8], mut at: usize) -> Option<usize> {
    loop {
        match *p.get(at)? as usize {
            0 => return Some(at + 1),
            n if n < 64 => at += n + 1,
            n if n >= 0xc0 => return Some(at + 2),
            _ => return None,
        }
    }
}

enum Answer {
    Found(Vec<IpAddr>),
    /// Ответ не поместился в пакет.
    Long,
    /// Сервер отказал или сломан: спросить другого.
    Refused,
}

/// Ответ на вопрос `q`; `None` — это не он.
fn parse(p: &[u8], q: &[u8]) -> Option<Answer> {
    let two = |i: usize| Some(u16::from_be_bytes([*p.get(i)?, *p.get(i + 1)?]));
    let end = q.len();
    if p.len() < end || p[..2] != q[..2] || p[2] & 0x80 == 0 || two(4)? != 1 || !p[12..end].eq_ignore_ascii_case(&q[12..]) {
        return None;
    }
    if p[2] & 2 != 0 {
        return Some(Answer::Long);
    }
    if !matches!(p[3] & 15, 0 | 3) {
        return Some(Answer::Refused);
    }
    let (mut at, mut out) = (end, vec![]);
    for _ in 0..two(6)? {
        // Обрезанный или испорченный хвост: что успели прочесть, то и есть.
        let Some(i) = skip(p, at) else { break };
        let (Some(kind), Some(len)) = (two(i), two(i + 8)) else { break };
        let Some(d) = p.get(i + 10..i + 10 + len as usize) else { break };
        if let (A, Ok(b)) = (kind, <[u8; 4]>::try_from(d)) {
            out.push(Ipv4Addr::from(b).into());
        } else if let (AAAA, Ok(b)) = (kind, <[u8; 16]>::try_from(d)) {
            out.push(Ipv6Addr::from(b).into());
        }
        if out.len() == MAX {
            break;
        }
        at = i + 10 + len as usize;
    }
    Some(Answer::Found(out))
}

/// Адреса имени; пусто — у имени их нет. Ошибка — сервер не ответил или отказал.
pub fn ask(server: SocketAddr, host: &str) -> io::Result<Vec<IpAddr>> {
    let name = encode(host).ok_or(io::ErrorKind::InvalidInput)?;
    let any: IpAddr = if server.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
    let s = UdpSocket::bind((any, 0))?;
    s.connect(server)?;
    let mut no = [0; 4];
    ts_sys::random(&mut no);
    let ask = |i: usize, kind: u16| [&no[2 * i..2 * i + 2], &[1, 0, 0, 1, 0, 0, 0, 0, 0, 0], &name, &kind.to_be_bytes(), &[0, 1]].concat();
    let ask = [ask(0, A), ask(1, AAAA)];
    for q in &ask {
        s.send(q)?;
    }
    let mut got: [Option<Vec<IpAddr>>; 2] = [None, None];
    let mut refused = false;
    let mut till = Instant::now() + WAIT;
    // На полпути спрашиваем ещё раз: пакет мог потеряться.
    let mut again = Some(Instant::now() + WAIT / 2);
    let mut b = [0; 4096];
    while got.iter().any(Option::is_none) {
        let now = Instant::now();
        if now >= till {
            break;
        }
        if again.is_some_and(|t| now >= t) {
            again = None;
            for (q, _) in ask.iter().zip(&got).filter(|x| x.1.is_none()) {
                let _ = s.send(q);
            }
        }
        s.set_read_timeout(Some(again.map_or(till, |t| t.min(till)) - now))?;
        let n = match s.recv(&mut b) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => continue,
            Err(_) => break,
        };
        for (i, q) in ask.iter().enumerate().filter(|x| got[x.0].is_none()).collect::<Vec<_>>() {
            got[i] = match parse(&b[..n], q) {
                Some(Answer::Found(v)) => Some(v),
                Some(Answer::Long) => long(server, q).ok(),
                // Отказать могли только в одном из двух: второй ответ всё равно нужен.
                Some(Answer::Refused) => {
                    refused = true;
                    Some(vec![])
                }
                None => None,
            };
            if i == 0 && got[0].as_ref().is_some_and(|v| !v.is_empty()) {
                till = till.min(Instant::now() + REST);
            }
        }
    }
    // Без одного из ответов нельзя сказать, что адреса нет: пусть ответит другой сервер.
    let lost = got.iter().any(Option::is_none);
    let all: Vec<IpAddr> = got.into_iter().flatten().flatten().collect();
    match all.is_empty() {
        true if lost => Err(io::ErrorKind::TimedOut.into()),
        true if refused => Err(bad("сервер DNS отказал")),
        _ => Ok(all),
    }
}

fn long(server: SocketAddr, q: &[u8]) -> io::Result<Vec<IpAddr>> {
    let mut s = TcpStream::connect_timeout(&server, WAIT)?;
    s.set_write_timeout(Some(WAIT))?;
    s.write_all(&[&(q.len() as u16).to_be_bytes(), q].concat())?;
    // Срок на весь ответ: по байту его можно слать часами.
    let till = Instant::now() + WAIT;
    let mut read = |b: &mut [u8]| {
        let mut n = 0;
        while n < b.len() {
            let left = till.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::from(io::ErrorKind::TimedOut));
            }
            s.set_read_timeout(Some(left))?;
            n += match s.read(&mut b[n..])? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                k => k,
            };
        }
        Ok(())
    };
    let mut len = [0; 2];
    read(&mut len)?;
    let mut p = vec![0; u16::from_be_bytes(len) as usize];
    read(&mut p)?;
    match parse(&p, q) {
        Some(Answer::Found(v)) => Ok(v),
        _ => Err(bad("непонятный ответ сервера DNS")),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    pub struct Asked {
        pub name: String,
        pub v6: bool,
    }

    fn reply(q: &[u8], code: u8, ips: &[[u8; 4]]) -> Vec<u8> {
        let mut p = q.to_vec();
        (p[2], p[3], p[7]) = (0x81, 0x80 | code, 0);
        if q[q.len() - 3] == A as u8 {
            p[7] = ips.len() as u8 + 1;
            p.extend([0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 9, 0, 2, 1, b'x']); // CNAME перед адресами
            for ip in ips {
                p.extend([0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 9, 0, 4]);
                p.extend(ip);
            }
        }
        p
    }

    /// Сервер DNS: код ответа и адреса IPv4; второе — сколько вопросов ему задали.
    pub fn server(f: impl Fn(Asked) -> (u8, Vec<[u8; 4]>) + Send + 'static) -> (SocketAddr, Arc<AtomicUsize>) {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (at, n) = (s.local_addr().unwrap(), Arc::new(AtomicUsize::new(0)));
        let count = n.clone();
        std::thread::spawn(move || {
            let mut b = [0; 600];
            while let Ok((n, from)) = s.recv_from(&mut b) {
                count.fetch_add(1, Relaxed);
                let (mut i, mut name) = (12, vec![]);
                while b[i] != 0 {
                    name.push(String::from_utf8_lossy(&b[i + 1..i + 1 + b[i] as usize]).into_owned());
                    i += 1 + b[i] as usize;
                }
                let (code, ips) = f(Asked { name: name.join("."), v6: b[n - 3] == AAAA as u8 });
                let _ = s.send_to(&reply(&b[..n], code, &ips), from);
            }
        });
        (at, n)
    }

    #[test]
    fn answers_are_read_and_rubbish_is_not() {
        let q = [&[7, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], &encode("a.org").unwrap(), &[0, 1, 0, 1]].concat();
        let whole = reply(&q, 0, &[[1, 2, 3, 4], [5, 6, 7, 8]]);
        let ips = |p: &[u8]| if let Some(Answer::Found(v)) = parse(p, &q) { v.len() } else { 99 };
        assert_eq!((ips(&whole), ips(&reply(&q, 3, &[])), ips(&reply(&q, 2, &[]))), (2, 0, 99));
        for (i, x) in [(0, 1), (2, 0x80), (13, 1)] {
            let mut p = whole.clone();
            p[i] ^= x;
            assert!(parse(&p, &q).is_none(), "чужой номер, вопрос вместо ответа, другое имя: {i}");
        }
        (0..whole.len()).for_each(|n| drop(parse(&whole[..n], &q)));
        let mut x = 1u32;
        for _ in 0..20_000 {
            let mut p = whole.clone();
            for _ in 0..3 {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let i = (x >> 8) as usize % p.len();
                p[i] = (x >> 3) as u8;
            }
            let _ = parse(&p, &q);
        }
        assert!(encode(&"a.".repeat(130)).is_none() && encode(&"a".repeat(64)).is_none() && encode("").is_none());
    }

    /// Серверу не нравится вопрос об IPv6, но адрес IPv4 он назвал.
    #[test]
    fn half_an_answer_is_enough() {
        let (at, _) = server(|q| (if q.v6 || q.name == "no.org" { 2 } else { 0 }, vec![[1, 2, 3, 4]]));
        assert_eq!(ask(at, "a.org").unwrap(), [IpAddr::from([1, 2, 3, 4])]);
        assert!(ask(at, "no.org").is_err(), "отказ в обоих: спросить другой сервер");
    }

    /// Первый вопрос потерялся: спрашиваем ещё раз, а не живём с одним IPv6.
    #[test]
    fn lost_question_is_asked_again() {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = s.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut b, mut k) = ([0; 600], 0);
            while let Ok((n, from)) = s.recv_from(&mut b) {
                k += 1;
                if k > 1 {
                    let _ = s.send_to(&reply(&b[..n], 0, &[[1, 2, 3, 4]]), from);
                }
            }
        });
        assert_eq!(ask(at, "a.org").unwrap(), [IpAddr::from([1, 2, 3, 4])]);
    }

    /// Ответ про IPv4 потерялся, а IPv6 у имени нет: это не «имени нет».
    #[test]
    fn half_an_empty_answer_is_an_error() {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = s.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut b = [0; 600];
            while let Ok((n, from)) = s.recv_from(&mut b) {
                if b[n - 3] == AAAA as u8 {
                    let _ = s.send_to(&reply(&b[..n], 0, &[]), from);
                }
            }
        });
        assert!(ask(at, "a.org").is_err());
    }

    /// Сервер шлёт ответ по байту: ждём срок, а не конец.
    #[test]
    fn slow_answer_does_not_hold_us() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            while c.write_all(&[255]).is_ok() {
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let t = Instant::now();
        assert!(long(at, &[0; 20]).is_err());
        assert!(t.elapsed() < WAIT * 2, "{:?}", t.elapsed());
    }

    /// Ответ не поместился в пакет: тот же вопрос по TCP на том же порту.
    #[test]
    fn long_answers_come_over_tcp() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = l.local_addr().unwrap();
        let s = UdpSocket::bind(at).unwrap();
        std::thread::spawn(move || {
            let mut b = [0; 600];
            while let Ok((n, from)) = s.recv_from(&mut b) {
                b[2] = 0x83;
                let _ = s.send_to(&b[..n], from);
            }
        });
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let mut len = [0; 2];
                c.read_exact(&mut len).unwrap();
                let mut q = vec![0; u16::from_be_bytes(len) as usize];
                c.read_exact(&mut q).unwrap();
                let p = reply(&q, 0, &[[4, 4, 4, 4]; 40]);
                c.write_all(&[&(p.len() as u16).to_be_bytes(), &p[..]].concat()).unwrap();
            }
        });
        assert_eq!(ask(at, "big.org").unwrap(), [IpAddr::from([4, 4, 4, 4]); MAX]);
    }
}
