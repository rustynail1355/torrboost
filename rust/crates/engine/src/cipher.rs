//! Шифр пиров в своём потоке. Дорогая часть RC4 — гамма, поток байт, с которым складывают данные. Она зависит только
//! от ключа, поэтому поток `cipher` готовит её заранее, а сетевой лишь складывает: данные из него никуда не уходят,
//! и очередей с ними нет. Сетевой никогда не ждёт: не хватило запаса — считает сам.

use crate::disk::lock;
use crate::mse::Rc4;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};

const CHUNK: usize = 16 << 10;
/// Запас на одно направление одного пира: 128 КБ, и ещё одна часть в работе.
const FULL: usize = 8;
/// Осталось столько — просим пополнить.
const LOW: usize = 4;
/// Кто передал меньше, тому запас не готовим: рукопожатия и редкие просьбы его не окупят.
const START: usize = 64 << 10;

type Chunk = Box<[u8; CHUNK]>;

fn chunk(spare: Option<Chunk>) -> Chunk {
    spare.unwrap_or_else(|| Box::new([0; CHUNK]))
}

struct Stock {
    /// Откуда считать дальше, сразу за последней готовой частью.
    rc4: Rc4,
    /// Сколько раз сетевой поток считал сам: по нему видно, что часть, которую готовили в это время, опоздала.
    own: u64,
    ready: VecDeque<Chunk>,
    spare: Vec<Chunk>,
    /// Просьба пополнить уже в очереди: больше одной от направления там не бывает.
    asked: bool,
}

type Pipe = Mutex<Stock>;

/// Часть запаса в работе: состояние шифра, `Stock::own` на её начало и место.
struct Job(Rc4, u64, Chunk);

/// Взять следующую часть. Считаем без замка и по копии: что бы с этим потоком ни случилось, сетевой её не ждёт.
fn begin(p: &Pipe) -> Option<Job> {
    let mut s = lock(p);
    if s.ready.len() >= FULL {
        s.asked = false;
        return None;
    }
    let (rc4, own, c) = (s.rc4.clone(), s.own, s.spare.pop());
    drop(s);
    Some(Job(rc4, own, chunk(c)))
}

fn finish(p: &Pipe, Job(rc4, own, c): Job) {
    let mut s = lock(p);
    if s.own == own {
        s.rc4 = rc4;
        s.ready.push_back(c);
    } else {
        s.spare.push(c);
    }
}

/// Пополнить запас. Пир ушёл — бросаем на полпути. Возвращает, сколько частей посчитали.
fn fill(p: Arc<Pipe>) -> usize {
    let mut n = 0;
    while Arc::strong_count(&p) > 1
        && let Some(mut j) = begin(&p)
    {
        j.0.fill(&mut j.2[..]);
        finish(&p, j);
        n += 1;
    }
    n
}

type Queue = Sender<Weak<Pipe>>;

/// Поток `cipher`, один на все раздачи. Появляется с первым пиром, которому нужен, а уходит вместе с сетью.
#[derive(Clone, Default)]
pub struct Cipher(Arc<OnceLock<Option<Queue>>>);

impl Cipher {
    /// На одном ядре делить работу не с кем: потока не будет, всё остаётся в сетевом. Ядра считаем здесь, при запуске
    /// сети: сам сетевой поток система или человек могли закрепить за одним ядром, а остальные свободны.
    pub fn new() -> Cipher {
        let c = Cipher::default();
        if std::thread::available_parallelism().is_ok_and(|n| n.get() == 1) {
            let _ = c.0.set(None);
        }
        c
    }

    fn queue(&self) -> Option<&Queue> {
        self.0.get_or_init(start).as_ref()
    }
}

fn start() -> Option<Queue> {
    let (tx, rx) = channel();
    std::thread::Builder::new().name("cipher".into()).stack_size(128 << 10).spawn(move || work(rx)).ok()?;
    Some(tx)
}

fn work(rx: Receiver<Weak<Pipe>>) {
    for p in rx {
        if let Some(p) = p.upgrade() {
            fill(p);
        }
    }
}

/// Шифр одного направления: приёма или отправки.
pub struct Flow {
    pipe: Arc<Pipe>,
    /// Из этой части запаса берём сейчас и сколько уже взяли.
    cur: Option<Chunk>,
    at: usize,
    seen: usize,
    cipher: Option<Cipher>,
}

