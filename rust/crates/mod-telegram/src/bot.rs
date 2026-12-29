//! Кто пришёл, чего хочет и как ему ответить.

use crate::api::{Api, Error, Keys, Message, Press, Update, User};
use crate::config::{Config, Right};
use crate::text::{Lang, RU, cut, escape, fill, tr};
use crate::{change, ffp, search, settings, show, upload, watch};
use serde_json::{Value, json};
use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ts_contract::{Hash, Torrent};
use ts_module::{Card, Core, Home, On};

/// Сколько ждать список файлов у раздачи, о которой ещё ничего не известно.
pub const WAIT: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(100);
const LANGS: &str = "tg_langs.json";
const QUESTIONS: usize = 32;
/// Сообщение старше этого (секунды) ждало сервер, а не дорогу.
const LATE: i64 = 30;

pub type Done = Result<(), Error>;

pub struct Bot {
    pub api: Api,
    pub core: Arc<dyn Core>,
    pub home: Arc<dyn Home>,
    pub on: On,
    pub read_only: bool,
    config: Mutex<Config>,
    /// Номер и имя бота: в группе команду пишут `/list@имя`.
    me: OnceLock<(i64, String)>,
    langs: Mutex<BTreeMap<String, String>>,
    langs_file: PathBuf,
    /// Что мешает работать: связь и `tg.cfg`.
    trouble: Mutex<[String; 2]>,
    /// Вопросы «Да / Нет», на которые ещё не ответили.
    questions: Mutex<VecDeque<String>>,
    pub found: search::Shelf,
    pub watch: watch::Watch,
    pub uploads: upload::Uploads,
    pub asked_about: settings::Questions,
    /// Настройки меняет один: каждый записывает их целиком и стёр бы правку другого.
    pub changing: Mutex<()>,
    /// Последняя строка ввода каждого человека: ответ на прежние ему уже не нужен.
    typed: Mutex<BTreeMap<i64, i64>>,
    /// С какого номера сейчас ждут новое: всё, что раньше, Telegram больше не пришлёт.
    pub asked: AtomicI64,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Случайная метка для кнопок.
pub fn mark() -> String {
    let mut b = [0; 8];
    ts_sys::random(&mut b);
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Команды, которые Telegram подсказывает при вводе.
pub fn menu() -> Vec<Value> {
    let all = [
        ("help", "Help and user ID"),
        ("list", "List torrents"),
        ("add", "Add torrent"),
        ("remove", "Remove torrent"),
        ("link", "Stream link"),
        ("m3u", "M3U playlist"),
        ("preload", "Preload file"),
        ("server", "Server info"),
        ("stats", "Summary statistics"),
        ("stat", "Detailed status"),
        ("status", "Torrent status"),
        ("snake", "Cache visualization"),
        ("search", "Search all (RuTor+Torznab)"),
        ("rutor", "Search RuTor"),
        ("torznab", "Search Torznab"),
        ("settings", "Server settings"),
        ("queue", "Upload queue status"),
        ("clear", "Remove all torrents"),
        ("hash", "Show hashes"),
        ("export", "Export torrents"),
        ("import", "Import torrents"),
        ("categories", "List categories"),
        ("lang", "Set language"),
    ];
    all.iter().map(|(c, d)| json!({ "command": c, "description": d })).collect()
}

impl Bot {
    pub fn new(api: Api, core: Arc<dyn Core>, home: Arc<dyn Home>, on: On, dir: &Path, read_only: bool, config: Config) -> Bot {
        let langs_file = dir.join(LANGS);
        // Не прочитался — все говорят по-русски, как и раньше.
        let langs = std::fs::read(&langs_file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Bot {
            api,
            core,
            home,
            on,
            read_only,
            config: Mutex::new(config),
            me: OnceLock::new(),
            langs: Mutex::new(langs),
            langs_file,
            trouble: Mutex::default(),
            questions: Mutex::default(),
            found: Default::default(),
            watch: Default::default(),
            uploads: Default::default(),
            asked_about: Default::default(),
            changing: Mutex::default(),
            typed: Mutex::default(),
            asked: AtomicI64::new(0),
        }
    }

    pub fn named(&self, id: i64, name: &str) {
        let _ = self.me.set((id, name.into()));
    }

    /// Это сообщение писал сам бот.
    fn wrote(&self, m: &Message) -> bool {
        m.from.as_ref().zip(self.me.get()).is_some_and(|(u, me)| u.id == me.0)
    }

    pub fn trouble(&self) -> String {
        let t = lock(&self.trouble);
        t.iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("; ")
    }

    fn note(&self, place: usize, why: String) {
        let why = self.api.plain(&why);
        let mut t = lock(&self.trouble);
        if t[place] != why {
            if !why.is_empty() {
                self.api.log(&why);
            } else if place == 0 {
                self.api.log("связь появилась");
            }
            t[place] = why;
        }
    }

    /// Связь с Telegram; пусто — всё в порядке.
    pub fn suffer(&self, why: String) {
        self.note(0, why);
    }

    /// Файл поправили. В испорченном не видно, кому можно, поэтому остаёмся с прежним списком.
    pub fn renew(&self, c: Result<Config, String>) {
        match c {
            Ok(c) => {
                let mut now = lock(&self.config);
                if (&now.telegram, &now.socks) != (&c.telegram, &c.socks) {
                    self.api.log("HostTG и Socks5 из tg.cfg подействуют, когда модуль включат заново");
                }
                *now = c;
                drop(now);
                self.note(1, String::new());
            }
            Err(e) => self.note(1, e),
        }
    }

    /// Метка вопроса. «Да» действует один раз и только на вопрос этого запуска: Telegram может прислать
    /// нажатие заново, а кнопка — остаться в чате с прошлого месяца.
    pub fn question(&self) -> String {
        let id = mark();
        let mut all = lock(&self.questions);
        if all.len() >= QUESTIONS {
            all.pop_front();
        }
        all.push_back(id.clone());
        id
    }

    pub fn asked_now(&self, id: &str) -> bool {
        let mut all = lock(&self.questions);
        let i = all.iter().position(|q| q == id);
        i.and_then(|i| all.remove(i)).is_some()
    }

    /// Записывает раздачу из файла. В своём потоке: она бывает занята поиском адресов по именам, а
    /// выключение бота этого не ждёт.
    pub fn store(&self, file: Vec<u8>) -> Result<Hash, String> {
        let (tx, rx) = channel();
        let core = self.core.clone();
        let work = move || {
            let _ = tx.send(core.store(&file).map_err(|e| e.to_string()));
        };
        std::thread::Builder::new().name("telegram".into()).spawn(work).map_err(|e| e.to_string())?;
        loop {
            match rx.recv_timeout(TICK) {
                Ok(r) => return r,
                Err(RecvTimeoutError::Timeout) if !self.api.stopped() => {}
                Err(_) => return Err("the request is cancelled".into()),
            }
        }
    }

    pub fn right(&self, id: i64) -> Right {
        lock(&self.config).right(id)
    }

    fn lang(&self, id: i64) -> Lang {
        lock(&self.langs).get(&id.to_string()).and_then(|l| Lang::find(l)).unwrap_or(RU)
    }

    fn set_lang(&self, id: i64, lang: Lang) {
        let mut all = lock(&self.langs);
        all.insert(id.to_string(), lang.0.into());
        if !self.read_only
            && let Err(e) = ts_sys::save(&self.langs_file, &serde_json::to_vec(&*all).unwrap_or_default())
        {
            self.api.log(&format!("{LANGS} не записан: {e}"));
        }
    }

    /// Начало ссылок для плеера, без `/` на конце.
    pub fn host(&self) -> String {
        let web = lock(&self.config).web.trim().trim_end_matches('/').to_string();
        let own =
            || ts_lan::address(&*self.home).map_or("127.0.0.1".into(), |ip| if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() });
        address(&web, self.home.port(), own)
    }

    /// `Err` — почему сервер отказал.
    pub fn ask(&self, method: &str, target: &str, body: &[u8], stop: &mut dyn FnMut() -> bool) -> Result<Value, String> {
        let a = self.core.ask(method, target, body, stop);
        let v: Value = serde_json::from_slice(&a.body).unwrap_or_default();
        if a.code == 200 { Ok(v) } else { Err(v["error"].as_str().map_or(format!("status {}", a.code), str::to_string)) }
    }

    pub fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        self.ask("POST", path, body.to_string().as_bytes(), &mut || self.api.stopped())
    }

    /// Команда этому боту: имя маленькими буквами и всё, что после неё.
    fn command<'t>(&self, text: &'t str) -> Asked<'t> {
        match command(text.trim()) {
            None => Asked::Text,
            Some((_, to, _)) if !to.is_empty() && !self.me.get().is_some_and(|me| me.1.eq_ignore_ascii_case(to)) => Asked::Other,
            Some((name, _, rest)) => Asked::Command(name.to_ascii_lowercase(), rest),
        }
    }

    /// Отмечает до разбора: потоки разбирают сообщения не по порядку.
    pub fn typed(&self, id: i64, update: i64) {
        lock(&self.typed).insert(id, update);
    }

    pub fn last_typed(&self, id: i64, update: i64) -> bool {
        lock(&self.typed).get(&id) == Some(&update)
    }

    pub fn is_id(&self, text: &str) -> bool {
        matches!(self.command(text), Asked::Command(name, _) if name == "id")
    }

    /// Разговор, который начал не человек.
    pub fn talk<'a>(&'a self, user: &'a User, chat: i64, lang: Lang) -> Talk<'a> {
        Talk { bot: self, user, lang, update: 0, late: false, chat, topic: 0, reply: None, press: None, answered: Cell::new(false) }
    }

    pub fn answer(&self, user: &User, right: Right, u: &Update) -> Done {
        if let Some(q) = &u.inline_query {
            return if right == Right::All { search::inline(self, self.lang(user.id), q, u.update_id) } else { Ok(()) };
        }
        let press = u.callback_query.as_ref();
        let m = press.map_or(u.message.as_ref(), |p| p.message.as_ref());
        let t = Talk {
            bot: self,
            user,
            chat: m.map_or(user.id, |m| m.chat.id),
            topic: m.filter(|m| m.is_topic_message).map_or(0, |m| m.message_thread_id),
            lang: self.lang(user.id),
            update: u.update_id,
            late: press.is_none() && m.is_some_and(|m| late(m.date)),
            reply: m.and_then(|m| m.reply_to_message.as_deref()),
            press,
            answered: Cell::new(false),
        };
        if right != Right::All {
            let hidden = m.is_some_and(|m| m.sender_chat.is_some());
            return if hidden { t.send(t.tr("only_id_hidden")) } else { t.send(&fill(t.tr("only_id"), &[&user.id.to_string()])) };
        }
        match (press, m) {
            (Some(p), _) => {
                let r = pressed(&t, p);
                // Иначе кнопка у человека так и крутится.
                if !t.answered.get() {
                    t.pop("");
                }
                r
            }
            (None, Some(m)) => said(&t, m),
            _ => Ok(()),
        }
    }
}

