//! Одна раздача в сетевом потоке: её пиры, её куски и её читатели.

use crate::api::Tor;
use crate::dial::{self, Dialer};
use crate::disk::{self, Ask, Checked, Job, Out, Place, Shared, lock};
use crate::find::Me;
use crate::keep::{self, Keep, Task};
use crate::limit::{Limit, Player, Sight};
use crate::mse::sha1;
use crate::net::{self, Wire, tag};
use crate::pace::{self, Ahead, Film};
use crate::peer::{Core, Draft, Peer, Stage, Via, ask_meta, ext};
use crate::pick::{BLOCK, Pick, Piece, Want, Window, bit};
use crate::proxy::{Knock, To};
use crate::rules::{Limits, Recent, SEC, SILENT, unix};
use crate::search::Search;
use crate::seats::{Blame, Crawl, Peers, Seats, Waits, hedge, scarce, stall_reason};
use crate::strain::STOCK;
use crate::torrent::Layout;
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering::*;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use ts_contract::{self as api, Origin};

/// Отдаём пиру не больше, чем он нам, плюс столько.
const EXTRA: u64 = 100 << 10;
/// Столько начатых кусков держим, когда скачиваем в файлы.
const LOAD_AHEAD: u64 = 256 << 20;
/// Диск отказал — столько не просим новых блоков.
const DISK_REST: u64 = 5 * SEC;
const META_WAIT: u64 = 5 * SEC;
const META_ALL: u64 = 120 * SEC;
/// Подвёл с описанием — столько его не просим, если есть кого ещё.
const META_REST: u64 = 30 * SEC;
/// Медленнее, байт в секунду, описание не ждём, когда есть у кого взять ещё.
const META_RATE: u64 = 8 << 10;
/// Описаний больше, чем собираем сразу: каждое должно успеть за столько секунд. Иначе четверо, назвавшие большой
/// размер и присылающие понемногу, держали бы очередь две минуты.
const META_FULL: u64 = 30;
/// Столько описаний разного размера собираем сразу: каждое — до 16 МБ памяти.
const DRAFTS: usize = 4;
/// Столько блоков, ещё не записанных на диск, — и новых не просим: память важнее.
const UNSAVED: usize = 2048;
/// Соединение, по которому столько секунд не читали, плеер мог забыть закрыть.
const FORGOTTEN: u64 = 10;
/// После спокойной скорости пиры выглядят бесполезными: их давно ни о чём не просили. Столько их не меняем.
const KEEP_CALM: u64 = 60 * SEC;

/// Больше стольких поздоровавшихся не считаем: память.
const MET: usize = 10_000;

struct Disk {
    tx: Sender<Job>,
    rx: Receiver<Out>,
    thread: Option<JoinHandle<()>>,
}

impl Disk {
    /// `after` — кто ещё работает с этой папкой: та же раздача, закрытая перед нами. Папку создаёт и читает сам поток
    /// диска: уснувший диск или сетевая папка отвечают секундами, а поток сети один на все раздачи.
    fn start(sh: &Arc<Shared>, after: Option<After>) -> Disk {
        let ((tx, jobs), (out, rx)) = (channel(), channel());
        let sh = sh.clone();
        let after = Arc::new(Mutex::new(after));
        let same = after.clone();
        let wait = |after: &Mutex<Option<After>>| {
            let f = lock(after).take();
            if let Some(f) = f {
                f();
            }
        };
        let work = move || {
            wait(&same);
            // Папку могла унести закрытая перед нами та же раздача.
            if let Some(Err(e)) = sh.dir.as_ref().map(std::fs::create_dir_all) {
                crate::log!("папка кэша: {e}");
            }
            if !sh.info.is_empty() {
                let _ = out.send(Out::Restored(sh.restore()));
                sh.wake();
            }
            disk::run(sh.clone(), jobs, out);
            #[cfg(test)]
            disk::held(crate::mse::sha1(&[&sh.info]));
        };
        let thread = std::thread::Builder::new().name("disk".into()).stack_size(256 << 10).spawn(work);
        if let Err(e) = &thread {
            crate::log!("поток диска не запущен: {e}");
            wait(&after); // иначе следующее открытие не узнало бы, что папку ещё стирают
        }
        Disk { tx, rx, thread: thread.ok() }
    }

    /// Поток упал или не запустился: писать кэш некому.
    fn lost(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    fn stop(self) {
        drop(self.tx);
        if let Some(t) = self.thread {
            let _ = t.join();
        }
    }
}

/// Раздача закрыта, а её поток диска ещё дописывает начатое.
pub struct Left {
    disk: Disk,
    stock: Option<Stock>,
    sh: Arc<Shared>,
}

impl Left {
    /// Ждёт диск. После возврата файлы раздачи больше никто не трогает.
    pub fn finish(self) {
        self.disk.stop();
        // После диска: последние куски должны попасть в карту.
        if let Some(s) = self.stock {
            s.stop();
        }
        self.sh.empty();
    }
}

/// Скачивание в обычные файлы.
struct Stock {
    k: Arc<Keep>,
    tx: Sender<Task>,
    rx: Receiver<Vec<usize>>,
    thread: Option<JoinHandle<()>>,
}

impl Stock {
    fn start(sh: &Arc<Shared>, k: Arc<Keep>, after: Option<Stock>) -> Stock {
        let ((tx, jobs), (out, rx)) = (channel(), channel());
        let (sh, same) = (sh.clone(), k.clone());
        let work = move || {
            if let Some(s) = after {
                s.stop(); // прежний ещё пишет карту
            }
            keep::run(sh, same, jobs, out);
        };
        let thread = std::thread::Builder::new().name("keep".into()).stack_size(256 << 10).spawn(work);
        if let Err(e) = &thread {
            k.fail_io(&io::Error::other(e.to_string()));
        }
        Stock { k, tx, rx, thread: thread.ok() }
    }

    fn stop(self) {
        drop(self.tx);
        if let Some(t) = self.thread {
            let _ = t.join();
        }
    }
}

/// Начало следующей серии, пока смотрят эту.
#[derive(Default)]
struct Next {
    /// Для какого фильма и размера посчитано.
    of: Option<((u64, u64), u64)>,
    /// Начало и конец серии целиком. Куски: от первого до следующего за последним.
    ends: [(usize, usize); 2],
    /// Что из этого помещается в кэш.
    parts: Vec<(usize, usize)>,
    /// Место под них в кэше есть: не вытесняем.
    fits: bool,
    /// Ещё не всё скачано.
    lacks: bool,
}

impl Next {
    fn has(&self, p: usize) -> bool {
        self.fits && self.parts.iter().any(|r| (r.0..r.1).contains(&p))
    }
}

/// Что из начала `head` и конца `tail` серии влезает в `room` кусков: сначала начало подряд, потом конец с самого края.
/// Готовые куски, о которых говорит `free`, места не занимают.
fn part(head: (usize, usize), tail: (usize, usize), mut room: usize, free: impl Fn(usize) -> bool) -> Vec<(usize, usize)> {
    let mut fits = |p: &usize| free(*p) || room.checked_sub(1).map(|n| room = n).is_some();
    let begin = (head.0..head.1).take_while(&mut fits).count();
    let end = (tail.0..tail.1).rev().take_while(&mut fits).count();
    vec![(head.0, head.0 + begin), (tail.1 - end, tail.1)]
}

/// Конец файла, который плеер читает при старте: там бывает оглавление.
const TAIL: u64 = 8 << 20;

/// Столько пир молчит в ответ на просьбы — проверяем, жива ли дорога к нему; столько ждём подтверждения. Вместе 20 с.
const QUIET: u64 = if cfg!(test) { SEC } else { 5 * SEC };
const NO_ROAD: u64 = if cfg!(test) { 3 * SEC } else { 15 * SEC };

/// Связь пропала со всеми — столько перезваниваем часто, даже если у плеера есть запас: роутер за это время включается.
const CUT: u64 = 180 * SEC;

/// Подключено меньше — ищем новых настойчивее. На живых раздачах 27.12 фильм вставал при 2–5 пирах, а с десятью
/// качающими шёл.
const FEW_PEERS: usize = 10;

/// Сколько читатель простоял: для журнала пауз.
#[derive(Default)]
struct Watch {
    since: u64, // с какого времени стоит; 0 — читает
    said: bool,
    mark: (u64, u64), // последний отрезок ожидания: его начало и место в раздаче
    window: u64,      // начало отрезка и сколько в нём простояли
    lost: u64,
    at: [u64; 2], // место в раздаче, когда встал и когда начался отрезок
}

/// Плеер читает или ждёт, а не стоит на паузе.
fn fresh(p: &Place, clock: u64) -> bool {
    p.waits().is_some() || clock.saturating_sub(p.seen.load(Relaxed)) <= FORGOTTEN
}

/// Ждёт того, кто работал с папкой до нас.
pub type After = Box<dyn FnOnce() + Send>;

pub fn after<T: Send + 'static>(t: JoinHandle<T>) -> After {
    Box::new(|| drop(t.join()))
}

/// Что было с раздачей до открытия.
#[derive(Default)]
pub struct Before {
    /// Кто ещё работает с её папкой.
    pub thread: Option<After>,
    /// Сколько места она занимает: точно скажет поток диска.
    pub size: u64,
}

pub struct Swarm {
    pub tor: Arc<Tor>,
    pub cx: Core,
    pub peers: Peers,
    pub seats: Seats,
    limit: Limit,
    pub dialer: Dialer,
    /// Кто с нами здоровался и сколько таких по источникам: только для счёта.
    met: (HashSet<SocketAddr>, [u32; 6]),
    blame: Blame,
    slot: usize,
    /// В её работе случилась паника: дальше не трогаем, сетевой поток её закроет.
    pub broken: bool,
    /// Описание верное, но такую раздачу мы не берём: закрываем, чтобы плеер не ждал зря.
    pub unfit: bool,
    disk: Disk,
    /// Поток диска ещё не сказал, что лежит в кэше: до этого не качаем, иначе скачали бы то, что уже есть.
    pub reading: bool,
    /// Что просили скачать, пока читали кэш.
    wish: Option<Arc<Keep>>,
    stock: Option<Stock>,
    load: api::Load,
    /// Кусок лежит в обычных файлах: в кэше он места не занимает.
    filed: Vec<bool>,
    /// Готовые куски кэша, которые пора перенести в файлы; переносим по одному.
    import: Vec<usize>,
    importing: bool,
    /// Качаем в файлы, а не только начало следующей серии.
    pub filling: bool,
    next: Next,
    /// Диск примет файлы — посмотреть, что туда перенести.
    unsorted: bool,
    places: Vec<Arc<Place>>,
    at: Vec<(u64, u64)>, // чей и какой кусок: сменилось — окна пересчитать
    few: Vec<usize>,
    pub filled: u64,
    disk_rest: u64,
    /// До этого времени кэш держим меньше: на диске кончилось место.
    pub squeeze: u64,
    /// Только что узнали описание: теперь о раздаче можно сказать соседям.
    pub fresh: bool,
    /// Проверка скорости: до какого времени и до скольких полезных байт.
    test: Option<(u64, u64)>,
    /// Что смотрят, для правил скорости; без правил пусто.
    film: Option<Film>,
    /// Сколько качать этой раздаче, байт в секунду, и сколько блоков из этого можно попросить сейчас.
    pub speed: f64,
    pub tokens: f64,
    pub search: Search,
    /// Начало и конец просматриваемого файла не вытесняем: там его оглавление.
    keep_ends: u64,
    watch: HashMap<u64, Watch>,
    rush: dial::Rush,
    /// Когда пропала связь со всеми пирами; 0 — кто-то есть.
    cut: u64,
    /// Скольких ждём сверх очереди звонков.
    late: usize,
    hedged: Waits,
    crawl: Crawl,
    down: Recent,
    up: Recent,
    counted: u64,
    written: u64,
    blocks_out: u64,
    good: u64,
    bad: u64,
    t_open: u64,
    t_good: u64,
    t_disk: u64,
    t_stats: u64,
    t_debug: u64,
}

