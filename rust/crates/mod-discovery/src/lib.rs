//! Обнаружение в домашней сети (Bonjour, он же mDNS): приложения находят сервер сами, без адреса.
//! Имена служб, записи и сроки — как у TorrServer.

mod dns;

use dns::{A, AAAA, ANY, Name, PTR, Query, Question, SRV, TOP, TXT, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ts_lan::{Caster, Out, Talk};
use ts_module::{Context, Def, Home, Module};

pub const DEF: Def = Def { id: "discovery", default: true, paths: &[], events: false, start };

const PORT: u16 = 5353;
static GROUPS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(224, 0, 0, 251)), PORT),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb)), PORT),
];
const SERVICES: [&str; 3] = ["_torrserver._tcp.local", "_http._tcp.local", "_https._tcp.local"];
/// Сколько секунд помнить записи; адреса меняются чаще.
const TTL: u32 = 3200;
const ADDR_TTL: u32 = 120;
/// Обычной, не mDNS, программе срок нужен короткий (RFC 6762, 6.7).
const PLAIN_TTL: u32 = 10;
/// Одно и то же всей группе говорим не чаще (RFC 6762, 6).
const AGAIN: Duration = Duration::from_secs(1);

/// Держит объявление: уронили — сервер попрощался с сетью.
struct Discovery {
    _caster: Caster,
}

impl Module for Discovery {}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    if ts_lan::closed(&*c.home) {
        return Err("сервер открыт только этому компьютеру, объявлять его в сети незачем".into());
    }
    let host = host(&ts_sys::lan::host_name());
    let name = instance(c.set.get("name").map_or("", |s| s), &host);
    let talk = Box::new(Bonjour::new(&name, &host, c.home.clone()));
    let caster = Caster::start("discovery", &GROUPS, 255, c.home, talk).map_err(|e| format!("сеть недоступна: {e}"))?;
    Ok(Box::new(Discovery { _caster: caster }))
}

/// Обрезает по границе буквы: части имени в DNS не длиннее 63 байт.
fn short(s: &str) -> &str {
    s[..s.floor_char_boundary(63)].trim()
}

fn no_local(s: &str) -> &str {
    let s = s.trim().trim_end_matches('.');
    let cut = s.len().saturating_sub(6);
    if s.is_char_boundary(cut) && s[cut..].eq_ignore_ascii_case(".local") { s[..cut].trim_end_matches('.') } else { s }
}

/// Имя, под которым сервер видно в списках. Своё не задано — с именем компьютера, как у DLNA: два
/// сервера с одинаковым именем в одной сети затирали бы друг друга.
fn instance(name: &str, host: &str) -> String {
    let name = no_local(name).replace('.', "-").split_whitespace().collect::<Vec<_>>().join(" ");
    short(&if name.is_empty() { format!("TorrServer: {host}") } else { name }).into()
}

/// Имя компьютера в сети, без `.local`.
fn host(name: &str) -> String {
    let name: String = no_local(name).chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    let name = short(name.trim_matches('-'));
    if name.is_empty() { "torrserver".into() } else { name.into() }
}

struct Service {
    kind: Name,
    /// Сам сервер внутри службы.
    own: Name,
    port: u16,
    lines: Vec<String>,
}

struct Bonjour {
    services: Vec<Service>,
    host: Name,
    /// Имя, по которому спрашивают, какие службы вообще есть.
    all: Name,
    /// Что и на какой карте сказано всей группе за последнюю секунду.
    said: Vec<(Instant, usize, Vec<u8>)>,
}

impl Bonjour {
    fn new(instance: &str, host: &str, home: Arc<dyn Home>) -> Bonjour {
        // Включили, выключили или изменили HTTPS — сервер запускает модуль заново.
        let https = home.https().map(|h| h.mode);
        let only = https.is_some_and(|h| h.only);
        let secret = https.map(|h| h.port);
        let plain = if only { secret } else { Some(home.port()) };
        let service = |(i, port): (usize, Option<u16>)| {
            let kind = dns::name(SERVICES[i]);
            let mut lines = vec![format!("version={}", home.version()), "path=/".into()];
            // На службе https об этом говорить незачем: порт там и так её.
            lines.extend(secret.filter(|_| i < 2).map(|p| format!("https={p}")));
            Some(Service { own: [vec![instance.as_bytes().to_vec()], kind.clone()].concat(), kind, port: port?, lines })
        };
        let services = [plain, plain.filter(|_| !only), secret].into_iter().enumerate().filter_map(service).collect();
        let host = vec![host.as_bytes().to_vec(), b"local".to_vec()];
        Bonjour { services, host, all: dns::name("_services._dns-sd._udp.local"), said: vec![] }
    }

