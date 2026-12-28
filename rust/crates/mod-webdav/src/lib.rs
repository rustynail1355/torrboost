//! Модуль `webdav`: раздачи как сетевая папка по адресу `/dav`, только чтение.
//!
//! Доступ проверяет сам сервер до модуля: чужой адрес и чужое имя в `Host`. Сервер называет себя
//! классом 1, то есть без блокировок: по нему программы заранее знают, что записать сюда нельзя.

mod props;

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use ts_contract::Reader;
use ts_http::{Body, Chunk, Meta, Request, Response, Source, content};
use ts_module::{Context, Def, Module, On};
use ts_tree::{Kind, Miss, Node, ONLY_KNOWN, Tree, View};

pub const DEF: Def = Def { id: ID, default: false, paths: &[ROOT], events: false, start };

const ID: &str = "webdav";
const ROOT: &str = "/dav";
/// Сколько ждать список файлов раздачи.
const WAIT: Duration = Duration::from_secs(60);
const BODY_MAX: usize = 64 << 10;
/// `Depth: infinity` просит всё дерево одним ответом. Больше этого — отказ, который разрешает RFC
/// 4918: программа обойдёт папки по одной.
const DEEP_MAX: usize = 20_000;
/// Ответ длиннее этого уходит частями.
const PART: usize = 256 << 10;
/// Строк во всех ответах, которые сейчас отдаются. Один ответ, какой бы большой он ни был, можно всегда.
const LINES: usize = 300_000;
const STEP: u64 = 1 << 20;

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    Ok(Box::new(Dav { tree: Tree::new(c.core, c.set.contains_key(ONLY_KNOWN), true), on: c.on, lines: Arc::default() }))
}

struct Dav {
    tree: Tree,
    on: On,
    lines: Lines,
}

/// Сколько строк в ответах, которые сейчас отдаются.
type Lines = Arc<Mutex<usize>>;

/// Ответ на `PROPFIND`: текст пишется по мере того, как его забирают.
struct List {
    asked: props::Asked,
    nodes: std::vec::IntoIter<(String, Node)>,
    count: usize,
    lines: Lines,
    text: String,
    /// Уже написанное, но не отданное: байты, потому что буква может попасть на границу частей.
    over: Vec<u8>,
    ended: bool,
}

impl List {
    /// Пишет, пока не наберётся часть.
    fn write(&mut self) {
        while self.text.len() < PART && !self.ended {
            match self.nodes.next() {
                Some((p, n)) => self.asked.answer(&mut self.text, &format!("{ROOT}{p}"), &n),
                None => {
                    self.text += "</D:multistatus>";
                    self.ended = true;
                }
            }
        }
    }
}

impl Source for List {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        if self.over.is_empty() {
            self.write();
            self.over = std::mem::take(&mut self.text).into_bytes();
        }
        if self.over.is_empty() {
            return Ok(Chunk::End);
        }
        let left = self.over.split_off(self.over.len().min(max.min(STEP) as usize));
        let part = std::mem::replace(&mut self.over, left);
        Ok(Chunk::Memory { len: part.len(), data: part.into(), at: 0 })
    }
}

impl Drop for List {
    fn drop(&mut self) {
        *lock(&self.lines) -= self.count;
    }
}

fn lock(l: &Lines) -> MutexGuard<'_, usize> {
    l.lock().unwrap_or_else(|e| e.into_inner())
}

/// Читатель качалки как источник ответа.
struct Film {
    r: Box<dyn Reader>,
    at: u64,
}

impl Source for Film {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        // Раз в секунду отпускаем, чтобы сервер проверил, не ушёл ли плеер.
        let c = self.r.next(self.at, max.min(STEP) as usize, Duration::from_secs(1)).map_err(io::Error::other)?;
        Ok(match c {
            None => Chunk::Wait,
            Some(ts_contract::Chunk::File { file, at, len }) => {
                self.at += len as u64;
                Chunk::File { file, at, len }
            }
            Some(ts_contract::Chunk::Memory { data, at, len }) => {
                self.at += len as u64;
                Chunk::Memory { data, at, len }
            }
        })
    }
}

impl Module for Dav {
    fn handle(&self, r: &mut Request) -> Response {
        let resp = match r.method.as_str() {
            "OPTIONS" => options(200),
            "GET" | "HEAD" => self.file(r),
            "PROPFIND" => self.propfind(r).unwrap_or_else(|e| e),
            "PUT" | "POST" | "DELETE" | "MKCOL" | "COPY" | "MOVE" | "PROPPATCH" | "PATCH" => {
                Response::text(403, "эта папка только для чтения\n")
            }
            _ => options(405), // LOCK, UNLOCK: блокировок нет, и об этом сказано в `DAV`
        };
        // Страница из раздачи, открытая в браузере, не должна получить права страницы сервера.
        resp.with("Content-Security-Policy", "sandbox allow-downloads").with("X-Content-Type-Options", "nosniff")
    }
}

fn options(code: u16) -> Response {
    // Без MS-Author-Via Windows принимает адрес за сервер FrontPage.
    Response::new(code).with("Allow", "OPTIONS, GET, HEAD, PROPFIND").with("DAV", "1").with("MS-Author-Via", "DAV")
}

