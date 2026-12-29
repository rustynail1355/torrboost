//! Память о пирах: один файл `peers.txt` с хорошими и плохими, без привязки к раздаче. Формат —
//! как у версии на Go, файл можно править руками. Плохая метка важнее хорошей. Там же раздел узлов DHT
//! ([`crate::nodes`]): прежние версии его строк не понимают и пропускают.

use crate::disk::lock;
use crate::nodes::Shelf;
use crate::rules::{SEC, now, unix};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};
use ts_contract::Tuning;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    /// Отдавал быстро: зовём первым.
    Good,
    /// Раз за разом подключался и ничего не дал: зовём последним.
    Dead,
    /// Присылал испорченные данные: не подключаем.
    Corrupt,
}

impl Kind {
    const ALL: [(Kind, &'static str); 3] = [(Kind::Good, "good"), (Kind::Dead, "dead"), (Kind::Corrupt, "corrupt")];
    fn name(self) -> &'static str {
        Kind::ALL.iter().find(|k| k.0 == self).map_or("", |k| k.1)
    }
}

struct Rec {
    kind: Kind,
    port: u16, // 0 — неизвестен
    cases: u32,
    last: u64,
    until: u64,
}

#[derive(Default)]
pub struct Memory {
    rec: HashMap<IpAddr, Rec>,
    /// До какого времени не звоним; по часам программы: системные могут перевести.
    dropped: HashMap<IpAddr, u64>,
    tries: HashMap<IpAddr, (u32, u64)>,
    strikes: HashMap<IpAddr, u32>,
    dirty: bool,
    terms: Terms,
    /// Запись, которая идёт сейчас, и когда она началась.
    job: Option<(Receiver<io::Result<()>>, u64)>,
    /// Сколько записей подряд не удалось и раньше какого времени не повторяем.
    fails: u32,
    again: u64,
}

const DAY: u64 = 86400;
/// Запись не удалась: повтор через столько, каждый следующий вдвое позже, но не реже раза в 16 минут.
const AGAIN: u64 = 60 * SEC;
/// Столько ждёт записи остановка: диск бывает зависшим.
const LAST: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 3 });
/// Пишет кто-то один: запись, которая застряла при прошлой остановке, не должна лечь поверх новой.
static ONE: Mutex<()> = Mutex::new(());

/// Раздел `[known_peers]`, времена в секундах.
#[derive(Clone, Copy)]
struct Terms {
    dead_after: u32,
    keep: u64,
    /// Предел срока; столько же помним отбывшего срок, чтобы удвоить следующий.
    keep_max: u64,
    dropped: u64,
    /// После скольких испорченных кусков не подключаем.
    ban_after: u32,
    /// Хороших и плохих, каждых отдельно.
    size: usize,
}

impl Default for Terms {
    fn default() -> Terms {
        Terms::new(&Tuning::default())
    }
}

impl Terms {
    fn new(t: &Tuning) -> Terms {
        let keep_max = t.keep_max.as_secs();
        Terms {
            dead_after: t.dead_after,
            keep: t.keep.as_secs().min(keep_max),
            keep_max,
            dropped: t.dropped.as_secs(),
            ban_after: t.ban_after,
            size: t.known_size,
        }
    }
}

const HEADER: &str = "# Память о пирах. Файл можно править и удалять, пока сервер остановлен.
# good — быстрый, зовём первым; dead — молчит, зовём последним; corrupt — портит данные, не подключаем.
# метка адрес порт(0 — неизвестен) случаев последний_раз действует_до
";
const DHT: &str = "# Узлы DHT, которые отвечали: с них начинается поиск пиров без трекера.
# dht имя адрес последний_ответ [молчит_секунд]
";

impl Memory {
    /// Новые числа действуют на новые записи; лишние сверх `size` убираются сразу.
    pub fn tune(&mut self, t: &Tuning) {
        self.terms = Terms::new(t);
        let was = self.rec.len();
        self.trim();
        self.dirty |= self.rec.len() != was;
    }

    pub fn kind(&self, ip: IpAddr) -> Option<Kind> {
        self.rec.get(&ip).filter(|r| unix() < r.until).map(|r| r.kind)
    }

    pub fn recently_dropped(&self, ip: IpAddr) -> bool {
        self.dropped.get(&ip).is_some_and(|&t| now() < t)
    }

