//! Поиск пиров раздачи: трекеры и DHT. Своих потоков и портов у него нет: пакеты идут через порт пиров в
//! сетевом потоке, а то, что умеет только ждать (имена и HTTP), делают временные потоки [`Helpers`].
use crate::disk::lock;
use crate::find::{self, ANSWER, Me, Miss, Reply, Trust, packed};
use crate::rules::SEC;
use crate::torrent::{get, list, text};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr as Addr};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ts_contract::Origin;
use ts_sys::net::Udp;

/// Больше трекеров у раздачи не спрашиваем.
const TRACKERS: usize = 60;
/// Столько временных потоков самое большее, на весь сервер: для имён и для HTTP. Очереди разные: мёртвый
/// HTTP-трекер держит поток до 30 с, и имена остальных ждали бы за ним.
const HELPERS: [usize; 2] = [16, 32];
/// Временный поток не вернулся с ответом: считаем, что его не будет.
const LOST: u64 = 300 * SEC;
/// Сколько ждём ответа на первый запрос UDP и на повтор.
const PATIENCE: [u64; 2] = [4 * SEC, 8 * SEC];
const ROUND: u64 = SEC / 5;
const ROUNDS: u32 = 60;
/// Узел DHT промолчал столько кругов — уже не ответит.
const LATE: u32 = 5;
/// Стольким ближайшим узлам объявляем себя.
const TOLD: usize = 8;
const ROUTERS: [&str; 4] =
    ["router.bittorrent.com:6881", "dht.transmissionbt.com:6881", "router.utorrent.com:6881", "dht.libtorrent.org:25401"];

/// Трекер раздачи ответил, а пиров мало: приходим снова через столько, как TorrServer, и столько раз подряд. Дальше —
/// реже: за пять минут порция адресов у трекера уже сменилась, а владельца за частые запросы могут ограничить.
const EARLY: u64 = 60;
const EARLY_TIMES: u32 = 5;
const LATER: u64 = 300;
/// Не дозвались трекера раздачи: повтор через столько, каждый следующий втрое позже (5, 15, 45, 135 с…).
const RETRY: u64 = 5;
/// Запросы раньше срока, вместе от всех раздач сервера, идут не чаще: сколько бы фильмов ни открыли, трекеру это не заметно.
const SPARE: u64 = 10 * SEC;
/// Дольше `min interval` не бывает: число из сети.
const DAY: u64 = 86_400;
/// Стольким пирам от трекера за один поиск предложим стать входом в DHT.
const DOORS: usize = 100;

type Job = Box<dyn FnOnce() + Send>;
/// Очередь дел и сколько потоков её разбирают.
type Line = (VecDeque<Job>, usize);

/// Временные потоки: есть дела — есть потоки, дел нет — нет и потоков.
#[derive(Clone, Default)]
pub struct Helpers(Arc<[Mutex<Line>; 2]>);

impl Helpers {
    /// `slow` — это запрос HTTP, а не имя.
    pub fn run(&self, slow: bool, job: Job) {
        let i = slow as usize;
        let mut g = lock(&self.0[i]);
        g.0.push_back(job);
        if g.1 < HELPERS[i] {
            let me = self.clone();
            g.1 += find::spawn("find", move || me.work(i)) as usize;
        }
    }

    fn work(&self, i: usize) {
        loop {
            let job = {
                let mut g = lock(&self.0[i]);
                let Some(job) = g.0.pop_front() else {
                    g.1 -= 1;
                    return;
                };
                job
            };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        }
    }
}

/// Пакеты на отправку: уходят одной пачкой в конце круга.
#[derive(Default)]
pub struct Mail {
    buf: Vec<u8>,
    list: Vec<(usize, usize, Addr)>,
}

impl Mail {
    pub fn put(&mut self, to: Addr, m: &[u8]) {
        let at = self.buf.len();
        self.buf.extend_from_slice(m);
        self.list.push((at, self.buf.len(), to));
    }

    pub fn flush(&mut self, udp: &mut Udp) {
        if !self.list.is_empty() {
            udp.send(&self.buf, &self.list);
            self.buf.clear();
            self.list.clear();
        }
    }
}

/// Что принёс временный поток.
enum News {
    Host(usize, Option<Addr>),
    Peers(usize, Result<Reply, Miss>),
    Router(bool, Addr),
}

enum Stage {
    Rest,
    /// Ждём временный поток.
    Away,
    /// Поздоровались с трекером UDP: адрес и номер запроса.
    Hello(Addr, [u8; 4]),
    /// Спросили его о пирах; дальше номер, который он нам дал.
    Asked(Addr, [u8; 4], [u8; 8]),
}

struct Tracker {
    url: String,
    trust: Trust,
    v6: bool,
    stage: Stage,
    /// Когда заняться им снова: спросить, повторить или перестать ждать.
    at: u64,
    again: bool,
    fails: u32,
    /// Раньше срока, если пиров мало: когда можно и сколько раз уже приходили.
    early: u64,
    hurried: u32,
    /// В последний раз ответил отказом: он на связи.
    refused: bool,
    /// Хоть раз ответил: о начале закачки он знает.
    told: bool,
    /// Назван самой раздачей, а не взят из общих списков.
    own: bool,
}

impl Tracker {
    fn go(&mut self, stage: Stage, me: &Me, key: &[u8; 4], mail: &mut Mail, now: u64) {
        (self.stage, self.again, self.at) = (stage, false, now + PATIENCE[0]);
        self.send(me, key, mail);
    }

    fn send(&self, me: &Me, key: &[u8; 4], mail: &mut Mail) {
        match &self.stage {
            Stage::Hello(to, tx) => mail.put(*to, &[&0x41727101980u64.to_be_bytes()[..], &[0; 4], tx].concat()),
            Stage::Asked(to, tx, conn) => {
                let mut m = [&conn[..], &[0, 0, 0, 1], tx, &me.ih, &me.id].concat();
                m.extend([0u64, 1, 0].iter().flat_map(|n| n.to_be_bytes())); // скачано, осталось, отдано
                m.extend([0, 0, 0, 2]); // started
                let ours = me.public.iter().find_map(|ip| if let IpAddr::V4(ip) = ip { Some(ip.octets()) } else { None });
                m.extend(ours.filter(|_| !self.v6).unwrap_or_default()); // нули — адрес по отправителю
                m.extend(key);
                // Адрес IPv6 втрое длиннее: 200 не поместились бы в наш приёмный пакет.
                m.extend(if self.v6 { 100u32 } else { 200 }.to_be_bytes());
                m.extend(if self.v6 { me.port6 } else { me.port }.to_be_bytes());
                mail.put(*to, &m);
            }
            Stage::Rest | Stage::Away => {}
        }
    }

    /// Раньше срока ходим только к трекерам самой раздачи по HTTP: у UDP срок обязателен (BEP 15), а общие почти все молчат.
    fn ours(&self) -> bool {
        self.own && !self.url.starts_with("udp://")
    }

