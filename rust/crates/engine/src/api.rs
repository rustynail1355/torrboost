//! Качалка для сервера: реализация [`ts_contract::Engine`] поверх сетевого потока.

use crate::disk::{Place, Shared, lock};
use crate::keep::Keep;
use crate::net::{Cmd, Net};
use crate::pick::BLOCK;
use crate::proxy::Proxy;
use crate::rules::unix;
use crate::torrent::{self, Layout};
use crate::upnp::Upnp;
use crate::{find, mse};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use ts_contract as api;
use ts_contract::{Error, Hash, Result, Settings};

/// Начало и конец файла, которые нужны плееру первыми.
const ENDS: u64 = 8 << 20;
/// Столько ждём ответа роутера, когда о нём спросил человек. Хуже всего, когда замолчал знакомый шлюз: 3,5 с на
/// него, 2,5 на поиск и ещё 3,5 на шлюз.
const ROUTER: Duration = Duration::from_secs(12);

/// Открытая раздача: то, что видно снаружи сетевого потока.
pub struct Tor {
    pub hash: Hash,
    name: String,
    pub trackers: Mutex<Vec<String>>,
    body: OnceLock<(Arc<Shared>, Arc<[api::FileInfo]>)>,
    closed: AtomicBool,
    lock: Mutex<()>,
    cond: Condvar,
    pub stats: Mutex<api::Stats>,
    preload: Mutex<Vec<(u64, u64)>>,
    pub testing: AtomicBool,
    /// Сколько запросов ждут описания раздачи.
    pub asking: AtomicUsize,
}

impl Tor {
    fn new(src: &api::Source) -> Tor {
        Tor {
            hash: src.hash,
            name: src.name.clone(),
            trackers: Mutex::new(src.trackers.clone()),
            body: OnceLock::new(),
            closed: AtomicBool::new(false),
            lock: Mutex::default(),
            cond: Condvar::new(),
            stats: Mutex::default(),
            preload: Mutex::default(),
            testing: AtomicBool::new(false),
            asking: AtomicUsize::new(0),
        }
    }

    /// Описание получено.
    pub fn describe(&self, sh: Arc<Shared>) {
        let files = sh.files.iter().map(|f| api::FileInfo { path: f.path.clone(), len: f.len }).collect();
        let _ = self.body.set((sh, files));
        self.wake();
    }

    fn wake(&self) {
        drop(lock(&self.lock));
        self.cond.notify_all();
    }

    fn closed(&self) -> bool {
        self.closed.load(Acquire)
    }

    pub fn close(&self) {
        self.closed.store(true, Release);
        if let Some((sh, _)) = self.body.get() {
            sh.close();
        }
        self.wake();
    }

    pub fn count_preload(&self) {
        let Some((sh, _)) = self.body.get() else { return };
        let have = |&(lo, hi): &(u64, u64)| {
            let part = |p: u64| (hi.min((p + 1) * sh.piece_len) - lo.max(p * sh.piece_len)).min(sh.written(p as usize));
            (lo / sh.piece_len..hi.div_ceil(sh.piece_len)).map(part).sum::<u64>()
        };
        let list = lock(&self.preload);
        if !list.is_empty() {
            let n = list.iter().map(have).sum();
            lock(&self.stats).preloaded = n;
        }
    }

    /// Предзагрузка закончена: сколько набрали, видно и дальше.
    pub fn end_preload(&self) {
        self.count_preload();
        lock(&self.preload).clear();
        lock(&self.stats).preload_size = 0;
    }

    fn show(&self) -> api::Torrent {
        let body = self.body.get();
        let trackers: Arc<[String]> = lock(&self.trackers).clone().into();
        api::Torrent {
            hash: self.hash,
            name: body.map_or(&self.name, |b| &b.0.name).clone(),
            phase: match body {
                _ if self.closed() => api::Phase::Closed,
                Some(_) => api::Phase::Working,
                None => api::Phase::GettingInfo,
            },
            size: body.map_or(0, |b| b.0.total),
            piece_len: body.map_or(0, |b| b.0.piece_len),
            files: body.map_or_else(|| [].into(), |b| b.1.clone()),
            trackers,
            stats: *lock(&self.stats),
        }
    }
}