    /// Место в очереди на звонок: 0 — первым, 2 — последним, `None` — не звать.
    pub fn rank(&self, a: SocketAddr) -> Option<u8> {
        match self.kind(a.ip()) {
            Some(Kind::Corrupt) => None,
            Some(Kind::Dead) => Some(2),
            Some(Kind::Good) if self.rec.get(&a.ip()).is_some_and(|r| r.port == 0 || r.port == a.port()) => Some(0),
            _ => Some(1),
        }
    }

    fn put(&mut self, ip: IpAddr, r: Rec) {
        self.rec.insert(ip, r);
        self.dirty = true;
        self.trim();
    }

    /// Хорошие и плохие считаются отдельно; лишней удаляется самая старая запись.
    fn trim(&mut self) {
        let (now, Terms { keep_max, size, .. }) = (unix(), self.terms);
        self.rec.retain(|_, r| now <= if r.kind == Kind::Good { r.until } else { r.until.saturating_add(keep_max) });
        for g in [true, false] {
            let mut v: Vec<(u64, IpAddr)> =
                self.rec.iter().filter(|(_, r)| (r.kind == Kind::Good) == g).map(|(k, r)| (r.last, *k)).collect();
            if v.len() > size {
                v.sort_unstable();
                v[..v.len() - size].iter().for_each(|k| {
                    self.rec.remove(&k.1);
                });
            }
        }
    }

    pub fn mark_bad(&mut self, kind: Kind, ip: IpAddr) {
        if self.kind(ip) == Some(Kind::Corrupt) {
            return; // под запретом попасться заново нельзя
        }
        let (k, c) = self.rec.get(&ip).filter(|r| r.kind != Kind::Good).map_or((kind, 0), |r| (r.kind, r.cases));
        let kind = if k == Kind::Corrupt { k } else { kind };
        let now = unix();
        self.put(
            ip,
            Rec {
                kind,
                port: 0,
                cases: c.saturating_add(1),
                last: now,
                until: now + (self.terms.keep << c.min(4)).min(self.terms.keep_max),
            },
        );
    }

    pub fn mark_good(&mut self, ip: IpAddr, port: u16) {
        let old = self.rec.get(&ip);
        if old.is_some_and(|r| r.kind == Kind::Corrupt) {
            return;
        }
        let port = if port == 0 { old.map_or(0, |r| r.port) } else { port };
        self.tries.remove(&ip);
        let now = unix();
        self.put(ip, Rec { kind: Kind::Good, port, cases: 0, last: now, until: now + self.terms.keep });
    }

    /// Мы сами отключили пира. `quick` — он отдавал быстро, звать можно сразу; `dead` — за всё время
    /// не дал ни блока, хотя другие в это время отдавали.
    pub fn note_dropped(&mut self, ip: IpAddr, quick: bool, dead: bool) {
        if quick {
            return;
        }
        let now = unix();
        let clock = crate::rules::now();
        self.dropped.retain(|_, t| clock < *t);
        let terms = self.terms;
        self.dropped.insert(ip, clock + terms.dropped.saturating_mul(SEC));
        if self.rec.get(&ip).is_some_and(|r| r.kind == Kind::Good) {
            self.rec.remove(&ip);
            self.dirty = true;
        }
        if !dead {
            return;
        }
        self.tries.retain(|_, t| now.saturating_sub(t.1) <= terms.keep);
        let t = self.tries.entry(ip).or_default();
        if t.0 > 0 && now.saturating_sub(t.1) < terms.dropped {
            return; // та же попытка
        }
        *t = (t.0 + 1, now);
        if t.0 >= terms.dead_after {
            self.tries.remove(&ip);
            self.mark_bad(Kind::Dead, ip);
        }
    }

    /// Пир попался на испорченном блоке; `true` — в последний раз, больше не подключаем.
    pub fn strike(&mut self, ip: IpAddr) -> bool {
        let n = self.strikes.entry(ip).or_default();
        *n += 1;
        if *n < self.terms.ban_after {
            return false;
        }
        self.strikes.remove(&ip);
        self.mark_bad(Kind::Corrupt, ip);
        true
    }