fn absent() -> Response {
    Response::text(404, "Not Found")
}

fn etag(n: &Node, len: u64) -> String {
    format!("\"{:x}{len:x}\"", u128::from(n.time) * 1_000_000_000)
}

impl Dav {
    /// Отвечает по дереву; если для ответа нужен список файлов раздачи, открывает её и ждёт.
    fn ask<T>(&self, r: &mut Request, ask: &dyn Fn(&View) -> Result<T, Miss>) -> Option<T> {
        let till = Instant::now() + WAIT;
        let mut more = || Instant::now() < till && self.on.is_on(ID) && !r.gone();
        self.tree.patiently(&mut more, ask)
    }

    fn file(&self, r: &mut Request) -> Response {
        let path = place(r);
        let Some(n) = self.ask(r, &|v| v.find(&path)) else { return absent() };
        let (Kind::File(index, len), Some(hash)) = (n.kind, n.hash) else {
            return options(405);
        };
        let resp = Response::new(200).with("Content-Type", ts_http::mime::of(&n.name)).patient();
        let meta = Meta { len, etag: etag(&n, len), modified: n.time };
        let open = |at| {
            let r = self.tree.core.reader(hash, index)?;
            Ok::<_, ts_contract::Error>(Box::new(Film { r, at }) as Box<dyn Source>)
        };
        content(r, resp, &meta, open).unwrap_or_else(|e| match e {
            ts_contract::Error::NoFile | ts_contract::Error::NoTorrent => absent(),
            e => Response::text(503, format!("{e}\n")),
        })
    }

    fn propfind(&self, r: &mut Request) -> Result<Response, Response> {
        let deep = match r.header("Depth").map(|d| d.trim().to_ascii_lowercase()).as_deref() {
            Some("0") => Some(0),
            Some("1") => Some(1),
            None | Some("infinity") => None,
            _ => return Err(Response::text(400, "wrong Depth\n")),
        };
        let asked = props::Asked::read(&r.body(BODY_MAX)?).ok_or_else(|| Response::text(400, "wrong XML\n"))?;
        let path = place(r);
        /// Почему списка нет, хотя папка есть.
        enum No {
            Deep,
            Busy,
        }
        let list = |v: &View| -> Result<Result<Vec<(String, Node)>, No>, Miss> {
            // По одному: пока список собирают, в общем счёте его ещё нет.
            let mut lines = lock(&self.lines);
            if *lines > LINES {
                return Ok(Err(No::Busy));
            }
            let first = v.find(&path)?;
            let dir = first.kind == Kind::Dir;
            let mut out = vec![(path.clone(), first)];
            if deep == Some(0) || !dir {
                *lines += out.len();
                return Ok(Ok(out));
            }
            // Ждать можно только саму названную папку. Раздачи глубже, чьих файлов мы ещё не знаем,
            // остаются пустыми: иначе один запрос открыл бы их все.
            let (mut todo, mut dirs) = (vec![(path.clone(), v.list(&path)?)], vec![]);
            let mut count = 0;
            while let Some((up, nodes)) = todo.pop() {
                count += nodes.len();
                if deep.is_none() && count > DEEP_MAX {
                    return Ok(Err(No::Deep));
                }
                for n in nodes {
                    let p = format!("{up}/{}", n.name);
                    if deep.is_none() && n.kind == Kind::Dir {
                        dirs.push(p.clone());
                    }
                    out.push((p, n));
                }
                // По одной папке за раз: содержимое всех сразу в памяти не держим.
                todo.extend(dirs.pop().map(|p: String| {
                    let l = v.list(&p).unwrap_or_default();
                    (p, l)
                }));
            }
            *lines += out.len();
            Ok(Ok(out))
        };
        let nodes = self.ask(r, &list).ok_or_else(absent)?;
        let xml = |code, s: String| Response::new(code).with("Content-Type", "text/xml; charset=utf-8").bytes(s.into_bytes());
        let nodes = match nodes {
            Ok(l) => l,
            Err(No::Deep) => {
                let why = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>";
                return Err(xml(403, why.into()));
            }
            Err(No::Busy) => return Err(Response::text(503, "слишком много больших папок сразу\n").with("Retry-After", "5")),
        };
        let text = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><D:multistatus xmlns:D=\"DAV:\">");
        let (count, lines) = (nodes.len(), self.lines.clone());
        let mut l = List { asked, nodes: nodes.into_iter(), count, lines, text, over: vec![], ended: false };
        l.write();
        // Короткий ответ — целиком и с длиной: так его понимают и самые простые программы.
        if l.ended {
            return Ok(xml(207, std::mem::take(&mut l.text)));
        }
        Ok(Response { body: Body::Flow(Box::new(l)), ..xml(207, String::new()) })
    }
}

/// Место в дереве: `/категория/раздача/файл`, у корня пусто.
fn place(r: &Request) -> String {
    let p = r.path.strip_prefix(ROOT).unwrap_or_default();
    p.split('/').filter(|s| !s.is_empty()).flat_map(|s| ["/", s]).collect()
}