    /// Ответ по HTTP.
    fn answered(&mut self, r: &Result<Reply, Miss>, now: u64) {
        self.rest(r.as_ref().ok().map(|r| r.every), now);
        self.told |= r.is_ok();
        self.refused = matches!(r, Err(Miss::Refused(_)));
        let soon = match r {
            Ok(r) if self.ours() => {
                let pause = if self.hurried < EARLY_TIMES { EARLY } else { LATER };
                Some(pause.max(r.least.unwrap_or(0).min(DAY)))
            }
            // У многих имён адреса IPv6 нет вовсе; для IPv4 это бывает и сбоем DNS.
            Err(Miss::Lost(find::Fail::Name)) if self.v6 => None,
            Err(Miss::Lost(_) | Miss::Down(_)) if self.ours() => Some(RETRY * 3u64.pow(self.fails.clamp(1, 7) - 1)),
            _ => None,
        };
        self.early = soon.map_or(self.at, |s| self.at.min(now + s * SEC));
    }

    /// Пора ли заняться им; `hungry` — пиров мало, а их ждут.
    fn due(&self, hungry: bool, now: u64) -> bool {
        now >= self.at || hungry && matches!(self.stage, Stage::Rest) && now >= self.early
    }

    /// `every` — через сколько секунд трекер просил прийти снова; `None` — не ответил.
    fn rest(&mut self, every: Option<u64>, now: u64) {
        self.fails = if every.is_some() { 0 } else { self.fails + 1 };
        self.refused = false;
        let wait = every.map_or((30 << self.fails.min(6)).min(1800), |s| s.clamp(60, 1800));
        (self.stage, self.at) = (Stage::Rest, now + wait * SEC);
        self.early = self.at;
    }
}

/// Имя сервера и порт из адреса, и ничего больше: адрес пришёл с раздачей, в нём бывает ключ и что угодно ещё.
fn host(url: &str) -> String {
    let h = url.split_once("://").map_or("", |u| u.1).split(['/', '?', '#', '\\']).next().unwrap_or("");
    h.rsplit('@').next().unwrap_or("").chars().filter(|c| c.is_ascii_alphanumeric() || ".-_:[]".contains(*c)).take(80).collect()
}

fn four() -> [u8; 4] {
    let mut b = [0; 4];
    ts_sys::random(&mut b);
    b
}

pub struct Search {
    me: Arc<Me>,
    /// Найденное: забирает раздача.
    pub found: Vec<Addr>,
    /// Кто назвал каждый адрес из `found`, по порядку.
    pub named: Vec<Origin>,
    helpers: Helpers,
    tx: Sender<News>,
    rx: Receiver<News>,
    key: [u8; 4],
    asked: HashSet<String>,
    trackers: Vec<Tracker>,
    walks: Vec<Walk>,
    /// Пиров мало, а их ждут; решает раздача.
    pub hungry: bool,
    /// Автор запретил искать пиров мимо трекера (BEP 27): новых входов в DHT такой раздаче не даём.
    pub private: bool,
    /// До этого времени ответ временного потока вот-вот придёт: сетевому потоку не спать долго.
    pub hot: u64,
}

impl Drop for Search {
    fn drop(&mut self) {
        self.me.road.gone.store(true, Relaxed);
    }
}

impl Search {
    pub fn new(me: Me, helpers: Helpers, dht: bool) -> Search {
        let (tx, rx) = channel();
        let walks = [false, true].into_iter().filter(|v6| dht && (me.net.v6 || !v6)).map(|v6| Walk::new(v6, me.node)).collect();
        Search {
            me: Arc::new(me),
            found: vec![],
            named: vec![],
            helpers,
            tx,
            rx,
            key: crate::find::key().to_be_bytes(),
            asked: HashSet::new(),
            trackers: vec![],
            walks,
            hungry: false,
            private: false,
            hot: 0,
        }
    }

    /// Трекер запоминает нас под тем адресом, с которого спросили: с IPv6 спрашиваем дважды. За прокси своего
    /// адреса у нас нет, а пакеты UDP прошли бы мимо него: в `full` их нет, в остальных режимах, как у TorrServer, есть.
    pub fn ask(&mut self, list: &[String], trust: Trust) {
        let proxy = self.me.road.proxy.as_ref().map(|p| p.mode == ts_contract::ProxyMode::All);
        for u in list.iter().filter(|u| ["http://", "https://", "udp://"].iter().any(|s| u.starts_with(s))) {
            if self.asked.len() < TRACKERS && self.asked.insert(u.clone()) {
                let new = |v6| Tracker {
                    url: u.clone(),
                    trust,
                    v6,
                    stage: Stage::Rest,
                    at: 0,
                    again: false,
                    fails: 0,
                    early: 0,
                    hurried: 0,
                    told: false,
                    refused: false,
                    own: false,
                };
                let udp = u.starts_with("udp://");
                let kinds = [false, true].into_iter().filter(|v6| if udp { proxy != Some(true) } else { proxy.is_none() || !v6 });
                self.trackers.extend(kinds.filter(|v6| self.me.net.v6 || !v6).map(new));
            }
        }
    }

    /// Какие из трекеров назвала сама раздача; остальные — общие.
    pub fn own(&mut self, list: &[String]) {
        self.trackers.iter_mut().for_each(|t| t.own |= list.contains(&t.url));
    }

    /// Трекеры и чем закончился последний вопрос: ответил (хоть бы и отказом), не ответил, ещё ждём.
    pub fn health(&self) -> impl Iterator<Item = (&str, Option<bool>)> {
        self.trackers.iter().map(|t| {
            let done = matches!(t.stage, Stage::Rest) && t.at > 0;
            (&t.url[..], if t.fails > 0 { Some(t.refused) } else { (t.told || done).then_some(true) })
        })
    }

    /// То же для страницы. Два адреса одного трекера, IPv4 и IPv6, — одна строка: ответил хоть один — отвечает.
    pub fn show(&self, now: u64) -> Vec<ts_contract::Tracker> {
        let mut out: Vec<ts_contract::Tracker> = vec![];
        for (t, (url, ok)) in self.trackers.iter().zip(self.health()) {
            let next = matches!(t.stage, Stage::Rest).then(|| Duration::from_micros(t.at.saturating_sub(now)));
            let new = ts_contract::Tracker { host: host(url), ok, next };
            match out.iter_mut().find(|o| o.host == new.host) {
                Some(o) if o.ok != Some(true) && new.ok == Some(true) || o.ok == Some(false) && new.ok.is_none() => *o = new,
                Some(_) => {}
                None => out.push(new),
            }
        }
        out
    }

    /// Поиск в DHT идёт прямо сейчас.
    pub fn searching(&self) -> bool {
        self.walks.iter().any(|w| w.now.is_some())
    }

