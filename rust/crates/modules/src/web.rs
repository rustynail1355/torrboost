//! Веб-страница. Лежит в программе одним сжатым файлом и уходит в браузер как есть; исходники
//! — `crates/modules/page`, собирает их `build.rs`. Свой язык добавляется файлом `lang/de.json` в
//! папке настроек.

use std::io::Read;
use std::path::PathBuf;
use ts_http::{Meta, Request, Response, Source, content};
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
            Some("") => Response::json(200, serde_json::Value::from(self.list()).to_string()).with("Cache-Control", "no-cache"),
            Some(n) => match self.read(n) {
                Some(b) => Response::json(200, b).with("Cache-Control", "no-cache"),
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
    // Конец gzip — контрольная сумма и длина всей страницы.
    let etag = format!("\"{:016x}\"", PAGE[PAGE.len() - 8..].iter().fold(0u64, |n, b| n << 8 | *b as u64));
    if r.header("Accept-Encoding").is_some_and(takes_gzip) {
        let meta = Meta { len: PAGE.len() as u64, etag, modified: 0 };
        return content(r, resp.with("Content-Encoding", "gzip"), &meta, |at| Ok::<_, ()>(Box::new(Bytes(at)) as Box<dyn Source>))
            .unwrap_or_else(|()| Response::new(500));
    }
    let mut out = vec![];
    match flate2::read::GzDecoder::new(PAGE).read_to_end(&mut out) {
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

struct Bytes(u64);
impl Source for Bytes {
    fn next(&mut self, max: u64) -> std::io::Result<ts_http::Chunk> {
        let b = &PAGE[self.0 as usize..];
        let len = b.len().min(max as usize);
        self.0 += len as u64;
        Ok(ts_http::Chunk::Memory { data: b[..len].into(), at: 0, len })
    }
}

/// `de.json`, `pt-BR.json` → код языка. Других имён не бывает, поэтому из папки не выйти.
fn code(file: &str) -> Option<&str> {
    let c = file.strip_suffix(".json")?;
    let (a, b) = c.split_once('-').unwrap_or((c, "xx"));
    let ok = (2..=3).contains(&a.len()) && a.bytes().all(|c| c.is_ascii_lowercase());
    (ok && (2..=4).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_alphanumeric())).then_some(c)
}

impl Web {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        let path = self.langs.join(code(name).map(|_| name)?);
        let st = std::fs::metadata(&path).ok()?;
        let b = (st.is_file() && st.len() <= LANG_MAX).then(|| std::fs::read(path).ok())??;
        serde_json::from_slice::<serde_json::Value>(&b).is_ok().then_some(b)
    }

    /// Название языка лежит в самом файле под именем «_».
    fn list(&self) -> Vec<serde_json::Value> {
        let mut names: Vec<String> =
            std::fs::read_dir(&self.langs).into_iter().flatten().filter_map(|f| f.ok()?.file_name().into_string().ok()).collect();
        names.sort();
        let one = |n: &String| {
            let (code, v) = (code(n)?, serde_json::from_slice::<serde_json::Value>(&self.read(n)?).ok()?);
            let name = v["_"].as_str().filter(|s| !s.is_empty()).unwrap_or(code);
            Some(serde_json::json!({ "code": code, "name": name }))
        };
        names.iter().filter_map(one).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_is_small() {
        assert!(PAGE.len() <= 56 << 10, "страница выросла до {} байт, порог 56 КБ", PAGE.len());
        for (v, ok) in
            [("gzip, deflate", true), ("br, GZIP;q=0.5", true), ("gzip;q=0", false), ("br", false), ("", false), ("x-gzip-no", false)]
        {
            assert_eq!(takes_gzip(v), ok, "{v}");
        }
    }

    /// В двух языках одни и те же надписи, и все, что нужны сценарию, есть.
    #[test]
    fn languages_match() {
        fn names(v: &serde_json::Value, at: &str, out: &mut Vec<String>) {
            for (k, v) in v.as_object().into_iter().flatten() {
                out.push(format!("{at}{k}"));
                names(v, &format!("{at}{k}."), out);
            }
        }
        let read = |s: &str| {
            let mut l = vec![];
            names(&serde_json::from_str(s).unwrap(), "", &mut l);
            l.sort();
            l
        };
        let (ru, en) = (read(include_str!("../page/ru.json")), read(include_str!("../page/en.json")));
        assert_eq!(ru, en);
        for used in include_str!("../page/app.js").split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')) {
            if let Some(k) = used.strip_prefix("L.").and_then(|k| k.split('.').next()) {
                assert!(ru.iter().any(|n| n == k), "в app.js есть L.{k}, а в переводе нет");
            }
        }
    }

    #[test]
    fn language_names() {
        for (f, want) in [
            ("de.json", Some("de")),
            ("pt-BR.json", Some("pt-BR")),
            ("../x.json", None),
            ("de-..json", None),
            ("DE.json", None),
            ("de.txt", None),
        ] {
            assert_eq!(code(f), want, "{f}");
        }
    }
}
