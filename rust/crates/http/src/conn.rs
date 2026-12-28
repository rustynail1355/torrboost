//! Одно соединение: разбор запросов и отправка ответов.

use crate::message::{Body, Chunk, Refusal, Request, Response, Source, Way, unescape};
use crate::secret::{Cipher, HELLO, Secret};
use crate::server::{Handler, LAST, Limits};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Непрочитанное тело короче этого дочитываем, чтобы не рвать соединение.
const DRAIN: usize = 64 << 10;
const FIELDS: usize = 100;
/// Кусок файла, который шифруем за раз.
const PIECE: usize = 256 << 10;

pub(crate) struct Conn {
    s: TcpStream,
    buf: Vec<u8>, // прочитано из сети, ещё не разобрано
    left: Left,
    fresh: bool,  // ещё не было ни одного запроса
    expect: bool, // клиент ждёт «100 Continue», прежде чем слать тело
    old: bool,    // HTTP/1.0: ответа частями не понимает
    lim: Limits,
    /// Порт с шифрованием.
    cipher: Option<Arc<dyn Cipher>>,
    /// Шифрование этого соединения; `None` — открытый текст.
    secret: Option<Box<dyn Secret>>,
}

/// Сколько тела запроса ещё не прочитано.
#[derive(Clone, Copy, PartialEq)]
enum Left {
    Len(u64),
    Chunked,
    /// Порядок потерян: после ответа соединение закрываем.
    Broken,
}

struct Head {
    method: String,
    target: String,
    minor: u8,
    fields: Vec<(String, String)>,
}

impl Conn {
    pub(crate) fn new(s: TcpStream, lim: Limits, cipher: Option<Arc<dyn Cipher>>) -> Conn {
        Conn { s, buf: vec![], left: Left::Len(0), fresh: true, expect: false, old: false, lim, cipher, secret: None }
    }

