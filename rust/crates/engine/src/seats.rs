//! Кому из пиров давать место: замена медленных, редкие куски, второй источник для срочного блока
//! и поиск того, кто портит данные.

use crate::disk::Checked;
use crate::disk::START;
use crate::memory::{Kind, Memory};
use crate::peer::{Core, Peer};
use crate::pick::{BLOCK, Pick, Piece, Req, bit};
use crate::rules::{Limits, MAX_QUEUE, SEC, SILENT};
use crate::search::owner;
use std::collections::{HashMap, HashSet};
use std::net::IpAddr;

pub type Peers = Vec<Option<Peer>>;

const GAIN: f64 = 1.5; // новый остаётся, если во столько раз быстрее худшего
/// Столько мест отдаём одному адресу из интернета, когда занята уже половина: иначе одна машина под разными именами,
/// отдавая по блоку в полминуты, держала бы все. За одним адресом бывает и несколько честных.
const SAME: usize = 4;
const NEAR: usize = 64; // столько недокачанных кусков смотрим, когда ищем редкие
/// Так далеко впереди плеера на старте ищем блоки, застрявшие у медленных.
const HEDGE_BLOCKS: usize = START as usize / BLOCK;
/// Так далеко — посреди просмотра. Столько же ближних просим, даже если их ещё ни у кого не просили.
const HEDGE_URGENT: usize = 64;

/// Куски ближнего окна, которые держат пиры меньше чем с четвертью общей скорости.
pub fn scarce(peers: &mut Peers, pick: &Pick, now: u64) -> Vec<usize> {
    let h: Vec<(f64, &[u64])> = peers.iter_mut().flatten().filter(|p| p.giving()).map(|p| (p.recent.per_sec(now), &p.have[..])).collect();
    let total: f64 = h.iter().map(|x| x.0).sum();
    let full = |v: &[u64]| (0..pick.pieces.len()).all(|i| bit(v, i));
    if total == 0.0 || h.iter().all(|x| full(x.1)) {
        return vec![];
    }
    pick.window(NEAR).filter(|&i| h.iter().filter(|x| bit(x.1, i)).map(|x| x.0).sum::<f64>() * 4.0 < total).collect()
}

/// Пиры, без которых ближние куски взять почти не у кого.
fn rare_holders(peers: &Peers, pick: &Pick, silent: u64, now: u64) -> HashSet<usize> {
    let mut out = HashSet::new();
    let all: Vec<(usize, &Peer)> =
        peers.iter().enumerate().filter_map(|(i, p)| p.as_ref().map(|p| (i, p))).filter(|(_, p)| p.seated && !p.dead).collect();
    if all.iter().all(|(_, p)| (0..pick.pieces.len()).all(|i| bit(&p.have, i))) {
        return out;
    }
    for i in pick.window(NEAR) {
        let (mut giving, mut other) = (vec![], vec![]);
        for (n, p) in all.iter().filter(|(_, p)| bit(&p.have, i)) {
            if p.choked || p.speed.silent(silent, now) {
                other.push(*n);
            } else {
                giving.push(*n);
                if giving.len() >= 3 {
                    break;
                }
            }
        }
        // Кто сейчас отдаёт, того и бережём; никто не отдаёт — ждём тех, у кого кусок есть.
        if giving.is_empty() {
            giving = other;
        }
        if giving.len() < 3 {
            out.extend(giving);
        }
    }
    out
}

#[derive(Default)]
pub struct Seats {
    pub max: usize,
    /// Когда последний раз отказали пиру, потому что мест нет.
    pub refused: u64,
    slow_drop: u64,
    no_worst_until: u64,
    /// До этого времени медленных не меняем: их скорость мала потому, что мы сами просили мало.
    pub calm_until: u64,
    /// Столько блоков просим у незнакомого пира, пока не знаем его скорость.
    pub start: usize,
    pub lim: Limits,
}

impl Seats {
    pub fn new(max: usize, start: usize) -> Seats {
        Seats { max, start, ..Seats::default() }
    }

    pub fn taken(peers: &Peers) -> usize {
        peers.iter().flatten().filter(|p| p.seated && !p.dead).count()
    }

    /// Пиру `n` места не дадим: его адрес занял уже достаточно. Домашних не считаем.
    pub fn crowded(&self, peers: &Peers, n: usize) -> bool {
        let Some(a) = peers[n].as_ref().map(|p| p.addr).filter(|a| !ts_client::home(a.ip())) else { return false };
        let same = peers.iter().flatten().filter(|p| p.seated && !p.dead && owner(&p.addr) == owner(&a)).count();
        same >= SAME && 2 * Seats::taken(peers) >= self.max
    }

    /// Кого отключить ради нового; второе — он не плохой, а только самый медленный. Правило владельца
    /// от 25.12.2026: самых быстрых не трогаем, кого не просили — не наказываем.
    /// `limit` — потолок скорости, байт/с; 0 — его нет.
    pub fn worst(&self, peers: &mut Peers, pick: &Pick, limit: f64, now: u64) -> Option<(usize, bool)> {
        let mut seated: Vec<(usize, f64)> = vec![]; // место и скорость
        for (i, p) in peers.iter_mut().enumerate() {
            let Some(p) = p.as_mut().filter(|p| p.seated && !p.dead) else { continue };
            if p.wasted >= 6 && p.wasted > p.useful {
                return Some((i, false)); // шлёт в основном лишнее
            }
            seated.push((i, p.speed.per_sec(now).unwrap_or(0.0).max(p.recent.per_sec(now))));
        }
        if pick.full() || now - self.slow_drop < self.lim.replace {
            return None; // окно скачано: скорость мала потому, что просить нечего
        }
        let speed = peers.iter_mut().flatten().map(|p| p.recent.per_sec(now)).sum::<f64>() * BLOCK as f64;
        if limit > 0.0 && speed >= 0.9 * limit {
            return None;
        }
        seated.sort_by(|a, b| b.1.total_cmp(&a.1));
        let n = seated.len();
        let (keep, silent) = (self.lim.top(n), self.lim.silent);
        let gives = |i: usize| peers[i].as_ref().is_some_and(|p| !p.choked && !p.speed.silent(silent, now));
        let top: HashSet<usize> = seated.iter().filter(|x| x.1 > 0.0 && gives(x.0)).take(keep).map(|x| x.0).collect();
        let rare = rare_holders(peers, pick, silent, now);
        let ours = |i: usize| !top.contains(&i) && !rare.contains(&i);
        let reason = |x: &(usize, f64)| peers[x.0].as_ref().and_then(|p| complaint(p, pick, &self.lim, now)).map(|c| (c, x.0));
        // при равной причине — самый медленный
        if let Some((_, i)) = seated.iter().rev().filter(|x| ours(x.0)).filter_map(reason).min_by_key(|x| x.0) {
            return Some((i, false));
        }
        if now < self.calm_until {
            return None;
        }
        let (active, failed) = judge(peers, &seated, ours, self.lim.prove, now);
        if let Some(i) = failed {
            return Some((i, true));
        }
        if active >= self.lim.trials {
            return None;
        }
        // самый медленный из тех, кого просили и чью скорость знаем
        let old = seated.iter().filter(|x| ours(x.0)).filter_map(|&(i, _)| {
            let p = peers[i].as_mut()?;
            (now - p.joined > self.lim.prove).then_some((i, p.speed.per_sec(now)?))
        });
        old.min_by(|a, b| a.1.total_cmp(&b.1)).map(|x| (x.0, true))
    }

