//! Поиск по базе Rutor. Ответы те же, что у TorrServer, но база и указатель слов лежат на
//! диске, в папке `modules/search_rutor` рядом с настройками, а не в памяти. Чего нет у TorrServer:
//! `/search?query=…&limit=20` отдаёт только первые двадцать.

mod base;
mod fetch;
mod record;
mod text;

use base::{Base, Found};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufReader, Read};
use std::net::TcpStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use ts_http::{Body, Request, Response};
use ts_module::{Context, Def, Module, On};

pub const DEF: Def = Def { id: "search_rutor", default: false, paths: &["/search"], events: false, start };

const SITE: &str = "releases.yourok.ru:80";
const PATH: &str = "/torr/rutor.ls";
const PERIOD: Duration = Duration::from_secs(3 * 60 * 60);
/// Проверенную недавно базу после перезапуска не проверяем снова.
const FRESH: Duration = Duration::from_secs(175 * 60);
/// Первая пауза после неудачи; с каждой следующей она вдвое длиннее, до PERIOD.
const RETRY: Duration = Duration::from_secs(5 * 60);
/// Больше этого не загружаем: сейчас в базе 51 МБ, а сайт отдаёт её без шифрования.
const MAX_FILE: u64 = 300 << 20;
/// Метка базы на сайте длиннее не бывает; чужую длинную не запоминаем.
const MAX_TAG: usize = 200;
/// Сколько поисков идёт сразу, остальные ждут: каждый занимает ядро и до нескольких мегабайт.
const SEARCHES: usize = 2;
/// Как часто тот, кто ждёт очереди на поиск, проверяет, нужен ли ещё ответ.
const TICK: Duration = Duration::from_millis(200);
/// Сколько ждать фоновый поток при выключении. Дольше он может ждать сеть или диск; папку до
/// этого никто другой не возьмёт, её держит замок.
const STOP_WAIT: Duration = Duration::from_secs(1);
/// Как часто проверять, не освободилась ли папка.
const LOCK_WAIT: Duration = Duration::from_millis(500);

struct Rutor(Arc<Shared>, On);

struct Shared {
    dir: PathBuf,
    /// Пусто — в интернет не ходим.
    site: String,
    base: RwLock<Option<Arc<Base>>>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    /// Папкой пользуется один запуск: два сразу стирали бы базы друг у друга. Замок держит
    /// фоновый поток, пока не закончит.
    lock: Option<File>,
    stop: bool,
    /// Фоновый поток закончил.
    done: bool,
    /// Идущая загрузка.
    conn: Option<TcpStream>,
    searches: usize,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let mut m = launch(&c.dir, if c.direct { SITE } else { "" })?;
    m.1 = c.on;
    Ok(Box::new(m))
}

fn launch(settings: &Path, site: &str) -> Result<Rutor, String> {
    let dir = settings.join("modules").join("search_rutor");
    fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let s = Arc::new(Shared::new(dir, site));
    let ready = s.take().map_err(|e| format!("{}: {e}", s.dir.display()))?;
    let bg = s.clone();
    let run = move || {
        ts_sys::low_priority(); // разбор базы занимает ядро на несколько секунд, просмотр важнее
        if ready || bg.wait_for_dir() {
            bg.keep_fresh();
        }
        let mut st = bg.state();
        (st.lock, st.done) = (None, true);
        drop(st);
        bg.changed.notify_all();
    };
    std::thread::Builder::new().name("rutor".into()).stack_size(256 << 10).spawn(run).map_err(|e| e.to_string())?;
    Ok(Rutor(s, On::default()))
}

impl Drop for Rutor {
    fn drop(&mut self) {
        let mut st = self.0.state();
        st.stop = true;
        if let Some(c) = st.conn.take() {
            ts_sys::cut(&c);
        }
        self.0.changed.notify_all();
        drop(self.0.changed.wait_timeout_while(st, STOP_WAIT, |s| !s.done));
    }
}

