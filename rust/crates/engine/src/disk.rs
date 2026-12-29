//! Кэш раздачи на диске и поток, который в него пишет. SHA-1 считается по ходу записи, пока
//! данные ещё в памяти.
//!
//! Файл на кусок: `<номер>.<попытка>.part`, пока он качается, и `<номер>.ok`, когда сумма сошлась.
//! Поэтому после перезапуска видно, чему можно верить. Исключение — сбой питания: имя и размер на диске остались, а
//! данные могли не дойти. Поэтому кусок, записанный до последнего включения системы, один раз сверяем с суммой. Уже отданный файл никогда не меняется:
//! неудачный кусок удаляется и качается в новый файл.
//!
//! Без папки кэш в памяти: тот же поток раскладывает блоки по кускам и считает суммы.

use crate::keep::Keep;
use crate::pick::BLOCK;
use crate::rules::unix;
use crate::torrent::{FileInfo, get, int};
use aws_lc_rs::digest;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*, fence};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub type Buf = Box<[u8; BLOCK]>;

pub struct Block {
    pub piece: u32,
    pub block: u32,
    pub len: u32,
    pub buf: Buf,
}

/// Замок, который переживает панику соседа: данные под ним простые, испортиться наполовину не могут.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Место одного читателя (или предзагрузки) в раздаче, байты от её начала.
pub struct Place {
    /// Свой у каждого места: адрес в памяти система может отдать следующему.
    pub id: u64,
    pub lo: u64,
    pub hi: u64,
    pub at: AtomicU64,
    /// Откуда читатель начал или куда перемотал: отсюда считаем старт.
    pub from: AtomicU64,
    /// Откуда читает подряд: всё от этого места до плеера он уже прошёл.
    pub origin: AtomicU64,
    /// Окно плеера в кэше, номера кусков: для карты кэша.
    pub first: AtomicU64,
    pub last: AtomicU64,
    /// После старта или перемотки читатель ещё ни разу не ждал.
    pub fresh: AtomicBool,
    /// Читатель стоит и ждёт этого места (+1); 0 — не ждёт.
    pub wait: AtomicU64,
    /// Когда читали последний раз, секунды.
    pub seen: AtomicU64,
    /// Отдавать только проверенные куски.
    pub safe: bool,
    /// Не читатель, а предзагрузка: качать от `lo` до `hi` и уйти.
    pub preload: bool,
    /// Предзагрузка конца файла.
    pub tail: bool,
    /// Проверка скорости: место само идёт вперёд по скачанному.
    pub test: bool,
    /// Сколько байт кэша досталось предзагрузке. Только убывает: уже набранное не вытесняем ради соседней.
    pub cut: AtomicU64,
}

/// Столько байт от места, где начали читать, — ещё старт.
pub const START: u64 = 16 << 20;

impl Place {
    /// Читатель просит место `off`. Первое чтение и скачок дальше `START` в любую сторону — новый старт: папка на диске
    /// читает разные места одним читателем.
    pub fn go(&self, off: u64, first: bool) {
        if first || off.abs_diff(self.at.load(Relaxed)) > START {
            self.from.store(off, Relaxed);
            self.origin.store(off, Relaxed);
            self.fresh.store(true, Relaxed);
        }
        self.at.store(off, Release);
    }

    /// Места `off` в кэше нет, читатель встал. В первый раз отсюда и считаем старт: всё до этого места уже было скачано,
    /// например предзагрузкой. Дальше `4 * START` это уже не старт, а провал сети посреди фильма.
    pub fn stop(&self, off: u64) {
        if self.fresh.swap(false, Relaxed) && off.saturating_sub(self.from.load(Relaxed)) <= 4 * START {
            self.from.store(off, Relaxed);
        }
        self.wait.store(off + 1, Release);
    }

    /// На месте `at` ещё старт: плеер только начал или перемотал. Предзагрузка — всегда.
    pub fn starting(&self, at: u64) -> bool {
        self.preload || at.saturating_sub(self.from.load(Relaxed)) < START
    }

    /// Предзагрузка: сколько надо, столько и качает; остальные места идут вперёд сами.
    pub fn loading(&self) -> bool {
        self.preload && !self.test
    }

    /// Сколько места займут куски от начала до конца.
    pub fn need(&self, piece_len: u64) -> u64 {
        ((self.hi.div_ceil(piece_len) - self.lo / piece_len) * piece_len).min(self.cut.load(Relaxed))
    }

    /// Куски предзагрузки, которым хватает места: от первого до следующего за последним. У конца файла важен
    /// самый конец: там бывает оглавление.
    pub fn part(&self, piece_len: u64) -> (u64, u64) {
        let (first, next, room) = (self.lo / piece_len, self.hi.div_ceil(piece_len), self.cut.load(Relaxed) / piece_len);
        if self.tail { (first.max(next.saturating_sub(room)), next) } else { (first, next.min(first.saturating_add(room))) }
    }

    pub fn waits(&self) -> Option<u64> {
        self.wait.load(Acquire).checked_sub(1)
    }
}

/// Столько блоков куска лежат в памяти вместе. Память под один блок система округляет: у musl он занимает 18,7 КБ
/// вместо 16, и кэш выходил на 14 % больше заданного.
const GROUP: usize = 16;

/// Соседние блоки одного куска в памяти: по одному, пока не пришли все.
enum Group {
    Parts(Vec<Option<Arc<[u8]>>>),
    Whole(Arc<[u8]>),
}

/// Столько памяти вытесненных групп держим для следующих, по одной на группу: 16 МБ. Новую система выдаёт страницами
/// по 4 КБ и каждую обнуляет: это стоило столько же, сколько само копирование.
const SPARE: usize = 64;
/// Новых блоков нет столько времени — запас возвращаем системе.
const SPARE_IDLE: Duration = Duration::from_secs(5);

