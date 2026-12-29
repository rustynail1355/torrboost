//! Кому звонить: адреса от трекеров, DHT и пиров, повторы после неудачи.
use crate::blocked::Blocked;
use crate::memory::Memory;
use crate::peer::{Peer, Stage};
use crate::rules::SEC;
use crate::seats::Peers;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr as Addr};
use ts_contract::Origin;

/// Столько звонков сразу, когда свободных мест осталось не больше десятой части.
pub const FEW_CALLS: usize = 25;
/// Кто молчит дольше, места в очереди звонков не держит: зовём следующего, а ответа ждём дальше.
const SLOW: u64 = SEC;
/// Только в начале просмотра, пока пиров нет; потом спешить некуда, а роутеру лишние соединения ни к чему.
const RUSH: u64 = 30 * SEC;
/// Вместе с молчащими ждём не больше стольких очередей. На стенде четыре не быстрее двух.
pub const WAITING: usize = 2;

/// Через столько повторяем сорванный звонок, пока не подключён никто, а человек ждёт. Иначе — через минуту и дольше.
pub const AGAIN: u64 = 4 * SEC;

#[derive(Default)]
pub struct Cand {
    next: u64,
    rest: u64, // раньше этого времени не звоним, даже если ждут
    due: u64,  // позвонили раньше срока, а срок был такой; 0 — звонок обычный
    fails: u32,
    urged: u64, // когда звонили сразу, не выждав срока: связь пропала не по вине пира
    /// Первый способ начать разговор не приняли: теперь вторым. Какой из них без шифра, решает `Dialer::open`.
    pub other: bool,
    /// Правило о шифре сменилось посреди звонка: его неудача ничего не значит.
    anew: bool,
    pub utp: bool, // по TCP соединяется, но тут же рвёт: пробуем только uTP
    busy: bool,
    rumor: bool, // назвал только другой пир: такое место уступает адресу от трекера и DHT
    /// Кто назвал первым. Только для счёта: кому звонить, от этого не зависит.
    pub origin: Origin,
}

impl Cand {
    /// Прежние неудачи ничего не значат, а откуда адрес, помним.
    pub fn forget(&mut self) {
        *self = Cand { origin: self.origin, ..Cand::default() };
    }

    fn free(&self, a: &Addr, ours: Option<IpAddr>, mem: &Memory, now: u64) -> bool {
        self.next <= now && self.fits(a, ours, mem)
    }

    fn fits(&self, a: &Addr, ours: Option<IpAddr>, mem: &Memory) -> bool {
        !self.busy && ts_sys::net::source(ours, a.ip()).is_ok() && mem.rank(*a).is_some() && !mem.recently_dropped(a.ip())
    }
}

/// Адрес, по которому пир возможен: не «любой», не рассылка и не из тех, что работают только внутри одного кабеля.
pub fn fit(a: &Addr) -> bool {
    a.port() != 0
        && match a.ip() {
            IpAddr::V4(ip) => (1..224).contains(&ip.octets()[0]),
            IpAddr::V6(ip) => !ip.is_unspecified() && !ip.is_multicast() && !ip.is_unicast_link_local(),
        }
}

/// Кому сейчас звоним: кто держит очередь и кто молчит, а в начале просмотра (`rush`) её не держит.
pub fn calling(peers: &Peers, rush: bool, now: u64) -> (HashSet<Addr>, HashSet<Addr>) {
    let calls = peers.iter().flatten().filter(|p| p.call && !p.seated && !p.dead);
    let (late, busy): (Vec<&Peer>, Vec<&Peer>) = calls.partition(|p| rush && matches!(p.stage, Stage::Connecting) && now - p.born > SLOW);
    let busy: HashSet<Addr> = busy.iter().map(|p| p.addr).collect();
    // По TCP молчит, а по uTP уже здоровается: такой держит очередь, и считаем его один раз.
    let late = late.iter().map(|p| p.addr).filter(|a| !busy.contains(a)).collect();
    (busy, late)
}

/// Начало просмотра, предзагрузка тоже: её ждёт человек. Остальным раздачам спешить некуда.
#[derive(Default)]
pub struct Rush {
    /// Когда начали смотреть и когда смотрели последний раз; 0 — ещё не смотрели.
    began: u64,
    seen: u64,
}

