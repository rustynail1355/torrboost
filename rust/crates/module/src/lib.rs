//! Договор модулей: необязательных частей, которые включаются и выключаются на ходу.
//!
//! Модуль видит только этот крейт, `ts-http` и `ts-contract`; ни сервера, ни качалки. Выключенный
//! модуль не создан вовсе: у него нет ни памяти, ни потоков, ни портов. Всё, что он завёл,
//! обязан закрыть его `Drop`.

mod https;

pub use https::{Https, Mode, for_players, host_name};

use std::collections::HashMap;
use std::net::{IpAddr, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::{Duration, Instant};
use ts_contract::{Hash, Reader, Torrent};
use ts_http::{Body, Chunk, Handler, Request, Response, Source};

/// Что модуль говорит о себе, пока выключен. Лежит в программе константой.
pub struct Def {
    /// Имя в `[modules]` и раздел с его настройками.
    pub id: &'static str,
    pub default: bool,
    /// Адреса модуля. `/` — только сама главная страница, остальные — вместе со всем, что под ними.
    pub paths: &'static [&'static str],
    /// Нужны ли ему события: тогда у включённого модуля есть свой поток.
    pub events: bool,
    pub start: fn(Context) -> Result<Box<dyn Module>, String>,
}

pub struct Context {
    /// Папка настроек сервера.
    pub dir: PathBuf,
    pub core: Arc<dyn Core>,
    pub home: Arc<dyn Home>,
    /// Свои настройки, уже проверенные.
    pub set: HashMap<String, String>,
    /// Можно ли выходить в интернет напрямую. `false` — задан прокси, а через него модули не умеют.
    pub direct: bool,
    /// Работают ли другие модули. Заполняет `Manager::enable`, снаружи — `Default::default()`.
    pub on: On,
}

/// Ссылка слабая: иначе модуль, который её хранит, держал бы сам себя.
#[derive(Clone, Default)]
pub struct On(Weak<Vec<Entry>>);

impl On {
    pub fn is_on(&self, id: &str) -> bool {
        self.0.upgrade().is_some_and(|all| all.iter().any(|e| e.def.id == id && alive(e.on.read()).is_some()))
    }
}

pub trait Module: Send + Sync {
    fn handle(&self, r: &mut Request) -> Response {
        let _ = r;
        Response::new(404)
    }

    /// Вызывается по одному, в потоке модуля. Сервер ответа не ждёт.
    fn event(&self, e: &Event) {
        let _ = e;
    }

    /// Что мешает работать модулю, который запустился: «нет связи, пробую ещё». Видно на странице, поэтому
    /// коротко и без ключей и адресов. Отвечать сразу, ничего не ждать. Пусто — всё в порядке.
    fn trouble(&self) -> String {
        String::new()
    }
}

#[derive(Clone, Debug)]
pub enum Event {
    /// Плеер открыл файл; номер — с единицы.
    FileOpened(Hash, usize),
    TorrentClosed(Hash),
}

/// Сервер, каким его видит домашняя сеть: для модулей, которые называют его адрес другим
/// устройствам или открывают свой порт.
pub trait Home: Send + Sync {
    /// Порт самого сервера, где лежат `/stream` и `/play`.
    fn port(&self) -> u16;
    /// Адреса, на которых он открыт; пусто — на всех.
    fn listen(&self) -> &[IpAddr];
    /// Версия, которую показываем приложениям, как в `/echo`.
    fn version(&self) -> &'static str;
    /// Пускать ли этот адрес.
    fn admit(&self, ip: IpAddr) -> bool;
    /// Та же проверка, что и у сервера: чужой адрес и чужое имя в `Host`. `Some` — отказ. Модуль
    /// со своим портом зовёт её до всего остального; запросы на порт сервера уже проверены.
    fn check(&self, r: &Request) -> Option<Response>;
    /// Порт HTTPS, если модуль `https` работает.
    fn https(&self) -> Option<Arc<Https>> {
        None
    }
    /// Только для модуля `https`.
    fn set_https(&self, h: Option<Arc<Https>>) {
        let _ = h;
    }
}