/// Одной памятью то, что пришло по частям; `old` — память из запаса.
fn join(parts: &[Arc<[u8]>], old: Option<Arc<[u8]>>) -> Arc<[u8]> {
    let len = parts.iter().map(|p| p.len()).sum();
    let mut all = old.filter(|a| a.len() == len).unwrap_or_else(|| std::iter::repeat_n(0, len).collect());
    if let Some(mut to) = Arc::get_mut(&mut all) {
        for p in parts {
            let (a, b) = to.split_at_mut(p.len());
            a.copy_from_slice(p);
            to = b;
        }
    }
    all
}

/// Верить ли готовому куску; `SPOILED` ждёт, пока его забудут и скачают заново.
const SURE: u8 = 0;
const UNSURE: u8 = 1;
const SPOILED: u8 = 2;
/// Один раз не прочёлся: не прочтётся и во второй — испорчен.
const SHAKY: u8 = 3;
/// На столько вперёд от плеера сомнительные куски сверяем заранее: иначе он вставал бы на каждом испорченном.
const EARLY: u64 = 64 << 20;

/// Общее для сети, диска и читателей одной раздачи с известным описанием.
pub struct Shared {
    /// Папка кэша; `None` — кэш в памяти.
    pub dir: Option<PathBuf>,
    pub name: String,
    pub info: Arc<[u8]>,
    /// Искать пиров можно только через трекер раздачи.
    pub private: bool,
    pub files: Vec<FileInfo>,
    pub hashes: Vec<u8>,
    pub total: u64,
    pub piece_len: u64,
    done: Vec<AtomicBool>,
    /// Готовый кусок с прошлого включения системы: `UNSURE`, пока не сверен с суммой.
    doubt: Vec<AtomicU8>,
    /// Какие блоки уже лежат на диске: их можно читать, не дожидаясь суммы.
    have: Vec<AtomicU64>,
    words: usize,
    /// Сколько раз кусок начинали заново: по нему читатель узнаёт, что открытый файл устарел.
    tries: Vec<AtomicU32>,
    pub used: Vec<AtomicU64>, // когда кусок читали или докачали, секунды
    lock: Mutex<()>,
    cond: Condvar,
    pub pool: Mutex<Vec<Buf>>,
    pub places: Mutex<Vec<Arc<Place>>>,
    pub closed: AtomicBool,
    /// Блоков отдано диску, но ещё не разобрано.
    pub unsaved: AtomicUsize,
    /// Сколько байт забрали плееры.
    pub given: AtomicU64,
    /// Готовые куски, файлов которых читатель не нашёл.
    pub lost: Mutex<Vec<usize>>,
    /// Кэш в памяти: блоки по кускам.
    mem: Mutex<HashMap<u32, Vec<Group>>>,
    /// Память вытесненных групп, которую уже никто не читает.
    spare: Mutex<Vec<Arc<[u8]>>>,
    /// Скачивание в обычные файлы.
    keep: Mutex<Option<Arc<Keep>>>,
    /// Кусок лежит или пишется в них, а не в кэше.
    filed: Vec<AtomicBool>,
}

impl Shared {
    pub fn new(dir: Option<PathBuf>, s: crate::torrent::Layout, info: Arc<[u8]>) -> Shared {
        let n = s.hashes.len() / 20;
        let words = (s.piece_len as usize).div_ceil(BLOCK).div_ceil(64);
        Shared {
            dir,
            name: s.name,
            private: get(&info, "private").and_then(int) == Some(1),
            info,
            files: s.files,
            hashes: s.hashes,
            total: s.total,
            piece_len: s.piece_len,
            done: (0..n).map(|_| AtomicBool::new(false)).collect(),
            doubt: (0..n).map(|_| AtomicU8::new(SURE)).collect(),
            have: (0..n * words).map(|_| AtomicU64::new(0)).collect(),
            words,
            tries: (0..n).map(|_| AtomicU32::new(0)).collect(),
            used: (0..n).map(|_| AtomicU64::new(0)).collect(),
            lock: Mutex::new(()),
            cond: Condvar::new(),
            pool: Mutex::default(),
            places: Mutex::default(),
            closed: AtomicBool::new(false),
            unsaved: AtomicUsize::new(0),
            given: AtomicU64::new(0),
            lost: Mutex::default(),
            mem: Mutex::default(),
            spare: Mutex::default(),
            keep: Mutex::default(),
            filed: (0..n).map(|_| AtomicBool::new(false)).collect(),
        }
    }

    pub fn count(&self) -> usize {
        self.done.len()
    }

    pub fn size(&self, p: usize) -> u64 {
        self.piece_len.min(self.total.saturating_sub(p as u64 * self.piece_len))
    }

    pub fn is_done(&self, p: usize) -> bool {
        self.done[p].load(Acquire)
    }

    pub fn keep(&self) -> Option<Arc<Keep>> {
        lock(&self.keep).clone()
    }

    pub fn is_filed(&self, p: usize) -> bool {
        self.filed[p].load(Acquire)
    }

