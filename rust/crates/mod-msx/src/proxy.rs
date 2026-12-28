//! `/msx/proxy?url=…&header=Имя: значение`: запрос на чужой сайт от имени сервера. Нужен там, где
//! страница сама туда обратиться не может.

use crate::{BODY, DEF, Msx};
use std::io::{self, ErrorKind, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::Duration;
use ts_client::{Ask, send};
use ts_http::{Body, Chunk, Request, Response, Source, unescape};

/// Кусков, прочитанных впрок; каждый не больше `PIECE`.
const QUEUE: usize = 16;
const PIECE: usize = 16 << 10;
const TICK: Duration = Duration::from_millis(200);
/// Этими заголовками распоряжается само соединение: чужие значения сбили бы границы запроса.
const OURS: [&str; 10] =
    ["host", "connection", "content-length", "transfer-encoding", "te", "trailer", "upgrade", "expect", "keep-alive", "proxy-connection"];

/// Чужая страница, открытая по нашему адресу, не должна действовать от имени сервера.
pub fn closed(resp: Response) -> Response {
    resp.with("Content-Security-Policy", "sandbox").with("X-Content-Type-Options", "nosniff")
}

struct Want {
    method: String,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    home_only: bool,
}

enum Msg {
    /// Код, тип и длина, если её назвали.
    Head(u16, String, Option<u64>),
    Data(Arc<[u8]>),
    End,
}

/// Ответ, который читает другой поток: `Source` ждать чужой сервер не может.
struct Flow {
    rx: Receiver<Msg>,
    gone: Arc<AtomicBool>,
}

impl Drop for Flow {
    fn drop(&mut self) {
        self.gone.store(true, Relaxed);
    }
}

impl Source for Flow {
    fn next(&mut self, _: u64) -> io::Result<Chunk> {
        match self.rx.recv_timeout(TICK) {
            Ok(Msg::Data(data)) => Ok(Chunk::Memory { at: 0, len: data.len(), data }),
            Ok(Msg::End) => Ok(Chunk::End),
            Err(RecvTimeoutError::Timeout) => Ok(Chunk::Wait),
            // Чужой ответ оборван: обрываем и свой, иначе он сойдёт за целый.
            Ok(Msg::Head(..)) | Err(RecvTimeoutError::Disconnected) => Err(ErrorKind::ConnectionAborted.into()),
        }
    }
}

pub fn proxy(m: &Msx, r: &mut Request) -> Response {
    let Some(url) = r.param("url").filter(|u| !u.is_empty()) else { return closed(Response::new(400)) };
    if !matches!(r.method.as_str(), "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE") {
        return closed(Response::new(405));
    }
    let named = r.query.split('&').filter_map(|p| p.split_once('=')).filter(|(k, _)| unescape(k, true) == "header");
    let headers = named.filter_map(|(_, v)| unescape(v, true).split_once(':').map(|(k, v)| (k.trim().to_string(), v.trim().to_string())));
    let headers = headers.filter(|(k, _)| !OURS.iter().any(|o| k.eq_ignore_ascii_case(o))).collect();
    let body = match r.body(BODY) {
        Ok(b) => b,
        Err(e) => return e.into(),
    };
    let want = Want { method: r.method.clone(), url, headers, body, home_only: !m.direct };

    let (tx, rx) = sync_channel(QUEUE);
    let flow = Flow { rx, gone: Arc::default() };
    let (gone, on) = (flow.gone.clone(), m.on.clone());
    let stop = move || gone.load(Relaxed) || !on.is_on(DEF.id);
    let job = move || {
        // Обрыв, который устроили мы сами, в журнал не пишем.
        let end = stop.clone();
        if let Err(e) = carry(&want, &tx, stop)
            && !end()
        {
            ts_sys::log!("msx: {e}");
        }
    };
    if std::thread::Builder::new().name("msx".into()).stack_size(512 << 10).spawn(job).is_err() {
        return closed(Response::new(503));
    }
    let (code, kind, len) = loop {
        match flow.rx.recv_timeout(TICK) {
            Ok(Msg::Head(code, kind, len)) => break (code, kind, len),
            Err(RecvTimeoutError::Timeout) if m.on.is_on(DEF.id) && !r.gone() => {}
            _ => return closed(Response::new(500)),
        }
    };
    let film = ["video/", "audio/"].iter().any(|t| kind.get(..6).is_some_and(|k| k.eq_ignore_ascii_case(t)));
    let mut resp = closed(Response::new(code).with("Content-Type", kind));
    if let Some(len) = len {
        resp = resp.with("Content-Length", len.to_string());
    }
    resp.body = match len {
        // На HEAD длина уже в заголовке, а тела не будет.
        Some(_) if r.method == "HEAD" => Body::Empty,
        Some(len) => Body::Stream { len, source: Box::new(flow) },
        None => Body::Flow(Box::new(flow)),
    };
    // Фильм на паузе телевизор не читает часами.
    if film { resp.patient() } else { resp }
}

/// Запрос и весь ответ. Очередь полна — ждём, пока клиент прочтёт; ушёл — `send` вернёт ошибку.
fn carry(w: &Want, tx: &SyncSender<Msg>, stop: impl FnMut() -> bool + Send + 'static) -> io::Result<()> {
    let away = |_| io::Error::from(ErrorKind::ConnectionAborted);
    let headers: Vec<_> = w.headers.iter().map(|(k, v)| (&**k, &**v)).collect();
    let ask = Ask {
        method: &w.method,
        headers: &headers,
        body: &w.body,
        time: Duration::MAX, // так может идти и видео
        home_only: w.home_only,
        // Иначе через нас дошли бы и туда, куда снаружи хода нет: 127.0.0.1 сервера, соседи в Docker.
        web_only: true,
        ..Ask::get(&w.url)
    };
    let mut a = send(&ask, Box::new(stop))?;
    let named = a.header("Content-Length").and_then(|n| n.parse().ok());
    let len = if w.method == "HEAD" { named } else { a.body.len() };
    tx.send(Msg::Head(a.code, a.header("Content-Type").unwrap_or_default().into(), len)).map_err(away)?;
    let mut b = vec![0; PIECE];
    loop {
        match a.body.read(&mut b)? {
            0 => return tx.send(Msg::End).map_err(away),
            n => tx.send(Msg::Data(b[..n].into())).map_err(away)?,
        }
    }
}
