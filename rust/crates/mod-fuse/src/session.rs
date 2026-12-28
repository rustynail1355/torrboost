//! Ответы на запросы системы.

use crate::wire::{self, Answer, Ask, op};
use std::collections::{HashMap, HashSet};
use std::io::{self, IoSlice};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use ts_contract::{Chunk, Hash, Reader};
use ts_module::Core;
use ts_tree::{Kind, Miss, Node, Tree, View};

/// Столько секунд система помнит ответ и не спрашивает снова. Дерево живёт столько же.
const FRESH: u64 = 1;
/// Сколько ждать список файлов раздачи.
const INFO_WAIT: Duration = Duration::from_secs(60);
/// Если за это время не пришло ни байта, программа получает ошибку чтения. Иначе раздача без
/// пиров держала бы её вечно, и закрыть её было бы нельзя.
const DATA_WAIT: Duration = Duration::from_secs(120);
/// Как часто смотреть, не отменили ли запрос.
const LOOK: Duration = Duration::from_millis(200);
/// Открытых файлов сразу. У каждого, который читают, свой поток.
const FILES: usize = 256;
/// Запросов к одному открытому файлу, которые ждут очереди: иначе один файл занял бы все места.
const QUEUE: usize = 64;
/// Запросов, которые одновременно ждут списка файлов.
const WAITERS: usize = 16;
/// Открытых папок сразу и строк в них всех вместе.
const DIRS: usize = 256;
const LINES: usize = 300_000;
/// Сколько страниц памяти система может попросить за раз: обычно это 1 МБ.
const PAGES: u16 = 256;
/// Там, где страница не 4 КБ, а 64, выйдет больше. Урезать ответ нельзя: он сошёл бы за конец файла.
const READ_MAX: usize = PAGES as usize * (64 << 10);

/// Кому отвечать.
pub trait Link: Send + Sync + 'static {
    fn send(&self, parts: &[IoSlice]) -> io::Result<()>;
}

/// То, что нужно всем потокам.
pub struct Shared<L> {
    pub link: L,
    tree: Tree,
    owner: (u32, u32),
    closed: AtomicBool,
    /// Закрыли нарочно, а не из-за ошибки.
    told: AtomicBool,
    view: Mutex<Option<(Instant, Arc<View>)>>,
    nodes: Mutex<Nodes>,
    /// Открытые папки: содержимое запоминаем целиком, чтобы список не поехал посередине.
    dirs: Mutex<HashMap<u64, Vec<Node>>>,
    /// Запросы, ответ на которые готовит другой поток. Отвечает тот, кто вынул номер отсюда.
    waits: Mutex<HashSet<u64>>,
    next: AtomicU64,
}

/// Номера, которыми система называет папки и файлы.
struct Nodes {
    by_id: HashMap<u64, Known>,
    /// Путь и то, что по нему лежит: другая раздача с тем же именем получит другой номер.
    by_place: HashMap<(Arc<str>, Option<Hash>, Kind), u64>,
    next: u64,
}

struct Known {
    path: Arc<str>,
    hash: Option<Hash>,
    kind: Kind,
    /// Сколько раз система о нём узнала: забудет столько же.
    count: u64,
}

const ROOT: u64 = 1;

impl Nodes {
    fn new() -> Nodes {
        let root = Known { path: "".into(), hash: None, kind: Kind::Dir, count: 1 };
        Nodes { by_id: [(ROOT, root)].into(), by_place: HashMap::new(), next: ROOT + 1 }
    }

    fn learn(&mut self, path: String, n: &Node) -> u64 {
        let path: Arc<str> = path.into();
        let id = *self.by_place.entry((path.clone(), n.hash, n.kind)).or_insert_with(|| {
            self.next += 1;
            self.next - 1
        });
        self.by_id.entry(id).or_insert(Known { path, hash: n.hash, kind: n.kind, count: 0 }).count += 1;
        id
    }