    /// Файл, в котором лежит место `off` куска: где в нём этот байт и сколько байт подряд.
    pub fn file(&self, p: usize, off: u64, len: usize) -> io::Result<(File, u64, usize)> {
        let k = self.keep().ok_or(io::ErrorKind::NotFound)?;
        // Скачанный файл пропал — это беда: качать его заново без спроса нельзя. А фильм пусть идёт дальше из сети.
        k.open(p, off, len).inspect_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                k.fail_io(e)
            }
        })
    }

    /// Сколько байт куска лежит на диске.
    pub fn written(&self, p: usize) -> u64 {
        if self.is_done(p) {
            return self.size(p);
        }
        let blocks: u32 = self.have[p * self.words..(p + 1) * self.words].iter().map(|w| w.load(Relaxed).count_ones()).sum();
        (blocks as u64 * BLOCK as u64).min(self.size(p))
    }

    /// Сколько байт подряд можно отдать с `at`: не больше `max` и не дальше конца куска.
    pub fn ready(&self, at: u64, max: usize, safe: bool) -> usize {
        let p = (at / self.piece_len) as usize;
        let (off, size) = ((at % self.piece_len) as usize, self.size(p) as usize);
        if self.is_done(p) {
            return (size - off).min(max);
        }
        if safe {
            return 0;
        }
        let mut b = off / BLOCK;
        while b * BLOCK < size && b * BLOCK < off + max && self.have[p * self.words + b / 64].load(Acquire) >> (b % 64) & 1 == 1 {
            b += 1;
        }
        (b * BLOCK).min(size).saturating_sub(off).min(max)
    }

    /// Этот кусок сейчас ждёт кто-то из читателей.
    pub fn wants(&self, p: u32) -> bool {
        lock(&self.places).iter().filter_map(|x| x.waits()).any(|w| w / self.piece_len == p as u64)
    }

    pub fn attempt(&self, p: usize) -> u32 {
        self.tries[p].load(Acquire)
    }

    fn part(&self, p: usize) -> PathBuf {
        self.path(format!("{p}.{}.part", self.attempt(p)))
    }

    fn ok(&self, p: usize) -> PathBuf {
        self.path(format!("{p}.ok"))
    }

    fn path(&self, name: String) -> PathBuf {
        self.dir.as_deref().unwrap_or(Path::new("")).join(name)
    }

    /// Память, в которой лежит блок куска, и его место в ней. Дальше в ней могут лежать следующие блоки.
    pub fn block(&self, p: usize, b: usize) -> Option<(Arc<[u8]>, usize)> {
        match lock(&self.mem).get(&(p as u32))?.get(b / GROUP)? {
            Group::Parts(v) => Some((v.get(b % GROUP)?.clone()?, 0)),
            Group::Whole(all) => Some((all.clone(), b % GROUP * BLOCK)).filter(|x| x.1 < x.0.len()),
        }
    }

    /// Пишет только поток диска, поэтому собрать группу можно без замка: читателей это не держит.
    fn remember(&self, p: usize, b: &Block) {
        let (g, i) = (b.block as usize / GROUP, b.block as usize % GROUP);
        let ready: Vec<Arc<[u8]>> = {
            let mut m = lock(&self.mem);
            let all = m.entry(p as u32).or_insert_with(|| {
                let n = (self.size(p) as usize).div_ceil(BLOCK);
                (0..n).step_by(GROUP).map(|at| Group::Parts(vec![None; GROUP.min(n - at)])).collect()
            });
            let Group::Parts(v) = &mut all[g] else { return };
            v[i] = Some(b.buf[..b.len as usize].into());
            if v.len() < 2 || v.iter().any(|x| x.is_none()) {
                return;
            }
            v.iter().flatten().cloned().collect()
        };
        let old = if ready.len() == GROUP { lock(&self.spare).pop() } else { None };
        let whole = Group::Whole(join(&ready, old));
        if let Some(all) = lock(&self.mem).get_mut(&(p as u32)) {
            all[g] = whole;
        }
    }

    /// Часть готового куска: для пира и для поиска того, кто испортил кусок.
    fn read(&self, f: impl Fn() -> PathBuf, p: usize, begin: usize, len: usize) -> io::Result<Vec<u8>> {
        if let Some(k) = self.keep().filter(|_| self.is_filed(p)) {
            let mut out = vec![0; len];
            k.read(p, begin, &mut out).inspect_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    k.fail_io(e)
                }
            })?;
            return Ok(out);
        }
        let mut out = vec![0; if self.dir.is_some() { len } else { 0 }];
        if self.dir.is_some() {
            read_exact(&File::open(f())?, &mut out, begin as u64)?;
            return Ok(out);
        }
        while out.len() < len {
            let at = begin + out.len();
            let (b, from) = self.block(p, at / BLOCK).ok_or(io::ErrorKind::NotFound)?;
            let part = b.get(from + at % BLOCK..).filter(|x| !x.is_empty()).ok_or(io::ErrorKind::UnexpectedEof)?;
            out.extend_from_slice(&part[..part.len().min(len - out.len())]);
        }
        Ok(out)
    }

    /// `len` байт раздачи с места `at` из готовых кусков.
    fn head(&self, at: u64, len: usize) -> io::Result<Vec<u8>> {
        let mut out = vec![];
        while out.len() < len {
            let at = at + out.len() as u64;
            let (p, off) = ((at / self.piece_len) as usize, at % self.piece_len);
            let n = (self.size(p) - off).min((len - out.len()) as u64) as usize;
            if !self.sound(p)? {
                return Err(io::ErrorKind::InvalidData.into());
            }
            out.extend(self.read(|| self.ok(p), p, off as usize, n)?);
        }
        Ok(out)
    }

    /// Файл куска; пока он открыт, вытеснение ему не мешает.
    pub fn open(&self, p: usize) -> io::Result<File> {
        if !self.sound(p)? {
            return Err(io::ErrorKind::NotFound.into());
        }
        // Между двумя попытками кусок могли переименовать в готовый.
        File::open(self.ok(p)).or_else(|_| File::open(self.part(p))).or_else(|_| File::open(self.ok(p)))
    }

    /// Верен ли готовый кусок. Записанный до включения системы читаем и сверяем с суммой, один раз. Испорченный
    /// сетевой поток забудет и скачает заново. Не прочёлся из-за сбоя, например кончились открытые файлы, — это
    /// ещё не порча: ошибка, а кусок остаётся до второй такой попытки.
    fn sound(&self, p: usize) -> io::Result<bool> {
        let d = &self.doubt[p];
        let was = d.load(Acquire);
        if was == UNSURE || was == SHAKY {
            let now = match self.matches(p) {
                Ok(true) => SURE,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e), // раздачу закрывают
                Err(e) if was == UNSURE && !matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof) => {
                    let _ = d.compare_exchange(UNSURE, SHAKY, AcqRel, Acquire);
                    return Err(e);
                }
                _ => SPOILED,
            };
            // Пока читали, кусок могли вытеснить или сверить рядом: тогда наш ответ уже не нужен.
            if d.compare_exchange(was, now, AcqRel, Acquire).is_ok() && now == SPOILED {
                ts_sys::debug!("кусок {p} в кэше испорчен, качаю заново");
                lock(&self.lost).push(p);
            }
        }
        Ok(d.load(Acquire) == SURE)
    }

    /// Остались ли куски, которым пока не верим.
    fn doubts(&self) -> bool {
        self.doubt.iter().any(|d| d.load(Relaxed) == UNSURE)
    }

    /// Сверяет один сомнительный кусок впереди плеера. `false` — таких нет.
    fn check_ahead(&self) -> bool {
        if self.closed.load(Acquire) {
            return false; // сеть ждёт, пока поток диска закончит
        }
        let at: Vec<u64> = lock(&self.places).iter().map(|x| x.at.load(Relaxed)).collect();
        let near = at.iter().flat_map(|a| a / self.piece_len..=(a + EARLY) / self.piece_len);
        let next = near.map(|p| p as usize).find(|p| self.doubt.get(*p).is_some_and(|d| d.load(Acquire) == UNSURE));
        // Не прочёлся — больше его здесь не трогаем: дойдёт плеер, попробует сам.
        next.is_some_and(|p| self.sound(p).is_ok())
    }

    fn matches(&self, p: usize) -> io::Result<bool> {
        let (path, size) = (self.ok(p), self.size(p));
        let f = File::options().read(true).write(true).open(&path).or_else(|_| File::open(&path))?;
        let (mut ctx, mut at) = (digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY), 0);
        let mut part = vec![0; size.min(1 << 20) as usize];
        while at < size {
            if self.closed.load(Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = (size - at).min(part.len() as u64) as usize;
            read_exact(&f, &mut part[..n], at)?;
            ctx.update(&part[..n]);
            at += n as u64;
        }
        let ok = ctx.finish().as_ref() == &self.hashes[p * 20..p * 20 + 20];
        if ok {
            let _ = f.set_modified(std::time::SystemTime::now()); // при следующем открытии сверять уже не нужно
        }
        Ok(ok)
    }

    /// Забыть кусок: файл удаляется, следующая попытка пойдёт в новый.
    fn forget(&self, p: usize) {
        let (part, ok) = (self.part(p), self.ok(p));
        self.done[p].store(false, Release);
        for w in &self.have[p * self.words..(p + 1) * self.words] {
            w.store(0, Release);
        }
        self.tries[p].fetch_add(1, AcqRel);
        if self.filed[p].swap(false, AcqRel) {
            if let Some(k) = self.keep() {
                k.set(p, false);
            }
            self.doubt[p].store(SURE, Release);
            return;
        }
        if self.dir.is_none() {
            let gone = lock(&self.mem).remove(&(p as u32));
            if self.closed.load(Acquire) {
                return;
            }
            // Группу, которую ещё отправляют плееру, не трогаем: она освободится сама.
            let whole = gone.into_iter().flatten().filter_map(|g| if let Group::Whole(a) = g { Some(a) } else { None });
            let free = whole.filter_map(|mut a| Arc::get_mut(&mut a).is_some_and(|b| b.len() == GROUP * BLOCK).then_some(a));
            let mut spare = lock(&self.spare);
            let room = SPARE - spare.len();
            spare.extend(free.take(room));
            return;
        }
        let _ = std::fs::remove_file(part);
        let _ = std::fs::remove_file(ok);
        self.doubt[p].store(SURE, Release); // последним: иначе читатель успел бы открыть испорченный файл
    }

    /// Кусок лежит в обычных файлах, проверен.
    fn adopt(&self, k: &Keep, p: usize) {
        self.forget(p); // копия в кэше больше не нужна
        k.set(p, true);
        self.filed[p].store(true, Release);
        self.done[p].store(true, Release);
    }

    /// Ждать, пока что-нибудь изменится, но не дольше `d`. `ready` проверяется под замком.
    pub fn sleep(&self, d: Duration, ready: impl Fn() -> bool) {
        let g = lock(&self.lock);
        fence(SeqCst);
        if !ready() {
            drop(self.cond.wait_timeout(g, d));
        }
    }

    pub fn wake(&self) {
        drop(lock(&self.lock));
        self.cond.notify_all();
    }

    /// Раздача закрыта: кэш в памяти не должен ждать, пока уйдёт плеер, который стоит на паузе.
    pub fn empty(&self) {
        lock(&self.mem).clear();
        lock(&self.spare).clear();
    }

    pub fn close(&self) {
        self.closed.store(true, Release);
        self.wake();
    }

    /// Готовые куски от прошлого запуска; всё остальное в папке — мусор и удаляется.
    pub fn restore(&self) -> Vec<usize> {
        // Часы без батарейки после включения идут с 1970 года или отстают: тогда не верим всему, что новее них.
        let (mut out, boot, now) = (vec![], ts_sys::booted(), unix() + 2);
        for e in self.dir.iter().flat_map(std::fs::read_dir).flatten().flatten() {
            let name = e.file_name();
            let p = name.to_str().and_then(|n| n.strip_suffix(".ok")).and_then(|n| n.parse::<usize>().ok()).filter(|p| *p < self.count());
            let Ok(m) = e.metadata() else { continue };
            match p {
                Some(p) if m.len() == self.size(p) => {
                    self.doubt[p].store(if boot == 0 || age(&m) < boot || age(&m) > now { UNSURE } else { SURE }, Release);
                    self.done[p].store(true, Release);
                    self.used[p].store(age(&m), Relaxed);
                    out.push(p);
                }
                _ if ours(&e.path()) => drop(std::fs::remove_file(e.path())),
                _ => {}
            }
        }
        out
    }
}

