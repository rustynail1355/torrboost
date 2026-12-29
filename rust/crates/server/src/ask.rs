//! Сервер глазами модулей. Раздачи и файлы модуль получает напрямую, а всё остальное спрашивает
//! теми же адресами, что и приложения: [`Core::ask`].
//!
//! Такой запрос не проходит через `Guard` и проверку чужих сайтов: его шлёт сам сервер. Поэтому адреса
//! перечислены здесь поимённо, а просмотра и файлов с диска среди них нет.

use crate::app::{App, error};
use crate::library::Library;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use ts_contract::{Hash, Reader, Result, Torrent};
use ts_http::{Body, Chunk, Handler, Request, Response};
use ts_module::{Answer, Card, Core};

/// Дольше не ждём: поиск через Jackett сам укладывается в две минуты.
const TIME: Duration = Duration::from_secs(150);
const TICK: Duration = Duration::from_millis(100);
/// Ответ длиннее модулю не отдаём.
const ANSWER: usize = 32 << 20;
const BODY: usize = 1 << 20;
/// Запросов сразу от всех модулей, вместе с брошенными, которые ещё не закончились.
const TOGETHER: usize = 16;

/// Адрес и всё, что под ним.
const GET: &[&str] = &["/echo", "/search", "/torznab/search", "/ffp", "/subs", "/audio", "/shutdown"];
/// Только сам адрес.
const POST: &[&str] = &["/torrents", "/viewed", "/settings", "/cache", "/torznab/test"];

/// Предзагрузка: `/stream?link=<хеш>&index=<номер>&preload`, по разу и ничего сверх того. Данных она не
/// отдаёт, а брошенная идёт дальше сама.
fn preload(target: &str) -> bool {
    let Some(q) = target.strip_prefix("/stream?") else { return false };
    let (mut link, mut index, mut asked) = (0, 0, 0);
    for p in q.split('&') {
        match p.split_once('=') {
            None if p == "preload" => asked += 1,
            Some(("link", h)) if h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()) => link += 1,
            Some(("index", n)) if (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) => index += 1,
            _ => return false,
        }
    }
    (link, index, asked) == (1, 1, 1)
}

fn allowed(method: &str, path: &str) -> bool {
    match method {
        "GET" => GET.iter().any(|a| path.strip_prefix(a).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))),
        "POST" => POST.contains(&path),
        _ => false,
    }
}

pub struct Inside {
    pub lib: Arc<Library>,
    /// Слабая: сервер держит модули, а модули — это.
    pub app: Weak<App>,
    pub busy: Arc<AtomicUsize>,
}

/// Место среди `TOGETHER`; освобождается, и когда обработчик упал.
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(busy: &Arc<AtomicUsize>) -> Option<Place> {
        busy.try_update(AcqRel, Acquire, |n| (n < TOGETHER).then_some(n + 1)).ok().map(|_| Place(busy.clone()))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, AcqRel);
    }
}

fn plain(r: Response) -> Answer {
    match r.body {
        Body::Empty => Answer { code: r.code, body: vec![] },
        Body::Bytes(b) if b.len() <= ANSWER => Answer { code: r.code, body: b },
        _ => plain(error(500, "the answer is too long")),
    }
}

/// Поток отдаём модулю целиком: читать по кускам ему нечем.
fn whole(r: Response) -> Response {
    let Body::Stream { len, mut source } = r.body else { return r };
    if len > ANSWER as u64 {
        return error(500, "the answer is too long");
    }
    let mut all = Vec::with_capacity(len as usize);
    while (all.len() as u64) < len {
        match source.next(len - all.len() as u64) {
            Ok(Chunk::Memory { data, at, len: n }) if n > 0 => all.extend_from_slice(&data[at..at + n]),
            _ => return error(500, "the answer is broken"),
        }
    }
    Response { body: Body::Bytes(all), ..r }
}

impl Core for Inside {
    fn list(&self) -> Vec<Torrent> {
        self.lib.all().into_iter().map(|(t, _)| t).collect()
    }

