//! Поиск через Jackett и Prowlarr: `GET /torznab/search/?query=…&index=…` и проверка адреса с ключом,
//! `POST /torznab/test`. Ответы — как у TorrServer. Свой сервер задаётся в разделе `[search_torznab]`, а
//! список, который приложения присылают в `/settings` (`TorznabUrls`), действует вместе с ним.
//!
//! Адрес и ключ в журнал не пишутся: в журнале только номер сервера в этом общем списке.

mod answer;
mod xml;

use serde::Deserialize;
use std::io;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts_client::{Ask, Url, escape, send};
use ts_http::{Request, Response, unescape};
use ts_module::{Context, Def, Module, On};

pub const DEF: Def = Def { id: "search_torznab", default: false, paths: &["/torznab"], events: false, start };

const AGENT: &str = concat!("TorrServer-Torznab/", env!("CARGO_PKG_VERSION"));
/// Сериалы и фильмы.
const USUAL: &str = "5000,2000";
/// На все серверы вместе: Jackett опрашивает трекеры не быстро.
const TIME: Duration = Duration::from_secs(120);
const ANSWER: usize = 32 << 20;
const BODY: usize = 1 << 20;
/// Раздач в одном ответе на все серверы: столько не показать, а память они занимают.
const FOUND: usize = 10_000;
/// Сколько поисков идёт сразу, остальные ждут: ответ бывает в несколько мегабайт.
const SEARCHES: usize = 4;
const TICK: Duration = Duration::from_millis(200);

/// Имена полей — как в `TorznabUrls`.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Server {
    #[serde(deserialize_with = "or_empty")]
    host: String,
    #[serde(deserialize_with = "or_empty")]
    key: String,
    #[serde(deserialize_with = "or_empty")]
    categories: String,
    /// `all` — искать везде, `manual` — где сказано в `categories`, иначе в сериалах и фильмах.
    #[serde(deserialize_with = "or_empty")]
    cat_type: String,
}

/// `null` — пустая строка, как в Go.
fn or_empty<'d, D: serde::Deserializer<'d>>(d: D) -> Result<String, D::Error> {
    Option::<String>::deserialize(d).map(Option::unwrap_or_default)
}

struct Torznab {
    /// Сначала список приложений: `index` считается по нему.
    servers: Vec<Server>,
    direct: bool,
    on: On,
    searches: Mutex<usize>,
    fewer: Condvar,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let get = |k: &str| c.set.get(k).map(|v| v.trim().to_string()).unwrap_or_default();
    let list: Vec<serde_json::Value> = serde_json::from_str(&get("TorznabUrls")).unwrap_or_default();
    // Негодная запись остаётся пустой и пропускается, но место занимает: номера остальных не сдвигаются.
    let mut servers: Vec<Server> = list.into_iter().map(|v| serde_json::from_value(v).unwrap_or_default()).collect();
    let (host, key) = (get("url"), get("key"));
    if !host.is_empty() {
        let wrong = if address(&host).is_none() {
            "url: нужен адрес вида http://192.168.1.10:9117/api/v2.0/indexers/all/results/torznab"
        } else if key.is_empty() {
            "нужен ключ API, его показывает Jackett или Prowlarr"
        } else {
            ""
        };
        // Серверы, которые прислало приложение, из-за ошибки в своём не пропадают.
        if !wrong.is_empty() && servers.is_empty() {
            return Err(wrong.into());
        }
        if !wrong.is_empty() {
            ts_sys::log!("search_torznab: {wrong}");
        }
        let categories = Some(get("categories")).filter(|c| !c.is_empty()).unwrap_or(USUAL.into());
        servers.push(Server { host, key, categories, cat_type: "manual".into() });
    }
    Ok(Box::new(Torznab { servers, direct: c.direct, on: c.on, searches: Mutex::new(0), fewer: Condvar::new() }))
}