fn age(m: &std::fs::Metadata) -> u64 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// Файл кэша — наш или прежнего TorrServer (просто номер куска). Чужого в папке не трогаем.
fn ours(p: &Path) -> bool {
    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let n = n.strip_suffix(".ok").or(n.strip_suffix(".part")).unwrap_or(n);
    !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

/// Папка кэша раздачи, которая сейчас не открыта.
#[derive(Debug)]
pub struct Old {
    pub hash: [u8; 20],
    pub size: u64,
    pub used: u64,
}

/// Что осталось в кэше от закрытых раздач и прошлых запусков.
pub fn leftovers(cache: &Path) -> Vec<Old> {
    let (mut out, mut gone) = (vec![], vec![]);
    for e in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        let name = e.file_name();
        if name.to_str().is_some_and(|n| n.ends_with(".del")) {
            gone.push(e.path()); // не успели стереть в прошлый раз
            continue;
        }
        let Some(hash) = name.to_str().filter(|n| n.len() == 40).and_then(crate::torrent::hash) else { continue };
        out.extend(leftover(&e.path(), hash));
    }
    crate::swarm::erase(gone);
    out
}

/// Папка, а не ссылка на неё: по ссылке мы стёрли бы файлы вне кэша.
fn real(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir())
}

pub fn leftover(dir: &Path, hash: [u8; 20]) -> Option<Old> {
    if !real(dir) {
        return None;
    }
    let files = std::fs::read_dir(dir).ok()?.flatten().filter(|f| ours(&f.path())).filter_map(|f| f.metadata().ok());
    let (size, used) = files.fold((0, 0), |a, m| (a.0 + m.len(), a.1.max(age(&m))));
    Some(Old { hash, size, used })
}