impl Rush {
    /// Перемотка закрывает одно соединение и открывает другое: это тот же просмотр. После долгого простоя — новый.
    pub fn on(&mut self, watched: bool, now: u64) -> bool {
        if !watched {
            return false;
        }
        if self.began == 0 || now - self.seen > RUSH {
            self.began = now;
        }
        self.seen = now;
        now - self.began < RUSH
    }
}

pub struct Dialer {
    /// Звонить и по IPv6.
    pub v6: bool,
    /// С какого адреса звоним; куда с него не попасть, тому не звоним. Через прокси — пусто.
    pub ours: Option<IpAddr>,
    /// Без шифра не звонить даже тем, кто его не принял.
    pub encrypt: bool,
    /// Звонить сначала без шифра, а с шифром — тем, кто так не принял. Нет — наоборот.
    pub open: bool,
    /// Кому звонить запрещено.
    pub blocked: Blocked,
    /// Сколько адресов помнить.
    pub reserve: usize,
    /// Сколько ждать соединения, когда больше звать некого.
    pub connect: u64,
    pub all: HashMap<Addr, Cand>,
    /// С какого времени считаем звонки раньше срока и сколько их было.
    pub early: (u64, usize),
}

impl Default for Dialer {
    fn default() -> Dialer {
        Dialer {
            v6: false,
            ours: None,
            encrypt: false,
            open: false,
            blocked: Blocked::default(),
            reserve: ts_contract::Tuning::default().reserve,
            connect: ts_contract::Tuning::default().connect_timeout.as_micros() as u64,
            all: HashMap::new(),
            early: (0, 0),
        }
    }
}

impl Dialer {
    pub fn add(&mut self, v: impl IntoIterator<Item = Addr>) {
        self.add_from(Origin::Link, v);
    }

    pub fn add_from(&mut self, origin: Origin, v: impl IntoIterator<Item = Addr>) {
        self.add_named(v.into_iter().map(|a| (a, origin)));
    }

    /// Одной пачкой и в порядке прихода: при полном списке от этого зависит, кто в нём останется.
    pub fn add_named(&mut self, v: impl IntoIterator<Item = (Addr, Origin)>) {
        self.take(v, false);
    }

    /// Адреса, которые назвали пиры: выдумать их ничего не стоит.
    pub fn rumors(&mut self, v: impl IntoIterator<Item = Addr>) {
        self.take(v.into_iter().map(|a| (a, Origin::Pex)), true);
    }

    fn take(&mut self, v: impl IntoIterator<Item = (Addr, Origin)>, rumor: bool) {
        let good = |a: &Addr| fit(a) && (self.v6 || a.is_ipv4()) && !self.blocked.has(a.ip());
        let mut new: Vec<(Addr, Origin)> = v.into_iter().map(|(a, o)| (ts_sys::net::plain(a), o)).filter(|n| good(&n.0)).collect();
        new.retain(|(a, _)| match self.all.get_mut(a) {
            Some(c) => {
                c.rumor &= rumor;
                false
            }
            None => true,
        });
        // Мест нет — уходят те, до кого не дозвонились чаще всего, иначе мусор закрыл бы дорогу настоящим.
        let over = (self.all.len() + new.len()).saturating_sub(self.reserve);
        if over > 0 {
            let mut bad: Vec<(u32, Addr)> = self
                .all
                .iter()
                .filter(|c| !c.1.busy && c.1.fails > if rumor && !c.1.rumor { 2 } else { 0 })
                .map(|(a, c)| (c.fails, *a))
                .collect();
            bad.sort_unstable();
            bad.iter().rev().take(over).for_each(|b| {
                self.all.remove(&b.1);
            });
        }
        let over = if rumor { 0 } else { (self.all.len() + new.len()).saturating_sub(self.reserve) };
        if over > 0 {
            let idle: Vec<Addr> = self.all.iter().filter(|c| c.1.rumor && !c.1.busy).map(|c| *c.0).take(over).collect();
            idle.iter().for_each(|a| {
                self.all.remove(a);
            });
        }
        for (a, origin) in new {
            if self.all.len() < self.reserve {
                self.all.entry(a).or_insert(Cand { rumor, origin, ..Cand::default() });
            }
        }
    }

