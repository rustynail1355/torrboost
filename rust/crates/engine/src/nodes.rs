//! Узлы DHT, которые нам отвечали: одни на весь сервер, чтобы новая раздача не начинала с нуля. Входные узлы из
//! списка бывают недоступны, а без первого живого узла DHT не начинается. Лежат
//! разделом в общем файле памяти, см. [`crate::memory`].
use crate::memory::{date, seconds};
use crate::rules::{SEC, now, unix};
use crate::search::Node;
use std::net::{IpAddr, SocketAddr as Addr};
use std::sync::{Arc, Mutex};

/// Столько узлов помним, IPv4 и IPv6 отдельно: 10–15 поисков по 20–30 ответивших.
const SIZE: usize = 300;
/// Столько секунд узел может молчать, и считаем только время, когда сервер работал: после недели простоя список не
/// стираем, для начала поиска хватает и нескольких живых. Считать молчания подряд нельзя: на мини-ПК узлы замолкали
/// полосами, и из 76 промолчавших через час ответили 62.
const SILENCE: u64 = 86_400;
struct Rec {
    node: Node,
    seen: u64,
    /// Сколько секунд работы сервера молчит; `None` — на последний вопрос ответил.
    quiet: Option<u64>,
    /// Когда промолчал в последний раз, по часам от запуска; 0 — в этом запуске ещё не молчал.
    asked: u64,
}

#[derive(Default)]
pub struct Nodes {
    /// Когда любой раздаче снова можно к трекеру раньше срока.
    pub spare: u64,
    /// Сколько узлов ответили в последнем законченном поиске любой раздачи: IPv4 и IPv6 отдельно, одной из сетей может не быть.
    pub answered: [Option<usize>; 2],
    list: Vec<Rec>,
    pub dirty: bool,
    /// Сколько узлов сейчас в файле.
    saved: usize,
}

pub type Shelf = Arc<Mutex<Nodes>>;

impl Nodes {
    /// Узел ответил. Из одной сети держим один: иначе список занял бы кто-то один.
    pub fn good(&mut self, node: Node) {
        self.put(node, unix(), None);
        self.dirty = true;
    }

    fn put(&mut self, node: Node, seen: u64, quiet: Option<u64>) {
        self.list.retain(|r| home(r.node.1.ip()) != home(node.1.ip()));
        self.list.push(Rec { node, seen, quiet, asked: 0 });
        let v6 = node.1.is_ipv6();
        // Лишним уходит тот, кто молчит дольше всех; молчащих нет — кто дольше всех не отвечал.
        if self.list.iter().filter(|r| r.node.1.is_ipv6() == v6).count() > SIZE
            && let Some(i) = (0..self.list.len())
                .filter(|&i| self.list[i].node.1.is_ipv6() == v6)
                .min_by_key(|&i| (std::cmp::Reverse(self.list[i].quiet), self.list[i].seen))
        {
            self.list.remove(i);
        }
    }

    /// Узел промолчал, хотя другие в это время отвечали.
    pub fn bad(&mut self, a: &Addr) {
        self.silent(a, now() / SEC);
    }

    fn silent(&mut self, a: &Addr, now: u64) {
        let Some(i) = self.list.iter().position(|r| r.node.1 == *a) else { return };
        let r = &mut self.list[i];
        // Время между двумя молчаниями одного запуска: простой и перевод часов сюда не попадают.
        let more = if r.asked == 0 { 0 } else { now.saturating_sub(r.asked) };
        let quiet = r.quiet.map_or(0, |q| q.saturating_add(more));
        (r.quiet, r.asked) = (Some(quiet), now);
        if quiet >= SILENCE {
            self.list.swap_remove(i);
        }
        self.dirty = true;
    }

    /// Записать, не дожидаясь обычного срока: узлов стало больше чем вдвое против файла. Удвоений до [`SIZE`] немного,
    /// поэтому диск это не нагружает, а узлы, найденные при пустом списке, не пропадут, если питание отключат.
    pub fn hurry(&self) -> bool {
        self.list.len() > 2 * self.saved
    }