/// Перемотка назад на столько секунд фильма обходится без закачки.
const BACK: f64 = 10.0;
/// Плеер читает раньше, чем показывает: место чтения впереди показа на его запас.
const BUFFER: f64 = (32 << 20) as f64;
/// Большую долю кэша назад не отдаём: место нужнее впереди.
const BACK_SHARE: f64 = 0.6;

/// Сколько кэша плеера хранить позади и сколько набирать вперёд. Доли из настроек, но позади — хотя бы `BACK` секунд
/// фильма, если они помещаются (тогда третьим — `true`). 100 % вперёд — человек места позади не хочет.
fn split(share: u64, read_ahead: u8, bitrate: Option<f64>) -> (u64, u64, bool) {
    let (back, ahead) = (share / 100 * (100 - read_ahead as u64), share / 100 * read_ahead as u64);
    let want = bitrate.map_or(0.0, |b| BACK * b + BUFFER);
    if read_ahead < 100 && want > back as f64 && want <= share as f64 * BACK_SHARE {
        return (want as u64, share - want as u64, true);
    }
    (back, ahead, false)
}

impl Swarm {
    pub fn new(tor: Arc<Tor>, sh: Arc<Shared>, slot: usize, me: Me, peers: Vec<SocketAddr>, before: Before, w: &Wire) -> Swarm {
        let mut dialer =
            Dialer { v6: w.set.ipv6, encrypt: w.set.encrypt, open: w.set.plain_first, blocked: w.blocked.clone(), ..Dialer::default() };
        dialer.add(peers);
        let known = !sh.info.is_empty();
        let cx = Core {
            ih: me.ih,
            me: me.id,
            port: me.port,
            public: me.public.clone(),
            pex: w.set.pex,
            dht: w.set.dht,
            nodes: vec![],
            encrypt: w.set.encrypt,
            cipher: w.cipher.clone(),
            found: vec![],
            meta: (!known).then(Vec::new),
            pick: Pick::new(sh.count(), sh.piece_len as usize, sh.total),
            pool: vec![],
            done: vec![],
            urgent: false,
            cancel: vec![],
            crawl: false,
            refund: 0,
            now: w.now,
            useful: 0,
            wasted: 0,
            blocks: 0,
            sh: sh.clone(),
        };
        let mut s = Swarm {
            tor,
            disk: Disk::start(&sh, before.thread),
            reading: known,
            cx,
            peers: vec![],
            seats: Seats::new(w.set.connections, w.start),
            limit: Limit::new(w.set.connections),
            dialer,
            met: Default::default(),
            blame: Blame::default(),
            slot,
            broken: false,
            unfit: false,
            wish: None,
            stock: None,
            load: api::Load::Off,
            filed: vec![false; sh.count()],
            import: vec![],
            importing: false,
            filling: false,
            next: Next::default(),
            unsorted: false,
            places: vec![],
            at: vec![],
            few: vec![],
            filled: before.size,
            disk_rest: 0,
            squeeze: 0,
            fresh: false,
            test: None,
            film: None,
            speed: f64::INFINITY,
            tokens: 0.0,
            search: Search::new(me, w.helpers.clone(), w.set.dht),
            keep_ends: 0,
            watch: HashMap::new(),
            rush: dial::Rush::default(),
            cut: 0,
            late: 0,
            hedged: Waits::default(),
            crawl: Crawl::default(),
            down: Recent::default(),
            up: Recent::default(),
            counted: 0,
            written: 0,
            blocks_out: 0,
            good: 0,
            bad: 0,
            t_open: 0,
            t_good: w.now,
            t_disk: 0,
            t_stats: 0,
            t_debug: 0,
        };
        s.tune(&w.set.tuning);
        s
    }

    /// Работа для этой раздачи. Паника в ней останавливает только эту раздачу; `None` — паника сейчас или раньше.
    pub fn careful<T>(&mut self, f: impl FnOnce(&mut Swarm) -> T) -> Option<T> {
        if self.broken {
            return None;
        }
        let r = catch_unwind(AssertUnwindSafe(|| f(self)));
        self.broken = r.is_err();
        r.ok()
    }

    /// Работать дальше не может. Поток диска сам не заканчивается, пока раздача открыта.
    pub fn failed(&self) -> bool {
        self.broken || self.unfit || self.disk.lost()
    }

    /// Сеть упала вся: соединений больше нет, прощаться не с кем. Раздачу без описания отдаём, чтобы открыть
    /// заново: ни кусков, ни плееров у неё ещё нет. Вместе с ней — известные адреса.
    pub fn abandon(self, keep: bool) -> Option<(Arc<Tor>, Arc<Shared>, Vec<SocketAddr>)> {
        if keep && self.cx.meta.is_some() && !self.failed() {
            let peers = self.dialer.all.keys().copied().collect();
            self.disk.stop();
            return Some((self.tor, self.cx.sh, peers));
        }
        self.tor.close();
        self.cx.sh.close();
        Left { disk: self.disk, stock: self.stock, sh: self.cx.sh }.finish();
        None
    }

    /// Числа из настроек; действуют сразу, и на пиров, которые уже с нами.
    pub fn tune(&mut self, t: &api::Tuning) {
        let lim = Limits::new(t);
        if lim.window != self.seats.lim.window {
            self.peers.iter_mut().flatten().for_each(|p| p.quick = lim.quick());
        }
        self.seats.lim = lim;
        self.cx.pick.repeat_after(t.repeat_after.as_millis() as u64);
        self.dialer.reserve = t.reserve;
        self.dialer.connect = t.connect_timeout.as_micros() as u64;
        self.keep_ends = t.keep_ends;
    }

    /// Куски, которые уже лежат в кэше с прошлого раза. Пиры могли подключиться раньше: им говорим о каждом.
    fn restored(&mut self, v: Vec<usize>) {
        (self.reading, self.filled) = (false, 0);
        for p in v {
            self.cx.pick.have(p);
            self.filled += self.cx.sh.size(p);
            self.tell_have(p);
        }
    }

    /// Просьба скачивать в файлы. Повтор прежней после беды проверяет её заново.
    pub fn keep(&mut self, k: Arc<Keep>) {
        self.wish = Some(k);
    }

    pub fn load(&mut self, how: api::Load) {
        if self.load == how {
            return;
        }
        self.load = how;
        self.plan();
        if let Some(s) = &self.stock {
            s.k.writes.store(how == api::Load::Download, Release);
            if how != api::Load::Download {
                let _ = self.disk.tx.send(Job::Rest);
            }
        }
        self.gather();
    }

    /// Что из скачанного раньше перенести из кэша в файлы.
    fn gather(&mut self) {
        let done = |p: &usize| matches!(self.cx.pick.pieces[*p], Piece::Done) && !self.filed[*p] && self.bound(*p);
        self.import = (0..self.filed.len()).rev().filter(done).collect();
    }

    pub fn recheck(&self) {
        if let Some(s) = &self.stock {
            let _ = s.tx.send(Task::Check);
        }
    }

    /// Качаем в файлы, и сейчас это можно.
    pub fn loading(&self) -> bool {
        self.cx.pick.loading()
    }

    /// Просмотру ничего не нужно — качаем в файлы; понадобилось — просьбы о них снимаем сразу.
    pub fn allow_loading(&mut self, yes: bool) {
        if self.cx.pick.idle == yes {
            return;
        }
        let was = self.loading();
        self.cx.pick.idle = yes;
        if let Some(s) = &self.stock {
            s.k.calm.store(yes, Relaxed);
        }
        if was && !yes {
            self.cancel_unwanted();
        }
    }

    /// Какие куски следующей серии держать наготове; `base` — доля кэша у того, кто смотрит. Возвращает, сколько места им
    /// отвести: не больше восьмой части доли. Не помещается всё — берём, сколько влезет.
    pub fn see_next(&mut self, base: u64, size: u64) -> Option<u64> {
        let of = self.film.as_ref().filter(|_| size > 0).map(|f| (f.file, size));
        let (sh, new) = (self.cx.sh.clone(), of != self.next.of);
        if new {
            self.touch_next();
            let file = of.and_then(|(file, _)| crate::torrent::next_episode(&sh.files, file));
            let both = file.map_or([(0, 0); 2], |(off, len)| {
                let pieces = |lo: u64, hi: u64| ((lo / sh.piece_len) as usize, hi.div_ceil(sh.piece_len) as usize);
                let ends = if size > TAIL { TAIL } else { 0 };
                let head = pieces(off, off + len.min(size - ends));
                let tail = pieces(off + len - len.min(ends), off + len);
                [head, if ends > 0 { (tail.0.max(head.1), tail.1) } else { (head.1, head.1) }]
            });
            self.next = Next { of, ends: both, ..Next::default() };
        }
        // Что уже лежит в скачанных файлах, места в кэше не просит.
        let size = |v: &[(usize, usize)]| v.iter().flat_map(|r| r.0..r.1).filter(|p| !self.filed[*p]).count() as u64 * sh.piece_len;
        let [head, tail] = self.next.ends;
        let parts = part(head, tail, (base / 8 / sh.piece_len) as usize, |p| self.filed[p]);
        let (mut need, want) = (size(&self.next.parts), size(&parts));
        // Второе соединение плеера делит кэш пополам: начатое из-за этого не бросаем.
        let other = !new && (want > need || need > base / 4);
        if other {
            self.touch_next();
        }
        if new || other {
            (self.next.parts, need) = (parts, want);
        }
        self.next.fits = need > 0;
        let lacks = self.next.fits && self.next.parts.iter().flat_map(|r| r.0..r.1).any(|p| !matches!(self.cx.pick.pieces[p], Piece::Done));
        if new || other || lacks != self.next.lacks {
            self.next.lacks = lacks;
            self.plan();
        }
        self.next.fits.then_some(need)
    }

