//! Сетевой поток: один на все раздачи. Принимает пакеты и соединения, раздаёт их раздачам и
//! делит между ними скорость и место в кэше.

use crate::answers::Answers;
use crate::api::Tor;
use crate::blocked::Blocked;
use crate::cipher::Cipher;
use crate::disk::{self, Old, Shared, lock};
use crate::find::{Me, Net as Outside, Road, Trust};
use crate::keep::Keep;
use crate::list::List;
use crate::lpd::{self, Lpd};
use crate::memory::Memory;
use crate::mse::Want;
use crate::nodes::Shelf;
use crate::pace;
use crate::peer::{Greet, Guest, Peer, Stage, Via};
use crate::pick::BLOCK;
use crate::proxy::Proxy;
use crate::rules::{SEC, now};
use crate::search::{Helpers, Mail, Search};
use crate::strain::{STOCK, Strain};
use crate::swarm::{Before, Left, Swarm, erase};
use crate::utp::{Act, Utp};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use ts_contract::{Hash, Health, Origin, Peer as PeerInfo, Router, Settings, Trackers};
use ts_sys::net::{BATCH, Event, Poll, Socket, Udp, accept};

const UDP: u64 = u64::MAX;
const LISTEN: u64 = u64::MAX - 1;
/// Столько незнакомых держим по TCP и столько же по uTP: звонок по uTP подделать легко, и настоящим он не мешает.
const GUESTS: usize = 60;
/// Гость, который столько молчит, уступает место новому.
const GUEST_QUIET: u64 = SEC;
const NO_LIMIT: f64 = (1u64 << 32) as f64;
/// Пакеты копятся в буфере системы и забираются пачкой: круг не короче этого.
/// Пир, который столько не забирает, соединение не читает.
const BEHIND: usize = 4 << 20;
const TICK: u64 = 500;

/// Номер соединения: раздача и место в ней. Нулевая «раздача» — гости.
pub fn tag(slot: usize, i: usize) -> u64 {
    (slot as u64 + 1) << 32 | i as u64
}

fn untag(id: u64) -> (Option<usize>, usize) {
    (((id >> 32) as usize).checked_sub(1), id as u32 as usize)
}

pub enum Cmd {
    Add {
        tor: Arc<Tor>,
        sh: Arc<Shared>,
        peers: Vec<SocketAddr>,
    },
    /// Раздача уже открыта: добавить трекеры, пиров и описание.
    More {
        hash: Hash,
        trackers: Vec<String>,
        peers: Vec<SocketAddr>,
        info: Vec<u8>,
    },
    /// Проверка скорости; `max` 0 — прервать.
    Test {
        hash: Hash,
        time: Duration,
        max: u64,
    },
    /// Скачивать в обычные файлы.
    Keep(Hash, Arc<Keep>),
    Load(Hash, ts_contract::Load),
    Recheck(Hash),
    Close {
        hash: Hash,
        erase: bool,
    },
    Configure(Box<Settings>),
    Peers(Hash, Sender<Vec<PeerInfo>>),
    Trackers(Hash, Sender<Vec<ts_contract::Tracker>>),
    /// Порт, под которым нас видно снаружи.
    Outer(u16),
    /// Роутер спрашиваем заново: пока он не ответил, порт снаружи снова наш.
    Afresh,
    /// Роутер порт больше не держит.
    Shut,
    Health(Sender<Health>),
    Stop,
}

/// То, чем пользуются все раздачи.
pub struct Wire {
    pub poll: Poll,
    pub utp: Utp,
    pub mail: Mail,
    pub helpers: Helpers,
    /// Живые узлы DHT, общие для всех раздач.
    pub nodes: Shelf,
    pub proxy: Option<Arc<Proxy>>,
    pub cipher: Cipher,
    owner: Vec<u64>, // соединение uTP → номер
    pub set: Settings,
    /// С кем нельзя иметь дела.
    pub blocked: Blocked,
    pub mem: Memory,
    pub now: u64,
    pub up_room: f64,
    /// Предел приёма сейчас, байт в секунду: настройка и правила скорости; без предела — бесконечность.
    pub limit: f64,
    /// Сколько блоков общий предел разрешает попросить сейчас; меньше нуля — взято вперёд.
    pub spare: f64,
    /// Хоть одну раздачу смотрят, а не только предзагружают.
    pub watched: bool,
    /// Доля кэша на одного читателя.
    pub share: u64,
    /// Устройство не успевает.
    pub strain: Strain,
    /// Доля изменилась: окна пересчитать.
    pub resized: bool,
    /// Столько блоков просим у незнакомого пира. Замер на мини-ПК 25.12.2026: 32 лучше 2 и 8.
    pub start: usize,
    /// Отдавать, не глядя, сколько отдали нам: для проверок.
    pub generous: bool,
    /// Раньше этого времени о пропавшем адресе больше не пишем.
    t_address: u64,
}

impl Wire {
    /// Адрес, назначенный для пиров, если он не «любой»: [`ts_sys::net::source`].
    pub fn ours(&self) -> Option<IpAddr> {
        self.set.listen.map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
    }

    pub fn own(&mut self, c: usize, id: u64) {
        if self.owner.len() <= c {
            self.owner.resize(c + 1, 0);
        }
        self.owner[c] = id;
    }

    pub fn hang_up(&mut self, v: Via) {
        match v {
            Via::Utp(c) => self.utp.close(c, self.now),
            Via::Tcp(s) => self.poll.del(&s),
        }
    }

    /// Назначенного для пиров адреса на машине нет, например отключился VPN. В журнал — не чаще раза в минуту.
    pub fn no_address(&mut self) {
        if let Some(ip) = self.ours().filter(|_| self.now >= self.t_address) {
            self.t_address = self.now + 60 * SEC;
            crate::log!("адреса {ip} из [network] listen на этой машине сейчас нет: пирам не звоню, пробую дальше");
        }
    }

    /// Отправить пиру накопленное.
    pub fn send(&mut self, p: &mut Peer, id: u64) {
        p.dirty = false;
        match &mut p.via {
            Via::Utp(c) => {
                self.utp.write(*c, &p.out, self.now);
                p.out.clear();
                p.behind = self.utp.backlog(*c);
                p.dead |= p.behind > BEHIND;
            }
            Via::Tcp(s) => {
                match s.write(&p.out) {
                    Ok(n) => drop(p.out.drain(..n)),
                    Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => {
                        p.dead = true;
                        p.lost |= no_road(&e);
                    }
                }
                p.dead |= p.out.len() > BEHIND;
                if !p.out.is_empty() {
                    self.poll.set(s, id, true);
                }
            }
        }
    }
}

/// Так система закрывает соединение, когда отправленное до другой стороны не доходит.
fn no_road(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable)
}