impl Module for Rutor {
    fn handle(&self, r: &mut Request) -> Response {
        if r.method != "GET" {
            return Response::new(404);
        }
        let (query, limit) = (text::query(&r.query), r.param("limit").and_then(|n| n.parse().ok()));
        // Модуль выключают или клиент ушёл: ответ никому не нужен.
        match self.0.search(&query, &mut || !self.1.is_on(DEF.id) || r.gone()).map(|f| f.first(limit.unwrap_or(usize::MAX))) {
            Ok(f) => Response { body: Body::Stream { len: f.len(), source: Box::new(f) }, ..Response::json(200, "") },
            Err(e) => {
                ts_sys::log!("search_rutor: база не читается: {e}");
                Response::new(500)
            }
        }
    }
}

/// Освобождает место и тогда, когда поиск упал.
struct Turn<'a>(&'a Shared);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.0.state().searches -= 1;
        self.0.changed.notify_all();
    }
}

impl Shared {
    fn new(dir: PathBuf, site: &str) -> Shared {
        Shared { dir, site: site.into(), base: RwLock::default(), state: Mutex::default(), changed: Condvar::new() }
    }

    /// Берёт папку себе и открывает базу, которая в ней есть. `false` — папка занята.
    fn take(&self) -> io::Result<bool> {
        let lock = File::options().write(true).create(true).truncate(false).open(self.dir.join("lock"))?;
        // Другая ошибка — файловая система без замков: работаем без него.
        if let Err(TryLockError::WouldBlock) = lock.try_lock() {
            return Ok(false);
        }
        self.state().lock = Some(lock);
        let base = newest(&self.dir);
        if base.is_none() {
            let _ = fs::remove_file(self.dir.join("checked")); // отметка была о базе, которой уже нет
        }
        *self.base.write().unwrap_or_else(PoisonError::into_inner) = base;
        Ok(true)
    }