/// То, что о раздаче записали приложения.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    pub poster: String,
    pub category: String,
    /// Когда добавлена, секунды Unix.
    pub timestamp: u64,
}

/// Что модуль может попросить у сервера.
pub trait Core: Send + Sync {
    fn list(&self) -> Vec<Torrent>;
    /// То же вместе с карточками, новые сверху. Закрытые, лежащие в базе, — с `Phase::Closed`.
    fn shelf(&self) -> Vec<(Torrent, Card)>;
    /// Открывает раздачу и ждёт список файлов.
    fn open(&self, hash: Hash, wait: Duration) -> Option<Torrent>;
    /// Весь сервер, как на его обычном порту, со всеми проверками. Для модуля `https`; не хранить: сервер
    /// держит модули, и так он держал бы сам себя.
    fn front(&self) -> Option<Arc<dyn Handler>> {
        None
    }
    /// Путь или имя из поля `/settings` TorrServer, у которого нет строки в файле настроек.
    fn kept(&self, field: &str) -> String {
        let _ = field;
        String::new()
    }
    /// Записывает такие поля. Из `start` и `Drop` нельзя: их ждёт тот, кто настройки как раз меняет.
    fn keep(&self, fields: &[(&str, &str)]) -> Result<(), String> {
        let _ = fields;
        Err("записать некуда".into())
    }
    /// Сервер запущен только для чтения.
    fn read_only(&self) -> bool {
        false
    }
    /// Записывает в базу раздачу из файла .torrent и не оставляет её открытой; уже открытую не
    /// закрывает. `Ok` — она точно в базе, файл можно удалять. `BadLink` — это не .torrent.
    fn store(&self, file: &[u8]) -> ts_contract::Result<Hash> {
        let _ = file;
        Err(ts_contract::Error::Unsupported("базы раздач нет")) // так отвечают заглушки в тестах
    }
    /// Лежит ли раздача в базе: открыта она или нет, не важно.
    fn stored(&self, hash: Hash) -> bool;
    /// Читает файл, как плеер, но без отметки «просмотрено».
    fn reader(&self, hash: Hash, file: usize) -> ts_contract::Result<Box<dyn Reader>>;
    /// Спрашивает сервер теми же адресами, что и приложения: `("POST", "/torrents", {"action": …})`. Открыты
    /// только адреса из списка `server/src/ask.rs`; выключенный модуль отвечает так же, как по сети.
    ///
    /// Вход и чужие сайты здесь не проверяются: спрашивает сам сервер. Кому можно, решает модуль, а чужой
    /// текст попадает в `target` и `body` только через `escape` и `serde_json`. Поэтому же `/settings`
    /// отдаёт настройки вместе с ключами TMDB и Jackett: наружу их не пересылать.
    ///
    /// Ответа ждут до двух с половиной минут. Коды 503 и 504 не значат, что ничего не сделано. `stop`
    /// спрашивают каждые 0,1 с, `true` — ответ не нужен. Из `handle` это `!on.is_on(ID) || r.gone()`, из `event` — `!on.is_on(ID)`: `Drop`
    /// модуля до их конца не вызовут. Из своего потока — флаг, который ставит `Drop`. Из `start` и `Drop`
    /// менять настройки нельзя: их, возможно, ждёт тот, кто настройки как раз меняет.
    fn ask(&self, method: &str, target: &str, body: &[u8], stop: &mut dyn FnMut() -> bool) -> Answer {
        let _ = (method, target, body, stop);
        Answer { code: 503, body: vec![] }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub code: u16,
    pub body: Vec<u8>,
}

/// События, которые модуль не успел принять, пропадают: ждать его сервер не будет.
const QUEUE: usize = 64;
const STOP_WAIT: Duration = Duration::from_secs(5);
const BUSY: &str = "модуль ещё занят прежним запросом";

/// Запущенный модуль. Поля уничтожаются по порядку: пока жива `live`, остановка не закончена.
struct Live {
    module: Box<dyn Module>,
    live: Arc<()>,
}

struct Running {
    module: Arc<Live>,
    events: Option<SyncSender<Event>>,
    stop: Arc<Stop>,
}

/// Обрывает ответы модуля, и те, которых клиент не читает: телевизор на паузе.
#[derive(Default)]
struct Stop {
    now: AtomicBool,
    conns: Mutex<HashMap<u64, TcpStream>>,
    next: AtomicU64,
}

impl Stop {
    fn stop(&self) {
        // Флаг — под замком: соединение, которое добавляют сейчас, увидит его или попадёт в список.
        let conns = alive(self.conns.lock());
        self.now.store(true, Release);
        for c in conns.values() {
            ts_sys::cut(c);
        }
    }
}

/// Ответ, который модуль ещё отдаёт: держит его живым и обрывается вместе с ним.
struct Part {
    source: Box<dyn Source>,
    stop: Arc<Stop>,
    id: Option<u64>,
    _module: Arc<Live>,
}

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(id) = self.id {
            alive(self.stop.conns.lock()).remove(&id);
        }
    }
}