    /// Пир поздоровался: дать место, если есть или если есть кого заменить.
    pub fn admit(&mut self, n: usize, peers: &mut Peers, pick: &Pick, mem: &mut Memory, limit: f64, now: u64) {
        let Some(ip) = peers[n].as_ref().map(|p| p.ip()) else { return };
        let mut trial = false;
        let mut ok = mem.kind(ip) != Some(Kind::Corrupt);
        if ok && Seats::taken(peers) >= self.max {
            ok = false;
            if !mem.recently_dropped(ip) && now >= self.no_worst_until {
                match self.worst(peers, pick, limit, now) {
                    None => self.no_worst_until = now + 250_000,
                    Some((w, slow)) => {
                        (self.slow_drop, trial) = (now, slow);
                        let flowing = peers.iter_mut().flatten().any(|p| p.recent.per_sec(now) > 0.0);
                        if let Some(p) = peers[w].as_mut() {
                            let quick = p.speed.per_sec(now).is_some_and(|v| v * BLOCK as f64 >= self.lim.good_speed);
                            mem.note_dropped(p.ip(), quick, p.speed.silent(self.lim.silent, now) && p.useful + p.wasted == 0 && flowing);
                            p.dead = true;
                            ok = true;
                        }
                    }
                }
            }
        }
        let Some(p) = peers[n].as_mut() else { return };
        p.fresh = false;
        if !ok {
            self.refused = now;
            p.dead = true;
            return;
        }
        (p.seated, p.joined, p.trial, p.choked_at) = (true, now, trial, now);
        p.plan.start = if mem.kind(ip) == Some(Kind::Good) { self.lim.good_queue } else { self.start };
        p.quick = self.lim.quick();
        p.say(&[0, 0, 0, 1, 2]); // хотим качать
    }
}

/// Почему пира можно отключить, не дожидаясь, пока он окажется самым медленным; меньше — хуже.
fn complaint(p: &Peer, pick: &Pick, lim: &Limits, now: u64) -> Option<u8> {
    if now - p.joined > SILENT && !pick.useful(&p.have) {
        Some(0) // нет нужных кусков; сначала пусть расскажет, что у него есть
    } else if p.speed.silent(lim.silent, now) {
        Some(1)
    } else if p.choked && now - p.choked_at > lim.choked {
        Some(2)
    } else {
        None // не просили — тоже сюда, это не его вина
    }
}

/// Новые, взятые вместо медленных. Быстрее худшего из старых или нужен — остаётся; за отведённое
/// время не показал себя — уходит. Возвращает, сколько ещё на проверке и кто её не прошёл.
fn judge(peers: &mut Peers, seated: &[(usize, f64)], ours: impl Fn(usize) -> bool, prove: u64, now: u64) -> (usize, Option<usize>) {
    let mut least = f64::INFINITY;
    for &(i, _) in seated {
        if let Some(v) = peers[i].as_mut().filter(|p| !p.trial).and_then(|p| p.speed.per_sec(now)) {
            least = least.min(v);
        }
    }
    let (mut active, mut failed) = (0, None);
    for &(i, _) in seated {
        let Some(p) = peers[i].as_mut().filter(|p| p.trial) else { continue };
        let late = now - p.joined > prove;
        match p.speed.per_sec(now) {
            Some(v) if least.is_infinite() || v >= least * GAIN => p.trial = false,
            // его почти не просили или он нужен: выгонять не за что
            v if late && (v.is_none() || !ours(i)) => p.trial = false,
            _ if late => failed = Some(i),
            _ => active += 1,
        }
    }
    (active, failed)
}

/// Перерыв дольше — это уже другое ожидание.
const GAP: u64 = 150_000;

/// Кто из плееров ждёт: номер, когда его подстраховали (или когда он встал), когда видели ждущим последний раз.
#[derive(Default)]
pub struct Waits(Vec<(u64, u64, u64)>);

impl Waits {
    /// Плеер ждёт: пора ли его подстраховать. Медленный пир двигает его по блоку, и он всё равно стоит, поэтому
    /// счёт идёт по плееру, а не по месту.
    pub fn due(&mut self, id: u64, every: u64, now: u64) -> bool {
        self.0.retain(|x| now - x.2 < GAP);
        let Some(x) = self.0.iter_mut().find(|x| x.0 == id) else {
            self.0.push((id, now, now));
            return false;
        };
        x.2 = now;
        let due = now - x.1 >= every;
        if due {
            x.1 = now;
        }
        due
    }
}

/// Столько пиров должны уже что-то дать, вместе — меньше `CRAWL` байт/с, и ни один не быстрее `QUICK` блоков/с.
const MANY: usize = 10;
const CRAWL: f64 = 2e6;
const QUICK: f64 = 6.0;

/// Ползущая раздача: отдают многие, но все медленно, и ждать быстрого не от кого. Обычные 32 блока такой пир отдаёт
/// 20 с, и начало фильма лежало бы у двух-трёх первых. Есть хоть один быстрый — правило не нужно: на домашних раздачах
/// с ним первые 20 МБ приходили на 0,7–1 с позже.
fn crawling(peers: &mut Peers, now: u64) -> bool {
    let (mut many, mut sum) = (0, 0.0);
    for p in peers.iter_mut().flatten().filter(|p| p.giving() && p.useful > 0) {
        // За 2 с скорость новичка занижена, за всё время — видна сразу и не падает от паузы.
        let rate = p.recent.per_sec(now).max(p.speed.mean(now));
        if rate > QUICK {
            return false;
        }
        (many, sum) = (many + 1, sum + rate);
    }
    many >= MANY && sum * (BLOCK as f64) < CRAWL
}

/// Столько ещё считаем раздачу ползущей: признак мигает, а подстраховка в этот миг осталась бы без предела.
const HOLD: u64 = SEC;

#[derive(Default)]
pub struct Crawl {
    till: u64,
}

impl Crawl {
    /// `start` — кто-то ждёт начала фильма или места, куда перемотал.
    pub fn step(&mut self, peers: &mut Peers, cx: &mut Core, start: bool) {
        let crawls = crawling(peers, cx.now);
        if crawls {
            self.till = cx.now + HOLD;
        }
        cx.crawl = cx.now < self.till;
        if crawls && start {
            peers.iter_mut().flatten().filter(|p| p.giving()).for_each(|p| p.trim(cx));
        }
    }
}

