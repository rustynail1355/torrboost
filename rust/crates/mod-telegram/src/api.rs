//! Разговор с Telegram: запросы, ошибки и то, что он присылает.

use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::{Duration, Instant};
use ts_client::{Ask, Long, Socks, escape, send, send_from};

/// Сколько Telegram держит вопрос «что нового», если нового нет. Больше он не разрешает.
pub const POLL: u64 = 50;
const TIME: Duration = Duration::from_secs(60);
/// На правку, которую скоро сменит следующая: пока она идёт, отправка файла стоит.
const SOON: Duration = Duration::from_secs(10);
/// Свой сервер Telegram отвечает, только когда сам передал файл дальше.
const FILE_ANSWER: Duration = Duration::from_secs(1800);
const ANSWER: usize = 8 << 20;
/// Сколько самое большее ждать по просьбе Telegram: число приходит снаружи и бывает любым.
const WAIT: u64 = 600;
/// Просят подождать дольше — не ждём: ответ уже никому не нужен.
const FLOOD: u64 = 60;
const TICK: Duration = Duration::from_millis(100);

#[derive(Debug, Default)]
pub struct Error {
    /// Код Telegram; 0 — до него не дошло.
    pub code: i64,
    pub text: String,
    /// Запрос ушёл целиком, а чем кончилось — неизвестно: повтор сделал бы то же второй раз.
    pub unsure: bool,
}

impl Error {
    /// Через сколько секунд просят прийти снова.
    pub fn wait(&self) -> u64 {
        self.text.rsplit(' ').next().and_then(|s| s.parse().ok()).map_or(1, |n: u64| n.min(WAIT))
    }
}

pub struct Api {
    base: String,
    token: String,
    socks: Option<Socks>,
    home_only: bool,
    stop: Arc<AtomicBool>,
}

/// Полный путь Linux или Windows, на какой бы системе ни работали мы сами.
fn full(path: &str) -> bool {
    path.starts_with('/') || path.get(1..3) == Some(":\\")
}

/// Файл, который свой сервер Telegram оставил на диске: виден, если он работает здесь же или его папка подключена.
fn local(path: &str, max: usize) -> Result<Vec<u8>, String> {
    // `//сервер/папка` и `\\сервер\папка` в Windows увели бы в сеть.
    let net = path.starts_with("//") || path.starts_with("\\\\") || path.starts_with("/\\");
    let path = std::path::Path::new(path);
    if net || !path.is_file() {
        return Err(
            "the Bot API server works with --local and keeps the file on its own disk; run it on this machine or without --local".into()
        );
    }
    let mut b = vec![];
    std::fs::File::open(path).and_then(|f| f.take(max as u64 + 1).read_to_end(&mut b)).map_err(|e| e.to_string())?;
    if b.len() > max { Err("the file is too long".into()) } else { Ok(b) }
}