impl Source for Part {
    fn next(&mut self, max: u64) -> std::io::Result<Chunk> {
        if self.stop.now.load(Acquire) { Err(std::io::ErrorKind::ConnectionAborted.into()) } else { self.source.next(max) }
    }

    fn begin(&mut self, to: &TcpStream) -> std::io::Result<()> {
        let copy = to.try_clone()?;
        let mut conns = alive(self.stop.conns.lock());
        if self.stop.now.load(Acquire) {
            return Err(std::io::ErrorKind::ConnectionAborted.into());
        }
        let id = self.stop.next.fetch_add(1, Relaxed);
        conns.insert(id, copy);
        self.id = Some(id);
        drop(conns);
        self.source.begin(to)
    }
}

struct Entry {
    def: &'static Def,
    on: RwLock<Option<Running>>,
    /// Прежний запуск: пока он жив, второй рядом с ним не появится.
    old: Mutex<Weak<()>>,
    error: Mutex<String>,
    /// Включать и выключать один модуль можно только по очереди.
    turn: Mutex<()>,
}

pub struct Manager {
    all: Arc<Vec<Entry>>,
    closed: AtomicBool,
}

fn alive<T>(r: Result<T, std::sync::PoisonError<T>>) -> T {
    r.unwrap_or_else(|e| e.into_inner())
}

impl Manager {
    pub fn new(defs: &'static [Def]) -> Manager {
        let entry = |def| Entry { def, on: RwLock::default(), old: Mutex::default(), error: Mutex::default(), turn: Mutex::default() };
        Manager { all: Arc::new(defs.iter().map(entry).collect()), closed: AtomicBool::new(false) }
    }

    pub fn defs(&self) -> impl Iterator<Item = &'static Def> + '_ {
        self.all.iter().map(|e| e.def)
    }

    fn find(&self, id: &str) -> Result<&Entry, String> {
        self.all.iter().find(|e| e.def.id == id).ok_or(format!("нет модуля {id}"))
    }

    pub fn is_on(&self, id: &str) -> bool {
        self.find(id).is_ok_and(|e| alive(e.on.read()).is_some())
    }

    /// Почему модуль не запустился или что ему мешает; пусто — всё в порядке.
    pub fn error(&self, id: &str) -> String {
        let e = match self.find(id) {
            Ok(e) => e,
            Err(e) => return e,
        };
        let on = alive(e.on.read()).as_ref().map(|r| r.module.clone());
        on.map_or_else(|| alive(e.error.lock()).clone(), |m| catch_unwind(AssertUnwindSafe(|| m.module.trouble())).unwrap_or_default())
    }