/// Файл положили мы, а не прежний TorrServer: он хранит куски просто под номером.
fn made(p: &Path) -> bool {
    ours(p) && p.extension().is_some_and(|x| x == "ok" || x == "part")
}

/// Кэш, который начали мы: в нём есть наши файлы и нет ни чужих, ни от прежнего TorrServer — он может работать рядом.
pub fn made_here(dir: &Path) -> bool {
    let files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    real(dir) && !files.is_empty() && files.iter().all(|p| made(p))
}

pub fn only_ours(dir: &Path) -> bool {
    real(dir) && std::fs::read_dir(dir).into_iter().flatten().flatten().all(|e| ours(&e.path()))
}

/// Стирает кэш раздачи: `all` — вместе с кусками прежнего TorrServer. Чужие файлы и папку с ними оставляет.
/// После `till` бросает недоделанное.
pub fn erase(dir: &Path, all: bool, till: u64) {
    if !real(dir) {
        return;
    }
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| if all { ours(&e.path()) } else { made(&e.path()) }) {
        if crate::rules::now() > till {
            return;
        }
        let _ = std::fs::remove_file(e.path());
    }
    let _ = std::fs::remove_dir(dir);
}

struct Part {
    /// Пишем сразу в обычные файлы.
    keep: Option<Arc<Keep>>,
    wait: Vec<Block>,
    wrote: Vec<bool>,
    nwrote: usize,
    ctx: digest::Context,
    hashed: usize, // блоков подряд с начала уже посчитано
}

const RUN: usize = 32; // писать, когда накопилось столько блоков куска

impl Part {
    fn new(sh: &Shared, p: usize) -> io::Result<Part> {
        let keep = sh.keep().filter(|k| k.takes(p));
        sh.filed[p].store(keep.is_some(), Release);
        if let Some(dir) = sh.dir.as_ref().filter(|_| keep.is_none()) {
            let new = || File::options().write(true).create_new(true).open(sh.part(p));
            new().or_else(|e| match e.kind() {
                io::ErrorKind::NotFound => std::fs::create_dir(dir).and_then(|_| new()), // папку раздачи удалили у нас из-под рук
                _ => Err(e),
            })?;
        }
        let n = (sh.size(p) as usize).div_ceil(BLOCK);
        let ctx = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
        Ok(Part { keep, wait: vec![], wrote: vec![false; n], nwrote: 0, ctx, hashed: 0 })
    }

    fn flush(&mut self, sh: &Shared, p: usize, free: &mut Vec<Buf>) -> io::Result<()> {
        let size = sh.size(p) as usize;
        let mut w = std::mem::take(&mut self.wait);
        w.sort_unstable_by_key(|b| b.block);
        let r = self.write(sh, p, size, &w);
        free.extend(w.into_iter().map(|b| b.buf));
        r
    }

    fn write(&mut self, sh: &Shared, p: usize, size: usize, w: &[Block]) -> io::Result<()> {
        if sh.dir.is_none() && self.keep.is_none() {
            for b in w {
                sh.remember(p, b);
                self.wrote[b.block as usize] = true;
                sh.have[p * sh.words + b.block as usize / 64].fetch_or(1 << (b.block % 64), Release);
            }
            self.nwrote += w.len();
            while self.hashed < self.wrote.len()
                && self.wrote[self.hashed]
                && let Some((b, from)) = sh.block(p, self.hashed)
            {
                self.ctx.update(&b[from..b.len().min(from + BLOCK)]);
                self.hashed += 1;
            }
            return Ok(());
        }
        // Открыт только на время записи: начатых кусков бывает больше, чем система даёт держать файлов.
        let f = match self.keep {
            None => Some(File::options().read(true).write(true).open(sh.part(p))?),
            Some(_) => None,
        };
        let keep = self.keep.clone();
        let (f, keep) = (f.as_ref(), keep.as_ref());
        for run in w.chunk_by(|a, b| a.block + 1 == b.block) {
            let data: Vec<io::IoSlice> = run.iter().map(|b| io::IoSlice::new(&b.buf[..b.len as usize])).collect();
            let at = run[0].block as usize * BLOCK;
            if let Some(f) = f {
                ts_sys::write_at(f, &data, at as u64)?;
            } else if let Some(keep) = keep {
                keep.write(p, at, &data)?;
            }
            for b in run {
                self.wrote[b.block as usize] = true;
                sh.have[p * sh.words + b.block as usize / 64].fetch_or(1 << (b.block % 64), Release);
            }
            self.nwrote += run.len();
        }
        // сумма: что лежит в памяти — оттуда, что записано раньше — читаем обратно
        let mut k = w.partition_point(|b| (b.block as usize) < self.hashed);
        let mut back = vec![];
        while self.hashed < self.wrote.len() && self.wrote[self.hashed] {
            if k < w.len() && w[k].block as usize == self.hashed {
                self.ctx.update(&w[k].buf[..w[k].len as usize]);
                self.hashed += 1;
                k += 1;
                continue;
            }
            let stop = if k < w.len() { w[k].block as usize } else { self.wrote.len() };
            let mut e = self.hashed;
            while e < stop && e < self.hashed + 16 && self.wrote[e] {
                e += 1;
            }
            let (a, b) = (self.hashed * BLOCK, (e * BLOCK).min(size));
            back.resize(b - a, 0);
            if let Some(f) = f {
                read_exact(f, &mut back, a as u64)?;
            } else if let Some(keep) = keep {
                keep.read(p, a, &mut back)?;
            }
            self.ctx.update(&back);
            self.hashed = e;
        }
        Ok(())
    }
}

