//! Пиры в домашней сети (BEP 14): при открытии раздачи и раз в пять минут говорим соседям, что у нас открыто, и
//! слушаем, что открыто у них. Дальше роутера эти пакеты не уходят.
//!
//! Живёт в сетевом потоке. Слушаем и без открытых раздач: сосед мог назвать свою раньше, чем мы её откроем.

use crate::rules::SEC;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use ts_contract::Settings;
use ts_sys::lan::{self, Card};
use ts_sys::net::{Poll, Socket};

const GROUPS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 192, 152, 143)), 6771),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0xff15, 0, 0, 0, 0, 0, 0xefc0, 0x988f)), 6771),
];
/// Номера наших соединений в общем ожидании: отсюда и дальше.
pub const FIRST: u64 = u64::MAX - 100;
const EARS: usize = 32;
const EVERY: u64 = 300 * SEC;
/// Не чаще: раздачи могут открывать десятками подряд.
const PAUSE: u64 = 2 * SEC;
/// Как часто смотреть, не сменилась ли сеть.
const LOOK: u64 = 60 * SEC;
/// Длиннее пакет в домашней сети пришлось бы резать на части.
const PACKET: usize = 1400;
/// Столько помним названное соседями: два их срока, как TorrServer.
const KEEP: u64 = 2 * EVERY;
const SEEN: usize = 2000;
/// Больше раздач из одного пакета не берём: в обычный столько и помещается.
const NAMES: usize = 30;
/// Столько пакетов с одной карты забираем за раз.
const BATCH: usize = 32;

struct Ear {
    card: Card,
    to: SocketAddr,
    s: Socket,
}

#[derive(Default)]
pub struct Lpd {
    ears: Vec<Ear>,
    /// По нему узнаём свои же объявления.
    cookie: String,
    look: u64,
    said: u64,
    /// Когда объявить снова.
    at: u64,
    buf: Vec<u8>,
    /// Раздача, у кого она есть и когда он об этом сказал.
    seen: Vec<([u8; 20], SocketAddr, u64)>,
}

impl Lpd {
    /// Открыли раздачу: объявить её, не дожидаясь срока.
    pub fn hurry(&mut self, now: u64) {
        self.at = self.at.min(now.max(self.said + PAUSE));
    }

    /// Настройки сменились: карты выбрать заново.
    pub fn again(&mut self) {
        self.look = 0;
    }

    /// Соседи, у которых есть эта раздача.
    pub fn known(&self, ih: &[u8; 20], now: u64) -> Vec<SocketAddr> {
        self.seen.iter().filter(|s| s.0 == *ih && now - s.2 < KEEP).map(|s| s.1).collect()
    }

    /// `hashes` — раздачи, о которых можно говорить вслух.
    pub fn step(&mut self, set: &Settings, poll: &mut Poll, port: u16, hashes: impl Fn() -> Vec<String>, now: u64) {
        if !(set.lpd && (set.tcp || set.utp)) {
            self.ears.drain(..).for_each(|e| poll.del(&e.s));
            self.seen.clear();
            (self.look, self.at) = (0, 0);
            return;
        }
        if now >= self.look {
            self.look = now + LOOK;
            self.tune(set, poll, now);
            self.seen.retain(|s| now - s.2 < KEEP);
        }
        if now < self.at || self.ears.is_empty() {
            return;
        }
        (self.said, self.at) = (now, now + EVERY);
        let list = hashes();
        for e in &self.ears {
            for m in letters(e.to, port, &self.cookie, &list) {
                let _ = e.s.send_to(&m, &e.to.into()); // не ушло — повторим в срок
            }
        }
    }

