//! Страницы для приложения Media Station X на телевизоре: `/msx`, `/files` и `/logo.png`. Ответы — как
//! у TorrServer. Меню приложение берёт с сайта tsmsx.yourok.ru, и этот сайт ходит сюда из браузера
//! телевизора. Кого пускать, решает сервер (`guard.rs`): сайты из `[msx] sites`.

mod files;
mod proxy;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use ts_client::{Ask, escape, send};
use ts_contract::{Hash, Phase, Torrent};
use ts_http::{Request, Response};
use ts_module::{Context, Core, Def, Home, Module, On};

pub const DEF: Def = Def { id: "msx", default: false, paths: &["/msx", "/files", "/logo.png"], events: false, start };

const SITE: &str = "https://tsmsx.yourok.ru";
const START: &str = "menu:request:interaction:{SERVER}@{PREFIX}tsmsx.yourok.ru/start.html";
const BODY: usize = 1 << 20;
/// Страница меню и ответ IMDb: это килобайты.
const PAGE: usize = 1 << 20;
static LOGO: &[u8] = include_bytes!("../logo.png");

struct Msx {
    core: Arc<dyn Core>,
    home: Arc<dyn Home>,
    /// Папка для `/files`; `None` — не показывать ничего.
    folder: Option<PathBuf>,
    /// Папка настроек: в ней ключи и пароли, через `/files` её не видно.
    dir: PathBuf,
    direct: bool,
    on: On,
    /// Что приложение откроет первым. До перезапуска модуля его меняет `POST /msx/start.json`.
    first: Mutex<String>,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let folder = c.set.get("folder").map(|v| v.trim()).filter(|v| !v.is_empty()).map(PathBuf::from);
    if folder.as_ref().is_some_and(|f| !f.is_absolute()) {
        return Err("folder: нужен полный путь".into());
    }
    Ok(Box::new(Msx { core: c.core, home: c.home, folder, dir: c.dir, direct: c.direct, on: c.on, first: Mutex::new(START.into()) }))
}

fn missing() -> Response {
    Response::text(404, "404 page not found").with("Content-Type", "text/plain")
}

fn answer(code: u16, v: &impl Serialize) -> Response {
    serde_json::to_vec(v).map_or(Response::new(500), |b| Response::json(code, b))
}

/// Адрес сервера, как его видит телевизор: перед сервером может стоять прокси с https.
fn origin(r: &Request) -> String {
    format!("{}://{}", r.scheme(), r.header("Host").unwrap_or_default())
}

impl Module for Msx {
    fn handle(&self, r: &mut Request) -> Response {
        let path = r.path.clone();
        match (r.method.as_str(), path.as_str()) {
            ("GET", "/msx") => {
                let page = "<a href=\"/msx/\">Moved Permanently</a>.\n\n";
                Response::new(301).with("Location", "/msx/").with("Content-Type", "text/html; charset=utf-8").bytes(page.into())
            }
            // Страница чужая, а адрес наш: без `sandbox` браузер дал бы ей права своей страницы сервера.
            ("GET", "/msx/") => proxy::closed(self.small(r, SITE).map_or(Response::new(500), |(code, kind, b)| page(code, &kind, b))),
            ("GET", "/msx/start.json") => self.start_json(r),
            ("POST", "/msx/start.json") => match r.body(BODY).map(|b| serde_json::from_slice(&b)) {
                Ok(Ok(s)) => {
                    *self.first.lock().unwrap_or_else(PoisonError::into_inner) = s;
                    Response::new(200)
                }
                Ok(Err(_)) => Response::new(400),
                Err(e) => e.into(),
            },
            ("GET", "/msx/trn") => {
                let hash = r.param("hash").and_then(|h| h.parse().ok());
                answer(200, &hash.is_some_and(|h: Hash| self.core.stored(h)))
            }
            ("POST", "/msx/trn") => self.torrent(r),
            (_, "/msx/proxy") => proxy::proxy(self, r),
            ("GET", p) if p.strip_prefix("/msx/imdb/").is_some_and(|id| !id.is_empty() && !id.contains('/')) => {
                self.imdb(r, &p["/msx/imdb/".len()..])
            }
            ("GET" | "HEAD", "/logo.png") => Response::new(200).with("Content-Type", "image/png").bytes(LOGO.into()),
            ("GET", "/files") => answer(200, &self.folder.as_ref().map(|f| f.to_string_lossy()).unwrap_or_default()),
            // В TorrServer папку этой командой задаёт любой в домашней сети и так читает весь диск.
            ("POST", "/files") => Response::text(403, "папка задаётся в torrserver.conf: раздел [msx], строка folder\n"),
            ("GET" | "HEAD", p) if p.starts_with("/files/") => match &self.folder {
                Some(f) => files::file(r, f, &self.dir, &p["/files/".len()..]),
                None => Response::new(404),
            },
            _ => missing(),
        }
    }
}

fn page(code: u16, kind: &str, b: Vec<u8>) -> Response {
    Response::new(code).with("Content-Type", kind).bytes(b)
}

/// Строка о пирах раздачи и её цвет; у неоткрытой пусто.
fn state(t: Option<&Torrent>, stored: bool) -> (String, &'static str) {
    let Some(t) = t else { return Default::default() };
    let color = match t.phase {
        Phase::Closed if stored => return Default::default(),
        Phase::Closed => "msx-red",
        Phase::Working if t.stats.preload_size == 0 => "msx-green",
        Phase::Working | Phase::GettingInfo => "msx-yellow",
    };
    let s = &t.stats;
    // Пир, который пришёл сам, в списке известных не числится: так же считает `/torrents`.
    let all = s.peers_known.max(s.peers_active);
    (format!("{{ico:north}} {} / {all} {{ico:south}} {}", s.peers_active, s.seeders), color)
}

