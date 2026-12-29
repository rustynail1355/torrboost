//! Веб-страница. Лежит в программе одним сжатым файлом и уходит в браузер как есть; исходники
//! — `crates/modules/page` и тексты из `rust/lang`, собирает их `build.rs`. Свой язык добавляется файлом
//! `lang/de.txt` в папке настроек.

use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read;
use std::path::PathBuf;
use ts_http::{Meta, Request, Response, Source, content};
use ts_lang::file;
use ts_module::{Context, Def, Module};

pub const DEF: Def = Def {
    id: "web",
    default: true,
    paths: &["/", "/lang", "/index.html", "/favicon.ico", "/icon.png", "/site.webmanifest"],
    events: false,
    start,
};

static PAGE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html.gz"));
static SCRIPT: &str = include_str!(concat!(env!("OUT_DIR"), "/script.sha256"));
/// Значок для закладок и главного экрана телефона: сама страница рисует свой.
static ICON: &[u8] = include_bytes!("../../mod-dlna/files/icon-120.png");
const MANIFEST: &str = r##"{"name":"TorrServer Boost","short_name":"TorrServer","start_url":"./","display":"standalone","background_color":"#ffffff","theme_color":"#006b47","icons":[{"src":"icon.png","sizes":"120x120","type":"image/png"}]}"##;
/// Порог страницы в КБ: до 100 поднимать можно без вопроса.
#[cfg(test)]
const LIMIT: usize = 72;
const LANG_MAX: u64 = 256 << 10;

struct Web {
    langs: PathBuf,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    Ok(Box::new(Web { langs: c.dir.join("lang") }))
}

impl Module for Web {
    fn handle(&self, r: &mut Request) -> Response {
        if r.method != "GET" && r.method != "HEAD" {
            return Response::text(405, "method not allowed\n").with("Allow", "GET, HEAD");
        }
        let resp = match r.path.strip_prefix("/lang/") {
            _ if r.path == "/" || r.path == "/index.html" => page(r),
            _ if r.path == "/favicon.ico" || r.path == "/icon.png" => {
                Response::new(200).with("Content-Type", "image/png").with("Cache-Control", "max-age=86400").bytes(ICON.into())
            }
            _ if r.path == "/site.webmanifest" => {
                Response::new(200).with("Content-Type", "application/manifest+json").bytes(MANIFEST.into())
            }
            Some("") => Response::json(200, Value::from(self.list()).to_string()).with("Cache-Control", "no-cache"),
            Some(n) => match n.strip_suffix(".json").and_then(|c| self.read(c)) {
                Some(v) => Response::json(200, v.to_string()).with("Cache-Control", "no-cache"),
                None => Response::text(404, "404 page not found\n"),
            },
            None => Response::text(404, "404 page not found\n"),
        };
        resp.with("X-Content-Type-Options", "nosniff")
    }
}

fn page(r: &Request) -> Response {
    let csp = format!(
        "default-src 'none'; script-src 'sha256-{}'; style-src 'unsafe-inline'; img-src http: https: data:; \
         media-src 'self' blob:; connect-src 'self'; manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'",
        SCRIPT
    );
    let resp = Response::new(200)
        .with("Content-Type", "text/html; charset=utf-8")
        .with("Content-Security-Policy", csp)
        // Чужим сайтам адрес сервера не говорим, а своему нужен: по нему `danger` узнаёт свою страницу.
        .with("Referrer-Policy", "same-origin")
        .with("Cache-Control", "no-cache")
        .with("Vary", "Accept-Encoding");
    packed(r, resp, PAGE)
}

/// Отдаёт сжатое при сборке: браузеру как есть, остальным распакованным.
pub(crate) fn packed(r: &Request, resp: Response, gz: &'static [u8]) -> Response {
    // Конец gzip — контрольная сумма и длина всего текста.
    let etag = format!("\"{:016x}\"", gz[gz.len() - 8..].iter().fold(0u64, |n, b| n << 8 | *b as u64));
    if r.header("Accept-Encoding").is_some_and(takes_gzip) {
        let meta = Meta { len: gz.len() as u64, etag, modified: 0 };
        return content(r, resp.with("Content-Encoding", "gzip"), &meta, |at| Ok::<_, ()>(Box::new(Bytes(gz, at)) as Box<dyn Source>))
            .unwrap_or_else(|()| Response::new(500));
    }
    let mut out = vec![];
    match flate2::read::GzDecoder::new(gz).read_to_end(&mut out) {
        Ok(_) => resp.with("ETag", etag).bytes(out),
        Err(_) => Response::new(500),
    }
}