    /// Модуль не включился, потому что прежний ещё отвечал, а теперь тот закончил: можно пробовать снова.
    /// Ничего не ждёт: `old` занят, пока модуль останавливают.
    pub fn freed(&self, id: &str) -> bool {
        let Ok(e) = self.find(id) else { return false };
        let busy = *alive(e.error.lock()) == BUSY;
        busy && !self.is_on(id) && e.old.try_lock().is_ok_and(|old| old.strong_count() == 0)
    }

    /// Включает модуль; уже включённый перезапускает с новыми настройками.
    pub fn enable(&self, id: &str, mut c: Context) -> Result<(), String> {
        let e = self.find(id)?;
        let _turn = alive(e.turn.lock());
        if self.closed.load(Acquire) {
            return Err("сервер останавливается".into());
        }
        Self::stop(e).inspect_err(|m| *alive(e.error.lock()) = m.clone())?;
        c.on = On(Arc::downgrade(&self.all));
        let started = catch_unwind(AssertUnwindSafe(|| (e.def.start)(c))).unwrap_or_else(|_| Err("модуль упал при запуске".into()));
        let r = started.and_then(|m| Running::new(e.def, Arc::new(Live { module: m, live: Arc::default() })));
        *alive(e.error.lock()) = r.as_ref().err().cloned().unwrap_or_default();
        *alive(e.on.write()) = Some(r?);
        Ok(())
    }

    pub fn disable(&self, id: &str) -> Result<(), String> {
        let e = self.find(id)?;
        let _turn = alive(e.turn.lock());
        let r = Self::stop(e);
        *alive(e.error.lock()) = r.as_ref().err().cloned().unwrap_or_default();
        r
    }