    fn forget(&mut self, id: u64, times: u64) {
        let Some(k) = self.by_id.get_mut(&id).filter(|_| id != ROOT) else { return };
        k.count = k.count.saturating_sub(times);
        if k.count == 0
            && let Some(k) = self.by_id.remove(&id)
        {
            self.by_place.remove(&(k.path, k.hash, k.kind));
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl<L: Link> Shared<L> {
    pub fn new(link: L, core: Arc<dyn Core>, known: bool, owner: (u32, u32)) -> Shared<L> {
        Shared {
            link,
            tree: Tree::new(core, known, false),
            owner,
            closed: AtomicBool::new(false),
            told: AtomicBool::new(false),
            view: Mutex::default(),
            nodes: Mutex::new(Nodes::new()),
            dirs: Mutex::default(),
            waits: Mutex::default(),
            next: AtomicU64::new(1),
        }
    }

    /// Модуль выключают.
    pub fn tell(&self) {
        self.told.store(true, Release);
        self.close();
    }

    pub fn told(&self) -> bool {
        self.told.load(Acquire)
    }

    fn close(&self) {
        self.closed.store(true, Release);
    }

    fn closed(&self) -> bool {
        self.closed.load(Acquire)
    }

    /// Дерево не старше секунды: `ls -l` спрашивает о каждой строке отдельно.
    fn view(&self) -> Arc<View> {
        let mut v = lock(&self.view);
        match &*v {
            Some((at, view)) if at.elapsed() < Duration::from_secs(FRESH) => view.clone(),
            _ => {
                let view = Arc::new(self.tree.view());
                *v = Some((Instant::now(), view.clone()));
                view
            }
        }
    }

    /// Берёт ответ на себя. `false` — уже ответили: программа ждать передумала.
    fn claim(&self, unique: u64) -> bool {
        lock(&self.waits).remove(&unique)
    }

    fn reply(&self, unique: u64, r: Result<&[u8], i32>) {
        let (body, error) = r.map_or_else(|e| (&[][..], e), |b| (b, 0));
        // Ошибка отправки — запрос уже отменён или папка отключена: отвечать некому.
        let _ = self.link.send(&[IoSlice::new(&wire::head(body.len(), error, unique)), IoSlice::new(body)]);
    }

    /// Ошибка, если ждать больше незачем: программа передумала или модуль выключают.
    fn wanted(&self, unique: u64) -> Result<(), i32> {
        match lock(&self.waits).contains(&unique) {
            _ if self.closed() => Err(wire::EIO),
            true => Ok(()),
            false => Err(wire::EINTR),
        }
    }

    /// Путь по номеру папки.
    fn path(&self, node: u64) -> Result<Arc<str>, i32> {
        lock(&self.nodes).by_id.get(&node).map(|k| k.path.clone()).ok_or(wire::ENOENT)
    }

    /// Имя внутри папки `up` → готовый ответ.
    fn show(&self, up: &str, n: &Node) -> Vec<u8> {
        let id = lock(&self.nodes).learn(format!("{up}/{}", n.name), n);
        let a = Answer::default().u64(id).u64(0).u64(FRESH).u64(FRESH).u32(0).u32(0);
        a.attr(id, len(n.kind), n.time, self.owner).0
    }

    fn keep_dir(&self, list: Vec<Node>) -> Done {
        let mut dirs = lock(&self.dirs);
        let lines: usize = dirs.values().map(Vec::len).sum();
        // Смотрим на уже открытое: иначе самую большую папку не удалось бы открыть рядом с другими.
        if dirs.len() >= DIRS || lines > LINES {
            return Err(wire::EMFILE);
        }
        let id = self.next.fetch_add(1, Relaxed);
        dirs.insert(id, list);
        Ok(opened(id, 0))
    }
}

fn len(k: Kind) -> Option<u64> {
    if let Kind::File(_, len) = k { Some(len) } else { None }
}

fn opened(id: u64, flags: u32) -> Vec<u8> {
    Answer::default().u64(id).u32(flags).u32(0).0
}

/// Открытый файл.
struct Open {
    hash: Hash,
    index: usize,
    len: u64,
    /// Поток, который его читает: появляется с первым чтением. Многие программы открывают файл,
    /// только чтобы узнать размер.
    tx: Option<Sender<Part>>,
    /// Сколько запросов ждут этого потока.
    queue: Arc<()>,
}

/// Что прочитать.
struct Part {
    unique: u64,
    at: u64,
    len: usize,
    came: Instant,
    _queue: Arc<()>,
}

/// То, что нужно только потоку, который читает запросы.
pub struct Session<L: Link> {
    s: Arc<Shared<L>>,
    files: HashMap<u64, Open>,
    threads: Vec<JoinHandle<()>>,
    /// Из них ждут списка файлов.
    waiters: Arc<()>,
}

type Done = Result<Vec<u8>, i32>;

impl<L: Link> Session<L> {
    pub fn new(s: Arc<Shared<L>>) -> Session<L> {
        Session { s, files: HashMap::new(), threads: vec![], waiters: Arc::default() }
    }

    pub fn handle(&mut self, b: &[u8]) {
        let Some(a) = Ask::read(b) else { return };
        let done = match a.op {
            // На эти запросы ответа не ждут.
            op::FORGET => return a.u64(0).map_or((), |n| lock(&self.s.nodes).forget(a.node, n)),
            op::BATCH_FORGET => {
                let mut nodes = lock(&self.s.nodes);
                let all = (0..a.u32(0).unwrap_or(0) as usize).map_while(|i| Some((a.u64(8 + i * 16)?, a.u64(16 + i * 16)?)));
                return all.for_each(|(id, n)| nodes.forget(id, n));
            }
            op::INTERRUPT => {
                // Сразу, а не когда до запроса дойдёт очередь: до ответа программу нельзя даже убить.
                return a.u64(0).filter(|u| self.s.claim(*u)).map_or((), |u| self.s.reply(u, Err(wire::EINTR)));
            }
            op::INIT => init(&a),
            op::LOOKUP => match self.lookup(&a) {
                Some(r) => r,
                None => return,
            },
            op::OPENDIR => match self.open_dir(&a) {
                Some(r) => r,
                None => return,
            },
            op::GETATTR => self.attr(&a),
            op::OPEN => self.open(&a),
            op::READ => match self.read(&a) {
                Ok(()) => return,
                Err(e) => Err(e),
            },
            op::RELEASE => {
                a.u64(0).map(|id| self.files.remove(&id));
                self.threads.retain(|t| !t.is_finished());
                Ok(vec![])
            }
            op::READDIR => self.read_dir(&a),
            op::RELEASEDIR => {
                a.u64(0).map(|id| lock(&self.s.dirs).remove(&id));
                Ok(vec![])
            }
            // Свободного места нет, имена до 255 байт.
            op::STATFS => Ok(Answer::default().zeros(40).u32(4096).u32(255).u32(4096).zeros(28).0),
            op::DESTROY => Ok(vec![]),
            // Незнакомое система после такого ответа больше не спрашивает.
            _ => Err(wire::ENOSYS),
        };
        self.s.reply(a.unique, done.as_deref().map_err(|e| *e));
    }

    /// Отвечает по дереву. Когда для этого нужен список файлов раздачи, ждёт его отдельный поток,
    /// и ответ придёт от него: тогда здесь `None`.
    fn ask<T: 'static>(
        &mut self,
        unique: u64,
        ask: impl Fn(&View) -> Result<T, Miss> + Send + 'static,
        done: impl FnOnce(&Shared<L>, T) -> Done + Send + 'static,
    ) -> Option<Done> {
        match ask(&self.s.view()) {
            Ok(v) => return Some(done(&self.s, v)),
            Err(Miss::Absent) => return Some(Err(wire::ENOENT)),
            Err(Miss::Unknown(_)) if Arc::strong_count(&self.waiters) > WAITERS => return Some(Err(wire::EAGAIN)),
            Err(Miss::Unknown(_)) => {}
        }
        lock(&self.s.waits).insert(unique);
        let (s, token) = (self.s.clone(), self.waiters.clone());
        let wait = move || {
            let till = Instant::now() + INFO_WAIT;
            let mut more = || Instant::now() < till && s.wanted(unique).is_ok();
            let got = safely(|| {
                let got = s.tree.patiently(&mut more, &ask);
                *lock(&s.view) = None; // в запомненном дереве этих файлов ещё нет
                got.ok_or_else(|| s.wanted(unique).err().unwrap_or(wire::ENOENT))
            });
            // Номер папки или файла заводим, только если его ещё ждут: иначе его никто не закроет.
            if s.claim(unique) {
                let r = got.and_then(|v| safely(|| done(&s, v)));
                s.reply(unique, r.as_deref().map_err(|e| *e));
            }
            drop(token);
        };
        self.spawn(wait).err().map(|e| {
            self.s.claim(unique);
            Err(e)
        })
    }

    fn spawn(&mut self, f: impl FnOnce() + Send + 'static) -> Result<(), i32> {
        self.threads.retain(|t| !t.is_finished());
        let t = std::thread::Builder::new().name("fuse-wait".into()).stack_size(256 << 10).spawn(f).map_err(|_| wire::EAGAIN)?;
        self.threads.push(t);
        Ok(())
    }

    fn lookup(&mut self, a: &Ask) -> Option<Done> {
        let (up, name) = match (self.s.path(a.node), a.name()) {
            (Ok(up), Some(name)) if name != "." && name != ".." => (up, name),
            _ => return Some(Err(wire::ENOENT)),
        };
        let path = format!("{up}/{name}");
        self.ask(a.unique, move |v| v.find(&path), move |s, n| Ok(s.show(&up, &n)))
    }

    fn open_dir(&mut self, a: &Ask) -> Option<Done> {
        let path = match self.s.path(a.node) {
            Ok(p) => p,
            Err(e) => return Some(Err(e)),
        };
        self.ask(a.unique, move |v| v.list(&path), |s, l| s.keep_dir(l))
    }

    /// Содержимое, начиная с места, на котором остановились. Первые две строки — сама папка и та,
    /// что над ней.
    fn read_dir(&self, a: &Ask) -> Done {
        let (id, from, max) = (a.u64(0).ok_or(wire::EBADF)?, a.u64(8).ok_or(wire::EBADF)?, a.u32(16).unwrap_or(0) as usize);
        let dirs = lock(&self.s.dirs);
        let list = dirs.get(&id).ok_or(wire::EBADF)?;
        let all = [(".", true), ("..", true)].into_iter().chain(list.iter().map(|n| (&*n.name, n.kind == Kind::Dir)));
        let mut out = Answer::default();
        for (i, (name, dir)) in all.enumerate().skip(usize::try_from(from).unwrap_or(usize::MAX)) {
            // Настоящий номер система узнает, когда спросит об этом имени.
            let was = out.0.len();
            out = out.entry(i as u64 + 2, i as u64 + 1, name, dir);
            if out.0.len() > max.min(READ_MAX) {
                out.0.truncate(was);
                break;
            }
        }
        Ok(out.0)
    }

    /// То, что по этому номеру лежит сейчас. Раздачу могли удалить или заменить.
    fn attr(&self, a: &Ask) -> Done {
        let (path, hash, kind) = {
            let nodes = lock(&self.s.nodes);
            let k = nodes.by_id.get(&a.node).ok_or(wire::ENOENT)?;
            (k.path.clone(), k.hash, k.kind)
        };
        let n = self.s.view().find(&path).map_err(|_| wire::ENOENT)?;
        if (n.hash, n.kind) != (hash, kind) {
            return Err(wire::ENOENT);
        }
        Ok(Answer::default().u64(FRESH).u32(0).u32(0).attr(a.node, len(kind), n.time, self.s.owner).0)
    }

    fn open(&mut self, a: &Ask) -> Done {
        /// Любая запись: `O_WRONLY`, `O_RDWR`.
        const WRITE: u32 = 3;
        let (hash, index, len) = match lock(&self.s.nodes).by_id.get(&a.node) {
            Some(Known { hash: Some(h), kind: Kind::File(i, len), .. }) => (*h, *i, *len),
            Some(_) => return Err(wire::EISDIR),
            None => return Err(wire::ENOENT),
        };
        if a.u32(0).unwrap_or(0) & WRITE != 0 {
            return Err(wire::EROFS);
        }
        if self.files.len() >= FILES {
            return Err(wire::EMFILE);
        }
        /// Не выбрасывать прочитанное раньше. Без этого открыть файл, который кто-то уже ждёт, система
        /// не даёт, пока тот не дождётся.
        const KEEP_CACHE: u32 = 2;
        // Но только пока файл открыт у кого-то ещё: в прочитанном бывает испорченный кусок, который
        // качалка потом скачала заново.
        let flags = if self.files.values().any(|f| (f.hash, f.index) == (hash, index)) { KEEP_CACHE } else { 0 };
        let id = self.s.next.fetch_add(1, Relaxed);
        self.files.insert(id, Open { hash, index, len, tx: None, queue: Arc::default() });
        Ok(opened(id, flags))
    }

    fn read(&mut self, a: &Ask) -> Result<(), i32> {
        let (Some(id), Some(at), Some(len)) = (a.u64(0), a.u64(8), a.u32(16)) else { return Err(wire::EIO) };
        let f = self.files.get(&id).ok_or(wire::EBADF)?;
        let len = (len as u64).min(f.len.saturating_sub(at)).min(READ_MAX as u64) as usize;
        if len == 0 {
            self.s.reply(a.unique, Ok(&[]));
            return Ok(());
        }
        if Arc::strong_count(&f.queue) > QUEUE {
            return Err(wire::EAGAIN);
        }
        let part = Part { unique: a.unique, at, len, came: Instant::now(), _queue: f.queue.clone() };
        if f.tx.is_none() {
            let (tx, rx) = channel();
            let (s, hash, index) = (self.s.clone(), f.hash, f.index);
            self.spawn(move || serve(&s, hash, index, rx))?;
            self.files.entry(id).and_modify(|f| f.tx = Some(tx));
        }
        lock(&self.s.waits).insert(a.unique);
        let sent = self.files[&id].tx.as_ref().is_some_and(|tx| tx.send(part).is_ok());
        // Отказ отправит тот, кто нас позвал.
        if sent || !self.s.claim(a.unique) { Ok(()) } else { Err(wire::EIO) }
    }
}

impl<L: Link> Drop for Session<L> {
    fn drop(&mut self) {
        // Потоки держат устройство: пока они живы, читающие не получат ошибку.
        self.s.close();
        self.files.clear();
        self.threads.drain(..).for_each(|t| drop(t.join()));
    }
}

fn init(a: &Ask) -> Done {
    const MINOR: u32 = 31;
    const ASYNC_READ: u32 = 1;
    const PARALLEL_DIROPS: u32 = 1 << 18;
    const MAX_PAGES: u32 = 1 << 22;
    let (Some(major), Some(minor), Some(ahead), Some(flags)) = (a.u32(0), a.u32(4), a.u32(8), a.u32(12)) else {
        return Err(wire::EPROTO);
    };
    if major < 7 || major == 7 && minor < 23 {
        ts_sys::log!("папка с раздачами: слишком старое ядро Linux, нужно 3.15 или новее");
        return Err(wire::EPROTO);
    }
    let out = Answer::default().u32(7).u32(MINOR);
    if major > 7 {
        return Ok(out.zeros(56).0); // система спросит ещё раз, уже по-нашему
    }
    let flags = flags & (ASYNC_READ | PARALLEL_DIROPS | MAX_PAGES);
    // Фоновых чтений разрешаем столько, чтобы раздачи без пиров не заняли все места у живых.
    // Запись меньше 4 КБ система не принимает даже там, где её нет.
    Ok(out.u32(ahead).u32(flags).u16(2 * FILES as u16).u16(2 * FILES as u16).u32(4096).u32(1_000_000_000).u16(PAGES).u16(0).zeros(32).0)
}

/// Ошибка в нашем коде не должна оставить программу без ответа: она ждала бы его вечно.
fn safely<T>(f: impl FnOnce() -> Result<T, i32>) -> Result<T, i32> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or(Err(wire::EIO))
}

/// Поток одного открытого файла: читает по очереди, как просили.
fn serve<L: Link>(s: &Shared<L>, hash: Hash, index: usize, rx: Receiver<Part>) {
    let (mut reader, mut buf) = (None, vec![]);
    let mut news = Instant::now(); // когда в последний раз пришли данные
    for p in rx {
        if buf.len() < p.len {
            buf.resize(p.len, 0);
        }
        let r = safely(|| fill(s, &mut reader, (hash, index), &p, &mut news, &mut buf[..p.len]));
        if s.claim(p.unique) {
            s.reply(p.unique, r.map(|()| &buf[..p.len]));
        }
    }
}

/// Читает кусок целиком: короткий ответ программа приняла бы за конец файла.
fn fill<L: Link>(
    s: &Shared<L>,
    reader: &mut Option<Box<dyn Reader>>,
    (hash, index): (Hash, usize),
    p: &Part,
    news: &mut Instant,
    buf: &mut [u8],
) -> Result<(), i32> {
    // Срок общий для всей очереди: иначе у раздачи без пиров каждый запрос ждал бы своё.
    let wait = |news: Instant, max| s.wanted(p.unique).map(|()| news.max(p.came).elapsed() < max);
    // Отменённый в очереди не должен задерживать тех, кто за ним.
    s.wanted(p.unique)?;
    let r = loop {
        if let Some(r) = reader {
            break r;
        }
        if !wait(*news, INFO_WAIT)? {
            return Err(wire::EIO);
        }
        // Закрытую раздачу сначала открываем: до описания читать нечего.
        if s.tree.core.open(hash, LOOK).is_some() {
            *reader = Some(s.tree.core.reader(hash, index).map_err(|_| wire::EIO)?);
            *news = Instant::now();
        } else if s.tree.core.list().iter().all(|t| t.hash != hash) {
            return Err(wire::EIO); // раздачу удалили
        } else {
            std::thread::sleep(Duration::from_millis(50)); // отказать качалка может и сразу
        }
    };
    let mut done = 0;
    while done < buf.len() {
        let c = r.next(p.at + done as u64, buf.len() - done, LOOK).map_err(|_| wire::EIO)?;
        let n = match &c {
            Some(Chunk::File { file, at, len }) => {
                let len = (*len).min(buf.len() - done);
                ts_sys::read_at(file, &mut buf[done..done + len], *at).map_err(|_| wire::EIO)?
            }
            Some(Chunk::Memory { data, at, len }) => {
                let len = (*len).min(buf.len() - done);
                buf[done..done + len].copy_from_slice(&data[*at..*at + len]);
                len
            }
            None => {
                if !wait(*news, DATA_WAIT)? {
                    return Err(wire::EIO);
                }
                continue;
            }
        };
        if n == 0 {
            return Err(wire::EIO); // файл кэша короче, чем обещали
        }
        done += n;
        *news = Instant::now();
        s.wanted(p.unique)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_contract::{FileInfo, Phase, Stats, Torrent};
    use ts_module::Card;

    const LEN: usize = 300_000;

    fn data() -> Arc<[u8]> {
        (0..LEN).map(|i| (i % 251) as u8).collect()
    }

    struct Film(Arc<[u8]>, Arc<AtomicBool>);
    impl Reader for Film {
        fn size(&self) -> u64 {
            LEN as u64
        }
        fn next(&mut self, at: u64, max: usize, wait: Duration) -> ts_contract::Result<Option<Chunk>> {
            if self.1.load(SeqCst) {
                std::thread::sleep(wait);
                return Ok(None);
            }
            Ok(Some(Chunk::Memory { data: self.0.clone(), at: at as usize, len: max.min(1000).min(LEN - at as usize) }))
        }
    }

    /// Одна раздача; `known` — известен ли список файлов, `stuck` — данных нет.
    struct Fake {
        known: AtomicBool,
        stuck: Arc<AtomicBool>,
    }
    impl Core for Fake {
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn list(&self) -> Vec<Torrent> {
            let files: Vec<_> = ["T/a/1.mkv", "T/b.srt"].iter().map(|p| FileInfo { path: p.to_string(), len: LEN as u64 }).collect();
            vec![Torrent {
                hash: Hash([1; 20]),
                name: "T".into(),
                phase: Phase::Working,
                size: 0,
                piece_len: 0,
                files: if self.known.load(SeqCst) { files.into() } else { Arc::new([]) },
                trackers: Arc::new([]),
                stats: Stats::default(),
            }]
        }
        fn shelf(&self) -> Vec<(Torrent, Card)> {
            self.list().into_iter().map(|t| (t, Card { title: "Фильм".into(), ..Card::default() })).collect()
        }
        fn open(&self, _: Hash, wait: Duration) -> Option<Torrent> {
            std::thread::sleep(wait.min(Duration::from_millis(20)));
            self.list().into_iter().find(|t| !t.files.is_empty())
        }
        fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
            Ok(Box::new(Film(data(), self.stuck.clone())))
        }
    }

    /// Ответы складываются сюда: номер запроса, ошибка, тело.
    #[derive(Default)]
    struct Inbox(Mutex<HashMap<u64, (i32, Vec<u8>)>>);
    impl Link for Inbox {
        fn send(&self, p: &[IoSlice]) -> io::Result<()> {
            let h = &p[0];
            assert_eq!(h[..4], ((h.len() + p[1].len()) as u32).to_ne_bytes());
            let (e, u) = (i32::from_ne_bytes(h[4..8].try_into().unwrap()), u64::from_ne_bytes(h[8..].try_into().unwrap()));
            assert!(lock(&self.0).insert(u, (-e, p[1].to_vec())).is_none(), "два ответа на {u}");
            Ok(())
        }
    }

    struct Kernel {
        s: Session<Inbox>,
        core: Arc<Fake>,
        unique: u64,
    }

    impl Kernel {
        fn new(known: bool) -> Kernel {
            let core = Arc::new(Fake { known: known.into(), stuck: Arc::default() });
            let shared = Shared::new(Inbox::default(), core.clone(), false, (5, 6));
            Kernel { s: Session::new(Arc::new(shared)), core, unique: 0 }
        }

        fn send(&mut self, op: u32, node: u64, body: Answer) -> u64 {
            self.unique += 1;
            let a = Answer::default().u32((wire::IN + body.0.len()) as u32).u32(op).u64(self.unique).u64(node).zeros(16);
            self.s.handle(&[a.0, body.0].concat());
            self.unique
        }

        fn wait(&self, u: u64) -> Result<Vec<u8>, i32> {
            let till = Instant::now() + Duration::from_secs(10);
            loop {
                if let Some((e, b)) = lock(&self.s.s.link.0).remove(&u) {
                    return if e == 0 { Ok(b) } else { Err(e) };
                }
                assert!(Instant::now() < till, "нет ответа");
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn ask(&mut self, op: u32, node: u64, body: Answer) -> Result<Vec<u8>, i32> {
            let u = self.send(op, node, body);
            self.wait(u)
        }

        fn look(&mut self, up: u64, name: &str) -> Result<u64, i32> {
            self.ask(op::LOOKUP, up, Answer([name.as_bytes(), &[0]].concat())).map(|b| num(&b, 0))
        }

        /// Номер файла `/other/Фильм/a/1.mkv`.
        fn film(&mut self) -> u64 {
            ["other", "Фильм", "a", "1.mkv"].iter().fold(ROOT, |up, n| self.look(up, n).unwrap())
        }
    }

    fn num(b: &[u8], at: usize) -> u64 {
        u64::from_ne_bytes(b[at..at + 8].try_into().unwrap())
    }

    fn part(id: u64, at: usize, len: usize) -> Answer {
        Answer::default().u64(id).u64(at as u64).u32(len as u32).zeros(20)
    }

    #[test]
    fn reads_like_a_disk() {
        let mut k = Kernel::new(true);
        let init = k.ask(op::INIT, 0, Answer::default().u32(7).u32(38).u32(131072).u32(!0)).unwrap();
        assert_eq!(init.len(), 64);
        assert_eq!(k.ask(op::INIT, 0, Answer::default().u32(6).zeros(12)), Err(wire::EPROTO));
        let film = k.film();
        let attr = k.ask(op::GETATTR, film, Answer::default().zeros(16)).unwrap();
        assert_eq!((attr.len(), num(&attr, 16), num(&attr, 24)), (104, film, LEN as u64));
        assert_eq!(k.look(ROOT, "нет"), Err(wire::ENOENT));
        assert_eq!(k.look(film, "x"), Err(wire::ENOENT));
        for flags in [1, 2] {
            assert_eq!(k.ask(op::OPEN, film, Answer::default().u32(flags).u32(0)), Err(wire::EROFS));
        }
        let id = num(&k.ask(op::OPEN, film, Answer::default().u32(0).u32(0)).unwrap(), 0);
        for (at, len) in [(0, 131072), (131072, 4096), (LEN - 10, 4096), (LEN, 10), (LEN + 5, 10), (7, 1)] {
            let want = &data()[at.min(LEN)..(at + len).min(LEN)];
            assert!(k.ask(op::READ, film, part(id, at, len)).unwrap() == want, "{at} {len}");
        }
        k.ask(op::RELEASE, film, Answer::default().u64(id).zeros(16)).unwrap();
        assert_eq!(k.ask(op::READ, film, part(id, 0, 1)), Err(wire::EBADF));
        assert_eq!(k.ask(op::STATFS, ROOT, Answer::default()).unwrap().len(), 80);
        assert_eq!(k.ask(99, ROOT, Answer::default()), Err(wire::ENOSYS));
        // забытое не остаётся в памяти, корень не забывается никогда
        k.send(op::FORGET, film, Answer::default().u64(1));
        k.send(op::BATCH_FORGET, 0, Answer::default().u32(2).u32(0).u64(ROOT).u64(9).u64(film - 1).u64(1));
        let left = lock(&k.s.s.nodes).by_id.len();
        assert_eq!((left, lock(&k.s.s.nodes).by_place.len()), (3, 2));
        assert_eq!(k.ask(op::GETATTR, film, Answer::default().zeros(16)), Err(wire::ENOENT));
    }

    #[test]
    fn lists_in_parts() {
        let mut k = Kernel::new(true);
        let cat = k.look(ROOT, "other").unwrap();
        let dir = k.look(cat, "Фильм").unwrap();
        let id = num(&k.ask(op::OPENDIR, dir, Answer::default().zeros(8)).unwrap(), 0);
        let (mut from, mut seen) = (0, vec![]);
        loop {
            let b = k.ask(op::READDIR, dir, part(id, from, 40)).unwrap();
            if b.is_empty() {
                break;
            }
            let n = u32::from_ne_bytes(b[16..20].try_into().unwrap()) as usize;
            seen.push(String::from_utf8(b[24..24 + n].to_vec()).unwrap());
            from = num(&b, 8) as usize;
        }
        assert_eq!(seen, [".", "..", "a", "b.srt"]);
        k.ask(op::RELEASEDIR, dir, Answer::default().u64(id).zeros(16)).unwrap();
        assert_eq!(k.ask(op::READDIR, dir, part(id, 0, 100)), Err(wire::EBADF));
        assert!(lock(&k.s.s.dirs).is_empty());
    }

    /// Пока один ждёт список файлов или данные, остальные получают ответ, а ожидание отменяется.
    #[test]
    fn waiting_holds_nobody() {
        let mut k = Kernel::new(false);
        let cat = k.look(ROOT, "other").unwrap();
        let dir = k.look(cat, "Фильм").unwrap();
        let (a, b) = (k.send(op::OPENDIR, dir, Answer::default().zeros(8)), k.send(op::OPENDIR, dir, Answer::default().zeros(8)));
        assert!(k.ask(op::GETATTR, ROOT, Answer::default().zeros(16)).is_ok());
        assert!(!lock(&k.s.s.link.0).contains_key(&a));
        k.send(op::INTERRUPT, 0, Answer::default().u64(b));
        assert_eq!(k.wait(b), Err(wire::EINTR));
        k.core.known.store(true, SeqCst);
        assert!(k.wait(a).is_ok());

        k.core.stuck.store(true, SeqCst);
        let film = k.film();
        let first = k.ask(op::OPEN, film, Answer::default().zeros(8)).unwrap();
        assert_eq!(first[8..12], [0; 4]);
        let id = num(&first, 0);
        let (a, b) = (k.send(op::READ, film, part(id, 0, 10)), k.send(op::READ, film, part(id, 10, 10)));
        assert!(k.ask(op::GETATTR, film, Answer::default().zeros(16)).is_ok());
        // отменённый получает ответ сразу, даже если он в очереди за другим
        let c = k.send(op::READ, film, part(id, 20, 10));
        k.send(op::INTERRUPT, 0, Answer::default().u64(c));
        assert_eq!(lock(&k.s.s.link.0).remove(&c).unwrap().0, wire::EINTR);
        k.send(op::INTERRUPT, 0, Answer::default().u64(a));
        assert_eq!(k.wait(a), Err(wire::EINTR));
        // очередь к одному файлу не бесконечна; кэш храним, пока файл открыт ещё кем-то
        let all: Vec<u64> = (0..QUEUE + 5).map(|i| k.send(op::READ, film, part(id, i, 1))).collect();
        assert_eq!(k.wait(all[QUEUE + 4]), Err(wire::EAGAIN));
        let flags = |b: Vec<u8>| u32::from_ne_bytes(b[8..12].try_into().unwrap());
        assert_eq!(flags(k.ask(op::OPEN, film, Answer::default().zeros(8)).unwrap()), 2);
        // конец работы: ожидающий получает ошибку, потоков не остаётся
        let shared = k.s.s.clone();
        let t = Instant::now();
        drop(k);
        assert!(t.elapsed() < Duration::from_secs(3) && Arc::strong_count(&shared) == 1);
        assert_eq!(lock(&shared.link.0)[&b].0, wire::EIO);
        assert!(lock(&shared.waits).is_empty());
    }
}