pub struct Net {
    pub w: Wire,
    udp: Udp,
    listen: Socket,
    id: [u8; 20],
    /// Порт, под которым нас видно снаружи: роутер мог дать другой. Его называем трекерам, DHT и пирам, а соседям по
    /// дому — настоящий.
    outer: u16,
    /// Какой из них уже назван открытыми раздачами и когда можно назвать следующий.
    told: u16,
    t_tell: u64,
    /// Подключений TCP из интернета, пока роутер не менялся, и когда было последнее.
    incoming: u64,
    t_incoming: u64,
    node: Answers,
    guests: Vec<Option<Guest>>,
    swarms: Vec<Option<Swarm>>,
    cmds: Receiver<Cmd>,
    list: List,
    lpd: Lpd,
    old: Vec<Old>,
    /// Раздача закрыта, а диск ещё занят ею: дописывает или стирает. Откроют снова — новая его дождётся.
    leaving: HashMap<Hash, JoinHandle<Option<Old>>>,
    /// Просмотру сейчас ничего не нужно: можно скачивать в файлы.
    idle: bool,
    /// Запас большой у всех, кто смотрит: начало следующей серии важнее дальних кусков текущей.
    early: bool,
    tokens: f64,
    /// То же по пределу скачивания в файлы.
    load_tokens: f64,
    turn: usize, // чья очередь просить первой
    t_plan: u64,
    t_slow: u64,
    t_half: u64,
    t_room: u64,
    t_stats: u64,
    t_save: u64,
    t_load: u64,
    cpu: ts_sys::Cpu,
    /// Насколько самый долгий круг сетевого потока за последнюю секунду дольше, чем он сам хотел спать.
    late: u64,
}

/// Сколько байт занимает блок в сети: предел задан для канала, а к данным добавляются заголовки пакетов
/// и сообщений, около 3,5 % и в TCP, и в uTP.
const ON_WIRE: f64 = BLOCK as f64 * 1.035;

/// Сколько блоков предел скорости даёт взять вперёд: столько он пропускает за 0,2 с.
pub fn ahead(speed: f64) -> f64 {
    (speed / ON_WIRE / 5.0).max(1.0)
}

/// Делит место: кому надо мало, тот получает всё, остальным поровну. Возвращает, сколько достаётся им.
fn level(mut room: u64, mut need: Vec<u64>) -> u64 {
    need.sort_unstable();
    let whole = room;
    for (i, n) in need.iter().enumerate() {
        let even = room / (need.len() - i) as u64;
        if *n > even {
            return even;
        }
        room -= n;
    }
    whole
}

/// Прокси из настроек. Пиры идут через него — всё, что прошло бы мимо, выключаем: uTP и DHT ходят по UDP.
pub fn behind(set: Settings) -> (Settings, Option<Arc<Proxy>>) {
    let p = set.proxy.as_ref().and_then(Proxy::new).map(Arc::new);
    let set = if p.as_ref().is_some_and(|p| p.for_peers()) {
        Settings { tcp: true, utp: false, dht: false, upnp: false, lpd: false, ..set }
    } else {
        set
    };
    (set, p)
}

/// Одна и та же работа для каждой раздачи: упавшую в ней закроет `Net::bury`, остальных это не касается.
fn each(swarms: &mut [Option<Swarm>], mut f: impl FnMut(&mut Swarm)) {
    for s in swarms.iter_mut().flatten() {
        s.careful(&mut f);
    }
}

/// Раздачи, которые ещё работают: у упавшей состояние могло остаться недоделанным, его не читаем.
fn whole(swarms: &[Option<Swarm>]) -> impl Iterator<Item = &Swarm> {
    swarms.iter().flatten().filter(|s| !s.broken)
}

/// Сеть падает снова раньше этого — причина осталась: поднимаем её не сразу, а раздач не возвращаем.
const CALM: u64 = 60 * SEC;
const PAUSE_MAX: u64 = 10 * SEC;

impl Net {
    pub fn new(set: Settings, listen: Socket, udp: Udp, cmds: Receiver<Cmd>) -> std::io::Result<Net> {
        let (set, proxy) = behind(set);
        let mut poll = Poll::new()?;
        poll.add(&listen, LISTEN, false);
        poll.add_udp(&udp, UDP);
        let mut me = *b"-qB4390-000000000000"; // так представляется и TorrServer: часть трекеров пускает только известных
        let mut r = [0; 12];
        ts_sys::random(&mut r);
        me[8..].iter_mut().zip(r).for_each(|(b, r)| *b = b'0' + r % 10);
        let (mut mem, nodes) = (Memory::default(), Shelf::default());
        mem.tune(&set.tuning);
        if let Some(p) = &set.peers_file {
            mem.load(p, &nodes);
        }
        let blocked = set.blocklist.as_deref().map(Blocked::load).unwrap_or_default();
        if set.utp && udp.room() < set.utp_buffer {
            crate::log!(
                "приёмный буфер uTP {} КБ вместо {}: на большой скорости возможны потери (net.core.rmem_max)",
                udp.room() >> 10,
                set.utp_buffer >> 10
            );
        }
        let now = now();
        let mut old = set.cache_dir.as_deref().map(disk::leftovers).unwrap_or_default();
        // Осталось, если в прошлый раз сервер упал или его выключили из розетки.
        if let Some(d) = set.cache_dir.as_ref().filter(|_| set.clear_on_stop) {
            let dir = |o: &Old| d.join(Hash(o.hash).to_string());
            erase(old.extract_if(.., |o| disk::made_here(&dir(o))).filter_map(|o| put_away(dir(&o), false, u64::MAX)).collect());
        }
        let share = set.cache_size;
        let start = set.tuning.start_queue as usize;
        let w = Wire {
            poll,
            utp: Utp::default(),
            mail: Mail::default(),
            helpers: Helpers::default(),
            nodes,
            proxy,
            cipher: Cipher::new(),
            owner: vec![],
            set,
            blocked,
            mem,
            now,
            up_room: 0.0,
            limit: 0.0,
            spare: 0.0,
            watched: false,
            share,
            strain: Strain::default(),
            resized: false,
            start,
            generous: false,
            t_address: 0,
        };
        let (guests, swarms) = (vec![], vec![]);
        let port = udp.port();
        let mut net = Net {
            w,
            udp,
            listen,
            id: me,
            outer: port,
            told: port,
            t_tell: 0,
            incoming: 0,
            t_incoming: 0,
            node: Answers::new(),
            guests,
            swarms,
            cmds,
            list: List::default(),
            lpd: Lpd::default(),
            old,
            leaving: HashMap::new(),
            idle: false,
            early: false,
            tokens: 0.0,
            load_tokens: 0.0,
            turn: 0,
            t_plan: now,
            t_slow: 0,
            t_half: 0,
            t_room: 0,
            t_stats: 0,
            t_save: now,
            t_load: 0,
            cpu: ts_sys::Cpu::default(),
            late: 0,
        };
        net.pace();
        Ok(net)
    }