/// Адрес `…/api`, как бы его ни вписали: без `http://`, с `/api` на конце, с параметрами.
fn address(host: &str) -> Option<String> {
    let host = host.trim();
    let host = if host.contains("://") { host.to_string() } else { format!("http://{host}") };
    let bare = host.split(['?', '#']).next().unwrap_or("").trim_end_matches('/');
    let url = format!("{}/api", bare.strip_suffix("/api").unwrap_or(bare).trim_end_matches('/'));
    Url::new(&url).map(|_| url)
}

/// Приложения кодируют запрос дважды. Если второй раз раскодировать нельзя, оставляем как есть.
fn query(r: &Request) -> String {
    let q = r.param("query").unwrap_or_default();
    let whole = q.split('%').skip(1).all(|p| p.len() >= 2 && p.bytes().take(2).all(|b| b.is_ascii_hexdigit()));
    if whole { unescape(&q, true) } else { q }
}

impl Module for Torznab {
    fn handle(&self, r: &mut Request) -> Response {
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", p) if p == "/torznab/search" || p.starts_with("/torznab/search/") => self.search(r),
            ("POST", "/torznab/test") => self.test(r),
            _ => Response::text(404, "404 page not found").with("Content-Type", "text/plain"),
        }
    }
}

/// Освобождает место и тогда, когда поиск упал.
struct Turn<'a>(&'a Torznab);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.searches.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.fewer.notify_one();
    }
}

impl Torznab {
    /// Модуль выключают или клиент ушёл: ответ никому не нужен.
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