/// Нет времени — не опоздало.
fn late(date: i64) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    date > 0 && now.saturating_sub(date) > LATE
}

enum Asked<'t> {
    Command(String, &'t str),
    /// Команда другому боту в той же группе.
    Other,
    Text,
}

/// `/имя@бот остальное`.
fn command(text: &str) -> Option<(&str, &str, &str)> {
    let (head, rest) = text.strip_prefix('/')?.split_once(char::is_whitespace).unwrap_or((&text[1..], ""));
    let (name, to) = head.split_once('@').unwrap_or((head, ""));
    let word = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (!name.is_empty() && word(name) && word(to)).then_some((name, to, rest.trim()))
}

fn address(web: &str, port: u16, own: impl Fn() -> String) -> String {
    let named = web.rsplit_once(':').is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    match web {
        "" => format!("http://{}:{port}", own()),
        w if w.contains("://") => w.into(),
        w if named => format!("http://{w}"),
        w => format!("http://{w}:{port}"),
    }
}

/// То же самое, что уже стоит, — не ошибка.
fn same(r: Result<Value, Error>) -> Done {
    match r {
        Err(e) if !e.text.contains("message is not modified") => Err(e),
        _ => Ok(()),
    }
}

/// Один разговор: сообщение или нажатая кнопка.
pub struct Talk<'a> {
    pub bot: &'a Bot,
    pub user: &'a User,
    pub lang: Lang,
    pub update: i64,
    /// Команда долго ждала сервер: номера в `/list` с тех пор могли сдвинуться.
    pub late: bool,
    chat: i64,
    pub topic: i64,
    reply: Option<&'a Message>,
    press: Option<&'a Press>,
    answered: Cell<bool>,
}