    fn text(&self) -> String {
        let mut v: Vec<_> = self.rec.iter().collect();
        v.sort_by_key(|(ip, r)| (r.kind as u8, std::cmp::Reverse(r.last), **ip));
        let line = |(ip, r): (&IpAddr, &Rec)| format!("{} {ip} {} {} {} {}\n", r.kind.name(), r.port, r.cases, date(r.last), date(r.until));
        HEADER.to_string() + &v.into_iter().map(line).collect::<String>()
    }

    /// Непонятные строки пропускаем: файл правят руками.
    fn parse(&mut self, text: &str) {
        for l in text.lines() {
            let f: Vec<&str> = l.split_whitespace().collect();
            let [kind, ip, port, cases, last, until] = f[..] else { continue };
            let Some(&(kind, _)) = Kind::ALL.iter().find(|k| k.1 == kind) else { continue };
            let (Ok(ip), Ok(port), Ok(cases), Some(last), Some(until)) =
                (ip.parse(), port.parse(), cases.parse(), seconds(last), seconds(until))
            else {
                continue;
            };
            if self.rec.get(&ip).is_none_or(|r| r.kind == Kind::Good) {
                self.rec.insert(ip, Rec { kind, port, cases, last, until });
            }
        }
        self.trim();
    }

    pub fn load(&mut self, path: &Path, nodes: &Shelf) {
        if let Ok(s) = std::fs::read(path) {
            let s = String::from_utf8_lossy(&s);
            self.parse(&s);
            let mut nodes = lock(nodes);
            s.lines().for_each(|l| nodes.parse(l));
            nodes.written();
        }
    }

    /// Пишет новое в стороне: сброс на диск занимает и секунды, а сетевой поток ждать не может. Не удалось — помним, что
    /// список не записан, и пробуем снова, не дожидаясь новых пиров.
    pub fn save(&mut self, path: &Path, nodes: &Shelf) {
        self.wait(Duration::ZERO);
        if self.job.is_none() && now() >= self.again {
            self.write(path, nodes);
        }
    }

    /// То же при остановке: дождаться записи и паузу после ошибки не выдерживать.
    pub fn finish(&mut self, path: &Path, nodes: &Shelf) {
        let till = Instant::now() + LAST;
        self.wait(LAST);
        if self.job.is_none() {
            self.write(path, nodes);
            self.wait(till.saturating_duration_since(Instant::now()));
        }
        if self.job.is_some() {
            crate::log!("память о пирах: диск не отвечает, последние изменения могли не записаться");
        }
    }

    fn write(&mut self, path: &Path, nodes: &Shelf) {
        let mut nodes = lock(nodes);
        if !(std::mem::take(&mut self.dirty) | nodes.dirty) {
            return;
        }
        nodes.written();
        let dht = Some(nodes.text()).filter(|t| !t.is_empty()).map_or(String::new(), |t| DHT.to_string() + &t);
        let (path, text, (tx, rx)) = (path.to_owned(), self.text() + &dht, channel());
        crate::find::spawn("peers", move || {
            let _one = lock(&ONE);
            let _ = tx.send(ts_sys::save(&path, text.as_bytes()));
        });
        self.job = Some((rx, now()));
    }

    /// Чем кончилась запись; ждёт её не дольше `d`.
    fn wait(&mut self, d: Duration) {
        let Some((rx, began)) = self.job.take() else { return };
        let r = match rx.recv_timeout(d) {
            Err(RecvTimeoutError::Timeout) => return self.job = Some((rx, began)),
            r => r.unwrap_or_else(|_| Err(io::Error::other("поток записи не запустился"))),
        };
        let Err(e) = r else {
            if std::mem::take(&mut self.fails) > 0 {
                crate::log!("память о пирах снова записывается");
            }
            return;
        };
        self.dirty = true;
        self.again = began + (AGAIN << self.fails.min(4));
        self.fails += 1;
        // Диск бывает полон неделями: в обычный журнал — один раз.
        if self.fails == 1 {
            crate::log!("память о пирах не записана, попробую ещё: {e}");
        } else {
            ts_sys::debug!("память о пирах не записана, попытка {}: {e}", self.fails);
        }
    }
}