    /// Список и файл сейчас одинаковы.
    pub fn written(&mut self) {
        (self.dirty, self.saved) = (false, self.list.len());
    }

    pub fn all(&self, v6: bool) -> impl Iterator<Item = &Node> {
        self.list.iter().map(|r| &r.node).filter(move |n| n.1.is_ipv6() == v6)
    }

    #[cfg(test)]
    pub fn silent_ones(&self) -> usize {
        self.list.iter().filter(|r| r.quiet.is_some()).count()
    }

    /// Раздел в файле памяти о пирах: `dht имя адрес последний_ответ [молчит_секунд]`.
    pub fn text(&self) -> String {
        let line = |r: &Rec| {
            let quiet = r.quiet.map_or(String::new(), |s| format!(" {s}"));
            format!("dht {} {} {}{quiet}\n", ts_contract::Hash(r.node.0), r.node.1, date(r.seen))
        };
        self.list.iter().map(line).collect()
    }

    /// Строка этого раздела; непонятную пропускаем.
    pub fn parse(&mut self, line: &str) {
        let f: Vec<&str> = line.split_whitespace().collect();
        if let ["dht", id, a, seen, ref quiet @ ..] = f[..]
            && let (Some(id), Ok(a), Some(seen)) = (unhex(id), a.parse(), seconds(seen))
        {
            // Часы могли убегать вперёд.
            self.put((id, a), u64::min(seen, unix()), quiet.first().and_then(|s| s.parse().ok()));
        }
    }
}

/// Сеть одного хозяина: /24 у IPv4, /64 у IPv6.
fn home(ip: IpAddr) -> [u8; 8] {
    match ip {
        IpAddr::V4(ip) => [ip.octets()[0], ip.octets()[1], ip.octets()[2], 0, 0, 0, 0, 0],
        IpAddr::V6(ip) => std::array::from_fn(|i| ip.octets()[i]),
    }
}