    /// После `Ok` модуля нет. Ошибка — он ещё занят запросом: новых запросов уже не получает, а
    /// память освободит этот запрос, когда закончится. Включить модуль снова до того нельзя.
    fn stop(e: &Entry) -> Result<(), String> {
        let mut old = alive(e.old.lock());
        // Отдельной строкой: замок нужен на миг, а Drop модуля бывает долгим.
        let was = alive(e.on.write()).take();
        if let Some(Running { module, events, stop }) = was {
            stop.stop();
            *old = Arc::downgrade(&module.live);
            drop(events); // поток событий заканчивает и отпускает модуль
            // Ошибка в чужом Drop не должна помешать остановке остальных.
            let _ = catch_unwind(AssertUnwindSafe(|| drop(module)));
        }
        let until = Instant::now() + STOP_WAIT;
        while old.strong_count() > 0 {
            if Instant::now() > until {
                return Err(BUSY.into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    /// Насовсем: запрос, который ещё не закончился, модуль уже не включит.
    pub fn stop_all(&self) {
        self.closed.store(true, Release);
        self.all.iter().rev().for_each(|e| {
            let _turn = alive(e.turn.lock());
            let _ = Self::stop(e);
        });
    }

    pub fn emit(&self, ev: Event) {
        for e in self.all.iter() {
            if let Some(tx) = alive(e.on.read()).as_ref().and_then(|r| r.events.as_ref()) {
                let _ = tx.try_send(ev.clone());
            }
        }
    }

    /// `None` — такого адреса ни у одного включённого модуля нет.
    pub fn handle(&self, r: &mut Request) -> Option<Response> {
        let mine = |p: &&'static str| match *p {
            "/" => r.path == "/",
            p => r.path.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')),
        };
        let find = |e: &Entry| alive(e.on.read()).as_ref().map(|r| (r.module.clone(), r.stop.clone()));
        // Замок на время ответа не держим.
        let (module, stop) = self.all.iter().filter(|e| e.def.paths.iter().any(mine)).find_map(find)?;
        let mut resp = module.module.handle(r);
        let part = |source| Box::new(Part { source, stop, id: None, _module: module });
        resp.body = match resp.body {
            Body::Stream { len, source } => Body::Stream { len, source: part(source) },
            Body::Flow(source) => Body::Flow(part(source)),
            whole => whole,
        };
        Some(resp)
    }
}

impl Running {
    fn new(def: &Def, module: Arc<Live>) -> Result<Running, String> {
        let stop = Arc::new(Stop::default());
        if !def.events {
            return Ok(Running { module, events: None, stop });
        }
        let (tx, rx) = sync_channel::<Event>(QUEUE);
        let (m, id, quit) = (module.clone(), def.id, stop.clone());
        let run = move || {
            for e in rx {
                if quit.now.load(Acquire) {
                    return;
                }
                if catch_unwind(AssertUnwindSafe(|| m.module.event(&e))).is_err() {
                    ts_sys::log!("модуль {id}: ошибка при событии {e:?}");
                }
            }
        };
        std::thread::Builder::new().name(id.into()).stack_size(256 << 10).spawn(run).map_err(|e| e.to_string())?;
        Ok(Running { module, events: Some(tx), stop })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static ALIVE: AtomicUsize = AtomicUsize::new(0);
    static SEEN: AtomicUsize = AtomicUsize::new(0);
    static GIVEN: Mutex<Option<On>> = Mutex::new(None);

    struct Probe;
    impl Module for Probe {
        fn event(&self, e: &Event) {
            if let Event::FileOpened(_, n) = e {
                SEEN.fetch_add(*n, SeqCst);
            }
        }
        fn trouble(&self) -> String {
            if SEEN.load(SeqCst) == 2 { "нет связи".into() } else { String::new() }
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            ALIVE.fetch_sub(1, SeqCst);
        }
    }

    struct NoCore;
    impl Core for NoCore {
        fn list(&self) -> Vec<Torrent> {
            vec![]
        }
        fn shelf(&self) -> Vec<(Torrent, Card)> {
            vec![]
        }
        fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
            None
        }
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
            Err(ts_contract::Error::NoTorrent)
        }
    }

    struct NoHome;
    impl Home for NoHome {
        fn port(&self) -> u16 {
            0
        }
        fn listen(&self) -> &[IpAddr] {
            &[]
        }
        fn version(&self) -> &'static str {
            ""
        }
        fn admit(&self, _: IpAddr) -> bool {
            false
        }
        fn check(&self, _: &Request) -> Option<Response> {
            None
        }
    }

    fn start(c: Context) -> Result<Box<dyn Module>, String> {
        match c.set.get("как").map(String::as_str) {
            Some("ошибка") => return Err("не вышло".into()),
            Some("паника") => panic!("так и задумано"),
            _ => {}
        }
        ALIVE.fetch_add(1, SeqCst);
        *alive(GIVEN.lock()) = Some(c.on);
        Ok(Box::new(Probe))
    }

    static DEFS: [Def; 1] = [Def { id: "probe", default: false, paths: &["/probe"], events: true, start }];

    #[test]
    fn off_means_gone() {
        let m = Manager::new(&DEFS);
        let ctx = |how: &str| Context {
            dir: "".into(),
            core: Arc::new(NoCore),
            home: Arc::new(NoHome),
            set: [("как".to_string(), how.to_string())].into(),
            direct: true,
            on: On::default(),
        };
        m.emit(Event::FileOpened(Hash([0; 20]), 100)); // выключенный событий не видит
        assert!(!m.is_on("probe") && ALIVE.load(SeqCst) == 0);
        m.enable("probe", ctx("")).unwrap();
        m.emit(Event::FileOpened(Hash([0; 20]), 2));
        while SEEN.load(SeqCst) != 2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(m.error("probe"), "нет связи");
        m.enable("probe", ctx("")).unwrap(); // перезапуск не оставляет прежнего
        assert_eq!((ALIVE.load(SeqCst), SEEN.load(SeqCst)), (1, 2));
        let on = alive(GIVEN.lock()).clone().unwrap();
        assert!(on.is_on("probe") && !on.is_on("нет такого") && !On::default().is_on("probe"));
        m.disable("probe").unwrap();
        assert!(ALIVE.load(SeqCst) == 0 && !on.is_on("probe"));
        for how in ["ошибка", "паника"] {
            assert!(m.enable("probe", ctx(how)).is_err() && !m.is_on("probe") && !m.error("probe").is_empty(), "{how}");
        }
        assert!(m.enable("нет такого", ctx("")).is_err());
        m.stop_all();
        assert!(m.enable("probe", ctx("")).is_err() && !m.is_on("probe"), "после остановки сервера");
    }

    struct Slow;
    impl Module for Slow {
        fn event(&self, _: &Event) {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    impl Drop for Slow {
        fn drop(&mut self) {
            STAGE.store(1, SeqCst);
            std::thread::sleep(Duration::from_millis(1000));
            STAGE.store(2, SeqCst);
        }
    }

    /// 1 — остановка началась, 2 — закончилась.
    static STAGE: AtomicUsize = AtomicUsize::new(0);

    static SLOW: [Def; 1] = [Def { id: "slow", default: false, paths: &[], events: true, start: |_| Ok(Box::new(Slow)) }];

    /// Пока один модуль останавливается, плеер открывает фильм без задержки.
    #[test]
    fn slow_stop_holds_nobody() {
        let m = Manager::new(&SLOW);
        let ctx = || Context {
            dir: "".into(),
            core: Arc::new(NoCore),
            home: Arc::new(NoHome),
            set: HashMap::new(),
            direct: true,
            on: On::default(),
        };
        m.enable("slow", ctx()).unwrap();
        std::thread::scope(|s| {
            let off = s.spawn(|| m.disable("slow"));
            let t = Instant::now();
            while STAGE.load(SeqCst) == 0 {
                assert!(t.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(1));
            }
            let t = Instant::now();
            m.emit(Event::FileOpened(Hash([0; 20]), 1));
            assert!(!m.is_on("slow") && t.elapsed() < Duration::from_millis(400), "{:?}", t.elapsed());
            off.join().unwrap().unwrap();
        });
        STAGE.store(0, SeqCst);
        // последним модуль отпускает поток событий: и тогда выключение ждёт конца остановки
        m.enable("slow", ctx()).unwrap();
        m.emit(Event::FileOpened(Hash([0; 20]), 1));
        std::thread::sleep(Duration::from_millis(100));
        m.disable("slow").unwrap();
        assert_eq!(STAGE.load(SeqCst), 2, "модуль ещё останавливается");
    }

    /// Отвечает, пока не отпустят.
    struct Long;
    impl Module for Long {
        fn handle(&self, _: &mut Request) -> Response {
            HELD.store(1, SeqCst);
            while HELD.load(SeqCst) == 1 {
                std::thread::sleep(Duration::from_millis(5));
            }
            Response::new(200)
        }
    }

    static HELD: AtomicUsize = AtomicUsize::new(0);

    static LONG: [Def; 1] = [Def { id: "long", default: false, paths: &["/long"], events: false, start: |_| Ok(Box::new(Long)) }];

    /// Модуль не включился из-за долгого запроса: когда тот закончится, видно, что можно пробовать снова.
    #[test]
    fn busy_is_not_forever() {
        let m = Manager::new(&LONG);
        let ctx = || Context {
            dir: "".into(),
            core: Arc::new(NoCore),
            home: Arc::new(NoHome),
            set: HashMap::new(),
            direct: true,
            on: On::default(),
        };
        m.enable("long", ctx()).unwrap();
        assert!(!m.freed("long") && !m.freed("нет такого"));
        std::thread::scope(|s| {
            let gone = AtomicBool::new(false);
            let m = &m;
            let ask = s.spawn(move || Request::inside("GET", "/long", vec![], &gone, |r| m.handle(r).is_some()));
            while HELD.load(SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let e = m.enable("long", ctx());
            let early = m.freed("long");
            HELD.store(2, SeqCst); // раньше проверок: иначе запрос не закончился бы никогда
            assert!(e.is_err() && !early && !m.is_on("long"));
            assert!(ask.join().unwrap());
        });
        assert!(m.freed("long"));
        m.enable("long", ctx()).unwrap();
        assert!(m.is_on("long") && !m.freed("long"));
    }
}
