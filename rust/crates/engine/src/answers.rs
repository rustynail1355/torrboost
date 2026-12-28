//! Ответы на вопросы других узлов DHT (BEP 5), те же, что у TorrServer: `ping`, `find_node`, `get_peers`. Кто что раздаёт,
//! не помним и не рассказываем, поэтому `token` не даём и объявлений не принимаем.
use crate::rules::SEC;
use crate::search::{Node, far};
use crate::torrent::{get, text};
use std::net::SocketAddr as Addr;

/// Ответов в секунду. Адрес в вопросе можно подделать, а ответ длиннее вопроса: без предела нами заваливали бы других.
const RATE: u32 = 100;
/// Столько ближайших узлов называем.
const NEAR: usize = 8;

pub struct Answers {
    /// Имя нашего узла, до перезапуска одно на все раздачи.
    pub id: [u8; 20],
    from: u64,
    count: u32,
}

impl Answers {
    pub fn new() -> Answers {
        let mut id = [0; 20];
        ts_sys::random(&mut id);
        Answers { id, from: 0, count: 0 }
    }

    /// Ответ на пакет `p`; `None` — это не вопрос или отвечать не будем. `known` — узлы, которые отвечали нам.
    pub fn reply<'a>(&mut self, from: Addr, p: &[u8], known: impl Iterator<Item = &'a Node>, now: u64) -> Option<Vec<u8>> {
        let say = |k: &str| get(p, k).and_then(text);
        let no = say("t").filter(|t| (1..=32).contains(&t.len()))?;
        if say("y") != Some(b"q") || !crate::dial::fit(&from) {
            return None;
        }
        if now - self.from >= SEC {
            (self.from, self.count) = (now, 0);
        }
        self.count += 1;
        if self.count > RATE {
            return None;
        }
        let v6 = from.is_ipv6();
        let to = |k: &str| get(p, "a").and_then(|a| get(a, k)).and_then(text).and_then(|t| <[u8; 20]>::try_from(t).ok());
        let r = match say("q")? {
            b"ping" => Ok(vec![]),
            b"find_node" => to("target").map(|t| near(known, &t, v6)).ok_or((203, "Protocol Error")),
            b"get_peers" => to("info_hash").map(|t| near(known, &t, v6)).ok_or((203, "Protocol Error")),
            b"announce_peer" => Err((203, "Bad Token")),
            _ => Err((204, "Method Unknown")),
        };
        let mut m = b"d".to_vec();
        match r {
            Ok(more) => {
                // Каким мы видим его адрес: узел за роутером узнаёт его только так (BEP 42).
                let you = packed(from);
                m.extend([format!("2:ip{}:", you.len()).as_bytes(), &you, b"1:rd2:id20:", &self.id, &more, b"e"].concat());
            }
            Err((code, why)) => m.extend(format!("1:eli{code}e{}:{why}e", why.len()).bytes()),
        }
        m.extend([format!("1:t{}:", no.len()).as_bytes(), no, b"1:y1:", if m[1] == b'1' { b"e" } else { b"r" }, b"e"].concat());
        Some(m)
    }
}

fn packed(a: Addr) -> Vec<u8> {
    let ip = match a.ip() {
        std::net::IpAddr::V4(ip) => ip.octets().to_vec(),
        std::net::IpAddr::V6(ip) => ip.octets().to_vec(),
    };
    [&ip[..], &a.port().to_be_bytes()].concat()
}