    /// Сколько ждать соединения: чем длиннее очередь адресов, тем меньше, от `connect` (обычно 20 с) до 3 с (reducedDialTimeout).
    /// Считаем от обычных для TorrServer 25 звонков, даже если звоним сотне: иначе молчащие держали бы всю сотню до 10 с,
    /// а живые адреса ждали бы за ними. `late` — кого ждём сверх очереди: иначе, взяв лишнюю сотню адресов, мы сочли бы
    /// очередь короткой и держали молчащих дольше. Никто не ждёт — они никому не мешают.
    pub fn patience(&self, late: usize, mem: &Memory, now: u64) -> u64 {
        let waiting = self.all.iter().filter(|(a, c)| c.free(a, self.ours, mem, now)).count();
        let queue = if waiting == 0 { 0 } else { waiting + late };
        (self.connect * FEW_CALLS as u64 / (queue + FEW_CALLS) as u64).max(3 * SEC)
    }

    pub fn next_ready(&self, mem: &Memory, now: u64) -> bool {
        self.all.iter().any(|(a, c)| c.free(a, self.ours, mem, now))
    }

    /// Начать ли разговор без шифра.
    fn plain(&self, c: &Cand) -> bool {
        !self.encrypt && c.other != self.open
    }

    /// Следующий адрес, начинать ли без шифра и только ли по uTP: сначала те, кто раньше отдавал быстро, потом с меньшим числом неудач, молчуны последними.
    pub fn next(&mut self, mem: &Memory, now: u64) -> Option<(Addr, bool, bool)> {
        let a = *self
            .all
            .iter()
            .filter(|(a, c)| c.free(a, self.ours, mem, now))
            .min_by_key(|(a, c)| (mem.rank(**a), c.fails + c.rumor as u32, c.fails, c.next))?
            .0;
        let c = self.all.get_mut(&a).unwrap();
        (c.busy, c.rest) = (true, now + AGAIN);
        let c = &self.all[&a];
        Some((a, self.plain(c), c.utp))
    }

    /// Никто не подключён, а человек ждёт: адрес, которому звонить ещё рано, но с прошлого звонка прошло `AGAIN`.
    /// Сначала те, кто раньше отвечал, остальные по кругу. За `AGAIN` не больше `FEW_CALLS`: мёртвых адресов бывают сотни, и роутеру
    /// незачем получать их все каждые несколько секунд.
    pub fn again(&mut self, mem: &Memory, now: u64) -> Option<(Addr, bool, bool)> {
        if now - self.early.0 >= AGAIN {
            self.early = (now, 0);
        }
        if self.early.1 >= FEW_CALLS {
            return None;
        }
        let rested = |a: &Addr, c: &Cand| c.next > now && c.rest <= now && c.fits(a, self.ours, mem);
        let a = *self.all.iter().filter(|(a, c)| rested(a, c)).min_by_key(|(a, c)| (mem.rank(**a), c.fails > 0, c.rest))?.0;
        self.early.1 += 1;
        let c = self.all.get_mut(&a).unwrap();
        (c.busy, c.rest, c.due) = (true, now + AGAIN, c.next);
        let c = &self.all[&a];
        Some((a, self.plain(c), c.utp))
    }

    /// Стоит ли звонить с шифром тому, кто промолчал в ответ на открытое приветствие. Один раз: мёртвых адресов много.
    pub fn untried(&self, a: &Addr) -> bool {
        self.open && self.all.get(a).is_some_and(|c| c.fails == 0 && c.due == 0)
    }

    /// Правило о шифре сменилось: прежние неудачи ничего не значат. Кому звоним сейчас, тем при неудаче — сразу заново.
    pub fn demand(&mut self, encrypt: bool, open: bool) {
        (self.encrypt, self.open) = (encrypt, open);
        self.all.values_mut().filter(|c| c.busy).for_each(|c| c.anew = true);
        self.all.values_mut().filter(|c| !c.busy).for_each(|c| {
            if c.fails > 0 || c.other || c.utp {
                *c = Cand { rumor: c.rumor, origin: c.origin, ..Cand::default() };
            }
        });
    }