    pub(crate) fn run(&mut self, h: &dyn Handler) -> io::Result<()> {
        ts_sys::tune(&self.s)?;
        let from = self.s.peer_addr()?;
        if let Some(c) = self.cipher.take() {
            self.s.set_read_timeout(Some(self.lim.head_time))?;
            self.s.set_write_timeout(Some(self.lim.write))?;
            let mut first = [0];
            if self.s.peek(&mut first)? == 0 {
                return Ok(());
            }
            // Обычный HTTP на этот порт тоже приходит: обработчик увидит `secure: false`.
            if first == [HELLO] {
                self.secret = Some(c.begin(from)?);
            }
        }
        loop {
            let head = match self.head()? {
                None => return Ok(()),
                Some(Ok(h)) => h,
                Some(Err(r)) => {
                    self.send(Response::from(r), false, true)?;
                    return self.bye();
                }
            };
            let named =
                |n: &str| head.fields.iter().filter(|(k, _)| k.eq_ignore_ascii_case(n)).map(|(_, v)| v.as_str()).collect::<Vec<_>>();
            let word = |n: &str, w: &str| named(n).iter().flat_map(|v| v.split(',')).any(|v| v.trim().eq_ignore_ascii_case(w));
            let mut close = word("Connection", "close") || head.minor == 0;
            self.old = head.minor == 0;
            let is_head = head.method == "HEAD";
            let refused = match (named("Host").len(), named("Transfer-Encoding").as_slice(), named("Content-Length").as_slice()) {
                (n, ..) if n > 1 || n == 0 && head.minor == 1 => Some(Refusal(400, "one Host header is required")),
                (_, [], []) => {
                    self.left = Left::Len(0);
                    None
                }
                (_, [], [n]) if !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => match n.parse() {
                    Ok(n) => {
                        self.left = Left::Len(n);
                        None
                    }
                    Err(_) => Some(Refusal(413, "body is too large")),
                },
                (_, [t], []) if t.eq_ignore_ascii_case("chunked") && head.minor == 1 => {
                    self.left = Left::Chunked;
                    None
                }
                // Два разных ответа на вопрос «где кончается запрос» — способ протащить второй запрос.
                _ => Some(Refusal(400, "wrong body length")),
            };
            self.expect = word("Expect", "100-continue");
            let (path, query) = head.target.split_once('?').unwrap_or((&head.target, ""));
            let resp = match refused {
                Some(r) => {
                    self.left = Left::Broken;
                    r.into()
                }
                None if !path.starts_with('/') && head.target != "*" => Refusal(400, "wrong address").into(),
                None => h.handle(&mut Request {
                    method: head.method.clone(),
                    path: unescape(path, false),
                    query: query.into(),
                    target: head.target.clone(),
                    headers: head.fields,
                    from,
                    secure: self.secret.is_some(),
                    conn: Way::Net(self),
                }),
            };
            close |= resp.headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("connection") && v.eq_ignore_ascii_case("close"));
            close |= LAST.get();
            // Тело, которое клиент ещё не начал слать, дочитывать нельзя: он ждёт разрешения.
            close |= self.expect || self.left != Left::Len(0) && self.body(DRAIN).is_err();
            self.send(resp, is_head, close)?;
            if close {
                return self.bye();
            }
        }
    }

    /// Начало запроса. `None` — клиент ушёл или молчит.
    fn head(&mut self) -> io::Result<Option<Result<Head, Refusal>>> {
        let first = std::mem::take(&mut self.fresh);
        let mut until = Instant::now() + if first { self.lim.head_time } else { self.lim.idle };
        let mut started = false;
        loop {
            if !self.buf.is_empty() {
                if !started {
                    // Срок общий на все заголовки: иначе по байту в минуту держали бы поток вечно.
                    (started, until) = (true, Instant::now() + self.lim.head_time);
                }
                let mut fields = [httparse::EMPTY_HEADER; FIELDS];
                let mut r = httparse::Request::new(&mut fields);
                match r.parse(&self.buf) {
                    Ok(httparse::Status::Complete(n)) => {
                        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
                        let head = Head {
                            method: r.method.unwrap_or("").into(),
                            target: r.path.unwrap_or("").into(),
                            minor: r.version.unwrap_or(0),
                            fields: r.headers.iter().map(|h| (h.name.into(), text(h.value))).collect(),
                        };
                        self.buf.drain(..n);
                        return Ok(Some(Ok(head)));
                    }
                    Ok(httparse::Status::Partial) if self.buf.len() >= self.lim.head => {
                        return Ok(Some(Err(Refusal(431, "headers are too large"))));
                    }
                    Ok(httparse::Status::Partial) => {}
                    Err(httparse::Error::TooManyHeaders) => return Ok(Some(Err(Refusal(431, "too many headers")))),
                    Err(_) => return Ok(Some(Err(Refusal(400, "wrong request")))),
                }
            }
            let wait = until.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Ok(started.then_some(Err(Refusal(408, "request is too slow"))));
            }
            match self.more(wait) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                Err(e) if slow(&e) => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn more(&mut self, wait: Duration) -> io::Result<usize> {
        let until = Instant::now() + wait;
        let at = self.buf.len();
        self.buf.resize(at + 8192, 0);
        let r = loop {
            let left = until.saturating_duration_since(Instant::now());
            self.s.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
            match read(&mut self.s, &mut self.secret, &mut self.buf[at..]) {
                // Пришло служебное сообщение шифрования. Срок общий: иначе ими держали бы поток вечно.
                Err(e) if self.secret.is_some() && e.kind() == io::ErrorKind::Interrupted && Instant::now() < until => {}
                r => break r,
            }
        };
        self.buf.truncate(at + *r.as_ref().unwrap_or(&0));
        r
    }

    fn write(&mut self, b: &[u8]) -> io::Result<()> {
        match &mut self.secret {
            None => self.s.write_all(b),
            Some(c) => c.write(&self.s, b),
        }
    }

    /// Шифровать приходится в памяти, поэтому отдачи без копирования здесь нет.
    fn write_file(&mut self, f: &std::fs::File, mut at: u64, mut left: usize) -> io::Result<()> {
        let mut b = vec![0; left.min(PIECE)];
        while left > 0 {
            let max = left.min(PIECE);
            let n = ts_sys::read_at(f, &mut b[..max], at)?;
            if n == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.write(&b[..n])?;
            (at, left) = (at + n as u64, left - n);
        }
        Ok(())
    }

    pub(crate) fn body(&mut self, max: usize) -> Result<Vec<u8>, Refusal> {
        let left = std::mem::replace(&mut self.left, Left::Broken);
        if matches!(left, Left::Len(n) if n > max as u64) {
            return Err(Refusal(413, "body is too large"));
        }
        if std::mem::take(&mut self.expect) && left != Left::Len(0) {
            self.write(b"HTTP/1.1 100 Continue\r\n\r\n").map_err(|_| Refusal(400, "connection closed"))?;
        }
        let until = Instant::now() + self.lim.body_time;
        let out = match left {
            Left::Len(n) => self.take(n as usize, until)?,
            Left::Broken => return Err(Refusal(400, "body is already read")),
            Left::Chunked => {
                let mut out = vec![];
                loop {
                    let line = self.line(until)?;
                    let size = line.split(';').next().unwrap_or("").trim();
                    let size = Some(size)
                        .filter(|s| !s.starts_with('+'))
                        .and_then(|s| usize::from_str_radix(s, 16).ok())
                        .ok_or(Refusal(400, "wrong chunk"))?;
                    if size == 0 {
                        while !self.line(until)?.is_empty() {}
                        break out;
                    }
                    if size > max - out.len() {
                        return Err(Refusal(413, "body is too large"));
                    }
                    out.extend(self.take(size, until)?);
                    if !self.line(until)?.is_empty() {
                        return Err(Refusal(400, "wrong chunk"));
                    }
                }
            }
        };
        self.left = Left::Len(0);
        Ok(out)
    }

    fn fill(&mut self, until: Instant) -> Result<(), Refusal> {
        let wait = until.saturating_duration_since(Instant::now());
        match self.more(wait) {
            _ if wait.is_zero() => Err(Refusal(408, "request is too slow")),
            Ok(0) => Err(Refusal(400, "body is cut")),
            Ok(_) => Ok(()),
            Err(e) if slow(&e) => Err(Refusal(408, "request is too slow")),
            Err(_) => Err(Refusal(400, "connection closed")),
        }
    }

    fn take(&mut self, n: usize, until: Instant) -> Result<Vec<u8>, Refusal> {
        while self.buf.len() < n {
            self.fill(until)?;
        }
        let rest = self.buf.split_off(n);
        Ok(std::mem::replace(&mut self.buf, rest))
    }

    fn line(&mut self, until: Instant) -> Result<String, Refusal> {
        loop {
            if let Some(i) = self.buf.windows(2).position(|w| w == b"\r\n") {
                let line = String::from_utf8_lossy(&self.buf[..i]).into_owned();
                self.buf.drain(..i + 2);
                return Ok(line);
            }
            if self.buf.len() > 1024 {
                return Err(Refusal(400, "wrong chunk"));
            }
            self.fill(until)?;
        }
    }

    fn send(&mut self, r: Response, is_head: bool, close: bool) -> io::Result<()> {
        let len = match &r.body {
            Body::Empty => Some(0),
            Body::Bytes(b) => Some(b.len() as u64),
            Body::Stream { len, .. } => Some(*len),
            Body::Flow(_) => None,
        };
        let bare = matches!(r.code, 100..=199 | 204 | 304); // у этих ответов тела не бывает
        let mut out = format!("HTTP/1.1 {} {}\r\n", r.code, reason(r.code));
        for (k, v) in &r.headers {
            out += &format!("{k}: {v}\r\n");
        }
        if !r.has("Date") {
            out += &format!("Date: {}\r\n", httpdate::fmt_http_date(SystemTime::now()));
        }
        // На HEAD обработчик может назвать длину сам: тела у него ещё нет.
        if !bare && !r.has("Content-Length") {
            match len {
                Some(len) => out += &format!("Content-Length: {len}\r\n"),
                None if self.old => {} // конец ответа — конец соединения
                None => out += "Transfer-Encoding: chunked\r\n",
            }
        }
        if close && !r.has("Connection") {
            out += "Connection: close\r\n";
        }
        out += "\r\n";
        self.s.set_write_timeout(Some(self.lim.write))?;
        let mut out = out.into_bytes();
        match r.body {
            Body::Bytes(b) if !is_head && !bare => {
                out.extend(b);
                self.write(&out)
            }
            Body::Stream { .. } | Body::Flow(_) if !is_head && !bare => {
                self.write(&out)?;
                if r.patient {
                    // Пауза в плеере — не повод его отключать. Пропавшего найдёт keepalive.
                    self.s.set_write_timeout(None)?;
                }
                match r.body {
                    Body::Stream { len, source } => self.pour(source, Some(len), false),
                    Body::Flow(source) => self.pour(source, None, !self.old),
                    _ => Ok(()),
                }
            }
            _ => self.write(&out),
        }
    }

    /// `left` — сколько отдать, `None` — пока источник не скажет `End`; `parts` — частями, с длиной каждой.
    fn pour(&mut self, mut source: Box<dyn Source>, mut left: Option<u64>, parts: bool) -> io::Result<()> {
        source.begin(&self.s)?;
        while left != Some(0) {
            let max = left.unwrap_or(u64::MAX);
            let chunk = source.next(max)?;
            let n = match &chunk {
                Chunk::Wait if self.gone() => return Err(io::ErrorKind::ConnectionAborted.into()),
                Chunk::Wait => continue,
                Chunk::End if left.is_some() => return Err(io::ErrorKind::UnexpectedEof.into()),
                Chunk::End if parts => return self.write(b"0\r\n\r\n"),
                Chunk::End => return Ok(()),
                Chunk::File { len, .. } | Chunk::Memory { len, .. } => (*len as u64).min(max) as usize,
            };
            if n == 0 {
                continue; // часть нулевой длины означала бы конец ответа
            }
            if parts {
                self.write(format!("{n:x}\r\n").as_bytes())?;
            }
            match chunk {
                Chunk::File { file, at, .. } if self.secret.is_some() => self.write_file(&file, at, n)?,
                Chunk::File { file, at, .. } => ts_sys::send_file(&self.s, &file, at, n)?,
                Chunk::Memory { data, at, .. } => self.write(&data[at..at + n])?,
                Chunk::Wait | Chunk::End => {}
            }
            if parts {
                self.write(b"\r\n")?;
            }
            left = left.map(|l| l - n as u64);
        }
        Ok(())
    }

    /// Клиент закрыл соединение или шлёт вместо чтения ответа что-то большое. Присланное
    /// дочитываем: за непрочитанным байтом закрытия не видно.
    pub(crate) fn gone(&mut self) -> bool {
        if self.s.set_nonblocking(true).is_err() {
            return true;
        }
        let mut b = [0; 4096];
        let gone = loop {
            match read(&mut self.s, &mut self.secret, &mut b) {
                Ok(0) => break true,
                Err(e) if self.secret.is_some() && e.kind() == io::ErrorKind::Interrupted => {}
                Ok(n) if self.buf.len() + n > DRAIN => {
                    self.left = Left::Broken; // эти байты потеряны
                    break true;
                }
                Ok(n) => self.buf.extend(&b[..n]),
                Err(e) => break e.kind() != io::ErrorKind::WouldBlock,
            }
        };
        self.s.set_nonblocking(false).is_err() || gone
    }

    /// Закрыть сразу нельзя: если клиент ещё шлёт, система сбросит соединение вместе с нашим ответом.
    fn bye(&mut self) -> io::Result<()> {
        if let Some(c) = &mut self.secret {
            c.end(&self.s);
        }
        self.s.shutdown(std::net::Shutdown::Write)?;
        let until = Instant::now() + Duration::from_secs(2);
        while until > Instant::now() && self.more(until - Instant::now())? > 0 {
            self.buf.clear();
        }
        Ok(())
    }
}

fn read(s: &mut TcpStream, secret: &mut Option<Box<dyn Secret>>, b: &mut [u8]) -> io::Result<usize> {
    match secret {
        None => s.read(b),
        Some(c) => c.read(s, b),
    }
}

fn slow(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted)
}

fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        412 => "Precondition Failed",
        413 => "Request Entity Too Large",
        415 => "Unsupported Media Type",
        416 => "Requested Range Not Satisfiable",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}