    /// Открывает группы на картах, которых ещё нет, и закрывает на тех, что пропали.
    fn tune(&mut self, set: &Settings, poll: &mut Poll, now: u64) {
        if self.cookie.is_empty() {
            let mut r = [0; 8];
            ts_sys::random(&mut r);
            self.cookie = format!("{:016x}", u64::from_be_bytes(r));
        }
        let mut want = choose(lan::cards().unwrap_or_default(), set);
        self.ears.retain(|e| {
            let keep = want.iter().any(|w| (&w.0, w.1) == (&e.card, e.to));
            if !keep {
                poll.del(&e.s);
            }
            keep
        });
        want.retain(|w| !self.ears.iter().any(|e| (&w.0, w.1) == (&e.card, e.to)));
        for (card, to) in want {
            // Не открылась — попробуем в следующий раз.
            if self.ears.len() < EARS
                && let Ok(s) = lan::group(to, &card, 1)
            {
                self.ears.push(Ear { card, to, s });
                self.at = now;
            }
        }
        // Номера сдвинулись. Удаление из ожидания того, чего там нет, безвредно.
        for (i, e) in self.ears.iter().enumerate() {
            poll.del(&e.s);
            poll.add(&e.s, FIRST + i as u64, false);
        }
    }

    /// Что сказали соседи: адрес и названные им раздачи.
    pub fn hear(&mut self, id: u64, now: u64) -> Vec<(SocketAddr, Vec<[u8; 20]>)> {
        let mut out = vec![];
        let Some(e) = self.ears.get((id - FIRST) as usize) else { return out };
        for _ in 0..BATCH {
            let from = match lan::hear(&e.s, &mut self.buf) {
                Ok(a) => ts_sys::net::plain(a).ip(),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => continue,
            };
            // Адрес отправителя легко подделать: верим только соседям по этой же карте.
            if e.card.near(from)
                && let Some((port, hashes)) = read(&self.buf, &self.cookie)
            {
                let from = SocketAddr::new(from, port);
                for h in &hashes {
                    self.seen.retain(|s| (s.0, s.1) != (*h, from));
                    if self.seen.len() >= SEEN {
                        self.seen.remove(0); // самое старое
                    }
                    self.seen.push((*h, from, now));
                }
                out.push((from, hashes));
            }
        }
        out
    }
}