    /// Связь пропала не по вине пира: звоним сразу. Пропадает снова и снова — дело в нём самом: ждём обычный срок.
    pub fn at_once(&mut self, a: Addr, now: u64) {
        let ready = |c: &&mut Cand| !c.busy && (c.urged == 0 || now - c.urged > 5 * 60 * SEC);
        if let Some(c) = self.all.get_mut(&a).filter(ready) {
            (c.next, c.urged) = (now, now);
        }
    }

    /// Не дозвонились не по вине пира: скоро повторим.
    pub fn later(&mut self, a: Addr, now: u64) {
        if let Some(c) = self.all.get_mut(&a).filter(|c| c.busy) {
            (c.busy, c.next, c.due) = (false, c.due.max(now + 5 * SEC), 0);
            if std::mem::take(&mut c.anew) {
                (c.other, c.utp) = (false, false);
            }
        }
    }

    /// Соединения с адресом больше нет. `reached` — ответил на рукопожатие, `refused` — соединился, но
    /// оборвал начало разговора, `tcp` — это было по TCP.
    pub fn gone(&mut self, a: Addr, reached: bool, refused: bool, tcp: bool, now: u64) {
        // TCP и uTP одного адреса кончаются и вместе, а звонок был один.
        let Some(c) = self.all.get_mut(&a).filter(|c| c.busy) else { return };
        c.busy = false;
        let anew = std::mem::take(&mut c.anew);
        if anew {
            (c.other, c.utp) = (false, false);
        }
        if anew && !reached {
            *c = Cand { rumor: c.rumor, origin: c.origin, ..Cand::default() };
        } else if refused && !c.other && !self.encrypt {
            (c.other, c.next) = (true, now);
        } else if refused && tcp {
            (c.other, c.utp, c.next) = (false, true, now);
        } else if reached {
            (c.fails, c.due, c.rest, c.next) = (0, 0, now + AGAIN, now + 60 * SEC);
            c.rumor = false; // там и правда кто-то есть
        } else if c.due > 0 {
            // Лишняя попытка обычный срок не отодвигает и неудачей не считается.
            (c.other, c.utp, c.next, c.due) = (false, false, c.due.max(now + AGAIN), 0);
        } else {
            c.fails += 1;
            (c.other, c.utp) = (false, false);
            c.next = now + ((30 * SEC) << c.fails.min(6));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peer::Via;

    #[test]
    fn addresses_worth_a_call() {
        let list = [
            "[2001:db8::1]:5",
            "[::ffff:9.9.9.9]:5",
            "[fe80::1]:5",
            "[ff02::1]:5",
            "[::]:5",
            "[2001:db8::1]:0",
            "0.0.0.0:5",
            "224.0.0.1:5",
        ];
        let known = |v6| {
            let mut d = Dialer { v6, ..Dialer::default() };
            d.add(list.iter().map(|a| a.parse().unwrap()));
            let mut v: Vec<String> = d.all.keys().map(|a| a.to_string()).collect();
            v.sort();
            v
        };
        assert_eq!(known(false), ["9.9.9.9:5"], "IPv4 в обёртке — обычный IPv4");
        assert_eq!(known(true), ["9.9.9.9:5", "[2001:db8::1]:5"]);
    }

    #[test]
    fn the_first_to_name_an_address_is_remembered() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a: Addr = "9.9.9.9:5".parse().unwrap();
        d.rumors([a]);
        d.add_from(Origin::Tracker, [a]);
        assert!(d.all[&a].origin == Origin::Pex && !d.all[&a].rumor);
        d.next(&mem, SEC).unwrap();
        d.demand(true, false);
        d.gone(a, false, false, true, SEC);
        d.next(&mem, SEC).unwrap();
        d.gone(a, false, false, true, SEC);
        d.demand(false, false);
        d.all.get_mut(&a).unwrap().forget();
        assert_eq!(d.all[&a].origin, Origin::Pex);
    }

    #[test]
    fn only_at_the_start_the_silent_let_others_in() {
        let a = |i: u16| Addr::new(std::net::Ipv4Addr::new(192, 0, 2, 9).into(), i);
        let peer = |i, born| Some(Peer::calling(Via::Utp(0), a(i), 1, born, false, None));
        let now = 100 * SEC;
        let mut v: Peers =
            vec![peer(1, now - SLOW - 1), peer(2, now), peer(3, now - 5 * SEC), peer(3, now - 5 * SEC), peer(4, now - 5 * SEC), None];
        v[3].as_mut().unwrap().stage = Stage::Hello(vec![]);
        v[4].as_mut().unwrap().dead = true;
        assert_eq!(calling(&v, true, now), ([a(2), a(3)].into(), [a(1)].into()));
        assert_eq!(calling(&v, false, now), ([a(1), a(2), a(3)].into(), [].into()));
    }

    /// Для пиров назначен адрес IPv6: до IPv4 с него не дойти, и ждать таких незачем.
    #[test]
    fn addresses_out_of_reach_are_not_called() {
        let (mut d, mem) = (Dialer { v6: true, ours: "2001:db8::2".parse().ok(), ..Dialer::default() }, Memory::default());
        d.add(["9.9.9.9:5", "8.8.8.8:5", "[2001:db8::9]:5"].map(|a| a.parse().unwrap()));
        assert_eq!(d.next(&mem, SEC).map(|n| n.0.to_string()).as_deref(), Some("[2001:db8::9]:5"));
        assert!(d.next(&mem, SEC).is_none() && !d.next_ready(&mem, SEC) && d.again(&mem, SEC).is_none());
        d.ours = None; // включили прокси
        assert!(d.next(&mem, SEC).is_some_and(|n| n.0.is_ipv4()));
    }

    #[test]
    fn forbidden_addresses_are_not_called() {
        let mut d = Dialer { blocked: Blocked::of("x:9.9.9.0-9.9.9.255"), ..Dialer::default() };
        d.add(["9.9.9.9:5", "[::ffff:9.9.9.1]:5", "9.9.8.9:5"].map(|a| a.parse().unwrap()));
        assert_eq!(d.all.keys().map(|a| a.to_string()).collect::<Vec<_>>(), ["9.9.8.9:5"]);
    }

    #[test]
    fn silent_addresses_do_not_hold_the_queue() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        assert_eq!(d.patience(0, &mem, SEC), 20 * SEC);
        d.add((0..150).map(a));
        assert_eq!(d.patience(0, &mem, SEC), 3 * SEC, "ждут 150 адресов");
        d.connect = 70 * SEC;
        assert_eq!(d.patience(0, &mem, SEC), 10 * SEC, "срок из настройки");
    }