fn near<'a>(known: impl Iterator<Item = &'a Node>, to: &[u8; 20], v6: bool) -> Vec<u8> {
    let mut all: Vec<&Node> = known.filter(|n| n.1.is_ipv6() == v6).collect();
    all.sort_by_cached_key(|n| (far(&n.0, to), n.1));
    all.dedup_by_key(|n| n.1);
    let list: Vec<u8> = all.into_iter().take(NEAR).flat_map(|n| [&n.0[..], &packed(n.1)].concat()).collect();
    [format!("{}{}:", if v6 { "6:nodes6" } else { "5:nodes" }, list.len()).as_bytes(), &list].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: &[u8] = b"d1:ad2:id20:aaaaaaaaaaaaaaaaaaaae1:q4:ping1:t2:xy1:y1:qe";

    fn ask(q: &str, a: &str) -> Vec<u8> {
        format!("d1:ad2:id20:aaaaaaaaaaaaaaaaaaaa{a}e1:q{}:{q}1:t2:xy1:y1:qe", q.len()).into_bytes()
    }

    #[test]
    fn answers_like_a_node() {
        let mut n = Answers { id: [b'n'; 20], from: 0, count: 0 };
        let from: Addr = "9.0.0.1:258".parse().unwrap();
        let known: Vec<Node> =
            (0..20).map(|i| ([i; 20], Addr::new([9, 0, 1, i].into(), 5))).chain([([0; 20], "[2001:db8::1]:5".parse().unwrap())]).collect();
        let mut say = |p: &[u8]| n.reply(from, p, known.iter(), SEC);
        let head = b"d2:ip6:\x09\0\0\x01\x01\x021:rd2:id20:nnnnnnnnnnnnnnnnnnnn";
        assert_eq!(say(Q).unwrap(), [&head[..], b"e1:t2:xy1:y1:re"].concat());
        for q in [
            ask("find_node", "6:target20:\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
            ask("get_peers", "9:info_hash20:\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"),
        ] {
            let r = say(&q).unwrap();
            let list = get(&r, "r").and_then(|r| get(r, "nodes")).and_then(text).unwrap();
            assert_eq!(
                (list.len(), &list[..26]),
                (8 * 26, &[&[0; 20][..], &[9, 0, 1, 0, 0, 5]].concat()[..]),
                "восемь ближайших, ближний первым"
            );
            assert!(list.chunks(26).map(|c| c[0]).eq(0..8) && get(&r, "y").and_then(text) == Some(b"r"));
            assert!(get(&r, "r").and_then(|r| get(r, "token")).is_none(), "объявлений не принимаем");
        }
        assert_eq!(say(&ask("get_peers", "")).unwrap(), b"d1:eli203e14:Protocol Errore1:t2:xy1:y1:ee");
        assert_eq!(say(&ask("announce_peer", "")).unwrap(), b"d1:eli203e9:Bad Tokene1:t2:xy1:y1:ee");
        assert_eq!(say(&ask("zzz", "")).unwrap(), b"d1:eli204e14:Method Unknowne1:t2:xy1:y1:ee");
        for p in [&b"d1:rd2:id20:aaaaaaaaaaaaaaaaaaaae1:t2:xy1:y1:re"[..], b"d1:q4:ping1:y1:qe", b"d", b"d1:t", b""] {
            assert!(say(p).is_none(), "ответ, без номера, мусор");
        }
    }

    #[test]
    fn does_not_flood() {
        let (mut n, from) = (Answers::new(), "9.0.0.1:5".parse().unwrap());
        let mut many = |now| (0..500).filter(|_| n.reply(from, Q, [].iter(), now).is_some()).count();
        assert_eq!((many(SEC), many(SEC + 5), many(2 * SEC)), (100, 0, 100));
    }

    #[test]
    fn ipv6_gets_ipv6() {
        let known: Vec<Node> = vec![([1; 20], "9.0.0.1:5".parse().unwrap()), ([2; 20], "[2001:db8::1]:5".parse().unwrap())];
        let r = Answers::new()
            .reply("[2001:db8::2]:5".parse().unwrap(), &ask("find_node", "6:target20:aaaaaaaaaaaaaaaaaaaa"), known.iter(), SEC)
            .unwrap();
        let r = get(&r, "r").unwrap();
        assert!(get(r, "nodes").is_none() && get(r, "nodes6").and_then(text).unwrap().len() == 38);
    }
}