    /// Всё о службе; `flush` — прежние её записи забыть. Об адресах так не просим: то же имя
    /// компьютера объявляет и сама система, а набор адресов у неё может быть другой.
    fn whole(&self, w: &mut Write, s: &Service, addrs: &[IpAddr], flush: bool, ttl: u32) {
        w.srv(false, &s.own, flush, ttl, s.port, &self.host);
        w.txt(false, &s.own, flush, ttl, &s.lines);
        w.ptr(&s.kind, ttl, &s.own);
        w.ptr(&self.all, ttl, &s.kind);
        addrs.iter().for_each(|ip| w.addr(false, &self.host, false, ttl.min(ADDR_TTL), *ip));
    }

    /// Ответ службы `s` на вопрос `a`, если он о ней.
    fn answer(&self, w: &mut Write, s: &Service, a: &Question, q: &Query, addrs: &[IpAddr], ttl: u32) {
        let asked = |kinds: &[u16]| a.kind == ANY || kinds.contains(&a.kind);
        // Спрашивающий сам назвал наш ответ, и тот ещё не устарел.
        let known = |to: &Name| q.known.iter().any(|(n, left)| dns::same(n, to) && *left >= TTL / 2);
        if dns::same(&a.name, &self.all) && asked(&[PTR]) && !known(&s.kind) {
            w.ptr(&self.all, ttl, &s.kind);
        } else if dns::same(&a.name, &s.kind) && asked(&[PTR]) && !known(&s.own) {
            w.ptr(&s.kind, ttl, &s.own);
            w.srv(true, &s.own, false, ttl, s.port, &self.host);
            w.txt(true, &s.own, false, ttl, &s.lines);
            addrs.iter().for_each(|ip| w.addr(true, &self.host, false, ttl.min(ADDR_TTL), *ip));
        } else if dns::same(&a.name, &s.own) && asked(&[SRV, TXT]) {
            self.whole(w, s, addrs, ttl != PLAIN_TTL, ttl);
        }
    }

    /// Пакеты в ответ на `q`: по одному на службу и на вопрос. Второе — ответить лично.
    fn answers(&self, q: &Query, addrs: &[IpAddr], plain: bool) -> Vec<(Vec<u8>, bool)> {
        let ttl = if plain { PLAIN_TTL } else { TTL };
        let mut out = vec![];
        let same = |a: &Question, b: &Question| (a.kind, a.class) == (b.kind, b.class) && dns::same(&a.name, &b.name);
        for (i, a) in q.asks.iter().enumerate().filter(|(_, a)| matches!(a.class & !TOP, 1 | 255)) {
            if q.asks[..i].iter().any(|b| same(a, b)) {
                continue;
            }
            let own = plain || a.class & TOP != 0;
            let new = || Write::new(if own { q.id } else { 0 }, plain.then_some(a));
            for s in &self.services {
                let mut w = new();
                self.answer(&mut w, s, a, q, addrs, ttl);
                out.extend(w.any().then(|| (w.done(), own)));
            }
            if dns::same(&a.name, &self.host) {
                let mut w = new();
                let asked = |ip: &&IpAddr| a.kind == ANY || a.kind == if ip.is_ipv4() { A } else { AAAA };
                addrs.iter().filter(asked).for_each(|ip| w.addr(false, &self.host, false, ttl.min(ADDR_TTL), *ip));
                out.extend(w.any().then(|| (w.done(), own)));
            }
        }
        out
    }
}

impl Talk for Bonjour {
    /// Объявление дважды, с перерывом в секунду: пакет может потеряться.
    fn network(&mut self, out: &mut Out) {
        for ear in 0..out.ears.len() {
            for s in &self.services {
                let mut w = Write::new(0, None);
                self.whole(&mut w, s, &out.ears[ear].link.addrs, true, TTL);
                let b = w.done();
                out.send(ear, None, Duration::ZERO, b.clone());
                out.send(ear, None, Duration::from_secs(1), b);
            }
        }
    }