impl Api {
    pub fn new(host: &str, token: &str, socks: Option<Socks>, home_only: bool, stop: Arc<AtomicBool>) -> Result<Api, String> {
        // Ключ становится частью адреса запроса.
        if !token.bytes().all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b)) {
            return Err("ключ бота записан неверно: в нём бывают только латинские буквы, цифры и знаки : _ -".into());
        }
        Ok(Api { base: host.trim_end_matches('/').into(), token: token.into(), socks, home_only, stop })
    }

    /// Бот ходит не в api.telegram.org, а в свой сервер Telegram: файлы там до 2000 МБ, а не до 50.
    pub fn own_server(&self) -> bool {
        self.base != crate::config::TELEGRAM
    }

    pub fn stop(&self) {
        self.stop.store(true, Release);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Acquire)
    }

    /// `false` — бота выключают.
    pub fn sleep(&self, time: Duration) -> bool {
        let until = Instant::now() + time;
        while !self.stopped() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            std::thread::sleep(left.min(TICK));
        }
        false
    }

    /// Текст для журнала и страницы: в одну строку, недлинный и без ключа.
    pub fn plain(&self, why: &str) -> String {
        let s: String = why.replace(&self.token, "***").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        s.chars().take(300).collect()
    }

    pub fn log(&self, what: &str) {
        ts_sys::log!("telegram: {}", self.plain(what));
    }

    /// Без повторов и недолго: на «слишком часто» сразу отвечает отказом.
    pub fn call_once(&self, method: &str, params: &Value) -> Result<Value, Error> {
        self.once(method, "application/json", params.to_string().as_bytes(), SOON)
    }

    pub fn call(&self, method: &str, params: &Value) -> Result<Value, Error> {
        self.patiently(method, "application/json", params.to_string().as_bytes(), TIME)
    }

    /// Ждёт новое; `offset` заодно подтверждает всё, что раньше.
    pub fn updates(&self, offset: i64) -> Result<Vec<Value>, Error> {
        let p = json!({ "offset": offset, "timeout": POLL, "allowed_updates": ["message", "callback_query", "inline_query"] });
        match self.once("getUpdates", "application/json", p.to_string().as_bytes(), Duration::from_secs(POLL + 20))? {
            Value::Array(all) => Ok(all),
            _ => Err(self.wrong(0, "wrong answer")),
        }
    }

    /// Отправляет файл из памяти.
    pub fn document(&self, fields: &[(&str, &str)], name: &str, data: &[u8]) -> Result<Value, Error> {
        let (kind, mut b, tail) = form(fields, name);
        b.extend(data);
        b.extend(tail);
        self.patiently("sendDocument", &kind, &b, TIME)
    }

    /// Отправляет большой файл, читая его по дороге. Один раз: повторить может тот, кто читает.
    pub fn stream(&self, fields: &[(&str, &str)], name: &str, body: &mut dyn Read, len: u64, off: &AtomicBool) -> Result<Value, Error> {
        let (kind, head, tail) = form(fields, name);
        let url = format!("{}/bot{}/sendDocument", self.base, self.token);
        let headers = [("Content-Type", &*kind)];
        let whole = len + tail.len() as u64;
        let ask = Ask { body: &head, ..self.ask(&url, &headers, Duration::MAX, TIME) };
        let mut body = Long { from: &mut body.chain(&*tail), left: whole, answer: FILE_ANSWER };
        let stop = Box::new(|| self.stopped() || off.load(Acquire));
        let reply = send_from(&ask, &mut body, stop);
        let sent = body.left == 0;
        let reply = reply.map_err(|e| Error { unsure: sent, ..self.wrong(0, &e.to_string()) })?;
        let status = reply.code;
        self.read(reply).map_err(|e| match (e.code, status) {
            // Отказал тот, кто стоит перед Telegram: от повтора ни файл, ни права не изменятся.
            (0, 400..=407 | 409..=499) => Error { code: status.into(), ..e },
            // 503 — не взял. Остальное не от Telegram, оборванный ответ и 504 не говорят, принят ли файл.
            (0, 503 | 408) => e,
            (0 | 504, _) => Error { unsure: sent, ..e },
            _ => e,
        })
    }

    /// Скачивает присланный файл, не больше `max`.
    pub fn file(&self, id: &str, max: usize) -> Result<Vec<u8>, Error> {
        let v = self.call("getFile", &json!({ "file_id": id }))?;
        let path = v["file_path"].as_str().ok_or_else(|| self.wrong(0, "no file"))?;
        // Свой сервер в режиме `--local` файлов не отдаёт, а называет полный путь на своём диске. Настоящему Telegram
        // такой путь называть незачем.
        if self.own_server() && full(path) {
            return local(path, max).map_err(|e| self.wrong(0, &e));
        }
        let url = format!("{}/file/bot{}/{}", self.base, self.token, path.split('/').map(escape).collect::<Vec<_>>().join("/"));
        let ask = Ask { time: TIME, silence: TIME, home_only: self.home_only, socks: self.socks.as_ref(), ..Ask::get(&url) };
        let reply = send(&ask, Box::new(|| self.stopped())).map_err(|e| self.wrong(0, &e.to_string()))?;
        match reply.code {
            200 => reply.bytes(max).map_err(|e| self.wrong(0, &e.to_string())),
            code => Err(self.wrong(code.into(), &format!("status {code}"))),
        }
    }

    fn wrong(&self, code: i64, why: &str) -> Error {
        Error { code, text: self.plain(why), unsure: false }
    }

    /// «Слишком часто» — не отказ: ждём, сколько просят, и повторяем.
    fn patiently(&self, method: &str, kind: &str, body: &[u8], time: Duration) -> Result<Value, Error> {
        for _ in 0..2 {
            match self.once(method, kind, body, time) {
                Err(e) if e.code == 429 => {
                    if e.wait() > FLOOD || !self.sleep(Duration::from_secs(e.wait())) {
                        return Err(e);
                    }
                }
                r => return r,
            }
        }
        self.once(method, kind, body, time)
    }

    fn ask<'a>(&'a self, url: &'a str, headers: &'a [(&'a str, &'a str)], time: Duration, silence: Duration) -> Ask<'a> {
        Ask { method: "POST", headers, time, silence, home_only: self.home_only, socks: self.socks.as_ref(), ..Ask::get(url) }
    }

    fn once(&self, method: &str, kind: &str, body: &[u8], time: Duration) -> Result<Value, Error> {
        let url = format!("{}/bot{}/{method}", self.base, self.token);
        let headers = [("Content-Type", kind)];
        let ask = Ask { body, ..self.ask(&url, &headers, time, time) };
        let reply = send(&ask, Box::new(|| self.stopped())).map_err(|e| self.wrong(0, &e.to_string()))?;
        self.read(reply)
    }

    fn read(&self, reply: ts_client::Reply) -> Result<Value, Error> {
        #[derive(Deserialize)]
        struct Reply {
            ok: bool,
            #[serde(default)]
            result: Value,
            #[serde(default)]
            error_code: i64,
            #[serde(default)]
            description: String,
            #[serde(default)]
            parameters: Value,
        }
        let code = i64::from(reply.code);
        let body = reply.bytes(ANSWER).map_err(|e| self.wrong(0, &e.to_string()))?;
        match serde_json::from_slice::<Reply>(&body) {
            Ok(r) if r.ok => Ok(r.result),
            Ok(r) => {
                let code = if r.error_code != 0 { r.error_code } else { code };
                match r.parameters["retry_after"].as_u64() {
                    Some(s) => Err(self.wrong(code, &format!("too many requests, retry after {s}"))),
                    None => Err(self.wrong(code, &r.description)),
                }
            }
            // Так отвечает не Telegram, а тот, кто стоит перед ним: прокси, заглушка провайдера. Его 404 не
            // значит, что ключ негоден.
            Err(_) => Err(self.wrong(0, &format!("status {code}, this is not an answer of Telegram"))),
        }
    }
}