    /// Сбой, у которого нет виноватой раздачи, испортить мог что угодно. Поэтому всё, кроме портов, настроек и
    /// очереди команд, создаём заново: сервер, страница и список раздач этого не замечают.
    pub fn run(mut self, tune: fn(&mut Net)) {
        let (mut last, mut pause) = (None, 0);
        while catch_unwind(AssertUnwindSafe(|| self.work())).is_err() {
            let again = last.is_some_and(|t| now() - t < CALM);
            pause = if again { (pause * 2).clamp(SEC, PAUSE_MAX) } else { 0 };
            crate::log!("ОШИБКА: сбой в потоке сети. Открытые раздачи закрыты, сеть запускаю заново; раздачи откроются по первой просьбе");
            self = self.renew(!again, pause, tune);
            last = Some(now());
        }
        self.stop();
    }

    fn renew(self, keep: bool, pause: u64, tune: fn(&mut Net)) -> Net {
        let Net { w, udp, listen, cmds, swarms, outer, incoming, t_incoming, leaving, .. } = self;
        let keep: Vec<_> = swarms.into_iter().flatten().filter_map(|s| s.abandon(keep)).collect();
        let set = w.set.clone();
        std::thread::sleep(Duration::from_micros(pause)); // раздачи уже закрыты: плееры не ждут зря
        drop(w); // вместе со старой очередью событий: порты сейчас попадут в новую
        let mut net = Net::new(set, listen, udp, cmds).expect("новая очередь событий сети");
        (net.outer, net.told, net.incoming, net.t_incoming) = (outer, outer, incoming, t_incoming);
        net.leaving = leaving; // папку, которую ещё стирают, раньше времени не открываем
        tune(&mut net);
        keep.into_iter().for_each(|(tor, sh, peers)| net.add(tor, sh, peers));
        net
    }

    /// Закрывает раздачи, которые работать дальше не могут. Просьбы к ним получат «закрыто», следующая откроет заново.
    fn bury(&mut self) {
        for i in 0..self.swarms.len() {
            let Some(s) = self.swarms[i].take_if(|s| s.failed()) else { continue };
            if !s.unfit {
                crate::log!("ОШИБКА: сбой в раздаче {}, она закрыта; остальные работают. Откроется заново по первой просьбе", s.tor.hash);
            }
            self.shut(s, self.w.set.clear_on_stop.then_some(false));
        }
    }

    fn add(&mut self, tor: Arc<Tor>, sh: Arc<Shared>, peers: Vec<SocketAddr>) {
        let it = tor.clone();
        if catch_unwind(AssertUnwindSafe(|| self.open(tor, sh, peers))).is_ok() {
            return;
        }
        crate::log!("ОШИБКА: сбой в раздаче {}, она не открыта; остальные работают", it.hash);
        // Могла успеть занять место. Освобождаем его сразу: следующая команда может открыть ту же раздачу снова.
        if let Some(s) = self.swarms.iter_mut().flatten().find(|s| Arc::ptr_eq(&s.tor, &it)) {
            s.broken = true;
            self.bury();
        }
        it.close();
    }

    /// Пока не попросят остановиться.
    fn work(&mut self) {
        let (mut events, mut big) = (vec![], vec![0u8; 256 << 10]);
        loop {
            let start = now();
            let busy = self.swarms.iter().flatten().any(|s| s.busy() || s.loading() || s.giving() || s.search.hot > start);
            let nap = if busy { 5 } else { 50 };
            self.w.poll.wait(&mut events, nap);
            let last = std::mem::replace(&mut self.w.now, now());
            // Считаем весь круг, а не один сон: под нагрузкой процессор отбирают и посреди работы.
            self.late = self.late.max((self.w.now - last).saturating_sub(nap as u64 * 1000));
            for s in self.swarms.iter_mut().flatten() {
                s.cx.now = self.w.now;
            }
            for e in &events {
                match e.id {
                    UDP => self.packets(),
                    LISTEN => self.accept(),
                    id if id >= lpd::FIRST => self.neighbours(id),
                    _ => self.tcp(*e, &mut big),
                }
            }
            while let Ok(c) = self.cmds.try_recv() {
                if !self.command(c) {
                    return;
                }
            }
            self.bury();
            #[cfg(test)]
            if self.swarms.iter().flatten().any(|s| crate::tests::fall(s.cx.port, s.cx.ih, &["сеть"]).is_some()) {
                panic!("сбой сети для проверки");
            }
            self.share_cache();
            each(&mut self.swarms, |s| s.step(&mut self.w));
            self.timers();
            each(&mut self.swarms, |s| s.serve(&mut self.w));
            self.bury();
            self.w.mail.flush(&mut self.udp);
            self.w.utp.flush(&mut self.udp, self.w.now);
            let spent = now() - start;
            if !events.is_empty() && spent < TICK {
                std::thread::sleep(Duration::from_micros(TICK - spent));
            }
        }
    }

    fn stop(mut self) {
        let (mut dirs, mut left) = (vec![], vec![]);
        for s in self.swarms.drain(..).flatten() {
            dirs.extend(s.cx.sh.dir.clone());
            left.push(s.close(&mut self.w));
        }
        left.into_iter().for_each(Left::finish);
        self.leaving.drain().for_each(|(_, t)| drop(t.join()));
        self.w.utp.flush(&mut self.udp, self.w.now);
        if let Some(p) = &self.w.set.peers_file {
            self.w.mem.finish(p, &self.w.nodes);
        }
        if self.w.set.clear_on_stop {
            // Сначала все убираем в сторону: не успеем стереть — сотрёт следующий запуск.
            let till = now() + CLEAR;
            let dirs: Vec<_> = dirs.into_iter().filter_map(|d| put_away(d, false, till)).collect();
            dirs.iter().for_each(|d| disk::erase(d, true, till));
        }
    }

    fn find(&mut self, h: Hash) -> Option<&mut Swarm> {
        self.swarms.iter_mut().flatten().find(|s| s.cx.ih == h.0 && !s.broken)
    }

