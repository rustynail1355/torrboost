//! Какой блок у кого просить. Порядок форка: сначала редкие куски, которые у пира есть, потом окно от места
//! чтения вперёд. Блок, который обещали и не прислали за секунду, снова можно просить — у другого.
//! Свободные блоки — битовая карта, поэтому пробуждение пира не перебирает куски и блоки заново.
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;

pub const BLOCK: usize = 16384;
const LOADING: usize = 50; // столько недокачанных кусков сразу (ConnectionsLimit)

pub struct Open {
    free: Vec<u64>,
    again: Vec<u64>, // просрочены: можно попросить у другого
    got: Vec<u64>,
    at: Vec<u32>,      // мс последнего запроса
    from: Vec<IpAddr>, // кто прислал
    cnt: Vec<u8>,      // у скольких пиров сейчас просим
    nfree: usize,
    nagain: usize,
    ngot: usize,
    check: u64, // раньше этого просроченных не будет
}

pub enum Piece {
    Missing,
    Open(Box<Open>),
    Written(Vec<IpAddr>), // все блоки пришли, хеш проверяется; кто прислал
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Req {
    pub piece: u32,
    pub block: u32,
}

/// Номера кусков, `end` — включительно.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Window {
    pub begin: usize,
    pub at: usize,
    pub end: usize,
}

pub struct Pick {
    pub pieces: Vec<Piece>,
    /// Окна читателей: куски кэша от `begin` до `end`, плеер стоит на `at`.
    windows: Vec<Window>,
    /// Столько шагов от каждого плеера уже скачано: их не перебираем.
    skip: usize,
    /// Ближние недокачанные куски по порядку, не больше `LOADING`: окно бывает в десятки тысяч кусков, а
    /// спрашивают его по разу на пира. `stale` — кусок скачан или потерян, составить заново.
    near: Vec<usize>,
    stale: bool,
    /// Куски, которые скачиваем в файлы, по порядку: от первого до следующего за последним.
    later: Vec<(usize, usize)>,
    /// Из них ближние недокачанные, не больше `far_room`; `far_skip` — столько первых уже скачано.
    far: Vec<usize>,
    far_room: usize,
    far_skip: usize,
    /// Первые столько отрезков `later` — для просмотра, предел скачивания их не касается.
    pub lead: usize,
    /// Столько блоков разрешает предел скачивания.
    pub far_left: usize,
    /// Просмотру сейчас ничего не нужно: можно качать и `later`.
    pub idle: bool,
    /// Запас у плееров большой: первые `lead` отрезков качаем раньше окна.
    pub early: bool,
    /// (кусок, адрес): не просить, пока спор о том, кто портит, не решён.
    pub avoid: HashSet<(u32, IpAddr)>,
    /// Кусок целиком поручен одному адресу: остальных, и пришедших позже, о нём не просим.
    pub only: HashMap<u32, IpAddr>,
    blocks: usize,
    last_blocks: usize,
    /// Через сколько миллисекунд невыполненный блок можно просить у другого.
    repeat: u64,
}

pub fn bit(v: &[u64], i: usize) -> bool {
    v[i / 64] >> (i % 64) & 1 == 1
}

impl Pick {
    pub fn new(count: usize, piece_len: usize, total: u64) -> Self {
        let last = total - (count as u64 - 1) * piece_len as u64;
        Pick {
            pieces: (0..count).map(|_| Piece::Missing).collect(),
            windows: vec![],
            skip: 0,
            near: vec![],
            stale: true,
            later: vec![],
            far: vec![],
            far_room: 0,
            far_skip: 0,
            lead: 0,
            far_left: usize::MAX,
            idle: false,
            early: false,
            avoid: HashSet::new(),
            only: HashMap::new(),
            blocks: piece_len.div_ceil(BLOCK),
            last_blocks: (last as usize).div_ceil(BLOCK),
            repeat: 1000,
        }
    }