/// Почему с таким прокси качать нельзя. Молча выйти в сеть мимо него тоже нельзя: человек думает, что его адрес скрыт.
pub fn refusal(p: Option<&api::Proxy>) -> Option<&'static str> {
    match p.map(Proxy::new) {
        Some(None) => Some("ОШИБКА: адрес network.proxy не разобран. Чтобы не выходить в сеть мимо прокси, качалка выключена"),
        Some(Some(p)) if !p.can() => Some(
            "ОШИБКА: прокси https годится только для трекеров (proxy_mode = tracker), для пиров нужен socks5, socks4 или http. \
             Чтобы не выходить в сеть мимо прокси, качалка выключена",
        ),
        _ => None,
    }
}

struct Engine {
    set: Mutex<Settings>,
    tors: Mutex<HashMap<Hash, Arc<Tor>>>,
    tx: Mutex<Sender<Cmd>>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// Настоящий порт для пиров: в настройках может стоять «любой».
    port: u16,
    upnp: Mutex<Option<Upnp>>,
}

pub fn start(set: &Settings) -> Result<Arc<dyn api::Engine>> {
    launch(set, |_| {})
}

/// Порт снаружи, если роутер дал другой, узнаёт сетевой поток.
fn ask_router(set: &Settings, port: u16, tx: Sender<Cmd>) -> Option<Upnp> {
    let set = &crate::net::behind(set.clone()).0;
    let kinds = [("TCP", set.tcp), ("UDP", set.utp)];
    let kinds: Vec<&str> = kinds.into_iter().filter(|k| k.1).map(|k| k.0).collect();
    let net = find::Net { own_port: set.own_port, v6: false };
    // Слушаем только эту машину или только IPv6 — открывать роутеру нечего.
    let us = match set.listen.map(|a| a.ip()) {
        None => Ipv4Addr::UNSPECIFIED,
        Some(IpAddr::V4(ip)) if !ip.is_loopback() => ip,
        Some(IpAddr::V6(ip)) if ip.is_unspecified() => Ipv4Addr::UNSPECIFIED,
        _ => return None,
    };
    let shut = tx.clone();
    let tell = Box::new(move |p| tx.send(Cmd::Outer(p)).unwrap_or(()));
    let lost = Box::new(move || shut.send(Cmd::Shut).unwrap_or(()));
    (set.upnp && !kinds.is_empty()).then(|| Upnp::start(us, port, net, kinds, tell, lost))
}

/// С IPv6 один порт принимает оба вида адресов. Нет IPv6 в системе — работаем без него.
fn peer_port(set: &Settings) -> io::Result<(ts_sys::net::Socket, ts_sys::net::Udp)> {
    let open = |at| ts_sys::net::peer_port(at, set.utp_buffer);
    let v4 = SocketAddr::from((Ipv4Addr::UNSPECIFIED, set.port));
    match set.listen {
        Some(at) => open(at),
        None if set.ipv6 => open((Ipv6Addr::UNSPECIFIED, set.port).into()).or_else(|e| {
            let r = open(v4)?;
            crate::log!("IPv6 в системе не работает, качаем по IPv4: {e}");
            Ok(r)
        }),
        None => open(v4),
    }
}

pub fn launch(set: &Settings, tune: fn(&mut Net)) -> Result<Arc<dyn api::Engine>> {
    Ok(begin(set, tune)?)
}

fn begin(set: &Settings, tune: fn(&mut Net)) -> Result<Arc<Engine>> {
    if let Some(why) = refusal(set.proxy.as_ref()) {
        return Err(Error::Unsupported(why));
    }
    if let Some(dir) = &set.cache_dir {
        std::fs::create_dir_all(dir)?;
    }
    let (tcp, udp) = peer_port(set)?;
    let port = udp.port();
    let (tx, rx) = channel();
    let ipv6 = set.ipv6 && udp.v6();
    let mut net = Net::new(Settings { ipv6, ..set.clone() }, tcp, udp, rx)?;
    tune(&mut net);
    let thread = crate::vital(2 << 20, move || net.run(tune))?;
    let upnp = ask_router(set, port, tx.clone());
    Ok(Arc::new(Engine {
        set: Mutex::new(set.clone()),
        tors: Mutex::default(),
        tx: Mutex::new(tx),
        thread: Mutex::new(Some(thread)),
        port,
        upnp: Mutex::new(upnp),
    }))
}

impl Engine {
    fn send(&self, c: Cmd) -> Result<()> {
        lock(&self.tx).send(c).map_err(|_| Error::Closed)
    }