/// Вид тела, его начало и конец; между ними — сам файл.
fn form(fields: &[(&str, &str)], name: &str) -> (String, Vec<u8>, Vec<u8>) {
    let mut r = [0; 16];
    ts_sys::random(&mut r);
    let mark: String = r.iter().map(|b| format!("{b:02x}")).collect();
    let mut b = vec![];
    for (k, v) in fields {
        b.extend(format!("--{mark}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n").bytes());
    }
    let name = name.replace(|c: char| c.is_control() || c == '"' || c == '\\', "_");
    let head = format!("Content-Disposition: form-data; name=\"document\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream");
    b.extend(format!("--{mark}\r\n{head}\r\n\r\n").bytes());
    (format!("multipart/form-data; boundary={mark}"), b, format!("\r\n--{mark}--\r\n").into())
}

#[derive(Deserialize, Default, Clone)]
pub struct User {
    pub id: i64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: String,
}

#[derive(Deserialize, Default)]
pub struct Chat {
    pub id: i64,
}

#[derive(Deserialize, Default)]
pub struct Button {
    #[serde(default)]
    pub callback_data: String,
}

#[derive(Deserialize, Default)]
pub struct Markup {
    #[serde(default)]
    pub inline_keyboard: Vec<Vec<Button>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Message {
    pub message_id: i64,
    pub message_thread_id: i64,
    /// Иначе `message_thread_id` — это просто ответ на сообщение, а не тема группы.
    pub is_topic_message: bool,
    /// Когда отправлено, секунды Unix.
    pub date: i64,
    pub from: Option<User>,
    /// Пишут от имени группы или канала: тогда `from` — учётка, общая на весь Telegram.
    pub sender_chat: Option<Chat>,
    pub chat: Chat,
    pub text: String,
    pub reply_to_message: Option<Box<Message>>,
    pub reply_markup: Option<Markup>,
    pub document: Option<Document>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Document {
    pub file_id: String,
    pub file_name: String,
    pub mime_type: String,
}

#[derive(Deserialize)]
pub struct Press {
    pub id: String,
    pub from: User,
    pub message: Option<Message>,
    #[serde(default)]
    pub data: String,
}

/// Человек пишет `@бот …` в строке ввода.
#[derive(Deserialize)]
pub struct Query {
    pub id: String,
    pub from: User,
    #[serde(default)]
    pub query: String,
}

#[derive(Deserialize)]
pub struct Update {
    pub update_id: i64,
    pub message: Option<Message>,
    pub callback_query: Option<Press>,
    pub inline_query: Option<Query>,
}

pub type Keys = Vec<Vec<Value>>;

/// Кнопка: `kind` — что сделать, `data` — с чем. Вид тот же, что у TorrServer: кнопки в старых
/// сообщениях продолжают работать. Вместе не длиннее 64 байт.
pub fn key(text: impl Into<String>, kind: &str, data: &str) -> Value {
    let data = if data.is_empty() { format!("\x0c{kind}") } else { format!("\x0c{kind}|{data}") };
    json!({ "text": text.into(), "callback_data": data })
}

pub fn link(text: impl Into<String>, url: &str) -> Value {
    json!({ "text": text.into(), "url": url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits() {
        let wait = |text: &str| Error { code: 429, text: text.into(), unsure: false }.wait();
        assert_eq!((wait("retry after 7"), wait("x"), wait(""), wait(&format!("retry after {}", u64::MAX))), (7, 1, 1, WAIT));
    }
}
