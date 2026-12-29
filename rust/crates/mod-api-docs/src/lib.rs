//! Страница с описанием адресов сервера: `/swagger`. Сама страница — Swagger UI из сборки
//! TorrServer (Apache-2.0), без карт исходников; `doc.json` — описание адресов.

use serde_json::Value;
use std::io::Read;
use ts_http::{Body, Chunk, Request, Response, Source};
use ts_module::{Context, Def, Module, On};

pub const DEF: Def = Def { id: "api_docs", default: false, paths: &["/swagger"], events: false, start };

/// Как в `server/src/version.rs`: номер у всей программы один.
const VERSION: &str = match option_env!("TS_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

static DOC: &[u8] = include_bytes!("../files/doc.json");

macro_rules! files {
    ($($name:literal: $kind:literal,)*) => {
        &[$(($name, $kind, include_bytes!(concat!("../files/", $name, ".gz")))),*]
    };
}
/// Имя, вид, содержимое в gzip.
static FILES: &[(&str, &str, &[u8])] = files! {
    "index.html": "text/html; charset=utf-8",
    "index.css": "text/css; charset=utf-8",
    "swagger-ui.css": "text/css; charset=utf-8",
    "swagger-ui-bundle.js": "application/javascript",
    "swagger-ui-standalone-preset.js": "application/javascript",
    "swagger-initializer.js": "application/javascript",
    "oauth2-redirect.html": "text/html; charset=utf-8",
    "favicon-16x16.png": "image/png",
    "favicon-32x32.png": "image/png",
};

/// Первая часть адреса → модуль, которому он принадлежит. Выключенный модуль не описывается.
const OWNERS: [(&str, &str); 9] = [
    ("audio", "subtitles"),
    ("ffp", "mediainfo"),
    ("gst", "transcode"),
    ("search", "search_rutor"),
    ("ssl", "https"),
    ("subs", "subtitles"),
    ("torznab", "search_torznab"),
    ("viewed", "viewed"),
    ("waf", "sitefilter"),
];

struct Docs(On);

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    Ok(Box::new(Docs(c.on)))
}

impl Module for Docs {
    fn handle(&self, r: &mut Request) -> Response {
        if r.method != "GET" && r.method != "HEAD" {
            return Response::text(404, "404 page not found").with("Content-Type", "text/plain");
        }
        if r.path == "/swagger" || r.path == "/swagger/" {
            return Response::new(302).with("Location", "/swagger/index.html");
        }
        let name = r.path.rsplit('/').next().unwrap_or("");
        let resp = if name == "doc.json" {
            match describe(DOC, |id| self.0.is_on(id)) {
                Ok(d) => Response::json(200, d),
                Err(_) => Response::new(500),
            }
        } else if let Some((_, kind, packed)) = FILES.iter().find(|f| f.0 == name) {
            file(kind, packed, r.header("Accept-Encoding").is_some_and(|v| v.contains("gzip")))
        } else {
            Response::text(404, "Not Found")
        };
        resp.with("X-Content-Type-Options", "nosniff")
    }
}

fn file(kind: &str, packed: &'static [u8], gzip: bool) -> Response {
    let mut resp = Response::new(200).with("Content-Type", kind).with("Vary", "Accept-Encoding");
    if kind.starts_with("text/html") {
        // Кнопки страницы отправляют команды серверу: чужой сайт не должен показывать её у себя.
        resp = resp.with("Content-Security-Policy", "frame-ancestors 'self'");
    }
    if gzip {
        resp.body = Body::Stream { len: packed.len() as u64, source: Box::new(Static(packed)) };
        return resp.with("Content-Encoding", "gzip");
    }
    let mut out = vec![];
    match flate2::read::GzDecoder::new(packed).read_to_end(&mut out) {
        Ok(_) => resp.bytes(out),
        Err(_) => Response::new(500),
    }
}

struct Static(&'static [u8]);

impl Source for Static {
    fn next(&mut self, max: u64) -> std::io::Result<Chunk> {
        let (now, rest) = self.0.split_at(self.0.len().min(64 << 10).min(max as usize));
        self.0 = rest;
        Ok(Chunk::Memory { data: now.into(), at: 0, len: now.len() })
    }
}

fn describe(doc: &[u8], on: impl Fn(&str) -> bool) -> serde_json::Result<String> {
    let mut d: Value = serde_json::from_slice(doc)?;
    if let Some(paths) = d["paths"].as_object_mut() {
        paths.retain(|p, _| {
            let first = p.split('/').nth(1).unwrap_or("");
            OWNERS.iter().find(|o| o.0 == first).is_none_or(|o| on(o.1))
        });
    }
    d["info"]["version"] = VERSION.into();
    serde_json::to_string(&d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_only_working() {
        let paths = |on: &[&str]| {
            let d: Value = serde_json::from_str(&describe(DOC, |id| on.contains(&id)).unwrap()).unwrap();
            assert_eq!(d["info"]["version"], VERSION);
            d["paths"].as_object().unwrap().keys().cloned().collect::<Vec<_>>()
        };
        let own = |p: &String| OWNERS.iter().any(|o| p[1..].split('/').next() == Some(o.0));
        let none = paths(&[]);
        assert!(!none.iter().any(own) && none.iter().any(|p| p == "/torrents"));
        assert!(paths(&["search_rutor"]).iter().filter(|p| own(p)).all(|p| p.starts_with("/search")));
        // каждое имя из списка владельцев действительно есть в описании
        let all = paths(&OWNERS.map(|o| o.1));
        for o in OWNERS {
            assert!(all.iter().any(|p| p[1..].split('/').next() == Some(o.0)), "{}", o.0);
        }
    }

    #[test]
    fn files_are_whole() {
        for (name, kind, packed) in FILES {
            let r = file(kind, packed, false);
            assert!(r.code == 200 && matches!(r.body, Body::Bytes(b) if !b.is_empty()), "{name}");
            let Body::Stream { len, mut source } = file(kind, packed, true).body else { panic!() };
            let mut got = vec![];
            while (got.len() as u64) < len {
                let Chunk::Memory { data: b, .. } = source.next(len - got.len() as u64).unwrap() else { panic!() };
                got.extend_from_slice(&b);
            }
            assert!(got == *packed, "{name}");
        }
    }
}