    /// Открытые раздачи. Закрытых сетевым потоком из-за сбоя среди них нет: их открывают заново, как любую закрытую.
    fn tors(&self) -> MutexGuard<'_, HashMap<Hash, Arc<Tor>>> {
        let mut tors = lock(&self.tors);
        tors.retain(|_, t| !t.closed());
        tors
    }

    fn find(&self, h: Hash) -> Option<Arc<Tor>> {
        self.tors().get(&h).cloned()
    }

    fn body(&self, h: Hash) -> Option<(Arc<Tor>, Arc<Shared>)> {
        let t = self.find(h)?;
        let sh = t.body.get()?.0.clone();
        Some((t, sh))
    }

    /// Описание из ссылки; пустое — его ещё предстоит получить.
    fn layout(src: &api::Source) -> Result<Layout> {
        if src.info.is_empty() {
            return Ok(Layout::empty(src.name.clone()));
        }
        Some(&src.info).filter(|i| mse::sha1(&[i]) == src.hash.0).and_then(|i| Layout::new(i)).ok_or(Error::BadLink)
    }

    /// Границы файла в раздаче.
    fn file(sh: &Shared, file: usize) -> Result<(u64, u64)> {
        file.checked_sub(1).and_then(|i| sh.files.get(i)).map(|f| (f.off, f.len)).ok_or(Error::NoFile)
    }
}

impl api::Engine for Engine {
    fn port(&self) -> u16 {
        self.port
    }

    fn health(&self) -> Option<api::Health> {
        let asked = lock(&self.upnp).as_ref().map(|u| u.check());
        let router = asked.map_or(api::Router::Off, |(done, state)| {
            // Не дождались — прежний ответ за новый не выдаём.
            let done = done.recv_timeout(ROUTER) != Err(RecvTimeoutError::Timeout);
            let now = if done { lock(&state).clone() } else { api::Router::Asking };
            // Адрес из интернета прямо у этой машины: роутера, который открывал бы порт, просто нет.
            let us = lock(&self.set).listen.and_then(|a| if let IpAddr::V4(ip) = a.ip() { Some(ip) } else { None });
            let own = ts_sys::lan::own(us.unwrap_or(Ipv4Addr::UNSPECIFIED));
            if now == api::Router::Silent && own.is_some_and(|ip| !find::home(ip.into())) { api::Router::Direct } else { now }
        });
        let (tx, rx) = channel();
        self.send(Cmd::Health(tx)).ok()?;
        Some(api::Health { router, ..rx.recv_timeout(Duration::from_secs(2)).ok()? })
    }

    fn add(&self, src: api::Source) -> Result<()> {
        let peers = src.peers.clone();
        let dir = lock(&self.set).cache_dir.as_ref().map(|d| d.join(src.hash.to_string()));
        // До общего замка: большое описание разбирается не сразу, диск бывает занят секундами, а ждали бы все раздачи.
        // Негодное описание папки не получит.
        let mut layout = None;
        if self.find(src.hash).is_none() {
            layout = Some(Self::layout(&src)?);
            if let Some(d) = &dir {
                std::fs::create_dir_all(d)?;
            }
        }
        let mut tors = self.tors();
        if let Some(t) = tors.get(&src.hash) {
            let mut have = lock(&t.trackers);
            let new: Vec<String> = src.trackers.iter().filter(|u| !have.contains(u)).cloned().collect();
            have.extend(new.iter().cloned());
            if !src.info.is_empty() && t.body.get().is_none() && mse::sha1(&[&src.info]) != src.hash.0 {
                return Err(Error::BadLink);
            }
            return self.send(Cmd::More { hash: src.hash, trackers: new, peers, info: src.info });
        }
        // Раздачу могли закрыть, пока мы ждали замок.
        let layout = layout.map_or_else(|| Self::layout(&src), Ok)?;
        let tor = Arc::new(Tor::new(&src));
        let known = !src.info.is_empty();
        let sh = Arc::new(Shared::new(dir, layout, src.info.into()));
        if known {
            tor.describe(sh.clone());
        }
        self.send(Cmd::Add { tor: tor.clone(), sh, peers })?;
        tors.insert(src.hash, tor);
        Ok(())
    }

    fn get(&self, hash: Hash) -> Option<api::Torrent> {
        self.find(hash).map(|t| t.show())
    }

    fn list(&self) -> Vec<api::Torrent> {
        self.tors().values().map(|t| t.show()).collect()
    }

