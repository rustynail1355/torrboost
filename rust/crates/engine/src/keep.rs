//! Скачивание в обычные файлы: где лежит каждый кусок и какие уже проверены.
//!
//! Файл качается под своим именем или, если просили, с `.part` на конце, пока не проверен целиком. Кусок на границе с невыбранным файлом лежит
//! ещё и весь, отдельным файлом в папке `edges`: без чужой части его не проверить и не раздать. Какие куски готовы, записано в `map`:
//! пишем туда только после того, как данные дошли до диска, поэтому после выключения питания карте можно верить.
//!
//! Блоки пишет поток диска раздачи ([`crate::disk`]), а всё долгое — подготовку, сброс на диск, переименование и
//! полную проверку — делает свой поток [`run`]: плеер, который смотрит ту же раздачу, его не ждёт.

use crate::disk::{Shared, lock, read_exact};
use aws_lc_rs::digest;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ts_contract::{Error, KeepTrouble};

/// Как часто сбрасываем скачанное на диск. Питание пропало — столько работы повторим.
const SAVE: Duration = Duration::from_secs(30);
/// Столько перечитываем за раз: кусок бывает и 64 МБ.
const BITE: usize = 1 << 20;
static TURN: AtomicU64 = AtomicU64::new(1);
const MAGIC: &[u8; 8] = b"TSKEEP1\n";

/// Один выбранный файл.
struct Slot {
    /// Номер в `Layout::files`, с нуля.
    file: usize,
    /// Место в раздаче, байты.
    lo: u64,
    hi: u64,
    path: PathBuf,
    /// Начатый файл помечен окончанием `.part`.
    mark: bool,
    /// Файл готов и носит своё имя.
    ready: AtomicBool,
    /// Писали после последнего сброса на диск.
    dirty: AtomicBool,
}

impl Slot {
    fn part(&self) -> PathBuf {
        if !self.mark {
            return self.path.clone();
        }
        let mut p = self.path.as_os_str().to_owned();
        p.push(".part");
        p.into()
    }

    fn create(&self) -> io::Result<File> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let f = File::options().write(true).create_new(true).open(self.part())?;
        ts_sys::sparse(&f);
        Ok(f)
    }

    fn at(&self) -> PathBuf {
        if self.ready.load(Acquire) { self.path.clone() } else { self.part() }
    }
}

pub struct Keep {
    /// По месту в раздаче.
    slots: Vec<Slot>,
    /// Номера слотов в том порядке, в каком их просили качать.
    order: Vec<usize>,
    /// Файлы, от которых отказались; тоже по месту в раздаче.
    gone: Vec<Slot>,
    root: PathBuf,
    edges: PathBuf,
    map: PathBuf,
    turn: u64,
    /// Кусок заходит и в невыбранный файл: он лежит в `edges` целиком.
    edge: Vec<bool>,
    /// Такие куски, записанные после последнего сброса на диск.
    edges_dirty: Mutex<Vec<usize>>,
    /// Куски, которые нужны выбранным файлам.
    mine: Vec<bool>,
    /// Кусок лежит в файлах, проверен.
    have: Vec<AtomicBool>,
    piece_len: u64,
    /// Что было на диске, сети уже известно: можно писать новое.
    active: AtomicBool,
    /// Скачивание идёт, а не на паузе: только тогда новое пишем в файлы, а не в кэш.
    pub writes: AtomicBool,
    /// Плеерам сейчас ничего не нужно: можно занять диск проверкой.
    pub calm: AtomicBool,
    /// Файлов стало больше, работает уже следующий: проверку бросить.
    pub stop: AtomicBool,
    /// Почему писать дальше нельзя.
    trouble: Mutex<Option<KeepTrouble>>,
    /// Осталось проверить байт: идёт полная проверка.
    pub checking: AtomicU64,
    checked: AtomicU32,
}

/// Часть куска в одном файле: чей файл (`None` — `edges`), место в нём, длина.
type Span = (Option<usize>, u64, u64);