/// Плеер стоит на `off` — ближние блоки просим ещё у того, кто отдаст раньше: их мог получить медленный
/// пир. `whole` — ему нужен весь кусок: он отдаётся только проверенным. `start` — плеер только начал или
/// перемотал: заглядываем на 16 МБ вперёд, иначе на 1 МБ, а когда нужен весь кусок — до его конца: посреди
/// просмотра далёкие копии отнимали бы скорость у нужного сейчас. `room` — сколько блоков пропустит предел скорости.
pub fn hedge(peers: &mut Peers, cx: &mut Core, lim: &Limits, off: u64, whole: bool, start: bool, mut room: usize) {
    let now = cx.now;
    let deep = if start { HEDGE_BLOCKS } else { HEDGE_URGENT };
    let mut eta: Vec<(usize, f64)> = vec![];
    // Сколько пиров отдаёт блок и через сколько секунд он будет у первого из них.
    let mut held: HashMap<Req, (usize, f64)> = HashMap::new();
    // Сколько пиров этот блок обошли и один из них.
    let mut passed: HashMap<Req, (usize, usize)> = HashMap::new();
    for (i, q) in peers.iter_mut().enumerate().filter_map(|(i, q)| q.as_mut().map(|q| (i, q))).filter(|(_, q)| q.giving()) {
        let e = q.eta(now);
        eta.push((i, e));
        let one = e / (q.queue.len() + 1) as f64;
        for (n, r) in q.queue.iter().enumerate().filter(|(_, r)| cx.pick.allows(r.piece, q.ip())) {
            let h = held.entry(*r).or_insert((0, f64::INFINITY));
            *h = (h.0 + 1, h.1.min(if n < q.skipped { e } else { one * (n + 1) as f64 }));
            if n < q.skipped {
                passed.entry(*r).or_insert((0, i)).0 += 1;
            }
        }
    }
    let (first, mut from) = ((off / cx.sh.piece_len) as usize, if whole { 0 } else { (off % cx.sh.piece_len) as usize / BLOCK });
    let mut seen = 0;
    for p in first..cx.pick.pieces.len() {
        if !cx.pick.held(p) {
            return;
        }
        let begin = std::mem::take(&mut from);
        if !cx.pick.missing(p) {
            continue;
        }
        for b in begin..cx.pick.count(p) {
            if room == 0 || seen >= deep && !(whole && p == first) {
                return;
            }
            let r = Req { piece: p as u32, block: b as u32 };
            if !cx.pick.wants(p, b) {
                continue;
            }
            seen += 1;
            let (copies, holder) = held.get(&r).copied().unwrap_or((0, f64::INFINITY));
            // Все, у кого просили, прислали то, что просили позже, и срок вышел: просьба, похоже, пропала.
            let lost = passed.get(&r).filter(|x| x.0 == copies && cx.pick.overdue(r)).map(|x| x.1);
            // Дальние блоки, которых никто не просил, попросит обычный порядок: он знает меру каждому пиру.
            if copies >= lim.copies && lost.is_none()
                || holder <= lim.hedge as f64 / 1e6 && lost.is_none()
                || copies == 0 && seen > HEDGE_URGENT
            {
                continue;
            }
            // Потерянное отдаст и не самый быстрый: у того, кто потерял, просим снова, только если рядом нет никого.
            let most = if lost.is_some() { (2.0 * holder).max(1.0) } else { holder / 2.0 };
            let mut best = (f64::INFINITY, None);
            for (k, &(i, e)) in eta.iter().enumerate().filter(|(_, x)| x.1 <= most) {
                let fits = |q: &Peer| {
                    // Кто ещё ничего не прислал, тех срок неизвестен: без предела всё досталось бы первому ответившему.
                    (!cx.crawl || e <= 2.0 || q.queue.len() < q.plan.start + 2 * q.useful as usize)
                        && q.queue.len() < MAX_QUEUE.min(q.reqq)
                        && bit(&q.have, p)
                        && !q.queue.contains(&r)
                        && cx.pick.allows(p as u32, q.ip())
                };
                if e < best.0 && peers[i].as_ref().is_some_and(fits) {
                    best = (e, Some(k));
                }
            }
            let Some(k) = best.1 else {
                if let Some(q) = lost.and_then(|i| peers[i].as_mut())
                    && let Some(i) = q.queue.iter().position(|x| *x == r)
                {
                    cx.pick.renew(r, now);
                    q.repeat(i, cx);
                    cx.refund -= 1;
                    room -= 1;
                }
                continue;
            };
            let Some(q) = peers[eta[k].0].as_mut() else { continue };
            if !cx.pick.hedged(r, now) {
                continue;
            }
            q.queue.push_back(r);
            q.send_from(q.queue.len() - 1, cx);
            cx.refund -= 1; // очереди срочное не ждёт, но из предела скорости вычитается
            eta[k].1 = q.eta(now);
            room -= 1;
        }
    }
}

/// Попытка куска, которая не сошлась: суммы блоков и кто их прислал.
type Try = (Vec<u64>, Vec<IpAddr>);

/// Кусок, который не сошёлся.
#[derive(Default)]
struct Case {
    tries: Vec<Try>,
    /// Кому по очереди поручали весь кусок; последнему — сейчас, если `busy`.
    alone: Vec<IpAddr>,
    busy: bool,
    /// До какого времени ждём того, кому поручили; с каждым кругом ждём вдвое дольше.
    till: u64,
    round: u32,
    /// Кто прислал негодный кусок целиком сам.
    sole: HashSet<IpAddr>,
}

/// Столько попыток помним.
const TRIES: usize = 4;
/// Весь кусок от одного ждём вдвое дольше ожидаемого, но не меньше и не больше этого.
const ALONE: (u64, u64) = (10 * SEC, 1800 * SEC);
/// Скорость неизвестна — столько.
const ALONE_BLIND: u64 = 120 * SEC;

/// У кого о каких кусках просить, пока спор о них не решён.
#[derive(Default)]
pub struct Orders {
    /// (кусок, адрес): этого не просим.
    pub avoid: HashSet<(u32, IpAddr)>,
    /// Кусок целиком берём только у этого адреса.
    pub only: HashMap<u32, IpAddr>,
    /// Поручили другому: качаем с начала, иначе источники смешались бы.
    pub anew: Vec<usize>,
}

/// Кто портит данные. Попытки, которые не сошлись, сравниваем с верной.
#[derive(Default)]
pub struct Blame {
    cases: HashMap<usize, Case>,
}

impl Blame {
    pub fn idle(&self) -> bool {
        self.cases.is_empty()
    }

    /// Виним, только когда кусок у кого-то сошёлся. Не сошёлся ни у кого — дело может быть и в нас, а единственный
    /// раздающий с одним битым куском остальное отдаёт исправно.
    pub fn checked(&mut self, c: &Checked, from: Vec<IpAddr>) -> HashSet<IpAddr> {
        let mut bad = HashSet::new();
        if c.ok {
            let case = self.cases.remove(&c.piece).unwrap_or_default();
            bad = case.sole;
            for (sums, who) in case.tries {
                let differ = sums.iter().zip(&c.sums).zip(who).filter(|((a, b), _)| a != b);
                bad.extend(differ.map(|(_, ip)| ip));
            }
        } else if !c.sums.is_empty() {
            let t = self.cases.entry(c.piece).or_default();
            t.busy = false;
            t.sole.extend(from.first().filter(|a| from.iter().all(|b| b == *a)));
            t.tries.push((c.sums.clone(), from));
            if t.tries.len() > TRIES {
                t.tries.remove(0);
            }
        }
        bad
    }

