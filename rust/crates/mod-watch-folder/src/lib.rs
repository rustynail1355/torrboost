//! Папка с .torrent: положили файл — раздача появилась в списке, а файл удалён. Как и TorrServer,
//! берёт только то, что положили при включённом модуле: прежние файлы не трогает.
//!
//! Папку перечитываем, а не ждём сигналов системы: на сетевых дисках и в папках, подключённых к
//! Docker из Windows, они не приходят.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs::Metadata;
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::Thread;
use std::time::{Duration, Instant, SystemTime};
use ts_contract::Error;
use ts_module::{Context, Core, Def, Module};

pub const DEF: Def = Def { id: "watch_folder", default: false, paths: &[], events: false, start };

const EVERY: Duration = Duration::from_secs(1);
/// На чтение папки уходит не больше такой доли времени: медленный сетевой диск спрашиваем реже.
const SHARE: u32 = 50;
const RARELY: Duration = Duration::from_secs(60);
/// Через сколько повторять, если дело не в файле: занят, кончилось место.
const AGAIN: Duration = Duration::from_secs(10);
/// С каждой неудачей ждём вдвое дольше, но не больше этого: сотня файлов при полной базе не зальёт журнал.
const AGAIN_MAX: Duration = Duration::from_secs(300);
/// `ts_sys::place` там, где система места не говорит.
const UNKNOWN: (u64, u64) = (0, 0);
/// Столько после правки файл считается недавним.
const FRESH: Duration = Duration::from_secs(60);
/// Описание раздачи длиннее в базу не поместится.
const FILE_MAX: u64 = 32 << 20;

/// Дольше не ждём ни первого чтения папки, ни конца работы: зависший сетевой диск не должен держать
/// ни запуск сервера, ни страницу настроек.
const HANG: Duration = Duration::from_secs(3);

struct Watch {
    stop: Arc<AtomicBool>,
    work: Thread,
    /// Закрывается, когда поток закончил.
    done: Mutex<Receiver<()>>,
}