    /// Эту серию вот-вот откроют или уже открыли: вытеснять её первой нельзя.
    fn touch_next(&self) {
        let now = unix();
        self.next.parts.iter().flat_map(|r| r.0..r.1).for_each(|p| self.cx.sh.used[p].store(now, Relaxed));
    }

    fn cancel_unwanted(&mut self) {
        for q in self.peers.iter_mut().flatten() {
            for i in (0..q.queue.len()).rev() {
                if !self.cx.pick.wanted(q.queue[i].piece as usize) {
                    q.cancel(i, &mut self.cx);
                }
            }
        }
    }

    /// Что из файлов ещё качать: по режиму и по тому, готов ли диск.
    fn plan(&mut self) {
        let k = self.stock.as_ref().map(|s| &s.k).filter(|k| self.load == api::Load::Download && k.active());
        self.filling = k.is_some();
        let mut v = if self.next.lacks { self.next.parts.clone() } else { vec![] };
        let lead = v.len();
        v.extend(k.map(|k| k.ranges()).unwrap_or_default());
        // Начатых кусков столько, чтобы всем пирам было что просить, а карта после сбоя питания теряла немного.
        let room = (LOAD_AHEAD / self.cx.sh.piece_len.max(1)).clamp(8, 50) as usize;
        self.cx.pick.set_later(v, lead, room);
        self.cancel_unwanted();
    }

    /// Скачивание в файлы на каждом круге.
    fn mind_files(&mut self) {
        if !self.reading
            && self.cx.meta.is_none()
            && let Some(k) = self.wish.take()
        {
            match &self.stock {
                Some(s) if s.k.same(&k) => drop(s.tx.send(Task::Again)),
                _ => self.attach(k),
            }
        }
        let Some(s) = &self.stock else { return };
        if let Ok(v) = s.rx.try_recv() {
            return self.adopt(v);
        }
        // Диск разобрался с тем, что было, — начинаем; случилась беда — больше ничего туда не просим.
        let active = s.k.active();
        if self.filling != (active && self.load == api::Load::Download) {
            self.plan();
        }
        if active && std::mem::take(&mut self.unsorted) {
            self.gather();
        }
        if active
            && self.cx.pick.idle
            && self.load == api::Load::Download
            && !self.importing
            && let Some(p) = self.import.pop()
            && matches!(self.cx.pick.pieces[p], Piece::Done)
            && !self.filed[p]
        {
            self.importing = true;
            let _ = self.disk.tx.send(Job::Import(p));
        }
    }

    fn attach(&mut self, k: Arc<Keep>) {
        let old = self.stock.take();
        let moved = old.as_ref().map(|old| {
            old.k.stop.store(true, Release);
            k.inherit(&old.k)
        });
        self.write();
        k.writes.store(self.load == api::Load::Download, Release);
        k.calm.store(self.cx.pick.idle, Relaxed);
        let _ = self.disk.tx.send(Job::Keep(k.clone()));
        // После смены: иначе прежний вычеркнул бы эти куски из карты, а новый возьмёт из неё те, что целы.
        for p in moved.into_iter().flatten() {
            if self.filed[p] {
                self.forget(p);
            }
        }
        self.stock = Some(Stock::start(&self.cx.sh, k, old));
        self.plan();
    }

    /// Диск сказал, какие куски лежат в файлах.
    fn adopt(&mut self, v: Vec<usize>) {
        let mut here = vec![false; self.filed.len()];
        v.iter().for_each(|p| here[*p] = true);
        for p in 0..here.len() {
            if self.filed[p] && !here[p] {
                self.forget(p);
            } else if here[p] && !self.filed[p] {
                let had = matches!(self.cx.pick.pieces[p], Piece::Done);
                if had {
                    self.filled -= self.cx.sh.size(p);
                }
                self.cx.pick.have(p);
                self.filed[p] = true;
                if !had {
                    self.tell_have(p);
                }
            }
        }
        self.cancel_done();
        self.write(); // эти блоки пришли раньше: пусть диск разберёт их до того, как возьмёт куски из файлов
        let _ = self.disk.tx.send(Job::Adopt(v));
        let _ = self.disk.tx.send(Job::Adopt(vec![]));
        self.unsorted = true;
    }

    /// Просьбы о кусках, которые уже есть.
    fn cancel_done(&mut self) {
        for q in self.peers.iter_mut().flatten() {
            for i in (0..q.queue.len()).rev() {
                if !self.cx.pick.missing(q.queue[i].piece as usize) {
                    q.cancel(i, &mut self.cx);
                }
            }
        }
    }

    /// `None` — перенести не вышло, но сам кусок цел.
    fn imported(&mut self, p: usize, ok: Option<bool>) {
        self.importing = false;
        if !matches!(self.cx.pick.pieces[p], Piece::Done) || self.filed[p] {
            return; // пока переносили, вытеснили
        }
        if ok == Some(true) {
            self.filed[p] = true;
            self.filled -= self.cx.sh.size(p);
            self.stored();
        } else if ok == Some(false) {
            self.forget(p); // испорчен
        }
    }

    /// В файлах прибавился кусок.
    fn stored(&self) {
        if let Some(s) = &self.stock {
            let _ = s.tx.send(Task::Done);
        }
    }

    /// Пишется или будет писаться в файлы, а не в кэш.
    fn bound(&self, p: usize) -> bool {
        self.stock.as_ref().is_some_and(|s| s.k.takes(p))
    }

    /// Недокачанный кусок не в кэше: пишется в файлы, хотя скачивание уже могло встать, или пойдёт туда.
    fn to_files(&self, p: usize) -> bool {
        self.cx.sh.is_filed(p) || self.bound(p)
    }

    /// Отдавать, не глядя, сколько отдали нам.
    fn generous(&self, w: &Wire) -> bool {
        w.generous || self.load == api::Load::Seed && !w.watched
    }

    /// Плееру этой раздачи пока ничего не нужно: запаса хватит на `secs` секунд или кэш набран.
    pub fn content(&self, secs: f64) -> bool {
        if self.places.iter().any(|p| p.preload || p.waits().is_some()) {
            return false;
        }
        match &self.film {
            Some(f) => !f.waiting && (f.bitrate.is_some_and(|b| f.ahead as f64 >= secs * b) || !self.hungry()),
            None => self.places.is_empty(),
        }
    }

    /// Впереди плеера скачано не меньше `secs` секунд фильма; раздачу не смотрят — тоже да. Набранный маленький кэш
    /// здесь не в счёт: из него брать нечего.
    pub fn rich(&self, secs: f64) -> bool {
        self.film.as_ref().is_none_or(|f| f.bitrate.is_some_and(|b| f.ahead as f64 >= secs * b))
    }

    fn tell_have(&mut self, p: usize) {
        let mut m = [0, 0, 0, 5, 4, 0, 0, 0, 0];
        m[5..].copy_from_slice(&(p as u32).to_be_bytes());
        self.peers.iter_mut().flatten().filter(|q| q.seated).for_each(|q| q.say(&m));
    }

    pub fn words(&self) -> usize {
        self.cx.sh.count().div_ceil(64)
    }

    /// О раздаче можно говорить соседям: описание есть, и автор не запретил (`private`, BEP 27).
    pub fn open_to_all(&self) -> bool {
        !self.cx.sh.info.is_empty() && !self.cx.sh.private
    }

    /// Есть кому качать.
    pub fn busy(&self) -> bool {
        !self.places.is_empty()
    }

    pub fn has_players(&self) -> bool {
        self.places.iter().any(|p| !p.preload)
    }

    /// Кто сейчас читает и предзагружает и сколько места каждому надо.
    pub fn see_places(&mut self, need: &mut Vec<u64>) {
        self.places.clone_from(&lock(&self.cx.sh.places));
        need.extend(self.places.iter().map(|p| p.need(self.cx.sh.piece_len)));
    }

    pub fn cut_preloads(&self, share: u64) {
        let pl = self.cx.sh.piece_len;
        let cut = |p: &&Arc<Place>| p.cut.fetch_min(share, Relaxed) >= pl && share < pl;
        if self.places.iter().filter(|p| p.loading()).filter(cut).count() > 0 {
            crate::log!("раздача {}: предзагрузка прервана, в кэше на неё нет места даже для одного куска", self.tor.hash);
        }
    }

    /// Сколько кусков с каждого края файла держим для плеера, если его доля кэша `share`.
    fn edge(&self, share: u64) -> u64 {
        // В памяти на оглавление места нет: у кусков по 16 МБ это была бы половина обычного кэша.
        let pl = self.cx.sh.piece_len;
        if self.cx.sh.dir.is_some() && share / 8 >= pl { self.keep_ends.min(share / 8).div_ceil(pl) } else { 0 }
    }

    /// Кто-то ждёт от нас блоков.
    pub fn giving(&self) -> bool {
        self.peers.iter().flatten().any(|p| p.reading > 0 || !p.asks.is_empty())
    }

    /// Дорога в сеть сменилась: прежние соединения шли по старой.
    pub fn drop_peers(&mut self) {
        self.peers.iter_mut().flatten().for_each(|p| (p.dead, p.quiet) = (true, true));
        self.dialer.all.values_mut().for_each(dial::Cand::forget);
    }

    /// Сменилось «только шифрованные» или порядок звонков. Включили первое — открытые соединения закрываем, и тем же
    /// адресам звоним заново.
    pub fn demand(&mut self, encrypt: bool, open: bool) {
        self.cx.encrypt = encrypt;
        for p in self.peers.iter_mut().flatten().filter(|p| encrypt && !p.encrypted()) {
            (p.dead, p.quiet) = (true, true);
            if let Some(c) = self.dialer.all.get_mut(&p.addr).filter(|_| p.call) {
                c.forget();
            }
        }
        self.dialer.demand(encrypt, open);
    }

    /// uTP выключили: его пакетов больше не слушаем.
    pub fn drop_utp(&mut self) {
        self.peers.iter_mut().flatten().filter(|p| matches!(p.via, Via::Utp(_))).for_each(|p| p.dead = true);
    }

    /// Место для ещё одного соединения.
    pub fn place(&mut self, p: Peer) -> usize {
        match self.peers.iter().position(|p| p.is_none()) {
            Some(i) => {
                self.peers[i] = Some(p);
                i
            }
            None => {
                self.peers.push(Some(p));
                self.peers.len() - 1
            }
        }
    }

    pub fn room(&self) -> bool {
        self.peers.iter().flatten().filter(|p| p.seated || !p.call).count() < self.seats.max + 20
    }

    /// Мы дозвонились: второе соединение с тем же адресом больше не нужно.
    pub fn connected(&mut self, i: usize) {
        let Some(p) = self.peers[i].as_mut().filter(|p| !p.dead) else { return };
        p.connected(&self.cx);
        let addr = p.addr;
        for (k, p) in self.peers.iter_mut().enumerate() {
            if let Some(p) = p.as_mut().filter(|p| k != i && p.addr == addr && matches!(p.stage, Stage::Connecting)) {
                (p.dead, p.quiet) = (true, true);
            }
        }
    }

