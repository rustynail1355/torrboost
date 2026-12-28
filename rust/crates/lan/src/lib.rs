//! Объявление сервера в домашней сети: какие карты и адреса называть и один поток, который шлёт и
//! слушает группу на каждой карте. Что именно говорить, решает модуль ([`Talk`]).
//!
//! Сеть бывает не сразу и меняется: ноутбук просыпается в другой, сервер в Docker стартует раньше
//! роутера. Поэтому карты перечитываются раз в [`EVERY`], а не один раз при запуске.

use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::{Duration, Instant};
use ts_module::Home;
use ts_sys::lan::{self, Card};
use ts_sys::net::{Poll, Socket};

/// Как часто смотреть, не изменилась ли сеть, и звать [`Talk::beat`].
pub const EVERY: Duration = Duration::from_secs(30);
/// Больше пакетов в очереди не держим: лишние просьбы остаются без ответа.
const QUEUE: usize = 512;
/// Пакетов за раз с одной карты: остальные подождут, иначе поток запросов не дал бы ничего отправить.
const BATCH: usize = 64;
const BELL: u64 = u64::MAX;

/// Карта и те её адреса, на которых сервер ответит.
#[derive(Clone, Debug, PartialEq)]
pub struct Link {
    pub card: Card,
    pub addrs: Vec<IpAddr>,
}

impl Link {
    /// Адрес, по которому нас видит сосед `from`.
    pub fn facing(&self, from: IpAddr) -> Option<IpAddr> {
        let near = |&&(ip, bits): &&(IpAddr, u8)| lan::same_net(ip, from, bits) && self.addrs.contains(&ip);
        self.card.addrs.iter().find(near).map(|(ip, _)| *ip)
    }

    /// Спросивший — сосед по этой карте, а не кто-то дальше: адрес отправителя легко подделать.
    pub fn near(&self, from: IpAddr) -> bool {
        self.card.near(from)
    }
}

/// Сервер открыт только этому же компьютеру: объявлять его незачем.
pub fn closed(home: &dyn Home) -> bool {
    lan::only_here(home.listen())
}

/// Адрес, по которому сервер видно из дома: первый подходящий, лучше IPv4.
pub fn address(home: &dyn Home) -> Option<IpAddr> {
    let all: Vec<IpAddr> = links(home).into_iter().flat_map(|l| l.addrs).collect();
    all.iter().find(|ip| ip.is_ipv4()).or(all.first()).copied()
}

fn links(home: &dyn Home) -> Vec<Link> {
    choose(lan::cards().unwrap_or_default(), home)
}

fn choose(cards: Vec<Card>, home: &dyn Home) -> Vec<Link> {
    let listen: Vec<IpAddr> = home.listen().iter().map(|ip| ip.to_canonical()).collect();
    // `0.0.0.0` открывает только IPv4, `::` — и то и другое.
    let all = |v4: bool| listen.is_empty() || listen.iter().any(|ip| ip.is_unspecified() && (v4 || ip.is_ipv6()));
    let good = |ip: &IpAddr| {
        let (inner, near) = match ip {
            IpAddr::V4(a) => (a.is_private(), a.is_link_local()),
            IpAddr::V6(a) => (a.is_unique_local(), a.is_unicast_link_local()),
        };
        // Сосед придёт с такого же адреса. Если таким вход закрыт, звать на него нельзя: приложение
        // выбрало бы его и получило отказ. Так бывает с адресами IPv6, видимыми из интернета.
        !near && !ip.is_loopback() && (all(ip.is_ipv4()) || listen.contains(ip)) && (inner || home.admit(*ip))
    };
    let mut out = vec![];
    for card in cards.into_iter().filter(|c| !lan::inside(&c.name)) {
        let (v4, v6): (Vec<IpAddr>, Vec<IpAddr>) = card.addrs.iter().map(|(ip, _)| *ip).filter(good).partition(IpAddr::is_ipv4);
        if v4.len() + v6.len() > 0 {
            out.push(Link { card, addrs: [v4, v6].concat() });
        }
    }
    out
}

/// Что говорить в сети. Всё зовётся из одного потока.
pub trait Talk: Send {
    /// Сеть появилась или изменилась; карты — в `out.ears`.
    fn network(&mut self, out: &mut Out) {
        let _ = out;
    }
    /// Раз в [`EVERY`], первый раз — сразу после `network`.
    fn beat(&mut self, out: &mut Out) {
        let _ = out;
    }
    /// Пакет, пришедший на `out.ears[ear]`. Прислать его мог кто угодно.
    fn heard(&mut self, out: &mut Out, ear: usize, from: SocketAddr, data: &[u8]);
    /// Модуль выключают: что поставлено в очередь без задержки, ещё уйдёт.
    fn bye(&mut self, out: &mut Out);
}

/// Одна группа на одной карте.
pub struct Ear {
    pub link: Link,
    group: SocketAddr,
    s: Socket,
}

