//! Кого пускать. Проверяется до любой ручки, поэтому новая ручка защищена сама.

use std::net::IpAddr;
use ts_allow::Allow;
use ts_http::{Request, Response};

pub struct Guard {
    allow: Allow,
}

impl Guard {
    /// Пусто — домашние сети. Ошибка останавливает запуск: молча пустить всех или никого было бы хуже.
    pub fn new(list: &[String]) -> Result<Guard, String> {
        let list = list.iter().map(|s| s.parse()).collect::<Result<Vec<_>, _>>().map_err(|e| format!("--allow: {e}"))?;
        Ok(Guard { allow: if list.is_empty() { Allow::Home } else { Allow::List(list) } })
    }

    pub fn allowed(&self, ip: IpAddr) -> bool {
        self.allow.has(ip)
    }

    /// `Some` — отказ. `names` — свои имена сервера из настроек.
    pub fn check(&self, r: &Request, names: &[String]) -> Option<Response> {
        // Сервер пришёл сам к себе по ссылке или трекеру из чужой раздачи. Метку ставит качалка;
        // узнать своего по адресу нельзя: в Docker он видит себя чужим.
        if r.header(ts_contract::OWN_HEADER).is_some() || r.header("User-Agent") == Some("tsprobe") {
            return Some(Response::text(403, "forbidden\n"));
        }
        if !self.allowed(r.from.ip()) {
            return Some(Response::text(403, "forbidden\n"));
        }
        // Чужой сайт может направить своё имя на домашний адрес и говорить с сервером от имени
        // страницы. Домашние имена и адреса цифрами он так подделать не может.
        if r.header("Host").is_some_and(|h| !local_name(h) && !own_name(h, names)) {
            return Some(Response::text(421, "unknown host name\n"));
        }
        None
    }
}

/// Опасная команда: меняет настройки, стирает, выключает, запускает, выдаёт ключи. Чужой странице
/// в браузере она закрыта; чтение и просмотр остаются открытыми (решение владельца, нужно Lampa).
/// Ставится первой строкой обработчика: `danger(r)?`. Своих проверок `Origin` не писать.
///
/// Программы (Kodi, пульт, приложения) этих заголовков не шлют, их запрет не касается. К GET строже:
/// его вызывает картинка или ссылка на любом сайте, а `Origin` и `Referer` при этом можно скрыть.
/// Поэтому браузеру без подтверждения «страница своя» отказано, даже если адрес набран руками.
pub fn danger(r: &Request) -> Result<(), Response> {
    let own = |v: &str| {
        let (scheme, rest) = v.split_once("://").unwrap_or_default();
        // Страница без шифрования — не своя для HTTPS: на порту 80 той же машины бывает другой сайт.
        let plain = r.secure && scheme.eq_ignore_ascii_case("http");
        !plain && r.header("Host").is_some_and(|h| h.eq_ignore_ascii_case(rest.split('/').next().unwrap_or("")))
    };
    let browser = || r.header("User-Agent").is_some_and(|u| u.starts_with("Mozilla/")) || r.header("Sec-Fetch-Mode").is_some();
    let ok = match r.header("Origin").or(r.header("Referer")) {
        Some(from) => own(from),
        None if r.method == "GET" || r.method == "HEAD" => !browser(),
        None => r.header("Sec-Fetch-Site") != Some("cross-site"),
    };
    if ok { Ok(()) } else { Err(crate::app::error(403, "forbidden for other sites")) }
}

/// То же, но расширению браузера можно: TorrServer Adder загружает .torrent и заменяет раздачу.
/// Расширение ставит сам пользователь, а страница назваться им не может: `Origin` пишет браузер.
/// Настройки, `wipe` и выключение остаются под `danger` и для расширений.
pub fn danger_but_extension(r: &Request) -> Result<(), Response> {
    let schemes = ["chrome-extension", "moz-extension", "safari-web-extension"];
    match r.header("Origin").and_then(|o| o.split_once("://")) {
        Some((s, _)) if schemes.contains(&s) => Ok(()),
        _ => danger(r),
    }
}

/// `Origin` или, если его нет, `Referer` — страница одного из `sites`. Имя сравнивается целиком;
/// `Origin: null` (страница в `sandbox`, файл) не подходит никому.
fn listed(r: &Request, sites: &[String]) -> bool {
    let page = r.header("Origin").or(r.header("Referer")).and_then(|v| v.split_once("://"));
    let Some((_, rest)) = page.filter(|(s, _)| matches!(*s, "http" | "https")) else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n);
    !host.contains('@') && sites.iter().any(|s| s.eq_ignore_ascii_case(name))
}