    /// Обе очереди заняли 200 молчащих, а живые адреса пришли позже.
    #[test]
    fn late_comers_do_not_wait_for_two_silent_queues() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        d.add((0..200).map(a));
        while d.next(&mem, SEC).is_some() {}
        assert_eq!(d.patience(100, &mem, SEC), 20 * SEC, "звать больше некого — ждём, сколько обычно");
        d.add((200..220).map(a));
        assert!(d.patience(100, &mem, SEC) < 4 * SEC);
    }

    /// Пир здоровается, а дальше его пакеты теряются: сразу звоним один раз, потом как всем.
    #[test]
    fn a_road_lost_again_is_not_called_at_once() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a: Addr = "9.9.9.9:5".parse().unwrap();
        d.add([a]);
        let lost = |d: &mut Dialer, now| {
            assert!(d.next(&mem, now).is_some());
            d.gone(a, true, false, true, now);
            d.at_once(a, now);
            d.next_ready(&mem, now)
        };
        assert!(lost(&mut d, SEC));
        assert!(!lost(&mut d, 21 * SEC));
        assert!(!lost(&mut d, 90 * SEC));
        assert!(lost(&mut d, 400 * SEC), "прошло больше пяти минут");
    }

    /// Четыре звонка по кругу: без шифра, с шифром и то же только по uTP. Правило сменили посреди звонка — круг начинаем заново.
    #[test]
    fn plain_calls_come_first_when_told() {
        let (mut d, mem) = (Dialer { open: true, ..Dialer::default() }, Memory::default());
        let a: Addr = "9.9.9.9:5".parse().unwrap();
        d.add([a]);
        let call = |d: &mut Dialer, tcp| {
            let x = d.next(&mem, SEC).map(|x| (x.1, x.2));
            d.gone(a, false, true, tcp, SEC);
            x
        };
        let ways = [true, true, false, false].map(|tcp| call(&mut d, tcp));
        assert_eq!(ways, [Some((true, false)), Some((false, false)), Some((true, true)), Some((false, true))]);
        assert_eq!(call(&mut d, true), None, "неудача: ждём минуту");
        for open in [false, true] {
            d.all.clear();
            d.open = !open;
            d.add([a]);
            assert_eq!(d.next(&mem, SEC).unwrap().1, !open);
            d.demand(false, open);
            d.gone(a, false, true, true, SEC);
            assert_eq!(d.next(&mem, SEC).unwrap(), (a, open, false));
        }
        // Пир ответил, пока правило менялось: способ, выбранный по старому правилу, по новому значит другое.
        d.all.clear();
        d.open = false;
        d.add([a]);
        assert_eq!((call(&mut d, true), d.next(&mem, SEC).unwrap().1), (Some((false, false)), true));
        d.demand(false, true);
        d.gone(a, true, false, true, SEC);
        assert_eq!(d.next(&mem, 100 * SEC).unwrap(), (a, true, false), "снова сначала без шифра");
        d.demand(true, true);
        d.gone(a, false, true, true, SEC);
        assert_eq!(d.next(&mem, SEC).unwrap(), (a, false, false), "только шифрованные");
    }

    #[test]
    fn early_calls_do_not_move_the_usual_time() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a: Addr = "9.9.9.9:5".parse().unwrap();
        d.add([a]);
        let t = 100 * SEC;
        assert!(d.again(&mem, t).is_none(), "ему ещё не звонили: это дело next");
        d.next(&mem, t).unwrap();
        d.gone(a, false, false, true, t);
        assert!(d.next(&mem, t + 59 * SEC).is_none() && d.again(&mem, t + AGAIN - 1).is_none());
        for i in 1..=5 {
            assert!(d.again(&mem, t + i * AGAIN).is_some() && d.again(&mem, t + i * AGAIN).is_none(), "уже звоним");
            // Не принял шифр, потом не ответил и без него: это одна попытка.
            d.gone(a, false, true, true, t + i * AGAIN);
            assert_eq!(d.next(&mem, t + i * AGAIN), Some((a, true, false)));
            d.gone(a, false, false, true, t + i * AGAIN);
        }
        d.again(&mem, t + 30 * SEC).unwrap();
        (0..2).for_each(|_| d.gone(a, false, false, true, t + 30 * SEC)); // TCP и uTP сразу
        assert!(d.next(&mem, t + 60 * SEC - 1).is_none() && d.next(&mem, t + 60 * SEC).is_some(), "обычный срок прежний");
        (0..2).for_each(|_| d.gone(a, false, false, true, t + 60 * SEC));
        assert!(d.next(&mem, t + 179 * SEC).is_none() && d.next(&mem, t + 180 * SEC).is_some(), "неудача вторая, а не седьмая");
    }

    /// Прокси оборвался посреди лишней попытки: обычный срок остаётся прежним.
    #[test]
    fn a_lost_proxy_does_not_bring_the_usual_time_closer() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a: Addr = "9.9.9.9:5".parse().unwrap();
        d.add([a]);
        d.next(&mem, SEC).unwrap();
        d.gone(a, false, false, true, SEC);
        d.again(&mem, 10 * SEC).unwrap();
        d.later(a, 10 * SEC);
        assert!(d.next(&mem, 60 * SEC).is_none() && d.next(&mem, 61 * SEC).is_some());
        d.later(a, 61 * SEC);
        assert!(d.next(&mem, 66 * SEC).is_some(), "обычный звонок повторяем скоро, как раньше");
    }

    #[test]
    fn early_calls_are_few_and_begin_with_those_who_answered() {
        let (mut d, mem) = (Dialer::default(), Memory::default());
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        d.add((0..200).map(a));
        while let Some((x, ..)) = d.next(&mem, SEC) {
            d.gone(x, x == a(150), false, true, SEC);
        }
        d.all.get_mut(&a(199)).unwrap().fails = 5; // давно не отвечает, но и до него очередь дойдёт
        let mut some = |now| {
            let v: Vec<Addr> = std::iter::from_fn(|| d.again(&mem, now)).map(|x| x.0).collect();
            v.iter().for_each(|x| d.gone(*x, *x == a(150), false, true, now));
            v
        };
        let first = some(10 * SEC);
        assert_eq!((first.len(), first[0]), (FEW_CALLS, a(150)));
        assert!(some(13 * SEC).is_empty());
        let mut all: HashSet<Addr> = first.into_iter().collect();
        for i in 1..9 {
            let v = some((10 + 4 * i) * SEC);
            assert!(v.len() == FEW_CALLS && v[0] == a(150), "кто отвечал, тот первый");
            all.extend(v);
        }
        assert_eq!(all.len(), 200, "остальные по кругу");
    }

    #[test]
    fn rush_starts_again_only_after_a_long_rest() {
        let mut r = Rush::default();
        let mut on = |watched, s: u64| r.on(watched, (100 + s) * SEC);
        assert!(!on(false, 0), "раздачу только открыли");
        assert!((50..80).all(|s| on(true, s)));
        assert!(!on(true, 80) && !on(false, 81) && !on(true, 85), "перемотка");
        assert!(!on(false, 100) && on(true, 116), "вернулись через полминуты");
    }

    /// Один пир может назвать сколько угодно выдуманных адресов: настоящим они дорогу не закрывают.
    #[test]
    fn addresses_from_peers_give_way_to_the_rest() {
        let mut d = Dialer { reserve: 60, ..Dialer::default() };
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        d.rumors((0..70).map(a));
        d.add([a(3), a(100), a(101)]);
        assert!([3, 100, 101].iter().all(|i| d.all.contains_key(&a(*i))) && d.all.len() == 60);
        d.add((200..300).map(a));
        assert!([3, 100, 101].iter().all(|i| d.all.contains_key(&a(*i))) && d.all.len() == 60, "проверенных не трогаем");
        d.rumors([a(500)]);
        assert!(!d.all.contains_key(&a(500)));
        // Не дозвонились один раз — это ещё не повод отдать место выдуманному.
        let (dead, ..) = d.next(&Memory::default(), SEC).unwrap();
        d.gone(dead, false, false, true, SEC);
        d.rumors([a(500)]);
        assert!(!d.all.contains_key(&a(500)) && d.all.contains_key(&dead));
    }

    /// Трекер и DHT ответили разом, а список полон: адрес, уступивший место, той же пачкой не возвращается.
    #[test]
    fn one_batch_does_not_bring_back_the_dead() {
        let (mut d, mem) = (Dialer { reserve: 60, ..Dialer::default() }, Memory::default());
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        d.add((0..60).map(a));
        let (dead, ..) = d.next(&mem, SEC).unwrap();
        d.gone(dead, false, false, true, SEC);
        d.add_named([(a(100), Origin::Tracker), (dead, Origin::Dht)]);
        assert!(!d.all.contains_key(&dead) && d.all[&a(100)].origin == Origin::Tracker && d.all.len() == 60);
    }

    #[test]
    fn dead_addresses_make_room() {
        let (mut d, mem) = (Dialer { reserve: 60, ..Dialer::default() }, Memory::default());
        let a = |i: u32| Addr::new(std::net::Ipv4Addr::from(0x0b00_0000 + i).into(), 1000);
        d.add((0..70).map(a));
        assert_eq!((d.all.len(), Dialer::default().reserve), (60, 2000));
        d.add([a(9999)]);
        assert!(!d.all.contains_key(&a(9999)), "с неиспытанными адресами новый не поместился бы");
        let (dead, ..) = d.next(&mem, SEC).unwrap();
        d.gone(dead, false, false, true, SEC);
        d.add([a(9999)]);
        assert!(d.all.contains_key(&a(9999)) && !d.all.contains_key(&dead) && d.all.len() == 60);
    }
}