impl Keep {
    pub fn new(sh: &Shared, k: &ts_contract::Keep) -> Result<Keep, Error> {
        let pl = sh.piece_len;
        let slot = |f: &ts_contract::KeepFile| {
            let i = f.file.checked_sub(1).filter(|i| *i < sh.files.len()).ok_or(Error::NoFile)?;
            let (lo, hi) = (sh.files[i].off, sh.files[i].off + sh.files[i].len);
            let (ready, dirty) = (AtomicBool::new(false), AtomicBool::new(false));
            Ok(Slot { file: i, lo, hi, path: f.path.clone(), mark: k.part, ready, dirty })
        };
        let mut slots = k.files.iter().map(slot).collect::<Result<Vec<_>, Error>>()?;
        let gone = k.gone.iter().map(slot).collect::<Result<Vec<_>, Error>>()?;
        let asked: Vec<usize> = slots.iter().map(|s| s.file).collect();
        slots.sort_by_key(|s| (s.lo, s.hi));
        if slots.windows(2).any(|w| w[0].file == w[1].file) {
            return Err(Error::NoFile);
        }
        let at: HashMap<usize, usize> = slots.iter().enumerate().map(|(i, s)| (s.file, i)).collect();
        let order = asked.iter().map(|a| at[a]).collect();
        let mut mine = vec![false; sh.count()];
        for s in slots.iter().filter(|s| s.lo < s.hi) {
            (s.lo / pl..s.hi.div_ceil(pl)).for_each(|p| mine[p as usize] = true);
        }
        let mut keep = Keep {
            slots,
            order,
            gone,
            root: k.root.clone(),
            edges: k.edges.clone(),
            turn: TURN.fetch_add(1, Relaxed),
            map: k.map.clone(),
            edge: vec![],
            edges_dirty: Mutex::default(),
            active: AtomicBool::new(false),
            writes: AtomicBool::new(false),
            calm: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            have: mine.iter().map(|_| AtomicBool::new(false)).collect(),
            mine,
            piece_len: pl,
            trouble: Mutex::default(),
            checking: AtomicU64::new(0),
            checked: AtomicU32::new(0),
        };
        let whole = |p: usize| keep.spans(p as u64 * pl, sh.size(p)).iter().all(|s| s.0.is_some());
        keep.edge = (0..sh.count()).map(|p| keep.mine[p] && !whole(p)).collect();
        Ok(keep)
    }

    /// Обо всех файлах прежней просьбы здесь сказано: нужны они или уже нет.
    pub fn covers(&self, old: &Keep) -> bool {
        let mine: HashSet<_> = self.slots.iter().chain(&self.gone).map(|s| (s.file, &s.path)).collect();
        old.slots.iter().all(|o| mine.contains(&(o.file, &o.path)))
    }

    /// Файлы те же самые.
    pub fn same(&self, other: &Keep) -> bool {
        self.slots.iter().map(|s| (s.file, &s.path)).eq(other.slots.iter().map(|s| (s.file, &s.path)))
    }

    /// Какие файлы уже готовы, знаем сразу. Возвращает куски, которых теперь на месте нет: части в новых файлах или
    /// файл, от которого отказались.
    pub fn inherit(&self, old: &Keep) -> Vec<usize> {
        let was: HashMap<usize, &Slot> = old.slots.iter().map(|s| (s.file, s)).collect();
        let mut out = vec![];
        for s in &self.slots {
            match was.get(&s.file) {
                Some(o) => s.ready.store(o.ready.load(Acquire), Release),
                None => out.extend(self.pieces(s).filter(|p| old.mine[*p])),
            }
        }
        // Кусок стал граничным: целиком его ещё предстоит сложить в `edges`.
        out.extend((0..self.mine.len()).filter(|&p| old.mine[p] && (!self.mine[p] || self.edge[p] && !old.edge[p])));
        out.sort_unstable();
        out.dedup();
        out
    }

    fn pieces(&self, s: &Slot) -> std::ops::Range<usize> {
        if s.lo < s.hi { (s.lo / self.piece_len) as usize..s.hi.div_ceil(self.piece_len) as usize } else { 0..0 }
    }

    /// Новые блоки этого куска писать сразу в файлы.
    pub fn takes(&self, p: usize) -> bool {
        self.mine[p] && self.writes.load(Acquire) && self.active() && !self.has(p)
    }

    pub fn accept(&self) {
        self.active.store(true, Release);
    }

    pub fn active(&self) -> bool {
        self.active.load(Acquire) && self.trouble().is_none()
    }