impl Talk<'_> {
    pub fn tr(&self, key: &'static str) -> &'static str {
        tr(self.lang, key)
    }

    /// Причина отказа: без ключа бота и на языке собеседника.
    pub fn why(&self, e: &str) -> String {
        ts_lang::error(self.lang.0, &self.bot.api.plain(e))
    }

    fn message(&self, text: &str, keys: Keys) -> Value {
        let mut p = json!({ "chat_id": self.chat, "text": text, "parse_mode": "HTML" });
        if self.topic != 0 {
            p["message_thread_id"] = self.topic.into();
        }
        if !keys.is_empty() {
            p["reply_markup"] = json!({ "inline_keyboard": keys });
        }
        p
    }

    /// Telegram не принимает кнопку со ссылкой на имя без точки (`http://nuc:8090`) и вместе с ней всё
    /// сообщение. Тогда отправляем без таких кнопок.
    fn deliver(&self, method: &str, mut p: Value) -> Result<Value, Error> {
        match self.bot.api.call(method, &p) {
            Err(e) if e.code == 400 && e.text.to_ascii_lowercase().contains("url") => {
                let rows = p["reply_markup"]["inline_keyboard"].as_array_mut();
                let Some(rows) = rows else { return Err(e) };
                rows.iter_mut().filter_map(Value::as_array_mut).for_each(|row| row.retain(|b| b.get("url").is_none()));
                self.bot.api.call(method, &p)
            }
            r => r,
        }
    }

    pub fn send(&self, text: &str) -> Done {
        self.send_keys(text, vec![]).map(drop)
    }

    /// Возвращает номер сообщения.
    pub fn send_keys(&self, text: &str, keys: Keys) -> Result<i64, Error> {
        self.deliver("sendMessage", self.message(text, keys)).map(|v| v["message_id"].as_i64().unwrap_or_default())
    }

    pub fn edit(&self, id: i64, text: &str, keys: Keys) -> Done {
        let mut p = self.message(text, keys);
        p["message_id"] = id.into();
        same(self.deliver("editMessageText", p))
    }

    /// Без ожидания, если Telegram просит писать реже.
    pub fn edit_once(&self, id: i64, text: &str, keys: Keys) -> Done {
        let mut p = self.message(text, keys);
        p["message_id"] = id.into();
        same(self.bot.api.call_once("editMessageText", &p))
    }

    pub fn document(&self, name: &str, data: &[u8], caption: &str) -> Done {
        let (chat, topic) = (self.chat.to_string(), self.topic.to_string());
        let mut fields = vec![("chat_id", chat.as_str()), ("caption", caption)];
        if self.topic != 0 {
            fields.push(("message_thread_id", &topic));
        }
        self.bot.api.document(&fields, name, data).map(drop)
    }

    /// Файл, который читают по дороге.
    pub fn stream(&self, name: &str, body: &mut dyn Read, len: u64, off: &AtomicBool) -> Done {
        let (chat, topic) = (self.chat.to_string(), self.topic.to_string());
        let caption = cut(name, 1000);
        let mut fields = vec![("chat_id", chat.as_str()), ("caption", &caption)];
        if self.topic != 0 {
            fields.push(("message_thread_id", &topic));
        }
        self.bot.api.stream(&fields, name, body, len, off).map(drop)
    }

    /// Старое сообщение удалить бывает и нельзя: это не ошибка.
    pub fn delete(&self, id: i64) -> bool {
        self.bot.api.call("deleteMessage", &json!({ "chat_id": self.chat, "message_id": id })).is_ok()
    }

    /// Сообщение, под которым нажали кнопку.
    pub fn pressed_message(&self) -> Option<i64> {
        self.press.and_then(|p| p.message.as_ref()).map(|m| m.message_id)
    }

    pub fn delete_pressed(&self) {
        if let Some(id) = self.pressed_message() {
            self.delete(id);
        }
    }

    /// Всплывающий ответ на нажатие. Опоздавший Telegram не примет, и это не беда.
    pub fn pop(&self, text: &str) {
        if let Some(p) = self.press {
            self.answered.set(true);
            let _ = self.bot.api.call("answerCallbackQuery", &json!({ "callback_query_id": p.id, "text": text }));
        }
    }

    pub fn fail(&self, why: &str) -> Done {
        self.send(&fill(self.tr("settings_error"), &[&escape(&self.why(why))]))
    }

    pub fn lost(&self, hash: Hash) -> Done {
        self.send(&format!("{}:\n<code>{hash}</code>", self.tr("torrent_not_found")))
    }

    /// `true` — сервер только для чтения, и человеку об этом сказано.
    pub fn locked(&self) -> bool {
        if self.bot.read_only {
            let _ = self.send(self.tr("settings_readonly"));
        }
        self.bot.read_only
    }

    pub fn chat(&self) -> i64 {
        self.chat
    }

    pub fn in_group(&self) -> bool {
        self.chat < 0
    }

    pub fn shelf(&self) -> Vec<(Torrent, Card)> {
        self.bot.core.shelf()
    }

    pub fn known(&self, hash: Hash) -> Option<(Torrent, Card)> {
        self.shelf().into_iter().find(|(t, _)| t.hash == hash)
    }

    /// Открывает раздачу и ждёт список файлов.
    pub fn open(&self, hash: Hash, until: Instant) -> Option<Torrent> {
        loop {
            if let Some(t) = self.bot.core.open(hash, TICK * 5).filter(|t| !t.files.is_empty()) {
                return Some(t);
            }
            if Instant::now() > until || !self.bot.api.sleep(TICK) {
                return None;
            }
        }
    }

    /// Раздача вместе с файлами. Если их ещё надо узнать, человек видит, что его услышали. `None` —
    /// не вышло, и ему об этом сказано.
    pub fn with_files(&self, hash: Hash) -> Result<Option<(Torrent, Card)>, Error> {
        let Some((t, card)) = self.known(hash) else {
            self.lost(hash)?;
            return Ok(None);
        };
        if !t.files.is_empty() {
            return Ok(Some((t, card)));
        }
        let id = self.send_keys(self.tr("connecting"), vec![])?;
        let found = self.open(hash, Instant::now() + WAIT);
        self.delete(id);
        if found.is_none() {
            self.send(self.tr("no_files"))?;
        }
        Ok(found.map(|t| (t, card)))
    }

    /// Раздача по хешу, номеру из `/list` или ответу на её сообщение.
    pub fn resolve(&self, arg: &str) -> Option<Hash> {
        match arg {
            "" => self.replied(),
            a => a.parse().ok().or_else(|| {
                let n: usize = a.parse().ok()?;
                self.shelf().get(n.checked_sub(1)?).map(|(t, _)| t.hash)
            }),
        }
    }

    pub fn replied(&self) -> Option<Hash> {
        let m = self.reply?;
        let keys = m.reply_markup.iter().flat_map(|k| k.inline_keyboard.iter().flatten());
        let hash = keys.flat_map(|b| b.callback_data.split('|')).find_map(|p| p.parse().ok());
        hash.or_else(|| match change::hashes(&m.text)[..] {
            [only] => Some(only),
            _ => None, // список из многих: непонятно, которая
        })
    }
}