    /// Узлы DHT, которые нам отвечали.
    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.walks.iter().flat_map(|w| &w.known)
    }

    /// Пир назвал свой узел DHT. Нужен, только пока своих нет: входные узлы бывают недоступны, а пиры уже есть.
    pub fn hint(&mut self, a: Addr, mail: &mut Mail) {
        if self.private || !crate::dial::fit(&a) || !self.me.net.allowed(&a) || self.me.road.blocked.has(a.ip()) {
            return;
        }
        for w in self.walks.iter_mut().filter(|w| w.v6 == a.is_ipv6() && w.known.is_empty()) {
            // Сохранённые узлы могли все уйти: пока не ответил никто, они не в счёт.
            if w.now.as_ref().is_none_or(|r| {
                (r.nodes.is_empty() || !r.saved.is_empty() && r.tokens.is_empty()) && r.first.len() < 16 && !r.first.contains(&a)
            }) {
                w.enter(a, &self.me, mail);
            }
        }
    }

    /// Адреса от трекера, начиная с `from`: пока своих узлов нет, спрашиваем их как узлы DHT. У большинства программ порт тот же.
    fn doors(&mut self, from: usize, mail: &mut Mail) {
        if self.private {
            return;
        }
        for w in self.walks.iter_mut().filter(|w| w.known.len() < 8) {
            let v6 = w.v6;
            for a in self.found[from..].iter().copied().map(ts_sys::net::plain).filter(|a| a.is_ipv6() == v6) {
                if crate::dial::fit(&a) && self.me.net.allowed(&a) && !self.me.road.blocked.has(a.ip()) {
                    w.knock(a, &self.me, mail);
                }
            }
        }
    }

    /// Строка о трекере самой раздачи — в обычный журнал, об общем — в подробный. От адреса — только имя: дальше бывает ключ.
    fn say(&self, i: usize, what: std::fmt::Arguments) {
        let t = &self.trackers[i];
        let host = host(&t.url);
        let v6 = if t.v6 { " (IPv6)" } else { "" };
        if !t.own || t.v6 && t.fails > 0 || t.fails > 3 {
            ts_sys::debug!("раздача {}: трекер {host}{v6}: {what}", ts_contract::Hash(self.me.ih));
        } else {
            crate::log!("раздача {}: трекер {host}{v6}: {what}", ts_contract::Hash(self.me.ih));
        }
    }

    fn help(&mut self, slow: bool, now: u64, f: impl FnOnce(&Me) -> Option<News> + Send + 'static) {
        self.hot = now + 2 * SEC;
        let (me, tx) = (self.me.clone(), self.tx.clone());
        self.helpers.run(
            slow,
            Box::new(move || {
                if !me.road.gone.load(Relaxed)
                    && let Some(n) = f(&me)
                {
                    let _ = tx.send(n);
                }
            }),
        );
    }

    pub fn step(&mut self, mail: &mut Mail, now: u64) {
        while let Ok(n) = self.rx.try_recv() {
            match n {
                News::Router(v6, a) => {
                    self.walks.iter_mut().filter(|w| w.v6 == v6 && !self.private).for_each(|w| w.enter(a, &self.me, mail))
                }
                News::Host(i, to) => match to {
                    Some(to) => self.trackers[i].go(Stage::Hello(to, four()), &self.me, &self.key, mail, now),
                    None => {
                        self.trackers[i].rest(None, now);
                        self.say(i, format_args!("имя не найдено"));
                    }
                },
                News::Peers(i, r) => {
                    self.trackers[i].answered(&r, now);
                    let next = |at: u64| at.saturating_sub(now) / SEC;
                    let t = &self.trackers[i];
                    let (at, early) = (next(t.at), next(t.early));
                    match r {
                        Ok(r) => {
                            self.say(i, format_args!("адресов {}, снова через {at} с, если пиров мало — через {early} с", r.peers.len()));
                            let from = self.found.len();
                            self.found.extend(r.peers);
                            self.named.resize(self.found.len(), Origin::Tracker);
                            self.doors(from, mail);
                        }
                        Err(e) => self.say(i, format_args!("{e}; повтор через {early} с, если пиров хватает — через {at} с")),
                    }
                }
            }
        }
        for i in 0..self.trackers.len() {
            let t = &mut self.trackers[i];
            if !t.due(self.hungry, now) {
                continue;
            }
            if now < t.at {
                let mut shelf = lock(&self.me.nodes);
                if now < shelf.spare {
                    continue;
                }
                shelf.spare = now + SPARE;
                t.hurried += (t.fails == 0) as u32;
            }
            match t.stage {
                Stage::Rest => {
                    (t.stage, t.at) = (Stage::Away, now + LOST);
                    let (url, v6, trust) = (t.url.clone(), t.v6, t.trust);
                    let first = !t.told;
                    self.help(!url.starts_with("udp://"), now, move |me| {
                        Some(match url.strip_prefix("udp://") {
                            Some(host) => {
                                let a = host.split('/').next().and_then(|h| me.net.find(h, v6));
                                News::Host(
                                    i,
                                    a.filter(|a| {
                                        !me.road.blocked.has(a.ip()) && (trust != Trust::List || trust.fits(a, "", &me.road.public))
                                    }),
                                )
                            }
                            None => News::Peers(i, find::http(&url, me, v6, trust, first)),
                        })
                    });
                }
                Stage::Hello(..) | Stage::Asked(..) if !t.again => {
                    (t.again, t.at) = (true, now + PATIENCE[1]);
                    t.send(&self.me, &self.key, mail);
                }
                _ => {
                    t.rest(None, now);
                    self.say(i, format_args!("молчит"));
                }
            }
        }
        for i in 0..self.walks.len() {
            let v6 = self.walks[i].v6;
            if self.private {
                // О закрытой раздаче знает только её трекер. Начатый до описания поиск бросаем, себя не объявляем.
                self.walks[i].now = None;
                continue;
            }
            if self.walks[i].step(&self.me, mail, now) {
                for r in ROUTERS {
                    self.help(false, now, move |me| me.net.find(r, v6).map(|a| News::Router(v6, a)));
                }
            }
        }
    }

    /// Пакет, который не похож на uTP. `true` — он наш.
    pub fn input(&mut self, from: Addr, p: &[u8], mail: &mut Mail, now: u64) -> bool {
        if p.first() == Some(&b'd') {
            let ours = self.walks.iter_mut().any(|w| w.input(from, p, &self.me, &mut self.found));
            self.named.resize(self.found.len(), Origin::Dht);
            return ours;
        }
        // Ответ трекера: что это за ответ и номер нашего запроса.
        let (Some(&[0, 0, 0, action]), Some(no)) = (p.first_chunk::<4>(), p.get(4..8)) else { return false };
        let ours = |t: &Tracker| matches!(&t.stage, Stage::Hello(to, tx) | Stage::Asked(to, tx, _) if *to == from && tx == no);
        let Some(i) = self.trackers.iter().position(ours) else { return false };
        let t = &mut self.trackers[i];
        match (&t.stage, action) {
            (Stage::Hello(..), 0) if p.len() >= 16 => {
                let conn = std::array::from_fn(|i| p[8 + i]);
                t.go(Stage::Asked(from, four(), conn), &self.me, &self.key, mail, now);
            }
            (Stage::Asked(..), 1) if p.len() >= 20 => {
                t.rest(Some(u32::from_be_bytes([p[8], p[9], p[10], p[11]]) as u64), now);
                let start = self.found.len();
                self.found.extend(packed(&p[20..], from.is_ipv6()));
                self.named.resize(self.found.len(), Origin::Tracker);
                self.say(i, format_args!("адресов {}", self.found.len() - start));
                self.doors(start, mail);
            }
            (_, 3) => {
                t.rest(None, now);
                t.refused = true;
                self.say(i, format_args!("отказ"));
            }
            _ => {}
        }
        true
    }
}

pub type Node = ([u8; 20], Addr);

/// Поиск раздачи в DHT (BEP 5); себя объявляем ближайшим узлам. На чужие вопросы отвечает [`crate::answers`].
/// У IPv6 своя, отдельная сеть узлов (BEP 32).
struct Walk {
    v6: bool,
    id: [u8; 20],
    known: Vec<Node>, // лучшие узлы прошлого раза
    /// Об удачном поиске в журнале уже сказано; о неудачном — тоже.
    said: [bool; 2],
    at: u64,
    /// Раньше этого срока входные узлы заново не спрашиваем.
    doors: u64,
    /// Поиск, который идёт сейчас; между поисками память свободна.
    now: Option<Box<Round>>,
}

