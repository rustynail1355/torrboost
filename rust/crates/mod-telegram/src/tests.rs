//! Бот целиком на поддельном Telegram: кому отвечает и не показывает ли ключ.

use crate::DEF;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ts_contract::{Hash, Phase, Reader, Torrent};
use ts_http::{Request, Response};
use ts_module::{Answer, Card, Context, Core, Home, Module, On};

const TOKEN: &str = "123456:PROVERKA-ne-nastoyaschiy";

#[derive(Default)]
struct Telegram {
    news: Mutex<VecDeque<Value>>,
    /// Сколько прислано; одинаковых номеров у Telegram не бывает.
    sent: AtomicI64,
    asked: Mutex<Vec<(String, Value)>>,
    /// Чем отвечать вместо настоящего ответа.
    broken: Mutex<Option<(u16, String)>>,
}

fn listen() -> (Arc<Telegram>, String) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let me = Arc::new(Telegram::default());
    let tg = me.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let tg = tg.clone();
            std::thread::spawn(move || tg.talk(c));
        }
    });
    (me, at)
}

impl Telegram {
    fn talk(&self, c: TcpStream) -> Option<()> {
        let mut r = BufReader::new(c);
        let (mut first, mut len) = (String::new(), 0);
        r.read_line(&mut first).ok()?;
        loop {
            let mut line = String::new();
            r.read_line(&mut line).ok()?;
            if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().ok()?;
            }
            if line.trim().is_empty() {
                break;
            }
        }
        let mut body = vec![0; len];
        r.read_exact(&mut body).ok()?;
        let path = first.split(' ').nth(1)?;
        assert!(path.starts_with(&format!("/bot{TOKEN}/")), "{path}");
        let method = path.rsplit('/').next()?.to_string();
        let broken = self.broken.lock().unwrap().clone();
        let (code, answer) =
            broken.unwrap_or_else(|| (200, self.answer(&method, serde_json::from_slice(&body).unwrap_or_default()).to_string()));
        let head = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
        r.get_mut().write_all((head + &answer).as_bytes()).ok()
    }

    fn answer(&self, method: &str, p: Value) -> Value {
        if method == "getMe" {
            return json!({ "ok": true, "result": { "id": 5, "username": "my_bot" } });
        }
        if method == "getUpdates" {
            let until = Instant::now() + Duration::from_millis(1200);
            while Instant::now() < until {
                if let Some(u) = self.news.lock().unwrap().pop_front() {
                    return json!({ "ok": true, "result": [u] });
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            return json!({ "ok": true, "result": [] });
        }
        self.asked.lock().unwrap().push((method.into(), p));
        json!({ "ok": true, "result": { "message_id": 7 } })
    }

    /// Присылает сообщение и ждёт `n` ответов; лишние тоже видны.
    fn say(&self, id: i64, text: &str, n: usize) -> Vec<(String, Value)> {
        let from = json!({ "id": id, "first_name": "<И>", "новое поле": [1] });
        let m = json!({ "message_id": 1, "from": from, "chat": { "id": id }, "text": text });
        self.send(json!({ "message": m }), n)
    }

    fn press(&self, id: i64, data: &str, n: usize) -> Vec<(String, Value)> {
        let m = json!({ "message_id": 3, "chat": { "id": id } });
        self.send(json!({ "callback_query": { "id": "q", "from": { "id": id }, "message": m, "data": data } }), n)
    }

    fn send(&self, mut update: Value, n: usize) -> Vec<(String, Value)> {
        update["update_id"] = self.sent.fetch_add(1, SeqCst).into();
        self.asked.lock().unwrap().clear();
        self.news.lock().unwrap().push_back(update);
        let until = Instant::now() + Duration::from_secs(20);
        while self.asked.lock().unwrap().len() < n && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(300));
        self.asked.lock().unwrap().clone()
    }
}