    fn heard(&mut self, out: &mut Out, ear: usize, from: SocketAddr, data: &[u8]) {
        if !out.ears[ear].link.near(from.ip()) {
            return;
        }
        let Some(q) = dns::read(data) else { return };
        self.said.retain(|(t, ..)| t.elapsed() < AGAIN);
        for (b, own) in self.answers(&q, &out.ears[ear].link.addrs, from.port() != PORT) {
            if !own {
                if self.said.iter().any(|(_, e, x)| (*e, x) == (ear, &b)) {
                    continue;
                }
                self.said.push((Instant::now(), ear, b.clone()));
            }
            out.send(ear, own.then_some(from), Duration::ZERO, b);
        }
    }

    /// Адреса не отзываем: то же имя компьютера объявляет и сама система.
    fn bye(&mut self, out: &mut Out) {
        for ear in 0..out.ears.len() {
            for s in &self.services {
                let mut w = Write::new(0, None);
                w.srv(false, &s.own, true, 0, s.port, &self.host);
                w.txt(false, &s.own, true, 0, &s.lines);
                w.ptr(&s.kind, 0, &s.own);
                out.send(ear, None, Duration::ZERO, w.done());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_http::{Request, Response};

    struct Fake;
    impl Home for Fake {
        fn port(&self) -> u16 {
            8090
        }
        fn listen(&self) -> &[IpAddr] {
            &[IpAddr::V4(Ipv4Addr::LOCALHOST)]
        }
        fn version(&self) -> &'static str {
            "3.0.0"
        }
        fn admit(&self, _: IpAddr) -> bool {
            true
        }
        fn check(&self, _: &Request) -> Option<Response> {
            None
        }
    }

    #[test]
    fn names() {
        // первые — из тестов TorrServer
        for (s, want) in [
            ("", "TorrServer: nuc"),
            ("  ", "TorrServer: nuc"),
            ("My.Server.LOCAL", "My-Server"),
            ("Living  Room TS", "Living Room TS"),
            ("Room.local.", "Room"),
            ("Я", "Я"),
        ] {
            assert_eq!(instance(s, "nuc"), want, "{s:?}");
        }
        assert_eq!(instance(&"я".repeat(40), "nuc"), "я".repeat(31));
        for (s, want) in [("nuc.lan", "nuc-lan"), ("MacBook.local", "MacBook"), ("_x_", "x"), ("", "torrserver"), ("...", "torrserver")] {
            assert_eq!(host(s), want, "{s:?}");
        }
    }

    /// Службы и порты — как у TorrServer в каждом из режимов HTTPS.
    #[test]
    fn https_ports() {
        struct Tls(ts_module::Mode);
        impl Home for Tls {
            fn port(&self) -> u16 {
                8090
            }
            fn listen(&self) -> &[IpAddr] {
                &[]
            }
            fn version(&self) -> &'static str {
                "3"
            }
            fn admit(&self, _: IpAddr) -> bool {
                true
            }
            fn check(&self, _: &Request) -> Option<Response> {
                None
            }
            fn https(&self) -> Option<Arc<ts_module::Https>> {
                Some(Arc::new(ts_module::Https::new(self.0)))
            }
        }
        let said = |only| {
            let home = Arc::new(Tls(ts_module::Mode { port: 8091, redirect: false, http_media: false, only }));
            let b = Bonjour::new("TS", "nuc", home);
            b.services.iter().map(|s| (String::from_utf8_lossy(&s.kind[0]).into_owned(), s.port, s.lines.len())).collect::<Vec<_>>()
        };
        let s = |n: &str, port, lines| (n.to_string(), port, lines);
        assert_eq!(said(false), [s("_torrserver", 8090, 3), s("_http", 8090, 3), s("_https", 8091, 2)]);
        assert_eq!(said(true), [s("_torrserver", 8091, 3), s("_https", 8091, 2)]);
    }

    fn ask(name: Name, kind: u16, class: u16) -> Query {
        Query { id: 5, asks: vec![Question { name, kind, class }], known: vec![] }
    }

    #[test]
    fn answers_only_its_own() {
        let b = Bonjour::new("Зал 1", "nuc", Arc::new(Fake));
        let addrs = ["192.168.1.5".parse().unwrap(), "fd00::5".parse().unwrap()];
        let count =
            |q: &Query, plain| b.answers(q, &addrs, plain).iter().map(|(p, own)| (p[1], p[5], p[7], p[11], *own)).collect::<Vec<_>>();
        let http = dns::name("_HTTP._tcp.local");
        let own: Name = [vec!["Зал 1".as_bytes().to_vec()], dns::name("_http._tcp.local")].concat();
        // номер, вопросов, ответов, дополнений, лично ли
        assert_eq!(count(&ask(http.clone(), PTR, 1), false), [(0, 0, 1, 4, false)]);
        assert_eq!(count(&ask(http.clone(), PTR, 1 | TOP), false), [(5, 0, 1, 4, true)]);
        assert_eq!(count(&ask(http.clone(), PTR, 1), true), [(5, 1, 1, 4, true)], "обычной программе — с вопросом");
        assert_eq!(count(&ask(own.clone(), SRV, 1), false), [(0, 0, 6, 0, false)]);
        assert_eq!(count(&ask(dns::name("_services._dns-sd._udp.local"), PTR, 1), false).len(), 2);
        assert_eq!(count(&ask(dns::name("NUC.local"), A, 1), false), [(0, 0, 1, 0, false)]);
        assert_eq!(count(&ask(dns::name("nuc.local"), ANY, 1), false), [(0, 0, 2, 0, false)]);
        for (n, kind, class) in [("_ipp._tcp.local", PTR, 1), ("_http._tcp.local", A, 1), ("_http._tcp.local", PTR, 3), ("nas.local", A, 1)]
        {
            assert!(count(&ask(dns::name(n), kind, class), false).is_empty(), "{n} {kind} {class}");
        }
        let mut twice = ask(http.clone(), PTR, 1);
        twice.asks.push(Question { name: dns::name("_http._TCP.local"), kind: PTR, class: 1 });
        assert_eq!(count(&twice, false).len(), 1, "повтор вопроса — один ответ");
        // ответ уже знают: свежий не повторяем, устаревший повторяем
        for (left, want) in [(TTL, 0), (TTL / 2 - 1, 1)] {
            assert_eq!(count(&Query { known: vec![(own.clone(), left)], ..ask(http.clone(), PTR, 1) }, false).len(), want, "{left}");
        }
    }

    /// Байт в байт то, что шлёт TorrServer (библиотека zeroconf) с тем же именем, портом и версией.
    #[test]
    fn same_bytes_as_torrserver() {
        let b = Bonjour::new("TS", "nuc", Arc::new(Fake));
        let got = b.answers(&Query { id: 0, ..ask(dns::name("_http._tcp.local"), PTR, 1) }, &["10.0.0.7".parse().unwrap()], false);
        let mut want = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
        want.extend(b"\x05_http\x04_tcp\x05local\0\0\x0c\0\x01\0\0\x0c\x80\0\x05\x02TS\xc0\x0c");
        want.extend(b"\xc0\x28\0\x21\0\x01\0\0\x0c\x80\0\x11\0\0\0\0\x1f\x9a\x03nuc\x05local\0");
        want.extend(b"\xc0\x28\0\x10\0\x01\0\0\x0c\x80\0\x15\x0dversion=3.0.0\x06path=/");
        want.extend(b"\xc0\x3f\0\x01\0\x01\0\0\0\x78\0\x04\x0a\0\0\x07");
        assert_eq!(got, [(want, false)]);
    }

    #[test]
    fn only_this_computer() {
        struct None_;
        impl ts_module::Core for None_ {
            fn list(&self) -> Vec<ts_contract::Torrent> {
                vec![]
            }
            fn shelf(&self) -> Vec<(ts_contract::Torrent, ts_module::Card)> {
                vec![]
            }
            fn open(&self, _: ts_contract::Hash, _: Duration) -> Option<ts_contract::Torrent> {
                None
            }
            fn stored(&self, _: ts_contract::Hash) -> bool {
                false
            }
            fn reader(&self, _: ts_contract::Hash, _: usize) -> ts_contract::Result<Box<dyn ts_contract::Reader>> {
                Err(ts_contract::Error::NoTorrent)
            }
        }
        let c = Context {
            dir: "".into(),
            core: Arc::new(None_),
            home: Arc::new(Fake),
            set: Default::default(),
            direct: true,
            on: Default::default(),
        };
        assert!(start(c).is_err());
    }
}
