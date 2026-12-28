//! `/torrent/upload`: файлы .torrent формой, один или несколько.

use crate::app::{App, json};
use crate::library::Card;
use crate::{guard, links};
use std::sync::atomic::{AtomicUsize, Ordering::*};
use ts_http::{Request, Response};

/// Вся форма. Описание раздачи в несколько тысяч файлов занимает единицы мегабайт.
const FORM_MAX: usize = 32 << 20;
const HEAD_MAX: usize = 8 << 10;
const PARTS_MAX: usize = 1000;
/// Файлов за раз и байт во всех полях вместе: поля повторяются у каждой раздачи.
const FILES_MAX: usize = 100;
const FIELDS_MAX: usize = 256 << 10;
/// Байт в путях файлов у всех раздач вместе: маленький .torrent может развернуться в сотни раз.
const PATHS_MAX: usize = 64 << 20;
/// Форма лежит в памяти, поэтому одновременно их немного.
const AT_ONCE: usize = 4;

static NOW: AtomicUsize = AtomicUsize::new(0);

struct Turn;

impl Turn {
    fn take() -> Option<Turn> {
        let turn = Turn; // уронится и вернёт место, даже если оно лишнее
        (NOW.fetch_add(1, AcqRel) < AT_ONCE).then_some(turn)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        NOW.fetch_sub(1, AcqRel);
    }
}

pub fn upload(app: &App, r: &mut Request) -> Result<Response, Response> {
    guard::danger_but_extension(r)?; // форму браузер шлёт с любой страницы без спроса
    let kind = r.header("Content-Type").unwrap_or("").to_string();
    let form = kind.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("multipart/form-data");
    let edge = param(&kind, "boundary").filter(|b| form && !b.is_empty() && b.len() <= 200).ok_or(Response::new(400))?;
    let _turn = Turn::take().ok_or(Response::text(503, "too many uploads\n"))?;
    let body = r.body(FORM_MAX)?;
    let parts = parts(&body, &edge).ok_or(Response::new(400))?;
    let fields: usize = parts.iter().filter(|p| !p.file).map(|p| p.data.len()).sum();
    if fields > FIELDS_MAX || parts.iter().filter(|p| p.file).count() > FILES_MAX {
        return Err(Response::text(413, "form is too large\n"));
    }
    let text = |k: &str| {
        let p = parts.iter().find(|p| !p.file && p.name == k);
        p.map(|p| String::from_utf8_lossy(p.data).into_owned()).unwrap_or_default()
    };
    let save = parts.iter().any(|p| !p.file && p.name == "save"); // с любым значением, как у TorrServer
    let card = Card { title: text("title"), poster: text("poster"), category: text("category"), data: text("data"), timestamp: 0 };
    app.ready().map_err(|e| crate::app::error(500, &e.to_string()))?;
    let (mut done, mut paths) = (vec![], 0);
    for p in parts.iter().filter(|p| p.file) {
        // Негодный файл остальным не мешает, как у TorrServer.
        let added = ts_engine::torrent_file(p.data).and_then(|s| {
            let hash = s.hash;
            let status = app.lib.add(links::clean(s, app.own_port), card.clone(), save)?;
            paths += app.lib.get(hash).map_or(0, |t| t.files.iter().map(|f| f.path.len()).sum());
            Ok(status)
        });
        match added {
            Ok(s) if paths > PATHS_MAX && !done.is_empty() => {
                ts_sys::log!("загрузка .torrent: слишком много файлов сразу, остальные пропущены");
                done.push(s);
                break;
            }
            Ok(s) => done.push(s),
            Err(e) => ts_sys::log!("загрузка .torrent: {e}"),
        }
    }
    Ok(match done.as_slice() {
        [] => Response::json(200, "null"),
        [one] => json(one),
        many => json(&many),
    })
}

struct Part<'a> {
    name: String,
    file: bool,
    data: &'a [u8],
}

fn find(b: &[u8], what: &[u8]) -> Option<usize> {
    b.windows(what.len()).position(|w| w == what)
}

/// Граница, а не просто похожие на её начало данные: за ней конец строки или `--`.
fn find_edge(b: &[u8], edge: &[u8]) -> Option<usize> {
    let whole = |w: &[u8]| [&b"--"[..], b"\r\n", b" ", b"\t"].iter().any(|e| w[edge.len()..].starts_with(e));
    b.windows(edge.len() + 2).position(|w| w.starts_with(edge) && whole(w))
}