    /// Прежний запуск может ещё ждать сеть или диск. `false` — модуль выключили раньше.
    fn wait_for_dir(&self) -> bool {
        ts_sys::log!("search_rutor: папка базы занята прежним запуском или другим сервером, жду; пока поиск пуст");
        let mut said = String::new();
        while !self.sleep(LOCK_WAIT) {
            match self.take() {
                Ok(true) => return true,
                Ok(false) => {}
                Err(e) if e.to_string() == said => {}
                Err(e) => {
                    ts_sys::log!("search_rutor: {}: {e}", self.dir.display());
                    said = e.to_string();
                }
            }
        }
        false
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn base(&self) -> Option<Arc<Base>> {
        self.base.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Ненужный ответ пуст, а не ошибка: по ошибке база загрузилась бы заново.
    fn search(&self, query: &str, needless: &mut dyn FnMut() -> bool) -> io::Result<Found> {
        let Some(b) = self.base() else { return Ok(Found::default()) }; // ещё загружается; TorrServer тоже отвечает []
        let mut st = self.state();
        while st.searches >= SEARCHES {
            st = self.changed.wait_timeout(st, TICK).unwrap_or_else(PoisonError::into_inner).0;
            if needless() {
                return Ok(Found::default());
            }
        }
        st.searches += 1;
        drop(st);
        let _turn = Turn(self);
        b.search(query, needless).inspect_err(|_| {
            let _ = fs::remove_file(self.dir.join("checked")); // база испорчена: в следующий раз загрузить целиком
        })
    }

    fn go_on(&self) -> io::Result<()> {
        if self.state().stop { Err(io::Error::other("модуль выключают")) } else { Ok(()) }
    }

    /// `true` — модуль выключают.
    fn sleep(&self, t: Duration) -> bool {
        let r = self.changed.wait_timeout_while(self.state(), t, |s| !s.stop);
        r.unwrap_or_else(PoisonError::into_inner).0.stop
    }

    fn keep_fresh(&self) {
        let mut wait = Duration::ZERO;
        // Отметка остаётся, только если сервер погиб на разборе: второй раз этот файл не берём.
        let trying = self.dir.join("trying");
        if self.base().is_some() {
            wait = age(&self.dir.join("checked")).map_or(wait, |a| FRESH.saturating_sub(a));
        } else if let Some(old) = left_by_torrserver(&self.dir).filter(|_| !trying.exists()) {
            ts_sys::log!("search_rutor: беру базу, загруженную раньше: {}", old.display());
            match fs::write(&trying, "").and_then(|()| self.build(File::open(&old)?)) {
                Ok(()) => wait = age(&old).map_or(wait, |a| FRESH.saturating_sub(a)),
                Err(e) => ts_sys::log!("search_rutor: она не подошла: {e}"),
            }
            let _ = fs::remove_file(&trying);
        }
        if self.site.is_empty() {
            ts_sys::log!("search_rutor: задан network.proxy, а через прокси модуль не умеет: базу не загружаю, ищу в той, что есть");
            while !self.sleep(PERIOD) {}
            return;
        }
        // Неудачи считаются на диске, и до начала работы: если сервер гибнет на разборе и его
        // поднимают снова, без счёта он погибал бы сразу после каждого запуска.
        let failed = self.dir.join("failed");
        let mut fails = fs::read_to_string(&failed).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0u32);
        if fails > 0 {
            wait = wait.max(pause(fails).saturating_sub(age(&failed).unwrap_or_default()));
        }
        while !self.sleep(wait) {
            let done = fs::write(&failed, fails.saturating_add(1).to_string()).and_then(|()| self.update());
            self.state().conn = None;
            match done {
                Ok(()) => {
                    fails = 0;
                    wait = PERIOD;
                }
                // Прервали мы сами, это не неудача.
                Err(_) if self.state().stop => {}
                Err(e) => {
                    fails = fails.saturating_add(1);
                    wait = pause(fails);
                    ts_sys::log!("search_rutor: база не обновлена, следующая попытка через {} мин: {e}", wait.as_secs() / 60);
                    continue; // счёт уже записан
                }
            }
            let _ = if fails == 0 { fs::remove_file(&failed) } else { fs::write(&failed, fails.to_string()) };
        }
    }

    /// Загружает базу, если на сайте она новее нашей.
    fn update(&self) -> io::Result<()> {
        let mark = self.dir.join("checked"); // внутри — ETag, время записи — последняя проверка
        let ours = self.base().and_then(|_| fs::read_to_string(&mark).ok()).unwrap_or_default();
        let opened = |c| {
            self.state().conn = Some(c);
            self.go_on() // выключили раньше, чем соединение открылось
        };
        let (etag, body) = match fetch::get(&self.site, PATH, &ours, opened)? {
            fetch::Reply::Same => return fs::write(&mark, ours),
            fetch::Reply::New { etag, body } => (Some(etag).filter(|t| t.len() <= MAX_TAG && !t.contains(char::is_control)), body),
        };
        let tmp = self.dir.join("download.tmp");
        let done =
            File::create(&tmp).and_then(|mut f| io::copy(&mut body.take(MAX_FILE), &mut f)).and_then(|_| self.build(File::open(&tmp)?));
        let _ = fs::remove_file(&tmp);
        done?;
        fs::write(&mark, etag.unwrap_or_default())
    }

    /// Раскладывает загруженный файл на диске и переключает поиск на него. При ошибке
    /// остаётся прежняя база.
    fn build(&self, src: File) -> io::Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let (tmp, ready) = (self.dir.join("base.tmp"), self.dir.join(format!("base-{now:014}.db")));
        let make = || base::build(BufReader::new(src), &tmp, &|| self.go_on());
        let made = catch_unwind(AssertUnwindSafe(make)).unwrap_or_else(|_| Err(io::Error::other("ошибка в разборе базы"))).and_then(|n| {
            fs::rename(&tmp, &ready)?;
            Ok((n, Base::open(&ready)?))
        });
        let ((docs, words, bad), base) = made.inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })?;
        ts_sys::log!("search_rutor: в базе раздач: {docs}, слов: {words}, негодных записей пропущено: {bad}");
        *self.base.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(base));
        clean(&self.dir, &ready);
        Ok(())
    }
}

/// Самая новая целая база; остальное, что осталось от прошлых запусков, удаляется.
fn newest(dir: &Path) -> Option<Arc<Base>> {
    let mut all: Vec<PathBuf> = files(dir).filter(|p| p.extension().is_some_and(|x| x == "db")).collect();
    all.sort();
    for p in all.iter().rev() {
        match Base::open(p) {
            Ok(b) => {
                clean(dir, p);
                return Some(Arc::new(b));
            }
            Err(e) => ts_sys::log!("search_rutor: {} не подходит: {e}", p.display()),
        }
    }
    clean(dir, Path::new(""));
    None
}