/// `gzip;q=0` значит «не присылать».
fn takes_gzip(accept: &str) -> bool {
    accept.split(',').any(|one| {
        let (name, q) = one.split_once(';').unwrap_or((one, ""));
        let q = q.trim().strip_prefix("q=").map_or(Some(1.), |q| q.trim().parse::<f32>().ok());
        name.trim().eq_ignore_ascii_case("gzip") && q.is_some_and(|q| q > 0.)
    })
}

struct Bytes(&'static [u8], u64);
impl Source for Bytes {
    fn next(&mut self, max: u64) -> std::io::Result<ts_http::Chunk> {
        let b = &self.0[self.1 as usize..];
        let len = b.len().min(max as usize);
        self.1 += len as u64;
        Ok(ts_http::Chunk::Memory { data: b[..len].into(), at: 0, len })
    }
}

/// Свой перевод — `lang/de.txt` или прежний `lang/de.json`; язык, вложенный в программу, важнее папки не считается.
const KINDS: [&str; 2] = ["txt", "json"];

impl Web {
    fn read(&self, code: &str) -> Option<Value> {
        let mine = |kind: &&str| {
            let path = self.langs.join(format!("{code}.{kind}"));
            let st = std::fs::metadata(&path).ok()?;
            let b = (st.is_file() && st.len() <= LANG_MAX).then(|| std::fs::read(path).ok())??;
            if *kind == "json" {
                return serde_json::from_slice(&b).ok();
            }
            let Ok(text) = String::from_utf8(b) else {
                ts_sys::log!("lang/{code}.txt не в UTF-8: сохраните его в UTF-8");
                return None;
            };
            let (lines, bad) = file::parse(&text);
            if !bad.is_empty() {
                ts_sys::log!("lang/{code}.txt: строки не вида «имя = текст» пропущены, их номера: {bad:?}");
            }
            Some(file::page(&lines))
        };
        let built = || ts_lang::MORE_PAGES.iter().find(|(c, _)| *c == code).and_then(|(_, p)| serde_json::from_str(p).ok());
        KINDS.iter().filter(|_| file::is_code(code)).find_map(mine).or_else(built)
    }

    fn list(&self) -> Vec<Value> {
        let files = std::fs::read_dir(&self.langs).into_iter().flatten().filter_map(|f| f.ok()?.file_name().into_string().ok());
        let own =
            files.filter_map(|f| f.rsplit_once('.').filter(|(c, k)| KINDS.contains(k) && file::is_code(c)).map(|(c, _)| c.to_string()));
        let codes: BTreeSet<String> = own.chain(ts_lang::MORE_PAGES.iter().map(|(c, _)| c.to_string())).collect();
        let one = |code: &String| {
            let v = self.read(code)?;
            Some(serde_json::json!({ "code": code, "name": v["_"].as_str().filter(|s| !s.is_empty()).unwrap_or(code) }))
        };
        codes.iter().filter_map(one).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_is_small() {
        assert!(PAGE.len() <= LIMIT << 10, "страница выросла до {} байт, порог {LIMIT} КБ", PAGE.len());
        for (v, ok) in
            [("gzip, deflate", true), ("br, GZIP;q=0.5", true), ("gzip;q=0", false), ("br", false), ("", false), ("x-gzip-no", false)]
        {
            assert_eq!(takes_gzip(v), ok, "{v}");
        }
    }

    #[test]
    fn own_languages() {
        let dir = std::env::temp_dir().join(format!("ts-lang-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let put = |f: &str, s: &[u8]| std::fs::write(dir.join(f), s).unwrap();
        put("qaa.txt", "[language]\nname = Deutsch\n[page]\nadd = Hinzufügen\n".as_bytes());
        put("qaa.json", br#"{"_": "alt"}"#);
        put("qab.json", br#"{"_": "Fran", "add": "Ajouter"}"#);
        put("qac.txt", b"[language]\nname = Espa\xf1ol\n");
        put("secrets.json", b"{}");
        let w = Web { langs: dir.clone() };
        let list = w.list();
        let own: Vec<_> =
            list.iter().filter(|v| v["code"].as_str().unwrap().starts_with("qa")).map(|v| v["name"].as_str().unwrap()).collect();
        assert_eq!(own, ["Deutsch", "Fran"]);
        assert_eq!(w.read("qaa").unwrap()["add"], "Hinzufügen");
        assert!(w.read("qac").is_none() && w.read("../qaa").is_none() && w.read("secrets").is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