/// Разбирает форму. `None` — форма испорчена или оборвана.
fn parts<'a>(body: &'a [u8], edge: &str) -> Option<Vec<Part<'a>>> {
    let edge = format!("\r\n--{edge}").into_bytes();
    let mut rest = match body.strip_prefix(&edge[2..]) {
        Some(r) => r,
        None => &body[find_edge(body, &edge)? + edge.len()..],
    };
    let mut out = vec![];
    while !rest.starts_with(b"--") {
        if out.len() >= PARTS_MAX {
            return None;
        }
        let line = find(&rest[..rest.len().min(HEAD_MAX)], b"\r\n")?;
        if rest[..line].iter().any(|c| *c != b' ' && *c != b'\t') {
            return None;
        }
        // Заголовков может не быть вовсе, поэтому ищем пустую строку вместе с концом границы.
        let head = &rest[line..];
        let n = find(&head[..head.len().min(HEAD_MAX)], b"\r\n\r\n")?;
        let data = &head[n + 4..];
        let end = find_edge(data, &edge)?;
        let text = String::from_utf8_lossy(&head[..n]).into_owned();
        let about = text.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case("content-disposition"));
        if let Some(name) = about.and_then(|(_, v)| param(v, "name")) {
            let file = about.is_some_and(|(_, v)| ["filename", "filename*"].iter().any(|k| param(v, k).is_some_and(|f| !f.is_empty())));
            out.push(Part { name, file, data: &data[..end] });
        }
        rest = &data[end + edge.len()..];
    }
    Some(out)
}

/// Параметр заголовка: `вид; name=значение; name="значение в \" кавычках"`.
fn param(head: &str, name: &str) -> Option<String> {
    let mut rest = head.split_once(';')?.1;
    loop {
        let (k, v) = rest.split_once('=')?;
        let v = v.trim_start();
        let (mut out, mut used) = (String::new(), v.len());
        if let Some(q) = v.strip_prefix('"') {
            let mut skip = false;
            for (i, c) in q.char_indices() {
                match c {
                    '\\' if !skip => {
                        skip = true;
                        continue;
                    }
                    '"' if !skip => {
                        used = i + 2;
                        break;
                    }
                    _ => out.push(c),
                }
                skip = false;
            }
        } else {
            used = v.find(';').unwrap_or(v.len());
            out = v[..used].trim_end().into();
        }
        if k.trim_matches([' ', '\t', ';']).eq_ignore_ascii_case(name) {
            return Some(out);
        }
        rest = &v[used..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header() {
        let h = r#"form-data; name="a; b=\"c\""; filename=x.torrent ; size=5"#;
        assert_eq!(param(h, "name").unwrap(), r#"a; b="c""#);
        assert_eq!((param(h, "filename").unwrap().as_str(), param(h, "SIZE").unwrap().as_str()), ("x.torrent", "5"));
        for h in ["", "a", "a;", "a; b", r#"a; b="c"#, "a; =", "я; я=\"я"] {
            assert_eq!(param(h, "name"), None, "{h}");
        }
    }

    #[test]
    fn form() {
        let file = b"Content-Disposition: form-data; name=\"f\"; filename=\"\xd1\x8f\"\r\nContent-Type: x/y\r\n\r\n\r\n--edgeX\0\xff\r\n";
        let b = [&b"--edge\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\n\xd0\xaf\r\n--edge\r\n"[..], file, b"\r\n--edge--\r\n"]
            .concat();
        let p = parts(&b, "edge").unwrap();
        assert_eq!(p.len(), 2);
        assert!(p[0].name == "title" && !p[0].file && p[0].data == "Я".as_bytes());
        assert!(p[1].file && p[1].data == b"\r\n--edgeX\0\xff\r\n");
        assert_eq!(parts(b"--edge--\r\n", "edge").unwrap().len(), 0);
        for n in 0..b.len() - 4 {
            assert!(parts(&b[..n], "edge").is_none(), "оборвана на {n}");
        }
        assert!(parts("мусор".as_bytes(), "edge").is_none());
    }
}
