//! Поиск постеров в TMDB для веб-страницы: `GET /tmdb/search?query=…&language=ru` — список адресов
//! картинок. У TorrServer в TMDB ходит сама страница и видит ключ; у нас ходит сервер, и странице ключ
//! не нужен. Приложениям его, как TorrServer, отдаёт `/tmdb/settings`. Сами картинки загружает браузер.
//!
//! Адрес запроса и ключ в журнал не пишутся.

use serde::Deserialize;
use std::io;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;
use ts_client::{Ask, Url, escape, send};
use ts_http::{Request, Response};
use ts_module::{Context, Def, Module, On};

pub const DEF: Def = Def { id: "tmdb", default: false, paths: &["/tmdb/search"], events: false, start };

const TIME: Duration = Duration::from_secs(15);
const ANSWER: usize = 4 << 20;
/// Страница показывает двенадцать, у TMDB на странице ответа двадцать.
const POSTERS: usize = 20;
const QUERY: usize = 200;
/// Сколько поисков идёт сразу, остальные ждут.
const SEARCHES: usize = 4;
const TICK: Duration = Duration::from_millis(200);

struct Tmdb {
    key: String,
    search: String,
    images: String,
    images_ru: String,
    direct: bool,
    on: On,
    searches: Mutex<usize>,
    fewer: Condvar,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let get = |k: &str| c.set.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let key = get("key");
    if key.is_empty() {
        return Err("нужен ключ API: его бесплатно выдаёт themoviedb.org/settings/api".into());
    }
    let place = |k: &str, usual: &str| base(&get(k), usual).ok_or(format!("{k}: нужен адрес вида {usual}"));
    Ok(Box::new(Tmdb {
        key,
        search: search_url(&place("url", "https://api.themoviedb.org")?),
        images: place("images", "https://image.tmdb.org")?,
        images_ru: place("images_ru", "https://imagetmdb.com")?,
        direct: c.direct,
        on: c.on,
        searches: Mutex::new(0),
        fewer: Condvar::new(),
    }))
}

/// Адрес, как его понимает TorrServer: `https://` можно не писать, черта на конце лишняя.
fn base(set: &str, usual: &str) -> Option<String> {
    let s = if set.is_empty() { usual } else { set }.trim_end_matches('/');
    let s = if s.contains("://") { s.to_string() } else { format!("https://{}", s.trim_start_matches('/')) };
    Url::new(&s).filter(|_| !s.contains(['?', '#'])).map(|_| s)
}

/// TorrServer принимает и адрес с `/3`, и полный адрес поиска.
fn search_url(base: &str) -> String {
    if base.contains("/3/search/multi") {
        return base.into();
    }
    let after = base.find("://").map_or(0, |i| i + 3);
    let end = ["/3", "/search"].iter().filter_map(|p| base[after..].find(p)).min().map_or(base.len(), |i| after + i);
    format!("{}/3/search/multi", &base[..end])
}

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    results: Vec<One>,
}

#[derive(Deserialize)]
struct One {
    #[serde(default)]
    poster_path: Option<String>,
}

/// Адреса постеров. Путь приходит от чужого сервера, поэтому берём только похожее на имя файла.
fn posters(answer: &[u8], images: &str) -> Option<Vec<String>> {
    let good = |p: &String| p.starts_with('/') && p.len() < 200 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b));
    let all = serde_json::from_slice::<Found>(answer).ok()?.results.into_iter().filter_map(|o| o.poster_path).filter(good);
    Some(all.take(POSTERS).map(|p| format!("{images}/t/p/w300{p}")).collect())
}

/// Освобождает место и тогда, когда поиск упал.
struct Turn<'a>(&'a Tmdb);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.searches.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.fewer.notify_one();
    }
}

impl Module for Tmdb {
    fn handle(&self, r: &mut Request) -> Response {
        if r.method != "GET" || r.path != "/tmdb/search" {
            return Response::text(404, "404 page not found").with("Content-Type", "text/plain");
        }
        let query: String = r.param("query").unwrap_or_default().trim().chars().take(QUERY).collect();
        if query.is_empty() {
            return refuse(400, "нужно название");
        }
        // Страница спрашивает по-русски или по-английски, как у TorrServer.
        let ru = r.param("language").as_deref() == Some("ru");
        let Some(_turn) = self.turn(r) else { return Response::new(503) };
        let got = self.ask(r, &query, if ru { "ru" } else { "en" });
        let why = match got {
            Ok((200, body)) => match posters(&body, if ru { &self.images_ru } else { &self.images }) {
                Some(l) => return serde_json::to_vec(&l).map_or(Response::new(500), |b| Response::json(200, b)),
                None => "TMDB ответил непонятно, проверьте адрес API".to_string(),
            },
            Ok((401, _)) => "TMDB не принял ключ API".into(),
            Ok((code, _)) => format!("TMDB ответил кодом {code}"),
            Err(_) if self.needless(r) => return Response::new(503),
            Err(e) => format!("TMDB не отвечает: {}", plain(&e.to_string(), &self.key)),
        };
        ts_sys::log!("tmdb: {why}");
        refuse(502, &why)
    }
}