impl Flow {
    pub fn new(rc4: Rc4) -> Flow {
        let stock = Stock { rc4, own: 0, ready: VecDeque::new(), spare: vec![], asked: false };
        Flow { pipe: Arc::new(Mutex::new(stock)), cur: None, at: 0, seen: 0, cipher: None }
    }

    /// Рукопожатие прошло: дальше запас готовит поток `cipher`.
    pub fn join(&mut self, c: &Cipher) {
        self.cipher = Some(c.clone());
    }

    /// Зашифровать или расшифровать на месте: у RC4 это одно и то же.
    pub fn apply(&mut self, mut d: &mut [u8]) {
        self.seen = self.seen.saturating_add(d.len());
        while !d.is_empty() {
            let Some(c) = self.cur.as_ref().filter(|_| self.at < CHUNK) else {
                if self.more(d) {
                    return;
                }
                continue;
            };
            let n = d.len().min(CHUNK - self.at);
            let (now, rest) = d.split_at_mut(n);
            now.iter_mut().zip(&c[self.at..]).for_each(|(b, k)| *b ^= k);
            self.at += n;
            d = rest;
        }
    }

    /// Взять следующую часть запаса. `true` — запас не нужен, и `d` обработали сразу.
    fn more(&mut self, d: &mut [u8]) -> bool {
        let queue = self.cipher.as_ref().filter(|_| self.seen >= START).and_then(Cipher::queue);
        let mut s = lock(&self.pipe);
        s.spare.extend(self.cur.take());
        let Some(q) = queue else {
            s.rc4.apply(d);
            return true;
        };
        // Запас пуст — считаем целую часть, а не только `d`: пока её тратим, поток успеет уйти вперёд.
        self.cur = s.ready.pop_front().or_else(|| {
            let mut c = chunk(s.spare.pop());
            s.rc4.fill(&mut c[..]);
            s.own += 1;
            Some(c)
        });
        self.at = 0;
        if !s.asked && s.ready.len() <= LOW {
            s.asked = true;
            drop(s);
            let _ = q.send(Arc::downgrade(&self.pipe));
        }
        false
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn key(n: usize) -> Rc4 {
        Rc4::new(&[n as u8 + 1; 20])
    }

    fn flow(n: usize, c: &Cipher) -> Flow {
        let mut f = Flow::new(key(n));
        f.join(c);
        f
    }

    /// Поток, который просьбы получает, но ничего не делает: их видит тест.
    pub fn stuck() -> (Cipher, impl Sized) {
        held()
    }

    fn held() -> (Cipher, Receiver<Weak<Pipe>>) {
        let (tx, rx) = channel();
        (Cipher(Arc::new(OnceLock::from(Some(tx)))), rx)
    }

    /// Прогнать через направление `len` байт частями разной длины и сверить с обычным RC4.
    fn check(f: &mut Flow, plain: &mut Rc4, len: usize, seed: usize) {
        let (mut left, mut n) = (len, seed);
        while left > 0 {
            n = n * 7919 % 100_003;
            let part = [n % 40, n % 1500, n % 70_000, n * 3][n % 4].clamp(1, left);
            let mut a: Vec<u8> = (0..part).map(|i| i.wrapping_mul(n) as u8).collect();
            let mut b = a.clone();
            f.apply(&mut a);
            plain.apply(&mut b);
            assert!(a == b, "часть {part}, осталось {left}");
            left -= part;
        }
    }

    fn state(f: &Flow) -> (usize, bool) {
        let s = lock(&f.pipe);
        (s.ready.len(), s.asked)
    }

    /// Порядок байт у каждого пира свой и не сбивается, сколько бы пиров ни говорили разом.
    #[test]
    fn many_peers_keep_their_order() {
        let c = Cipher(Arc::new(OnceLock::from(start()))); // поток есть и на одном ядре
        let mut all: Vec<_> = (0..20).map(|n| (flow(n, &c), key(n))).collect();
        for round in 0..30 {
            for (n, (f, plain)) in all.iter_mut().enumerate() {
                check(f, plain, 100_000 + n, round * 100 + n + 1);
            }
        }
        let till = Instant::now() + Duration::from_secs(20);
        while !all.iter().all(|(f, _)| matches!(state(f), (LOW.., false))) {
            assert!(Instant::now() < till, "запас не готов");
            std::thread::sleep(Duration::from_millis(1));
        }
        all.iter_mut().for_each(|(f, plain)| check(f, plain, 300_000, 7));
    }

    /// Поток завис: данные верны и не ждут, а очередь к нему не растёт. Ожил — запас не больше положенного.
    #[test]
    fn a_stuck_thread_holds_nobody() {
        let (c, rx) = held();
        let (mut f, mut plain) = (flow(1, &c), key(1));
        check(&mut f, &mut plain, 4 << 20, 5);
        assert_eq!(state(&f), (0, true));
        assert_eq!(rx.try_iter().count(), 1, "просьба одна, сколько бы ни пришло данных");
        assert_eq!((fill(f.pipe.clone()), state(&f)), (FULL, (FULL, false)));
        check(&mut f, &mut plain, FULL * CHUNK + 1000, 9);
        assert_eq!(rx.try_iter().count(), 1);
        let s = lock(&f.pipe);
        assert!(s.ready.len() + s.spare.len() <= FULL + 1, "части запаса используются повторно");
    }

    /// Поток завис посреди части: сетевой обогнал его и не ждал, а опоздавшая часть в дело не идёт.
    #[test]
    fn a_late_part_is_thrown_away() {
        let (c, _rx) = held();
        let (mut f, mut plain) = (flow(1, &c), key(1));
        check(&mut f, &mut plain, START + 1, 5);
        for len in [CHUNK, 5 * CHUNK, 300_000] {
            let mut j = begin(&f.pipe).unwrap();
            j.0.fill(&mut j.2[..]);
            check(&mut f, &mut plain, len, 3);
            finish(&f.pipe, j);
            assert_eq!(state(&f).0, 0);
            check(&mut f, &mut plain, len, 4);
        }
        // А та, что успела, идёт.
        let mut j = begin(&f.pipe).unwrap();
        j.0.fill(&mut j.2[..]);
        finish(&f.pipe, j);
        assert_eq!(state(&f).0, 1);
        check(&mut f, &mut plain, 300_000, 6);
    }

    /// Поток упал или не запустился: считает сетевой.
    #[test]
    fn without_the_thread_all_works() {
        let (gone, rx) = held();
        drop(rx);
        for c in [gone, Cipher(Arc::new(OnceLock::from(None)))] {
            check(&mut flow(2, &c), &mut key(2), 1 << 20, 3);
        }
    }

    /// Пир ушёл, а его просьба ещё в очереди: она пропадает вместе с его памятью, остальных обслуживают.
    #[test]
    fn a_peer_gone_with_a_request_in_the_queue() {
        let (c, rx) = held();
        let mut all: Vec<_> = (0..3).map(|n| (flow(n, &c), key(n))).collect();
        all.iter_mut().for_each(|(f, plain)| check(f, plain, START + CHUNK, 1));
        drop(all.remove(1));
        let left: Vec<_> = rx.try_iter().map(|p| p.upgrade()).collect();
        assert_eq!(left.iter().map(|p| p.is_some()).collect::<Vec<_>>(), [true, false, true]);
        assert!(left.into_iter().flatten().map(fill).eq([FULL, FULL]));
        all.iter_mut().for_each(|(f, plain)| check(f, plain, 300_000, 2));
        // Ушёл, пока ему готовили: дальше не считаем.
        let p = all.remove(0).0.pipe.clone();
        lock(&p).ready.clear();
        assert_eq!(fill(p), 0);
    }

    /// Сеть остановили с просьбами в очереди: поток заканчивается сам.
    #[test]
    fn the_thread_ends_with_the_network() {
        let (c, rx) = held();
        let mut all: Vec<_> = (0..5).map(|n| flow(n, &c)).collect();
        all.iter_mut().enumerate().for_each(|(n, f)| check(f, &mut key(n), 1 << 20, 4));
        let t = std::thread::spawn(|| work(rx));
        drop((c, all));
        t.join().unwrap();
    }

    /// Рукопожатие и пара просьб потока не создают.
    #[test]
    fn a_little_talk_does_not_start_the_thread() {
        let c = Cipher::default();
        check(&mut flow(4, &c), &mut key(4), START - 1, 6);
        assert!(c.0.get().is_none());
        check(&mut flow(4, &c), &mut key(4), 3 * START, 6);
        assert!(c.0.get().is_some());
    }
}