fn said(t: &Talk, m: &Message) -> Done {
    if let Some(d) = &m.document {
        return change::file(t, d);
    }
    let text = m.text.trim();
    // Ответ на вопрос из /settings.
    if let Some(r) = &m.reply_to_message
        && let Some(what) = t.bot.asked_about.take(&settings::place(t.chat, r.message_id), t.user.id)
    {
        return settings::input(t, &what, text, m.message_id);
    }
    let (name, rest) = match t.bot.command(text) {
        Asked::Other => return Ok(()),
        Asked::Command(name, rest) => (name, rest),
        Asked::Text if text.eq_ignore_ascii_case("help") => ("help".into(), ""),
        // «2-12» в ответ на список файлов от бота. В чужом сообщении с magnet это просто слова.
        Asked::Text if m.reply_to_message.as_ref().is_some_and(|r| t.bot.wrote(r)) && upload::range(text).is_some() => {
            let Some((hash, (from, to))) = t.replied().zip(upload::range(text)) else { return Ok(()) };
            return upload::add(t, hash, from, to);
        }
        Asked::Text => (String::new(), ""),
    };
    let args: Vec<&str> = rest.lines().next().unwrap_or_default().split_whitespace().collect();
    match name.as_str() {
        "help" | "start" | "id" => show::help(t),
        "lang" => lang(t, &args),
        "list" => show::list(t, 0, args.first().is_some_and(|a| a.eq_ignore_ascii_case("compact"))),
        "link" | "play" => show::link(t, &args),
        "m3u" => show::m3u(t, &args),
        "m3uall" => show::m3u_all(t),
        "hash" => show::hash(t, &args),
        "export" => show::export(t),
        "db" => show::page(t, show::Kind::Db, 0),
        "categories" => show::categories(t),
        "stats" => show::stats(t),
        "stat" => show::stat(t),
        "server" => show::server(t),
        "echo" => show::echo(t),
        "speedtest" => show::speedtest(t, &args),
        "cache" => show::cache(t, &args),
        "add" => change::add_command(t, rest),
        "import" => change::import_command(t, rest),
        "remove" => change::remove(t, &args),
        "drop" => change::drop_command(t, &args),
        "clear" => change::clear(t),
        "set" => change::set(t, &args),
        "viewed" => change::viewed(t, &args),
        "preload" => change::preload_command(t, &args),
        "shutdown" => change::shutdown(t),
        "search" | "rutor" | "torznab" => search::command(t, &name, &args),
        "status" => watch::status_command(t, &args),
        "snake" => watch::snake_command(t, &args),
        "settings" => settings::command(t),
        "preset" => settings::preset_command(t, &args),
        "queue" => upload::queue(t),
        "ffp" => ffp::command(t, &args),
        _ => change::text(t, text),
    }
}