    pub fn has(&self, p: usize) -> bool {
        self.have[p].load(Acquire)
    }

    pub fn set(&self, p: usize, have: bool) {
        self.have[p].store(have, Release);
    }

    pub fn trouble(&self) -> Option<KeepTrouble> {
        lock(&self.trouble).clone()
    }

    /// Первая причина важнее: остальные — её следствия.
    pub fn fail(&self, why: KeepTrouble) {
        let mut t = lock(&self.trouble);
        if t.is_none() {
            crate::log!("скачивание остановлено: {why}");
            *t = Some(why);
        }
    }

    pub fn fail_io(&self, e: &io::Error) {
        self.fail(match e.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded => KeepTrouble::Full,
            ErrorKind::NotFound => KeepTrouble::Missing(self.absent().unwrap_or_else(|| self.map.clone())),
            _ => KeepTrouble::Io(e.to_string()),
        });
    }

    /// Чего на диске нет: сначала папка, потом файл.
    fn absent(&self) -> Option<PathBuf> {
        let paths = self.slots.iter().map(|s| s.at());
        paths.flat_map(|p| [p.parent().map(Path::to_path_buf), Some(p)]).flatten().find(|p| !p.exists())
    }

    /// Куски в порядке скачивания: от первого до следующего за последним.
    pub fn ranges(&self) -> Vec<(usize, usize)> {
        self.order.iter().map(|i| self.pieces(&self.slots[*i])).filter(|r| !r.is_empty()).map(|r| (r.start, r.end)).collect()
    }

    /// Где лежит отрезок раздачи; `at` — от её начала. Куски, у которых есть чужая часть, лежат в `edges` целиком, а
    /// часть нужного файла — ещё и в нём самом.
    fn spans(&self, mut at: u64, len: u64) -> Vec<Span> {
        let (end, mut out) = (at + len, vec![]);
        while at < end {
            let i = self.slots.partition_point(|s| s.hi <= at);
            let (file, stop) = match self.slots[i..].iter().position(|s| s.lo < s.hi).map(|k| i + k) {
                Some(i) if self.slots[i].lo <= at => (Some(i), self.slots[i].hi.min(end)),
                Some(i) => (None, self.slots[i].lo.min(end)),
                None => (None, end),
            };
            let from = file.map_or(0, |i| at - self.slots[i].lo);
            out.push((file, from, stop - at));
            at = stop;
        }
        out
    }

    fn edge_path(&self, p: usize) -> PathBuf {
        self.edges.join(p.to_string())
    }

    /// Файл с куском: место в файле, где лежит `off` куска, и сколько байт там подряд.
    pub fn open(&self, p: usize, off: u64, len: usize) -> io::Result<(File, u64, usize)> {
        let (i, at, n) = self.spans(p as u64 * self.piece_len + off, len as u64)[0];
        Ok(match i {
            Some(i) => (self.open_slot(i, false)?, at, n as usize),
            None if self.edge[p] => (File::open(self.edge_path(p))?, off, n as usize),
            None => return Err(ErrorKind::NotFound.into()),
        })
    }

    /// Файл мог получить своё имя только что: у нас об этом ещё не записано.
    fn open_slot(&self, i: usize, write: bool) -> io::Result<File> {
        let open = |p: &Path| File::options().read(true).write(write).open(p);
        let s = &self.slots[i];
        open(&s.at()).or_else(|e| {
            if e.kind() != ErrorKind::NotFound {
                return Err(e);
            }
            let f = open(&s.path)?;
            if f.metadata()?.len() == s.hi - s.lo { Ok(f) } else { Err(e) }
        })
    }

    pub fn read(&self, p: usize, off: usize, out: &mut [u8]) -> io::Result<()> {
        let (mut from, len) = (off, out.len());
        while from < off + len {
            let (f, at, n) = self.open(p, from as u64, off + len - from)?;
            read_exact(&f, &mut out[from - off..from - off + n], at)?;
            from += n;
        }
        Ok(())
    }

    fn sum(&self, p: usize, size: usize, b: &mut [u8]) -> io::Result<digest::Digest> {
        let mut ctx = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
        for at in (0..size).step_by(b.len()) {
            let n = b.len().min(size - at);
            self.read(p, at, &mut b[..n])?;
            ctx.update(&b[..n]);
        }
        Ok(ctx.finish())
    }

    /// Пишет блоки подряд с места `off` куска `p`. Файлов не создаёт: пропавший файл — беда, а не повод начать заново.
    pub fn write(&self, p: usize, off: usize, data: &[io::IoSlice]) -> io::Result<()> {
        if self.edge[p] {
            ts_sys::write_at(&File::options().write(true).create(true).truncate(false).open(self.edge_path(p))?, data, off as u64)?;
            let mut d = lock(&self.edges_dirty);
            if d.last() != Some(&p) {
                d.push(p);
            }
        }
        let len: usize = data.iter().map(|d| d.len()).sum();
        let mut skip = 0;
        for (i, at, n) in self.spans(p as u64 * self.piece_len + off as u64, len as u64) {
            let n = n as usize;
            if let Some(i) = i {
                let f = self.open_slot(i, true)?;
                if n == len {
                    ts_sys::write_at(&f, data, at)?;
                } else {
                    ts_sys::write_at(&f, &cut(data, skip, n), at)?;
                }
                self.slots[i].dirty.store(true, Release);
            }
            skip += n;
        }
        Ok(())
    }

    /// Все куски файла на месте.
    fn whole(&self, s: &Slot) -> bool {
        self.pieces(s).all(|p| self.has(p))
    }

    /// Есть целые файлы, которые ещё не носят своего имени.
    fn unnamed(&self) -> bool {
        self.slots.iter().any(|s| !s.ready.load(Acquire) && self.whole(s))
    }

    pub fn show(&self) -> ts_contract::Kept {
        let done = |s: &Slot| {
            let part = |p: usize| s.hi.min((p as u64 + 1) * self.piece_len) - s.lo.max(p as u64 * self.piece_len);
            self.pieces(s).filter(|p| self.has(*p)).map(part).sum()
        };
        ts_contract::Kept {
            ids: self.order.iter().map(|i| self.slots[*i].file + 1).collect(),
            calm: self.calm.load(Relaxed),
            files: self.order.iter().map(|i| &self.slots[*i]).map(|s| (done(s), s.ready.load(Acquire))).collect(),
            ready: self.active.load(Acquire),
            trouble: self.trouble(),
            checking: self.checking.load(Relaxed),
            checked: self.checked.load(Acquire),
            turn: self.turn,
        }
    }

    /// Готовит файлы: находит начатые, заводит новые. Возвращает куски, которые в них уже есть.
    /// Сосед по куску больше не нужен: складывает кусок целиком в `edges`, пока его часть ещё лежит в файле соседа.
    fn save_edge(&self, p: usize, size: usize) -> io::Result<()> {
        let (lo, mut left) = (p as u64 * self.piece_len, size as u64);
        let to = File::options().write(true).create(true).truncate(true).open(self.edge_path(p))?;
        let mut b = vec![0; BITE.min(size)];
        for s in self.slots.iter().chain(&self.gone) {
            let (mut at, end) = (s.lo.max(lo), s.hi.min(lo + size as u64));
            if at >= end {
                continue;
            }
            left -= end - at;
            let from = File::open(s.part()).or_else(|_| File::open(&s.path))?;
            while at < end {
                let n = b.len().min((end - at) as usize);
                read_exact(&from, &mut b[..n], at - s.lo)?;
                ts_sys::write_at(&to, &[io::IoSlice::new(&b[..n])], at - lo)?;
                at += n as u64;
            }
        }
        // Часть лежит в файле, которого и не выбирали.
        if left > 0 {
            return Err(ErrorKind::NotFound.into());
        }
        to.sync_data()
    }

    fn prepare(&self, sh: &Shared) -> io::Result<Vec<usize>> {
        if !self.root.is_dir() {
            self.fail(KeepTrouble::Missing(self.root.clone()));
            return Err(ErrorKind::NotFound.into());
        }
        let (known, mut bits) = self.load()?.unwrap_or_default();
        let known: HashSet<u32> = known.into_iter().collect();
        // От готового файла отказались — его могли и унести. Смотрим раньше, чем забудем куски, общие с новыми файлами.
        let old = |p: usize| bits.get(p / 8).is_some_and(|b| b >> (p % 8) & 1 == 1);
        let gone: Vec<_> = self.gone.iter().filter(|s| !self.pieces(s).all(old)).collect();
        // Файл выбрали только что. Соседние куски могли скачаться раньше, но его части в них нет.
        for p in self.slots.iter().filter(|s| !known.contains(&(s.file as u32))).flat_map(|s| self.pieces(s)) {
            if let Some(b) = bits.get_mut(p / 8) {
                *b &= !(1 << (p % 8));
            }
        }
        let old = |p: usize| bits.get(p / 8).is_some_and(|b| b >> (p % 8) & 1 == 1);
        // Наши файлы были, а нет ни одного: диск не подключён, хотя папка на его месте есть. Новые легли бы на системный.
        let ours: Vec<_> = self.slots.iter().chain(gone).filter(|s| known.contains(&(s.file as u32))).collect();
        if !ours.is_empty() && !ours.iter().any(|s| s.part().exists() || s.path.exists()) {
            self.fail(KeepTrouble::Missing(ours[0].at()));
            return Err(ErrorKind::NotFound.into());
        }
        let mut made = None;
        for s in &self.slots {
            let (part, done) = (std::fs::metadata(s.part()), std::fs::metadata(&s.path));
            if !known.contains(&(s.file as u32)) {
                // Пустой `.part` остался от нас: питание пропало раньше, чем записана карта. Остальное — чужое.
                let foreign = if done.as_ref().is_ok_and(|m| s.mark || m.len() > 0) {
                    Some(s.path.clone())
                } else {
                    part.as_ref().is_ok_and(|m| m.len() > 0).then(|| s.part())
                };
                if let Some(p) = foreign {
                    return Err(io::Error::other(format!("такой файл уже есть: {}", p.display())));
                }
                if part.is_err() {
                    made = Some(s.create()?);
                }
                continue;
            }
            // Файл, в котором по карте что-то есть, обязан быть на месте и не короче, чем мы записали.
            let ready = if s.mark { part.is_err() && done.as_ref().is_ok_and(|m| m.is_file()) } else { self.pieces(s).all(old) };
            s.ready.store(ready, Release);
            let need = self.pieces(s).rev().find(|p| old(*p)).map_or(0, |p| s.hi.min((p as u64 + 1) * self.piece_len) - s.lo);
            match if ready { done } else { part } {
                // Готовый файл другой длины — уже не наш: его правили или заменили.
                Ok(m) if ready && m.len() != s.hi - s.lo => {
                    return Err(io::Error::other(format!("файл изменён или заменён другим: {}", s.path.display())));
                }
                Ok(m) if m.len() > s.hi - s.lo => {
                    return Err(io::Error::other(format!("файл изменён или заменён другим: {}", s.at().display())));
                }
                Ok(m) if m.len() < need => return Err(io::Error::other(format!("файл короче, чем был: {}", s.at().display()))),
                Ok(_) => {}
                Err(_) if need == 0 => made = Some(s.create()?), // терять нечего
                Err(_) => {
                    self.fail(KeepTrouble::Missing(s.part()));
                    return Err(ErrorKind::NotFound.into());
                }
            }
        }
        if self.edge.contains(&true) {
            std::fs::create_dir_all(&self.edges)?;
        }
        // Прежде кусок граничным не был — файл в `edges` от старой попытки, и верить ему нельзя.
        let mut apart = vec![false; self.mine.len()];
        for f in sh.files.iter().enumerate().filter(|(i, f)| f.len > 0 && !known.contains(&(*i as u32))).map(|(_, f)| f) {
            (f.off / self.piece_len..(f.off + f.len).div_ceil(self.piece_len)).for_each(|p| apart[p as usize] = true);
        }
        for p in (0..self.mine.len()).filter(|p| self.edge[*p] && old(*p) && !(apart[*p] && self.edge_path(*p).exists())) {
            // Не вышло, например кончилось место, — кусок скачается заново.
            if self.save_edge(p, sh.size(p) as usize).is_err() {
                let _ = std::fs::remove_file(self.edge_path(p));
            }
        }
        let edge = |p: usize| !self.edge[p] || self.edge_path(p).exists();
        let v = (0..self.mine.len()).filter(|p| self.mine[*p] && old(*p) && edge(*p)).collect();
        // Карта может лежать на другом диске: после сбоя питания она есть, а новых файлов нет. Хватит и одного.
        if let Some(f) = made {
            let _ = f.sync_all();
        }
        // С этой записи пропавший файл — беда, а не новая просьба.
        if known != self.slots.iter().map(|s| s.file as u32).collect() {
            self.put(&bits)?;
        }
        Ok(v)
    }

    /// Какие файлы и куски были у прошлой записи; `None` — её ещё нет. Испорченная — ошибка: молча качать заново нельзя.
    fn load(&self) -> io::Result<Option<(Vec<u32>, Vec<u8>)>> {
        let b = match std::fs::read(&self.map) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            b => b?,
        };
        let bad = || io::Error::other(format!("карта скачанного испорчена: {}", self.map.display()));
        parse(&b, self.mine.len()).map(Some).ok_or_else(bad)
    }

    fn put(&self, bits: &[u8]) -> io::Result<()> {
        let mut b = MAGIC.to_vec();
        b.extend((self.slots.len() as u32).to_be_bytes());
        self.slots.iter().for_each(|s| b.extend((s.file as u32).to_be_bytes()));
        b.extend(bits);
        b.resize(MAGIC.len() + 4 + 4 * self.slots.len() + self.mine.len().div_ceil(8), 0);
        ts_sys::save(&self.map, &b)
    }

    /// Сбрасывает данные на диск, потом записывает карту. Кусок, готовый после снимка, попадёт в следующую.
    fn save(&self) -> io::Result<()> {
        let mut bits = vec![0u8; self.mine.len().div_ceil(8)];
        (0..self.mine.len()).filter(|p| self.has(*p)).for_each(|p| bits[p / 8] |= 1 << (p % 8));
        for (i, s) in self.slots.iter().enumerate() {
            if s.dirty.swap(false, AcqRel) {
                self.open_slot(i, true).and_then(|f| f.sync_data()).inspect_err(|_| s.dirty.store(true, Release))?;
            }
        }
        let mut edges = std::mem::take(&mut *lock(&self.edges_dirty));
        edges.sort_unstable();
        edges.dedup();
        for p in &edges {
            let f = File::options().write(true).open(self.edge_path(*p));
            f.and_then(|f| f.sync_data()).inspect_err(|_| lock(&self.edges_dirty).extend(&edges))?;
        }
        self.put(&bits)
    }

    /// Готовым файлам — их имена. Чужой файл с таким именем не трогаем.
    fn rename(&self) -> io::Result<()> {
        for s in self.slots.iter().filter(|s| !s.ready.load(Acquire) && self.whole(s)) {
            if s.mark && s.path.exists() {
                return Err(io::Error::other(format!("файл с таким именем уже есть: {}", s.path.display())));
            }
            if s.mark {
                std::fs::rename(s.part(), &s.path)?;
            }
            s.ready.store(true, Release);
            crate::log!("скачан файл {}", s.path.display());
        }
        Ok(())
    }
}