pub fn read_exact(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = ts_sys::read_at(f, buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

pub enum Job {
    Blocks(Vec<Block>),
    /// Кусок больше не нужен или начинается заново.
    Drop(usize),
    /// Блок для пира.
    Read(Ask),
    /// Длительность фильма, который начинается здесь; его начало уже скачано.
    Duration(u64, usize),
    /// Скачивание в файлы: прежнее, если было, кончилось.
    Keep(Arc<Keep>),
    /// Эти куски уже лежат в файлах. Пустой список — больше таких нет, новое можно писать туда же.
    Adopt(Vec<usize>),
    /// Перенести готовый кусок из кэша в файлы.
    Import(usize),
    /// Скачивание встало: накопленные блоки не держать в памяти.
    Rest,
    #[cfg(test)]
    Fall,
}

/// Что просит пир: место в таблице, номер соединения, кусок, начало, длина.
#[derive(Clone, Copy, PartialEq)]
pub struct Ask {
    pub peer: usize,
    pub serial: u64,
    pub piece: u32,
    pub begin: u32,
    pub len: u32,
}

pub enum Out {
    /// Куски, которые лежат в кэше с прошлого раза: первый ответ потока диска.
    Restored(Vec<usize>),
    Checked(Checked),
    Read(Ask, Vec<u8>),
    Duration(u64, Option<crate::pace::Head>),
    /// Кусок записать не удалось. `Job::Drop` в ответ обязателен: до него блоки куска не принимаются. Без причины — о ней
    /// уже сказало скачивание в файлы.
    Failed(usize, Option<io::Error>),
    /// Кусок перенесён в файлы; `false` — его в кэше уже нет или он испорчен.
    Imported(usize, Option<bool>),
}

/// Кусок проверен. Суммы блоков нужны, только если он хоть раз не сошёлся: по ним ищут, кто испортил.
pub struct Checked {
    pub piece: usize,
    pub ok: bool,
    /// Лежит в обычных файлах, а не в кэше.
    pub filed: bool,
    pub sums: Vec<u64>,
}

fn sums(b: &[u8]) -> Vec<u64> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    b.chunks(BLOCK).map(|c| BuildHasherDefault::<DefaultHasher>::default().hash_one(c) | 1).collect()
}

struct Disk<'a> {
    sh: &'a Shared,
    tx: Sender<Out>,
    parts: HashMap<u32, Part>,
    broken: HashSet<u32>, // не записались, ждём Job::Drop
    failed: HashSet<u32>, // хоть раз не сошлась сумма
    free: Vec<Buf>,
}

/// Для проверок: пока жив ответ, поток диска этой раздачи не заканчивает работу.
#[cfg(test)]
pub fn hold(hash: [u8; 20]) -> Arc<()> {
    let a = Arc::new(());
    lock(&HELD).push((hash, Arc::downgrade(&a)));
    a
}

#[cfg(test)]
static HELD: Mutex<Vec<([u8; 20], std::sync::Weak<()>)>> = Mutex::new(vec![]);