    /// Приславшие один и тот же блок по-разному: пока спор не решён, о куске их не просим, если есть кого ещё.
    /// Некого — весь кусок берём у одного, начиная с быстрых: сойдётся или нет, а кто портит, станет ясно.
    pub fn avoid(&mut self, peers: &mut Peers, pick: &Pick, now: u64) -> Orders {
        let mut out = Orders::default();
        for (&p, case) in &mut self.cases {
            let t = &case.tries;
            let mut dis = HashSet::new();
            for (n, a) in t.iter().enumerate() {
                for b in &t[n + 1..] {
                    for i in (0..a.0.len().min(b.0.len())).filter(|&i| a.0[i] != b.0[i]) {
                        dis.extend([a.1.get(i), b.1.get(i)].into_iter().flatten());
                    }
                }
            }
            let other = |q: &Peer| q.giving() && bit(&q.have, p) && !dis.contains(&q.ip()) && now - q.recent.last < 700_000;
            if !case.busy && !dis.is_empty() && t.len() < TRIES && peers.iter().flatten().any(other) {
                out.avoid.extend(dis.into_iter().map(|ip| (p as u32, ip)));
                continue;
            }
            // Одна неудача бывает и случайной.
            if t.len() < 2 {
                continue;
            }
            let can = |q: &&mut Peer| q.giving() && bit(&q.have, p) && !q.speed.silent(SILENT, now);
            // Скорость за последнее время: кто раньше был быстрым, сейчас мог замедлиться.
            let rate = |q: &mut Peer| Some(q.recent.per_sec(now)).filter(|r| *r > 0.0).unwrap_or_else(|| q.speed.mean(now));
            let can: Vec<(IpAddr, f64)> = peers.iter_mut().flatten().filter(can).map(|q| (q.ip(), rate(q))).collect();
            let last = case.alone.last().copied();
            let others = can.iter().any(|x| Some(x.0) != last);
            let here = can.iter().any(|x| Some(x.0) == last);
            // Уже прислал всё, идёт проверка: менять некого.
            let checking = matches!(pick.pieces.get(p), Some(Piece::Written(_)));
            if !(case.busy && (checking || here && (now < case.till || !others))) {
                if !can.is_empty() && can.iter().all(|x| case.alone.contains(&x.0)) {
                    // Все по разу попробовали: новый круг, но не с того же, кто только что подвёл.
                    case.alone.retain(|a| others && Some(*a) == last);
                    case.round += 1;
                }
                let free = can.iter().filter(|x| !case.alone.contains(&x.0));
                let Some(&(new, rate)) = free.max_by(|a, b| a.1.total_cmp(&b.1)) else { continue };
                let need = if rate > 0.0 { (2.0 * t[0].0.len() as f64 / rate * 1e6) as u64 } else { ALONE_BLIND };
                case.till = now + (need.clamp(ALONE.0, ALONE.1) << case.round.min(5)).min(ALONE.1);
                case.alone.push(new);
                case.busy = true;
                out.anew.push(p);
            }
            if let Some(&one) = case.alone.last() {
                out.only.insert(p as u32, one);
            }
        }
        out
    }
}

