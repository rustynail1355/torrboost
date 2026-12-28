//! Пакеты DNS: ровно столько, сколько нужно mDNS (RFC 6762).

use std::net::IpAddr;

pub const A: u16 = 1;
pub const PTR: u16 = 12;
pub const TXT: u16 = 16;
pub const AAAA: u16 = 28;
pub const SRV: u16 = 33;
pub const ANY: u16 = 255;

/// Старший бит класса: в вопросе — «ответь лично мне», в ответе — «прежнее забудь».
pub const TOP: u16 = 0x8000;
const IN: u16 = 1;
/// Вопросов и записей в одном пакете разбираем не больше.
const MAX: u16 = 64;

/// Имя по частям, без точек: в имени сервера могут быть и точки, и пробелы.
pub type Name = Vec<Vec<u8>>;

pub fn name(s: &str) -> Name {
    s.split('.').map(|p| p.as_bytes().to_vec()).collect()
}

pub fn same(a: &Name, b: &Name) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.eq_ignore_ascii_case(b))
}

#[derive(Debug, PartialEq)]
pub struct Question {
    pub name: Name,
    pub kind: u16,
    pub class: u16,
}

/// Чужой пакет с вопросами.
#[derive(Debug, Default, PartialEq)]
pub struct Query {
    pub id: u16,
    pub asks: Vec<Question>,
    /// Что спрашивающий уже знает: куда ведут записи PTR и сколько секунд им ещё жить.
    pub known: Vec<(Name, u32)>,
}

/// `None` — это не вопрос или пакет испорчен.
pub fn read(b: &[u8]) -> Option<Query> {
    let mut r = Read { b, at: 0 };
    let (id, flags, asks, answers, claims) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?, r.u16()?);
    r.u16()?;
    // Второе — чужая проверка, свободно ли имя: она нас не касается.
    if flags & 0xf800 != 0 || claims > 0 {
        return None;
    }
    let mut q = Query { id, ..Query::default() };
    for _ in 0..asks.min(MAX) {
        q.asks.push(Question { name: r.name()?, kind: r.u16()?, class: r.u16()? });
    }
    if asks > MAX {
        return Some(q);
    }
    for _ in 0..answers.min(MAX) {
        r.name()?;
        let (kind, _, ttl, len) = (r.u16()?, r.u16()?, r.u32()?, r.u16()? as usize);
        let end = r.at + len;
        if kind == PTR {
            q.known.push((r.name()?, ttl));
        }
        r.at = end;
    }
    Some(q)
}

struct Read<'a> {
    b: &'a [u8],
    at: usize,
}