/// Файлы и куски из карты; `count` — сколько кусков в раздаче.
fn parse(b: &[u8], count: usize) -> Option<(Vec<u32>, Vec<u8>)> {
    let (n, b) = b.strip_prefix(MAGIC)?.split_first_chunk::<4>()?;
    let (files, bits) = b.split_at_checked((u32::from_be_bytes(*n) as usize).checked_mul(4)?)?;
    let files = files.as_chunks::<4>().0.iter().map(|b| u32::from_be_bytes(*b)).collect();
    (bits.len() == count.div_ceil(8)).then(|| (files, bits.to_vec()))
}

/// Что скачано, если раздача закрыта: номера файлов из карты и сколько байт каждого есть. `None` — карты нет или она
/// испорчена.
pub fn on_disk(map: &Path, l: &crate::torrent::Layout) -> Option<Vec<(usize, u64)>> {
    let (files, bits) = parse(&std::fs::read(map).ok()?, l.hashes.len() / 20)?;
    let one = |i: u32| {
        let f = l.files.get(i as usize)?;
        let (pl, end) = (l.piece_len, f.off + f.len);
        let has = |p: &u64| bits[(p / 8) as usize] >> (p % 8) & 1 == 1;
        let pieces = if f.len > 0 { f.off / pl..end.div_ceil(pl) } else { 0..0 };
        Some((i as usize + 1, pieces.filter(has).map(|p| end.min((p + 1) * pl) - f.off.max(p * pl)).sum()))
    };
    files.into_iter().map(one).collect()
}