/// Состояние места, где стоит читатель: для журнала пауз.
pub fn stall_reason(peers: &Peers, cx: &Core, off: u64, disk: usize) -> String {
    let p = (off / cx.sh.piece_len) as usize;
    let b = (off % cx.sh.piece_len) as usize / BLOCK;
    let Some(piece) = cx.pick.pieces.get(p) else { return "место за концом раздачи".into() };
    let state = match piece {
        Piece::Missing => "не начат",
        Piece::Open(_) => "качается",
        Piece::Written(_) => "проверяется",
        Piece::Done => "готов",
    };
    let r = Req { piece: p as u32, block: b as u32 };
    let (mut seated, mut have, mut open, mut asked, mut silent) = (0, 0, 0, 0, 0);
    for q in peers.iter().flatten().filter(|q| q.seated && !q.dead) {
        seated += 1;
        if !bit(&q.have, p) {
            continue;
        }
        have += 1;
        open += !q.choked as u32;
        if q.queue.contains(&r) {
            asked += 1;
            silent += q.stale(cx.now) as u32;
        }
    }
    let (n, missing) = (cx.pick.count(p), (0..cx.pick.count(p)).filter(|&b| cx.pick.wants(p, b)).count());
    format!(
        "кусок {p} {state}, блок {b}, не хватает блоков {missing} из {n}; пиров {seated}, кусок есть у {have}, из них дают качать {open}; \
         блок запрошен у {asked}, из них молчат {silent}; пачек на диск в работе {disk}"
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::peer::{Stage, Via};
    use crate::pick::{Want, Window};
    use crate::rules::{Recent, Speed};
    use std::collections::VecDeque;
    use std::net::SocketAddr;

    const T: u64 = 1000 * SEC;
    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 9));

    fn pick(n: usize) -> Pick {
        let mut p = Pick::new(n, 4 * BLOCK, (n * 4 * BLOCK) as u64);
        p.set_windows(vec![Window { begin: 0, at: 0, end: n - 1 }]);
        p
    }

    /// Пир на месте `ago` секунд; `rate` блоков в секунду за последние 20 с, None — его не просили.
    fn peer(ago: u64, rate: Option<u32>) -> Option<Peer> {
        let mut p = Peer::calling(Via::Utp(0), SocketAddr::new(IP, 1), 1, 0, false, None);
        (p.seated, p.choked, p.some, p.have, p.joined, p.choked_at) = (true, false, true, vec![!0], T - ago * SEC, T - ago * SEC);
        p.stage = Stage::Talk;
        if let Some(n) = rate {
            p.speed.waiting(true, T - 18 * SEC);
            (0..18 * n as u64).for_each(|t| p.speed.add(T - 18 * SEC + t * SEC / n as u64));
        }
        Some(p)
    }

    fn at(v: &mut Peers, i: usize) -> &mut Peer {
        v[i].as_mut().unwrap()
    }

    fn worst(v: &mut Peers) -> Option<(usize, bool)> {
        Seats { max: 50, start: 32, ..Default::default() }.worst(v, &pick(8), 0.0, T)
    }

    /// 24 обычных пира: десять самых быстрых под защитой, остальных не просили.
    fn crowd() -> Peers {
        (0..24).map(|i| peer(100, (i < 10).then_some(50))).collect()
    }

    #[test]
    fn empty_peer_has_15_seconds() {
        let mut v = crowd();
        v.push(peer(14, None));
        at(&mut v, 24).have = vec![0];
        assert_eq!(worst(&mut v), None);
        at(&mut v, 24).joined = T - 16 * SEC;
        assert_eq!(worst(&mut v), Some((24, false)));
    }

    #[test]
    fn silent_15_choked_30_and_order() {
        let mut v = crowd();
        v.push(peer(100, None));
        v.push(peer(20, None));
        at(&mut v, 24).choked = true;
        at(&mut v, 24).choked_at = T - 29 * SEC;
        at(&mut v, 25).speed.waiting(true, T - 14 * SEC);
        assert_eq!(worst(&mut v), None);
        at(&mut v, 24).choked_at = T - 31 * SEC;
        assert_eq!(worst(&mut v), Some((24, false)));
        v[25] = peer(100, None);
        at(&mut v, 25).speed.waiting(true, T - 16 * SEC);
        assert_eq!(worst(&mut v), Some((25, false))); // молчит — раньше, чем не разрешает
    }

    #[test]
    fn calm_keeps_the_slow_but_not_the_useless() {
        let calm = |v: &mut Peers| Seats { max: 50, start: 32, calm_until: T + SEC, ..Default::default() }.worst(v, &pick(8), 0.0, T);
        let mut v = crowd();
        v.push(peer(31, Some(3)));
        assert_eq!((worst(&mut v), calm(&mut v)), (Some((24, true)), None));
        at(&mut v, 24).have = vec![0]; // нужного у него нет: после перемотки такого надо заменить сразу
        assert_eq!(calm(&mut v), Some((24, false)));
    }

    #[test]
    fn slowest_after_30_seconds_but_never_the_fastest() {
        let mut v = crowd();
        v.push(peer(29, Some(3)));
        assert_eq!(worst(&mut v), None);
        at(&mut v, 24).joined = T - 31 * SEC;
        assert_eq!(worst(&mut v), Some((24, true)));
        assert_eq!(worst(&mut crowd()), None); // измерены только быстрые: менять некого
    }

    #[test]
    fn nobody_leaves_when_everything_is_loaded() {
        let mut v = crowd();
        v.push(peer(100, Some(3)));
        let mut p = pick(8);
        p.pieces.iter_mut().for_each(|x| *x = Piece::Done);
        p.settle();
        assert_eq!(Seats::default().worst(&mut v, &p, 0.0, T), None);
    }

    #[test]
    fn trial_peer_stays_if_among_fastest() {
        let mut v: Peers = (0..24).map(|i| peer(100, Some(if i < 9 { 50 } else { 10 }))).collect();
        v.push(peer(31, Some(12))); // не в полтора раза быстрее, но десятый из всех
        at(&mut v, 24).trial = true;
        assert!(worst(&mut v).is_some_and(|w| w.0 != 24));
        assert!(!at(&mut v, 24).trial);
        v[24] = peer(31, Some(9)); // не показал себя
        at(&mut v, 24).trial = true;
        assert_eq!(worst(&mut v), Some((24, true)));
    }

    fn want(n: usize) -> Want<'static> {
        Want { have: &[!0], ip: IP, n, now: T }
    }

    #[test]
    fn two_players_share_blocks() {
        let mut p = pick(8);
        p.set_windows(vec![Window { begin: 0, at: 0, end: 3 }, Window { begin: 4, at: 4, end: 7 }]);
        let mut q = VecDeque::new();
        p.take(want(8), &[], &mut q);
        assert_eq!((q.iter().filter(|r| r.piece == 0).count(), q.iter().filter(|r| r.piece == 4).count()), (4, 4));
        // первый кусок скачан: перебор начинается дальше, но потерянный кусок снова находится
        p.have(0);
        p.have(4);
        p.settle();
        assert_eq!(p.window(9).collect::<Vec<_>>(), [1, 5, 2, 6, 3, 7]);
        p.lose(4);
        assert_eq!(p.window(1).next(), Some(4));
    }

    #[test]
    fn a_player_moved_block_by_block_still_waits() {
        let (mut w, every) = (Waits::default(), Limits::default().hedge);
        let step = every / 3;
        let due: Vec<bool> = (0..7).map(|i| w.due(1, every, T + i * step)).collect();
        assert_eq!(due, [false, false, false, true, false, false, true]);
        assert!(!w.due(1, every, T + 10 * step), "между ожиданиями всё пришло: счёт заново");
        assert!(
            !w.due(1, every, T + 12 * step) && !w.due(2, every, T + 12 * step) && w.due(1, every, T + 13 * step),
            "у каждого плеера свой счёт"
        );
        let mut w = Waits::default();
        assert!((0..9).all(|i| !w.due(1, 5 * SEC, T + i * SEC)), "короткие заминки в одно ожидание не складываются");
        assert_eq!((0..100).position(|i| w.due(1, 5 * SEC, T + 20 * SEC + i * 100_000)), Some(50), "а долгое видно");
    }

    /// Первые блоки достались медленному, быстрый свободен. Куски по `len` блоков, окно — первые три.
    pub(crate) fn stuck(len: usize) -> (Peers, Core) {
        let layout = crate::torrent::Layout {
            hashes: vec![0; 20 * 8],
            piece_len: (len * BLOCK) as u64,
            total: (8 * len * BLOCK) as u64,
            ..crate::torrent::Layout::empty(String::new())
        };
        let mut pick = Pick::new(8, len * BLOCK, (8 * len * BLOCK) as u64);
        pick.set_windows(vec![Window { begin: 0, at: 0, end: 2 }]);
        let mut v = vec![peer(20, Some(1)), peer(20, Some(100))];
        for (i, n) in [2, 200].into_iter().enumerate() {
            at(&mut v, i).recent.add_many(n, T);
        }
        pick.take(want(3 * len), &[], &mut at(&mut v, 0).queue);
        let cx = Core {
            sh: std::sync::Arc::new(crate::disk::Shared::new(None, layout, vec![].into())),
            ih: [0; 20],
            me: [0; 20],
            port: 0,
            public: vec![],
            pex: false,
            dht: false,
            nodes: vec![],
            encrypt: false,
            cipher: Default::default(),
            found: vec![],
            meta: None,
            pick,
            pool: vec![],
            done: vec![],
            urgent: false,
            cancel: vec![],
            crawl: false,
            refund: 0,
            now: T,
            useful: 0,
            wasted: 0,
            blocks: 0,
        };
        (v, cx)
    }

    #[test]
    fn blocks_stuck_at_a_slow_peer_are_asked_from_a_fast_one() {
        let (mut v, mut cx) = stuck(4);
        hedge(&mut v, &mut cx, &Limits::default(), BLOCK as u64, false, true, 100);
        let q: Vec<(u32, u32)> = at(&mut v, 1).queue.iter().map(|r| (r.piece, r.block)).collect();
        // С места плеера, через границы кусков, до конца окна; дальше окна — ничего.
        let all: Vec<(u32, u32)> = (1..12).map(|b| (b / 4, b % 4)).collect();
        assert_eq!((q, cx.refund), (all, -11));
        hedge(&mut v, &mut cx, &Limits::default(), 0, true, true, 100);
        assert_eq!(at(&mut v, 1).queue.len(), 12, "второй раз — только то, о чём ещё не просили");
    }

    /// Пир отдаёт 20 блоков в секунду, но первый из просьб обошёл: ждать его незачем, просим у другого.
    #[test]
    fn a_block_the_peer_skipped_is_asked_elsewhere() {
        let asked = |skipped| {
            let (mut v, mut cx) = stuck(4);
            at(&mut v, 0).recent.add_many(38, T);
            at(&mut v, 0).skipped = skipped;
            hedge(&mut v, &mut cx, &Limits::default(), 0, false, true, 100);
            at(&mut v, 1).queue.contains(&Req { piece: 0, block: 0 })
        };
        assert_eq!((asked(0), asked(1)), (false, true));
    }

    #[test]
    fn hedging_keeps_to_the_limits() {
        let asked = |room, reqq| {
            let (mut v, mut cx) = stuck(80);
            at(&mut v, 1).reqq = reqq;
            hedge(&mut v, &mut cx, &Limits::default(), 0, false, true, room);
            -cx.refund
        };
        assert_eq!((asked(0, 250), asked(100, 250), asked(100, 5)), (0, 100, 5), "предел скорости и предел пира");
    }

    /// На ползущей раздаче первому ответившему — не больше аванса и двух блоков за каждый присланный.
    #[test]
    fn first_to_answer_does_not_get_everything_on_a_crawling_swarm() {
        let asked = |crawl| {
            let (mut v, mut cx) = stuck(80);
            v[1] = peer(20, None);
            let p = at(&mut v, 1);
            (p.plan.start, p.useful) = (32, 1);
            p.recent.add(T);
            cx.crawl = crawl;
            hedge(&mut v, &mut cx, &Limits::default(), 0, false, true, 1000);
            at(&mut v, 1).queue.len()
        };
        assert_eq!(asked(true), 34);
        assert!(asked(false) > 50, "на обычной раздаче предела нет");
    }

    /// `n` пиров, каждый за последние 5 с прислал по `blocks` блоков.
    fn givers(n: u64, blocks: u32) -> Peers {
        let mut v: Peers = (0..n).map(|_| peer(5, None)).collect();
        for p in v.iter_mut().flatten() {
            p.speed.waiting(true, T - 5 * SEC);
            (0..blocks).for_each(|_| p.speed.add(T));
            p.useful = 1;
            p.recent.add_many(blocks, T);
        }
        v
    }

    #[test]
    fn a_swarm_crawls_when_many_give_and_nobody_is_quick() {
        assert!(crawling(&mut givers(12, 3), T), "12 пиров по 25 КБ/с");
        assert!(!crawling(&mut givers(9, 3), T), "дают немногие: ждём остальных");
        assert!(!crawling(&mut givers(100, 3), T), "вместе больше 2 МБ/с");
        let mut one = givers(12, 3);
        at(&mut one, 5).recent.add_many(10, T);
        assert!(!crawling(&mut one, T), "есть быстрый");
        let mut idle = givers(12, 3);
        idle.iter_mut().flatten().take(3).for_each(|p| p.useful = 0);
        assert!(!crawling(&mut idle, T), "трое ещё ничего не дали");
        // Начало: за 2 с пришло мало, но с первой просьбы прошло всего 0,5 с.
        let mut young = givers(60, 0);
        for p in young.iter_mut().flatten() {
            p.speed = Speed::default();
            p.speed.waiting(true, T - SEC / 2);
            (0..2).for_each(|_| p.speed.add(T));
            p.recent.add_many(2, T);
        }
        assert!(!crawling(&mut young, T), "60 пиров по 65 КБ/с — вместе почти 4 МБ/с");
    }

    /// Обычная раздача: пауза или полный кэш, потом перемотка. Первые блоки пришли, а скорости за 2 с ещё нет.
    #[test]
    fn an_ordinary_swarm_does_not_crawl_after_a_pause() {
        let mut v = givers(20, 1);
        for p in v.iter_mut().flatten() {
            p.speed = Speed::default();
            p.speed.waiting(true, T - 100 * SEC);
            (0..300).for_each(|i| p.speed.add(T - 100 * SEC + i * 10_000));
            p.speed.waiting(false, T - 97 * SEC);
            p.recent = Recent::default();
            p.speed.waiting(true, T - SEC);
            p.speed.add(T);
            p.recent.add(T);
        }
        assert!(!crawling(&mut v, T));
    }

    /// Снимаем только на старте, а признак ещё секунду держится.
    #[test]
    fn crawling_holds_for_a_second_and_trims_only_at_the_start() {
        let (stock, mut cx) = stuck(80);
        let queue: VecDeque<Req> = stock[0].as_ref().unwrap().queue.iter().copied().take(32).collect();
        let crowd = || {
            let mut v = givers(12, 3);
            for p in v.iter_mut().flatten() {
                (p.queue, p.plan.start) = (queue.clone(), 32);
                (0..3).for_each(|b| p.plan.on_chunk((9, b), T));
            }
            v
        };
        let left = |v: &Peers| v.iter().flatten().map(|p| p.queue.len()).sum::<usize>();
        let (mut v, mut c) = (crowd(), Crawl::default());
        c.step(&mut v, &mut cx, false);
        assert_eq!((cx.crawl, left(&v)), (true, 12 * 32), "посреди просмотра не трогаем");
        c.step(&mut v, &mut cx, true);
        assert_eq!((cx.crawl, left(&v)), (true, 12 * 2));
        let mut v = crowd();
        at(&mut v, 5).recent.add_many(20, T);
        cx.now = T + HOLD / 2;
        c.step(&mut v, &mut cx, true);
        assert_eq!((cx.crawl, left(&v)), (true, 12 * 32), "появился быстрый: предел ещё держим, но не снимаем");
        cx.now = T + HOLD;
        c.step(&mut v, &mut cx, true);
        assert!(!cx.crawl);
    }

    /// Лишнее снимаем один раз, через секунду после первой просьбы, и оно достаётся другим.
    #[test]
    fn a_slow_newcomer_gives_back_what_it_cannot_send_soon() {
        let left = |age: u64, chunks: u32, len: usize| {
            let (mut v, mut cx) = stuck(80);
            let p = at(&mut v, 0);
            p.queue.truncate(len);
            (p.plan.start, p.speed) = (32, Speed::default());
            p.speed.waiting(true, T - age);
            for b in 0..chunks {
                p.plan.on_chunk((0, b), T);
                p.speed.add(T);
            }
            p.trim(&mut cx);
            let n = p.queue.len();
            p.trim(&mut cx);
            assert_eq!((p.queue.len(), cx.refund), (n, (len - n) as i64));
            n
        };
        assert_eq!(left(2 * SEC, 3, 32), 3, "1,5 блока в секунду: оставляем на 2 с");
        assert_eq!(left(2 * SEC, 1, 32), 2, "но не меньше двух");
        assert_eq!(left(SEC / 2, 1, 32), 32, "судить рано");
        assert_eq!(left(2 * SEC, 0, 32), 32, "ещё ничего не дал");
        assert_eq!(left(2 * SEC, 22, 32), 32, "отдаст за 3 с");
        assert_eq!(left(2 * SEC, 32, 200), 200, "уже показал себя: очередь по скорости");
    }

    /// Долго просили по блоку, потом перемотали: секунду ждём заново, а не снимаем всё на первом же шаге.
    #[test]
    fn after_a_seek_a_peer_gets_its_second_again() {
        let left = |ago: u64| {
            let (mut v, mut cx) = stuck(80);
            let p = at(&mut v, 0);
            p.queue.truncate(32);
            (p.plan.start, p.speed) = (32, Speed::default());
            for i in 0..20 {
                p.speed.waiting(true, T - 90 * SEC + i * SEC);
                p.speed.add(T - 90 * SEC + i * SEC + SEC / 2);
                p.speed.waiting(false, T - 90 * SEC + i * SEC + SEC / 2);
                p.plan.on_chunk((0, i as u32), T);
            }
            p.speed.waiting(true, T - ago);
            p.trim(&mut cx);
            p.queue.len()
        };
        assert_eq!((left(SEC / 10), left(2 * SEC)), (32, 3));
    }

    #[test]
    fn hedging_leaves_far_blocks_to_the_usual_order() {
        let (mut v, mut cx) = stuck(80);
        for i in (0..240).rev() {
            at(&mut v, 0).cancel(i, &mut cx);
        }
        cx.refund = 0;
        hedge(&mut v, &mut cx, &Limits::default(), 0, false, true, 1000);
        assert_eq!(-cx.refund as usize, HEDGE_URGENT);
    }

    #[test]
    fn past_the_start_only_the_near_blocks_are_asked_again() {
        let asked = |whole, start| {
            let (mut v, mut cx) = stuck(80);
            hedge(&mut v, &mut cx, &Limits::default(), 0, whole, start, 1000);
            -cx.refund as usize
        };
        assert_eq!((asked(false, true), asked(false, false)), (240, HEDGE_URGENT));
        assert_eq!(asked(true, false), 80, "нужен весь кусок — просим до его конца, но не следующий");
    }

    /// Кусок больше `HEDGE_BLOCKS`: начало уже пришло, хвост у медленного всё равно подстраховываем.
    #[test]
    fn hedging_reaches_the_tail_of_a_big_piece() {
        let (mut v, mut cx) = stuck(1100);
        at(&mut v, 0).queue.truncate(1100);
        for b in 0..1090 {
            cx.pick.got(0, b, IP);
            at(&mut v, 0).queue.pop_front();
        }
        hedge(&mut v, &mut cx, &Limits::default(), 0, true, true, 1000);
        assert_eq!(at(&mut v, 1).queue.iter().filter(|r| r.piece == 0).count(), 10);
    }

    #[test]
    fn corrupter_is_found() {
        let (a, b) = (IpAddr::V4(std::net::Ipv4Addr::new(1, 1, 1, 1)), IpAddr::V4(std::net::Ipv4Addr::new(2, 2, 2, 2)));
        let mut x = Blame::default();
        assert!(x.checked(&Checked { piece: 3, ok: false, filed: false, sums: vec![1, 2] }, vec![a, b]).is_empty());
        let bad = x.checked(&Checked { piece: 3, ok: true, filed: false, sums: vec![1, 9] }, vec![a, a]);
        assert_eq!(bad.into_iter().collect::<Vec<_>>(), [b]);
        assert!(x.idle());
    }

    #[test]
    fn requests_expire_the_same_after_49_days() {
        for now in [T, (u32::MAX as u64 - 300) * 1000] {
            let (mut p, mut q) = (pick(8), VecDeque::new());
            p.take(Want { now, ..want(4) }, &[], &mut q);
            p.expire(now + 900_000);
            let mut again = VecDeque::new();
            p.take(Want { now, ..want(4) }, &[], &mut again);
            assert!(again.iter().all(|r| !q.contains(r)), "рано");
            p.expire(now + 2_100_000);
            let mut again = VecDeque::new();
            p.take(Want { now: now + 2_100_000, ..want(4) }, &[], &mut again);
            assert!(q.iter().all(|r| again.contains(r)), "не просим");
        }
    }

    /// Новый срок действует и на блоки, которые уже просили.
    #[test]
    fn requests_expire_after_the_time_in_the_settings() {
        let again = |ms, after| {
            let (mut p, mut q, mut more) = (pick(8), VecDeque::new(), VecDeque::new());
            p.take(want(4), &[], &mut q);
            p.expire(T + 1000);
            p.repeat_after(ms);
            p.expire(T + after);
            p.take(Want { now: T + after, ..want(4) }, &[], &mut more);
            more.iter().any(|r| q.contains(r))
        };
        assert_eq!((again(1000, 900_000), again(1000, 1_100_000)), (false, true), "обычный срок — 1 с");
        assert_eq!((again(200, 300_000), again(5000, 4_900_000), again(5000, 5_100_000)), (true, false, true));
    }

    /// Обычные значения настроек — те, что раньше были зашиты в коде.
    #[test]
    fn usual_limits_are_the_old_ones() {
        let l = Limits::default();
        assert_eq!((l.hedge, l.copies, l.window), (150_000, 3, 2 * SEC));
        assert_eq!((l.good_queue, l.top_share, l.top_min), (64, 0.25, 10));
        assert_eq!((l.silent, l.choked, l.prove, l.replace), (15 * SEC, 30 * SEC, 30 * SEC, 2 * SEC));
        assert_eq!((l.trials, l.good_speed, l.handshake), (5, 1048576.0, 8 * SEC));
        let t = ts_contract::Tuning::default();
        assert_eq!(t.connect_timeout.as_secs(), 20);
        assert_eq!((t.repeat_after.as_millis(), t.reserve, t.ban_after, t.keep_ends), (1000, 2000, 2, 8 << 20));
    }

    fn worst_by(v: &mut Peers, lim: Limits) -> Option<(usize, bool)> {
        Seats { max: 50, start: 32, lim, ..Default::default() }.worst(v, &pick(8), 0.0, T)
    }

    #[test]
    fn terms_of_a_place_follow_the_settings() {
        let usual = Limits::default();
        // молчит 10 с, обычно ждём 15
        let mut v = crowd();
        v.push(peer(20, None));
        at(&mut v, 24).speed.waiting(true, T - 10 * SEC);
        assert_eq!((worst_by(&mut v, usual), worst_by(&mut v, Limits { silent: 9 * SEC, ..usual })), (None, Some((24, false))));
        // не разрешает качать 40 с, обычно ждём 30
        v[24] = peer(100, None);
        (at(&mut v, 24).choked, at(&mut v, 24).choked_at) = (true, T - 40 * SEC);
        assert_eq!((worst_by(&mut v, usual), worst_by(&mut v, Limits { choked: 50 * SEC, ..usual })), (Some((24, false)), None));
        // медленный с нами 40 с, обычно на проверку 30
        v[24] = peer(40, Some(3));
        assert_eq!((worst_by(&mut v, usual), worst_by(&mut v, Limits { prove: 50 * SEC, ..usual })), (Some((24, true)), None));
        // последнего медленного сменили 3 с назад, обычно меняем раз в 2 с
        let since = |v: &mut Peers, replace| {
            let lim = Limits { replace, ..usual };
            Seats { max: 50, start: 32, slow_drop: T - 3 * SEC, lim, ..Default::default() }.worst(v, &pick(8), 0.0, T)
        };
        assert_eq!((since(&mut v, usual.replace), since(&mut v, 5 * SEC)), (Some((24, true)), None));
        // бережём одного самого быстрого из 24, а не десять: менять есть кого и среди измеренных
        assert_eq!(worst_by(&mut crowd(), usual), None);
        assert!(worst_by(&mut crowd(), Limits { top_min: 1, top_share: 0.01, ..usual }).is_some());
    }

    #[test]
    fn number_of_trials_follows_the_setting() {
        let usual = Limits::default();
        let mut v = crowd();
        v.push(peer(40, Some(3))); // медленный, его и меняем
        for _ in 0..2 {
            v.push(peer(10, None)); // двое на проверке, время ещё не вышло
            v.last_mut().unwrap().as_mut().unwrap().trial = true;
        }
        assert_eq!((worst_by(&mut v, usual), worst_by(&mut v, Limits { trials: 2, ..usual })), (Some((24, true)), None));
    }

    /// Кого отключили ради нового, тому какое-то время не звоним, но хорошему — можно сразу.
    #[test]
    fn a_good_speed_follows_the_setting() {
        let left = |good_speed| {
            let mut v = crowd();
            v.push(peer(40, Some(3)));
            v.push(peer(0, None));
            at(&mut v, 25).seated = false;
            at(&mut v, 24).addr = "9.9.9.9:5".parse().unwrap();
            let mut mem = Memory::default();
            let lim = Limits { good_speed, ..Limits::default() };
            Seats { max: 25, start: 32, lim, ..Default::default() }.admit(25, &mut v, &pick(8), &mut mem, 0.0, T);
            assert!(at(&mut v, 24).dead);
            mem.recently_dropped("9.9.9.9".parse().unwrap())
        };
        assert_eq!((left(Limits::default().good_speed), left(16384.0)), (true, false));
    }

    #[test]
    fn a_good_peer_gets_the_queue_from_the_settings() {
        let mut mem = Memory::default();
        mem.mark_good(IP, 1);
        let mut queue = |good_queue, window| {
            let lim = Limits { good_queue, window, ..Limits::default() };
            let (mut s, mut v) = (Seats { max: 5, start: 32, lim, ..Default::default() }, vec![peer(0, None)]);
            at(&mut v, 0).seated = false;
            s.admit(0, &mut v, &pick(8), &mut mem, 0.0, T);
            (at(&mut v, 0).plan.start, at(&mut v, 0).quick.is_some())
        };
        assert_eq!((queue(64, 2 * SEC), queue(100, SEC)), ((64, false), (100, true)));
    }

    #[test]
    fn second_source_follows_the_settings() {
        let asked = |copies, hedge_at| {
            let (mut v, mut cx) = stuck(4);
            // медленный отдаёт первый блок через 1 с
            hedge(&mut v, &mut cx, &Limits { copies, hedge: hedge_at, ..Limits::default() }, 0, false, true, 100);
            -cx.refund
        };
        assert_eq!((asked(3, 150_000), asked(1, 150_000)), (12, 0), "один источник — у второго не просим");
        assert!(asked(3, 60 * SEC) < asked(3, 150_000), "готовы ждать дольше — просим меньше");
    }

    fn ip(i: u8) -> IpAddr {
        IpAddr::V4(std::net::Ipv4Addr::new(i, i, i, i))
    }

    /// Пиры 1.1.1.1, 2.2.2.2 и дальше с такими скоростями.
    fn rated(rates: &[u32]) -> Peers {
        let mut v: Peers = rates.iter().map(|r| peer(100, Some(*r))).collect();
        for i in 0..v.len() {
            at(&mut v, i).addr = SocketAddr::new(ip(i as u8 + 1), 1);
            at(&mut v, i).recent.add(T);
        }
        v
    }

    fn failed(sums: [u64; 3]) -> Checked {
        Checked { piece: 0, ok: false, filed: false, sums: sums.to_vec() }
    }

    /// Кому сейчас поручен кусок 0 и начинать ли его заново.
    fn alone(b: &mut Blame, v: &mut Peers, now: u64) -> (Vec<IpAddr>, bool) {
        let o = b.avoid(v, &pick(8), now);
        let mut p = pick(8);
        (p.avoid, p.only) = (o.avoid, o.only);
        assert!(p.only.is_empty() || !p.allows(0, ip(99)), "пришедшему позже поручённый кусок не достаётся");
        (v.iter().flatten().map(|q| q.ip()).filter(|a| p.allows(0, *a)).collect(), !o.anew.is_empty())
    }

    #[test]
    fn one_address_does_not_take_all_the_seats() {
        let mut v = rated(&[1; 14]);
        v.push(peer(0, None));
        at(&mut v, 14).seated = false;
        let full = |v: &Peers, max| Seats { max, ..Seats::default() }.crowded(v, 14);
        let same = |v: &mut Peers, n: usize, a: &str| {
            (0..n).chain([14]).for_each(|i| at(v, i).addr = SocketAddr::new(a.parse().unwrap(), 1 + i as u16));
        };
        same(&mut v, 3, "93.184.216.34");
        assert!(!full(&v, 25));
        same(&mut v, 4, "93.184.216.34");
        assert!(full(&v, 25) && !full(&v, 50), "пока мест много, берём всех");
        same(&mut v, 4, "192.168.1.2");
        assert!(!full(&v, 25), "домашний");
    }

    /// Спорят все, кто отдаёт: кусок берём целиком у одного, и виновный находится.
    #[test]
    fn corrupter_among_few_is_found() {
        let (m, x, y) = (ip(1), ip(2), ip(3));
        let mut v = rated(&[9, 5, 4]);
        let mut b = Blame::default();
        assert!(b.checked(&failed([9, 1, 1]), vec![m, x, y]).is_empty());
        assert!(alone(&mut b, &mut v, T).0.len() == 3, "одна неудача ещё ни о чём не говорит");
        assert!(b.checked(&failed([1, 9, 1]), vec![y, m, x]).is_empty());
        let (first, _) = alone(&mut b, &mut v, T);
        assert_eq!(first.len(), 1, "просим у одного");
        assert_eq!(alone(&mut b, &mut v, T), (first.clone(), false), "и не меняем его, пока кусок не проверен");
        let mut one = first[0];
        if one == m {
            assert!(b.checked(&failed([9, 9, 9]), vec![m; 3]).is_empty(), "вдруг кусок не сойдётся ни у кого");
            one = alone(&mut b, &mut v, T).0[0];
        }
        assert_ne!(one, m);
        assert_eq!(b.checked(&Checked { piece: 0, ok: true, filed: false, sums: vec![1, 1, 1] }, vec![one; 3]), HashSet::from([m]));
    }

    /// Единственный раздающий с одним битым куском: остальное он отдаёт исправно, гнать его нельзя.
    #[test]
    fn the_only_seed_with_a_bad_piece_stays() {
        let mut v = rated(&[5]);
        let mut b = Blame::default();
        for i in 0..20 {
            assert!(b.checked(&failed([9, 9, 9]), vec![ip(1); 3]).is_empty());
            assert_eq!(alone(&mut b, &mut v, T + i * SEC).0, [ip(1)]);
        }
    }

    /// Поручили одному, а он тянет: через срок кусок с начала берём у другого. Другого нет — ждём этого.
    #[test]
    fn a_whole_piece_is_not_awaited_forever() {
        for n in [1, 2] {
            let mut v = rated(&[9, 5][..n]);
            let mut b = Blame::default();
            (0..2).for_each(|_| {
                b.checked(&failed([9, 9, 9]), vec![ip(1); 3]);
            });
            let (first, _) = alone(&mut b, &mut v, T);
            assert_eq!(alone(&mut b, &mut v, T + 9 * SEC), (first.clone(), false));
            let late = T + 121 * SEC;
            v.iter_mut().flatten().for_each(|p| p.speed.add(late));
            let (next, anew) = alone(&mut b, &mut v, late);
            assert_eq!((next != first, anew), (n == 2, n == 2));
        }
    }

    /// Тот, кому поручили, перестал отдавать: другой начинает с начала, иначе виновного не найти.
    #[test]
    fn a_new_assignee_starts_the_piece_anew() {
        let mut v = rated(&[9, 5]);
        let mut b = Blame::default();
        (0..2).for_each(|_| {
            b.checked(&failed([9, 9, 9]), vec![ip(1); 3]);
        });
        let (first, _) = alone(&mut b, &mut v, T);
        v.iter_mut().flatten().filter(|p| p.ip() == first[0]).for_each(|p| p.choked = true);
        let (next, anew) = alone(&mut b, &mut v, T);
        assert!(next != first && anew);
        v.iter_mut().flatten().for_each(|p| p.choked = false);
        assert_eq!(alone(&mut b, &mut v, T), (next, false), "вернулся — но поручено уже другому");
    }

    /// Блок потерял единственный, у кого он есть: ждать его, пока идут остальные, незачем.
    #[test]
    fn a_block_lost_by_the_only_holder_is_asked_again() {
        let asked = |skipped, after| {
            let (mut v, mut cx) = stuck(4);
            v.pop();
            cx.now = T + after;
            cx.pick.expire(cx.now);
            let p = at(&mut v, 0);
            p.recent.add_many(200, cx.now);
            p.skipped = skipped;
            let n = p.queue.len();
            hedge(&mut v, &mut cx, &Limits::default(), 0, false, false, 100);
            let p = at(&mut v, 0);
            assert_eq!(p.queue.len(), n);
            p.queue.back() == Some(&Req { piece: 0, block: 0 })
        };
        assert!(asked(1, 2 * SEC));
        assert!(!asked(1, SEC / 2) && !asked(0, 2 * SEC), "не потерян, а только в пути");
    }

    /// Блок обошли все, у кого просили: берём его у третьего, а нет третьего — просим снова.
    #[test]
    fn a_block_lost_by_all_its_holders_is_asked_again() {
        for third in [false, true] {
            let (mut v, mut cx) = stuck(4);
            let queue = at(&mut v, 0).queue.clone();
            at(&mut v, 1).queue = queue;
            if third {
                v.push(peer(100, Some(20)));
                at(&mut v, 2).addr = SocketAddr::new(ip(3), 1);
            }
            cx.now = T + 2 * SEC;
            cx.pick.expire(cx.now);
            for p in v.iter_mut().flatten() {
                p.recent.add_many(200, cx.now);
            }
            (0..2).for_each(|i| at(&mut v, i).skipped = 1);
            hedge(&mut v, &mut cx, &Limits::default(), 0, false, false, 100);
            let r = Req { piece: 0, block: 0 };
            let again = (0..2).filter(|&i| at(&mut v, i).queue.back() == Some(&r)).count();
            assert_eq!((again, third && at(&mut v, 2).queue.contains(&r)), (!third as usize, third));
        }
    }
}