    fn shelf(&self) -> Vec<(Torrent, Card)> {
        let brief = |c: crate::library::Card| Card { title: c.title, poster: c.poster, category: c.category, timestamp: c.timestamp };
        self.lib.all().into_iter().map(|(t, c)| (t, brief(c))).collect()
    }

    fn open(&self, hash: Hash, wait: Duration) -> Option<Torrent> {
        self.lib.wait_info(hash, wait)
    }

    fn store(&self, file: &[u8]) -> Result<Hash> {
        self.lib.store(file)
    }

    fn stored(&self, hash: Hash) -> bool {
        self.lib.stored(hash)
    }

    fn reader(&self, hash: Hash, file: usize) -> Result<Box<dyn Reader>> {
        self.lib.reader(hash, file)
    }

    fn front(&self) -> Option<Arc<dyn Handler>> {
        self.app.upgrade().map(|a| a as Arc<dyn Handler>)
    }

    fn kept(&self, field: &str) -> String {
        self.app.upgrade().map_or(String::new(), |a| a.conf.now().old[field].as_str().unwrap_or_default().into())
    }

    fn keep(&self, fields: &[(&str, &str)]) -> std::result::Result<(), String> {
        let app = self.app.upgrade().ok_or("сервер останавливается")?;
        let mut why = String::new();
        let write = || {
            let mut old = app.conf.now().old.clone();
            old.extend(fields.iter().map(|(k, v)| (k.to_string(), (*v).into())));
            app.conf.set_old(old.into()).map_err(|e| {
                why = e;
                Response::new(500)
            })
        };
        app.changed(write).map_err(|_| why)
    }

    fn read_only(&self) -> bool {
        self.app.upgrade().is_none_or(|a| a.conf.read_only())
    }