    /// Всё, что надо делать на каждом круге: новые пиры, ответы диска, снятые запросы, переезды плееров.
    pub fn step(&mut self, w: &mut Wire) {
        #[cfg(test)]
        match crate::tests::fall(self.cx.port, self.cx.ih, &["раздача", "диск"]) {
            Some("диск") => drop(self.disk.tx.send(Job::Fall)),
            Some(_) => panic!("сбой раздачи для проверки"),
            None => {}
        }
        self.cx.now = w.now;
        // Кого-то ждут, а качать почти не у кого.
        let wanted = self.busy() || self.loading() || self.cx.meta.is_some() && self.tor.asking.load(Relaxed) > 0;
        self.search.hungry = wanted && Seats::taken(&self.peers) < FEW_PEERS;
        self.search.private = self.cx.sh.private;
        self.search.step(&mut w.mail, w.now);
        self.greet(w);
        self.results(w);
        self.mind_files();
        for r in std::mem::take(&mut self.cx.cancel) {
            for q in self.peers.iter_mut().flatten() {
                if let Some(i) = q.queue.iter().position(|x| *x == r) {
                    q.cancel(i, &mut self.cx);
                }
            }
        }
        self.find_lost();
        // Блоки, накопленные на запись, могут быть теми, которых ждёт плеер, а других может и не прийти.
        if w.now - self.t_disk > 100_000 && self.places.iter().any(|p| p.waits().is_some()) {
            self.write();
            let _ = self.disk.tx.send(Job::Blocks(vec![]));
        }
        self.look_after_players(w);
    }

    fn greet(&mut self, w: &mut Wire) {
        for i in 0..self.peers.len() {
            let Some(p) = self.peers[i].as_ref().filter(|p| p.fresh && !p.dead) else { continue };
            // Порт у звонящего каждый раз новый, поэтому такого узнаём по одному IP: и кто уже был у нас, и кому
            // звоним мы сами. Соседи за одним IP сойдут за одного.
            let (from, caller) = (origin(p, &self.dialer), SocketAddr::new(p.ip(), 0));
            let was = if from == Origin::Incoming {
                self.met.0.iter().any(|a| a.ip() == p.ip())
            } else {
                self.met.0.contains(&p.addr) || self.met.0.contains(&caller)
            };
            if !was && self.met.0.len() < MET {
                self.met.0.insert(if from == Origin::Incoming { caller } else { p.addr });
                self.met.1[from as usize] += 1;
            }
            let (ip, id) = (p.ip(), p.id);
            let same = |q: &Option<Peer>| q.as_ref().is_some_and(|q| q.seated && !q.dead && q.ip() == ip && q.id == id);
            let old = self.peers.iter().position(same);
            // Этот же пир уже с нами. Прежнее соединение не подтверждает отправленного — верим новому, иначе прежнему.
            // Одиночное молчание по uTP не проверяем, поэтому там хватает и того, что отправленное не подтверждено.
            let stuck = |q: &Peer| match q.via {
                Via::Utp(c) => w.utp.unanswered(c, w.now) > QUIET,
                _ => q.probed != 0 && w.now - q.probed > QUIET && silence(q, w).is_some_and(|s| s > QUIET),
            };
            let known = old.and_then(|k| self.peers[k].as_ref()).is_some_and(|q| !stuck(q));
            if known || self.holds() || self.seats.crowded(&self.peers, i) {
                if let Some(p) = self.peers[i].as_mut() {
                    p.dead = true;
                }
                continue;
            }
            if let Some(q) = old.and_then(|k| self.peers[k].as_mut()) {
                q.dead = true;
            }
            let limit = self.limit(w);
            self.seats.admit(i, &mut self.peers, &self.cx.pick, &mut w.mem, limit, w.now);
        }
    }

    fn results(&mut self, w: &mut Wire) {
        while let Ok(o) = self.disk.rx.try_recv() {
            match o {
                Out::Restored(v) => self.restored(v),
                Out::Checked(c) => self.checked(c, w),
                Out::Read(q, data) => self.answer(q, data),
                Out::Duration(at, head) => {
                    if let (Some(f), Some(head)) = (self.film.as_mut().filter(|f| f.look == at), head) {
                        f.found(head);
                    }
                }
                Out::Imported(p, ok) => self.imported(p, ok),
                Out::Failed(p, None) => self.forget(p),
                Out::Failed(p, Some(e)) => {
                    if w.now >= self.disk_rest {
                        crate::log!("кэш не пишется, повтор через 5 с: {e}");
                    }
                    self.disk_rest = w.now + DISK_REST;
                    if e.kind() == io::ErrorKind::StorageFull {
                        self.squeeze = w.now + 60 * SEC;
                    }
                    self.forget(p);
                }
            }
        }
    }

    fn checked(&mut self, c: Checked, w: &mut Wire) {
        if !matches!(self.cx.pick.pieces[c.piece], Piece::Written(_)) {
            return; // ответ о попытке, от которой уже отказались
        }
        let from = if c.ok { self.cx.pick.verified(c.piece) } else { self.cx.pick.lose(c.piece) };
        for ip in self.blame.checked(&c, from) {
            if w.mem.strike(ip) {
                crate::log!("пир {ip} присылал испорченные блоки, больше не подключаем");
                self.peers.iter_mut().flatten().filter(|p| p.ip() == ip).for_each(|p| p.dead = true);
            }
        }
        if !c.ok {
            // Сразу, пока кусок не раздали тем же пирам.
            self.part_the_guilty(w.now);
            self.peers.iter_mut().flatten().for_each(|q| q.unwelcome(c.piece));
            self.bad += 1;
            return;
        }
        self.good += 1;
        if c.filed {
            self.filed[c.piece] = true;
            self.stored();
        } else {
            self.filled += self.cx.sh.size(c.piece);
            if self.bound(c.piece) {
                self.import.push(c.piece);
            }
        }
        self.tell_have(c.piece);
    }

    fn answer(&mut self, q: Ask, data: Vec<u8>) {
        let Some(p) = self.peers[q.peer].as_mut().filter(|p| p.serial == q.serial) else { return };
        p.reading -= 1;
        if !p.open || data.is_empty() {
            p.refuse(&q);
            return;
        }
        let mut m = (data.len() as u32 + 9).to_be_bytes().to_vec();
        m.push(7);
        m.extend_from_slice(&q.piece.to_be_bytes());
        m.extend_from_slice(&q.begin.to_be_bytes());
        m.extend_from_slice(&data);
        p.say(&m);
        p.gave += data.len() as u64;
        p.sent.add_many(data.len() as u32, self.cx.now);
        self.up.add_many(data.len() as u32, self.cx.now);
        self.written += data.len() as u64;
        self.blocks_out += 1;
    }

    /// Кусок больше не нужен или не записался: забыть его и снять запросы.
    fn forget(&mut self, p: usize) {
        if let Piece::Done = self.cx.pick.pieces[p]
            && !std::mem::take(&mut self.filed[p])
        {
            self.filled -= self.cx.sh.size(p);
        }
        for q in self.peers.iter_mut().flatten() {
            for i in (0..q.queue.len()).rev().filter(|&i| q.queue[i].piece == p as u32).collect::<Vec<_>>() {
                q.cancel(i, &mut self.cx);
            }
            q.unwelcome(p);
        }
        self.cx.pick.lose(p);
        // Сначала то, что уже отдано диску, иначе удалённый кусок появился бы снова.
        self.write();
        let _ = self.disk.tx.send(Job::Drop(p));
    }

    fn write(&mut self) {
        self.cx.urgent = false;
        self.t_disk = self.cx.now;
        if !self.cx.done.is_empty() {
            self.cx.sh.unsaved.fetch_add(self.cx.done.len(), Relaxed);
            let _ = self.disk.tx.send(Job::Blocks(std::mem::take(&mut self.cx.done)));
        }
    }

    /// Готовый кусок, файла которого больше нет: кэш стёрли мимо нас. Качаем заново.
    fn find_lost(&mut self) {
        if self.reading {
            return; // о куске ещё не знаем, забыть его нельзя
        }
        let lost = std::mem::take(&mut *lock(&self.cx.sh.lost));
        for p in lost {
            if matches!(self.cx.pick.pieces[p], Piece::Done) {
                self.forget(p);
            }
        }
    }

    /// Окна вокруг плееров и второй источник для тех, кто стоит.
    fn look_after_players(&mut self, w: &mut Wire) {
        let pl = self.cx.sh.piece_len;
        let at: Vec<(u64, u64)> = self.places.iter().map(|p| (p.id, p.at.load(Relaxed) / pl)).collect();
        // Плеер ушёл — окна остаются: перемотка закрывает одно соединение и открывает другое.
        if !at.is_empty() && (at != self.at || w.resized) {
            self.at = at;
            // Вперёд — хотя бы на кусок: иначе в начале куска окно кончалось бы вместе с ним.
            let (back, ahead, kept) = split(w.share, w.set.read_ahead, self.film.as_ref().and_then(|f| f.bitrate));
            let ahead = ahead.max(pl);
            // Окно цепляет куски с обоих концов, а края файла лежат сверх него: считаем целыми кусками.
            // Меньше двух кусков плееру нельзя: он вставал бы на каждой границе.
            let room = (w.share / pl).saturating_sub(2 * self.edge(w.share)).max(2);
            let v = self.places.iter().filter_map(|p| {
                if p.loading() {
                    let (first, next) = p.part(pl);
                    return (first < next).then(|| Window { begin: first as usize, at: first as usize, end: next as usize - 1 });
                }
                let off = p.at.load(Relaxed);
                // После старта и перемотки позади ещё пусто: место, которое там понадобится потом, пока идёт вперёд.
                let past = if kept { back.min(off.saturating_sub(p.origin.load(Relaxed))) } else { back };
                let (b, e) = (off.saturating_sub(past).max(p.lo), (off + ahead + back - past).min(p.hi.max(1) - 1));
                let (at, end) = (off / pl, e.max(off) / pl);
                let begin = (b / pl).max((end + 1).saturating_sub(room)).min(at);
                let end = end.min(begin + room - 1);
                p.first.store(begin, Relaxed);
                p.last.store(end, Relaxed);
                Some(Window { begin: begin as usize, at: at as usize, end: end as usize })
            });
            self.cx.pick.set_windows(v.collect());
            self.cancel_unwanted();
            self.few = scarce(&mut self.peers, &self.cx.pick, w.now);
        }
        for i in 0..self.places.len() {
            let Some((id, at, whole)) = self.stuck(&self.places[i]) else { continue };
            if self.hedged.due(id, self.seats.lim.hedge, w.now) && !self.disk_busy(w.now) {
                // Предел скорости берём вперёд, но не больше, чем он потом вычтет. Предзагрузка у того, кто
                // уже смотрит, в долг не берёт.
                let debt = if self.places[i].loading() && w.watched { 0.0 } else { net::ahead(self.speed.min(w.limit)) };
                let (room, was) = ((self.tokens + self.cx.refund as f64).min(w.spare) + debt, self.cx.refund);
                let start = self.places[i].starting(at);
                hedge(&mut self.peers, &mut self.cx, &self.seats.lim, at, whole, start, room as usize);
                w.spare -= (was - self.cx.refund) as f64;
            }
        }
    }