    fn command(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Stop => return false,
            Cmd::Outer(p) => self.outer = p,
            Cmd::Afresh => {
                self.outer = self.udp.port();
                self.incoming = 0;
                // Новый ответ придёт через секунды, и порт в нём чаще прежний: не объявляем дважды.
                self.t_tell = self.w.now + ANSWER;
            }
            Cmd::Shut => self.incoming = 0,
            Cmd::Health(tx) => drop(tx.send(self.health())),
            Cmd::Configure(set) => {
                // Есть ли IPv6 в системе, решено при запуске.
                let was = self.w.set.clone();
                let (set, proxy) = behind(Settings { ipv6: was.ipv6, public_ipv4: was.public_ipv4, public_ipv6: was.public_ipv6, ..*set });
                self.w.set = set;
                self.w.mem.tune(&self.w.set.tuning);
                each(&mut self.swarms, |s| s.tune(&self.w.set.tuning));
                self.list.configure(&was, &self.w.set, self.w.now);
                self.lpd.again();
                if self.w.set.proxy != was.proxy {
                    let hidden = self.hidden();
                    self.w.proxy = proxy;
                    self.w.mail = Mail::default(); // пакеты, которые ещё не ушли, пошли бы по старой дороге
                    if hidden || self.hidden() {
                        (0..self.guests.len()).for_each(|i| self.dead(i as u64));
                        each(&mut self.swarms, |s| s.drop_peers());
                    }
                }
                if was.utp && !self.w.set.utp {
                    (0..self.guests.len())
                        .filter(|i| matches!(&self.guests[*i], Some(Guest { via: Via::Utp(_), .. })))
                        .collect::<Vec<_>>()
                        .into_iter()
                        .for_each(|i| self.dead(i as u64));
                    each(&mut self.swarms, |s| s.drop_utp());
                }
                if (was.encrypt, was.plain_first) != (self.w.set.encrypt, self.w.set.plain_first) {
                    each(&mut self.swarms, |s| s.demand(self.w.set.encrypt, self.w.set.plain_first));
                }
                if (&was.proxy, was.dht) != (&self.w.set.proxy, self.w.set.dht) {
                    self.search_again();
                }
                // Общие трекеры могли включить только что; уже известные раздача пропустит.
                let list = self.list.get(&self.w.set);
                each(&mut self.swarms, |s| s.search.ask(&list, Trust::List));
                self.w.resized = true;
                self.pace();
                for s in self.swarms.iter_mut().flatten() {
                    s.usual_seats(self.w.set.connections);
                    (s.cx.pex, s.cx.dht) = (self.w.set.pex, self.w.set.dht);
                }
            }
            Cmd::Peers(h, tx) => {
                let now = self.w.now;
                let _ = tx.send(self.find(h).and_then(|s| s.careful(|s| s.list_peers(now))).unwrap_or_default());
            }
            Cmd::Trackers(h, tx) => {
                let now = self.w.now;
                let _ = tx.send(self.find(h).map(|s| s.search.show(now)).unwrap_or_default());
            }
            Cmd::Test { hash, time, max } => {
                let till = self.w.now + time.as_micros() as u64;
                if let Some(s) = self.find(hash) {
                    s.careful(|s| s.test(till, max));
                }
            }
            Cmd::Keep(h, k) => drop(self.find(h).and_then(|s| s.careful(|s| s.keep(k)))),
            Cmd::Load(h, how) => drop(self.find(h).and_then(|s| s.careful(|s| s.load(how)))),
            Cmd::Recheck(h) => drop(self.find(h).and_then(|s| s.careful(|s| s.recheck()))),
            Cmd::More { hash, trackers, peers, info } => {
                let list = self.trackers(&trackers);
                let (now, repeat) = (self.w.now, self.w.set.tuning.repeat_after.as_millis() as u64);
                if let Some(s) = self.find(hash) {
                    s.careful(|s| {
                        s.dialer.add(peers);
                        s.search.ask(&list, Trust::Torrent);
                        s.search.own(&trackers);
                        if !info.is_empty() && s.cx.meta.is_some() {
                            s.described(info, repeat, now);
                        }
                    });
                }
            }
            Cmd::Add { tor, sh, peers } => self.add(tor, sh, peers),
            Cmd::Close { hash, erase: wipe } => {
                let wipe = if wipe { Some(true) } else { self.w.set.clear_on_stop.then_some(false) };
                if let Some(i) = self.swarms.iter().position(|s| s.as_ref().is_some_and(|s| s.cx.ih == hash.0))
                    && let Some(s) = self.swarms[i].take()
                {
                    self.shut(s, wipe);
                } else if wipe.is_some()
                    && let Some(i) = self.old.iter().position(|o| o.hash == hash.0)
                    && let Some(d) = self.w.set.cache_dir.as_ref().map(|d| d.join(hash.to_string()))
                {
                    self.old.swap_remove(i);
                    self.aside(hash, None, Some(d), wipe);
                }
            }
        }
        true
    }

    fn shut(&mut self, s: Swarm, wipe: Option<bool>) {
        let (dir, hash, (size, used)) = (s.cx.sh.dir.clone(), s.tor.hash, s.weight(crate::rules::unix()));
        let left = s.close(&mut self.w);
        if dir.is_some() && wipe.is_none() {
            self.old.push(Old { hash: hash.0, size, used });
        }
        self.aside(hash, Some(left), dir, wipe);
    }

    /// Дождаться диска закрытой раздачи и стереть её папку (`true` — всю, `false` — только скачанное нами). В стороне:
    /// уснувший диск отвечает секундами, а остальные раздачи в это время смотрят. Ответ — что в папке осталось.
    fn aside(&mut self, hash: Hash, left: Option<Left>, dir: Option<std::path::PathBuf>, wipe: Option<bool>) {
        let before = self.leaving.remove(&hash);
        let work = move || {
            if let Some(t) = before {
                let _ = t.join();
            }
            if let Some(l) = left {
                l.finish();
            }
            let dir = dir?;
            if let Some(all) = wipe {
                clear(dir.clone(), all);
            }
            // Стирали всё, а что-то осталось — не стёрлось: пробовать снова и снова незачем.
            if wipe == Some(true) { None } else { disk::leftover(&dir, hash.0) }
        };
        // Поток не запустился — работа остаётся у нас: лучше подождать, чем не стереть.
        let work = Arc::new(Mutex::new(Some(work)));
        let same = work.clone();
        let run = move || {
            let f = lock(&same).take();
            f.and_then(|f| f())
        };
        match std::thread::Builder::new().name("leave".into()).stack_size(256 << 10).spawn(run) {
            Ok(t) => drop(self.leaving.insert(hash, t)),
            Err(_) => {
                let f = lock(&work).take();
                let rest = f.and_then(|f| f());
                self.settle(hash, rest);
            }
        }
    }

    /// Диск закрытой раздачи закончил: теперь её вес известен точно.
    fn settle(&mut self, hash: Hash, rest: Option<Old>) {
        self.old.retain(|o| o.hash != hash.0);
        self.old.extend(rest);
    }

    fn trackers(&self, own: &[String]) -> Vec<String> {
        let more = &self.w.set.default_trackers;
        match self.w.set.trackers {
            Trackers::Own => own.to_vec(),
            Trackers::Add => [own, more].concat(),
            Trackers::Remove => vec![],
            Trackers::Replace => more.clone(),
        }
    }

    /// Пиры идут через прокси: напрямую ни с кем не говорим.
    fn hidden(&self) -> bool {
        self.w.proxy.as_ref().is_some_and(|p| p.for_peers())
    }

    /// Кем мы представляемся в этой раздаче.
    fn me(&self, ih: [u8; 20]) -> Me {
        let set = &self.w.set;
        let public = crate::find::public(set);
        let net = Outside { own_port: set.own_port, v6: set.ipv6 };
        let road = Road {
            proxy: self.w.proxy.clone(),
            blocked: self.w.blocked.clone(),
            public: public.clone(),
            ours: self.w.ours(),
            ..Road::default()
        };
        // За прокси свой адрес не называем: ради этого его и ставят.
        let public = if self.hidden() { vec![] } else { public };
        Me { ih, id: self.id, port: self.outer, port6: self.udp.port(), node: self.node.id, net, road, public, nodes: self.w.nodes.clone() }
    }

    fn open(&mut self, tor: Arc<Tor>, sh: Arc<Shared>, peers: Vec<SocketAddr>) {
        let size = self.old.extract_if(.., |o| o.hash == tor.hash.0).map(|o| o.size).sum();
        let before = Before { thread: self.leaving.remove(&tor.hash).map(crate::swarm::after), size };
        let slot = self.swarms.iter().position(|s| s.is_none()).unwrap_or(self.swarms.len());
        if slot == self.swarms.len() {
            self.swarms.push(None);
        }
        let me = self.me(tor.hash.0);
        let list = self.trackers(&lock(&tor.trackers));
        let mut s = Swarm::new(tor, sh, slot, me, peers, before, &self.w);
        s.search.ask(&list, Trust::Torrent);
        s.search.own(&lock(&s.tor.trackers));
        s.search.ask(&self.list.get(&self.w.set), Trust::List);
        if !s.cx.sh.private {
            s.dialer.add_from(Origin::Lpd, self.lpd.known(&s.cx.ih, self.w.now));
        }
        self.swarms[slot] = Some(s);
        self.lpd.hurry(self.w.now);
        self.pace(); // правила скорости действуют с первого запроса
        #[cfg(test)]
        if self.swarms[slot].as_ref().is_some_and(|s| crate::tests::fall(s.cx.port, s.cx.ih, &["открытие"]).is_some()) {
            panic!("сбой при открытии для проверки");
        }
    }

    /// Искать и объявлять себя заново: сменились дорога или порт снаружи.
    fn search_again(&mut self) {
        self.told = self.outer;
        for i in 0..self.swarms.len() {
            let Some((ih, tor)) = self.swarms[i].as_ref().map(|s| (s.cx.ih, s.tor.clone())) else { continue };
            let me = self.me(ih);
            let (public, port) = (me.public.clone(), me.port);
            let mut search = Search::new(me, self.w.helpers.clone(), self.w.set.dht);
            search.ask(&self.trackers(&lock(&tor.trackers)), Trust::Torrent);
            search.own(&lock(&tor.trackers));
            search.ask(&self.list.get(&self.w.set), Trust::List);
            if let Some(s) = &mut self.swarms[i] {
                search.private = s.search.private;
                (s.search, s.cx.public, s.cx.port) = (search, public, port);
            }
        }
    }

    /// То, что о связи с миром знает сетевой поток.
    fn health(&self) -> Health {
        let mut seen: HashMap<&str, Option<bool>> = HashMap::new();
        for (url, r) in whole(&self.swarms).flat_map(|s| s.search.health()) {
            // У одного трекера адресов бывает два, а раздач много: ответил хоть раз — отвечает, ещё ждём — не молчит.
            let was = seen.entry(url).or_insert(r);
            *was = if [*was, r].contains(&Some(true)) { Some(true) } else { was.and(r) };
        }
        let count = |want| seen.values().filter(|r| **r == want).count();
        let live: u64 = whole(&self.swarms).map(|s| s.held()).sum();
        Health {
            port: self.udp.port(),
            outer: self.outer,
            router: Router::Off,
            incoming: self.incoming,
            quiet: self.w.now.saturating_sub(self.t_incoming) / SEC,
            dht: self.w.set.dht,
            nodes: lock(&self.w.nodes).answered.into_iter().flatten().max(),
            searching: self.w.set.dht && whole(&self.swarms).any(|s| s.search.searching()),
            trackers: [Some(true), Some(false), None].map(count),
            cache_dir: self.w.set.cache_dir.clone(),
            cache_size: self.w.set.cache_size,
            cached: live + self.old.iter().map(|o| o.size).sum::<u64>(),
        }
    }

    /// Соседи по домашней сети назвали свои раздачи.
    fn neighbours(&mut self, id: u64) {
        for (from, hashes) in self.lpd.hear(id, self.w.now) {
            each(&mut self.swarms, |s| {
                if hashes.contains(&s.cx.ih) && !s.cx.sh.private {
                    s.dialer.add_from(Origin::Lpd, [from]);
                }
            });
        }
    }

    /// Не больше 16 пачек за раз: поток чужих пакетов не должен остановить всё остальное.
    fn packets(&mut self) {
        for _ in 0..16 {
            let got = self.udp.recv();
            for i in 0..got {
                let (from, p) = self.udp.packet(i);
                if from.is_ipv6() && !self.w.set.ipv6 || self.w.blocked.has(from.ip()) {
                    continue;
                }
                // На этот же порт отвечают трекеры и узлы DHT; пакет uTP так не начинается.
                if matches!(p.first(), Some(0 | b'd')) {
                    let w = &mut self.w;
                    let hear = |s: &mut Swarm| s.careful(|s| s.search.input(from, p, &mut w.mail, w.now)).unwrap_or(false);
                    let ours = self.swarms.iter_mut().flatten().any(hear);
                    if !ours && w.set.dht {
                        let known = whole(&self.swarms).flat_map(|s| s.search.nodes());
                        if let Some(m) = self.node.reply(from, p, known, w.now) {
                            w.mail.put(from, &m);
                        }
                    }
                    continue;
                }
                if !self.w.set.utp {
                    continue;
                }
                let room = self.w.utp.knocks(&from, p) // место нужно только новому
                    && !self.swarms.is_empty()
                    && guest_room(&mut self.w, &mut self.guests, &mut self.swarms, true);
                match self.w.utp.input(from, p, self.w.now, room) {
                    Act::None => {}
                    Act::New(c) => {
                        let g = Guest::new(Via::Utp(c), from, self.w.now);
                        let i = seat(&mut self.guests, g);
                        self.w.own(c, i as u64);
                    }
                    Act::Open(c) => {
                        if let (Some(s), i) = untag(self.w.owner[c])
                            && let Some(s) = self.swarms[s].as_mut()
                        {
                            s.careful(|s| s.connected(i));
                        }
                    }
                    Act::Data(c, at) => {
                        let id = self.w.owner[c];
                        if at < p.len() {
                            deliver(&mut self.w, &mut self.guests, &mut self.swarms, id, &mut p[at..]);
                        }
                        for mut v in std::mem::take(&mut self.w.utp.ready) {
                            let id = self.w.owner[c];
                            deliver(&mut self.w, &mut self.guests, &mut self.swarms, id, &mut v);
                        }
                    }
                    Act::Close(c) => self.dead(self.w.owner[c]),
                }
            }
            if got < BATCH {
                return;
            }
        }
    }

    fn accept(&mut self) {
        for _ in 0..16 {
            let Some((s, from)) = accept(&self.listen) else { return };
            // По IPv6 роутер портов не подменяет, а пакеты uTP могли прийти в ответ на наши: они ничего не доказывают.
            let far = ts_sys::net::plain(from).ip();
            if far.is_ipv4() && !crate::find::home(far) {
                (self.incoming, self.t_incoming) = (self.incoming + 1, now());
            }
            if !self.w.set.tcp
                || self.hidden()
                || from.is_ipv6() && !self.w.set.ipv6
                || self.w.blocked.has(from.ip())
                || self.swarms.is_empty()
                || !guest_room(&mut self.w, &mut self.guests, &mut self.swarms, false)
            {
                continue;
            }
            let i = seat(&mut self.guests, Guest::new(Via::Tcp(s), from, self.w.now));
            if let Some(Guest { via: Via::Tcp(s), .. }) = &self.guests[i] {
                self.w.poll.add(s, i as u64, false);
            }
        }
    }

    fn dead(&mut self, id: u64) {
        dead(&mut self.w, &mut self.guests, &mut self.swarms, id);
    }

    fn tcp(&mut self, e: Event, big: &mut [u8]) {
        let (slot, i) = untag(e.id);
        let n = match slot {
            None => match self.guests.get_mut(i).and_then(|g| g.as_mut()) {
                Some(Guest { via: Via::Tcp(s), .. }) => s.read(big),
                _ => return,
            },
            Some(k) => {
                let Some(s) = self.swarms.get_mut(k).and_then(|s| s.as_mut()) else { return };
                let Some(p) = s.peers.get_mut(i).and_then(|p| p.as_mut()).filter(|p| !p.dead) else { return };
                let Via::Tcp(c) = &mut p.via else { return };
                if matches!(p.stage, Stage::Connecting) {
                    let ok = e.write && matches!(c.take_error(), Ok(None));
                    if !ok {
                        p.dead = true;
                        return;
                    }
                    self.w.poll.set(c, e.id, false);
                    s.careful(|s| s.connected(i));
                    return;
                }
                if e.write {
                    p.dirty = true;
                    self.w.poll.set(c, e.id, false);
                }
                if !e.read {
                    return;
                }
                let n = c.read(big);
                p.lost |= n.as_ref().is_err_and(no_road);
                n
            }
        };
        match n {
            Ok(n) if n > 0 => deliver(&mut self.w, &mut self.guests, &mut self.swarms, e.id, &mut big[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::Interrupted => {}
            _ => self.dead(e.id),
        }
    }

    /// Предел приёма: по правилам — сумма того, что нужно каждой раздаче, но не выше настройки.
    fn pace(&mut self) {
        let top = if self.w.set.down_limit == 0 { f64::INFINITY } else { self.w.set.down_limit as f64 };
        let Some(c) = &self.w.set.pace else {
            let (free, now) = (pace::free(), self.w.now);
            each(&mut self.swarms, |s| s.no_pace(&free, now));
            self.ease();
            self.load_freely();
            self.w.limit = top;
            return;
        };
        let now = self.w.now;
        // Никто не смотрит — раздача может только открываться.
        each(&mut self.swarms, |s| s.speed = s.pace(c, now).unwrap_or_else(|| pace::first(c)));
        self.ease();
        self.load_freely();
        self.w.limit = top;
    }

    /// Правила скорости — для просмотра. У скачивания предел только общий.
    fn load_freely(&mut self) {
        each(&mut self.swarms, |s| {
            if s.filling && s.loading() {
                s.speed = f64::INFINITY
            }
        });
    }

    /// Устройство не успевает: скорость не выше нескольких битрейтов.
    fn ease(&mut self) {
        if let Some(k) = self.w.strain.speed() {
            each(&mut self.swarms, |s| s.ease(k));
        }
    }

    /// Раз в секунду: успевает ли устройство.
    fn check_load(&mut self) {
        let (load, late) = (self.cpu.busy(), std::mem::take(&mut self.late));
        // Плеер переоткрывает соединение при перемотке: это ещё не конец просмотра.
        if !whole(&self.swarms).any(|s| s.showing()) {
            if self.w.strain.on() {
                crate::log!("просмотр окончен: скорость снова без предела");
            }
            self.w.strain = Strain::default();
            return;
        }
        let stocked = whole(&self.swarms).filter(|s| s.showing()).all(|s| s.stocked());
        if self.w.strain.check(load, late, stocked, self.w.now) {
            let load = load.map_or("неизвестно на сколько".into(), |v| format!("на {:.0} %", v * 100.0));
            let speed = self.w.strain.speed().map_or("без предела".into(), |k| format!("не выше {k} битрейта"));
            crate::log!("процессор занят {load}, опоздание {} мс: скорость {speed}", late / 1000);
        }
    }

    /// Кэш один на всех, кто смотрит и предзагружает.
    fn share_cache(&mut self) {
        let mut need = vec![];
        each(&mut self.swarms, |s| s.see_places(&mut need));
        self.w.watched = whole(&self.swarms).any(|s| s.has_players());
        // Начинаем при полном запасе, а останавливаемся, когда его осталась половина: иначе метались бы на границе.
        let enough = if self.idle { STOCK / 2.0 } else { STOCK };
        self.idle = !self.w.strain.on() && whole(&self.swarms).all(|s| s.content(enough));
        // Кэш бывает больше серии, а интернет — чуть быстрее фильма: иначе следующая ждала бы конца текущей.
        let much = if self.early { STOCK } else { 2.0 * STOCK };
        self.early = self.idle && whole(&self.swarms).all(|s| s.rich(much));
        each(&mut self.swarms, |s| {
            s.allow_loading(self.idle);
            s.cx.pick.early = self.early;
        });
        // Место под начало следующей серии — из доли того, кто смотрит, и малой её части.
        let base = level(self.w.set.cache_size, need.clone());
        each(&mut self.swarms, |s| need.extend(s.see_next(base, self.w.set.next_episode)));
        let share = level(self.w.set.cache_size, need);
        each(&mut self.swarms, |s| s.cut_preloads(share));
        self.w.resized |= share != self.w.share;
        self.w.share = share;
    }

    fn timers(&mut self) {
        let now = self.w.now;
        self.w.resized = false;
        if self.list.step(&self.w.set, &self.w.proxy, &self.w.helpers, now) {
            let list = self.list.get(&self.w.set);
            each(&mut self.swarms, |s| s.search.ask(&list, Trust::List));
        }
        // Шлюз, который меняет порт без конца, не должен заставить нас без конца спрашивать трекеры.
        if self.outer != self.told && now >= self.t_tell {
            self.t_tell = now + TELL;
            self.search_again();
        }
        if now - self.t_load >= SEC {
            self.t_load = now;
            self.check_load();
        }
        if now - self.t_stats >= 250_000 {
            self.t_stats = now;
            each(&mut self.swarms, |s| s.stats(&self.w));
            self.pace();
        }
        if now - self.t_half >= 500_000 {
            self.t_half = now;
            each(&mut self.swarms, |s| s.half(&self.w));
        }
        // Память кончается быстрее диска: лишнего в ней не должно набраться и за десятую секунды.
        if now - self.t_room >= if self.w.set.cache_dir.is_some() { 500_000 } else { 50_000 } {
            self.t_room = now;
            self.make_room();
        }
        if now - self.t_plan >= 5_000 {
            let dt = (now - self.t_plan).min(SEC) as f64 / 1e6;
            self.t_plan = now;
            let up = if self.w.set.up_limit == 0 { NO_LIMIT } else { self.w.set.up_limit as f64 };
            let down = self.w.limit.min(NO_LIMIT);
            // Впрок копим за 0,2 с. Возврат за снятые запросы — сверх того, до секунды: они уже были оплачены.
            let more = |have: f64, back: f64, speed: f64| {
                let cap = ahead(speed);
                ((have + dt * speed / ON_WIRE).min(cap.max(have)) + back).clamp(-cap, 5.0 * cap)
            };
            let mut back = 0.0;
            for s in self.swarms.iter_mut().flatten() {
                let own = std::mem::take(&mut s.cx.refund) as f64;
                s.tokens = more(s.tokens, own, s.speed.min(NO_LIMIT));
                back += own;
            }
            self.tokens = more(self.tokens, back, down);
            let load = self.w.set.load_limit;
            self.load_tokens = if load == 0 { NO_LIMIT } else { more(self.load_tokens, 0.0, load as f64) };
            let again = std::mem::take(&mut self.w.utp.resent) as f64;
            self.w.up_room = (self.w.up_room + dt * up - again).min((up / 5.0).max(1.0));
            self.w.utp.frugal = self.w.up_room <= 0.0;
            // Сначала те, кого смотрят, потом предзагрузка; среди равных каждый раз начинаем со следующей.
            self.turn = self.turn.wrapping_add(1);
            let n = self.swarms.len();
            for players in [true, false] {
                for k in 0..n {
                    let Some(s) = self.swarms[(self.turn + k) % n].as_mut().filter(|s| s.has_players() == players) else { continue };
                    // Проверка скорости идёт мимо общего предела.
                    let own = if s.testing() { NO_LIMIT } else { s.tokens.min(self.tokens) };
                    let mut left = own;
                    s.cx.pick.far_left = self.load_tokens.max(0.0) as usize;
                    let had = s.cx.pick.far_left;
                    s.careful(|s| s.request(&mut left, &self.w));
                    self.load_tokens -= (had - s.cx.pick.far_left) as f64;
                    if !s.testing() {
                        s.tokens -= own - left;
                        self.tokens -= own - left;
                    }
                }
            }
            self.w.spare = self.tokens;
        }
        if now - self.t_slow >= 100_000 {
            self.t_slow = now;
            if self.swarms.iter_mut().flatten().any(|s| std::mem::take(&mut s.fresh)) {
                self.lpd.hurry(now);
            }
            let swarms = &self.swarms;
            let hashes = || whole(swarms).filter(|s| s.open_to_all()).map(|s| s.tor.hash.to_string()).collect();
            self.lpd.step(&self.w.set, &mut self.w.poll, self.udp.port(), hashes, now);
            for c in self.w.utp.timers(now) {
                self.dead(self.w.owner[c]);
            }
            let handshake = self.w.set.tuning.handshake_timeout.as_micros() as u64;
            for i in 0..self.guests.len() {
                if self.guests[i].as_ref().is_some_and(|g| now - g.born > handshake) {
                    self.dead(i as u64);
                }
            }
            for (hash, t) in self.leaving.extract_if(|_, t| t.is_finished()).collect::<Vec<_>>() {
                self.settle(hash, t.join().unwrap_or_default());
            }
            each(&mut self.swarms, |s| s.slow(&mut self.w));
            if now - self.t_save >= 60 * SEC || lock(&self.w.nodes).hurry() {
                self.t_save = now;
                if let Some(p) = &self.w.set.peers_file {
                    self.w.mem.save(p, &self.w.nodes);
                }
            }
        }
    }

    /// Кэш на диске — один на все раздачи, вместе с закрытыми. Лишнее стираем: сначала давно
    /// закрытые, потом те, что никто не смотрит.
    fn make_room(&mut self) {
        let held: u64 = whole(&self.swarms).map(|s| s.held()).sum();
        let total = held + self.old.iter().map(|o| o.size).sum::<u64>();
        let tight = self.swarms.iter().flatten().any(|s| self.w.now < s.squeeze);
        let cap = if tight { self.w.set.cache_size.min(total / 10 * 9) } else { self.w.set.cache_size };
        // Что лежит в раздаче, пока её читает диск, неизвестно: вытеснять в ней нечего, а соседи за неё не платят.
        let unread: u64 = whole(&self.swarms).filter(|s| s.reading).map(|s| s.held()).sum();
        let mut over = total.saturating_sub(cap).saturating_sub(unread);
        while over > 0
            && let Some(i) = (0..self.old.len()).min_by_key(|&i| self.old[i].used)
        {
            let o = self.old.swap_remove(i);
            over = over.saturating_sub(o.size);
            if let Some(d) = self.w.set.cache_dir.as_ref().map(|d| d.join(Hash(o.hash).to_string())) {
                self.aside(Hash(o.hash), None, Some(d), Some(true));
            }
        }
        for watched in [false, true] {
            for s in self.swarms.iter_mut().flatten().filter(|s| s.busy() == watched) {
                if over > 0 {
                    over = over.saturating_sub(s.careful(|s| s.evict(over, &self.w)).unwrap_or(0));
                }
            }
        }
        if tight {
            self.swarms.iter_mut().flatten().for_each(|s| s.squeeze = 0); // не помогло — диск скажет снова
        }
    }
}

/// Новый порт снаружи объявляем открытым раздачам не чаще.
const TELL: u64 = 300 * SEC;
/// Столько ждём роутер после смены настроек.
const ANSWER: u64 = 20 * SEC;

/// При остановке стираем кэш не дольше: система ждёт выхода программы.
const CLEAR: u64 = 5 * SEC;

/// Стирает папку раздачи: `all` — вместе с кусками прежнего TorrServer, иначе только скачанное нами.
fn clear(dir: std::path::PathBuf, all: bool) {
    erase(put_away(dir, all, u64::MAX).into_iter().collect());
}

/// Освобождает имя папки: эту же раздачу могут тут же открыть снова. Возвращает папку, которую осталось стереть.
/// Не переименовать — в ней чужое, а в Windows ещё и открытый плеером файл — стираем на месте и сразу.
fn put_away(dir: std::path::PathBuf, all: bool, till: u64) -> Option<std::path::PathBuf> {
    let mut r = [0; 4];
    ts_sys::random(&mut r);
    let to = dir.with_extension(format!("{}.del", u32::from_be_bytes(r)));
    let whole = if all { disk::only_ours(&dir) } else { disk::made_here(&dir) };
    if whole && std::fs::rename(&dir, &to).is_ok() {
        return Some(to);
    }
    disk::erase(&dir, all, till);
    None
}

fn seat<T>(v: &mut Vec<Option<T>>, x: T) -> usize {
    let i = v.iter().position(|g| g.is_none()).unwrap_or(v.len());
    if i == v.len() {
        v.push(None);
    }
    v[i] = Some(x);
    i
}

/// Есть ли место для гостя; если нет, уходит тот, кто пришёл раньше всех и так и не назвал раздачу.
fn guest_room(w: &mut Wire, guests: &mut [Option<Guest>], swarms: &mut [Option<Swarm>], utp: bool) -> bool {
    let same = guests.iter().enumerate().filter_map(|(i, g)| g.as_ref().map(|g| (g.born, i, &g.via)));
    let same: Vec<(u64, usize)> = same.filter(|g| matches!(g.2, Via::Utp(_)) == utp).map(|g| (g.0, g.1)).collect();
    if same.len() < GUESTS {
        return true;
    }
    let Some(&(_, i)) = same.iter().min().filter(|g| w.now - g.0 > GUEST_QUIET) else { return false };
    dead(w, guests, swarms, i as u64);
    true
}

fn dead(w: &mut Wire, guests: &mut [Option<Guest>], swarms: &mut [Option<Swarm>], id: u64) {
    match untag(id) {
        (None, i) => {
            if let Some(g) = guests.get_mut(i).and_then(|g| g.take()) {
                w.hang_up(g.via);
            }
        }
        (Some(s), i) => {
            if let Some(p) = swarms.get_mut(s).and_then(|s| s.as_mut()).and_then(|s| s.peers.get_mut(i)).and_then(|p| p.as_mut()) {
                p.dead = true;
            }
        }
    }
}

/// Данные соединения — его хозяину. Гость, назвавший раздачу, становится её пиром.
fn deliver(w: &mut Wire, guests: &mut [Option<Guest>], swarms: &mut [Option<Swarm>], id: u64, d: &mut [u8]) {
    let (slot, i) = untag(id);
    if let Some(s) = slot {
        if let Some(s) = swarms[s].as_mut() {
            s.careful(|s| {
                if let Some(p) = s.peers[i].as_mut() {
                    p.feed(d, &mut s.cx);
                }
            });
        }
        return;
    }
    let Some(g) = guests.get_mut(i).and_then(|g| g.as_mut()) else { return };
    let all: Vec<[u8; 20]> = whole(swarms).map(|s| s.cx.ih).collect();
    let want = match (w.set.encrypt, w.set.encrypt_incoming) {
        (true, _) => Want::Only,
        (_, true) => Want::Cipher,
        _ => Want::Plain,
    };
    match g.feed(d, &all, want) {
        Greet::Bad => dead(w, guests, swarms, id),
        Greet::More => {
            let ok = match &mut g.via {
                Via::Utp(c) => {
                    w.utp.write(*c, &g.out, w.now);
                    true
                }
                // Ответ короче килобайта: в новое соединение он уходит целиком.
                Via::Tcp(s) => g.out.is_empty() || s.write(&g.out).is_ok_and(|n| n == g.out.len()),
            };
            g.out.clear();
            if !ok {
                dead(w, guests, swarms, id);
            }
        }
        Greet::Ready(ih, data) => {
            let Some(k) = swarms.iter().position(|s| s.as_ref().is_some_and(|s| s.cx.ih == ih && !s.broken && s.room())) else {
                return dead(w, guests, swarms, id);
            };
            let (Some(g), Some(s)) = (guests[i].take(), swarms[k].as_mut()) else { return };
            s.careful(|s| {
                let n = s.place(Peer::guest(g, s.words()));
                let Some(p) = s.peers[n].as_mut() else { return };
                match &p.via {
                    Via::Tcp(c) => w.poll.set(c, tag(k, n), false),
                    Via::Utp(c) => w.own(*c, tag(k, n)),
                }
                p.hello(&data, &mut s.cx);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    /// Куски по 16, досталось место на один: у начала файла оставляем первый, у конца — последний.
    #[test]
    fn a_cut_preload_keeps_the_edge_of_the_file() {
        use crate::disk::Place;
        let part = |tail, cut| {
            let p = Place { tail, ..crate::api::place(100, 130, false, true) };
            p.cut.store(cut, std::sync::atomic::Ordering::Relaxed);
            p.part(16)
        };
        assert_eq!((part(false, u64::MAX), part(true, u64::MAX)), ((6, 9), (6, 9)));
        assert_eq!((part(false, 20), part(true, 20)), ((6, 7), (8, 9)));
        let (a, b) = (part(false, 15), part(true, 15));
        assert!(a.0 == a.1 && b.0 == b.1);
    }

    #[test]
    fn small_needs_first_then_even() {
        let level = |need: &[u64]| super::level(100, need.to_vec());
        assert_eq!((level(&[]), level(&[70]), level(&[500])), (100, 100, 100));
        assert_eq!((level(&[500, 10]), level(&[500, 10, 500]), level(&[60, 60])), (90, 45, 50));
    }
}