struct Fake;
impl Core for Fake {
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
/// Одна раздача на полке; запоминает, о чём просили сервер.
#[derive(Default)]
struct Stocked(Mutex<Vec<String>>);
impl Core for Stocked {
    fn list(&self) -> Vec<Torrent> {
        self.shelf().into_iter().map(|(t, _)| t).collect()
    }
    fn shelf(&self) -> Vec<(Torrent, Card)> {
        let t = Torrent {
            hash: "a".repeat(40).parse().unwrap(),
            name: "Имя <1>".into(),
            phase: Phase::Closed,
            size: 0,
            piece_len: 0,
            files: [].into(),
            trackers: [].into(),
            stats: Default::default(),
        };
        vec![(t, Card::default())]
    }
    fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
        None
    }
    fn stored(&self, _: Hash) -> bool {
        true
    }
    fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
        Err(ts_contract::Error::NoTorrent)
    }
    fn ask(&self, _: &str, _: &str, body: &[u8], _: &mut dyn FnMut() -> bool) -> Answer {
        self.0.lock().unwrap().push(String::from_utf8_lossy(body).into());
        Answer { code: 200, body: b"{}".to_vec() }
    }
}

impl Home for Fake {
    fn port(&self) -> u16 {
        8090
    }
    fn listen(&self) -> &[IpAddr] {
        &[]
    }
    fn version(&self) -> &'static str {
        "1"
    }
    fn admit(&self, _: IpAddr) -> bool {
        true
    }
    fn check(&self, _: &Request) -> Option<Response> {
        None
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ts-tg-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn start(dir: &Path, token: &str) -> Result<Box<dyn Module>, String> {
    start_with(dir, token, Arc::new(Fake))
}

fn start_with(dir: &Path, token: &str, core: Arc<dyn Core>) -> Result<Box<dyn Module>, String> {
    let set = [("token".to_string(), token.to_string())].into();
    (DEF.start)(Context { dir: dir.into(), core, home: Arc::new(Fake), set, direct: true, on: On::default() })
}

fn wait(m: &dyn Module, good: impl Fn(&str) -> bool) -> String {
    let until = Instant::now() + Duration::from_secs(20);
    while !good(&m.trouble()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    m.trouble()
}

#[test]
fn who_is_answered() {
    let (tg, at) = listen();
    let dir = folder("who");
    let list = |ids: &str| {
        std::fs::write(dir.join("tg.cfg"), json!({ "HostTG": at }).to_string().replace('}', &format!(",\"WhiteIds\":{ids}}}"))).unwrap()
    };
    list("[]");
    let m = start(&dir, TOKEN).unwrap();
    // список пуст: только /id, и только этому боту
    for text in ["/list", "/help", "/start", "/shutdown", "/id@other_bot", "magnet:?xt=urn:btih:0", "id"] {
        assert_eq!(tg.say(77, text, 0).iter().filter(|(m, _)| m != "setMyCommands").count(), 0, "{text}");
    }
    let got = tg.say(77, "/id@My_Bot", 1);
    assert!(got.len() == 1 && got[0].1["text"].as_str().unwrap().contains("<code>77</code>"), "{got:?}");
    assert!(tg.press(77, "\x0cfshutdown|1", 0).is_empty());
    // вписали номер: слушается без перезапуска, чужому — ни слова, даже на /id
    list("[ 77 ]");
    let got = tg.say(77, "/list", 1);
    assert!(got.len() == 1 && got[0].1["text"].as_str().unwrap().contains("Нет торрентов"), "{got:?}");
    // кнопка перестаёт крутиться, даже если отвечать нечего
    for (data, n) in [("\x0cfnop", 1), ("\x0cfclear|0", 2), ("мусор", 1), ("", 1)] {
        let got = tg.press(77, data, n);
        assert!(got.len() == n && got[0].0 == "answerCallbackQuery", "{data} {got:?}");
    }
    assert!(tg.press(78, "\x0cfnop", 0).is_empty());
    assert!(tg.say(78, "/id", 0).is_empty() && tg.say(78, "/list", 0).is_empty());
    let got = tg.say(77, "/id", 1);
    assert!(got[0].1["text"].as_str().unwrap().ends_with("&lt;И&gt;"), "чужое имя без разметки: {got:?}");
    // испорченный файл: прежний список остаётся, причина видна
    list("[");
    assert_eq!(tg.say(78, "/list", 0).len() + tg.say(77, "/list", 1).len(), 1);
    assert!(m.trouble().contains("tg.cfg"), "{}", m.trouble());
    list("[ 1 , 77 ]");
    assert_eq!(tg.say(77, "/list", 1).len(), 1);
    assert_eq!(m.trouble(), "");
    let t = Instant::now();
    drop(m);
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    let _ = std::fs::remove_dir_all(&dir);
}

/// От имени группы или канала пишут через учётку, общую на весь Telegram: по ней не пускаем и не советуем
/// её вписать.
#[test]
fn masks_are_not_people() {
    let (tg, at) = listen();
    let dir = folder("mask");
    let list = |ids: &[i64]| std::fs::write(dir.join("tg.cfg"), json!({ "HostTG": at, "WhiteIds": ids }).to_string()).unwrap();
    const ANONYMOUS: i64 = 1087968824;
    list(&[ANONYMOUS]);
    let m = start(&dir, TOKEN).unwrap();
    let masked = |text: &str, n| {
        let from = json!({ "id": ANONYMOUS, "is_bot": true, "first_name": "Group" });
        let chat = json!({ "id": -100, "type": "supergroup" });
        let m = json!({ "message_id": 1, "from": from, "sender_chat": chat, "chat": chat, "text": text });
        let got = tg.send(json!({ "message": m }), n);
        got.into_iter().filter(|(m, _)| m == "sendMessage").map(|(_, p)| p["text"].to_string()).collect::<Vec<_>>()
    };
    assert_eq!(masked("/list", 0), [""; 0]);
    list(&[]);
    let got = masked("/id", 1);
    assert!(got.len() == 1 && !got[0].contains("1087968824") && got[0].contains("лично"), "{got:?}");
    drop(m);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Сервер был выключен, и `/remove 1` пришёл поздно: под первым номером может стоять уже другая раздача.
#[test]
fn late_remove_asks() {
    let (tg, at) = listen();
    let dir = folder("late");
    std::fs::write(dir.join("tg.cfg"), json!({ "HostTG": at, "WhiteIds": [77] }).to_string()).unwrap();
    let core = Arc::new(Stocked::default());
    let m = start_with(&dir, TOKEN, core.clone()).unwrap();
    // список команд бот отправляет один раз, до первого сообщения
    let until = Instant::now() + Duration::from_secs(20);
    while tg.asked.lock().unwrap().is_empty() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let say = |date: u64, text: &str| {
        core.0.lock().unwrap().clear();
        let m = json!({ "message_id": 1, "date": date, "from": { "id": 77 }, "chat": { "id": 77 }, "text": text });
        (tg.send(json!({ "message": m }), 1), core.0.lock().unwrap().clone())
    };
    let h = "a".repeat(40);
    let (got, asked) = say(now - 600, "/remove 1");
    assert!(asked.is_empty(), "удалил, не спросив: {asked:?}");
    let button = format!("\x0cdelete|{h}");
    assert_eq!(got[0].1["reply_markup"]["inline_keyboard"][0][0]["callback_data"], *button, "{got:?}");
    assert!(got[0].1["text"].as_str().unwrap().contains("Имя &lt;1&gt;"), "{got:?}");
    tg.press(77, &button, 2);
    assert_eq!(core.0.lock().unwrap().len(), 1, "кнопка удаляет");
    // хеш не сдвигается, а вовремя пришедший номер верен
    for (date, text) in [(now - 600, format!("/remove {h}")), (now, "/remove 1".into())] {
        let (_, asked) = say(date, &text);
        assert!(asked.len() == 1 && asked[0].contains("\"rem\""), "{text}: {asked:?}");
    }
    drop(m);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn token_is_not_shown() {
    let (tg, at) = listen();
    let dir = folder("token");
    std::fs::write(dir.join("tg.cfg"), json!({ "HostTG": at, "WhiteIds": [1] }).to_string()).unwrap();
    assert!(start(&dir, " ").is_err());
    let e = start(&dir, "12:3/../x").err().unwrap();
    assert!(!e.contains("12:3"), "{e}");
    // сервер повторяет адрес запроса в тексте ошибки
    let bad = |code: u16| json!({ "ok": false, "error_code": code, "description": format!("no /bot{TOKEN}/getMe\nхвост") }).to_string();
    for (code, text, want) in [
        (502, bad(502), "нет связи"),
        (404, format!("<h1>/bot{TOKEN}/getMe</h1>"), "нет связи"),
        (409, bad(409), "другая программа"),
        (401, bad(401), "не принял ключ"),
    ] {
        *tg.broken.lock().unwrap() = Some((code, text));
        let m = start(&dir, TOKEN).unwrap();
        let why = wait(&*m, |t| !t.is_empty());
        assert!(why.contains(want) && !why.contains("PROVERKA"), "{code}: {why}");
        assert!(!why.contains(TOKEN) && !why.contains('\n'), "{why}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
