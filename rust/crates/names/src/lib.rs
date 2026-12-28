//! Адрес по имени для всего, что ходит наружу: трекеры, DHT, модули. Кого спрашивать, решает `network.dns`:
//! систему, свои серверы или систему, а пока она молчит, — запасные.
//!
//! Домашние имена (`jackett`, `nas.lan`) посторонним серверам не называем: их знает только система.

mod wire;

use std::io;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant};
use ts_contract::Dns;

/// Те же, что у TorrServer: Quad9, Google, Cloudflare, OpenDNS.
const SPARE: [&str; 4] = ["9.9.9.9:53", "8.8.8.8:53", "1.1.1.1:53", "208.67.222.222:53"];
/// Имена, которые есть всегда, у разных хозяев: одно из них дома могли запретить. Не нашла система ни одного —
/// значит, она не отвечает.
const KNOWN: [&str; 3] = ["www.google.com", "ya.ru", "www.cloudflare.com"];
/// Молчащая система думает долго: дольше этого остальные имена не пробуем.
const THINK: Duration = Duration::from_secs(3);
/// Столько верим прошлой проверке системы.
const CHECK: Duration = Duration::from_secs(60);

static HOW: RwLock<Dns> = RwLock::new(Dns::Auto);
/// Когда проверяли систему и отвечала ли она.
static SYSTEM: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
/// Какой сервер списка ответил последним: с него и начинаем.
static GOOD: AtomicUsize = AtomicUsize::new(0);

pub fn configure(dns: &Dns) {
    *HOW.write().unwrap_or_else(PoisonError::into_inner) = dns.clone();
    *checked() = None;
    GOOD.store(0, Relaxed);
}

fn checked() -> MutexGuard<'static, Option<(Instant, bool)>> {
    SYSTEM.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Адреса имени или сам адрес, если это он. Ждёт сеть. Нет такого имени — ошибка.
pub fn find(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(vec![(ip, port).into()]);
    }
    let how = HOW.read().unwrap_or_else(PoisonError::into_inner).clone();
    let system = || system(bare, port);
    let ask = |servers: &[SocketAddr]| match hosts(&ts_sys::hosts(), bare) {
        v if !v.is_empty() => Ok(v),
        _ => ask(bare, servers),
    };
    let done = |r: io::Result<Vec<IpAddr>>| r.map(|v| v.into_iter().map(|ip| (ip, port).into()).collect::<Vec<SocketAddr>>());
    match (how, kind(bare)) {
        (Dns::System, _) | (_, Kind::Old) => system(),
        (Dns::Auto, Kind::Home | Kind::Short) => system(),
        (Dns::Auto, Kind::Far) => {
            let spare = || done(ask(&SPARE.map(|s| s.parse().unwrap())));
            if matches!(*checked(), Some((at, false)) if at.elapsed() < CHECK) {
                return spare();
            }
            system().or_else(|e| if answers(alive) { Err(e) } else { spare() })
        }
        // Свой сервер может быть и домашним роутером: он знает имена, которых не знает система.
        (Dns::Own(list), Kind::Short) => system().or_else(|_| done(ask(&list))),
        (Dns::Own(list), Kind::Home) => done(ask(&list)).or_else(|_| system()),
        (Dns::Own(list), Kind::Far) => done(ask(&list)),
    }
}

/// То же для `имя:порт`.
pub fn find_at(place: &str) -> io::Result<Vec<SocketAddr>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "нужно имя:порт");
    let (host, port) = place.rsplit_once(':').ok_or_else(bad)?;
    find(host, port.parse().map_err(|_| bad())?)
}

fn missing() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "у имени нет адреса")
}

fn system(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let v: Vec<_> = (host, port).to_socket_addrs()?.collect();
    if v.is_empty() { Err(missing()) } else { Ok(v) }
}

fn alive() -> bool {
    let t = Instant::now();
    KNOWN.iter().any(|h| t.elapsed() < THINK && system(h, 80).is_ok())
}

/// Отвечает ли система вообще: если да, имени и правда нет. Проверяет один, остальные ждут его ответа.
fn answers(check: impl FnOnce() -> bool) -> bool {
    let mut g = checked();
    if let Some((at, ok)) = *g
        && at.elapsed() < CHECK
    {
        return ok;
    }
    let ok = check();
    *g = Some((Instant::now(), ok));
    ok
}

#[derive(Debug, PartialEq)]
enum Kind {
    /// `127.1` и `0x7f000001`: адреса, записанные по-старому.
    Old,
    /// Без точки: соседний контейнер, компьютер в доме.
    Short,
    Home,
    Far,
}

