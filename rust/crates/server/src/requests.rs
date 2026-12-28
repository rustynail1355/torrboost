//! Файл запросов, `[log] requests`: код, адрес, что просили, какую часть файла и через сколько начался ответ.
//!
//! Файл пересылают, когда просят помощи, поэтому пишется только то, что перечислено здесь. Заголовок входа,
//! тело запроса, ссылки и незнакомые параметры в него не попадают: там бывают пароли, ключи и личные трекеры.

use crate::links;
use std::time::Instant;
use ts_http::{Request, unescape};

/// Короткие слова и числа: показываем как есть.
const SHOWN: &[&str] = &["index", "play", "stat", "save", "preload", "m3u", "fromlast", "format", "encoding", "track", "limit"];
/// Здесь значением бывает раздача: от ссылки остаётся её хеш.
const LINKS: &[&str] = &["link", "hash"];
/// Имя известно, значение не показываем.
const KNOWN: &[&str] = &["title", "poster", "category", "query", "search", "url"];

/// Запрос, каким он пришёл: по дороге к ответу параметры могут поменяться. Запись выключена — пусто.
pub struct Note(Option<(Instant, String)>);

impl Note {
    pub fn new(r: &Request) -> Note {
        Note(ts_sys::log::requests().then(|| (Instant::now(), target(&r.path, &r.query))))
    }

    pub fn write(self, r: &Request, code: u16) {
        let Some((start, what)) = self.0 else {
            if code >= 500 {
                ts_sys::debug!("ответ {code}: {} {:?}", method(r), path(&r.path));
            }
            return;
        };
        let part = r.header("Range").filter(|v| v.len() < 60 && v.bytes().all(|c| c.is_ascii_digit() || b"bytes=-, ".contains(&c)));
        ts_sys::log::request(format_args!(
            "{code} | {} | {:<7} {what:?}{}{} | {} мс",
            r.from.ip().to_canonical(),
            method(r),
            if part.is_some() { " " } else { "" },
            part.unwrap_or_default(),
            start.elapsed().as_millis()
        ));
    }
}

/// Метод придумывает клиент.
fn method<'a>(r: &'a Request<'_>) -> &'a str {
    if r.method.len() <= 10 && r.method.bytes().all(|c| c.is_ascii_uppercase()) { &r.method } else { "…" }
}

/// Ссылка вместо имени файла в пути может нести пароль или ключ, и закодирована она бывает не один раз.
/// От такого пути остаётся начало.
fn path(p: &str) -> String {
    let mut s = p.to_string();
    for _ in 0..5 {
        s = unescape(&s, false);
    }
    let low = s.to_ascii_lowercase();
    let mut end = [":/", "magnet:", "?", "="].iter().filter_map(|w| low.find(w)).min().unwrap_or(s.len());
    if let Some(at) = s[..end].find('@').or_else(|| s.find('@').filter(|_| end < s.len())) {
        end = s[..at.min(end)].rfind('/').map_or(0, |i| i + 1);
    }
    let mut out: String = s[..end].chars().take(300).collect();
    if out.len() < s.len() {
        out.push('…');
    }
    out
}

fn target(p: &str, query: &str) -> String {
    let (mut s, mut sign) = (path(p), '?');
    for one in query.split('&').filter(|p| !p.is_empty()).take(20) {
        let (k, v) = one.split_once('=').unwrap_or((one, ""));
        let (k, v) = (unescape(k, true), unescape(v, true));
        let (k, v) = match k.as_str() {
            k if SHOWN.contains(&k) => (k, if v.len() <= 10 && v.bytes().all(|c| c.is_ascii_alphanumeric()) { v } else { "…".into() }),
            k if LINKS.contains(&k) => (k, link(&v)),
            k if KNOWN.contains(&k) => (k, "…".into()),
            _ => ("…", String::new()),
        };
        s.push(sign);
        s += k;
        if !v.is_empty() {
            s.push('=');
            s += &v;
        }
        sign = '&';
    }
    s
}

fn link(v: &str) -> String {
    // Приложения кодируют ссылку дважды.
    let v = unescape(v, true);
    let id =
        v.strip_prefix("magnet:").and_then(|m| m.split_once("urn:btih:")).map_or(v.as_str(), |(_, h)| h.split('&').next().unwrap_or(h));
    links::hash(id).map_or("…".into(), |h| h.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn no_secrets() {
        let t = |q: &str| target("/stream/фильм.mkv", q);
        assert_eq!(t(&format!("link={H}&index=1&play")), format!("/stream/фильм.mkv?link={H}&index=1&play"));
        let twice = format!(
            "magnet%253A%253Fxt%253Durn%253Abtih%253A{H}%2526tr%253Dhttp%25253A%25252F%25252Ft%25252Fann%25253Fpasskey%25253DSECRET"
        );
        assert_eq!(t(&format!("link={twice}&play")), format!("/stream/фильм.mkv?link={H}&play"));
        for q in [
            "link=http%3A%2F%2Fu%3ASECRET%40host%2Fa.torrent",
            "link=magnet:?xt=urn:btih:SECRET",
            "token=SECRET",
            "SECRET",
            "SECRET=1",
            "index=SECRETSECRETSECRET",
            "play=%0ASECRET",
            "url=http://a/?key=SECRET",
            "query=SECRET",
        ] {
            assert!(!t(q).contains("SECRET"), "{q}: {}", t(q));
        }
        for p in [
            "/stream/http://u:SECRET@h/",
            "/stream/http:/u:SECRET@h/",
            "/stream/http%253A%252F%252Fu%253ASECRET%2540h",
            "/stream/u:SECRET@h/a",
            "/stream/MAGNET:?xt=1&tr=http://t/?passkey=SECRET",
            "/x%3Ftoken=SECRET",
            "/x%2525253Ftoken%2525253DSECRET",
        ] {
            assert!(!target(p, "").contains("SECRET"), "{p}: {}", target(p, ""));
        }
        assert_eq!(target("/play/Том и Джерри & Ко/1", ""), "/play/Том и Джерри & Ко/1");
        assert!(target(&"я".repeat(5000), "").chars().count() == 301);
    }
}