    pub fn repeat_after(&mut self, ms: u64) {
        if ms == self.repeat {
            return;
        }
        self.repeat = ms;
        // Срок стал короче — просроченные могли появиться раньше, чем мы собирались смотреть.
        for p in &mut self.pieces {
            if let Piece::Open(o) = p {
                o.check = 0;
            }
        }
    }

    pub fn count(&self, p: usize) -> usize {
        if p + 1 == self.pieces.len() { self.last_blocks } else { self.blocks }
    }

    /// Можно ли просить этот кусок у этого адреса.
    pub fn allows(&self, p: u32, ip: IpAddr) -> bool {
        self.only.get(&p).is_none_or(|a| *a == ip) && (self.avoid.is_empty() || !self.avoid.contains(&(p, ip)))
    }

    pub fn missing(&self, p: usize) -> bool {
        matches!(self.pieces[p], Piece::Missing | Piece::Open(_))
    }

    pub fn set_windows(&mut self, v: Vec<Window>) {
        let last = self.pieces.len() - 1;
        self.windows = v.into_iter().map(|w| Window { begin: w.begin.min(last), at: w.at.min(last), end: w.end.min(last) }).collect();
        (self.skip, self.stale) = (0, true);
    }

    /// Что скачивать, когда плеерам ничего не нужно, и сколько кусков начинать сразу.
    pub fn set_later(&mut self, v: Vec<(usize, usize)>, lead: usize, room: usize) {
        self.lead = lead;
        (self.later, self.far_room, self.far_skip, self.stale) = (v, room, 0, true);
    }

    /// Скачиваем в файлы, и сейчас это можно.
    pub fn loading(&self) -> bool {
        self.idle && !self.later.is_empty()
    }

    /// Кусок нужен просмотру, а не скачиванию в файлы.
    fn leads(&self, p: usize) -> bool {
        self.later[..self.lead].iter().any(|r| (r.0..r.1).contains(&p))
    }