#[derive(Default)]
struct Round {
    no: [u8; 4], // номер запросов этого поиска
    nodes: Vec<Node>,
    asked: HashMap<Addr, u32>, // кого и на каком круге спросили
    first: Vec<Addr>,          // входные узлы
    doors: HashSet<Addr>,      // пиры от трекера, которых спросили как узлы
    saved: Vec<Addr>,          // узлы прежних раздач
    begun: u64,
    found: HashSet<Addr>,
    tokens: Vec<(Node, Vec<u8>)>,
    heard: HashSet<IpAddr>, // чьи ответы уже взяли
    n: u32,
    idle: u32, // сколько кругов подряд спрашивать было некого
}

impl Round {
    fn new(known: &[Node]) -> Box<Round> {
        Box::new(Round { no: four(), nodes: known.to_vec(), ..Round::default() })
    }
}

/// Хозяин адреса: в IPv6 одному дают сеть /64 целиком.
pub fn owner(a: &Addr) -> IpAddr {
    match a.ip() {
        IpAddr::V6(ip) => IpAddr::V6((u128::from(ip) >> 64 << 64).into()),
        ip => ip,
    }
}

pub fn far(n: &[u8; 20], ih: &[u8; 20]) -> [u8; 20] {
    std::array::from_fn(|i| n[i] ^ ih[i])
}

impl Walk {
    fn new(v6: bool, id: [u8; 20]) -> Walk {
        Walk { v6, id, known: vec![], said: [false; 2], at: 0, doors: 0, now: None }
    }

    fn question(id: &[u8; 20], ih: &[u8; 20], no: &[u8; 4]) -> Vec<u8> {
        [&b"d1:ad2:id20:"[..], id, b"9:info_hash20:", ih, b"e1:q9:get_peers1:t4:", no, b"1:y1:qe"].concat()
    }

    /// Поиск, который идёт, или новый: с узлов прошлого раза, а если их мало — и с общих.
    fn round(&mut self, me: &Me) -> &mut Round {
        self.now.get_or_insert_with(|| {
            let mut r = Round::new(&self.known);
            if self.known.len() < 8 {
                let shelf = lock(&me.nodes);
                let fits = |n: &&Node| crate::dial::fit(&n.1) && me.net.allowed(&n.1) && !me.road.blocked.has(n.1.ip());
                let more: Vec<Node> = shelf.all(self.v6).filter(fits).filter(|n| !self.known.iter().any(|k| k.1 == n.1)).copied().collect();
                r.saved = more.iter().map(|n| n.1).collect();
                r.nodes.extend(more);
            }
            r
        })
    }

    /// Пир, которого назвал трекер: вдруг он и узел DHT. Нужен, только пока никто не ответил.
    fn knock(&mut self, a: Addr, me: &Me, mail: &mut Mail) {
        let r = self.round(me);
        if !r.tokens.is_empty() || r.doors.len() >= DOORS || !r.doors.insert(a) {
            return;
        }
        r.idle = 0;
        let no = r.no;
        if r.first.is_empty() && r.asked.is_empty() {
            (r.n, self.at) = (0, 0);
        }
        mail.put(a, &Walk::question(&self.id, &me.ih, &no));
    }

    /// Узнали адрес входного узла.
    fn enter(&mut self, a: Addr, me: &Me, mail: &mut Mail) {
        // Имя могло прийти, когда поиск уже закончился ни с чем: тогда начинаем новый.
        let r = self.round(me);
        r.first.push(a);
        r.idle = 0;
        let no = r.no;
        if r.first.len() == 1 && r.asked.is_empty() {
            (r.n, self.at) = (0, 0);
        }
        mail.put(a, &Walk::question(&self.id, &me.ih, &no));
    }

    /// `true` — своих узлов мало, нужны входные.
    fn step(&mut self, me: &Me, mail: &mut Mail, now: u64) -> bool {
        if now < self.at {
            return false;
        }
        self.at = now + ROUND;
        let id = self.id;
        let r = self.round(me);
        if r.begun == 0 {
            r.begun = now;
        }
        r.nodes.sort_by_cached_key(|n| far(&n.0, &me.ih));
        r.nodes.truncate(200);
        // Узлы прежних раздач могли уйти: пока ответивших мало, идём по списку дальше ближайших.
        let wide = if !r.saved.is_empty() && r.tokens.len() < 8 { 200 } else { 32 };
        let live: HashSet<Addr> = r.tokens.iter().map(|t| t.0.1).collect();
        let (mut next, mut room, mut good) = (vec![], wide, 0);
        for a in r.nodes.iter().map(|n| n.1) {
            if room == 0 || next.len() == 16 {
                break;
            }
            let asked = r.asked.get(&a);
            good += live.contains(&a) as usize;
            // Промолчавший места среди ближайших не занимает, пока не ответили те, кому объявим себя: иначе двух адресов
            // с выдуманными узлами рядом с раздачей хватило бы, чтобы до настоящих не дойти.
            if good < TOLD && !live.contains(&a) && asked.is_some_and(|n| r.n + 1 - n >= LATE) {
                continue;
            }
            room -= 1;
            if asked.is_none() {
                next.push(a);
            }
        }
        r.idle = if next.is_empty() { r.idle + 1 } else { 0 };
        r.n += 1;
        // Ближе уже никого, и последним спрошенным дали секунду на ответ.
        // Не ответил ещё никто из сохранённых — ждём дольше: ответ входного узла или пира может быть в пути.
        let calm = if !r.saved.is_empty() && r.tokens.is_empty() { 15 } else { LATE };
        if r.n > ROUNDS || r.idle >= calm && !r.asked.is_empty() {
            self.finish(me, mail, now);
            return false;
        }
        r.asked.extend(next.iter().map(|a| (*a, r.n)));
        let q = Walk::question(&id, &me.ih, &r.no);
        next.iter().for_each(|a| mail.put(*a, &q));
        // Свой срок, а не «начался новый поиск»: поиск начинают и узлы пиров, и если те молчат, входные всё равно нужны.
        let doors = self.known.len() < 8 && now >= self.doors;
        if doors {
            self.doors = now + 50 * SEC;
        }
        doors
    }

    /// Объявляем себя ближайшим узлам и отдыхаем.
    fn finish(&mut self, me: &Me, mail: &mut Mail, now: u64) {
        let Some(mut r) = self.now.take() else { return };
        self.tell(&r, me, now);
        let mut shelf = lock(&me.nodes);
        r.tokens.iter().for_each(|t| shelf.good(t.0));
        shelf.answered[self.v6 as usize] = Some(r.tokens.len());
        // Не ответил никто — значит, сети нет, узлы не виноваты.
        let silent = |a: &&Addr| !r.tokens.is_empty() && r.asked.contains_key(a) && !r.heard.contains(&owner(a));
        r.saved.iter().filter(silent).for_each(|a| shelf.bad(a));
        drop(shelf);
        r.tokens.sort_by_cached_key(|t| far(&t.0.0, &me.ih));
        for (n, t) in r.tokens.iter().take(TOLD) {
            let mut m = [&b"d1:ad2:id20:"[..], &self.id, b"9:info_hash20:", &me.ih].concat();
            m.extend_from_slice(format!("4:porti{}e5:token{}:", if self.v6 { me.port6 } else { me.port }, t.len()).as_bytes());
            m.extend_from_slice(t);
            m.extend_from_slice(b"e1:q13:announce_peer1:t2:an1:y1:qe");
            mail.put(n.1, &m);
        }
        let mut seen = HashSet::new();
        self.known = r.tokens.into_iter().map(|t| t.0).filter(|n| seen.insert(n.1)).take(32).collect();
        self.at = now + if r.found.len() < 50 { 60 } else { 300 } * SEC;
    }