    fn ask(&self, r: &mut Request, host: &str, params: &[(&str, &str)], time: Duration) -> io::Result<String> {
        let wrong = |why: String| io::Error::new(io::ErrorKind::InvalidData, why);
        let mut url = address(host).ok_or_else(|| wrong("wrong address".into()))?;
        for (i, (k, v)) in params.iter().enumerate() {
            url.extend([if i == 0 { "?" } else { "&" }, k, "=", &escape(v)]);
        }
        // Без имени программы часть серверов отвечает 403.
        let headers = [("User-Agent", AGENT)];
        let ask = Ask { headers: &headers, time, silence: time, home_only: !self.direct, ..Ask::get(&url) };
        let reply = send(&ask, Box::new(|| self.needless(r)))?;
        if reply.code != 200 {
            return Err(wrong(format!("status: {} {}", reply.code, reply.reason).trim_end().into()));
        }
        reply.bytes(ANSWER).map(|b| String::from_utf8(b).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    fn search(&self, r: &mut Request) -> Response {
        let (query, index) = (query(r), r.param("index").and_then(|i| i.parse::<usize>().ok()));
        let Some(_turn) = self.turn(r) else { return Response::json(200, "[]") };
        let until = Instant::now() + TIME;
        let one = index.filter(|i| *i < self.servers.len());
        let mut all = vec![];
        let mine = |(i, s): &(usize, &Server)| one.is_none_or(|n| n == *i) && !s.host.is_empty() && !s.key.is_empty();
        let list: Vec<_> = self.servers.iter().enumerate().filter(mine).collect();
        for (n, &(i, s)) in list.iter().enumerate() {
            let mut params = vec![("apikey", &*s.key), ("t", "search"), ("q", &query)];
            match s.cat_type.as_str() {
                "all" => {}
                "manual" if matches!(&*s.categories, "" | "all") => {}
                "manual" => params.push(("cat", &s.categories)),
                _ => params.push(("cat", USUAL)),
            }
            // Остаток времени делим поровну: зависший сервер не отнимает его у остальных.
            let time = until.saturating_duration_since(Instant::now()) / (list.len() - n) as u32;
            let got = self.ask(r, &s.host, &params, time);
            match got.map_err(|e| e.to_string()).and_then(|x| answer::found(&x, FOUND - all.len())) {
                Ok(f) => all.extend(f),
                Err(_) if self.needless(r) => break,
                Err(e) => ts_sys::log!("search_torznab: сервер {}: {}", i + 1, plain(&e, &s.key)),
            }
        }
        json(&all)
    }

    fn test(&self, r: &mut Request) -> Response {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Asked {
            #[serde(alias = "Host")]
            host: Option<String>,
            #[serde(alias = "Key")]
            key: Option<String>,
            /// Уже записанный сервер: страница ключей не видит. У TorrServer такого поля нет.
            index: Option<usize>,
        }
        let body = match r.body(BODY) {
            Ok(b) => b,
            Err(e) => return e.into(),
        };
        let Ok(a) = serde_json::from_slice::<Asked>(&body) else { return Response::new(400) };
        let Some(_turn) = self.turn(r) else { return Response::new(503) };
        let (host, key) = match a.index {
            Some(i) => self.servers.get(i).map(|s| (s.host.clone(), s.key.clone())).unwrap_or_default(),
            None => (a.host.unwrap_or_default(), a.key.unwrap_or_default()),
        };
        let params = [("apikey", &*key), ("t", "caps")];
        let got = self.ask(r, &host, &params, TIME);
        json(&match got.map_err(|e| e.to_string()).and_then(|x| answer::caps(&x)) {
            Ok(()) => serde_json::json!({ "success": true }),
            Err(e) => serde_json::json!({ "error": plain(&e, &key), "success": false }),
        })
    }
}

/// Слова чужого сервера для журнала и ответа: в одну строку, недлинно и без ключа, если он его повторил.
fn plain(why: &str, key: &str) -> String {
    let mut s: String = why.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    // Короткий ключ не настоящий, а заменять пришлось бы буквы в словах.
    if key.len() >= 6 {
        s = s.replace(key, "xxxxx").replace(&escape(key), "xxxxx");
    }
    s.chars().take(300).collect()
}

/// Go кодирует эти знаки и внутри JSON; вне строк их не бывает, поэтому заменяем по всему ответу. Каждый
/// становится шестью, а название пишется дважды: у раздутого нарочно ответа есть предел.
fn json(v: &impl serde::Serialize) -> Response {
    let Ok(s) = serde_json::to_string(v) else { return Response::new(500) };
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        if out.len() > 2 * ANSWER {
            ts_sys::log!("search_torznab: ответ слишком длинный, не отдаю");
            return Response::new(500);
        }
        if matches!(c, '<' | '>' | '&' | '\u{2028}' | '\u{2029}') { out.push_str(&format!("\\u{:04x}", c as u32)) } else { out.push(c) }
    }
    Response::json(200, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for (s, want) in [
            ("127.0.0.1:1/b/api/", "http://127.0.0.1:1/b/api"),
            (" https://j.org ", "https://j.org/api"),
            ("http://a/x/results/torznab/api?apikey=1&t=search#z", "http://a/x/results/torznab/api"),
            ("http://a//", "http://a/api"),
        ] {
            assert_eq!(address(s).as_deref(), Some(want), "{s}");
        }
        for s in ["", "/", "http://", "http://host:порт/?apikey=секрет", "file:///etc", "a\r\nb"] {
            assert_eq!(address(s), None, "{s:?}");
        }
    }

    #[test]
    fn words_of_a_stranger() {
        assert_eq!(plain("a\nERROR key=ключ%1 %D0%BA%D0%BB%D1%8E%D1%87%251", "ключ%1"), "a ERROR key=xxxxx xxxxx");
        assert_eq!((plain(&"щ".repeat(999), "").chars().count(), plain("a", "")), (300, "a".into()));
        let s: Server = serde_json::from_str(r#"{"Host":"h","Key":null,"Name":"x"}"#).unwrap();
        assert_eq!((&*s.host, &*s.key), ("h", ""));
    }

    #[test]
    fn json_like_go() {
        let ts_http::Body::Bytes(b) = json(&["<&>"]).body else { panic!() };
        assert_eq!(b, br#"["\u003c\u0026\u003e"]"#);
    }

    /// 12 МБ скобок превратились бы в 72 МБ.
    #[test]
    fn swollen_answer_is_refused() {
        assert_eq!(json(&"<".repeat(12 << 20)).code, 500);
        assert_eq!(json(&"a".repeat(ANSWER)).code, 200);
    }
}
