//! Отдача фильма плееру.

use crate::app::App;
use crate::library::Card;
use crate::{links, m3u};
use std::io;
use std::time::Duration;
use ts_contract::{Error, Phase, Reader, Torrent};
use ts_http::{Chunk, Meta, Request, Response, Source, content, unescape};
use ts_module::Event;

pub const INFO_WAIT: Duration = Duration::from_secs(60);
const STEP: u64 = 1 << 20;
const PRELOAD_POLL: Duration = Duration::from_millis(100);

/// Читатель качалки как источник ответа.
struct Film {
    r: Box<dyn Reader>,
    at: u64,
}

impl Source for Film {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        // Раз в секунду отпускаем, чтобы сервер проверил, не ушёл ли плеер.
        let c = self.r.next(self.at, max.min(STEP) as usize, Duration::from_secs(1)).map_err(io::Error::other)?;
        Ok(match c {
            None => Chunk::Wait,
            Some(ts_contract::Chunk::File { file, at, len }) => {
                self.at += len as u64;
                Chunk::File { file, at, len }
            }
            Some(ts_contract::Chunk::Memory { data, at, len }) => {
                self.at += len as u64;
                Chunk::Memory { data, at, len }
            }
        })
    }
}

/// `/stream`: просмотр (`play`), состояние (`stat`), плейлист (`m3u`) или просто открыть раздачу.
pub fn stream(app: &App, r: &mut Request) -> Response {
    let bad = |m: &str| crate::app::error(400, m);
    // Приложения кодируют ссылку дважды; TorrServer раскодирует параметр ещё раз.
    let text = |k| unescape(&r.param(k).unwrap_or_default(), true);
    let link = text("link");
    if link.is_empty() {
        return bad("link should not be empty");
    }
    if let Err(e) = app.ready() {
        return crate::app::error(500, &e.to_string());
    }
    let (src, card) = match links::read(&link, app.own_port, true, Some(&app.engine_set())) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let hash = src.hash;
    if app.lib.find(hash).is_none() {
        let asked = Card { title: text("title"), poster: text("poster"), category: text("category"), ..Default::default() };
        if let Err(e) = app.lib.add(src, asked.or(card), false) {
            return crate::app::error(500, &format!("error adding torrent: {e}"));
        }
    }
    let Some(t) = app.lib.wait_info(hash, INFO_WAIT) else {
        return crate::app::error(500, "torrent connection timeout");
    };
    if r.param("save").is_some() {
        app.lib.save(hash);
    }
    let (play, index) = (r.param("play").is_some(), number(&t, r.param("index").as_deref()));
    if play && index.is_none() {
        return bad("\"index\" is empty or wrong");
    }
    if r.param("preload").is_some() {
        preload(app, r, &t, index);
    }
    if r.param("stat").is_some() {
        return app.lib.status(hash).map_or(Response::new(404), |s| crate::app::json(&s.seen_by(r)));
    }
    if r.param("m3u").is_some() {
        return m3u::torrent(app, r, &t, r.path.strip_prefix("/stream").unwrap_or(""));
    }
    match index.filter(|_| play) {
        Some(i) => film(app, r, &t, i),
        None => Response::new(200),
    }
}

/// Греет начало и конец файла и ждёт, пока они придут: приложения считают ответ сигналом «можно
/// смотреть». Неверный номер — первый файл, как у TorrServer. Клиент ушёл — не ждём, но греем дальше.
fn preload(app: &App, r: &mut Request, t: &Torrent, asked: Option<i64>) {
    let size = app.conf.now().preload();
    let file = asked.and_then(|n| usize::try_from(n).ok()).filter(|n| (1..=t.files.len()).contains(n)).unwrap_or(1);
    match app.lib.preload(t.hash, file, size) {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => return ts_sys::log!("предзагрузка {}: {e}", t.hash),
    }
    while app.lib.get(t.hash).is_some_and(|t| t.stats.preload_size > 0 && t.phase != Phase::Closed) && !r.gone() {
        std::thread::sleep(PRELOAD_POLL);
    }
}