#[derive(Serialize)]
struct Reply {
    status: u16,
    text: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
}

/// Код ответа и код внутри него в TorrServer бывают разными.
fn reply(code: u16, status: u16, message: Option<String>, data: Option<Value>) -> Response {
    let text = if status == 200 { "OK" } else { "Bad Request" };
    answer(code, &std::collections::BTreeMap::from([("response", Reply { status, text, message, data })]))
}

impl Msx {
    fn start_json(&self, r: &Request) -> Response {
        let first = self.first.lock().unwrap_or_else(PoisonError::into_inner).clone();
        answer(
            200,
            &json!({
                "name": "TorrServer", "version": self.home.version(), "parameter": first,
                "launcher": { "type": "start", "image": origin(r) + "/logo.png" },
            }),
        )
    }

    fn look(&self, hash: &str) -> (String, &'static str) {
        let Ok(hash) = hash.parse::<Hash>() else { return Default::default() };
        state(self.core.list().iter().find(|t| t.hash == hash), self.core.stored(hash))
    }

    /// Строка состояния: с `?hash=` — для плеера, с `data` вида `update:…:<хеш>` — для списка файлов.
    fn torrent(&self, r: &mut Request) -> Response {
        if let Some(hash) = r.param("hash").filter(|h| !h.is_empty()) {
            let (text, color) = self.look(&hash);
            let color = if color.is_empty() { String::new() } else { format!("{{col:{color}}}") };
            return reply(200, 200, None, Some(json!({ "action": format!("player:label:position:{{VALUE}}{{tb}}{{tb}}{color}{text}") })));
        }
        #[derive(Deserialize)]
        struct Asked {
            #[serde(alias = "Data")]
            data: Option<String>,
        }
        let body = match r.body(BODY) {
            Ok(b) => b,
            Err(e) => return e.into(),
        };
        let asked = match serde_json::from_slice::<Asked>(&body) {
            Ok(a) => a.data.unwrap_or_default(),
            Err(e) => return reply(400, 400, Some(e.to_string()), None),
        };
        if asked.is_empty() {
            return reply(200, 400, Some("data is not set".into()), None);
        }
        let (text, color) = self.look(asked.rsplit(':').next().unwrap_or_default());
        let mut data = json!({ "stamp": text, "stampColor": color });
        if !color.is_empty() {
            // Приложение спросит снова через три секунды.
            let again = json!({ "action": format!("execute:{}{}", origin(r), r.path), "data": asked });
            data["live"] = json!({ "type": "airtime", "duration": 3000, "over": again });
        }
        reply(200, 200, None, Some(json!({ "action": asked, "data": data })))
    }

    /// Небольшой ответ чужого сайта целиком: код, тип и тело. `None` — не вышло, причина в журнале.
    fn small(&self, r: &mut Request, url: &str) -> Option<(u16, String, Vec<u8>)> {
        let ask = Ask { home_only: !self.direct, web_only: true, ..Ask::get(url) };
        let got = send(&ask, Box::new(|| !self.on.is_on(DEF.id) || r.gone())).and_then(|a| {
            let kind = a.header("Content-Type").unwrap_or_default().to_string();
            Ok((a.code, kind, a.bytes(PAGE)?))
        });
        got.map_err(|e| ts_sys::log!("msx: {e}")).ok()
    }

    /// Постер по номеру IMDb: перенаправление на картинку, с `.json` — ответ IMDb как есть.
    fn imdb(&self, r: &mut Request, id: &str) -> Response {
        let (bare, as_is) = id.strip_suffix(".json").map_or((id, false), |b| (b, true));
        let url = format!("https://v2.sg.media-imdb.com/suggestion/h/{}.json", escape(bare));
        let Some((code, kind, b)) = self.small(r, &url) else { return Response::new(500) };
        if as_is || code != 200 {
            return proxy::closed(page(code, &kind, b));
        }
        let Ok(v) = serde_json::from_slice::<Value>(&b) else { return Response::new(500) };
        match v["d"][0]["i"]["imageUrl"].as_str() {
            Some(u) if u.starts_with("https://") => Response::new(301).with("Location", u),
            _ => Response::new(404),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_contract::Stats;

    #[test]
    fn colors() {
        let t = |phase, preload_size| Torrent {
            hash: Hash([1; 20]),
            name: String::new(),
            phase,
            size: 0,
            piece_len: 0,
            files: vec![].into(),
            trackers: vec![].into(),
            stats: Stats { peers_active: 3, peers_known: 2, seeders: 1, preload_size, ..Stats::default() },
        };
        let line = "{ico:north} 3 / 3 {ico:south} 1";
        for (phase, preload, stored, want) in [
            (Phase::GettingInfo, 0, false, (line, "msx-yellow")),
            (Phase::Working, 5, true, (line, "msx-yellow")),
            (Phase::Working, 0, true, (line, "msx-green")),
            (Phase::Closed, 0, false, (line, "msx-red")),
            (Phase::Closed, 0, true, ("", "")),
        ] {
            let (text, color) = state(Some(&t(phase, preload)), stored);
            assert_eq!((&*text, color), want, "{phase:?}");
        }
        assert_eq!(state(None, false), (String::new(), ""));
    }
}