impl Read<'_> {
    fn u16(&mut self) -> Option<u16> {
        let v = self.b.get(self.at..self.at + 2)?;
        self.at += 2;
        Some(u16::from_be_bytes([v[0], v[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        Some((self.u16()? as u32) << 16 | self.u16()? as u32)
    }

    fn name(&mut self) -> Option<Name> {
        let (mut out, mut at, mut size, mut back) = (vec![], self.at, 0, None);
        loop {
            let len = *self.b.get(at)? as usize;
            match len >> 6 {
                0 if len == 0 => break,
                0 => {
                    size += len + 1;
                    if size > 254 {
                        return None;
                    }
                    out.push(self.b.get(at + 1..at + 1 + len)?.to_vec());
                    at += 1 + len;
                }
                3 => {
                    let to = (len & 0x3f) << 8 | *self.b.get(at + 1)? as usize;
                    back.get_or_insert(at + 2);
                    // Ссылка ведёт только назад: иначе имя могло бы не кончиться.
                    if to >= at {
                        return None;
                    }
                    at = to;
                }
                _ => return None,
            }
        }
        self.at = back.unwrap_or(at + 1);
        Some(out)
    }
}

/// Сборка ответа. Повторы имён заменяются ссылками, как это делает TorrServer.
pub struct Write {
    b: Vec<u8>,
    seen: Vec<(Name, u16)>,
}

impl Write {
    /// `ask` — вопрос, который повторяют в ответе: так нужно обычным, не mDNS, программам.
    pub fn new(id: u16, ask: Option<&Question>) -> Write {
        let mut w = Write { b: vec![], seen: vec![] };
        // 0x8400 — это ответ, и отвечает хозяин имени.
        [id, 0x8400, ask.is_some() as u16, 0, 0, 0].into_iter().for_each(|v| w.u16(v));
        if let Some(q) = ask {
            w.name(&q.name, true);
            w.u16(q.kind);
            w.u16(q.class & !TOP);
        }
        w
    }

    fn u16(&mut self, v: u16) {
        self.b.extend(v.to_be_bytes());
    }

    fn name(&mut self, n: &Name, short: bool) {
        for i in 0..n.len() {
            match self.seen.iter().find(|(s, _)| s[..] == n[i..]) {
                Some((_, at)) if short => return self.u16(0xc000 | at),
                Some(_) => {}
                None if self.b.len() < 0x4000 => self.seen.push((n[i..].to_vec(), self.b.len() as u16)),
                None => {}
            }
            let part = &n[i][..n[i].len().min(63)];
            self.b.push(part.len() as u8);
            self.b.extend(part);
        }
        self.b.push(0);
    }

    /// Запись; `extra` — в дополнения, они идут после всех ответов.
    fn record(&mut self, extra: bool, n: &Name, kind: u16, flush: bool, ttl: u32, data: impl FnOnce(&mut Write)) {
        let count = if extra { 10 } else { 6 };
        self.b[count + 1] += 1; // больше 255 записей здесь не бывает
        self.name(n, true);
        self.u16(kind);
        self.u16(if flush { IN | TOP } else { IN });
        self.b.extend(ttl.to_be_bytes());
        let at = self.b.len();
        self.u16(0);
        data(self);
        let len = (self.b.len() - at - 2) as u16;
        self.b[at..at + 2].copy_from_slice(&len.to_be_bytes());
    }

    pub fn ptr(&mut self, n: &Name, ttl: u32, to: &Name) {
        self.record(false, n, PTR, false, ttl, |w| w.name(to, true));
    }

    pub fn srv(&mut self, extra: bool, n: &Name, flush: bool, ttl: u32, port: u16, host: &Name) {
        self.record(extra, n, SRV, flush, ttl, |w| {
            [0, 0, port].into_iter().for_each(|v| w.u16(v));
            w.name(host, false); // RFC 2782 запрещает здесь ссылку
        });
    }

    pub fn txt(&mut self, extra: bool, n: &Name, flush: bool, ttl: u32, lines: &[String]) {
        self.record(extra, n, TXT, flush, ttl, |w| {
            for l in lines {
                let l = &l.as_bytes()[..l.len().min(255)];
                w.b.push(l.len() as u8);
                w.b.extend(l);
            }
        });
    }

    pub fn addr(&mut self, extra: bool, n: &Name, flush: bool, ttl: u32, ip: IpAddr) {
        match ip {
            IpAddr::V4(a) => self.record(extra, n, A, flush, ttl, |w| w.b.extend(a.octets())),
            IpAddr::V6(a) => self.record(extra, n, AAAA, flush, ttl, |w| w.b.extend(a.octets())),
        }
    }

    /// Есть ли хоть один ответ.
    pub fn any(&self) -> bool {
        self.b[7] > 0
    }

    pub fn done(self) -> Vec<u8> {
        self.b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_should() {
        let mut q = vec![0, 7, 0, 0, 0, 2, 0, 1, 0, 0, 0, 0];
        q.extend(b"\x05_http\x04_tcp\x05local\0\0\x0c\x80\x01");
        q.extend(b"\x01x\xc0\x12\0\x21\0\x01"); // x._tcp.local
        q.extend(b"\xc0\x0c\0\x0c\0\x01\0\0\x0c\x80\0\x06\x03a.b\xc0\x0c"); // уже известный ответ
        let r = read(&q).unwrap();
        assert_eq!(r.asks[0], Question { name: name("_http._tcp.local"), kind: PTR, class: 0x8001 });
        assert_eq!((r.id, &r.asks[1].name), (7, &name("x._tcp.local")));
        assert_eq!(r.known, [(vec![b"a.b".to_vec(), b"_http".to_vec(), b"_tcp".to_vec(), b"local".to_vec()], 3200)]);
        assert!(same(&name("_HTTP._tcp.Local"), &r.asks[0].name) && !same(&name("_tcp.local"), &r.asks[0].name));
        // обрывок любой длины — не паника
        for n in 0..q.len() {
            assert!(read(&q[..n]).is_none(), "{n}");
        }
        // ссылка на себя и вперёд
        for to in [12, 14, 200] {
            let mut q = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, to];
            q.extend([0, 12, 0, 1, 0]);
            assert!(read(&q).is_none(), "{to}");
        }
        for flags in [0x80, 0x84, 0x28] {
            let mut q = q.clone();
            q[2] = flags;
            assert!(read(&q).is_none(), "ответы и чужие команды не читаем");
        }
    }

    /// Мусор: каждый байт настоящего вопроса по очереди заменён каждым значением.
    #[test]
    fn junk_does_not_panic() {
        let mut q = vec![0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0];
        q.extend(b"\x01a\x05local\0\0\x0c\0\x01\xc0\x0c\0\x0c\0\x01\0\0\0\x01\0\x02\xc0\x0c");
        for i in 0..q.len() {
            for v in 0..=255 {
                let mut q = q.clone();
                q[i] = v;
                let _ = read(&q);
            }
        }
    }
}