    /// Диск отказал или не успевает: новых блоков не просим.
    fn disk_busy(&self, now: u64) -> bool {
        self.reading || now < self.disk_rest || self.cx.sh.unsaved.load(Relaxed) > UNSAVED
    }

    /// Кто ждёт, какого места и нужен ли ему весь кусок. Предзагрузку тоже ждут: без неё пульт не начнёт показ.
    fn stuck(&self, p: &Place) -> Option<(u64, u64, bool)> {
        if !p.loading() {
            return p.waits().map(|at| (p.id, at, p.safe));
        }
        let (first, next) = p.part(self.cx.sh.piece_len);
        let lack = (first..next).find(|&i| self.cx.pick.missing(i as usize))?;
        Some((p.id, lack * self.cx.sh.piece_len, true))
    }

    /// Человек ждёт прямо сейчас: плеер стоит, идёт предзагрузка или запрос ждёт описания раздачи.
    fn awaited(&self) -> bool {
        if self.cx.meta.is_some() { self.tor.asking.load(Relaxed) > 0 } else { self.places.iter().any(|p| self.stuck(p).is_some()) }
    }

    /// Раздача запросов; `tokens` — сколько блоков разрешает лимит скорости.
    pub fn request(&mut self, tokens: &mut f64, w: &Wire) {
        if self.places.is_empty() && !self.loading() || self.cx.meta.is_some() || self.disk_busy(w.now) {
            return;
        }
        // Предел скачивания исчерпан, а плееру ничего не нужно.
        if self.places.is_empty() && self.cx.pick.far_left == 0 && self.cx.pick.lead == 0 {
            return;
        }
        self.cx.pick.settle();
        // сначала медленные: их доля мала, а оставшись без запросов, они потом не успевают за секунду
        let ready = |p: &&mut Peer| p.giving() && p.some && p.queue.len() <= p.low;
        let mut order: Vec<(u32, usize)> = vec![];
        for (i, p) in self.peers.iter_mut().enumerate() {
            order.extend(p.as_mut().filter(ready).map(|p| (p.recent.per_sec(w.now) as u32, i)));
        }
        order.sort_unstable();
        for (_, k) in order {
            if *tokens < 1.0 {
                return;
            }
            let Some(p) = self.peers[k].as_mut() else { continue };
            let from = p.queue.len();
            let room = p.plan.size(&mut p.recent, w.now).min(p.reqq).max(2).saturating_sub(from);
            if room == 0 {
                continue;
            }
            let want = Want { have: &p.have, ip: p.addr.ip(), n: room.min(*tokens as usize), now: w.now };
            let n = self.cx.pick.take(want, &self.few, &mut p.queue);
            *tokens -= n as f64;
            if n > 0 {
                p.send_from(from, &self.cx);
            }
            if *tokens >= 1.0 {
                p.low = p.queue.len() / 2;
            }
        }
    }

    /// Раз в 0,1 с: просроченное, звонки, описание раздачи.
    pub fn slow(&mut self, w: &mut Wire) {
        self.cx.pick.expire(w.now);
        // кто не дозвонился или не поздоровался вовремя; кому давно ничего не говорили
        let patience = self.dialer.patience(self.late, &w.mem, w.now);
        let nobody = Seats::taken(&self.peers) == 0;
        if !nobody || !self.busy() {
            self.cut = 0;
        }
        // Связь пропала — не ждём, пока у плеера кончится запас.
        let alone = nobody && (self.awaited() || self.cut != 0 && w.now - self.cut < CUT);
        // Звать больше некого, а по TCP уже отказали: ответа по uTP ждём не 15 с, а до повтора.
        let hasty = alone && w.set.tcp && !self.dialer.next_ready(&w.mem, w.now);
        let tcp = |p: &&Peer| hasty && p.call && !p.dead && matches!(p.via, Via::Tcp(_));
        let tcp: HashSet<SocketAddr> = self.peers.iter().flatten().filter(tcp).map(|p| p.addr).collect();
        for p in self.peers.iter_mut().flatten().filter(|p| !p.dead) {
            let limit = match p.stage {
                Stage::Connecting if hasty && p.call && matches!(p.via, Via::Utp(_)) && !tcp.contains(&p.addr) => patience.min(dial::AGAIN),
                Stage::Connecting | Stage::Proxy(..) => patience,
                _ => self.seats.lim.handshake,
            };
            if !p.reached && w.now - p.born > limit {
                p.dead = true;
            } else if p.seated && w.now - p.said > 100 * SEC {
                p.say(&[0; 4]);
            }
            p.ask_again(&mut self.cx);
        }
        self.check_road(w);
        self.dialer.add_named(self.search.found.drain(..).zip(self.search.named.drain(..)));
        for a in self.cx.nodes.drain(..) {
            self.search.hint(ts_sys::net::plain(a), &mut w.mail);
        }
        // Соседей по адресу «эта машина» пиры знать не могут.
        self.dialer.rumors(self.cx.found.drain(..).map(ts_sys::net::plain).filter(|a| !a.ip().is_loopback()));
        let start = self.places.iter().any(|p| self.stuck(p).is_some_and(|(_, at, _)| p.starting(at)));
        self.crawl.step(&mut self.peers, &mut self.cx, start);
        self.fit_seats(w);
        self.call(alone, w);
        self.describe(w);
        if w.now - self.t_open >= SEC {
            self.t_open = w.now;
            self.choose_whom_to_serve(w);
        }
        if w.now - self.t_good >= 20 * SEC {
            self.t_good = w.now;
            for p in self.peers.iter_mut().flatten().filter(|p| p.seated) {
                if p.speed.per_sec(w.now).is_some_and(|v| v * BLOCK as f64 >= self.seats.lim.good_speed) {
                    w.mem.mark_good(p.ip(), p.listens());
                }
            }
        }
    }

    /// Просим, а в ответ тишина: то ли пир занят, то ли перезапустился роутер или VPN и старое соединение ведёт в никуда.
    /// Сам TCP понял бы это минут через пятнадцать. Живых не рвём, сколько бы ни молчали (№10, №58): шлём пустое сообщение,
    /// его подтвердит система на той стороне. Уходят только те, от кого и подтверждений нет.
    /// По uTP подтверждает сама программа: замерла она на полминуты — и подтверждать некому, хотя дорога цела. Поэтому
    /// такого пира проверяем, только пока молчат все сразу: это и есть обрыв.
    fn check_road(&mut self, w: &Wire) {
        let now = self.cx.now;
        let old = |p: &Peer| now - p.heard > QUIET;
        let here = || self.peers.iter().flatten().filter(|p| p.seated && !p.dead);
        // Молчат все — проверяем и тех, кого не просили: они не дают качать, а дорога у всех одна.
        let hush = here().all(old);
        let all = hush && here().any(|p| !p.queue.is_empty());
        for p in self.peers.iter_mut().flatten().filter(|p| p.seated && !p.dead) {
            if !hush && matches!(p.via, Via::Utp(_)) {
                p.probed = 0;
                continue;
            }
            if p.probed == 0 {
                if !old(p) || !all && p.queue.is_empty() {
                    continue;
                }
                p.probed = now;
            }
            let silence = silence(p, w);
            if silence.is_some_and(|s| s < now - p.probed) {
                p.probed = 0; // подтвердил уже после начала проверки: жив
            } else if silence.is_some() && now - p.probed >= NO_ROAD {
                (p.dead, p.lost) = (true, true);
            } else if now - p.said > QUIET {
                p.say(&[0; 4]);
            }
        }
    }

    /// Скольким звонить сразу. Места почти заняты — не больше `FEW_CALLS`: ради одного места сотня звонков ни к чему.
    fn calls(&self, w: &Wire) -> usize {
        let half = w.set.tuning.half_open.max(1);
        if Seats::taken(&self.peers) * 10 < self.seats.max * 9 { half } else { half.min(dial::FEW_CALLS) }
    }

    /// На слабой раздаче мест больше, при большом запасе — снова обычное число: работающих не отключаем.
    fn fit_seats(&mut self, w: &Wire) {
        // Есть кого взять: адрес, по которому не звонили, или пир, которому только что отказали.
        let more = || w.now - self.seats.refused < 5 * SEC || self.dialer.next_ready(&w.mem, w.now);
        let full = Seats::taken(&self.peers) >= self.seats.max && more();
        let clock = unix();
        let mut players = self.places.iter().filter(|p| !p.preload).peekable();
        let player = if self.film.is_none() {
            Player::Gone
        } else if players.peek().is_none() {
            Player::Away
        } else if players.any(|p| fresh(p, clock)) {
            Player::Reads
        } else {
            Player::Paused
        };
        let film = self.film.as_ref();
        let s = Sight {
            player,
            waits: self.places.iter().any(|p| p.waits().is_some()),
            speed: self.down.per_sec(w.now),
            limit: self.speed.min(w.limit),
            bitrate: film.and_then(|f| f.bitrate),
            ahead: film.map_or(0, |f| f.ahead),
            room: player == Player::Reads && self.hungry(),
            full,
            tired: w.strain.on(),
        };
        if let Some(n) = self.limit.step(&s, w.now) {
            crate::log!("раздача {}: мест для пиров теперь {n}", self.tor.hash);
        }
        self.seats.max = self.limit.now();
    }

    /// Впереди плееров не скачано больше двух кусков и трёх секунд фильма. Меньше бывает и при полном кэше: плеер идёт
    /// вперёд, и окно всё время захватывает новые куски.
    fn hungry(&self) -> bool {
        let film = self.film.as_ref().and_then(|f| f.bitrate).map_or(0.0, |b| 3.0 * b / self.cx.sh.piece_len as f64);
        let n = 3 + film as usize;
        self.cx.pick.window(n).count() == n
    }

    /// Запаса хватит, чтобы качать медленнее. Маленький кэш, который набран целиком, — тоже запас.
    pub fn stocked(&self) -> bool {
        let film = self.film.as_ref().filter(|f| !f.waiting);
        film.is_some_and(|f| f.bitrate.is_some_and(|b| f.ahead as f64 >= STOCK * b || !self.hungry()))
    }

    /// Не быстрее `k` битрейтов, если есть запас.
    pub fn ease(&mut self, k: f64) {
        if self.stocked()
            && let Some(b) = self.film.as_ref().and_then(|f| f.bitrate)
        {
            self.speed = self.speed.min(k * b);
        }
    }