fn unhex(s: &str) -> Option<[u8; 20]> {
    let b: &[u8; 40] = s.as_bytes().try_into().ok()?;
    let mut id = [0; 20];
    for (o, c) in id.iter_mut().zip(b.as_chunks::<2>().0) {
        *o = (char::from(c[0]).to_digit(16)? * 16 + char::from(c[1]).to_digit(16)?) as u8;
    }
    Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(i: u16) -> Node {
        ([i as u8; 20], Addr::new([9, (i >> 8) as u8, i as u8, 1].into(), 5))
    }

    #[test]
    fn remembers_who_answers() {
        let mut n = Nodes::default();
        (0..SIZE as u16 + 5).for_each(|i| n.put(node(i), 100 + i as u64, None));
        assert_eq!(n.all(false).count(), SIZE);
        assert!(!n.all(false).any(|x| *x == node(4)) && n.all(false).any(|x| *x == node(5)), "уходят самые давние");
        n.put(([7; 20], "[2001:db8::1]:5".parse().unwrap()), 1, None);
        assert_eq!((n.all(false).count(), n.all(true).count()), (SIZE, 1), "у IPv6 свои места");
        n.good((node(9).0, "9.0.9.77:6".parse().unwrap()));
        assert_eq!((n.all(false).count(), n.all(false).filter(|x| x.0 == node(9).0).count()), (SIZE, 2), "один узел из одной сети");
    }

    fn has(n: &Nodes, i: u16) -> bool {
        n.all(false).any(|x| *x == node(i))
    }

    /// Выключили и включили.
    fn restart(n: &Nodes) -> Nodes {
        let mut again = Nodes::default();
        n.text().lines().for_each(|l| again.parse(l));
        again
    }

    /// Узел молчит часами и возвращается: уходит он только через сутки, сколько бы раз за это время ни промолчал.
    #[test]
    fn silent_node_leaves_after_a_day() {
        let mut n = Nodes::default();
        (0..2).for_each(|i| n.put(node(i), 100, None));
        (0..100).for_each(|i| n.silent(&node(0).1, 1000 + i));
        n.silent(&node(0).1, 999 + SILENCE);
        assert!(has(&n, 0));
        n.silent(&node(0).1, 1000 + SILENCE);
        assert!(!has(&n, 0) && has(&n, 1));
        n.silent(&node(1).1, 1000);
        n.put(node(1), 2000, None);
        n.silent(&node(1).1, 1000 + SILENCE);
        assert!(has(&n, 1), "ответил — срок сначала");
    }

    /// Срок идёт в секундах, а часы сервера — в микросекундах.
    #[test]
    fn silence_is_counted_in_seconds() {
        let mut n = Nodes::default();
        n.good(node(0));
        n.bad(&node(0).1);
        std::thread::sleep(std::time::Duration::from_millis(100));
        n.bad(&node(0).1);
        assert!(has(&n, 0));
    }

    /// Простой в срок не идёт, сколько бы он ни длился, а набранное до него помним.
    #[test]
    fn time_off_does_not_count() {
        let mut n = Nodes::default();
        n.put(node(0), 100, None); // ответил в 1970 году
        n.silent(&node(0).1, 60);
        n.silent(&node(0).1, 60 + SILENCE / 2);
        for _ in 0..5 {
            n = restart(&n);
            n.silent(&node(0).1, 60);
            assert!(has(&n, 0), "{}", n.text());
        }
        n.silent(&node(0).1, 59 + SILENCE / 2);
        assert!(has(&n, 0));
        n.silent(&node(0).1, 60 + SILENCE / 2);
        assert!(!has(&n, 0), "полсуток до перезапуска и полсуток после");
    }

    /// Часы сбиты в любую сторону: ни один узел от этого не уходит, а время из будущего места навсегда не занимает.
    #[test]
    fn wrong_clock_does_not_clear_the_list() {
        let id = "ab".repeat(20);
        let mut n = Nodes::default();
        for (i, date) in ["1970-01-01T00:01:00Z", "2099-01-01T00:00:00Z", "2026-12-20T00:00:00Z"].iter().enumerate() {
            n.parse(&format!("dht {id} 9.0.{i}.1:5 {date}"));
        }
        // Пятое поле бывает испорчено или из пробной сборки: узел остаётся и считается с нуля.
        n.parse(&format!("dht {id} 9.0.3.1:5 2026-12-20T00:00:00Z 2026-12-20T00:00:00Z"));
        n.parse(&format!("dht {id} 9.0.4.1:5 2026-12-20T00:00:00Z {}", u64::MAX));
        assert!(n.list.iter().all(|r| r.seen <= unix()));
        let all: Vec<Addr> = n.all(false).map(|x| x.1).collect();
        assert_eq!(all.len(), 5);
        all[..4].iter().for_each(|a| (0..3).for_each(|i| n.silent(a, 60 + i)));
        assert_eq!(n.all(false).count(), 5);
        (0..2).for_each(|i| n.silent(&all[4], 60 + i));
        assert_eq!(n.all(false).count(), 4, "огромное число из файла счёт не переполняет");
    }

    #[test]
    fn the_longest_silent_gives_up_its_place() {
        let mut n = Nodes::default();
        (0..SIZE as u16).for_each(|i| n.put(node(i), 100 + i as u64, None));
        for (i, from) in [(8, 1000), (7, 2000)] {
            n.silent(&node(i).1, from);
            n.silent(&node(i).1, 9000);
        }
        for (new, gone) in [(1000, 8), (1001, 7), (1002, 0)] {
            n.put(node(new), 9000, None);
            assert!(!n.all(false).any(|x| *x == node(gone)) && n.all(false).count() == SIZE, "{gone}");
        }
    }

    /// Первые узлы пишем сразу, а дальше — только когда их стало вдвое больше.
    #[test]
    fn first_nodes_are_written_at_once() {
        let mut n = Nodes::default();
        assert!(!n.hurry());
        let mut times = 0;
        for i in 0..2 * SIZE as u16 {
            n.good(node(i));
            if n.hurry() {
                n.written();
                times += 1;
            }
        }
        assert!((5..=9).contains(&times) && n.dirty, "{times}");
    }
}