    fn wait_info(&self, hash: Hash, wait: Duration) -> Option<api::Torrent> {
        let t = self.find(hash)?;
        let pending = |_: &mut ()| t.body.get().is_none() && !t.closed();
        t.asking.fetch_add(1, Relaxed);
        drop(t.cond.wait_timeout_while(lock(&t.lock), wait, pending));
        t.asking.fetch_sub(1, Relaxed);
        (t.body.get().is_some() && !t.closed()).then(|| t.show())
    }

    fn info(&self, hash: Hash) -> Option<Arc<[u8]>> {
        self.body(hash).map(|(_, sh)| sh.info.clone())
    }

    fn close(&self, hash: Hash, erase: bool) -> Result<()> {
        // Конца не ждём: диск бывает занят секундами, а ждали бы все запросы. Открыть раздачу заново можно сразу:
        // команды идут по очереди, и к новой сетевой поток придёт, когда закончит со старой.
        let mut tors = lock(&self.tors);
        match tors.remove(&hash) {
            Some(t) => t.close(),
            None if erase => {} // не открыта, но её кэш мог остаться на диске
            None => return Err(Error::NoTorrent),
        }
        self.send(Cmd::Close { hash, erase })
    }

    fn open(&self, hash: Hash, file: usize, how: api::ReadOptions) -> Result<Box<dyn api::Reader>> {
        if self.find(hash).is_none() {
            return Err(Error::NoTorrent);
        }
        let (_, sh) = self.body(hash).ok_or(Error::NoFile)?;
        let (off, len) = Engine::file(&sh, file)?;
        Ok(Box::new(Read { place: Arc::new(place(off, off + len, !how.unverified, false)), sh, off, len, seated: false, open: None }))
    }

    fn preload(&self, hash: Hash, file: usize, size: u64) -> Result<()> {
        let (t, sh) = self.body(hash).ok_or(Error::NoTorrent)?;
        let (off, len) = Engine::file(&sh, file)?;
        let room = {
            let s = lock(&self.set);
            s.cache_size / 100 * s.read_ahead as u64
        };
        let size = size.min(len).min(room);
        if size == 0 {
            lock(&sh.places).retain(|p| !p.preload || p.test);
            lock(&t.preload).clear();
            let mut s = lock(&t.stats);
            (s.preload_size, s.preloaded) = (0, 0);
            return Ok(());
        }
        // Как у TorrServer: конец файла входит в заказанный размер, если он больше самого конца.
        let ends = ENDS.max(sh.piece_len);
        let (head, tail) = if size > ends { (size - ends, ends) } else { (size, 0) };
        let mut parts = vec![(off, off + head)];
        if tail > 0 {
            parts.push(((off + len - tail).max(off + head), off + len));
        }
        parts.retain(|p| p.0 < p.1);
        lock(&t.stats).preload_size = parts.iter().map(|p| p.1 - p.0).sum();
        *lock(&t.preload) = parts.clone();
        let mut places = lock(&sh.places);
        places.retain(|p| !p.preload || p.test);
        places.extend(parts.into_iter().map(|(lo, hi)| Arc::new(Place { tail: lo > off, ..place(lo, hi, false, true) })));
        Ok(())
    }

    fn keep(&self, hash: Hash, what: &api::Keep) -> Result<()> {
        let (_, sh) = self.body(hash).ok_or(Error::NoFile)?;
        let k = Keep::new(&sh, what)?;
        if sh.keep().is_some_and(|old| !k.covers(&old)) {
            return Err(Error::Unsupported("набор скачиваемых файлов устарел"));
        }
        self.send(Cmd::Keep(hash, Arc::new(k)))
    }

    fn load(&self, hash: Hash, how: api::Load) -> Result<()> {
        self.find(hash).ok_or(Error::NoTorrent)?;
        self.send(Cmd::Load(hash, how))
    }

    fn kept(&self, hash: Hash) -> Option<api::Kept> {
        self.body(hash)?.1.keep().map(|k| k.show())
    }

    fn recheck(&self, hash: Hash) -> Result<()> {
        self.find(hash).ok_or(Error::NoTorrent)?;
        self.send(Cmd::Recheck(hash))
    }

