//! Порт HTTPS глазами сервера и других модулей. Пока модуль `https` выключен, его ни у кого нет.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use ts_http::{Request, Response};

/// Обычное значение строки `port`.
const PORT: u16 = 8091;

/// Строки `[https]`, от которых зависит, что отвечают оба порта.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub port: u16,
    /// Обычный порт отправляет всех на HTTPS.
    pub redirect: bool,
    /// Кроме плееров: видео и плейлисты он отдаёт сам.
    pub http_media: bool,
    /// Обычный порт закрыт.
    pub only: bool,
}

impl Mode {
    /// Разбирает и проверяет строки. `plain` — обычный порт сервера.
    pub fn read(set: &HashMap<String, String>, plain: u16) -> Result<Mode, String> {
        let get = |k: &str| set.get(k).map_or("", |v| v.trim());
        // Другие слова сюда не доходят: `yes` и `no` из них делает сервер. Непонятное не угадываем.
        let yes = |k: &str| match get(k) {
            "yes" => Ok(true),
            "no" | "" => Ok(false),
            _ => Err(format!("{k}: нужно yes или no")),
        };
        let port = match get("port") {
            "" => PORT,
            p => p.parse().ok().filter(|p| *p > 0).ok_or("port: нужен порт от 1 до 65535")?,
        };
        let m = Mode { port, redirect: yes("redirect")?, http_media: yes("http_media")?, only: yes("only")? };
        let wrong = if port == plain {
            "port: этот порт занят обычным HTTP, нужен другой"
        } else if m.only && m.http_media {
            "only и http_media вместе не работают: only закрывает обычный порт"
        } else if m.http_media && !m.redirect {
            "http_media действует только вместе с redirect: без него видео и так идёт по обычному порту"
        } else if get("cert").is_empty() != get("key").is_empty() {
            "cert и key задаются вместе"
        } else {
            return Ok(m);
        };
        Err(wrong.into())
    }

    /// Отдаёт ли обычный порт видео.
    pub fn plain_media(&self) -> bool {
        !self.only && (!self.redirect || self.http_media)
    }

    /// Отправляет ли обычный порт этот запрос на HTTPS.
    pub fn moves(&self, r: &Request) -> bool {
        self.redirect && !(self.http_media && media(&r.path))
    }

    /// Тот же адрес на порту HTTPS. Имя в `Host` уже проверено, чужого там нет.
    pub fn moved(&self, r: &Request) -> Response {
        let name = host_name(r.header("Host").unwrap_or_default());
        if name.is_empty() {
            return Response::text(400, "use https\n");
        }
        let port = if self.port == 443 { String::new() } else { format!(":{}", self.port) };
        let target = if r.target.starts_with('/') { &r.target } else { "/" };
        Response::new(307).with("Location", format!("https://{name}{port}{target}"))
    }
}

/// Начало ссылок для плеера, когда запрос пришёл по HTTPS, а сертификат сделал сам сервер: плеер его не
/// примет, и если обычный порт отдаёт видео, вести надо на него.
pub fn for_players(home: &dyn crate::Home, r: &Request) -> Option<String> {
    let host = Some(host_name(r.header("Host").unwrap_or_default())).filter(|h| !h.is_empty()).unwrap_or("127.0.0.1");
    let plain = r.secure && home.https().is_some_and(|h| h.mode.plain_media() && h.own_cert());
    plain.then(|| format!("http://{host}:{}", home.port()))
}

/// Имя или адрес из `Host`, без порта; IPv6 — в скобках.
pub fn host_name(host: &str) -> &str {
    match host.rfind(':') {
        Some(i) if host.rfind(']').is_none_or(|b| b < i) => &host[..i],
        _ => host,
    }
}

/// То, что открывают плееры. Список — как у TorrServer.
fn media(path: &str) -> bool {
    let under = |dir: &str| path.strip_prefix(dir).is_some_and(|p| p.starts_with('/'));
    let hls = path.strip_prefix("/gst/").and_then(|p| p.find('/')).is_some_and(|i| i > 0);
    matches!(path, "/stream" | "/playlist") || hls || ["/stream", "/play", "/playlist", "/playlistall"].into_iter().any(under)
}

/// Работающий порт HTTPS.
pub struct Https {
    pub mode: Mode,
    cert: Mutex<(bool, Vec<String>)>,
}

impl Https {
    pub fn new(mode: Mode) -> Https {
        Https { mode, cert: Mutex::new((true, vec![])) }
    }

    /// Каким сертификатом отвечаем: `own` — своим, `names` — на какие имена выдан чужой.
    pub fn set_cert(&self, own: bool, names: Vec<String>) {
        *self.cert.lock().unwrap_or_else(PoisonError::into_inner) = (own, names);
    }

    /// Свой сертификат браузер примет после вопроса, а плееры не примут.
    pub fn own_cert(&self) -> bool {
        self.cert.lock().unwrap_or_else(PoisonError::into_inner).0
    }

    /// Имена из сертификата, который поставил владелец: под ними сервер и открывают.
    pub fn names(&self) -> Vec<String> {
        self.cert.lock().unwrap_or_else(PoisonError::into_inner).1.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings() {
        let read = |l: &[(&str, &str)]| Mode::read(&l.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), 8090);
        assert_eq!(read(&[]), Ok(Mode { port: 8091, redirect: false, http_media: false, only: false }));
        assert!(read(&[("redirect", "yes"), ("http_media", "yes"), ("port", "443")]).unwrap().plain_media());
        // как у TorrServer: only вместе с redirect — просто only
        assert!(!read(&[("redirect", "yes"), ("only", "yes")]).unwrap().plain_media());
        for bad in [
            &[("port", "8090")][..],
            &[("port", "0")],
            &[("port", "x")],
            &[("only", "что-то")],
            &[("http_media", "yes")],
            &[("http_media", "yes"), ("redirect", "yes"), ("only", "yes")],
            &[("cert", "/a")],
            &[("key", "/a")],
        ] {
            assert!(read(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn what_players_open() {
        for p in ["/stream", "/stream/a.mkv", "/play/ab/1", "/playlist", "/playlist/a", "/playlistall/all.m3u", "/gst/ab/master.m3u8"] {
            assert!(media(p), "{p}");
        }
        for p in ["/", "/streams", "/play", "/playlistall", "/torrents", "/gst/settings", "/gst//a", "/stream.html"] {
            assert!(!media(p), "{p}");
        }
        for (h, want) in [("nas:8090", "nas"), ("nas", "nas"), ("[::1]:8090", "[::1]"), ("[::1]", "[::1]"), ("", "")] {
            assert_eq!(host_name(h), want);
        }
    }
}