struct Letter {
    at: Instant,
    ear: usize,
    to: SocketAddr,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct Out {
    pub ears: Vec<Ear>,
    queue: Vec<Letter>,
}

impl Out {
    /// Ставит пакет в очередь. `to` — кому, `None` — всей группе.
    pub fn send(&mut self, ear: usize, to: Option<SocketAddr>, after: Duration, data: Vec<u8>) {
        if self.queue.len() < QUEUE {
            let to = to.unwrap_or(self.ears[ear].group);
            self.queue.push(Letter { at: Instant::now() + after, ear, to, data });
        }
    }

    /// Отправляет то, чему пора; возвращает время следующего.
    fn flush(&mut self, now: Instant) -> Option<Instant> {
        let ears = &self.ears;
        self.queue.retain(|l| {
            if l.at <= now {
                // Не ушло — повторит следующее объявление или следующий вопрос.
                let _ = ears[l.ear].s.send_to(&l.data, &l.to.into());
            }
            l.at > now
        });
        self.queue.iter().map(|l| l.at).min()
    }
}

/// Работающее объявление. `Drop` прощается с сетью и закрывает соединения.
pub struct Caster {
    stop: Arc<AtomicBool>,
    bell: SocketAddr,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Caster {
    pub fn start(
        name: &'static str,
        groups: &'static [SocketAddr],
        ttl: u32,
        home: Arc<dyn Home>,
        talk: Box<dyn Talk>,
    ) -> io::Result<Caster> {
        let bell = UdpSocket::bind("127.0.0.1:0")?;
        bell.set_nonblocking(true)?;
        let (stop, addr) = (Arc::new(AtomicBool::new(false)), bell.local_addr()?);
        let work = Work { name, groups, ttl, home, talk, bell: bell.into(), stop: stop.clone() };
        let poll = Poll::new()?;
        let thread = std::thread::Builder::new().name(name.into()).stack_size(256 << 10).spawn(move || work.run(poll))?;
        Ok(Caster { stop, bell: addr, thread: Some(thread) })
    }
}

impl Drop for Caster {
    fn drop(&mut self) {
        self.stop.store(true, Release);
        // Не дошло — поток проснётся сам, не позже чем через EVERY.
        let _ = UdpSocket::bind("127.0.0.1:0").and_then(|s| s.send_to(&[0], self.bell));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Work {
    name: &'static str,
    groups: &'static [SocketAddr],
    ttl: u32,
    home: Arc<dyn Home>,
    talk: Box<dyn Talk>,
    bell: Socket,
    stop: Arc<AtomicBool>,
}

impl Work {
    fn run(mut self, mut poll: Poll) {
        poll.add(&self.bell, BELL, false);
        let (mut out, mut events, mut buf) = (Out::default(), vec![], vec![]);
        let (mut was, mut whole): (Option<Vec<Link>>, bool) = (None, true);
        let mut next = Instant::now();
        while !self.stop.load(Acquire) {
            if Instant::now() >= next {
                next = Instant::now() + EVERY;
                let links = links(&*self.home);
                let same = was.as_ref() == Some(&links);
                if !same {
                    out.ears.iter().for_each(|e| poll.del(&e.s));
                    out.queue.clear();
                    out.ears.clear();
                }
                if !same || !whole {
                    let had = out.ears.len();
                    // Открылось не всё — в следующий раз пробуем остальное; открытое не трогаем.
                    whole = self.open(&mut out, &links, !same);
                    out.ears.iter().enumerate().skip(had).for_each(|(i, e)| poll.add(&e.s, i as u64, false));
                    if !same || out.ears.len() > had {
                        self.talk.network(&mut out);
                    }
                    was = Some(links);
                }
                self.talk.beat(&mut out);
            }
            let till = out.flush(Instant::now()).map_or(next, |t| t.min(next));
            let wait = till.saturating_duration_since(Instant::now());
            poll.wait(&mut events, wait.as_millis() as i32 + 1);
            for e in &events {
                if e.id == BELL {
                    let _ = lan::hear(&self.bell, &mut buf);
                    continue;
                }
                let ear = e.id as usize;
                for _ in 0..BATCH {
                    match lan::hear(&out.ears[ear].s, &mut buf) {
                        Ok(from) if self.home.admit(from.ip()) => self.talk.heard(&mut out, ear, from, &buf),
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        _ => {} // чужой или отказ, пришедший вместо пакета
                    }
                }
            }
        }
        out.queue.clear();
        self.talk.bye(&mut out);
        out.flush(Instant::now());
    }

    /// Открывает группы, которых ещё нет. `false` — какая-то не открылась; `say` — сказать об этом.
    fn open(&self, out: &mut Out, links: &[Link], say: bool) -> bool {
        let mut whole = true;
        for link in links {
            for &group in self.groups {
                // Адрес для группы IPv6 нужен любой, хватит и местного (fe80::).
                let fits = link.card.addrs.iter().any(|(ip, _)| ip.is_ipv4() == group.is_ipv4());
                if !fits || out.ears.iter().any(|e| e.group == group && e.link == *link) {
                    continue;
                }
                match lan::group(group, &link.card, self.ttl) {
                    Ok(s) => out.ears.push(Ear { link: link.clone(), group, s }),
                    Err(e) => {
                        whole = false;
                        if say {
                            ts_sys::log!("модуль {}: карта {}: {e}", self.name, link.card.name);
                        }
                    }
                }
            }
        }
        whole
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Sender, channel};
    use ts_http::{Request, Response};

    struct At(Vec<IpAddr>);
    impl Home for At {
        fn port(&self) -> u16 {
            8090
        }
        fn listen(&self) -> &[IpAddr] {
            &self.0
        }
        fn version(&self) -> &'static str {
            "1"
        }
        fn admit(&self, ip: IpAddr) -> bool {
            matches!(ip, IpAddr::V4(a) if a.is_private())
        }
        fn check(&self, _: &Request) -> Option<Response> {
            None
        }
    }

    fn at(l: &[&str]) -> At {
        At(l.iter().map(|s| s.parse().unwrap()).collect())
    }

    #[test]
    fn chooses_addresses() {
        let card =
            |name: &str, ips: &[&str]| Card { name: name.into(), index: 1, addrs: ips.iter().map(|s| (s.parse().unwrap(), 24)).collect() };
        let cards = || {
            vec![
                card("eth0", &["fd00::5", "192.168.1.5", "fe80::1", "2001:db8::5"]),
                card("docker0", &["172.17.0.1"]),
                card("br-73056e5635d3", &["172.18.0.1"]),
                card("vEthernet (WSL (Hyper-V firewall))", &["172.30.0.1"]),
                card("vEthernet (Внешний)", &["10.0.0.7"]),
                card("wlan0", &["169.254.3.4", "8.8.8.8"]),
            ]
        };
        let show = |l: &[&str]| choose(cards(), &at(l)).iter().map(|l| format!("{} {:?}", l.card.name, l.addrs)).collect::<Vec<_>>();
        let whole = ["eth0 [192.168.1.5, fd00::5]", "vEthernet (Внешний) [10.0.0.7]"];
        assert_eq!(show(&[]), whole);
        assert_eq!(show(&["127.0.0.1", "::"]), whole);
        assert_eq!(show(&["127.0.0.1", "::ffff:10.0.0.7"]), whole[1..]);
        assert!(show(&["127.0.0.1"]).is_empty());
        assert_eq!(show(&["0.0.0.0"]), ["eth0 [192.168.1.5]", whole[1]], "IPv6 так не открыт");
        for (l, want) in [(&["127.0.0.1", "::1"][..], true), (&["127.0.0.1", "10.0.0.7"], false), (&[], false), (&["0.0.0.0"], false)] {
            assert_eq!(closed(&at(l)), want, "{l:?}");
        }
        let eth = &choose(cards(), &at(&[]))[0];
        let facing = |s: &str| eth.facing(s.parse().unwrap()).map(|ip| ip.to_string());
        assert_eq!(facing("192.168.1.77").as_deref(), Some("192.168.1.5"));
        assert_eq!((facing("192.168.2.77"), facing("fe80::7"), facing("2001:db8::9")), (None, None, None));
        let near = |s: &str| eth.near(s.parse().unwrap());
        assert_eq!((near("192.168.1.77"), near("fe80::7"), near("10.0.0.9")), (true, true, false));
    }

    struct Echo(Sender<String>);
    impl Talk for Echo {
        fn beat(&mut self, out: &mut Out) {
            for i in 0..out.ears.len() {
                out.send(i, None, Duration::from_millis(20), b"beat".to_vec());
            }
            let _ = self.0.send(format!("beat {}", out.ears.len()));
        }
        fn heard(&mut self, _: &mut Out, _: usize, _: SocketAddr, data: &[u8]) {
            let _ = self.0.send(String::from_utf8_lossy(data).into_owned());
        }
        fn bye(&mut self, out: &mut Out) {
            (0..out.ears.len()).for_each(|i| out.send(i, None, Duration::ZERO, b"bye".to_vec()));
            let _ = self.0.send("bye".into());
        }
    }

    #[test]
    fn talks_and_stops() {
        static GROUP: [SocketAddr; 1] = [SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::new(239, 255, 77, 78)), 47772)];
        let (tx, rx) = channel();
        let c = Caster::start("test", &GROUP, 1, Arc::new(at(&[])), Box::new(Echo(tx))).unwrap();
        let wait = Duration::from_secs(5);
        let first = rx.recv_timeout(wait).unwrap();
        if first != "beat 0" {
            assert_eq!(rx.recv_timeout(wait).unwrap(), "beat", "свой же пакет слышен");
        }
        let t = Instant::now();
        drop(c);
        assert!(t.elapsed() < Duration::from_secs(2), "остановка ждёт: {:?}", t.elapsed());
        assert!(rx.iter().any(|m| m == "bye"));
    }
}