fn lang(t: &Talk, args: &[&str]) -> Done {
    let list = |all: bool| {
        let l = ts_lang::NAMES.iter().filter(|(c, _)| all || *c != t.lang.0);
        l.map(|(c, name)| format!("\n/lang {} — {name}", c.to_uppercase())).collect::<String>()
    };
    let name = |l: Lang| ts_lang::NAMES.iter().find(|(c, _)| *c == l.0).map_or(l.0, |(_, n)| *n);
    let Some(to) = args.first() else {
        return t.send(&(fill(t.tr("lang_current"), &[name(t.lang)]) + &list(false)));
    };
    let Some(now) = Lang::find(to) else { return t.send(&fill(t.tr("lang_usage"), &[list(true)])) };
    t.bot.set_lang(t.user.id, now);
    t.send(&fill(tr(now, "lang_set"), &[name(now)]))
}

/// Кнопки называются так же, как у TorrServer: те, что остались в чате от него, тоже работают.
fn pressed(t: &Talk, p: &Press) -> Done {
    let mut args = p.data.trim_start_matches('\x0c').split('|');
    let kind = args.next().unwrap_or_default();
    let args: Vec<&str> = args.collect();
    let arg = |i: usize| args.get(i).copied().unwrap_or_default();
    let page = |i: usize| arg(i).parse::<usize>().unwrap_or_default();
    let paged = |kind, note: &str| {
        t.pop(note);
        t.delete_pressed();
        show::page(t, kind, page(0))
    };
    let number = |i: usize| arg(i).parse::<usize>().ok().filter(|n| *n > 0);
    match (kind, arg(0).parse::<Hash>().ok()) {
        ("files", Some(h)) => {
            t.pop("");
            show::files(t, h, 0, false)
        }
        ("fitems" | "fifresh", _) if arg(1).parse::<Hash>().is_ok() && arg(0).parse::<usize>().is_ok() => {
            t.pop(if kind == "fifresh" { "🔄" } else { "" });
            arg(1).parse().map_or(Ok(()), |h| show::files(t, h, page(0), true))
        }
        ("flink", Some(h)) => {
            t.pop("");
            show::link_button(t, h, number(1))
        }
        ("fm3u", Some(h)) => {
            t.pop("");
            show::playlist(t, h, false)
        }
        ("fpreload", Some(h)) => change::preload(t, h, number(1)),
        ("delete", Some(h)) => change::delete_button(t, h),
        ("fdrop", Some(h)) => change::drop_button(t, h),
        ("flist" | "frefresh", _) => {
            t.pop(if kind == "frefresh" { "🔄" } else { "" });
            t.delete_pressed();
            show::list(t, page(0), arg(1) == "1")
        }
        ("fexport", _) => paged(show::Kind::Export, ""),
        ("fexportrefresh", _) => paged(show::Kind::Export, "🔄"),
        ("fhash", _) => paged(show::Kind::Hash, ""),
        ("fhashrefresh", _) => paged(show::Kind::Hash, "🔄"),
        ("fdb", _) => paged(show::Kind::Db, ""),
        ("fdbrefresh", _) => paged(show::Kind::Db, "🔄"),
        ("fclear", _) => change::clear_button(t, arg(0) == "1", arg(1)),
        ("fshutdown", _) => change::shutdown_button(t, arg(0) == "1", arg(1)),
        ("fadd", _) => search::add_button(t, arg(0).parse().ok(), arg(1)),
        ("fmore", _) => search::more_button(t, arg(0).parse().ok(), arg(1)),
        ("upload", Some(h)) if number(1).is_some() => upload::add(t, h, page(1), page(1)),
        // TorrServer пишет «fall|all|хеш».
        ("uploadall" | "fall", _) if args.iter().any(|a| a.parse::<Hash>().is_ok()) => {
            let hash = args.iter().find_map(|a| a.parse().ok());
            hash.map_or(Ok(()), |h| upload::add(t, h, 1, usize::MAX))
        }
        ("cancel", _) => upload::cancel(t, arg(0)),
        ("fset", _) => settings::button(t, &args),
        ("fpreset", _) => settings::preset_button(t, arg(0) == "1", arg(1)),
        ("fstatus", Some(h)) => watch::status_button(t, h),
        ("fstatusrefresh", Some(h)) => watch::again_button(t, h, None),
        ("fstatusstop", Some(h)) => watch::stop_button(t, h, None),
        ("fsnakerefresh", Some(h)) => watch::again_button(t, h, Some(&args[1..])),
        ("fsnakestop", Some(h)) => watch::stop_button(t, h, Some(&args[1..])),
        ("fstatusall" | "fstatusallrefresh", _) => {
            t.pop(if kind == "fstatusall" { "" } else { "🔄" });
            t.delete_pressed();
            watch::all(t, page(0))
        }
        ("fnop", _) => Ok(()),
        _ => {
            t.pop(t.tr("callback_unknown"));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands() {
        assert_eq!(command("/list"), Some(("list", "", "")));
        assert_eq!(command("/list@My_bot  compact "), Some(("list", "My_bot", "compact")));
        assert_eq!(command("/import\nmagnet:?a\nb"), Some(("import", "", "magnet:?a\nb")));
        for no in ["", "/", "list", "/список", "/a/b", "/@bot", "//list"] {
            assert_eq!(command(no), None, "{no}");
        }
    }

    #[test]
    fn addresses() {
        let a = |w| address(w, 8090, || "192.168.1.5".into());
        assert_eq!(a(""), "http://192.168.1.5:8090");
        assert_eq!(a("nuc"), "http://nuc:8090");
        assert_eq!(a("nuc:80"), "http://nuc:80");
        assert_eq!(a("[fd00::1]"), "http://[fd00::1]:8090");
        assert_eq!(a("https://tv.example.com"), "https://tv.example.com");
    }
}