    /// Недокачанные куски, которые скачиваем в файлы.
    fn lack(&self) -> impl Iterator<Item = usize> + '_ {
        let all = self.later.iter().flat_map(|r| r.0..r.1).skip(self.far_skip);
        all.filter(|p| self.missing(*p))
    }

    /// О куске есть кому просить: его держит окно или его скачиваем в файлы.
    pub fn wanted(&self, p: usize) -> bool {
        self.held(p) || self.loading() && self.later.iter().any(|r| (r.0..r.1).contains(&p))
    }

    /// Есть ли у пира хоть что-то нужное.
    pub fn useful(&self, have: &[u64]) -> bool {
        self.window(usize::MAX).any(|p| bit(have, p)) || self.loading() && self.lack().any(|p| bit(have, p))
    }

    /// Кусок уже есть.
    pub fn have(&mut self, p: usize) {
        self.pieces[p] = Piece::Done;
        self.stale = true;
    }

    /// Кусок держит окно хотя бы одного читателя.
    pub fn held(&self, p: usize) -> bool {
        self.windows.iter().any(|w| (w.begin..=w.end).contains(&p))
    }

    fn depth(&self) -> usize {
        self.windows.iter().map(|w| w.end + 1 - w.at).max().unwrap_or(0)
    }

    /// Кусок в `d` шагах впереди плеера `w`.
    fn step(&self, w: usize, d: usize) -> Option<usize> {
        let w = self.windows[w];
        (w.at + d <= w.end).then_some(w.at + d)
    }

    /// Недокачанные куски, не больше `n`: сначала ближние к плеерам, у всех плееров поровну.
    pub fn window(&self, n: usize) -> impl Iterator<Item = usize> + '_ {
        let all = (self.skip..self.depth()).flat_map(move |d| (0..self.windows.len()).filter_map(move |w| self.step(w, d)));
        all.filter(|&p| self.missing(p)).take(n)
    }

    /// Впереди всех плееров всё скачано, и в файлы качать нечего.
    pub fn full(&self) -> bool {
        self.window(1).next().is_none() && !(self.loading() && self.lack().next().is_some())
    }

    /// Передвинуть начало перебора за уже скачанное и составить список ближних кусков.
    pub fn settle(&mut self) {
        if !std::mem::take(&mut self.stale) {
            return;
        }
        let depth = self.depth();
        while self.skip < depth && (0..self.windows.len()).all(|w| self.step(w, self.skip).is_none_or(|p| !self.missing(p))) {
            self.skip += 1;
        }
        let mut near = std::mem::take(&mut self.near);
        near.clear();
        near.extend(self.window(LOADING));
        self.near = near;
        let mut far = std::mem::take(&mut self.far);
        far.clear();
        if !self.later.is_empty() {
            self.far_skip += self.later.iter().flat_map(|r| r.0..r.1).skip(self.far_skip).take_while(|p| !self.missing(*p)).count();
            far.extend(self.lack().take(self.far_room));
        }
        self.far = far;
    }

    /// Кусок придётся качать заново. Возвращает, кто прислал блоки, если он был собран.
    pub fn lose(&mut self, p: usize) -> Vec<IpAddr> {
        (self.skip, self.far_skip, self.stale) = (0, 0, true);
        match std::mem::replace(&mut self.pieces[p], Piece::Missing) {
            Piece::Written(f) => f,
            _ => vec![],
        }
    }

    fn open(&mut self, p: usize) -> Option<&mut Open> {
        if let Piece::Missing = self.pieces[p] {
            let c = self.count(p);
            let mut free = vec![!0u64; self.blocks.div_ceil(64)];
            for i in c..free.len() * 64 {
                free[i / 64] &= !(1 << (i % 64));
            }
            let z = vec![0u64; free.len()];
            self.pieces[p] = Piece::Open(Box::new(Open {
                free,
                again: z.clone(),
                got: z,
                at: vec![0; c],
                from: vec![IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED); c],
                cnt: vec![0; c],
                nfree: c,
                nagain: 0,
                ngot: 0,
                check: 0,
            }));
        }
        match &mut self.pieces[p] {
            Piece::Open(o) => Some(o),
            _ => None,
        }
    }

    /// Запросы для пира: они дописываются в его очередь `q`, возвращается, сколько добавлено.
    pub fn take(&mut self, w: Want, scarce: &[usize], q: &mut VecDeque<Req>) -> usize {
        let was = q.len();
        for &p in scarce {
            if bit(w.have, p) && self.missing(p) {
                self.take_from(p, w.ip, w.n.saturating_sub(q.len() - was), w.now, true, q);
            }
        }
        self.settle();
        for i in 0..if self.early && self.loading() && self.lead > 0 { self.far.len() } else { 0 } {
            let p = self.far[i];
            if q.len() - was >= w.n || !self.leads(p) {
                break; // отрезки `lead` стоят в списке первыми
            }
            if bit(w.have, p) && self.missing(p) {
                self.take_from(p, w.ip, w.n - (q.len() - was), w.now, true, q);
            }
        }
        for i in 0..self.near.len() {
            let p = self.near[i];
            if q.len() - was >= w.n {
                break;
            }
            if bit(w.have, p) && self.missing(p) {
                self.take_from(p, w.ip, w.n - (q.len() - was), w.now, true, q);
            }
        }
        // Скачивание не спешит: пока есть блоки, которых не просили ни у кого, второй раз те же не просим.
        for again in [false, true] {
            for i in 0..if self.loading() && (self.far_left > 0 || self.lead > 0) { self.far.len() } else { 0 } {
                let p = self.far[i];
                if q.len() - was >= w.n {
                    break;
                }
                if bit(w.have, p) && self.missing(p) {
                    let (free, had) = (self.leads(p), q.len());
                    let n = (w.n - (had - was)).min(if free { usize::MAX } else { self.far_left });
                    self.take_from(p, w.ip, n, w.now, again, q);
                    if !free {
                        self.far_left -= q.len() - had;
                    }
                }
            }
        }
        q.len() - was
    }

    /// `again` — и то, что уже просили у другого, а он не прислал вовремя.
    fn take_from(&mut self, p: usize, ip: IpAddr, mut n: usize, now: u64, again: bool, q: &mut VecDeque<Req>) {
        if n == 0 || !self.allows(p as u32, ip) {
            return;
        }
        let repeat = self.repeat;
        let Some(o) = self.open(p) else { return };
        if o.nfree + if again { o.nagain } else { 0 } == 0 {
            return;
        }
        for w in 0..o.free.len() {
            let mut m = o.free[w] | if again { o.again[w] } else { 0 };
            while n > 0 && m != 0 {
                let b = m.trailing_zeros() as usize;
                m &= m - 1;
                let r = Req { piece: p as u32, block: (w * 64 + b) as u32 };
                if o.again[w] >> b & 1 == 1 {
                    if q.contains(&r) {
                        continue; // сам же и задерживает
                    }
                    o.again[w] &= !(1 << b);
                    o.nagain -= 1;
                } else {
                    o.free[w] &= !(1 << b);
                    o.nfree -= 1;
                }
                o.asked(w * 64 + b, now, repeat);
                q.push_back(r);
                n -= 1;
            }
        }
    }

    /// Просроченные запросы.
    pub fn expire(&mut self, now: u64) {
        let (ms, repeat) = (now / 1000, self.repeat);
        for p in 0..self.pieces.len() {
            let Piece::Open(o) = &mut self.pieces[p] else { continue };
            if ms < o.check {
                continue;
            }
            let mut next = ms + repeat;
            for w in 0..o.free.len() {
                let mut m = !(o.free[w] | o.again[w] | o.got[w]);
                while m != 0 {
                    let b = m.trailing_zeros() as usize;
                    m &= m - 1;
                    let Some(&at) = o.at.get(w * 64 + b) else { break };
                    let age = (ms as u32).wrapping_sub(at) as u64; // за 49 суток счёт идёт по кругу
                    if age >= repeat {
                        o.again[w] |= 1 << b;
                        o.nagain += 1;
                    } else {
                        next = next.min(ms + repeat - age);
                    }
                }
            }
            o.check = next;
        }
    }

    /// Блок ещё не пришёл.
    pub fn wants(&self, p: usize, b: usize) -> bool {
        match &self.pieces[p] {
            Piece::Open(o) => b < o.at.len() && !bit(&o.got, b),
            Piece::Missing => b < self.count(p),
            _ => false,
        }
    }

    /// Срок просьбы о блоке вышел.
    pub fn overdue(&self, r: Req) -> bool {
        matches!(&self.pieces[r.piece as usize], Piece::Open(o) if bit(&o.again, r.block as usize))
    }

    /// Просьбу повторили у того же пира: срок идёт заново, а просящих не прибавилось.
    pub fn renew(&mut self, r: Req, now: u64) {
        if let Piece::Open(o) = &mut self.pieces[r.piece as usize]
            && bit(&o.again, r.block as usize)
        {
            o.again[r.block as usize / 64] &= !(1 << (r.block % 64));
            o.nagain -= 1;
            o.cnt[r.block as usize] = o.cnt[r.block as usize].saturating_sub(1);
            o.asked(r.block as usize, now, self.repeat);
        }
    }

    /// Блок просят мимо обычного порядка. `false` — просить его уже незачем.
    pub fn hedged(&mut self, r: Req, now: u64) -> bool {
        let repeat = self.repeat;
        let Some(o) = self.open(r.piece as usize) else { return false };
        let (w, m) = (r.block as usize / 64, 1u64 << (r.block % 64));
        if o.free[w] & m != 0 {
            o.free[w] &= !m;
            o.nfree -= 1;
        }
        if o.again[w] & m != 0 {
            o.again[w] &= !m;
            o.nagain -= 1;
        }
        o.asked(r.block as usize, now, repeat);
        true
    }

    /// Запрос снят: пир ушёл, перестал давать или кусок больше не нужен.
    pub fn give_back(&mut self, r: Req) {
        if let Piece::Open(o) = &mut self.pieces[r.piece as usize] {
            let b = r.block as usize;
            o.cnt[b] = o.cnt[b].saturating_sub(1);
            let (w, m) = (b / 64, 1u64 << (b % 64));
            if o.cnt[b] == 0 && o.got[w] & m == 0 && o.free[w] & m == 0 {
                o.free[w] |= m;
                o.nfree += 1;
                if o.again[w] & m != 0 {
                    o.again[w] &= !m;
                    o.nagain -= 1;
                }
            }
        }
    }

    /// Просьбу сняли, а блок пришёл: `got` вычтет его из счёта просьб второй раз.
    pub fn came_late(&mut self, r: Req) {
        if let Piece::Open(o) = &mut self.pieces[r.piece as usize] {
            o.cnt[r.block as usize] = o.cnt[r.block as usize].saturating_add(1);
        }
    }

    /// (блок новый, его ждут ещё от кого-то, кусок собран)
    pub fn got(&mut self, p: usize, b: usize, ip: IpAddr) -> (bool, bool, bool) {
        let Piece::Open(o) = &mut self.pieces[p] else { return (false, false, false) };
        o.cnt[b] = o.cnt[b].saturating_sub(1);
        let (w, m) = (b / 64, 1u64 << (b % 64));
        if o.got[w] & m != 0 {
            return (false, false, false);
        }
        o.got[w] |= m;
        o.ngot += 1;
        o.from[b] = ip;
        if o.free[w] & m != 0 {
            o.free[w] &= !m;
            o.nfree -= 1;
        }
        if o.again[w] & m != 0 {
            o.again[w] &= !m;
            o.nagain -= 1;
        }
        let (more, full) = (o.cnt[b] > 0, o.ngot == o.at.len());
        if full {
            let from = std::mem::take(&mut o.from);
            self.pieces[p] = Piece::Written(from);
            self.stale = true;
        }
        (true, more, full)
    }

    /// Сумма куска сошлась; возвращает, кто прислал блоки.
    pub fn verified(&mut self, p: usize) -> Vec<IpAddr> {
        match std::mem::replace(&mut self.pieces[p], Piece::Done) {
            Piece::Written(f) => f,
            _ => vec![],
        }
    }
}