/// `danger`, но сайтам из списка владельца можно. Только для ручек модуля, у которого есть такой список.
pub fn danger_but_sites(r: &Request, sites: &[String]) -> Result<(), Response> {
    if listed(r, sites) { Ok(()) } else { danger(r) }
}

/// Файлы с диска: чужой странице закрыто и чтение. В отличие от `danger`, пускает браузер, который о
/// странице не сказал ничего: так приходят плеер телевизора и адрес, набранный руками, а чужая
/// страница без `Origin` содержимого не увидит.
pub fn private_but_sites(r: &Request, sites: &[String]) -> Result<(), Response> {
    let silent = r.header("Origin").or(r.header("Referer")).is_none();
    if silent && r.header("Sec-Fetch-Site") != Some("cross-site") { Ok(()) } else { danger_but_sites(r, sites) }
}

/// Имя, вписанное в `names` файла настроек или в сертификат; `*.` бывает только в нём и значит одну часть имени.
fn own_name(host: &str, names: &[String]) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n).trim_end_matches('.');
    let upper = name.split_once('.').map_or("", |(_, up)| up);
    names.iter().any(|n| n.eq_ignore_ascii_case(name) || n.strip_prefix("*.").is_some_and(|z| z.eq_ignore_ascii_case(upper)))
}

/// Адрес цифрами, имя без точки (`nas`, `torrserver` в Docker) или домашняя зона.
fn local_name(host: &str) -> bool {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split(']').next().is_some_and(|a| a.parse::<std::net::Ipv6Addr>().is_ok());
    }
    let name = host.rsplit_once(':').map_or(host, |(n, _)| n).trim_end_matches('.').to_ascii_lowercase();
    let zones = [".local", ".lan", ".home", ".internal", ".home.arpa", ".localhost", ".localdomain"];
    name.parse::<std::net::Ipv4Addr>().is_ok() || !name.contains('.') || zones.iter().any(|z| name.ends_with(z))
}

/// Разрешения для страниц других адресов (Lampa и другие), как у TorrServer.
pub fn cors(r: &Request, resp: Response) -> Response {
    if r.header("Origin").is_none() { resp } else { resp.with("Access-Control-Allow-Origin", "*") }
}

/// Вопрос браузера перед запросом с чужой страницы.
pub fn preflight(r: &Request) -> Option<Response> {
    (r.method == "OPTIONS" && r.header("Origin").is_some()).then(|| {
        Response::new(204)
            .with("Access-Control-Allow-Methods", "GET,POST,PUT,PATCH,HEAD,OPTIONS,DELETE")
            .with(
                "Access-Control-Allow-Headers",
                "Origin,Content-Length,Content-Type,X-Requested-With,Accept,Authorization,Range,\
                 Mcp-Protocol-Version,Mcp-Session-Id,Last-Event-Id,Mcp-Method,Mcp-Name",
            )
            .with("Access-Control-Allow-Private-Network", "true")
            .with("Access-Control-Max-Age", "43200")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Без списка сервер открыт домашним сетям, а не всем. Сам разбор проверен в `ts-allow`.
    #[test]
    fn home_by_default() {
        let g = |l: &[&str]| Guard::new(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let ok = |g: &Guard, ip: &str| g.allowed(ip.parse().unwrap());
        let (home, own) = (g(&[]).unwrap(), g(&["8.8.8.0/24"]).unwrap());
        assert!(ok(&home, "192.168.1.5") && !ok(&home, "8.8.8.8") && ok(&own, "8.8.8.8") && !ok(&own, "192.168.1.5"));
        for bad in ["", "all", "home", "nas"] {
            assert!(g(&[bad]).is_err(), "{bad}");
        }
    }

    #[test]
    fn names() {
        for h in ["192.168.1.2:8090", "[::1]:8090", "[fe80::1]", "nas:8090", "nuc.local", "TS.LAN.:80", "localhost"] {
            assert!(local_name(h), "{h}");
        }
        for h in ["evil.com", "192.168.1.2.evil.com:8090", "a.local.evil.com", "[evil.com]"] {
            assert!(!local_name(h), "{h}");
        }
        let own = ["tv.example.com".to_string()];
        for (h, ok) in
            [("TV.example.com:8090", true), ("tv.example.com.", true), ("a.tv.example.com", false), ("tv.example.com.evil.com", false)]
        {
            assert_eq!(own_name(h, &own), ok, "{h}");
        }
        let wild = ["*.example.com".to_string()];
        for (h, ok) in [("tv.example.com:8091", true), ("example.com", false), ("a.tv.example.com", false), ("example.com.evil.com", false)]
        {
            assert_eq!(own_name(h, &wild), ok, "{h}");
        }
    }
}