    /// Первый удачный и первый неудачный поиск — в обычный журнал, остальные — в подробный.
    fn tell(&mut self, r: &Round, me: &Me, now: u64) {
        let good = !r.tokens.is_empty();
        let through = |set: &mut dyn Iterator<Item = &Addr>| set.filter(|a| r.tokens.iter().any(|t| t.0.1 == **a)).count();
        let text = format!(
            "раздача {}: DHT{}: ответили {} узлов (из сохранённых {} из {}, из пиров трекера {} из {}, из входных {} из {}), адресов {}, за {:.1} с",
            ts_contract::Hash(me.ih),
            if self.v6 { " IPv6" } else { "" },
            r.tokens.len(),
            through(&mut r.saved.iter()),
            r.saved.len(),
            through(&mut r.doors.iter()),
            r.doors.len(),
            through(&mut r.first.iter()),
            r.first.len(),
            r.found.len(),
            now.saturating_sub(r.begun) as f64 / 1e6
        );
        if std::mem::replace(&mut self.said[good as usize], true) { ts_sys::debug!("{text}") } else { crate::log!("{text}") }
    }

    fn input(&mut self, from: Addr, p: &[u8], me: &Me, out: &mut Vec<Addr>) -> bool {
        let Some(r) = self.now.as_mut().filter(|_| from.is_ipv6() == self.v6) else { return false };
        // Верим только тем, кого спросили, и только ответу на свой вопрос.
        if !(r.asked.contains_key(&from) || r.first.contains(&from) || r.doors.contains(&from))
            || get(p, "t").and_then(text) != Some(&r.no[..])
        {
            return false;
        }
        let Some(a) = get(p, "r") else { return true };
        let Some(id) = get(a, "id").and_then(text).and_then(|v| v.try_into().ok()) else { return true };
        // Один ответ с адреса за поиск: иначе один узел занял бы собой все места.
        if !r.heard.insert(owner(&from)) {
            return true;
        }
        if let Some(t) = get(a, "token").and_then(text)
            && r.tokens.len() < ANSWER
        {
            r.tokens.push(((id, from), t.to_vec()));
        }
        let (field, one) = if self.v6 { ("nodes6", 18) } else { ("nodes", 6) };
        let peers = get(a, "values").into_iter().flat_map(list).filter_map(text).filter(|v| v.len() == one);
        let honest = find::told_by(from.ip(), &me.road.public);
        out.extend(peers.flat_map(|v| packed(v, self.v6)).filter(|a| r.found.len() < 2 * ANSWER && honest(a) && r.found.insert(*a)));
        for c in get(a, field).and_then(text).unwrap_or_default().chunks_exact(20 + one).take(16) {
            let (Some(&a), Ok(id)) = (packed(&c[20..], self.v6).first(), c[..20].try_into()) else { continue };
            // Свой же сервер ответом не обманешь: запрос к нему бесполезен.
            if crate::dial::fit(&a)
                && honest(&a)
                && me.net.allowed(&a)
                && !me.road.blocked.has(a.ip())
                && r.nodes.len() < 1000
                && !r.nodes.iter().any(|n| n.1 == a)
            {
                r.nodes.push((id, a));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::find::Net;

    fn search(dht: bool) -> Search {
        Search::new(
            Me {
                ih: [1; 20],
                id: [2; 20],
                port: 0x1234,
                port6: 0x1234,
                node: [3; 20],
                net: Net { own_port: 9, v6: false },
                road: Default::default(),
                public: vec![[8, 8, 8, 8].into()],
                nodes: Default::default(),
            },
            Helpers::default(),
            dht,
        )
    }

    /// Крутит поиск, пока не появятся пакеты; время для него стоит.
    fn letters(s: &mut Search, now: u64) -> Vec<(Addr, Vec<u8>)> {
        let mut m = Mail::default();
        for _ in 0..2000 {
            s.step(&mut m, now);
            if !m.list.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        m.list.iter().map(|x| (x.2, m.buf[x.0..x.1].to_vec())).collect()
    }

    fn step(s: &mut Search, now: u64) -> usize {
        let mut m = Mail::default();
        s.step(&mut m, now);
        m.list.len()
    }

    #[test]
    fn udp_tracker() {
        let mut s = search(false);
        let (to, other): (Addr, Addr) = ("127.0.0.1:7000".parse().unwrap(), "127.0.0.1:7001".parse().unwrap());
        s.ask(&["udp://127.0.0.1:7000/announce".into(), "udp://127.0.0.1:7000/announce".into(), "wss://a".into()], Trust::Torrent);
        assert_eq!(s.trackers.len(), 1);
        let mut now = 100 * SEC;
        let hi = letters(&mut s, now);
        assert_eq!((hi.len(), hi[0].0, hi[0].1.len()), (1, to, 16));
        let mut m = Mail::default();
        let answer = |no: &[u8], action: u8, rest: &[u8]| [&[0, 0, 0, action], no, rest].concat();
        let no = &hi[0].1[12..];
        assert!(!s.input(other, &answer(no, 0, &[5; 8]), &mut m, now), "ответил не тот, кого спросили");
        assert!(!s.input(to, &answer(&[0; 4], 0, &[5; 8]), &mut m, now), "чужой номер");
        assert!(s.input(to, &answer(no, 0, &[5; 8]), &mut m, now) && m.list.len() == 1);
        assert_eq!((&m.buf[..8], &m.buf[16..36], &m.buf[96..], m.buf.len()), (&[5; 8][..], &[1; 20][..], &[0x12, 0x34][..], 98));
        assert_eq!(m.buf[84..88], [8; 4]);
        let no = m.buf[12..16].to_vec();
        assert!(s.input(to, &answer(&no, 1, &[&[0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0][..], &[9, 9, 9, 9, 0, 80]].concat()), &mut m, now));
        assert_eq!(s.found, ["9.9.9.9:80".parse().unwrap()]);
        assert_eq!(s.health().next().unwrap().1, Some(true));
        // Придём через названные 768 с. Молчит — повтор через 4 с, ещё через 8 с отстаём, новая попытка через минуту.
        now += 767 * SEC;
        assert_eq!(step(&mut s, now), 0);
        assert!(matches!(s.trackers[0].stage, Stage::Rest));
        now += SEC;
        assert_eq!(letters(&mut s, now).len(), 1);
        assert_eq!((step(&mut s, now + 4 * SEC), step(&mut s, now + 11 * SEC), step(&mut s, now + 12 * SEC)), (1, 0, 0));
        assert!(matches!(s.trackers[0].stage, Stage::Rest) && s.trackers[0].at == now + 72 * SEC);
    }

    /// Тот же домашний адрес: раздаче можно, скачанному списку нет.
    #[test]
    fn list_does_not_send_packets_home() {
        let url = ["udp://127.0.0.1:7000/announce".to_string()];
        for (trust, n) in [(Trust::Torrent, 1), (Trust::List, 0)] {
            let mut s = search(false);
            s.ask(&url, trust);
            assert_eq!(letters(&mut s, 100 * SEC).len(), n, "{trust:?}");
            assert_eq!(s.trackers[0].fails, 1 - n as u32);
        }
    }

    #[test]
    fn dht_asks_the_nearest_and_tells_about_us() {
        let mut s = search(true);
        let (a, b): (Addr, Addr) = ("9.0.0.1:1".parse().unwrap(), "9.0.0.2:2".parse().unwrap());
        s.walks[0].known = (0..8).map(|i| ([7; 20], Addr::new(a.ip(), 1 + i))).collect();
        let mut now = 100 * SEC;
        let q = letters(&mut s, now);
        assert_eq!((q.len(), q[0].0), (8, a), "своих узлов хватает: входные не нужны");
        let no = q[0].1[q[0].1.len() - 11..][..4].to_vec();
        let answer = |id: u8, more: &[u8]| [&b"d1:rd2:id20:"[..], &[id; 20], more, b"5:token3:abce1:t4:", &no, b"1:y1:re"].concat();
        let mut m = Mail::default();
        let nodes = [&b"5:nodes26:"[..], &[1; 20], &[9, 0, 0, 2, 0, 2]].concat();
        assert!(!s.input(b, &answer(1, &nodes), &mut m, now), "его ещё не спрашивали");
        assert!(s.input(a, &answer(7, &nodes), &mut m, now));
        now += ROUND;
        let q = letters(&mut s, now);
        assert_eq!((q.len(), q[0].0), (1, b));
        // Поле values по алфавиту после token, но порядок нам не важен.
        assert!(s.input(b, &answer(1, b"6:valuesl6:PPPP\0\x50e"), &mut m, now));
        assert_eq!(s.found, ["80.80.80.80:80".parse().unwrap()]);
        let mut told = vec![];
        for _ in 0..5 {
            now += ROUND;
            s.step(&mut m, now);
            told.extend(m.list.drain(..).map(|x| x.2));
        }
        assert_eq!(told, [b, a], "объявляем себя тем, кто ближе, первым");
        assert!(s.walks[0].now.is_none() && s.walks[0].at == now + 60 * SEC && s.walks[0].known.len() == 2);
    }

    /// Узел отвечает много раз, под разными именами и с двух портов: место в поиске у него всё равно одно.
    #[test]
    fn one_node_does_not_take_over_the_search() {
        let mut s = search(true);
        let [a, a2, b]: [Addr; 3] = ["9.0.0.1:1", "9.0.0.1:2", "9.0.0.2:1"].map(|a| a.parse().unwrap());
        let rest = (3..8u8).map(|i| Addr::new([9, 0, 0, i].into(), 1));
        s.walks[0].known = [a, a2, b].into_iter().chain(rest).map(|a| ([7; 20], a)).collect();
        let now = 100 * SEC;
        assert_eq!(letters(&mut s, now).len(), 8);
        let no = s.walks[0].now.as_ref().unwrap().no;
        let mut m = Mail::default();
        let mut say = |from: Addr, i: u8| {
            let nodes: Vec<u8> = (0..20).flat_map(|k| [&[i; 20][..], &[9, 1, i, k, 0, 1]].concat()).collect();
            let peer = [&b"6:valuesl6:PPP"[..], &[i], b"\0\x50e"].concat();
            let r = [&b"d1:rd2:id20:"[..], &[i; 20], b"5:nodes520:", &nodes, b"5:token1:x", &peer, b"e1:t4:", &no, b"1:y1:re"].concat();
            assert!(s.input(from, &r, &mut m, now));
        };
        (1..=20).for_each(|i| say(a, i));
        say(a2, 21);
        say(b, 22);
        assert_eq!(s.found, ["80.80.80.1:80".parse().unwrap(), "80.80.80.22:80".parse().unwrap()]);
        let r = s.walks[0].now.as_ref().unwrap();
        assert_eq!(r.tokens.iter().map(|t| t.0.1).collect::<Vec<_>>(), [a, b]);
        assert_eq!(r.nodes.len(), 8 + 2 * 16, "из одного ответа — не больше 16 узлов");
        let six = |a: &str| owner(&a.parse().unwrap());
        assert!(six("[2001:db8:0:1::1]:1") == six("[2001:db8:0:1:2::2]:2") && six("[2001:db8:0:1::1]:1") != six("[2001:db8:0:2::1]:1"));
    }

    /// Рядом с раздачей — выдуманные узлы двух адресов. До настоящего, который дальше, всё равно доходим.
    #[test]
    fn silent_nodes_nearby_do_not_hide_the_rest() {
        let mut s = search(true);
        let ih = s.me.ih;
        let fake = (0..32u16).map(|i| (ih, Addr::new([9, 0, 0, (i % 2) as u8 + 1].into(), 1000 + i)));
        let real: Addr = "9.0.0.9:9".parse().unwrap();
        s.walks[0].known = fake.chain([(ih.map(|b| !b), real)]).collect();
        let mut now = 100 * SEC;
        let mut asked = vec![];
        for _ in 0..8 {
            asked.extend(letters(&mut s, now).into_iter().map(|x| x.0));
            now += ROUND;
        }
        assert!(asked.len() == 33 && asked[32] == real, "{asked:?}");
    }

    /// Все потоки HTTP заняты молчащими трекерами, а трекер UDP и DHT это не задерживает.
    #[test]
    fn dead_http_trackers_do_not_hold_the_rest() {
        let mut s = search(false);
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let p = silent.local_addr().unwrap().port();
        let mut list: Vec<String> = (0..50).map(|i| format!("http://127.0.0.1:{p}/announce?{i}")).collect();
        list.push("udp://127.0.0.1:7000/announce".into());
        s.ask(&list, Trust::Torrent);
        let t = std::time::Instant::now();
        assert_eq!(letters(&mut s, 100 * SEC)[0].0, "127.0.0.1:7000".parse().unwrap());
        assert!(t.elapsed().as_secs() < 2, "ждали {:?}", t.elapsed());
    }

    #[test]
    fn late_entry_node_starts_the_search() {
        let mut w = Walk::new(false, [3; 20]);
        let me = search(false).me.clone();
        let (mut m, mut now) = (Mail::default(), 100 * SEC);
        assert!(w.step(&me, &mut m, now), "своих узлов нет: нужны входные");
        while w.now.is_some() {
            now += ROUND;
            w.step(&me, &mut m, now);
        }
        assert!(m.list.is_empty() && w.at > now);
        w.enter("9.0.0.1:1".parse().unwrap(), &me, &mut m);
        assert!(m.list.len() == 1 && w.now.is_some() && w.at == 0);
    }

    /// Входные узлы молчат, но пир назвал свой: через него и ищем.
    #[test]
    fn node_of_a_peer_starts_the_search() {
        let mut s = search(true);
        let mut m = Mail::default();
        let a: Addr = "9.0.0.1:1".parse().unwrap();
        s.hint("224.0.0.1:1".parse().unwrap(), &mut m);
        assert!(m.list.is_empty(), "по такому адресу узла не бывает");
        s.hint(a, &mut m);
        s.hint(a, &mut m);
        assert_eq!(m.list.iter().map(|x| x.2).collect::<Vec<_>>(), [a], "дважды не спрашиваем");
        let mut s = search(true);
        s.walks[0].known = vec![([7; 20], a)];
        s.hint("9.0.0.2:1".parse().unwrap(), &mut m);
        assert!(m.list.len() == 1 && s.nodes().count() == 1, "свои узлы есть");
    }

    /// Пиры называют узлы, которые молчат: входные всё равно спрашиваем, но не чаще раза в минуту.
    #[test]
    fn silent_nodes_of_peers_do_not_cancel_the_entry_nodes() {
        let mut s = search(true);
        let mut m = Mail::default();
        let (me, a) = (s.me.clone(), "9.0.0.1:1".parse().unwrap());
        let mut asked = vec![];
        for i in 0..1000 {
            s.hint(a, &mut m);
            let now = 100 * SEC + i * ROUND;
            if s.walks[0].step(&me, &mut m, now) {
                asked.push(now);
            }
        }
        assert!(asked.len() > 1 && asked[0] == 100 * SEC, "{asked:?}");
        assert!(asked.windows(2).all(|w| (50 * SEC..70 * SEC).contains(&(w[1] - w[0]))), "{asked:?}");
    }

    /// Узел прежней раздачи отвечает новой, хотя перед ним в списке полсотни ушедших; промолчавшие остаются: сутки ещё не прошли.
    #[test]
    fn new_torrent_starts_from_saved_nodes() {
        let live: Node = ([0xff; 20], "9.9.9.9:9".parse().unwrap());
        let gone = |i: u8| -> Node { ([1; 20], Addr::new([9, 0, i, 1].into(), 5)) };
        let mut s = search(true);
        (0..50).for_each(|i| lock(&s.me.nodes).good(gone(i)));
        lock(&s.me.nodes).good(live);
        let (mut now, mut asked) = (100 * SEC, vec![]);
        for _ in 0..70 {
            let mut m = Mail::default();
            let me = s.me.clone();
            s.walks[0].step(&me, &mut m, now);
            asked.extend(m.list.iter().map(|x| x.2));
            if m.list.iter().any(|x| x.2 == live.1)
                && let Some(no) = s.walks[0].now.as_ref().map(|r| r.no)
            {
                let r = [&b"d1:rd2:id20:"[..], &live.0, b"5:token1:x6:valuesl6:PPPP\0\x50ee1:t4:", &no, b"1:y1:re"].concat();
                assert!(s.input(live.1, &r, &mut m, now));
            }
            if s.walks[0].now.is_none() {
                break;
            }
            now += ROUND;
        }
        assert_eq!((asked.contains(&live.1), s.found.len()), (true, 1));
        let shelf = lock(&s.me.nodes);
        assert_eq!((shelf.all(false).count(), shelf.silent_ones()), (51, 50));
    }

    /// Чужой узел DHT называет домашние адреса: ни пирами, ни узлами их не считаем. Домашнему узлу верим.
    #[test]
    fn strangers_in_the_dht_do_not_lead_home() {
        for (from, ours) in [("9.0.0.7:7", false), ("192.168.1.7:7", true)] {
            let a: Addr = from.parse().unwrap();
            let mut s = search(true);
            let mut m = Mail::default();
            s.hint(a, &mut m);
            let no = s.walks[0].now.as_ref().unwrap().no;
            let node = |n: u8, ip: [u8; 4]| [&[n; 20][..], &ip, &[0, 80]].concat();
            let nodes = [node(1, [192, 168, 1, 1]), node(2, [9, 9, 9, 9])].concat();
            let peers = [&b"6:"[..], &[192, 168, 1, 1, 0, 80], b"6:", &[10, 0, 0, 2, 0, 80], b"6:", &[8, 8, 4, 4, 0, 80]].concat();
            let r = [&b"d1:rd2:id20:"[..], &[5; 20], b"5:nodes52:", &nodes, b"5:token1:x6:valuesl", &peers, b"ee1:t4:", &no, b"1:y1:re"]
                .concat();
            assert!(s.input(a, &r, &mut m, 100 * SEC));
            let mut found: Vec<String> = s.found.iter().map(|a| a.to_string()).collect();
            found.sort();
            let mut nodes: Vec<String> = s.walks[0].now.as_ref().unwrap().nodes.iter().map(|n| n.1.to_string()).collect();
            nodes.sort();
            if ours {
                assert_eq!((found, nodes.len()), (vec!["10.0.0.2:80".into(), "192.168.1.1:80".into(), "8.8.4.4:80".into()], 2));
            } else {
                assert_eq!((found, nodes), (vec!["8.8.4.4:80".to_string()], vec!["9.9.9.9:80".to_string()]));
            }
        }
    }

    /// Закрытая раздача в DHT не ищется и не объявляется, даже если поиск начался до описания.
    #[test]
    fn private_torrent_stays_out_of_the_dht() {
        let a: Addr = "9.0.0.7:7".parse().unwrap();
        for private in [false, true] {
            let mut s = search(true);
            let mut m = Mail::default();
            s.hint(a, &mut m);
            assert_eq!(m.list.len(), 1, "описания ещё нет — ищем");
            let no = s.walks[0].now.as_ref().unwrap().no;
            s.private = private;
            let mut m = Mail::default();
            s.step(&mut m, 100 * SEC);
            let r = [&b"d1:rd2:id20:"[..], &[5; 20], b"5:token1:x6:valuesl6:PPPP\0\x50ee1:t4:", &no, b"1:y1:re"].concat();
            s.input(a, &r, &mut m, 100 * SEC);
            for i in 1..100 {
                s.step(&mut m, 100 * SEC + i * ROUND);
                s.hint("9.0.0.8:8".parse().unwrap(), &mut m);
            }
            assert_eq!((m.list.is_empty(), s.found.is_empty()), (private, private));
        }
    }

    /// Трекер назвал пиров: один из них оказался узлом DHT. Узлы уже есть или раздача закрытая — не стучимся.
    #[test]
    fn peers_of_the_tracker_open_the_dht() {
        let a: Addr = "9.0.0.7:7".parse().unwrap();
        let mut s = search(true);
        let mut m = Mail::default();
        s.found = vec![a, a, "224.0.0.1:1".parse().unwrap()];
        s.doors(0, &mut m);
        assert_eq!(m.list.iter().map(|x| x.2).collect::<Vec<_>>(), [a]);
        let no = s.walks[0].now.as_ref().unwrap().no;
        let nodes = [&[1; 20][..], &[9, 0, 0, 2, 0, 2]].concat();
        let r = [&b"d1:rd2:id20:"[..], &[5; 20], b"5:nodes26:", &nodes, b"5:token1:xe1:t4:", &no, b"1:y1:re"].concat();
        assert!(s.input(a, &r, &mut m, 1));
        let me = s.me.clone();
        let mut m = Mail::default();
        s.walks[0].step(&me, &mut m, 100 * SEC);
        assert!(m.list.iter().any(|x| x.2 == "9.0.0.2:2".parse().unwrap()), "узел, которого назвал пир");
        for case in 0..2 {
            let mut s = search(true);
            s.found = vec![a];
            match case {
                0 => s.private = true,
                _ => s.walks[0].known = (0..8).map(|i| ([7; 20], Addr::new(a.ip(), 1 + i))).collect(),
            }
            let mut m = Mail::default();
            s.doors(0, &mut m);
            assert!(m.list.is_empty(), "{case}");
        }
    }

    #[test]
    fn tracker_is_asked_sooner_only_when_needed() {
        let now = 1000 * SEC;
        let new = |url: &str, trust| {
            let mut s = search(false);
            s.ask(&[url.to_string()], trust);
            s.own(&[url.to_string()]);
            let mut t = s.trackers.remove(0);
            t.own &= trust == Trust::Torrent;
            t
        };
        let ok = |least| Ok(Reply { peers: vec![], every: 1800, least });
        let lost = || Err(Miss::Lost(find::Fail::NoAnswer));
        let mut t = new("http://a/ann", Trust::Torrent);
        let soon = |t: &Tracker| (t.early - now) / SEC;
        t.answered(&ok(None), now);
        assert_eq!((soon(&t), t.at), (60, now + 1800 * SEC));
        assert!(!t.due(true, now + 59 * SEC) && t.due(true, now + 60 * SEC) && !t.due(false, now + 1799 * SEC));
        t.answered(&ok(Some(900)), now);
        assert_eq!(soon(&t), 900, "раньше запрещённого не приходим");
        t.answered(&ok(Some(u64::MAX)), now);
        assert_eq!(t.early, t.at, "число из сети ничего не переполнило");
        t.hurried = EARLY_TIMES;
        t.answered(&ok(None), now);
        assert_eq!(soon(&t), 300);
        let pauses: Vec<u64> = (0..9)
            .map(|_| {
                t.answered(&lost(), now);
                soon(&t)
            })
            .collect();
        assert_eq!(pauses, [5, 15, 45, 135, 405, 1215, 1800, 1800, 1800]);
        t.answered(&Err(Miss::Refused("x".into())), now);
        assert_eq!(t.early, t.at, "отказ — ждём обычный срок");
        for mut t in [new("http://a/ann", Trust::List), new("udp://a:1/ann", Trust::Torrent)] {
            for r in [ok(None), lost()] {
                t.answered(&r, now);
                assert_eq!(t.early, t.at, "{}", t.url);
            }
        }
    }

    /// Мало пиров — трекер раздачи спрашиваем снова через минуту, но от всех раздач вместе не чаще раза в 10 с.
    #[test]
    fn hungry_torrents_share_the_pace() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://{}/announce?passkey=KEY", l.local_addr().unwrap());
        let (mut a, mut b) = (search(false), search(false));
        Arc::get_mut(&mut b.me).unwrap().nodes = a.me.nodes.clone();
        let now = 1000 * SEC;
        for s in [&mut a, &mut b] {
            s.ask(std::slice::from_ref(&url), Trust::Torrent);
            s.own(std::slice::from_ref(&url));
            s.trackers[0].answered(&Ok(Reply { peers: vec![], every: 1800, least: None }), now);
        }
        let away = |s: &Search| matches!(s.trackers[0].stage, Stage::Away);
        let mut go = |hungry, at: u64| {
            for s in [&mut a, &mut b] {
                s.hungry = hungry;
                step(s, now + at * SEC);
            }
            (away(&a), away(&b), a.trackers[0].hurried + b.trackers[0].hurried)
        };
        assert_eq!(go(false, 61), (false, false, 0));
        assert_eq!(go(true, 59), (false, false, 0));
        assert_eq!(go(true, 61), (true, false, 1));
        assert_eq!(go(true, 70), (true, false, 1));
        assert_eq!(go(true, 71), (true, true, 2));
    }

    #[test]
    fn log_gets_only_the_name() {
        for (url, name) in [
            ("http://bt.a.org/ann?uk=KEY", "bt.a.org"),
            ("http://bt.a.org?passkey=KEY", "bt.a.org"),
            ("https://u:KEY@a.org:443/KEY/announce", "a.org:443"),
            ("http://a.org\n2026 ложь/ann", "a.org2026"),
            ("udp://[2001:db8::1]:80/x", "[2001:db8::1]:80"),
            ("мусор", ""),
        ] {
            assert_eq!(host(url), name);
        }
    }

    /// Все сохранённые узлы ушли: ни пиру со своим узлом, ни позднему входному узлу это не мешает.
    #[test]
    fn dead_saved_nodes_do_not_close_the_other_doors() {
        let mut s = search(true);
        (1..4).for_each(|i| lock(&s.me.nodes).good(([1; 20], Addr::new([9, i, 0, 1].into(), 5))));
        let (me, mut now) = (s.me.clone(), 100 * SEC);
        let mut m = Mail::default();
        for _ in 0..12 {
            s.walks[0].step(&me, &mut m, now);
            now += ROUND;
        }
        assert_eq!(m.list.len(), 3);
        let a: Addr = "9.0.0.1:1".parse().unwrap();
        s.hint(a, &mut m);
        assert_eq!(m.list.last().unwrap().2, a);
        let no = s.walks[0].now.as_ref().unwrap().no;
        for _ in 0..10 {
            s.walks[0].step(&me, &mut m, now);
            now += ROUND;
        }
        let r = [&b"d1:rd2:id20:"[..], &[5; 20], b"5:token1:xe1:t4:", &no, b"1:y1:re"].concat();
        assert!(s.input(a, &r, &mut m, now), "ответ через 2 с ещё ждут");
    }

    /// Все сохранённые узлы мертвы: в DHT входим через пира от трекера, и общий список наполняется заново.
    #[test]
    fn dead_list_fills_again_through_the_tracker() {
        let mut s = search(true);
        let dead = |i: u8| -> Node { ([1; 20], Addr::new([9, i, 0, 1].into(), 5)) };
        (0..100).for_each(|i| lock(&s.me.nodes).good(dead(i)));
        lock(&s.me.nodes).written();
        let (me, mut now, mut m) = (s.me.clone(), 100 * SEC, Mail::default());
        s.walks[0].step(&me, &mut m, now);
        let (a, b): (Addr, Addr) = ("80.0.0.7:7".parse().unwrap(), "81.0.0.2:2".parse().unwrap());
        s.found = vec![a];
        s.doors(0, &mut m);
        let no = s.walks[0].now.as_ref().unwrap().no;
        let answer = |id: u8, nodes: &[u8]| [&b"d1:rd2:id20:"[..], &[id; 20], nodes, b"5:token1:xe1:t4:", &no, b"1:y1:re"].concat();
        assert!(s.input(a, &answer(5, &[&b"5:nodes26:"[..], &[1; 20], &[81, 0, 0, 2, 0, 2]].concat()), &mut m, now));
        for _ in 0..70 {
            now += ROUND;
            let mut m = Mail::default();
            s.walks[0].step(&me, &mut m, now);
            if m.list.iter().any(|x| x.2 == b) && s.walks[0].now.is_some() {
                s.input(b, &answer(1, b""), &mut m, now);
            }
            if s.walks[0].now.is_none() {
                break;
            }
        }
        let shelf = lock(&me.nodes);
        let has = |a| shelf.all(false).any(|n| n.1 == a);
        assert!(has(a) && has(b) && shelf.dirty, "новые узлы в списке и ждут записи");
        assert_eq!((shelf.all(false).count(), shelf.silent_ones()), (102, 100), "молчащие отмечены, но пока остаются");
    }

    #[test]
    fn helpers_leave_when_there_is_nothing_to_do() {
        let h = Helpers::default();
        let (tx, rx) = channel();
        for i in 0..50 {
            let tx = tx.clone();
            h.run(
                i % 2 == 1,
                Box::new(move || {
                    let _ = tx.send(i);
                    assert!(i != 7, "упавшее дело остальным не мешает");
                }),
            );
            assert!((0..2).all(|i| lock(&h.0[i]).1 <= HELPERS[i]));
        }
        assert_eq!((0..50).map(|_| rx.recv().unwrap()).sum::<i32>(), 1225);
        for _ in 0..1000 {
            if h.0.iter().all(|x| lock(x).1 == 0) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        panic!("потоки остались");
    }
}
