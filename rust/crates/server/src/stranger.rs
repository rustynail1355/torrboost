//! Что можно без пароля, когда он включён. Плееры и телевизоры его не спрашивают, поэтому раздача,
//! которая уже есть на сервере, им открыта — как у TorrServer. Всё, чего здесь нет, закрыто.

use crate::app::{App, error};
use crate::{links, torrs};
use ts_contract::Hash;
use ts_http::{Request, Response, unescape};

/// `Some` — отказ, `None` — запрос можно выполнять. Может убрать из запроса лишнее.
pub fn refuse(app: &App, r: &mut Request) -> Option<Response> {
    let under = |dir: &str| r.path.strip_prefix(dir).and_then(|p| p.strip_prefix('/'));
    let known = |rest: Option<&str>| rest.and_then(|p| p.split('/').next()).and_then(links::hash).is_some_and(|h| has(app, h));
    // `/gst/<хеш>[.<зритель>]/…`; настройки и удаление так не начинаются.
    let viewer = |rest: Option<&str>| rest.and_then(|p| p.split_once('/')).is_some_and(|(id, _)| known(id.split('.').next()));
    // Ключ `--searchwa`: поиск открыт всем, кого пускает сервер.
    let search = || {
        let asked = app.conf.now().module_set("password").get("open_search").is_some_and(|v| ts_conf::yes_no(v) == Ok(true));
        asked && ["/search", "/torznab/search"].iter().any(|p| r.path == *p || under(p).is_some())
    };
    let open = match r.method.as_str() {
        "GET" | "HEAD" if r.path == "/stream" || under("/stream").is_some() => return stream(app, r),
        "GET" | "HEAD" => r.path == "/echo" || ts_modules::is_manual(&r.path) || known(under("/play")) || viewer(under("/gst")),
        _ => false,
    };
    // Плейлист и сам отвечает только о раздачах, которые есть.
    let open = open
        || r.method == "GET"
            && (search() || r.path == "/playlist" || under("/playlist").is_some() || known(under("/subs")) || known(under("/audio")));
    (!open).then(|| app.gate().ask())
}

fn has(app: &App, h: Hash) -> bool {
    app.lib.find(h).is_some()
}

/// `/stream` умеет всё: добавить, сохранить, сходить по адресу. Без пароля — только смотреть и получить
/// плейлист того, что уже есть. Ссылку заменяем хешем: её трекеры и адреса дальше не идут.
fn stream(app: &App, r: &mut Request) -> Option<Response> {
    // Раскодируем ровно так же, как `stream::stream`.
    let link = unescape(&r.param("link").unwrap_or_default(), true);
    let hash = if link.starts_with("magnet:") {
        ts_engine::link(&link, None).ok().map(|s| s.hash)
    } else if link.starts_with("torrs://") || link.len() > 45 && torrs::is_base62(&link) {
        torrs::unpack(&link).ok().map(|t| t.hash)
    } else {
        links::hash(&link)
    };
    if hash.is_none() && !link.is_empty() {
        return Some(error(400, "wrong link"));
    }
    if r.param("play").is_none() && r.param("m3u").is_none() {
        return Some(app.gate().ask());
    }
    let hash = hash?; // без ссылки ответит сам `/stream`
    if !has(app, hash) {
        return Some(app.gate().ask());
    }
    let extra = |p: &&str| {
        let key = unescape(p.split('=').next().unwrap_or(p), true);
        !["link", "save", "stat", "title", "poster", "category"].contains(&key.as_str())
    };
    let rest: Vec<&str> = r.query.split('&').filter(extra).collect();
    r.query = format!("link={hash}&{}", rest.join("&"));
    None
}