/// `n` байт из `data`, начиная с `skip`.
fn cut<'a>(data: &'a [io::IoSlice<'a>], mut skip: usize, mut n: usize) -> Vec<io::IoSlice<'a>> {
    let mut out = vec![];
    for d in data {
        let from = skip.min(d.len());
        skip -= from;
        let len = (d.len() - from).min(n);
        n -= len;
        if len > 0 {
            out.push(io::IoSlice::new(&d[from..from + len]));
        }
    }
    out
}

/// Просьбы к потоку.
pub enum Task {
    /// Кусок записан: пора посмотреть, не готов ли файл.
    Done,
    /// Проверить всё скачанное.
    Check,
    /// Беду исправили: посмотреть заново.
    Again,
}

/// Поток скачивания одной раздачи. `out` говорит сети, какие куски уже лежат в файлах: по ответу на каждую подготовку.
/// Живёт, пока сеть держит другой конец очереди.
pub fn run(sh: Arc<Shared>, k: Arc<Keep>, rx: Receiver<Task>, out: Sender<Vec<usize>>) {
    let start = || match k.prepare(&sh) {
        Ok(v) => drop(out.send(v)),
        Err(e) => k.fail_io(&e),
    };
    start();
    let (mut last, mut new) = (Instant::now(), false);
    loop {
        match rx.recv_timeout(SAVE.saturating_sub(last.elapsed())) {
            Ok(Task::Done) => {
                new = true;
                // Файл готов целиком — имя он получает сразу, а не через полминуты. Собралось всё — сразу и в карту.
                if !k.unnamed() && !k.slots.iter().all(|s| k.whole(s)) {
                    continue;
                }
            }
            Ok(Task::Check) => new |= check(&sh, &k),
            Ok(Task::Again) => {
                if k.trouble().is_some() {
                    // Что успели скачать до беды, не теряем. Не записалось — остаётся прежняя запись.
                    if k.active.swap(false, AcqRel) {
                        let _ = k.save();
                    }
                    *lock(&k.trouble) = None;
                    start();
                    new = true;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        last = Instant::now();
        // Имя файл мог не получить из-за прошлого сбоя.
        if (new || k.writes.load(Acquire) && k.unnamed()) && k.active() {
            match k.save().and_then(|_| k.rename()) {
                Ok(()) => new = false,
                Err(e) => k.fail_io(&e),
            }
        }
    }
    // Раздачу закрывают: записанное не должно пропасть. Беда уже названа — второй раз о ней не говорим.
    if new
        && k.active()
        && let Err(e) = k.save()
    {
        crate::log!("карта скачанного не записана: {e}");
    }
}

/// Перечитывает всё скачанное. Испорченное сеть забудет и скачает заново. `true` — такое нашлось.
fn check(sh: &Shared, k: &Keep) -> bool {
    let ends = || sh.closed.load(Acquire) || k.stop.load(Acquire);
    let all: Vec<usize> = (0..sh.count()).filter(|p| k.has(*p)).collect();
    k.checking.store(all.iter().map(|p| sh.size(*p)).sum(), Relaxed);
    let (mut b, mut bad) = (vec![0; BITE.min(sh.piece_len as usize)], 0);
    for p in all {
        // Фильму нужны и диск, и процессор: проверка подождёт.
        while !k.calm.load(Relaxed) && !ends() {
            std::thread::sleep(Duration::from_millis(100));
        }
        if ends() {
            break;
        }
        match k.sum(p, sh.size(p) as usize, &mut b) {
            Err(e) if e.kind() != ErrorKind::UnexpectedEof => {
                k.fail_io(&e);
                break;
            }
            Ok(s) if s.as_ref() == &sh.hashes[p * 20..p * 20 + 20] => {}
            _ => {
                bad += 1;
                k.set(p, false); // и в карте: перезапуск не должен снова счесть его целым
                lock(&sh.lost).push(p);
            }
        }
        k.checking.fetch_sub(sh.size(p), Relaxed);
    }
    k.checking.store(0, Relaxed);
    k.checked.fetch_add(1, Release);
    crate::log!("скачанное проверено, испорчено кусков: {bad}");
    bad > 0
}