impl Module for Watch {}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.work.unpark();
        // Не дождались — диск завис. Очнувшись, поток увидит `stop` и ничего не добавит и не удалит.
        let _ = self.done.get_mut().unwrap_or_else(PoisonError::into_inner).recv_timeout(HANG);
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let path = PathBuf::from(c.set.get("path").map_or("", |p| p.trim()));
    if path.as_os_str().is_empty() {
        return Err("сначала задайте папку: строка path в разделе [watch_folder]".into());
    }
    if !path.is_absolute() {
        return Err("нужен полный путь к папке".into());
    }
    // Пустой файл — вопрос, можно ли вообще писать в базу: иначе узнали бы об этом на первом файле.
    if let Err(Error::Unsupported(why)) = c.core.store(b"") {
        return Err(why.into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let ((first, begun), (end, done)) = (channel(), channel::<()>());
    let (stopped, dir, folder) = (stop.clone(), c.dir, Folder::new(path, c.core));
    let work = move || {
        // Порядок важен: сначала отпускаем базу, потом говорим, что закончили.
        let _end = end;
        let mut folder = folder;
        let r = folder.begin(&dir);
        folder.lost = r.is_err();
        // Если ответа уже не ждут, папку пробуем и дальше: диск мог просто долго просыпаться.
        if first.send(r.clone()).is_err()
            && let Err(e) = r
        {
            ts_sys::log!("папка с .torrent: {e}");
            if folder.own {
                return;
            }
        }
        let mut wait = EVERY;
        while !stopped.load(Relaxed) {
            std::thread::park_timeout(wait);
            let t = Instant::now();
            folder.look(&|| stopped.load(Relaxed));
            wait = (t.elapsed() * SHARE).clamp(EVERY, RARELY);
        }
    };
    let work = std::thread::Builder::new().name("watch".into()).stack_size(512 << 10).spawn(work).map_err(|e| e.to_string())?;
    let watch = Watch { stop, work: work.thread().clone(), done: Mutex::new(done) };
    match begun.recv_timeout(HANG) {
        Ok(Err(e)) => return Err(e),
        Ok(Ok(())) => {}
        Err(_) => ts_sys::log!("папка с .torrent долго не отвечает, жду её"),
    }
    Ok(Box::new(watch))
}

/// По чему видно, что файл изменился.
type Mark = (Option<SystemTime>, u64);
/// Что за папка и какие в ней файлы .torrent.
type List = ((u64, u64), Vec<(OsString, Mark)>);

fn mark(m: &Metadata) -> Mark {
    (m.modified().ok(), m.len())
}

/// Файл, который уже видели и пока не берём.
struct Seen {
    mark: Mark,
    /// Попробовать снова и без изменений; `None` — ждать, пока файл изменится.
    again: Option<Instant>,
    /// Сколько ждали в прошлый раз.
    wait: Duration,
}

struct Folder {
    path: PathBuf,
    core: Arc<dyn Core>,
    place: (u64, u64),
    seen: HashMap<OsString, Seen>,
    /// Папка не читалась в прошлый раз, и об этом уже сказано.
    lost: bool,
    /// Это база самого сервера: трогать нельзя.
    own: bool,
}

impl Folder {
    fn new(path: PathBuf, core: Arc<dyn Core>) -> Folder {
        Folder { path, core, place: (0, 0), seen: HashMap::new(), lost: false, own: false }
    }

    /// Первое чтение: всё, что уже лежит, — прежнее.
    fn begin(&mut self, conf: &Path) -> Result<(), String> {
        let now = self.list().map_err(|e| format!("папка не открывается: {e}"))?;
        // Свои файлы .torrent сервер принял бы за новые и удалил. Папку узнаём и по пути, и по месту на
        // диске: в Docker одну и ту же подключают под двумя именами.
        let real = |p: &Path| std::fs::canonicalize(p).ok();
        let base = conf.join("torrents");
        let same = std::fs::metadata(&base).is_ok_and(|m| now.0 != UNKNOWN && ts_sys::place(&m) == now.0);
        let paths = [real(&base), real(conf).map(|d| d.join("torrents"))];
        self.own = same || real(&self.path).is_some_and(|p| paths.contains(&Some(p)));
        if self.own {
            return Err("это папка базы самого сервера, выберите другую".into());
        }
        self.settle(now, false);
        Ok(())
    }

    /// Всё, что лежит сейчас, — прежнее. `keep` — кроме тех, кого и так собирались пробовать снова.
    fn settle(&mut self, (place, files): List, keep: bool) {
        self.place = place;
        let mut was = std::mem::take(&mut self.seen);
        for (n, mark) in files {
            let old = was.remove(&n).filter(|s| keep && s.mark == mark);
            let s = old.unwrap_or(Seen { mark, again: None, wait: AGAIN });
            self.seen.insert(n, s);
        }
    }

    /// Ошибка с любым файлом — ошибка всей папки: пропущенный файл потом показался бы новым.
    fn list(&self) -> io::Result<List> {
        let place = || Ok::<_, io::Error>(ts_sys::place(&std::fs::metadata(&self.path)?));
        let was = place()?;
        let mut files = vec![];
        for f in std::fs::read_dir(&self.path)? {
            let f = f?;
            if !Path::new(&f.file_name()).extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) {
                continue;
            }
            match std::fs::metadata(f.path()) {
                // Очередь или устройство читать нельзя: зависнем.
                Ok(m) if m.is_file() => files.push((f.file_name(), mark(&m))),
                Ok(_) => {}
                // Унесли между двумя вопросами, или это ссылка в никуда.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        // Диск могли подключить, пока читали.
        if place()? != was { Err(io::Error::other("папку подменили")) } else { Ok((was, files)) }
    }

    fn look(&mut self, stop: &dyn Fn() -> bool) {
        let (place, files) = match self.list() {
            Ok(l) => l,
            Err(e) => {
                if !std::mem::replace(&mut self.lost, true) {
                    ts_sys::log!("папка с .torrent не читается: {e}");
                }
                return;
            }
        };
        if stop() {
            return;
        }
        // Подключили, отключили или сменили диск. Иначе вся коллекция на нём показалась бы новой и была бы
        // удалена. После перерыва узнать диск нельзя, поэтому и тогда прежним считаем всё.
        if std::mem::take(&mut self.lost) || place != self.place {
            ts_sys::log!("папка с .torrent снова читается: беру только то, что положат с этой минуты");
            let keep = place == self.place;
            return self.settle((place, files), keep);
        }
        self.seen.retain(|n, _| files.iter().any(|(f, _)| f == n));
        for (name, mark) in files {
            if stop() {
                return;
            }
            let was = self.seen.get(&name);
            if was.is_some_and(|s| s.mark == mark && s.again.is_none_or(|t| t > Instant::now())) {
                continue;
            }
            // О файле, который ещё копируется, говорим один раз.
            let quiet = was.is_some_and(|s| s.mark != mark || s.again.is_some());
            let wait = was.filter(|s| s.mark == mark).map_or(AGAIN, |s| (s.wait * 2).min(AGAIN_MAX));
            let done = catch_unwind(AssertUnwindSafe(|| self.take(&name, mark, stop)));
            match done.unwrap_or_else(|_| Err(("сбой при разборе".into(), false))) {
                Ok(()) => drop(self.seen.remove(&name)),
                Err((why, again)) => {
                    if !quiet {
                        ts_sys::log!("папка с .torrent: {name:?}: {why}");
                    }
                    self.seen.insert(name, Seen { mark, again: again.then(|| Instant::now() + wait), wait });
                }
            }
        }
    }

    /// Добавляет раздачу и удаляет файл. Ошибка — вместе с тем, пробовать ли снова без изменений.
    fn take(&self, name: &OsString, was: Mark, stop: &dyn Fn() -> bool) -> Result<(), (String, bool)> {
        let path = self.path.join(name);
        let later = |e: String| (e, true);
        let mut file = vec![];
        let read = std::fs::File::open(&path).and_then(|f| f.take(FILE_MAX + 1).read_to_end(&mut file));
        read.map_err(|e| later(format!("не читается: {e}")))?;
        if file.len() as u64 > FILE_MAX {
            return Err(("слишком велик для .torrent".into(), false));
        }
        if stop() {
            return Err(later("модуль выключен".into()));
        }
        match self.core.store(&file) {
            Ok(_) => {}
            Err(Error::BadLink) => {
                // На FAT и сетевых дисках время файла идёт шагами до 2 с: последнюю дописку по нему можно не заметить.
                let fresh = was.0.and_then(|t| t.elapsed().ok()).is_some_and(|d| d < FRESH);
                return Err(("это не .torrent, или он ещё копируется".into(), fresh));
            }
            Err(e) => return Err(later(format!("не добавлен: {e}"))),
        }
        if stop() {
            return Err(later("модуль выключен".into()));
        }
        // Пока добавляли, под тем же именем могли положить другой файл.
        match std::fs::metadata(&path) {
            Ok(m) if mark(&m) != was || !same(&path, &file) => Err(("изменился, пока добавляли".into(), true)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            _ => {
                ts_sys::log!("папка с .torrent: добавлен {name:?}");
                // Повторять нельзя: раздача, которую удалят из списка, возвращалась бы.
                std::fs::remove_file(&path).map_err(|e| (format!("добавлен, но файл не удалить: {e}"), false))
            }
        }
    }
}

/// Лежит ли в файле то же самое. Не прочитался — считаем, что другое: лишний раз добавить безопаснее.
fn same(path: &Path, was: &[u8]) -> bool {
    let mut now = vec![];
    std::fs::File::open(path).and_then(|f| f.take(FILE_MAX + 1).read_to_end(&mut now)).is_ok() && now == was
}

#[cfg(test)]
mod tests;