/// Что можно попросить у пира: не больше `n` блоков.
pub struct Want<'a> {
    pub have: &'a [u64],
    pub ip: IpAddr,
    pub n: usize,
    pub now: u64,
}

impl Open {
    fn asked(&mut self, b: usize, now: u64, repeat: u64) {
        let ms = now / 1000;
        self.at[b] = ms as u32;
        self.cnt[b] = self.cnt[b].saturating_add(1);
        self.check = self.check.min(ms + repeat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// При большом запасе начало следующей серии идёт раньше окна, иначе — после него, а скачивание в файлы — всегда после.
    #[test]
    fn next_episode_goes_first_when_there_is_plenty() {
        let ip = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);
        let order = |idle, early| {
            let mut k = Pick::new(8, BLOCK, 8 * BLOCK as u64);
            k.set_windows(vec![Window { begin: 0, at: 0, end: 2 }]);
            k.set_later(vec![(5, 6), (7, 8), (3, 4)], 2, 8);
            (k.idle, k.early) = (idle, early);
            let mut q = VecDeque::new();
            k.take(Want { have: &[!0], ip, n: 9, now: 0 }, &[], &mut q);
            q.iter().map(|r| r.piece).collect::<Vec<_>>()
        };
        assert_eq!(order(true, true), [5, 7, 0, 1, 2, 3]);
        assert_eq!(order(true, false), [0, 1, 2, 5, 7, 3]);
        assert_eq!(order(false, true), [0, 1, 2]);
    }
}