/// Удаляет базы, кроме keep, и недописанные файлы. Папка принадлежит только этому модулю.
fn clean(dir: &Path, keep: &Path) {
    for p in files(dir).filter(|p| p != keep && p.extension().is_some_and(|x| x == "db" || x == "tmp")) {
        let _ = fs::remove_file(p);
    }
}

fn files(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
}

/// База, которую загрузил сам TorrServer: она лежит в папке настроек, двумя уровнями выше.
fn left_by_torrserver(dir: &Path) -> Option<PathBuf> {
    let p = dir.parent()?.parent()?.join("rutor.ls");
    p.is_file().then_some(p)
}

fn pause(fails: u32) -> Duration {
    PERIOD.min(RETRY * (1 << (fails - 1).min(6)))
}

fn age(p: &Path) -> Option<Duration> {
    fs::metadata(p).ok()?.modified().ok()?.elapsed().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Instant;

    /// Сайт: на каждый запрос — следующий ответ; последний, пустой, молчит, пока его не закроют.
    fn site(replies: Vec<Vec<u8>>) -> (String, Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (addr, (tx, rx)) = (l.local_addr().unwrap().to_string(), channel());
        std::thread::spawn(move || {
            for reply in replies {
                let mut r = BufReader::new(l.accept().unwrap().0);
                let mut asked = String::new();
                while !asked.ends_with("\r\n\r\n") {
                    r.read_line(&mut asked).unwrap();
                }
                tx.send(asked).unwrap();
                if reply.is_empty() {
                    r.get_mut().write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nabc").unwrap();
                    let _ = r.read(&mut [0]);
                } else {
                    r.get_mut().write_all(&reply).unwrap();
                }
            }
        });
        (addr, rx)
    }

    fn reply(name: &str) -> Vec<u8> {
        let mut z = flate2::write::DeflateEncoder::new(vec![], Default::default());
        z.write_all(format!(r#"[{{"Title":"{name}","Name":"{name}","Hash":"{name}"}}]"#).as_bytes()).unwrap();
        let z = z.finish().unwrap();
        [format!("HTTP/1.1 200 OK\r\nETag: \"{name}\"\r\nContent-Length: {}\r\n\r\n", z.len()).into_bytes(), z].concat()
    }

    fn until(what: &str, mut ok: impl FnMut() -> bool) {
        let t = Instant::now();
        while !ok() {
            assert!(t.elapsed() < Duration::from_secs(20), "не дождался: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = files(dir).map(|p| p.extension().unwrap_or(p.file_name().unwrap()).to_string_lossy().into()).collect();
        v.sort();
        v
    }

    #[test]
    fn loads_updates_and_stops() {
        let root = std::env::temp_dir().join(format!("tsrutor-mod-{}", std::process::id()));
        let dir = root.join("modules").join("search_rutor");
        let found = |s: &Shared, q: &str| s.search(q, &mut || false).unwrap().len() > 2;

        // первый запуск: база с сайта; выключение ждёт поток и ничего лишнего не оставляет
        let (addr, asked) =
            site(vec![reply("one"), b"HTTP/1.1 304 x\r\n\r\n".to_vec(), reply("two"), b"HTTP/1.1 500 x\r\n\r\n".to_vec(), vec![]]);
        let m = launch(&root, &addr).unwrap();
        until("база", || dir.join("checked").exists() && !dir.join("failed").exists());
        assert!(!asked.recv().unwrap().contains("If-None-Match"));
        // второй запуск ждёт, пока первый отпустит папку, и берёт готовую базу
        let next = launch(&root, &addr).unwrap();
        std::thread::sleep(LOCK_WAIT * 2);
        assert!(!found(&next.0, "one"));
        // выключить можно и того, кто ждёт: быстро и не трогая чужих файлов
        let third = launch(&root, &addr).unwrap();
        let t = Instant::now();
        drop(third);
        assert!(t.elapsed() < STOP_WAIT && found(&m.0, "one"), "{:?}", t.elapsed());
        assert_eq!(names(&dir), ["checked", "db", "lock"]);
        drop(m);
        until("папка освободилась", || found(&next.0, "one"));
        drop(next);
        until("только база", || names(&dir) == ["checked", "db", "lock"]);

        // та же база на сайте — не загружается, новая — заменяет прежнюю, ошибка — остаётся прежняя
        let s = Shared::new(dir.clone(), &addr);
        until("папка", || s.take().unwrap());
        assert!(found(&s, "one"));
        s.update().unwrap();
        assert!(asked.recv().unwrap().contains("If-None-Match: \"one\"") && found(&s, "one"));
        s.update().unwrap();
        assert!(asked.recv().unwrap().contains("\"one\"") && found(&s, "two") && !found(&s, "one"));
        assert!(s.update().is_err() && found(&s, "two"));
        assert!(asked.recv().unwrap().contains("\"two\""));
        assert_eq!(names(&dir), ["checked", "db", "lock"]);
        drop(s);

        // выключение посреди загрузки: быстро, и неудачей не считается
        fs::remove_dir_all(&dir).unwrap();
        let m = launch(&root, &addr).unwrap();
        asked.recv().unwrap();
        let t = Instant::now();
        drop(m);
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        until("пустая папка", || names(&dir) == ["lock"]);

        // оставшаяся от TorrServer база берётся, если сервер на ней не погиб
        let one = reply("old");
        fs::write(root.join("rutor.ls"), &one[one.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..]).unwrap();
        fs::write(dir.join("failed"), "1").unwrap();
        fs::write(dir.join("trying"), "").unwrap();
        let m = launch(&root, "127.0.0.1:1").unwrap();
        until("папка взята", || m.0.state().lock.is_some());
        std::thread::sleep(Duration::from_millis(200));
        drop(m);
        until("файл не тронут", || names(&dir) == ["failed", "lock", "trying"]);
        fs::remove_file(dir.join("trying")).unwrap();
        let m = launch(&root, "127.0.0.1:1").unwrap();
        until("старая база", || names(&dir) == ["db", "failed", "lock"]);
        drop(m);
        // испорченная база забывает свою метку: в следующий раз загрузится целиком
        let s = Shared::new(dir.clone(), &addr);
        until("папка", || s.take().unwrap());
        assert!(found(&s, "old"));
        fs::write(dir.join("checked"), "x").unwrap();
        let db = files(&dir).find(|p| p.extension().is_some_and(|x| x == "db")).unwrap();
        let mut f = File::options().write(true).open(db).unwrap();
        f.write_all(&[0xff; 8]).unwrap();
        assert!(s.search("old", &mut || false).is_err() && !dir.join("checked").exists());
        drop((s, f));
        fs::remove_dir_all(root).unwrap();
    }

    /// Все места заняты: ушедший клиент очереди не ждёт, иначе держал бы соединение.
    #[test]
    fn gone_client_leaves_the_queue() {
        let dir = std::env::temp_dir().join(format!("ts-rutor-queue-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let one = reply("one");
        fs::write(dir.join("src"), &one[one.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4..]).unwrap();
        let s = Arc::new(Shared::new(dir.clone(), ""));
        s.build(File::open(dir.join("src")).unwrap()).unwrap();
        s.state().searches = SEARCHES;
        let ((tx, rx), waiting) = (channel(), s.clone());
        let t = std::thread::spawn(move || tx.send(waiting.search("one", &mut || true).unwrap().len()).unwrap());
        assert_eq!(rx.recv_timeout(Duration::from_secs(20)), Ok(2), "ждёт очереди, хотя клиент ушёл");
        t.join().unwrap();
        assert_eq!(s.state().searches, SEARCHES, "чужое место не освобождает");
        s.state().searches = 0;
        assert!(s.search("one", &mut || false).unwrap().len() > 2);
        drop(s);
        fs::remove_dir_all(dir).unwrap();
    }

    /// Задан прокси: базу не загружаем и попыткой это не считаем, папку держим за собой.
    #[test]
    fn behind_a_proxy_nothing_is_loaded() {
        let root = std::env::temp_dir().join(format!("ts-rutor-proxy-{}", std::process::id()));
        let m = launch(&root, "").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(names(&root.join("modules").join("search_rutor")), ["lock"]);
        assert!(!m.0.state().done);
        drop(m);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pauses() {
        assert_eq!([1, 2, 6, 7, u32::MAX].map(|n| pause(n).as_secs() / 60), [5, 10, 160, 180, 180]);
    }
}