/// `/play/{хеш}/{номер}`: только то, что уже добавлено, — открытое или из базы.
pub fn play(app: &App, r: &Request) -> Response {
    let Some((hash, index)) =
        r.path.strip_prefix("/play/").and_then(|p| p.split_once('/')).filter(|(h, i)| !h.is_empty() && !i.contains('/'))
    else {
        return Response::text(404, "404 page not found").with("Content-Type", "text/plain");
    };
    if index.is_empty() {
        return Response::new(404);
    }
    let Some(hash) = links::hash(hash).filter(|h| app.lib.find(*h).is_some()) else { return Response::new(500) };
    let Some(t) = app.lib.wait_info(hash, INFO_WAIT) else { return Response::new(500) };
    number(&t, Some(index)).map_or(Response::new(400), |i| film(app, r, &t, i))
}

/// Номер файла. Единственный файл открывается под любым номером, как у TorrServer.
fn number(t: &Torrent, asked: Option<&str>) -> Option<i64> {
    if t.files.len() == 1 { Some(1) } else { asked?.parse().ok().filter(|n| *n != -1) }
}

fn film(app: &App, r: &Request, t: &Torrent, asked: i64) -> Response {
    let hash = t.hash;
    let missing = || Response::text(404, format!("file with id {asked} not found\n")).with("X-Content-Type-Options", "nosniff");
    let index = usize::try_from(asked).unwrap_or(0);
    let Some(f) = index.checked_sub(1).and_then(|i| t.files.get(i)) else { return missing() };

    let max = app.conf.now().num("server.max_file");
    if max > 0. && f.len as f64 > max {
        let why = format!("file size exceeded max allowed {max:.0} bytes\n");
        return Response::text(403, why).with("X-Content-Type-Options", "nosniff");
    }

    let etag: String = format!("{hash}/{}", f.path).bytes().map(|b| format!("{b:02x}")).collect();
    let mut resp = Response::new(200)
        .with("Connection", "close")
        .with("Server", "TorrServer (Portable SDK for UPnP devices)") // так его узнаёт Kodi
        .with("transferMode.dlna.org", "Streaming")
        .with("Content-Type", ts_http::mime::of(&f.path));
    if ts_http::mime::of(&f.path) == ts_http::mime::OTHER {
        // Страница из раздачи не должна открыться в браузере от имени сервера.
        resp = resp.with("X-Content-Type-Options", "nosniff").with("Content-Security-Policy", "sandbox");
    }
    let idle = app.conf.now().num("server.idle_timeout") as u64;
    if idle > 0 {
        resp = resp.with("X-Stream-Timeout", idle.to_string());
    }
    if r.header("getContentFeatures.dlna.org").is_some_and(|v| !v.is_empty()) {
        resp = resp.with("contentFeatures.dlna.org", "DLNA.ORG_OP=11;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000");
    }
    let meta = Meta { len: f.len, etag: format!("\"{etag}\""), modified: app.lib.added(hash) };
    let open = |at| {
        let film = app.lib.reader(hash, index)?;
        ts_sys::debug!("раздача {hash}: открыт файл {index} с места {at} из {}", f.len);
        app.mods.emit(Event::FileOpened(hash, index));
        Ok(Box::new(Film { r: film, at }) as Box<dyn Source>)
    };
    let resp = match content(r, resp.patient(), &meta, open) {
        Ok(resp) => resp,
        Err(Error::NoFile) => return missing(),
        Err(e) => return Response::text(503, format!("{e}\n")),
    };
    // Как у TorrServer: отметку ставит любой запрос файла, и HEAD тоже. Кроме «Скачать» на нашей странице:
    // файл не смотрели, а от отметок зависит «Плейлист с последнего».
    if ts_modules::HAS_VIEWED
        && r.param("download").is_none()
        && app.conf.now().module("viewed")
        && let Err(e) = app.viewed.opened(&hash.to_string(), index as i64)
    {
        crate::log!("ОШИБКА: отметка «просмотрено» не записана: {e}");
    }
    resp
}