#[cfg(test)]
pub fn held(hash: [u8; 20]) {
    let all: Vec<_> = lock(&HELD).iter().filter(|h| h.0 == hash).map(|h| h.1.clone()).collect();
    while all.iter().any(|h| h.strong_count() > 0) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Поток диска: живёт, пока сеть держит другой конец очереди.
pub fn run(sh: Arc<Shared>, rx: Receiver<Job>, tx: Sender<Out>) {
    let mut d = Disk { sh: &sh, tx, parts: HashMap::new(), broken: HashSet::new(), failed: HashSet::new(), free: vec![] };
    let mut fresh = Instant::now(); // когда пришли последние блоки
    loop {
        // Пока в кэше есть сомнительные куски, свободное время уходит на те, что впереди плеера.
        let job = match rx.try_recv() {
            Err(TryRecvError::Empty) if sh.check_ahead() => continue,
            Err(TryRecvError::Empty) if sh.doubts() => match rx.recv_timeout(Duration::from_secs(1)) {
                Err(RecvTimeoutError::Timeout) => continue,
                r => r.ok(),
            },
            Err(TryRecvError::Empty) if !lock(&sh.spare).is_empty() => {
                // От просьб пиров срок не продлевается: им запас не нужен.
                match rx.recv_timeout(SPARE_IDLE.saturating_sub(fresh.elapsed())) {
                    Err(RecvTimeoutError::Timeout) => {
                        *lock(&sh.spare) = vec![];
                        continue;
                    }
                    r => r.ok(),
                }
            }
            Err(TryRecvError::Empty) => rx.recv().ok(),
            r => r.ok(),
        };
        let Some(job) = job else { return };
        match job {
            Job::Blocks(v) => {
                fresh = Instant::now();
                for b in v {
                    sh.unsaved.fetch_sub(1, Relaxed);
                    // Раздачу закрывают: ждать записи очереди некому, а сеть ждёт нас.
                    if !sh.closed.load(Acquire) {
                        d.block(b);
                    }
                }
            }
            Job::Drop(p) => {
                d.parts.remove(&(p as u32));
                d.broken.remove(&(p as u32));
                sh.forget(p);
                continue;
            }
            Job::Read(a) => {
                let p = a.piece as usize;
                // Пока просьба ждала, кусок могли вытеснить и начать качать заново: непроверенное чужому не отдаём.
                let data = if sh.is_done(p) && sh.sound(p).unwrap_or(false) {
                    sh.read(|| sh.ok(p), p, a.begin as usize, a.len as usize)
                } else {
                    Ok(vec![])
                };
                let _ = d.tx.send(Out::Read(a, data.unwrap_or_default()));
                continue;
            }
            Job::Duration(at, len) => {
                let _ = d.tx.send(Out::Duration(at, sh.head(at, len).ok().and_then(|b| crate::pace::head(&b))));
                continue;
            }
            Job::Keep(k) => {
                // Начатое для прежнего набора туда не дописать: лишний файл сейчас сотрут, а новому целым такой кусок не станет.
                for p in d.parts.extract_if(|_, x| x.keep.is_some()).map(|(p, _)| p) {
                    d.broken.insert(p);
                    let _ = d.tx.send(Out::Failed(p as usize, None));
                }
                *lock(&sh.keep) = Some(k);
                continue;
            }
            Job::Adopt(v) => {
                let Some(k) = sh.keep() else { continue };
                if v.is_empty() {
                    // Записано для прежнего набора файлов, пока готовили этот: качаем заново.
                    lock(&sh.lost).extend((0..sh.count()).filter(|p| sh.is_done(*p) && sh.is_filed(*p) && !k.has(*p)));
                    k.accept();
                }
                for p in v {
                    d.parts.remove(&(p as u32));
                    d.broken.remove(&(p as u32));
                    sh.adopt(&k, p);
                }
                sh.wake();
                continue;
            }
            Job::Rest => {
                let mut bad = vec![];
                for (p, part) in d.parts.iter_mut().filter(|(_, x)| x.keep.is_some() && !x.wait.is_empty()) {
                    if let Err(e) = part.flush(&sh, *p as usize, &mut d.free) {
                        bad.push((*p, e));
                    }
                }
                bad.into_iter().for_each(|(p, e)| d.fail(p, e));
            }
            Job::Import(p) => {
                let ok = d.import(p);
                let _ = d.tx.send(Out::Imported(p, ok));
                continue;
            }
            #[cfg(test)]
            Job::Fall => panic!("сбой диска для проверки"),
        }
        d.awaited();
        if !d.free.is_empty() {
            let mut pool = lock(&sh.pool);
            pool.append(&mut d.free);
            pool.truncate(if sh.dir.is_some() { 1024 } else { 128 });
        }
    }
}

impl Disk<'_> {
    fn fail(&mut self, p: u32, e: io::Error) {
        self.parts.remove(&p);
        self.broken.insert(p);
        let filed = self.sh.keep().filter(|_| self.sh.is_filed(p as usize));
        let e = match filed {
            Some(k) => {
                k.fail_io(&e);
                None
            }
            None => Some(e),
        };
        let _ = self.tx.send(Out::Failed(p as usize, e));
    }

    /// Переносит готовый кусок из кэша в файлы.
    fn import(&mut self, p: usize) -> Option<bool> {
        let sh = self.sh;
        let k = sh.keep().filter(|k| k.takes(p) && sh.is_done(p) && !sh.is_filed(p))?;
        let (size, mut ctx) = (sh.size(p) as usize, digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY));
        for at in (0..size).step_by(1 << 20) {
            let Ok(b) = sh.read(|| sh.ok(p), p, at, (size - at).min(1 << 20)) else { return Some(false) };
            ctx.update(&b);
            if let Err(e) = k.write(p, at, &[io::IoSlice::new(&b)]) {
                k.fail_io(&e);
                return None;
            }
        }
        // Не сошлось — записанное не считается: кусок скачается заново.
        if ctx.finish().as_ref() != &sh.hashes[p * 20..p * 20 + 20] {
            return Some(false);
        }
        sh.adopt(&k, p);
        sh.wake();
        Some(true)
    }

    fn block(&mut self, b: Block) {
        let (p, sh) = (b.piece, self.sh);
        if self.broken.contains(&p) {
            self.free.push(b.buf);
            return;
        }
        let part = match self.parts.entry(p) {
            Entry::Occupied(x) => x.into_mut(),
            Entry::Vacant(x) => match Part::new(sh, p as usize) {
                Ok(new) => x.insert(new),
                Err(e) => return self.fail(p, e),
            },
        };
        part.wait.push(b);
        let full = part.nwrote + part.wait.len() == part.wrote.len();
        if part.wait.len() < RUN && !full && (sh.dir.is_some() || part.keep.is_some()) {
            return;
        }
        if let Err(e) = part.flush(sh, p as usize, &mut self.free) {
            return self.fail(p, e);
        }
        if full && let Some(part) = self.parts.remove(&p) {
            self.check(p, part);
        }
    }

    fn check(&mut self, p: u32, part: Part) {
        let (sh, i) = (self.sh, p as usize);
        // Пока кусок качался, выбрали ещё файлы: части нового файла в нём нет.
        if part.keep.as_ref().is_some_and(|k| sh.keep().is_none_or(|now| !Arc::ptr_eq(k, &now))) {
            self.broken.insert(p);
            let _ = self.tx.send(Out::Failed(i, None));
            return;
        }
        let ok = part.ctx.finish().as_ref() == &sh.hashes[i * 20..i * 20 + 20];
        let mut s = vec![];
        if !ok || self.failed.contains(&p) {
            s = sh.read(|| sh.part(i), i, 0, sh.size(i) as usize).map_or(vec![], |b| sums(&b));
        }
        if ok {
            if let Some(k) = &part.keep {
                k.set(i, true);
            } else if sh.dir.is_some()
                && let Err(e) = std::fs::rename(sh.part(i), sh.ok(i))
            {
                return self.fail(p, e);
            }
            self.failed.remove(&p);
            sh.used[i].store(unix(), Relaxed);
            sh.done[i].store(true, Release);
        } else {
            self.failed.insert(p);
            sh.forget(i);
        }
        let _ = self.tx.send(Out::Checked(Checked { piece: i, ok, filed: part.keep.is_some(), sums: s }));
    }

    /// Куски, которых ждут читатели, пишем сразу, а не копим.
    fn awaited(&mut self) {
        fence(SeqCst);
        let v: Vec<u64> = lock(&self.sh.places).iter().filter_map(|x| x.waits()).collect();
        if v.is_empty() {
            return;
        }
        for w in v {
            let p = (w / self.sh.piece_len) as u32;
            if let Some(part) = self.parts.get_mut(&p)
                && !part.wait.is_empty()
                && let Err(e) = part.flush(self.sh, p as usize, &mut self.free)
            {
                self.fail(p, e);
            }
        }
        self.sh.wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::torrent::Layout;

    /// Питание пропало: имя и размер куска на диске есть, а данных нет. Верный с того же времени остаётся.
    #[test]
    fn pieces_from_before_the_boot_are_checked() {
        let dir = std::env::temp_dir().join(format!("ts-doubt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = vec![7u8; BLOCK];
        let sum = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &good);
        let layout =
            || Layout { hashes: sum.as_ref().repeat(4), piece_len: BLOCK as u64, total: 4 * BLOCK as u64, ..Layout::empty(String::new()) };
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1000);
        let ahead = std::time::SystemTime::now() + Duration::from_secs(9999);
        for (p, data, time) in
            [(0, &vec![0; BLOCK], Some(old)), (1, &good, Some(old)), (2, &vec![0; BLOCK], None), (3, &vec![0; BLOCK], Some(ahead))]
        {
            let path = dir.join(format!("{p}.ok"));
            std::fs::write(&path, data).unwrap();
            if let Some(t) = time {
                File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
            }
        }
        let sh = Shared::new(Some(dir.clone()), layout(), vec![].into());
        assert_eq!(sh.restore().len(), 4);
        assert_eq!(sh.open(0).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(sh.open(0).is_err() && sh.head(0, 10).is_err());
        assert!(sh.open(1).is_ok() && sh.open(2).is_ok(), "записанное после включения не перечитываем");
        assert_eq!(*lock(&sh.lost), [0], "просим скачать заново один раз");
        sh.forget(0);
        assert!(!sh.is_done(0) && sh.sound(0).unwrap());
        let again = Shared::new(Some(dir.clone()), layout(), vec![].into());
        again.restore();
        assert_eq!(again.doubt[1].load(Acquire), SURE, "второй раз не сверяем");
        // Впереди плеера испорченное находится до того, как он дойдёт; часы при записи убежали вперёд.
        assert!(!again.check_ahead() && again.doubts(), "никто не смотрит");
        lock(&again.places).push(Arc::new(crate::api::place(0, 4 * BLOCK as u64, false, false)));
        assert!(again.check_ahead() && !again.check_ahead() && !again.doubts());
        assert_eq!(*lock(&again.lost), [3]);
        // Не читается совсем (здесь вместо файла папка): второй раз считаем испорченным, а не стоим на нём.
        std::fs::remove_file(dir.join("1.ok")).unwrap();
        std::fs::create_dir(dir.join("1.ok")).unwrap();
        again.doubt[1].store(UNSURE, Release);
        assert!(again.sound(1).is_err() && !again.doubts() && !again.sound(1).unwrap());
        assert_eq!(*lock(&again.lost), [3, 1]);
        // Раздачу закрывают: сверка бросает кусок на полпути и не судит о нём.
        again.doubt[2].store(UNSURE, Release);
        again.close();
        assert!(!again.check_ahead() && again.sound(2).is_err() && again.doubt[2].load(Acquire) == UNSURE);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Память вытесненного куска достаётся следующему, но не раньше, чем её дочитает плеер, и не навсегда.
    #[test]
    fn memory_of_gone_pieces_is_used_again() {
        let size = GROUP * BLOCK;
        let layout = Layout { hashes: vec![0; 60], piece_len: size as u64, total: 3 * size as u64, ..Layout::empty(String::new()) };
        let sh = Shared::new(None, layout, vec![].into());
        let fill = |p: usize| {
            (0..GROUP as u32).for_each(|block| {
                sh.remember(p, &Block { piece: p as u32, block, len: BLOCK as u32, buf: Box::new([(p * 100) as u8 + block as u8; BLOCK]) })
            });
            let all = sh.block(p, 0).unwrap().0;
            assert!(all.len() == size && all.chunks(BLOCK).zip(0..).all(|(b, i)| b.iter().all(|x| *x == (p * 100) as u8 + i)));
            all
        };
        let spare = || lock(&sh.spare).len();
        let was = fill(0).as_ptr();
        sh.forget(0);
        assert_eq!(spare(), 1);
        let playing = fill(1);
        assert!(playing.as_ptr() == was && spare() == 0);
        sh.forget(1);
        assert!(spare() == 0 && fill(2).as_ptr() != was && playing[0] == 100, "её ещё отправляют плееру");
        sh.forget(2);
        assert_eq!(spare(), 1);
        sh.empty();
        assert_eq!(spare(), 0);
        fill(0);
        sh.close();
        sh.forget(0);
        assert_eq!(spare(), 0, "раздача закрыта — запас не нужен");
    }

    /// Кусок вытеснили и качают заново, а просьба пира о нём ещё в очереди: непроверенное чужому не отдаём.
    #[test]
    fn peers_get_only_checked_blocks() {
        let layout = Layout { hashes: vec![0; 20], piece_len: 2 * BLOCK as u64, total: 2 * BLOCK as u64, ..Layout::empty(String::new()) };
        let sh = Arc::new(Shared::new(None, layout, vec![].into()));
        let ((tx, jobs), (out, rx)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        sh.unsaved.store(1, Relaxed);
        tx.send(Job::Blocks(vec![Block { piece: 0, block: 0, len: BLOCK as u32, buf: Box::new([7; BLOCK]) }])).unwrap();
        tx.send(Job::Read(Ask { peer: 0, serial: 1, piece: 0, begin: 0, len: BLOCK as u32 })).unwrap();
        drop(tx);
        run(sh, jobs, out);
        let Ok(Out::Read(_, data)) = rx.recv() else { panic!("нет ответа") };
        assert!(data.is_empty());
    }
}