    fn speed_test(&self, hash: Hash, time: Duration, max: u64) -> Result<()> {
        let (t, sh) = self.body(hash).ok_or(Error::NoTorrent)?;
        if max == 0 {
            return self.send(Cmd::Test { hash, time, max });
        }
        if t.testing.swap(true, AcqRel) {
            return Err(Error::Unsupported("проверка скорости уже идёт"));
        }
        lock(&sh.places).push(Arc::new(Place { test: true, ..place(0, sh.total, false, true) }));
        self.send(Cmd::Test { hash, time, max })
    }

    fn peers(&self, hash: Hash) -> Option<Vec<api::Peer>> {
        self.find(hash)?;
        let (tx, rx) = channel();
        self.send(Cmd::Peers(hash, tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    fn trackers(&self, hash: Hash) -> Option<Vec<api::Tracker>> {
        self.find(hash)?;
        let (tx, rx) = channel();
        self.send(Cmd::Trackers(hash, tx)).ok()?;
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }

    fn cache(&self, hash: Hash) -> Option<api::Cache> {
        let (t, sh) = self.body(hash)?;
        let size = lock(&self.set).cache_size;
        let places = lock(&sh.places).clone();
        let window = |p: &Arc<Place>| {
            let at = p.at.load(Relaxed) / sh.piece_len;
            api::Window { first: p.first.load(Relaxed).min(at) as u32, at: at as u32, last: p.last.load(Relaxed).max(at) as u32 }
        };
        let readers: Vec<api::Window> = places.iter().filter(|p| !p.preload).map(window).collect();
        let list = (0..sh.count()).filter_map(|p| {
            let have = sh.written(p);
            let near = readers.iter().filter(|w| (w.at..=w.last).contains(&(p as u32))).map(|w| p as u32 - w.at).min();
            let priority = match near {
                _ if sh.is_done(p) => 0,
                Some(0) => 5,
                Some(1) => 4,
                Some(_) => 1,
                None => 0,
            };
            (have > 0).then(|| api::Piece { id: p as u32, len: sh.size(p), have, verified: sh.is_done(p), priority })
        });
        let list = list.collect();
        let filled = lock(&t.stats).loaded;
        Some(api::Cache { capacity: size, filled, piece_len: sh.piece_len, pieces: sh.count() as u32, list, readers })
    }

    fn configure(&self, set: &Settings) -> Result<bool> {
        if let Some(why) = refusal(set.proxy.as_ref()) {
            crate::log!("{why}");
            api::Engine::stop(self);
            return Ok(false);
        }
        let mut s = lock(&self.set);
        let now = Settings {
            cache_dir: s.cache_dir.clone(),
            peers_file: s.peers_file.clone(),
            blocklist: s.blocklist.clone(),
            port: s.port,
            listen: s.listen,
            ipv6: s.ipv6,
            utp_buffer: s.utp_buffer,
            ..set.clone()
        };
        let all = now == *set;
        let router = (now.upnp, now.tcp, now.utp, &now.proxy) != (s.upnp, s.tcp, s.utp, &s.proxy);
        *s = now.clone();
        self.send(Cmd::Configure(Box::new(now.clone())))?;
        drop(s);
        // Роутер отвечает до трёх секунд: остальные запросы этого не ждут.
        if router {
            let mut upnp = lock(&self.upnp);
            *upnp = None; // сначала закрыть старое
            self.send(Cmd::Afresh)?;
            *upnp = ask_router(&now, self.port, lock(&self.tx).clone());
        }
        Ok(all)
    }

    fn stop(&self) {
        let Some(t) = lock(&self.thread).take() else { return };
        lock(&self.tors).drain().for_each(|(_, t)| t.close());
        let _ = self.send(Cmd::Stop);
        let _ = t.join();
        *lock(&self.upnp) = None;
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        api::Engine::stop(self);
    }
}

pub fn place(lo: u64, hi: u64, safe: bool, preload: bool) -> Place {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    Place {
        id: NEXT.fetch_add(1, Relaxed),
        lo,
        hi,
        at: AtomicU64::new(lo),
        from: AtomicU64::new(lo),
        origin: AtomicU64::new(lo),
        first: AtomicU64::new(u64::MAX),
        last: AtomicU64::new(0),
        fresh: AtomicBool::new(true),
        wait: AtomicU64::new(0),
        seen: AtomicU64::new(unix()),
        safe,
        preload,
        test: false,
        tail: false,
        cut: AtomicU64::new(u64::MAX),
    }
}

struct Read {
    sh: Arc<Shared>,
    place: Arc<Place>,
    off: u64,
    len: u64,
    seated: bool,
    open: Option<Opened>,
}

/// Открытый файл с куском.
struct Opened {
    piece: usize,
    attempt: u32,
    file: Arc<File>,
    /// Какая часть куска в нём лежит и с какого места файла: в кэше — весь кусок с начала.
    from: u64,
    till: u64,
    at: u64,
}

impl Read {
    /// Файл куска той попытки, из которой обещаны данные; `None` — кусок успели вытеснить.
    /// Дальше — место `off` куска в этом файле и сколько байт там подряд.
    fn piece(&mut self, p: usize, attempt: u32, off: u64) -> Result<Option<(Arc<File>, u64, u64)>> {
        let here = |o: &&Opened| (o.piece, o.attempt) == (p, attempt) && (o.from..o.till).contains(&off);
        if let Some(o) = self.open.as_ref().filter(here) {
            return Ok(Some((o.file.clone(), o.at + off - o.from, o.till - off)));
        }
        let size = self.sh.size(p);
        let filed = self.sh.is_filed(p);
        let open = if filed {
            self.sh.file(p, off, (size - off) as usize).map(|(f, at, n)| (f, off, at, n as u64))
        } else {
            self.sh.open(p).map(|f| (f, 0, 0, size))
        };
        let (file, from, at, n) = match open {
            Ok(o) => (Arc::new(o.0), o.1, o.2, o.3),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if self.sh.is_done(p) && self.sh.attempt(p) == attempt {
                    lock(&self.sh.lost).push(p);
                }
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        if self.sh.attempt(p) != attempt {
            return Ok(None);
        }
        self.sh.used[p].store(unix(), Relaxed);
        self.open = Some(Opened { piece: p, attempt, file: file.clone(), from, till: from + n, at });
        Ok(Some((file, at + off - from, from + n - off)))
    }
}

impl api::Reader for Read {
    fn size(&self) -> u64 {
        self.len
    }

    fn next(&mut self, at: u64, max: usize, wait: Duration) -> Result<Option<api::Chunk>> {
        if at >= self.len || max == 0 {
            return Err(Error::NoFile);
        }
        let sh = self.sh.clone();
        let off = self.off + at;
        let max = (max.min(1 << 20) as u64).min(self.len - at) as usize; // в 32 битах остаток файла в usize не влезает
        self.place.go(off, !self.seated);
        self.place.seen.store(unix(), Relaxed);
        if !std::mem::replace(&mut self.seated, true) {
            lock(&sh.places).push(self.place.clone());
        }
        let p = (off / sh.piece_len) as usize;
        let until = Instant::now() + wait;
        loop {
            if sh.closed.load(Acquire) {
                return Err(Error::Closed);
            }
            let attempt = sh.attempt(p);
            let n = sh.ready(off, max, self.place.safe);
            if n > 0 && sh.dir.is_none() && !sh.is_filed(p) {
                let at = (off % sh.piece_len) as usize;
                // Попытка та же — значит, и блок тот, что обещан.
                if let Some((data, from)) = sh.block(p, at / BLOCK).filter(|_| sh.attempt(p) == attempt) {
                    self.place.wait.store(0, Release);
                    sh.used[p].store(unix(), Relaxed);
                    let at = from + at % BLOCK;
                    let len = n.min(data.len() - at);
                    sh.given.fetch_add(len as u64, Relaxed);
                    return Ok(Some(api::Chunk::Memory { len, data, at }));
                }
            } else if n > 0
                && let Some((file, at, have)) = self.piece(p, attempt, off % sh.piece_len)?
            {
                let n = (n as u64).min(have) as usize;
                self.place.wait.store(0, Release);
                sh.given.fetch_add(n as u64, Relaxed);
                return Ok(Some(api::Chunk::File { file, at, len: n }));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None); // `wait` остаётся: плеер всё ещё ждёт это место
            }
            self.place.stop(off);
            // Файл мог исчезнуть между двумя шагами — тогда коротко, иначе до новостей с диска.
            let left = if n > 0 { left.min(Duration::from_millis(5)) } else { left };
            sh.sleep(left, || n == 0 && (sh.ready(off, max, self.place.safe) > 0 || sh.closed.load(Acquire)));
        }
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        lock(&self.sh.places).retain(|p| !Arc::ptr_eq(p, &self.place));
    }
}

/// Файлы раздачи по её описанию; номера — по порядку, с единицы.
pub fn files(info: &[u8]) -> Option<Vec<api::FileInfo>> {
    let file = |f: torrent::FileInfo| api::FileInfo { path: f.path, len: f.len };
    Layout::new(info).map(|l| l.files.into_iter().map(file).collect())
}

/// Что скачано в файлы, пока раздача закрыта: по карте `map` и описанию раздачи — номера файлов и сколько байт каждого есть.
pub fn on_disk(map: &std::path::Path, info: &[u8]) -> Option<Vec<(usize, u64)>> {
    crate::keep::on_disk(map, &Layout::new(info)?)
}

/// Разбор присланного файла .torrent. Раздача, которую качалка не примет, — тоже ошибка.
pub fn torrent_file(b: &[u8]) -> Result<api::Source> {
    torrent::file(b).filter(|s| Layout::new(&s.info).is_some()).map(source).ok_or(Error::BadLink)
}

pub fn source(s: torrent::Source) -> api::Source {
    api::Source { hash: Hash(s.ih), name: s.name, trackers: s.trackers, peers: s.peers, info: s.info }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jump_is_a_new_start() {
        use crate::disk::START;
        let far = 40 * START;
        let p = place(0, 100 * START, false, false);
        p.go(far, true);
        assert!(p.starting(far) && p.starting(far + START - 1) && !p.starting(far + START), "чтение с середины файла");
        p.go(far + START, false);
        assert!(!p.starting(far + START), "читает подряд");
        p.go(0, false);
        assert!(p.starting(0) && !p.starting(START), "перемотал назад");
        p.go(far, false);
        assert!(p.starting(far), "перемотал вперёд");
        assert!(place(0, 100 * START, false, true).starting(far), "предзагрузка");
    }

    #[test]
    fn a_start_counts_from_the_first_missing_place() {
        use crate::disk::START;
        let p = place(0, 100 * START, false, false);
        p.go(0, true);
        p.go(START, false);
        p.stop(START);
        assert!(p.waits() == Some(START) && p.starting(START) && p.starting(2 * START - 1), "начало было в кэше");
        p.go(3 * START / 2, false);
        p.stop(3 * START / 2);
        assert!(!p.starting(2 * START), "второе ожидание старт не продлевает");
        p.go(20 * START, false);
        (0..6 * 4).for_each(|i| p.go(20 * START + i * START / 4, false));
        p.stop(26 * START);
        assert!(!p.starting(26 * START), "провал сети посреди фильма — не старт");
        p.go(40 * START, false);
        p.stop(40 * START);
        assert!(p.starting(41 * START - 1) && !p.starting(41 * START), "после перемотки — снова");
    }

    /// Роутер дал снаружи другой порт: трекеру открытой раздачи называем его сразу, а не через полчаса.
    #[test]
    fn tracker_hears_about_the_outer_port() {
        use std::io::{Read, Write};
        use ts_contract::Engine as _;
        let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = l.local_addr().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let (mut b, mut ask) = ([0; 2000], vec![]);
                while !ask.ends_with(b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(n) if n > 0 => ask.extend_from_slice(&b[..n]),
                        _ => break,
                    }
                }
                let ask = String::from_utf8_lossy(&ask).into_owned();
                let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 27\r\n\r\nd8:intervali1800e5:peers0:e");
                let port = ask.split("&port=").nth(1).and_then(|p| p.split('&').next()?.parse::<u16>().ok());
                let _ = tx.send(port);
            }
        });
        let set = Settings { own_port: 1, upnp: false, dht: false, lpd: false, trackers: api::Trackers::Own, ..Settings::default() };
        let e = begin(&set, |_| {}).unwrap();
        let hash = Hash([5; 20]);
        e.add(api::Source { hash, name: "a".into(), trackers: vec![format!("http://{at}/announce")], peers: vec![], info: vec![] })
            .unwrap();
        let next = || rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(next(), Some(e.port()));
        e.send(Cmd::Outer(6000)).unwrap();
        assert_eq!(next(), Some(6000));
        let done = Instant::now() + Duration::from_secs(5);
        while e.health().unwrap().trackers != [1, 0, 0] {
            assert!(Instant::now() < done, "{:?}", e.health());
            std::thread::sleep(Duration::from_millis(20));
        }
        let h = e.health().unwrap();
        assert_eq!((h.port, h.outer, h.router, h.incoming, h.searching), (e.port(), 6000, api::Router::Off, 0, false));
    }
}