    /// Фильм открыт, хотя бы плеер и переоткрывал соединение.
    pub fn showing(&self) -> bool {
        self.film.is_some()
    }

    pub fn usual_seats(&mut self, n: usize) {
        if n == self.limit.usual() {
            return;
        }
        self.limit = Limit::new(n);
        self.seats.max = n;
    }

    /// `alone` — не подключён никто, а человек ждёт.
    fn call(&mut self, alone: bool, w: &mut Wire) {
        let proxy = w.proxy.clone().filter(|p| p.for_peers());
        self.dialer.ours = w.ours().filter(|_| proxy.is_none());
        // Через прокси молчит он сам, а не пир: лишние соединения ему только мешают.
        let rush = self.rush.on(self.busy() || self.loading(), w.now) && proxy.is_none();
        let (mut busy, late) = dial::calling(&self.peers, rush, w.now);
        // Начало просмотра кончилось, а молчащие остались: лишними они быть не перестали.
        self.late = (busy.len() + late.len()).saturating_sub(self.calls(w));
        let limit = self.limit(w);
        let half = if self.holds() {
            0
        } else if Seats::taken(&self.peers) < self.seats.max {
            self.calls(w)
        } else if busy.is_empty()
            && late.is_empty()
            && (self.busy() || self.loading())
            && self.dialer.next_ready(&w.mem, w.now)
            && self.seats.worst(&mut self.peers, &self.cx.pick, limit, w.now).is_some()
        {
            // Больше, чем разрешено звонить сразу, не зовём и ради проверки.
            self.seats.lim.trials.min(self.calls(w))
        } else {
            0
        };
        // Адрес самого прокси ещё не узнали — звонить пока некуда.
        let gate = proxy.as_ref().map(|p| p.at(&w.helpers));
        if gate == Some(None) {
            return;
        }
        while busy.len() < half && busy.len() + late.len() < dial::WAITING * half {
            let next = self.dialer.next(&w.mem, w.now);
            // Половину очереди оставляем новым адресам: лишним попыткам молчащих она не нужна.
            let again = alone && busy.len() < half.div_ceil(2) && busy.len() + late.len() < half;
            let next = next.or_else(|| if again { self.dialer.again(&w.mem, w.now) } else { None });
            let Some((addr, plain, only_utp)) = next else { break };
            busy.insert(addr);
            let mut any = false;
            let knock = proxy.as_ref().map(|p| Knock::new(p, To::Ip(addr)));
            let unfit = matches!(knock, Some(None)); // такой адрес этому прокси не назвать
            let call = || ts_sys::net::dial(gate.flatten().unwrap_or(addr), self.dialer.ours);
            let tcp = (w.set.tcp && !(only_utp && w.set.utp) && !unfit).then(call);
            // Назначенного адреса сейчас нет: пир ни при чём, и по uTP с него тоже не уйти.
            if self.dialer.ours.is_some() && matches!(&tcp, Some(Err(e)) if e.kind() == io::ErrorKind::AddrNotAvailable) {
                self.dialer.later(addr, w.now);
                w.no_address();
                break;
            }
            if let Some(Ok(s)) = tcp {
                let i = self.place(Peer::calling(Via::Tcp(s), addr, self.words(), w.now, plain, knock.flatten()));
                if let Some(Peer { via: Via::Tcp(s), .. }) = &self.peers[i] {
                    w.poll.add(s, tag(self.slot, i), true);
                }
                any = true;
            }
            if w.set.utp {
                let c = w.utp.call(addr, w.now);
                let i = self.place(Peer::calling(Via::Utp(c), addr, self.words(), w.now, plain, None));
                w.own(c, tag(self.slot, i));
                any = true;
            }
            if !any && let Some(p) = proxy.as_ref().filter(|_| !unfit) {
                self.dialer.later(addr, w.now);
                p.lost();
                break;
            }
            if !any {
                self.dialer.gone(addr, false, false, false, w.now);
            }
        }
    }

    /// Описание раздачи: части просим у всех, кто назвал один размер, каждый размер собираем отдельно. Сложилось
    /// не то — дальше берём целиком у одного, потом у следующего. Кто молчит или врёт, того на время обходим.
    fn describe(&mut self, w: &Wire) {
        let Some(m) = &mut self.cx.meta else { return };
        let now = w.now;
        let offers = |p: &Peer| p.seated && !p.dead && p.meta_id != 0 && p.meta_size > 0;
        // Все места заняты, а этот описания так и не предложил или подвёл: пусть попробует следующий.
        if Seats::taken(&self.peers) >= self.seats.max {
            let idle = |p: &&mut Peer| p.seated && !p.dead && (!offers(p) || p.meta_fails > 0) && now - p.joined > SILENT;
            if let Some(p) = self.peers.iter_mut().flatten().filter(idle).max_by_key(|p| !offers(p)) {
                p.dead = true;
            }
        }
        // Размеры — сначала те, чьи пиры реже подводили и ждут дольше.
        let mut all: Vec<(u32, u64, usize)> =
            self.peers.iter().flatten().filter(|p| offers(p)).map(|p| (p.meta_fails, p.joined, p.meta_size)).collect();
        all.sort_unstable();
        let mut sizes: Vec<usize> = vec![];
        for (.., s) in all {
            if !sizes.contains(&s) {
                sizes.push(s);
            }
        }
        // Подвели все, кто назвал этот размер, — просим их снова: других может и не быть. Но если мест на все размеры
        // не хватает, сначала те, кто не подводил.
        let rested = |p: &Peer| offers(p) && now >= p.meta_rest;
        let fine: Vec<usize> = self.peers.iter().flatten().filter(|p| rested(p)).map(|p| p.meta_size).collect();
        let tight = sizes.len() > DRAFTS && !fine.is_empty();
        let knows = |p: &Peer| rested(p) || offers(p) && !tight && !fine.contains(&p.meta_size);
        if tight {
            sizes.retain(|s| fine.contains(s));
        }
        m.retain(|d| sizes.contains(&d.size));
        let crowd = sizes.len() > DRAFTS;
        for s in sizes {
            if m.len() < DRAFTS && m.iter().all(|d| d.size != s) {
                m.push(Draft::new(s, None, now));
            }
        }
        for d in m.iter_mut() {
            let mut who: Vec<&mut Peer> = self.peers.iter_mut().flatten().filter(|p| p.meta_size == d.size && knows(p)).collect();
            if d.only.is_some_and(|s| who.iter().all(|p| p.serial != s)) {
                *d = Draft::new(d.size, None, now); // того, у кого брали, уже нет
            }
            let whole = d.parts.iter().all(|p| p.is_some());
            if whole {
                let info = d.parts.iter().flatten().flatten().copied().collect::<Vec<u8>>();
                if sha1(&[&info]) == self.cx.ih {
                    return self.described(info, w.set.tuning.repeat_after.as_millis() as u64, now);
                }
            }
            // У одного просим только его, и поспешить некому: ждём дольше.
            let patience = if d.only.is_some() { 2 * META_WAIT } else { META_WAIT };
            let (age, silent) = (now - d.began, now - d.moved > patience);
            // Кто подводил, тому и порог ниже: он мог быть просто медленным.
            let least = if crowd { META_RATE.max(d.size as u64 / META_FULL) } else { META_RATE };
            let rate = least >> who.iter().map(|p| p.meta_fails).min().unwrap_or(0).min(6);
            let got = d.parts.iter().flatten().map(|p| p.len() as u64).sum::<u64>();
            // Тянет время, присылая по части, а место в сборке или в очереди нужно другим.
            let slow = age > 2 * META_WAIT && got * SEC < rate * age && (crowd || d.only.is_some() && who.len() > 1);
            if whole || silent || slow || age > META_ALL {
                let sole = who.len() == 1;
                for p in who.iter_mut() {
                    if sole || d.only == Some(p.serial) || d.only.is_none() && silent && p.meta_asks > 0 || slow && crowd {
                        (p.meta_rest, p.meta_fails) = (now + META_REST, p.meta_fails + 1);
                        // Промолчавший мог просто не успеть: его ответ ещё пригодится.
                        p.meta_asks *= silent as u32;
                    }
                }
                // Промолчали не все — просим сразу у остальных. Все — у одного, и ждём: медленных перебирали бы без конца.
                let one = whole || age > META_ALL || d.only.is_some() || who.iter().all(|p| p.meta_fails > 0);
                let next = who.iter().min_by_key(|p| (p.meta_rest > now, p.meta_fails)).filter(|_| one).map(|p| p.serial);
                *d = Draft::new(d.size, next, now);
            }
            who.retain(|p| d.only.is_none_or(|s| s == p.serial));
            who.sort_by_key(|p| p.meta_asks); // сначала те, кто отвечает
            let mut k = 0;
            for p in who {
                for _ in 0..4 {
                    while k < d.parts.len() && (d.parts[k].is_some() || now - d.asked[k].0 < 2 * SEC) {
                        k += 1;
                    }
                    if k < d.parts.len() {
                        d.asked[k] = (now, p.serial);
                        p.meta_asks += 1;
                        p.say(&ext(p.meta_id, &ask_meta(k)));
                    }
                }
            }
        }
    }

    pub fn described(&mut self, info: Vec<u8>, repeat: u64, now: u64) {
        self.cx.meta = None;
        let Some(l) = Layout::new(&info) else {
            crate::log!("раздача {}: описание не разобрать или она слишком велика, закрыта", self.tor.hash);
            self.unfit = true;
            return;
        };
        let sh = Arc::new(Shared::new(self.cx.sh.dir.clone(), l, info.into()));
        self.cx.pick = Pick::new(sh.count(), sh.piece_len as usize, sh.total);
        self.cx.pick.repeat_after(repeat);
        self.peers.iter_mut().flatten().for_each(|p| p.learn(sh.count()));
        // Прежний поток закончит сам, как только уйдёт его очередь; новый его дождётся.
        let after = self.disk.thread.take().map(after);
        self.disk = Disk::start(&sh, after);
        self.reading = true;
        self.cx.sh = sh.clone();
        self.filed = vec![false; sh.count()];
        self.search.private = sh.private; // ответ трекера может прийти раньше следующего шага
        self.cx.now = now;
        self.tor.describe(sh);
        self.fresh = true;
    }

    fn choose_whom_to_serve(&mut self, w: &Wire) {
        let generous = self.generous(w);
        let cx = &self.cx;
        for p in self.peers.iter_mut().flatten().filter(|p| p.seated && !p.dead) {
            let fair = || {
                p.gave < p.useful * BLOCK as u64 + EXTRA
                    && (cx.pick.window(64).any(|x| bit(&p.have, x)) || cx.pick.loading() && cx.pick.useful(&p.have))
            };
            let ok = w.set.upload && p.likes && cx.meta.is_none() && (generous || fair());
            if ok != p.open {
                p.open = ok;
                p.say(&[0, 0, 0, 1, ok as u8]);
                std::mem::take(&mut p.asks).iter().for_each(|a| p.refuse(a));
            }
        }
    }

