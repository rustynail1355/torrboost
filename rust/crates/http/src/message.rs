use crate::conn::Conn;
use std::fs::File;
use std::io;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Acquire};

pub struct Request<'a> {
    pub method: String,
    /// Путь без параметров, уже раскодированный.
    pub path: String,
    pub query: String,
    /// Адрес, каким его прислали: путь с параметрами, не раскодированный.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub from: SocketAddr,
    /// Пришёл ли запрос по HTTPS на порт самого сервера.
    pub secure: bool,
    pub(crate) conn: Way<'a>,
}

/// Откуда запрос.
pub(crate) enum Way<'a> {
    Net(&'a mut Conn),
    /// От самого сервера: тело (пусто — уже прочитано) и признак, что ответ больше не нужен.
    Inside(Option<Vec<u8>>, &'a AtomicBool),
}

/// Почему запрос не принят: код и текст ответа.
#[derive(Debug)]
pub struct Refusal(pub u16, pub &'static str);

impl Request<'_> {
    /// Запрос, который сервер задаёт сам себе, минуя сеть. `gone` заменяет ушедшего клиента.
    pub fn inside<T>(method: &str, target: &str, body: Vec<u8>, gone: &AtomicBool, handle: impl FnOnce(&mut Request) -> T) -> T {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        handle(&mut Request {
            method: method.into(),
            path: unescape(path, false),
            query: query.into(),
            target: target.into(),
            headers: vec![("Content-Type".into(), "application/json".into())],
            from: SocketAddr::from(([127, 0, 0, 1], 0)),
            secure: false,
            conn: Way::Inside(Some(body), gone),
        })
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Чем начинать ссылки на сервер: `https` и тогда, когда HTTPS разбирает прокси перед нами.
    pub fn scheme(&self) -> &'static str {
        if self.secure || self.header("X-Forwarded-Proto") == Some("https") { "https" } else { "http" }
    }

    /// Первое значение параметра. Параметр без значения (`&play`) даёт пустую строку.
    pub fn param(&self, name: &str) -> Option<String> {
        self.query.split('&').find_map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (!p.is_empty() && unescape(k, true) == name).then(|| unescape(v, true))
        })
    }

    /// Тело целиком. Предел задаёт тот, кто читает: он знает, сколько ему нужно.
    pub fn body(&mut self, max: usize) -> Result<Vec<u8>, Refusal> {
        match &mut self.conn {
            Way::Net(c) => c.body(max),
            Way::Inside(b, _) => match b.take() {
                None => Err(Refusal(400, "body is already read")),
                Some(b) if b.len() > max => Err(Refusal(413, "body is too large")),
                Some(b) => Ok(b),
            },
        }
    }

    /// Сервер спрашивал сам себя и ответа уже не ждёт. По сети так не отличить: клиент, который послал
    /// команду и сразу закрыл соединение, всё равно хотел её выполнить.
    pub fn cancelled(&self) -> bool {
        matches!(&self.conn, Way::Inside(_, gone) if gone.load(Acquire))
    }

    /// Ушёл ли клиент. Нужно тому, кто долго готовит ответ: ждать за ушедшего незачем.
    pub fn gone(&mut self) -> bool {
        match &mut self.conn {
            Way::Net(c) => c.gone(),
            Way::Inside(_, gone) => gone.load(Acquire),
        }
    }
}

/// Раскодирует `%xx`; `plus` — считать `+` пробелом, как в параметрах. Неверные `%` остаются как есть.
pub fn unescape(s: &str, plus: bool) -> String {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(x), Some(y)) => {
                out.push((x << 4 | y) as u8);
                i += 2;
            }
            (b'+', ..) if plus => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

pub struct Response {
    pub code: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Body,
    /// Клиент может не читать часами: плеер на паузе. Остальных отключаем через `Limits::write`.
    pub patient: bool,
}

pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    /// Ровно `len` байт из источника, начиная с того места, где он стоит.
    Stream {
        len: u64,
        source: Box<dyn Source>,
    },
    /// Длина неизвестна: источник сам скажет `Chunk::End`.
    Flow(Box<dyn Source>),
}

pub enum Chunk {
    File {
        file: Arc<File>,
        at: u64,
        len: usize,
    },
    Memory {
        data: Arc<[u8]>,
        at: usize,
        len: usize,
    },
    /// Данных пока нет. Сервер проверит, не ушёл ли клиент, и спросит снова.
    Wait,
    /// Конец ответа, только для `Body::Flow`. Ошибка вместо него обрывает соединение: клиент узнает, что
    /// получил не всё.
    End,
}

pub trait Source: Send {
    /// Следующий кусок, не больше `max`. Ждать дольше пары секунд нельзя: вернуть `Wait`.
    fn next(&mut self, max: u64) -> io::Result<Chunk>;

    /// Куда пойдёт ответ; зовётся один раз, до первого `next`. Нужно тому, кто обрывает ответ сам: клиент
    /// на паузе не читает, и до следующего `next` дело не дойдёт.
    fn begin(&mut self, to: &TcpStream) -> io::Result<()> {
        let _ = to;
        Ok(())
    }
}

impl Response {
    pub fn new(code: u16) -> Response {
        Response { code, headers: vec![], body: Body::Empty, patient: false }
    }

    pub fn text(code: u16, s: impl Into<String>) -> Response {
        Response::new(code).with("Content-Type", "text/plain; charset=utf-8").bytes(s.into().into_bytes())
    }

    pub fn json(code: u16, body: impl Into<Vec<u8>>) -> Response {
        Response::new(code).with("Content-Type", "application/json; charset=utf-8").bytes(body.into())
    }

    /// Заголовок с тем же именем заменяется. Переводы строк вырезаются: иначе чужое имя файла
    /// дописало бы к ответу свои заголовки.
    pub fn with(mut self, name: &'static str, value: impl Into<String>) -> Response {
        let mut v = value.into();
        v.retain(|c| !c.is_control());
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self.headers.push((name, v));
        self
    }

    /// Только для фильма.
    pub fn patient(mut self) -> Response {
        self.patient = true;
        self
    }

    pub fn bytes(mut self, b: Vec<u8>) -> Response {
        self.body = Body::Bytes(b);
        self
    }

    pub fn has(&self, name: &str) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }
}

impl From<Refusal> for Response {
    fn from(r: Refusal) -> Response {
        Response::text(r.0, r.1)
    }
}