/// На каких картах говорить: домашние, а если адрес для пиров задан, то только его карта.
fn choose(cards: Vec<Card>, set: &Settings) -> Vec<(Card, SocketAddr)> {
    let only = set.listen.map(|a| a.ip().to_canonical()).filter(|ip| !ip.is_unspecified());
    // Порт на `0.0.0.0` соседа по IPv6 не услышит.
    let v4_only = set.listen.is_some_and(|a| a.ip() == IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let v6 = set.ipv6 && set.lpd_ipv6 && !v4_only;
    let mut out = vec![];
    // Карта с адресом из интернета: на том конце не дом, а сеть провайдера.
    let home = |c: &Card| {
        c.addrs.iter().any(|a| match a.0 {
            IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_unique_local(),
        })
    };
    for card in cards.into_iter().filter(|c| !lan::inside(&c.name) && home(c)) {
        for to in GROUPS {
            let fits = |ip: IpAddr| ip.is_ipv4() == to.is_ipv4() && only.is_none_or(|o| o == ip);
            if (to.is_ipv4() || v6) && card.addrs.iter().any(|a| fits(a.0)) {
                out.push((card.clone(), to));
            }
        }
    }
    out
}

/// Объявление. Раздач много — несколько пакетов.
fn letters(to: SocketAddr, port: u16, cookie: &str, hashes: &[String]) -> Vec<Vec<u8>> {
    const LINE: usize = 10 + 40 + 2;
    let one = |part: &[String]| {
        let list: String = part.iter().map(|h| format!("Infohash: {}\r\n", h.to_uppercase())).collect();
        format!("BT-SEARCH * HTTP/1.1\r\nHost: {to}\r\nPort: {port}\r\n{list}cookie: {cookie}\r\n\r\n\r\n").into_bytes()
    };
    hashes.chunks((PACKET - 160) / LINE).map(one).collect()
}

/// Объявление соседа: порт и раздачи. `None` — наше же или не разобрать.
fn read(b: &[u8], own: &str) -> Option<(u16, Vec<[u8; 20]>)> {
    let text = std::str::from_utf8(b).ok()?;
    let mut lines = text.lines();
    if !lines.next()?.starts_with("BT-SEARCH * HTTP/1.") {
        return None;
    }
    let (mut port, mut hashes) = (0, vec![]);
    for (k, v) in lines.map_while(|l| l.split_once(':')) {
        let v = v.trim();
        match &k.trim().to_ascii_lowercase()[..] {
            "port" => port = v.parse().ok()?,
            "infohash" => hashes.extend(Some(v).filter(|v| v.len() == 40).and_then(crate::torrent::hash)),
            "cookie" if v == own => return None,
            _ => {}
        }
    }
    hashes.sort_unstable();
    hashes.dedup();
    hashes.truncate(NAMES);
    (port != 0 && !hashes.is_empty()).then_some((port, hashes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_read_back() {
        let hashes: Vec<String> = (0..60).map(|i| format!("{i:02x}").repeat(20)).collect();
        for to in GROUPS {
            let all = letters(to, 50000, "abc", &hashes);
            assert!(all.len() == 3 && all.iter().all(|m| m.len() <= PACKET), "{:?}", all.iter().map(Vec::len).collect::<Vec<_>>());
            let got: Vec<[u8; 20]> = all.iter().flat_map(|m| read(m, "own").unwrap().1).collect();
            assert_eq!(got, (0..60).map(|i| [i; 20]).collect::<Vec<_>>());
            assert_eq!(read(&all[0], "own").unwrap().0, 50000);
            assert!(read(&all[0], "abc").is_none(), "своё объявление");
        }
        assert!(letters(GROUPS[0], 1, "c", &[]).is_empty());
        assert_eq!(GROUPS[0].to_string(), "239.192.152.143:6771");
        assert_eq!(GROUPS[1], "[ff15::efc0:988f]:6771".parse().unwrap());
    }

    #[test]
    fn rubbish_is_not_a_neighbour() {
        let h = "AB".repeat(20);
        let good = format!("BT-SEARCH * HTTP/1.1\r\nHost: x\r\nport: 6881\r\nINFOHASH: {h}\r\n\r\n\r\n");
        assert_eq!(read(good.as_bytes(), ""), Some((6881, vec![[0xab; 20]])));
        for bad in [
            good.replace("BT-SEARCH", "M-SEARCH"),
            good.replace("6881", "0"),
            good.replace("6881", "99999"),
            good.replace("port", "sort"),
            good.replace(&h, "ABAB"),
            good.replace(&h, &"щ".repeat(20)),
            String::new(),
        ] {
            assert_eq!(read(bad.as_bytes(), ""), None, "{bad}");
        }
        assert_eq!(read(&[255; 40], ""), None);
        let many: String = (0..90).map(|i| format!("Infohash: {}\r\n", format!("{:02x}", i / 2).repeat(20))).collect();
        assert_eq!(read(format!("BT-SEARCH * HTTP/1.1\r\nPort: 1\r\n{many}\r\n").as_bytes(), "").unwrap().1.len(), NAMES);
    }

    #[test]
    fn only_home_cards() {
        let card =
            |name: &str, ips: &[&str]| Card { name: name.into(), index: 1, addrs: ips.iter().map(|s| (s.parse().unwrap(), 24)).collect() };
        let cards = || {
            vec![
                card("eth0", &["192.168.1.5", "fd00::5"]),
                card("wlan0", &["10.0.0.7"]),
                card("docker0", &["172.17.0.1"]),
                card("wan", &["91.10.0.3", "2a02::3", "fe80::3"]),
            ]
        };
        let show = |listen: Option<&str>, ipv6, lpd_ipv6| {
            let set = Settings { listen: listen.map(|a| a.parse().unwrap()), ipv6, lpd_ipv6, ..Settings::default() };
            choose(cards(), &set).iter().map(|c| format!("{}{}", c.0.name, if c.1.is_ipv4() { 4 } else { 6 })).collect::<Vec<_>>()
        };
        assert_eq!(show(None, false, true), ["eth04", "wlan04"], "IPv6 выключен целиком");
        assert_eq!(show(None, true, false), ["eth04", "wlan04"]);
        assert_eq!(show(None, true, true), ["eth04", "eth06", "wlan04"]);
        assert_eq!(show(Some("[::]:1"), true, true), ["eth04", "eth06", "wlan04"]);
        assert_eq!(show(Some("0.0.0.0:1"), true, true), ["eth04", "wlan04"]);
        assert_eq!(show(Some("10.0.0.7:1"), true, true), ["wlan04"]);
        assert!(show(Some("127.0.0.1:1"), true, true).is_empty());
    }
}