/// Дата по Гринвичу: `2026-12-25T13:45:00Z`.
pub fn date(t: u64) -> String {
    let (z, s) = ((t / DAY) as i64 + 719_468, t % DAY);
    let (era, doe) = (z / 146_097, z % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + (m <= 2) as i64;
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

pub fn seconds(s: &str) -> Option<u64> {
    let (d, t) = s.strip_suffix('Z')?.split_once('T')?;
    let nums = |s: &str, c| s.split(c).map(|x| x.parse::<i64>().ok()).collect::<Option<Vec<_>>>();
    let ([y, m, d], [h, min, sec]) = (nums(d, '-')?.try_into().ok()?, nums(t, ':')?.try_into().ok()?);
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || !(0..24).contains(&h) || !(0..60).contains(&min) {
        return None;
    }
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y / 400, y % 400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * DAY as i64 + h * 3600 + min * 60 + sec.clamp(0, 59)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    const A: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
    const B: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2));

    /// Узлы DHT живут в том же файле; прежний файл без них и испорченные строки читаются как раньше.
    #[test]
    fn one_file_for_peers_and_dht() {
        let dir = std::env::temp_dir().join(format!("ts-memory-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("peers.txt");
        let old = "good 192.0.2.1 6881 0 2026-12-24T10:00:00Z 2099-01-01T00:00:00Z\n";
        std::fs::write(&path, old).unwrap();
        let read = || {
            let (mut m, n) = (Memory::default(), Shelf::default());
            m.load(&path, &n);
            (m, n)
        };
        let good = |m: &Memory| m.rank("192.0.2.1:6881".parse().unwrap()) == Some(0);
        let (mut m, n) = read();
        assert!(good(&m) && lock(&n).all(false).count() == 0);
        m.finish(&path, &n);
        assert!(!std::fs::read_to_string(&path).unwrap().contains("dht"), "узлов нет — и раздела нет");
        let (a, b) = (([0xab; 20], "9.0.0.1:5".parse().unwrap()), ([1; 20], "[2001:db8::1]:5".parse().unwrap()));
        lock(&n).good(a);
        lock(&n).good(b);
        assert!(lock(&n).hurry(), "первые узлы ждать минуту не должны");
        m.finish(&path, &n);
        // Иначе сетевой поток переписывал бы файл на каждом круге.
        assert!(!lock(&n).hurry() && !lock(&n).dirty);
        let kept = dir.join("kept.txt");
        std::fs::rename(&path, &kept).unwrap();
        m.finish(&path, &n);
        assert!(!path.exists(), "нового нет — не пишем");
        std::fs::rename(&kept, &path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text + "dht zz 9.0.1.1:5 2026-12-24T10:00:00Z\ndht abab 9.0.2.1:5\ndht\n").unwrap();
        let (m, n) = read();
        let n = lock(&n);
        assert!(!n.hurry() && !n.dirty, "только что прочитали: записывать нечего");
        assert_eq!(n.all(false).chain(n.all(true)).copied().collect::<Vec<_>>(), [a, b]);
        assert!(good(&m) && m.rec.len() == 1, "строки узлов за пиров не приняты");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Место кончилось и появилось: список записан, хотя ничего нового за это время не случилось.
    #[test]
    fn disk_error_does_not_lose_the_list() {
        let dir = std::env::temp_dir().join(format!("ts-memory-full-{}", std::process::id()));
        let path = dir.join("peers.txt");
        let (mut m, n) = (Memory::default(), Shelf::default());
        m.mark_good(A, 6881);
        m.finish(&path, &n); // папки нет
        std::fs::create_dir_all(&dir).unwrap();
        m.save(&path, &n);
        assert!(m.job.is_none() && m.dirty && m.again > now(), "сразу не повторяем");
        m.again = 0;
        m.save(&path, &n);
        m.wait(LAST);
        assert!(std::fs::read_to_string(&path).is_ok_and(|t| t.contains("good 192.0.2.1 6881")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dates() {
        for (t, s) in [(0, "1970-01-01T00:00:00Z"), (951_782_400, "2000-02-29T00:00:00Z"), (1_798_201_500, "2026-12-25T12:25:00Z")] {
            assert_eq!(date(t), s);
            assert_eq!(seconds(s), Some(t));
        }
        for bad in ["", "2026-12-25", "2026-13-01T00:00:00Z", "xZ", "2026-12-25T99:00:00Z"] {
            assert_eq!(seconds(bad), None);
        }
    }

    #[test]
    fn file_from_go_is_read_back() {
        let mut m = Memory::default();
        m.parse("# x\ngood 192.0.2.1 6881 0 2026-12-24T10:00:00Z 2099-01-01T00:00:00Z\ncorrupt 192.0.2.2 0 1 2026-12-24T10:00:00Z 2099-01-01T00:00:00Z\nмусор\ngood 1 2 3 4 5\n");
        assert_eq!((m.kind(A), m.kind(B)), (Some(Kind::Good), Some(Kind::Corrupt)));
        m.mark_good("2001:db8::7".parse().unwrap(), 5);
        let mut n = Memory::default();
        n.parse(&m.text());
        assert_eq!(n.rank("[2001:db8::7]:5".parse().unwrap()), Some(0));
        assert_eq!(n.text(), m.text());
        assert_eq!(n.rank(SocketAddr::new(A, 6881)), Some(0));
        assert_eq!(n.rank(SocketAddr::new(A, 1)), Some(1)); // за тем же адресом может быть другой пир
        assert_eq!(n.rank(SocketAddr::new(B, 1)), None);
    }

    #[test]
    fn silent_peer_goes_last_not_away() {
        let mut m = Memory::default();
        m.mark_bad(Kind::Dead, A);
        assert_eq!(m.rank(SocketAddr::new(A, 1)), Some(2));
        m.mark_good(A, 7);
        assert_eq!(m.rank(SocketAddr::new(A, 7)), Some(0));
    }

    #[test]
    fn second_strike_bans() {
        let mut m = Memory::default();
        assert!(!m.strike(A) && m.kind(A).is_none());
        assert!(m.strike(A) && m.kind(A) == Some(Kind::Corrupt));
        m.mark_good(A, 1);
        assert_eq!(m.kind(A), Some(Kind::Corrupt));
        // Сколько раз прощать, решает настройка.
        m.tune(&Tuning { ban_after: 1, ..Tuning::default() });
        assert!(m.strike(B));
        let mut m = Memory::default();
        m.tune(&Tuning { ban_after: 4, ..Tuning::default() });
        assert_eq!([0; 4].map(|_| m.strike(A)), [false, false, false, true]);
    }

    #[test]
    fn size_is_limited() {
        let mut m = Memory::default();
        (0..400u32).for_each(|i| m.mark_good(Ipv4Addr::from(i + 1).into(), 1));
        assert_eq!(m.rec.len(), 300);
        m.dirty = false;
        m.tune(&Tuning { known_size: 7, ..Tuning::default() });
        assert!(m.rec.len() == 7 && m.dirty);
    }

    #[test]
    fn terms_from_settings() {
        let day = |n: u64| std::time::Duration::from_secs(n * DAY);
        let left = |m: &Memory| (m.rec[&A].until - unix()).div_ceil(DAY);
        let mut m = Memory::default();
        m.mark_bad(Kind::Dead, A);
        assert_eq!(left(&m), 7);
        m.mark_bad(Kind::Dead, A);
        assert_eq!(left(&m), 14);
        assert_eq!((m.terms.dead_after, m.terms.dropped), (3, 30 * 60));
        m.tune(&Tuning { keep: day(2), keep_max: day(5), dropped: day(1), dead_after: 1, ..Tuning::default() });
        m.mark_good(A, 1);
        assert_eq!(left(&m), 2);
        let bad = |m: &mut Memory| {
            m.mark_bad(Kind::Dead, A);
            left(m)
        };
        assert_eq!([bad(&mut m), bad(&mut m), bad(&mut m)], [2, 4, 5]);
        // Одного молчания хватило, а за медленную отдачу не зовём сутки.
        m.note_dropped(B, false, true);
        assert_eq!((m.kind(B), (m.dropped[&B] - now()).div_ceil(DAY * SEC)), (Some(Kind::Dead), 1));
        // Срок больше предела не бывает.
        m.tune(&Tuning { keep: day(9), keep_max: day(3), ..Tuning::default() });
        m.mark_good("192.0.2.3".parse().unwrap(), 1);
        assert_eq!((m.rec[&"192.0.2.3".parse::<IpAddr>().unwrap()].until - unix()).div_ceil(DAY), 3);
    }
}