    /// Запаса много: новых пиров не берём и медленных не меняем, с нынешними не рвём. Ушло больше
    /// половины — берём, чтобы после перемотки было у кого качать.
    fn holds(&self) -> bool {
        !(self.filling && self.loading())
            && self.film.as_ref().is_some_and(|f| f.calm)
            && Seats::taken(&self.peers) >= self.seats.max.div_ceil(2)
    }

    /// Предел приёма этой раздачи, байт в секунду; 0 — его нет.
    fn limit(&self, w: &Wire) -> f64 {
        let v = self.speed.min(w.limit);
        if v.is_finite() { v } else { 0.0 }
    }

    /// Правил скорости больше нет.
    pub fn no_pace(&mut self, free: &api::Pace, now: u64) {
        self.pace(free, now);
        self.speed = f64::INFINITY;
    }

    /// Сколько качать этой раздаче по правилам, байт в секунду; `None` — её не смотрят.
    pub fn pace(&mut self, c: &api::Pace, now: u64) -> Option<f64> {
        let sh = self.cx.sh.clone();
        let clock = unix();
        let ahead = |p: &Arc<Place>| {
            let at = p.at.load(Relaxed);
            let from = (at / sh.piece_len) as usize;
            let lack = (from..sh.count()).find(|&i| !sh.is_done(i)).map_or(p.hi, |i| p.hi.min(i as u64 * sh.piece_len));
            ((p.lo, p.hi), Ahead { bytes: lack.saturating_sub(at), to_end: lack == p.hi })
        };
        let players = || self.places.iter().filter(|p| !p.preload);
        // Самый отстающий; все стоят на паузе — тот, кто читал последним.
        let slowest = players().filter(|p| fresh(p, clock)).map(ahead).min_by_key(|x| (x.1.to_end, x.1.bytes));
        let Some((file, a)) = slowest.or_else(|| players().max_by_key(|p| p.seen.load(Relaxed)).map(ahead)) else {
            if let Some(f) = self.film.as_ref().filter(|f| now - f.at < c.player_gap.as_micros() as u64) {
                // Плеер переоткрывает соединение. Если он ждал, предела не было: пока его нет, хватит первого правила.
                return Some(if f.speed.is_finite() { f.speed } else { pace::first(c) });
            }
            self.film = None;
            return self.busy().then(|| pace::first(c)); // предзагрузка
        };
        let f = match &mut self.film {
            Some(f) if f.file == file => f,
            f => f.insert(Film::new(file)),
        };
        let head = pace::HEAD.min(file.1 - f.look);
        if !f.asked && (f.look / sh.piece_len..(f.look + head).div_ceil(sh.piece_len)).all(|i| sh.is_done(i as usize)) {
            f.asked = true;
            let _ = self.disk.tx.send(Job::Duration(f.look, head as usize));
        }
        f.read(sh.given.load(Relaxed), now);
        if players().any(|p| p.waits().is_some()) {
            f.wait(a, now)
        } else {
            f.step(c, a, self.down.per_sec(now), now)
        }
        if f.calm {
            self.seats.calm_until = now + KEEP_CALM;
        }
        if let Some(s) = f.news() {
            crate::log!("раздача {}: {s}", self.tor.hash);
        }
        Some(f.speed)
    }

    /// Раз в 0,5 с: редкие куски и спорные пиры.
    pub fn half(&mut self, w: &Wire) {
        self.few = scarce(&mut self.peers, &self.cx.pick, w.now);
        if !self.blame.idle() || !self.cx.pick.avoid.is_empty() || !self.cx.pick.only.is_empty() {
            self.part_the_guilty(w.now);
        }
    }

    /// Кого о каких кусках не просить, пока спор о них не решён.
    fn part_the_guilty(&mut self, now: u64) {
        let v = self.blame.avoid(&mut self.peers, &self.cx.pick, now);
        (self.cx.pick.avoid, self.cx.pick.only) = (v.avoid, v.only);
        for p in v.anew {
            if matches!(self.cx.pick.pieces[p], Piece::Open(_)) {
                self.forget(p);
            }
        }
    }

    /// Сколько места раздача займёт с недокачанными кусками.
    pub fn held(&self) -> u64 {
        let open = |p: &Piece| matches!(p, Piece::Open(_) | Piece::Written(_));
        self.filled
            + self
                .cx
                .pick
                .pieces
                .iter()
                .enumerate()
                .filter(|(i, p)| open(p) && !self.to_files(*i))
                .map(|(i, _)| self.cx.sh.size(i))
                .sum::<u64>()
    }

    /// Освобождает `over` байт: сначала готовое, самое давнее, вне окон и не с краёв файла. Возвращает, сколько вышло.
    pub fn evict(&mut self, over: u64, w: &Wire) -> u64 {
        let pl = self.cx.sh.piece_len;
        let edge = self.edge(w.share);
        let near = |p: usize| {
            if self.next.has(p) {
                return true;
            }
            let p = p as u64;
            self.places.iter().filter(|x| !x.preload).any(|x| {
                let (lo, hi) = (x.lo / pl, x.hi.div_ceil(pl));
                (lo..lo + edge).contains(&p) || (hi.saturating_sub(edge)..hi).contains(&p)
            })
        };
        let pick = &self.cx.pick;
        let done = |p: usize| matches!(pick.pieces[p], Piece::Done);
        let files = |p: &usize| self.filed[*p] || self.to_files(*p) && !done(*p);
        let idle = self.places.is_empty();
        let free =
            |p: &usize| !files(p) && (idle || !pick.held(*p) && !near(*p)) && (done(*p) || matches!(pick.pieces[*p], Piece::Open(_)));
        let mut v: Vec<usize> = (0..pick.pieces.len()).filter(free).collect();
        v.sort_by_key(|&p| (!done(p), self.cx.sh.used[p].load(Relaxed)));
        let mut freed = 0;
        for p in v {
            if freed >= over {
                break;
            }
            freed += self.cx.sh.size(p);
            self.forget(p);
        }
        freed
    }

    /// Отдача чужим, отправка накопленного и уборка ушедших.
    pub fn serve(&mut self, w: &mut Wire) {
        let generous = self.generous(w);
        for i in 0..self.peers.len() {
            let Some(p) = self.peers[i].as_mut() else { continue };
            if !p.asks.is_empty() && p.open && !p.dead {
                let backlog = match p.via {
                    Via::Utp(c) => w.utp.backlog(c),
                    Via::Tcp(_) => p.out.len(),
                };
                while p.reading < 4 && backlog < 64 << 10 && w.up_room > 0.0 && (generous || p.gave < p.useful * BLOCK as u64 + EXTRA) {
                    let Some(q) = p.asks.pop_front() else { break };
                    w.up_room -= q.len as f64;
                    p.reading += 1;
                    let _ = self.disk.tx.send(Job::Read(Ask { peer: i, ..q }));
                }
            }
            if p.dirty && !p.dead {
                p.said = w.now;
                w.send(p, tag(self.slot, i));
            }
            if p.dead
                && let Some(p) = self.peers[i].take()
            {
                self.gone(p, w);
            }
        }
        if !self.cx.done.is_empty() && (self.cx.urgent || self.cx.done.len() >= 32 || w.now - self.t_disk > 50_000) {
            self.write();
        }
    }

    fn gone(&mut self, p: Peer, w: &mut Wire) {
        let (tcp, no_utp) = (matches!(p.via, Via::Tcp(_)), !w.set.utp && matches!(p.via, Via::Utp(_))); // выключили на ходу
        let (no_proxy, listens) = (p.no_proxy(), p.listens());
        // У uTP свой срок, и он мог выйти раньше нашего.
        let lost = p.lost || matches!(p.via, Via::Utp(c) if w.utp.unanswered(c, w.now) > QUIET);
        // Раньше остального: что бы ни случилось дальше, соединение без хозяина не останется.
        w.hang_up(p.via);
        let other = self.peers.iter().flatten().any(|q| q.call && !q.dead && q.addr == p.addr);
        if (no_proxy || no_utp) && !p.quiet {
            if !other {
                self.dialer.later(p.addr, w.now);
            }
            if let Some(x) = w.proxy.as_ref().filter(|_| no_proxy) {
                x.lost();
            }
        } else if p.call && !p.quiet && !other {
            // Не дождались рукопожатия мы сами — это не отказ.
            let refused = matches!(p.stage, Stage::Crypt(..) | Stage::Hello(_)) && w.now - p.born < self.seats.lim.handshake.min(6 * SEC);
            // Промолчал в ответ на открытое приветствие: его мог съесть провайдер. Прежде чем отступить, пробуем с шифром.
            let refused = refused || p.plain && matches!(p.stage, Stage::Hello(_)) && self.dialer.untried(&p.addr);
            self.dialer.gone(p.addr, p.reached, refused, w.set.utp && tcp, w.now);
        }
        if lost && p.seated && !p.quiet && !other {
            if listens != 0 {
                let a = SocketAddr::new(p.addr.ip(), listens); // звонил он сам — теперь позвоним мы
                self.dialer.add_from(Origin::Incoming, [a]);
                self.dialer.at_once(a, w.now);
            }
            if self.cut == 0 && self.busy() && Seats::taken(&self.peers) == 0 {
                self.cut = w.now;
                crate::log!("раздача {}: связь с пирами пропала, звоним заново", self.tor.hash);
            }
        }
        for r in p.queue {
            self.cx.refund += 1;
            self.cx.pick.give_back(r);
        }
    }

    /// Раз в 0,25 с: счётчики, предзагрузка, журнал пауз.
    pub fn stats(&mut self, w: &Wire) {
        let (now, sh) = (w.now, self.cx.sh.clone());
        self.down.add_many((self.cx.useful + self.cx.wasted * BLOCK as u64 - self.counted) as u32, now);
        self.counted = self.cx.useful + self.cx.wasted * BLOCK as u64;
        let whole = |(first, next): (u64, u64)| (first..next).all(|p| sh.is_done(p as usize));
        if self.places.iter().any(|p| p.loading() && whole(p.part(sh.piece_len))) {
            let mut v = lock(&sh.places);
            v.retain(|p| !p.loading() || !whole(p.part(sh.piece_len)));
            if !v.iter().any(|p| p.loading()) {
                drop(v);
                self.tor.end_preload();
            }
        }
        self.go_on_testing(now);
        let count = |f: &dyn Fn(&Peer) -> bool| self.peers.iter().flatten().filter(|p| !p.dead && f(p)).count() as u32;
        let seated = count(&|p| p.seated);
        let read = self.counted;
        let origins = (now - self.t_stats >= SEC).then(|| self.origins());
        let mut st = lock(&self.tor.stats);
        *st = api::Stats {
            loaded: self.filled,
            down_speed: self.down.per_sec(now),
            up_speed: self.up.per_sec(now),
            peers_known: self.dialer.all.len() as u32,
            peers_pending: count(&|p| !p.seated && !matches!(p.stage, Stage::Connecting)),
            peers_active: seated,
            peers_dialing: count(&|p| matches!(p.stage, Stage::Connecting)),
            peers_utp: count(&|p| p.seated && matches!(p.via, Via::Utp(_))),
            seeders: if now - self.t_stats >= SEC { count(&|p| p.seated && p.some && full(p, sh.count())) } else { st.seeders },
            read,
            read_data: read,
            read_useful: self.cx.useful,
            written: self.written,
            written_data: self.written,
            blocks_read: self.cx.blocks,
            blocks_useful: self.cx.blocks - self.cx.wasted,
            blocks_wasted: self.cx.wasted,
            blocks_written: self.blocks_out,
            pieces_good: self.good,
            pieces_bad: self.bad,
            preload_size: st.preload_size,
            preloaded: st.preloaded,
            origins: origins.unwrap_or(st.origins),
        };
        drop(st);
        if now - self.t_stats >= SEC {
            self.t_stats = now;
        }
        self.tor.count_preload();
        self.log_stalls(now, w.set.tuning.stall_after.as_micros() as u64);
        self.tell_state(now);
    }