fn kind(host: &str) -> Kind {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    let last = name.rsplit('.').next().unwrap_or("");
    if last.starts_with(|c: char| c.is_ascii_digit()) {
        Kind::Old
    } else if !name.contains('.') {
        Kind::Short
    } else if ["local", "lan", "home", "internal", "localhost", "localdomain"].contains(&last) || name.ends_with(".home.arpa") {
        Kind::Home
    } else {
        Kind::Far
    }
}

/// Имена, вписанные человеком в файл `hosts`: главнее любого сервера.
fn hosts(file: &str, host: &str) -> Vec<IpAddr> {
    let host = host.trim_end_matches('.');
    let line = |l: &str| {
        let mut w = l.split('#').next()?.split_whitespace();
        let ip = w.next()?.parse().ok()?;
        w.any(|n| n.eq_ignore_ascii_case(host)).then_some(ip)
    };
    file.lines().filter_map(line).collect()
}

/// По очереди, начиная с того, кто ответил в прошлый раз; не ответил никто — ещё круг.
fn ask(host: &str, servers: &[SocketAddr]) -> io::Result<Vec<IpAddr>> {
    let from = GOOD.load(Relaxed);
    let mut last = missing();
    for i in 0..2 * servers.len() {
        let k = (from + i) % servers.len();
        match wire::ask(servers[k], host) {
            Ok(v) => {
                GOOD.store(k, Relaxed);
                return if v.is_empty() { Err(missing()) } else { Ok(v) };
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_of_names() {
        for (n, k) in [
            ("jackett", Kind::Short),
            ("localhost", Kind::Short),
            ("NAS.lan.", Kind::Home),
            ("a.home.arpa", Kind::Home),
            ("127.1", Kind::Old),
            ("0x7f000001", Kind::Old),
            ("tracker.example.org", Kind::Far),
            ("home.example.org", Kind::Far),
        ] {
            assert_eq!(kind(n), k, "{n}");
        }
    }

    #[test]
    fn hosts_file() {
        let f = "# 1.1.1.1 a.org\n127.0.0.1\tlocalhost\n9.8.7.6 x.org A.org # b.org\n::5 a.org\nкаша a.org\n";
        assert_eq!(hosts(f, "a.org."), ["9.8.7.6".parse::<IpAddr>().unwrap(), "::5".parse().unwrap()]);
        assert!(hosts(f, "b.org").is_empty() && hosts(f, "org").is_empty());
    }

    /// Всё, что меняет общие настройки, — в одном тесте: они одни на программу.
    #[test]
    fn who_is_asked() {
        let (good, n) = wire::tests::server(|q| match &q.name[..] {
            "a.org" => (0, vec![[9, 9, 9, 9]]),
            "nas.lan" => (0, vec![[192, 168, 1, 7]]),
            _ => (3, vec![]),
        });
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let broken = wire::tests::server(|_| (2, vec![])).0;
        let asked = || n.swap(0, Relaxed);
        configure(&Dns::Own(vec![silent.local_addr().unwrap(), broken, good]));
        let t = Instant::now();
        assert_eq!(find("a.org", 80).unwrap(), ["9.9.9.9:80".parse().unwrap()]);
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
        let t = Instant::now();
        assert_eq!(find_at("a.org:81").unwrap(), ["9.9.9.9:81".parse().unwrap()]);
        assert!(t.elapsed() < Duration::from_secs(1), "молчащего больше не спрашиваем первым: {:?}", t.elapsed());
        assert_eq!(find("nas.lan", 1).unwrap(), ["192.168.1.7:1".parse().unwrap()]);
        assert!(asked() >= 3);
        // Такого имени нет: у системы не переспрашиваем, ответ окончательный.
        assert_eq!(find("no.example.org", 1).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(asked() <= 2);
        for own in ["127.0.0.1", "[::1]", "localhost"] {
            assert!(find(own, 5).unwrap().iter().all(|a| a.ip().is_loopback()), "{own}");
        }
        assert_eq!(asked(), 0, "свои имена чужому серверу не называем");
        assert!(find_at("a.org").is_err() && find_at("a.org:x").is_err());
        assert!(find("a..org", 1).is_err() && find("имя.рф", 1).is_err());
        configure(&Dns::System);
        assert!(find("localhost", 5).is_ok() && asked() == 0);
        // Система молчит — помним это, а не ждём её каждый раз.
        configure(&Dns::Auto);
        assert!(!answers(|| false) && !answers(|| panic!("проверяли только что")));
        configure(&Dns::Auto);
        assert!(answers(|| true));
    }
}