impl Tmdb {
    /// Модуль выключают или страница ушла: ответ никому не нужен.
    fn needless(&self, r: &mut Request) -> bool {
        !self.on.is_on(DEF.id) || r.gone()
    }

    fn turn(&self, r: &mut Request) -> Option<Turn<'_>> {
        let mut n = self.searches.lock().unwrap_or_else(PoisonError::into_inner);
        while *n >= SEARCHES {
            n = self.fewer.wait_timeout(n, TICK).unwrap_or_else(PoisonError::into_inner).0;
            if self.needless(r) {
                return None;
            }
        }
        *n += 1;
        Some(Turn(self))
    }

    fn ask(&self, r: &mut Request, query: &str, lang: &str) -> io::Result<(u16, Vec<u8>)> {
        let (key, query) = (escape(&self.key), escape(query));
        let url = format!("{}?api_key={key}&language={lang}&include_image_language={lang},null,en&query={query}", self.search);
        let headers = [("Accept", "application/json")];
        let ask = Ask { headers: &headers, time: TIME, silence: TIME, home_only: !self.direct, ..Ask::get(&url) };
        let reply = send(&ask, Box::new(|| self.needless(r)))?;
        match reply.code {
            200 => reply.bytes(ANSWER).map(|b| (200, b)),
            code => Ok((code, vec![])),
        }
    }
}

fn refuse(code: u16, why: &str) -> Response {
    Response::json(code, serde_json::json!({ "error": why }).to_string())
}

/// Причина в одну строку, недлинно и без ключа.
fn plain(why: &str, key: &str) -> String {
    let s: String = why.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    s.replace(key, "xxxxx").replace(&escape(key), "xxxxx").chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_like_torrserver() {
        for (s, want) in [
            ("", "https://api.themoviedb.org/3/search/multi"),
            ("https://api.themoviedb.org/3", "https://api.themoviedb.org/3/search/multi"),
            ("api.themoviedb.org/3/", "https://api.themoviedb.org/3/search/multi"),
            ("http://10.0.0.5:81/tmdb/", "http://10.0.0.5:81/tmdb/3/search/multi"),
            ("http://a/3/search/multi", "http://a/3/search/multi"),
            ("http://a/search/movie", "http://a/3/search/multi"),
            ("//a.b", "https://a.b/3/search/multi"),
        ] {
            assert_eq!(base(s, "https://api.themoviedb.org").map(|b| search_url(&b)).as_deref(), Some(want), "{s}");
        }
        for s in ["file:///etc", "http://", "a\r\nb", "http://a/?x=1"] {
            assert_eq!(base(s, "https://a"), None, "{s:?}");
        }
    }

    #[test]
    fn only_file_names() {
        let a = r#"{"results":[{"poster_path":"/a_1.jpg"},{"poster_path":null},{},{"poster_path":"/x\"><b>"},{"poster_path":"//e.org/@x"},{"poster_path":"b.jpg"},{"poster_path":"/b.jpg","id":1}]}"#;
        assert_eq!(posters(a.as_bytes(), "http://i").unwrap(), ["http://i/t/p/w300/a_1.jpg", "http://i/t/p/w300/b.jpg"]);
        assert_eq!(posters(b"{}", "http://i"), Some(vec![]));
        assert_eq!(posters(b"<html>", "http://i"), None);
        let many = format!(r#"{{"results":[{}]}}"#, vec![r#"{"poster_path":"/a"}"#; 99].join(","));
        assert_eq!(posters(many.as_bytes(), "").unwrap().len(), POSTERS);
    }

    #[test]
    fn reason_without_key() {
        assert_eq!(plain("a\nкл/1 %D0%BA%D0%BB%2F1", "кл/1"), "a xxxxx xxxxx");
    }
}