    /// Обработчик работает в своём потоке. Иначе модуль, который меняет настройки, ждал бы сам себя: новые
    /// настройки могут его перезапустить, а перезапуск ждёт конца его запроса.
    fn ask(&self, method: &str, target: &str, body: &[u8], stop: &mut dyn FnMut() -> bool) -> Answer {
        let path = ts_http::unescape(target.split('?').next().unwrap_or(""), false);
        if !allowed(method, &path) && !(method == "GET" && preload(target)) {
            return plain(error(403, "this address is closed to modules"));
        }
        if body.len() > BODY {
            return plain(error(413, "body is too large"));
        }
        let (Some(app), Some(place)) = (self.app.upgrade(), Place::take(&self.busy)) else {
            return plain(error(503, "the server is busy"));
        };
        let gone = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let (method, target, body, left) = (method.to_string(), target.to_string(), body.to_vec(), gone.clone());
        let job = move || {
            let r = whole(Request::inside(&method, &target, body, &left, |r| app.route(r)));
            drop(app); // раньше ответа: получив его, сервер могут и закрыть
            drop(place);
            let _ = tx.send(r);
        };
        if std::thread::Builder::new().name("ask".into()).spawn(job).is_err() {
            return plain(error(503, "the server is busy"));
        }
        let until = Instant::now() + TIME;
        let r = loop {
            match rx.recv_timeout(TICK) {
                Ok(r) => break r,
                Err(RecvTimeoutError::Disconnected) => break error(500, "the server failed to answer"),
                Err(RecvTimeoutError::Timeout) if stop() => break error(503, "the request is cancelled"),
                Err(RecvTimeoutError::Timeout) if Instant::now() > until => break error(504, "the answer takes too long"),
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        gone.store(true, Release);
        plain(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (m, p) in [
            ("GET", "/search"),
            ("GET", "/search/"),
            ("GET", "/torznab/search/"),
            ("GET", "/ffp/ab/1"),
            ("GET", "/subs/ab/1"),
            ("GET", "/audio/ab/1"),
            ("POST", "/torrents"),
        ] {
            assert!(allowed(m, p), "{m} {p}");
        }
        for (m, p) in [
            ("GET", "/stream"),
            ("GET", "/stream/a"),
            ("GET", "/play/a/1"),
            ("GET", "/searching"),
            ("GET", "/files"),
            ("GET", "/files/a"),
            ("GET", "/msx/proxy"),
            ("GET", "/"),
            ("GET", ""),
            ("GET", "/torrents"),
            ("GET", "//echo"),
            ("get", "/echo"),
            ("POST", "/torrents/"),
            ("POST", "/torrent/upload"),
            ("POST", "/modules"),
            ("POST", "/password"),
            ("POST", "/conf"),
            ("POST", "/restart"),
            ("POST", "/update"),
            ("POST", "/shutdown"),
            ("HEAD", "/echo"),
        ] {
            assert!(!allowed(m, p), "{m} {p}");
        }
    }

    #[test]
    fn only_preload_of_stream() {
        let h = "0123456789abcdef0123456789abcdef0123ABCD";
        assert!(preload(&format!("/stream?link={h}&index=1&preload")) && preload(&format!("/stream?preload&index=12&link={h}")));
        for q in [
            format!("link={h}&preload"),
            format!("link={h}&index=1"),
            format!("link={h}&index=1&preload&play"),
            format!("link={h}&index=1&preload&m3u"),
            format!("link={h}&index=1&preload&save"),
            format!("link={h}&index=1&preload&preload"),
            format!("link={h}&link={h}&index=1&preload"),
            format!("link={h}&index=1&preload="),
            format!("link={h}&index=1&Preload"),
            format!("Link={h}&index=1&preload"),
            format!("link={h}&index=1&preload&"),
            format!("link={h}&index=-1&preload"),
            format!("link={h}&index=&preload"),
            format!("link={h}%20&index=1&preload"),
            "link=http://a/b&index=1&preload".into(),
            format!("link={}&index=1&preload", "щ".repeat(20)),
        ] {
            assert!(!preload(&format!("/stream?{q}")), "{q}");
        }
        assert!(!preload(&format!("/stream/a?link={h}&index=1&preload")) && !preload(&format!("/Stream?link={h}&index=1&preload")));
    }

    /// Модуль ждать перестал, а предзагрузка идёт дальше.
    #[test]
    fn preload_outlives_the_question() {
        let dir = std::env::temp_dir().join(format!("ts-ask-preload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("torrserver.conf"), "[peers]\nupnp = no\ndht = no\n[trackers]\nlist = no\n").unwrap();
        let conf = ts_conf::Config::open(&dir, &[]).unwrap().0;
        let engine = ts_engine::start(&crate::settings::engine(&conf.now(), 8090)).unwrap();
        let app = App::new(Some(engine), conf, crate::guard::Guard::new(&[]).unwrap(), &dir, 8090, channel().0);
        let core = Inside { lib: app.lib.clone(), app: Arc::downgrade(&app), busy: Arc::default() };
        let mut file = b"d4:infod6:lengthi65536e4:name1:a12:piece lengthi16384e6:pieces80:".to_vec();
        file.extend([7; 80]);
        file.extend(b"ee");
        let src = ts_engine::torrent_file(&file).unwrap();
        let hash = src.hash;
        assert!(app.lib.add(src, Default::default(), false).is_ok());
        let mut asked = 0;
        let mut stop = || {
            asked += 1;
            asked > 5
        };
        let a = core.ask("GET", &format!("/stream?link={hash}&index=1&preload"), b"", &mut stop);
        assert_eq!(a.code, 503, "{a:?}");
        while core.busy.load(SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.lib.get(hash).unwrap().stats.preload_size > 0, "предзагрузка оборвалась вместе с вопросом");
        app.lib.engine().unwrap().stop();
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_answer_is_refused() {
        assert_eq!(plain(Response::json(200, "[]")), Answer { code: 200, body: b"[]".to_vec() });
        assert_eq!(plain(Response::new(200).bytes(vec![0; ANSWER + 1])).code, 500);
    }

    /// Поиск Rutor отвечает потоком: модуль получает его целиком, а оборванный — ошибкой.
    #[test]
    fn stream_comes_whole() {
        struct Parts(Vec<&'static str>);
        impl ts_http::Source for Parts {
            fn next(&mut self, _: u64) -> std::io::Result<Chunk> {
                let Some(s) = self.0.pop() else { return Ok(Chunk::Wait) };
                Ok(Chunk::Memory { data: s.as_bytes().into(), at: 1, len: s.len() - 1 })
            }
        }
        let ask = |len, parts: &[&'static str]| {
            let source = Box::new(Parts(parts.iter().rev().copied().collect()));
            plain(whole(Response { body: Body::Stream { len, source }, ..Response::json(200, "") }))
        };
        assert_eq!(ask(5, &["-[1,", "-2]"]), Answer { code: 200, body: b"[1,2]".to_vec() });
        assert_eq!(ask(6, &["-[1,", "-2]"]).code, 500);
        assert_eq!(ask(ANSWER as u64 + 1, &["-[]"]).code, 500);
    }

    #[test]
    fn places_come_back() {
        let busy = Arc::new(AtomicUsize::new(0));
        let all: Vec<_> = (0..TOGETHER).map(|_| Place::take(&busy).unwrap()).collect();
        assert!(Place::take(&busy).is_none());
        drop(all);
        assert!(Place::take(&busy).is_some() && busy.load(SeqCst) == 0);
    }

    #[test]
    fn same_answers_as_from_the_net() {
        let dir = std::env::temp_dir().join(format!("ts-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, exit) = channel();
        let conf = ts_conf::Config::open(&dir, &[]).unwrap().0;
        let app = App::new(None, conf, crate::guard::Guard::new(&[]).unwrap(), &dir, 8090, tx);
        let core = Inside { lib: app.lib.clone(), app: Arc::downgrade(&app), busy: Arc::default() };
        let ask = |m: &str, p: &str, b: &str| {
            let a = core.ask(m, p, b.as_bytes(), &mut || false);
            (a.code, String::from_utf8(a.body).unwrap())
        };
        assert_eq!(ask("POST", "/torrents", r#"{"action":"list"}"#), (200, "[]".into()));
        // стирать и менять настройки модулю можно, а выключенный модуль отвечает как по сети
        assert_eq!(ask("POST", "/torrents", r#"{"action":"wipe"}"#).0, 200);
        assert_eq!(ask("POST", "/settings", r#"{"action":"get"}"#).0, 200);
        assert_eq!(ask("GET", "/search/?query=a", ""), (400, "[]".into()));
        assert_eq!(ask("POST", "/torrents", "{").0, 400);
        assert_eq!(ask("GET", "/stream?link=a&play", "").0, 403);
        assert_eq!(ask("GET", "/%73tream?link=a&play", "").0, 403);
        assert_eq!(ask("POST", "/torrents", &" ".repeat(BODY + 1)).0, 413);
        // настройки меняет кто-то ещё и ждёт, пока модуль остановится: модуль не должен ждать его в ответ
        let held = app.changing.lock().unwrap();
        let (from, mut asked) = (Instant::now(), 0);
        let mut stop = || {
            asked += 1;
            asked > 2
        };
        let before = std::fs::read(dir.join("settings.json")).ok();
        let a = core.ask("POST", "/settings", br#"{"action":"set","sets":{"CacheSize":123456789}}"#, &mut stop);
        assert!(a.code == 503 && from.elapsed() < Duration::from_secs(5), "{a:?}");
        assert_eq!(core.busy.load(SeqCst), 1, "брошенный запрос место ещё занимает");
        drop(held);
        while core.busy.load(SeqCst) > 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!ask("POST", "/settings", r#"{"action":"get"}"#).1.contains("123456789"), "поздняя запись всё-таки прошла");
        assert_eq!(std::fs::read(dir.join("settings.json")).ok(), before);
        assert_eq!(ask("GET", "/shutdown?x=1", "").0, 403);
        assert_eq!(ask("GET", "/shutdown", "").0, 200);
        assert!(matches!(exit.try_recv(), Ok(crate::Exit::Stop)));
        drop(app);
        assert_eq!(ask("GET", "/echo", "").0, 503, "сервера уже нет");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