    pub fn testing(&self) -> bool {
        self.test.is_some()
    }

    /// Проверка скорости до времени `till` или до `max` байт; 0 — прервать.
    pub fn test(&mut self, till: u64, max: u64) {
        self.test = (max > 0).then_some((till, self.cx.useful.saturating_add(max)));
        if max == 0 {
            self.end_test();
        }
    }

    fn end_test(&mut self) {
        self.test = None;
        lock(&self.cx.sh.places).retain(|p| !p.test);
        self.tor.testing.store(false, Release);
    }

    fn go_on_testing(&mut self, now: u64) {
        let Some((till, max)) = self.test else { return };
        let sh = self.cx.sh.clone();
        let next = self.places.iter().find(|p| p.test).and_then(|p| {
            let from = (p.at.load(Relaxed) / sh.piece_len) as usize;
            let next = (from..sh.count()).find(|&i| !sh.is_done(i))?;
            p.at.store(next as u64 * sh.piece_len, Relaxed);
            Some(next)
        });
        if next.is_none() || now >= till || self.cx.useful >= max {
            self.end_test();
        }
    }

    /// `gap` — о паузах короче не пишем.
    fn log_stalls(&mut self, now: u64, gap: u64) {
        let here: Vec<u64> = self.places.iter().map(|p| p.id).collect();
        self.watch.retain(|k, _| here.contains(k));
        for p in self.places.iter().filter(|p| !p.preload) {
            let x = self.watch.entry(p.id).or_insert(Watch { window: now, at: [p.at.load(Relaxed); 2], ..Watch::default() });
            let at = p.at.load(Relaxed);
            // Плеер, который берёт быстрее закачки, тоже всё время ждёт. Получает не меньше битрейта — он набирает
            // запас, это не пауза. Битрейт неизвестен — пишем, а судить можно по скорости чтения.
            let rate = |from: u64, took: u64| at.saturating_sub(from) as f64 * 1e6 / took.max(1) as f64;
            let short = |rate: f64| self.film.as_ref().and_then(|f| f.exact()).is_none_or(|b| rate < b);
            let say = |what: &str, secs: u64, rate: f64| {
                let why = p.waits().map(|a| stall_reason(&self.peers, &self.cx, a, self.cx.done.len().div_ceil(32)));
                crate::log!(
                    "раздача {}: {what} {:.1} с, читает {:.0} Мбит/с{}",
                    self.tor.hash,
                    secs as f64 / 1e6,
                    rate * 8.0 / 1e6,
                    why.map_or(String::new(), |w| format!(": {w}"))
                );
            };
            if p.waits().is_none() {
                if x.said {
                    say("пауза кончилась, длилась", now - x.since, rate(x.at[0], now - x.since));
                }
                (x.since, x.said) = (0, false);
            } else {
                x.lost += 250_000;
                if x.since == 0 {
                    (x.since, x.at[0], x.mark) = (now, at, (now, at));
                } else if now - x.mark.0 >= gap {
                    let r = rate(x.mark.1, now - x.mark.0);
                    if short(r) {
                        x.said = true;
                        say("чтение ждёт", now - x.since, r);
                    } else if !x.said {
                        (x.since, x.at[0]) = (now, at); // набирал запас: пауза, если будет, начнётся позже
                    }
                    x.mark = (now, at);
                }
            }
            if now - x.window >= gap {
                let r = rate(x.at[1], now - x.window);
                if x.lost > gap / 2 && !x.said && short(r) {
                    say(&format!("медленное чтение: из последних {:.1} с ждали", (now - x.window) as f64 / 1e6), x.lost, r);
                }
                (x.window, x.lost, x.at[1]) = (now, 0, at);
            }
        }
    }

    /// Кто назвал пиров, раз в секунду.
    fn origins(&self) -> [api::Origins; 6] {
        let mut out: [api::Origins; 6] = Default::default();
        self.dialer.all.values().for_each(|c| out[c.origin as usize].known += 1);
        for p in self.peers.iter().flatten().filter(|p| p.seated && !p.dead) {
            out[origin(p, &self.dialer) as usize].active += 1;
        }
        out.iter_mut().zip(self.met.1).for_each(|(o, n)| o.met = n);
        out
    }

    /// Раз в 10 с, только в подробном журнале.
    fn tell_state(&mut self, now: u64) {
        if !ts_sys::log::debug() || now < self.t_debug {
            return;
        }
        self.t_debug = now + 10 * SEC;
        let seated = self.peers.iter().flatten().filter(|p| p.seated && !p.dead).count();
        let mbit = |v: f64| v * 8.0 / 1e6;
        ts_sys::debug!(
            "раздача {}: пиров {seated}, подключаем {}, известно {}, качаем {:.1} Мбит/с, отдаём {:.1}, читателей {}, в кэше {} МБ, кусков верных {}, испорченных {}",
            self.tor.hash,
            self.peers.iter().flatten().filter(|p| !p.seated).count(),
            self.dialer.all.len(),
            mbit(self.down.per_sec(now)),
            mbit(self.up.per_sec(now)),
            self.places.len(),
            self.filled >> 20,
            self.good,
            self.bad
        );
        let names = ["ссылка", "трекеры", "DHT", "другие пиры", "домашняя сеть", "позвонили сами"];
        let of = |(name, o): (&str, api::Origins)| format!("{name} {}/{}/{}", o.known, o.met, o.active);
        let all: Vec<String> = names.into_iter().zip(self.origins()).filter(|x| x.1 != Default::default()).map(of).collect();
        if !all.is_empty() {
            ts_sys::debug!("раздача {}: откуда пиры (известно/ответили/подключены): {}", self.tor.hash, all.join(", "));
        }
    }

    pub fn list_peers(&mut self, now: u64) -> Vec<api::Peer> {
        let n = self.cx.sh.count().max(1);
        let known = self.cx.meta.is_none();
        let one = |p: &mut Peer| api::Peer {
            addr: p.addr,
            client: p.client.clone(),
            utp: matches!(p.via, Via::Utp(_)),
            encrypted: p.encrypted(),
            down_speed: p.recent.per_sec(now) * BLOCK as f64,
            up_speed: p.sent.per_sec(now),
            useful: p.useful * BLOCK as u64,
            has: if known { p.have.iter().map(|w| w.count_ones()).sum::<u32>() as f32 / n as f32 } else { 0.0 },
            choked: p.choked,
            origin: origin(p, &self.dialer),
        };
        self.peers.iter_mut().flatten().filter(|p| p.seated && !p.dead).map(one).collect()
    }

    /// Сколько места раздача занимает в кэше и когда ей пользовались, секунды; `was` — ответ на случай, если не знаем.
    pub fn weight(&self, was: u64) -> (u64, u64) {
        (self.held(), self.cx.sh.used.iter().map(|t| t.load(Relaxed)).max().filter(|t| *t > 0).unwrap_or(was))
    }

    /// Закрыть всё, кроме диска: его ждёт тот, кому отдали ответ.
    pub fn close(mut self, w: &mut Wire) -> Left {
        self.tor.close();
        self.cx.sh.close();
        self.write();
        for p in self.peers.into_iter().flatten() {
            w.hang_up(p.via);
        }
        Left { disk: self.disk, stock: self.stock, sh: self.cx.sh }
    }
}

/// Кто назвал этого пира первым.
fn origin(p: &Peer, d: &Dialer) -> Origin {
    if p.call { d.all.get(&p.addr).map_or(Origin::Link, |c| c.origin) } else { Origin::Incoming }
}

/// Сколько пир не подтверждает отправленное; `None` — система этого не говорит.
fn silence(p: &Peer, w: &Wire) -> Option<u64> {
    match &p.via {
        Via::Tcp(s) => ts_sys::net::unheard(s).map(|d| d.as_micros() as u64),
        Via::Utp(c) => Some(w.utp.unheard(*c, w.now)),
    }
}

fn full(p: &Peer, count: usize) -> bool {
    p.have.iter().map(|w| w.count_ones() as usize).sum::<usize>() >= count
}

/// Папки кэша стираем в стороне: в них бывают десятки тысяч файлов.
pub fn erase(dirs: Vec<std::path::PathBuf>) {
    if dirs.is_empty() {
        return;
    }
    let r = std::thread::Builder::new().name("erase".into()).spawn(move || dirs.iter().for_each(|d| disk::erase(d, true, u64::MAX)));
    if let Err(e) = r {
        crate::log!("кэш не стёрт: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_episode_takes_what_fits() {
        let is = |room, ready: &[usize]| part((10, 13), (20, 22), room, |p| ready.contains(&p));
        assert_eq!(is(9, &[]), [(10, 13), (20, 22)]);
        assert_eq!(is(4, &[]), [(10, 13), (21, 22)], "конец — с самого края");
        assert_eq!(is(2, &[]), [(10, 12), (22, 22)]);
        assert_eq!(is(0, &[]), [(10, 10), (22, 22)]);
        assert_eq!(is(2, &[10, 21]), [(10, 13), (21, 22)], "скачанное в файлы места не просит");
    }

    #[test]
    fn ten_seconds_back_stay_in_a_small_cache() {
        const MB: u64 = 1 << 20;
        let film = Some(11e6); // ремукс, 88 Мбит/с
        let need = 110_000_000 + 32 * MB;
        for size in [256, 500, 1000, 2000] {
            assert_eq!(split(size * MB, 95, film), (need, size * MB - need, true), "{size}");
        }
        let plain = |size: u64, k: u64| (size * MB / 100 * (100 - k), size * MB / 100 * k, false);
        for (size, k, rate) in
            [(64, 95, film), (200, 95, film), (5000, 95, film), (46_080, 85, film), (500, 95, None), (500, 100, film), (500, 50, film)]
        {
            assert_eq!(split(size * MB, k as u8, rate), plain(size, k), "{size} {k}");
        }
    }
}
