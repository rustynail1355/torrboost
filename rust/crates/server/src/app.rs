//! Адреса сервера.

pub use crate::Exit;
use crate::ask::Inside;
use crate::downloads::{self, Downloads};
use crate::gate::Gate;
use crate::guard::{Guard, cors, preflight};
use crate::home::Home;
use crate::library::{Card, Library};
use crate::{cache, check, guard, links, m3u, pages, sites, state, stranger, stream, update, upload, version, viewed, zeros};
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ts_conf::{Config, Values};
use ts_contract::{Engine, Hash};
use ts_http::{Handler, Request, Response};
use ts_module::{Context, Event, Home as _, Manager};
use ts_store::Viewed;

/// Больше ни одному приложению для JSON не нужно.
const JSON_MAX: usize = 1 << 20;
/// Кому доверяет модуль `msx`, пока в файле не сказано другое.
const MSX_PLAYER: &str = "msx.benzac.de";
const MSX_SITES: &str = "tsmsx.yourok.ru, msx.benzac.de";

pub struct App {
    pub lib: Arc<Library>,
    /// Сервер, каким его видят модули.
    core: Arc<Inside>,
    pub mods: Manager,
    pub downloads: Arc<Downloads>,
    pub conf: Arc<Config>,
    /// Отметки «просмотрено». Ведутся, только пока включён модуль `viewed`.
    pub viewed: Viewed,
    /// Папка настроек.
    pub dir: PathBuf,
    /// Порт, на котором сервер открыт сейчас.
    pub own_port: u16,
    pub(crate) home: Arc<Home>,
    exit: Sender<Exit>,
    /// Настройки меняем по одному, иначе качалка могла бы получить их не в том порядке.
    pub(crate) changing: Mutex<()>,
    /// Часть настроек качалки ждёт перезапуска.
    pub(crate) engine_waits: AtomicBool,
    /// Почему качалка не запущена, если дело не в ошибке файла: страница скажет об этом рядом с ошибками.
    pub(crate) no_engine: std::sync::OnceLock<&'static str>,
}

pub fn json(v: &impl Serialize) -> Response {
    match serde_json::to_vec(v) {
        Ok(b) => Response::json(200, b),
        Err(e) => error(500, &e.to_string()),
    }
}

pub fn error(code: u16, m: &str) -> Response {
    Response::json(code, serde_json::json!({ "error": m }).to_string())
}

/// Тело запроса. Go не различает большие и маленькие буквы в ключах, и приложения этим
/// пользуются (`Hash`, `Link`), поэтому здесь ключи приводятся к маленьким.
pub(crate) struct Fields(pub(crate) serde_json::Map<String, Value>);

impl Fields {
    /// `Content-Type` не проверяется нарочно: приложения шлют JSON как форму или как текст.
    pub(crate) fn read(r: &mut Request) -> Result<Fields, Response> {
        let b = r.body(JSON_MAX)?;
        let v: serde_json::Map<String, Value> = serde_json::from_slice(&b).map_err(|e| error(400, &e.to_string()))?;
        Ok(Fields(v.into_iter().map(|(k, v)| (k.to_lowercase(), v)).collect()))
    }

    pub(crate) fn text(&self, k: &str) -> Result<String, Response> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(String::new()),
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(error(400, &format!("{k} must be a string"))),
        }
    }

    fn card(&self) -> Result<Card, Response> {
        let t = |k| self.text(k);
        Ok(Card { title: t("title")?, poster: t("poster")?, category: t("category")?, data: t("data")?, timestamp: 0 })
    }

    pub(crate) fn flag(&self, k: &str) -> Result<bool, Response> {
        match self.0.get(k) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(error(400, &format!("{k} must be true or false"))),
        }
    }

    pub fn hash(&self) -> Result<Option<Hash>, Response> {
        match self.text("hash")?.as_str() {
            "" => Err(error(400, "hash is empty")),
            s => Ok(links::hash(s)),
        }
    }
}

impl App {
    pub fn new(engine: Option<Arc<dyn Engine>>, conf: Config, guard: Guard, dir: &Path, own_port: u16, exit: Sender<Exit>) -> Arc<App> {
        let conf = Arc::new(conf);
        let lib = Arc::new(Library::new(engine, conf.clone(), dir, own_port));
        let downloads = Downloads::new(lib.clone(), conf.clone(), &dir.join("downloads"));
        let home = Arc::new(Home::new(guard, Gate::new(&conf, dir), conf.clone(), own_port));
        let mods = Manager::new(ts_modules::ALL);
        let (viewed, notes) = Viewed::open(&dir.join("viewed.json"), conf.now().yes("server.read_only"));
        notes.iter().for_each(|n| crate::log!("{n}"));
        Arc::new_cyclic(|me| App {
            core: Arc::new(Inside { lib: lib.clone(), app: me.clone(), busy: Arc::default() }),
            lib,
            downloads,
            viewed,
            mods,
            conf,
            dir: dir.into(),
            own_port,
            home,
            exit,
            changing: Mutex::default(),
            engine_waits: AtomicBool::default(),
            no_engine: Default::default(),
        })
    }

    pub(crate) fn gate(&self) -> &Gate {
        &self.home.gate
    }

    /// Включает и выключает модули по настройкам. `was` — прежние: что не изменилось, не трогаем.
    /// Модуль, который не запустился, серверу не мешает.
    pub fn sync_modules(&self, was: Option<&Values>) {
        // Раньше модулей: пароль должен закрыть и то, что они сейчас откроют.
        if was.is_some() {
            self.gate().sync(was, &self.conf, &self.dir);
        }
        let now = self.conf.now();
        let https = || self.home.https().map(|h| h.mode);
        let secret = https();
        // «Всё через прокси» включили или выключили: модули узнают об этом при запуске.
        let direct = |v: &Values| v.engine().proxy.is_none_or(|p| p.mode != ts_contract::ProxyMode::All);
        for d in self.mods.defs() {
            let (on, set) = (now.module(d.id), module_set(&now, d.id));
            if was.is_some_and(|w| w.module(d.id) == on && (!on || direct(w) == direct(&now)) && (!on || module_set(w, d.id) == set))
                // Объявлению в сети нужен новый адрес: `https` в списке модулей раньше.
                && !(on && d.id == "discovery" && https() != secret)
                // Не включился из-за прежнего запроса, а тот закончился: настройки те же, но пора пробовать.
                && !(on && self.mods.freed(d.id))
            {
                continue;
            }
            let c = Context {
                dir: self.dir.clone(),
                core: self.core.clone(),
                home: self.home.clone(),
                set: set.into_iter().collect(),
                direct: direct(&now),
                on: Default::default(),
            };
            ts_sys::debug!("модуль {}: {}", d.id, if on { "включаю" } else { "выключен" });
            if let Err(e) = if on { self.mods.enable(d.id, c) } else { self.mods.disable(d.id) } {
                ts_sys::log!("модуль {}: {e}", d.id);
            }
        }
        if https() != secret {
            self.exit(Exit::Ports);
        }
    }

    /// Настройки, с которыми качалка ходит в сеть.
    pub(crate) fn engine_set(&self) -> ts_contract::Settings {
        crate::settings::engine(&self.conf.now(), self.own_port)
    }

    /// Качалка работает, и такой прокси ей годится.
    pub(crate) fn ready(&self) -> ts_contract::Result<()> {
        self.lib.engine()?;
        ts_engine::refusal(self.engine_set().proxy.as_ref()).map_or(Ok(()), |why| Err(ts_contract::Error::Unsupported(why)))
    }

    /// Раз в секунду записывает в базу раздачи, у которых появилось описание, и закрывает те, что
    /// никому не нужны. Пока идёт просмотр, не даёт компьютеру уснуть. Поток уходит вместе с сервером.
    pub fn watch_idle(self: &Arc<App>) -> std::io::Result<()> {
        let app = Arc::downgrade(self);
        let watch = move || {
            let mut awake = ts_sys::Awake::default();
            for second in 0u64.. {
                std::thread::sleep(Duration::from_secs(1));
                let Some(app) = app.upgrade() else { return };
                app.lib.save_ready();
                let playing = app.lib.playing(Instant::now());
                if awake.set(playing) {
                    let what = if playing {
                        "Идёт просмотр, компьютер не уснёт"
                    } else {
                        "Просмотра нет, компьютеру снова можно спать"
                    };
                    crate::log!("{what}; читателей: {}", app.lib.viewers());
                }
                if ts_modules::HAS_VIEWED && second % 3600 == 0 {
                    match app.viewed.sweep(app.conf.now().num("server.viewed_days") as u64) {
                        Ok(0) => {}
                        Ok(n) => crate::log!("отметок «просмотрено» стёрто по сроку: {n}"),
                        Err(e) => crate::log!("ОШИБКА: отметки «просмотрено» не записаны: {e}"),
                    }
                }
                for h in app.lib.close_idle(Instant::now()) {
                    app.mods.emit(Event::TorrentClosed(h));
                }
            }
        };
        self.downloads.start()?;
        std::thread::Builder::new().name("idle".into()).stack_size(256 << 10).spawn(watch).map(drop)
    }

    /// Для потока, который не должен держать остановленный сервер.
    pub(crate) fn weak(&self) -> std::sync::Weak<App> {
        self.core.app.clone()
    }

    /// Открывать ли обычный порт.
    pub fn plain_open(&self) -> bool {
        self.home.https().is_none_or(|h| !h.mode.only)
    }

    /// HTTPS при запуске просили ключом или вместо обычного порта, а он не работает: молча отвечать без
    /// шифрования нельзя. `Some` — почему не работает.
    pub fn https_lost(&self) -> Option<String> {
        let now = self.conf.now();
        if !now.module("https") || self.mods.is_on("https") || !self.has("https") {
            return None;
        }
        let set = module_set(&now, "https");
        let asked = ["redirect", "only"].iter().any(|k| set.get(*k).is_some_and(|v| !matches!(v.as_str(), "" | "no")));
        let flag = self.conf.modules().iter().any(|m| m.id == "https" && m.source == "flag");
        (asked || flag).then(|| self.mods.error("https"))
    }

    /// Ждёт запросы модулей, которые те бросили при остановке. Недолго: включить модуль или сменить
    /// настройки такой запрос уже не может, а мёртвая раздача держала бы его минуту.
    pub fn finish_asked(&self, max: Duration) {
        let until = Instant::now() + max;
        while self.core.busy.load(std::sync::atomic::Ordering::Acquire) > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn exit(&self, how: Exit) {
        if how != Exit::Ports {
            ts_http::last_answer();
        }
        let _ = self.exit.send(how);
    }

    pub(crate) fn route(&self, r: &mut Request) -> Response {
        let path = r.path.clone();
        match (r.method.as_str(), path.as_str()) {
            ("GET" | "HEAD", "/echo") => Response::text(200, version::echo(self.conf.now().yes("server.as_torrserver"))),
            ("GET" | "HEAD", p) if p == "/stream" || p.starts_with("/stream/") => stream::stream(self, r),
            ("POST", "/settings") => self.settings(r).unwrap_or_else(|e| e),
            ("GET" | "POST", "/conf") => self.conf(r).unwrap_or_else(|e| e),
            ("POST", "/restart") => self.restart(r).unwrap_or_else(|e| e),
            ("GET" | "POST", "/modules") => self.modules(r).unwrap_or_else(|e| e),
            ("POST", "/password") => self.first_password(r).unwrap_or_else(|e| e),
            ("GET" | "HEAD", p) if ts_modules::is_manual(p) => ts_modules::manual(r).unwrap_or_else(nothing),
            ("GET", "/state") => state::state(self, r),
            ("POST", "/speed") => state::speed(self, r).unwrap_or_else(|e| e),
            ("GET" | "POST", "/update") => update::update(self, r).unwrap_or_else(|e| e),
            ("GET" | "POST", "/downloads") => downloads::handle(self, r).unwrap_or_else(|e| e),
            ("POST", "/check") => check::check(self, r).unwrap_or_else(|e| e),
            ("GET" | "HEAD", p) if p.starts_with("/play/") => stream::play(self, r),
            ("GET", p) if p == "/playlist" || p.starts_with("/playlist/") => m3u::one(self, r),
            ("GET", "/playlistall/all.m3u") => m3u::all(self, r),
            ("GET", p) if p.strip_prefix("/download/").is_some_and(|s| !s.is_empty() && !s.contains('/')) => {
                zeros::download(r, &p["/download/".len()..])
            }
            ("POST", "/torrent/upload") => upload::upload(self, r).unwrap_or_else(|e| e),
            ("POST", "/cache") => cache::cache(self, r).unwrap_or_else(|e| e),
            ("POST", "/viewed") if ts_modules::HAS_VIEWED && self.conf.now().module("viewed") => {
                viewed::viewed(self, r).unwrap_or_else(|e| e)
            }
            ("GET" | "POST", "/waf") if self.gate().sites().is_some() => sites::waf(self, r).unwrap_or_else(|e| e),
            // Адрес для плееров, когда страница открыта по HTTPS.
            ("GET", "/mediabase") => json(&serde_json::json!({ "base": crate::m3u::host(self, r) })).with("Cache-Control", "no-store"),
            ("GET", "/stat") => pages::stat(self, r).unwrap_or_else(|e| e),
            ("GET", "/magnets") => pages::magnets(self, r).unwrap_or_else(|e| e),
            ("GET" | "POST", "/storage/settings") => pages::storage(self, r).unwrap_or_else(|e| e),
            ("GET", "/tmdb/settings") => viewed::tmdb(self, r),
            ("POST", "/torrents") => self.torrents(r).unwrap_or_else(|e| e),
            // После черты TorrServer ждёт причину; с ней выключают и сервер «только для чтения».
            ("GET", p) if p == "/shutdown" || p.starts_with("/shutdown/") => match guard::danger(r) {
                Err(no) => no,
                Ok(()) if self.conf.now().yes("server.read_only") && p["/shutdown".len()..].trim_matches('/').is_empty() => {
                    error(403, "read-only mode")
                }
                // Приложения параметров не шлют, трекер из чужой раздачи — всегда.
                Ok(()) if !r.query.is_empty() => error(403, "forbidden"),
                Ok(()) => {
                    self.exit(Exit::Stop);
                    Response::new(200)
                }
            },
            // Сервер идёт по присланному адресу: чужой сайт прощупывал бы так домашнюю сеть.
            // Сам сертификат и так видит каждый, кто пришёл на порт HTTPS.
            (_, p) if p.starts_with("/ssl/") && p != "/ssl/cert" && guard::danger(r).is_err() => error(403, "forbidden for other sites"),
            // Ключ и число запросов в TMDB — владельца, а не чужого сайта.
            (_, "/tmdb/search") if guard::danger(r).is_err() => error(403, "forbidden for other sites"),
            ("POST", "/torznab/test") if guard::danger(r).is_err() => error(403, "forbidden for other sites"),
            ("POST", "/gst/settings") if guard::danger(r).is_err() => error(403, "forbidden for other sites"),
            ("POST", "/gst/settings") if self.conf.now().yes("server.read_only") => error(403, "read-only mode"),
            (m, p) => {
                if let Err(no) = self.msx_closed(r) {
                    return no;
                }
                // Помощник удаляет раздачи и ходит по ссылкам, поэтому чужой странице закрыт весь адрес.
                if p == "/mcp" || p.starts_with("/mcp/") {
                    if !self.mods.is_on("mcp") {
                        return nothing(); // а не дальше: модуль мог включиться прямо сейчас
                    }
                    if let Err(no) = guard::danger(r) {
                        return no;
                    }
                }
                let search = m == "GET"
                    && ["/search", "/torznab/search"].iter().any(|s| p.strip_prefix(s).is_some_and(|t| t.is_empty() || t.starts_with('/')));
                self.mods.handle(r).unwrap_or_else(|| match search {
                    // Поиск выключен. На 404 дополнения Kodi падают вместо подсказки его включить.
                    true => Response::json(400, "[]"),
                    false => nothing(),
                })
            }
        }
    }

    /// Ручки `msx`, которыми чужой сайт выходил бы в сеть от имени сервера или читал диск. Исключение —
    /// сайты приложения из `[msx] sites`, и только пока модуль включён.
    fn msx_closed(&self, r: &Request) -> Result<(), Response> {
        let files = r.path == "/files" || r.path.starts_with("/files/");
        let acts = r.path == "/msx/proxy" || r.path == "/msx/start.json" && r.method == "POST";
        if !(files || acts) {
            return Ok(());
        }
        if !self.mods.is_on("msx") {
            return Err(nothing()); // а не дальше: модуль мог включиться прямо сейчас
        }
        let sites = self.msx_sites();
        if files { guard::private_but_sites(r, &sites) } else { guard::danger_but_sites(r, &sites) }
    }

    fn msx_sites(&self) -> Vec<String> {
        let set = self.conf.now().module_set("msx").remove("sites").filter(|s| !s.trim().is_empty());
        set.as_deref().unwrap_or(MSX_SITES).split(',').map(|s| s.trim().into()).filter(|s: &String| !s.is_empty()).collect()
    }

    /// Можно ли стереть раздачу. Сайту с меню Media Station X — только по `[msx] remove`. Плеер приложения
    /// туда не входит: он показывает и чужие меню, а кнопка «Удалить» работает со страницы меню.
    fn may_remove(&self, r: &Request) -> Result<(), Response> {
        let set = self.conf.now().module_set("msx").remove("remove");
        let menu: Vec<_> = self.msx_sites().into_iter().filter(|s| !s.eq_ignore_ascii_case(MSX_PLAYER)).collect();
        if self.mods.is_on("msx") && set.is_some_and(|v| ts_conf::yes_no(&v) == Ok(true)) && guard::danger_but_sites(r, &menu).is_ok() {
            return Ok(());
        }
        guard::danger_but_extension(r)
    }

    fn torrents(&self, r: &mut Request) -> Result<Response, Response> {
        let q = Fields::read(r)?;
        let failed = |e: ts_contract::Error| error(500, &e.to_string());
        Ok(match q.text("action")?.as_str() {
            "list" => json(&self.lib.list().into_iter().map(|s| s.seen_by(r)).collect::<Vec<_>>()),
            "add" => {
                let link = q.text("link")?.replace("&amp;", "&");
                if link.is_empty() {
                    return Err(error(400, "link is empty"));
                }
                let save = q.flag("save_to_db")?;
                let asked = q.card()?;
                self.ready().map_err(failed)?;
                let (src, card) = links::read(&link, self.own_port, false, Some(&self.engine_set()))?;
                let mut card = asked.or(card);
                if card.title.is_empty() && src.info.is_empty() {
                    card.title = links::title(&src.name);
                }
                // `add` чужим сайтам открыт, а менять записанное им нельзя, как и через `set`.
                if self.lib.stored(src.hash) && guard::danger(r).is_err() {
                    card = Card::default();
                }
                json(&self.lib.add(src, card, save).map_err(|e| error(500, &format!("error adding torrent: {e}")))?.seen_by(r))
            }
            "get" => q.hash()?.and_then(|h| self.lib.status(h)).map_or(Response::new(404), |s| json(&s.seen_by(r))),
            "set" => {
                guard::danger(r)?; // переписывает названия и постеры; Lampa этого не делает
                if let Some(h) = q.hash()? {
                    self.lib.set(h, q.card()?).map_err(failed)?;
                }
                Response::new(200)
            }
            "wipe" => {
                guard::danger(r)?;
                let (closed, result) = self.lib.wipe();
                closed.into_iter().for_each(|h| self.mods.emit(Event::TorrentClosed(h)));
                result.map_err(failed)?;
                Response::new(200)
            }
            a @ ("rem" | "drop") => {
                if a == "rem" {
                    self.may_remove(r)?; // стирает раздачу и кэш; `drop` только закрывает
                }
                if let Some(h) = q.hash()? {
                    self.lib.close(h, a == "rem").map_err(failed)?;
                    if self.lib.get(h).is_none() {
                        self.mods.emit(Event::TorrentClosed(h));
                    }
                }
                Response::new(200)
            }
            a => return Err(error(400, &format!("unknown action: {a:?}"))),
        })
    }
}

fn nothing() -> Response {
    Response::text(404, "404 page not found").with("Content-Type", "text/plain")
}

/// С новыми строками включённый `https` перестал бы запускаться. Со страницы их не записываем: вместе с ним
/// мог бы пропасть и перевод с обычного порта. Неверное уже раньше остальным правкам не мешает.
pub(crate) fn https_wrong(was: &Values, new: &Values, port: u16) -> Option<String> {
    let wrong = |v: &Values| {
        let set = module_set(v, "https").into_iter().collect();
        v.module("https").then(|| ts_module::Mode::read(&set, port).err()).flatten()
    };
    wrong(new).filter(|_| wrong(was).is_none())
}

/// Строки раздела `[tmdb]` и те же поля у TorrServer.
pub(crate) const TMDB: [(&str, &str); 4] = [("key", "APIKey"), ("url", "APIURL"), ("images", "ImageURL"), ("images_ru", "ImageURLRu")];

/// Строки раздела модуля. Имя в сети, если его нет в файле, — то, которое задали в приложении.
pub(crate) fn module_set(v: &Values, id: &str) -> std::collections::BTreeMap<String, String> {
    let mut set = v.module_set(id);
    let friendly = v.old["FriendlyName"].as_str().unwrap_or_default();
    if matches!(id, "discovery" | "dlna") && !friendly.is_empty() && set.get("name").is_none_or(|n| n.is_empty()) {
        set.insert("name".into(), friendly.into());
    }
    if id == "https" {
        for k in ["redirect", "http_media", "only"] {
            if let Some(v) = set.get_mut(k)
                && let Ok(on) = ts_conf::yes_no(v.trim())
            {
                *v = if on { "yes" } else { "no" }.into();
            }
        }
        // Порт, который помнил TorrServer.
        let old = v.old["SslPort"].as_i64().filter(|p| *p > 0);
        if let Some(p) = old.filter(|_| set.get("port").is_none_or(|p| p.trim().is_empty())) {
            set.insert("port".into(), p.to_string());
        }
    }
    if id == "tmdb" {
        // То же, что приложения записали через `/settings`: своя строка файла важнее.
        for (k, field) in TMDB {
            let old = v.old["TMDBSettings"][field].as_str().unwrap_or_default();
            if !old.is_empty() && set.get(k).is_none_or(|v| v.trim().is_empty()) {
                set.insert(k.into(), old.into());
            }
        }
    }
    if id == "mcp" {
        // Помощнику говорят, можно ли менять раздачи и помнит ли сервер минуту.
        for (k, yes) in [("read_only", v.yes("server.read_only")), ("keep_position", v.old_yes("TrackTimecode"))] {
            set.insert(k.into(), if yes { "yes" } else { "no" }.into());
        }
    }
    if id == "telegram" && v.yes("server.read_only") {
        set.insert("read_only".into(), "yes".into()); // чтобы бот не обещал того, чего сервер не сделает
    }
    set
}

impl App {
    fn answer(&self, r: &mut Request) -> Response {
        if let Some(no) = self.home.outer(r) {
            return no;
        }
        if !r.secure
            && let Some(h) = self.home.https().filter(|h| h.mode.moves(r))
        {
            return preflight(r).unwrap_or_else(|| cors(r, h.mode.moved(r)));
        }
        let no = preflight(r).or_else(|| if self.gate().trusted(r) { None } else { stranger::refuse(self, r) });
        let resp = no.unwrap_or_else(|| self.route(r));
        cors(r, resp)
    }
}

impl Handler for App {
    fn admit(&self, ip: std::net::IpAddr) -> bool {
        self.home.admit(ip) && !self.gate().banned(ip)
    }

    fn handle(&self, r: &mut Request) -> Response {
        let note = crate::requests::Note::new(r);
        let lang = crate::say::lang(r);
        let resp = crate::say::translate(lang, self.answer(r));
        note.write(r, resp.code);
        resp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// Прокси вписали в файл на ходу, а пирам он не годится: качать мимо него перестаём сразу.
    #[test]
    fn proxy_written_on_the_go() {
        let dir = std::env::temp_dir().join(format!("ts-app-proxy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("torrserver.conf");
        let text = "[peers]\nupnp = no\ndht = no\n";
        std::fs::write(&file, text).unwrap();
        let conf = Config::open(&dir, &[]).unwrap().0;
        let engine = ts_engine::start(&crate::settings::engine(&conf.now(), 8090)).unwrap();
        let app = App::new(Some(engine), conf, Guard::new(&[]).unwrap(), &dir, 8090, std::sync::mpsc::channel().0);
        assert!(app.ready().is_ok());
        std::fs::write(&file, format!("{text}[network]\nproxy = https://127.0.0.1:1\nproxy_mode = full\n")).unwrap();
        // Файл перечитывается, когда его перестали править.
        let till = Instant::now() + Duration::from_secs(10);
        while app.ready().is_ok() && Instant::now() < till {
            std::thread::sleep(Duration::from_millis(200));
            app.poll_conf();
        }
        assert!(app.ready().is_err() && app.engine_waits.load(std::sync::atomic::Ordering::Relaxed));
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
        assert!(app.lib.engine().unwrap().add(ts_engine::link(magnet, None).unwrap()).is_err());
        assert!(app.all_problems().is_empty());
        // кэш больше самого диска — не ошибка, но сказать о ней надо
        let mut set = ts_contract::Settings { cache_dir: Some(std::env::temp_dir()), ..Default::default() };
        assert_eq!(crate::settings::over_disk(&set), None);
        set.cache_size = 1 << 60;
        assert!(crate::settings::over_disk(&set).unwrap().contains("весь диск"));
        set.cache_dir = None;
        assert_eq!(crate::settings::over_disk(&set), None);
        app.no_engine.set("ОШИБКА: адреса нет").unwrap();
        assert_eq!(app.all_problems(), ["адреса нет"]);
        drop(app);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Модуль не включился из-за ответа, который ещё отдавали: закончился ответ — включается сам, файл
    /// настроек трогать не нужно.
    #[test]
    fn busy_module_comes_back() {
        let s = Site::new("busy-module", "[modules]\napi_docs = yes\n", "");
        let app = &s.app;
        let on = || Context {
            dir: s.dir.clone(),
            core: app.core.clone(),
            home: app.home.clone(),
            set: Default::default(),
            direct: true,
            on: Default::default(),
        };
        app.mods.enable("api_docs", on()).unwrap();
        // Сжатый ответ — поток: пока он жив, жив и модуль.
        let gone = AtomicBool::new(false);
        let long = Request::inside("GET", "/swagger/index.css", vec![], &gone, |r| {
            r.headers.push(("Accept-Encoding".into(), "gzip".into()));
            app.mods.handle(r)
        });
        assert!(long.is_some() && app.mods.enable("api_docs", on()).is_err());
        let t = Instant::now();
        app.poll_conf();
        assert!(!app.mods.is_on("api_docs") && t.elapsed() < Duration::from_secs(3), "главный поток занятого не ждёт");
        drop(long);
        app.poll_conf();
        assert!(app.mods.is_on("api_docs"), "{}", app.mods.error("api_docs"));
    }

    #[test]
    fn service_pages() {
        let s = Site::new("pages", "[server]\nread_only = no\n", "");
        let src = links::read(&format!("magnet:?xt=urn:btih:{HASH}&dn=a"), 8090, false, None).ok().unwrap().0;
        s.app.lib.add(src, Card::default(), false).unwrap();
        let (code, text) = s.ask("GET", "/stat", "", "");
        assert!(code == 200 && text.contains(HASH) && text.contains("Torrents: 1"), "{text}");
        let (code, text) = s.ask("GET", "/magnets", "", "");
        assert!(code == 200 && text.ends_with("<div></div>"), "не записанной в базе там нет: {text}");
        let evil = "Origin: http://evil.example\r\n";
        assert_eq!((s.code("GET", "/stat", evil, ""), s.code("GET", "/magnets", evil, "")), (403, 403));
        assert!(s.ask("GET", "/storage/settings", "", "").1.contains(r#"{"settings":"json","viewed":"json","viewedCount":0}"#));
        let form = "Content-Type: application/x-www-form-urlencoded\r\n";
        for (h, b, code) in [
            ("", r#"{"settings":"json"}"#, 200),
            (form, "viewed=json&settings=", 200),
            ("", r#"{"viewed":"bbolt"}"#, 400),
            ("", r#"{"viewed":"x"}"#, 400),
            ("", "{}", 400),
            (form, "", 400),
            ("", r#"{"viewed":5}"#, 400),
            ("", "{", 400),
            (evil, r#"{"settings":"json"}"#, 403),
        ] {
            assert_eq!(s.code("POST", "/storage/settings", h, b), code, "{b}");
        }
        assert_eq!((s.code("GET", "/shutdown/why", evil, ""), s.code("GET", "/shutdown/why", "", "")), (403, 200));
        let s = Site::new("pages-ro", "[server]\nread_only = yes\n", "");
        assert_eq!((s.code("GET", "/shutdown", "", ""), s.code("GET", "/shutdown/", "", "")), (403, 403));
        assert_eq!((s.code("POST", "/storage/settings", "", "{}"), s.code("GET", "/shutdown/why", "", "")), (403, 200));
    }

    /// Ключ `--searchwa`: без пароля открыт поиск и больше ничего.
    #[test]
    fn search_without_password() {
        let on = "[modules]\npassword = yes\n[password]\nopen_search = yes\n";
        let s = Site::new("open-search", on, r#"{"a":"b"}"#);
        for p in ["/search?query=x", "/search/?query=x", "/torznab/search/?query=x"] {
            assert_eq!(s.code("GET", p, "", ""), 400, "{p}: модуль выключен, но пароль не спрошен");
            assert_eq!(s.code("POST", p, "", "{}"), 401, "{p}");
        }
        for p in ["/searches", "/torznab/test", "/torrents", "/stat", "/", "/torznab"] {
            assert_eq!(s.code("GET", p, "", ""), 401, "{p}");
        }
    }

    /// Сервер с этим файлом настроек; закрывается вместе со значением.
    struct Site {
        app: Arc<App>,
        s: Option<ts_http::Server>,
        dir: PathBuf,
    }

    impl Site {
        fn new(name: &str, conf: &str, accs: &str) -> Site {
            let dir = std::env::temp_dir().join(format!("ts-app-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("torrserver.conf"), format!("[peers]\nupnp = no\ndht = no\n{conf}")).unwrap();
            if !accs.is_empty() {
                std::fs::write(dir.join("accs.db"), accs).unwrap();
            }
            let conf = Config::open(&dir, &[]).unwrap().0;
            let engine = ts_engine::start(&crate::settings::engine(&conf.now(), 8090)).unwrap();
            let app = App::new(Some(engine), conf, Guard::new(&[]).unwrap(), &dir, 8090, std::sync::mpsc::channel().0);
            let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
            let s = Some(ts_http::Server::start(l, app.clone(), Default::default()).unwrap());
            Site { app, s, dir }
        }

        /// Код и весь ответ.
        fn ask(&self, method: &str, path: &str, extra: &str, body: &str) -> (u16, String) {
            let mut c = std::net::TcpStream::connect(self.s.as_ref().unwrap().addr()).unwrap();
            let len = body.len();
            write!(c, "{method} {path} HTTP/1.1\r\nHost: nas\r\n{extra}Connection: close\r\nContent-Length: {len}\r\n\r\n{body}").unwrap();
            let mut out = vec![];
            c.read_to_end(&mut out).unwrap();
            let out = String::from_utf8_lossy(&out).into_owned();
            (out[9..12].parse().unwrap(), out)
        }

        fn code(&self, method: &str, path: &str, extra: &str, body: &str) -> u16 {
            self.ask(method, path, extra, body).0
        }
    }

    impl Drop for Site {
        fn drop(&mut self) {
            self.s.take().unwrap().stop(Duration::from_secs(5));
            self.app.mods.stop_all();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const OTHER: &str = "abcdefabcdefabcdefabcdefabcdefabcdefabcd";

    #[test]
    fn password_closes_everything() {
        // «дом:секрет»
        let good = "Authorization: Basic 0LTQvtC8OtGB0LXQutGA0LXRgg==\r\n";
        let on = "[modules]\npassword = да\nwebdav = yes\nsearch_rutor = no\n";
        let s = Site::new("pass", on, r#"{"дом":"секрет"}"#);
        // Открытое без пароля перечислено здесь поимённо; любая другая ручка, и новая тоже, обязана ответить 401.
        let paths = [
            "/",
            "/lang",
            "/settings",
            "/conf",
            "/restart",
            "/modules",
            "/password",
            "/state",
            "/speed",
            "/check",
            "/update",
            "/downloads",
            "/playlistall/all.m3u",
            "/download/1",
            "/torrent/upload",
            "/cache",
            "/viewed",
            "/tmdb/settings",
            "/torrents",
            "/shutdown",
            "/shutdown/x",
            "/stat",
            "/magnets",
            "/storage/settings",
            "/waf",
            "/search",
            "/torznab/search",
            "/torznab/test",
            "/swagger",
            "/dav",
            "/dav/",
            "/msx",
            "/files",
            "/files/a",
            "/mcp",
            "/mediabase",
            "/ssl/status",
            "/ssl/cert",
            "/ssl/upload",
            "/ffp/status",
            "/gst/settings",
            "/subs/x/1",
            "/audio/x/1",
            "/нет/такого",
            "//torrents",
            "/Torrents",
            "/echo/",
            "/ECHO",
            "/echo/../torrents",
            "/stream/../torrents",
            "/streams",
            "/playlists",
            "/play",
            "/subs",
        ];
        for p in paths {
            for m in ["GET", "HEAD", "POST", "PUT", "DELETE", "OPTIONS", "PROPFIND", "get"] {
                let (code, text) = s.ask(m, p, "", "{");
                assert_eq!(code, 401, "{m} {p}: {text}");
                assert!(text.contains("WWW-Authenticate: Basic realm="), "{text}");
            }
        }
        for m in ["POST", "PUT", "OPTIONS"] {
            for p in ["/echo", "/stream", "/playlist", &format!("/play/{HASH}/1")] {
                assert_eq!(s.code(m, p, "", ""), 401, "{m} {p}");
            }
        }
        for h in ["Authorization: Basic 0LTQvtC8Og==\r\n", "Authorization: Bearer 0LTQvtC8OtGB0LXQutGA0LXRgg==\r\n", "Authorization: \r\n"]
        {
            assert_eq!(s.code("POST", "/torrents", h, r#"{"action":"list"}"#), 401, "{h}");
        }
        assert_eq!(s.code("GET", "/echo", "", ""), 200);
        // Инструкция открыта всем: забывшему пароль она нужнее всего, а о самом сервере в ней ничего нет.
        for p in ["/manual.md", "/manual.ru.md", "/llms.txt"] {
            assert_eq!((s.code("GET", p, "", ""), s.code("HEAD", p, "", ""), s.code("POST", p, "", "")), (200, 200, 401), "{p}");
        }
        assert_eq!(s.code("POST", "/torrents", good, r#"{"action":"list"}"#), 200);
        // пароль не снимает защиту от чужих сайтов: браузер приложил бы его к запросу сам
        let evil = format!("{good}Origin: http://evil.example\r\n");
        assert_eq!(s.code("POST", "/torrents", &evil, r#"{"action":"wipe"}"#), 403);
        // страница другого адреса узнаёт об отказе и может спросить пароль
        let (code, text) = s.ask("OPTIONS", "/torrents", "Origin: http://lampa.example\r\n", "");
        assert!(code == 204 && text.contains("Authorization"), "{text}");
        assert!(s.ask("POST", "/torrents", "Origin: http://lampa.example\r\n", "").1.contains("Access-Control-Allow-Origin: *"));

        // раздачи без пароля: новую не добавить, ту, что есть, — смотреть, но не менять
        let list = || s.ask("POST", "/torrents", good, r#"{"action":"list"}"#).1;
        for link in [HASH.to_string(), format!("magnet:?xt=urn:btih:{HASH}")] {
            for q in ["play", "m3u", "stat", "save", "preload", "pl%61y&s%61ve"] {
                assert_eq!(s.code("GET", &format!("/stream/f?link={link}&index=1&{q}"), "", ""), 401, "{link} {q}");
            }
        }
        for link in
            ["http://127.0.0.1:1/a", "HTTP://127.0.0.1:1/a", "http%253A%252F%252F127.0.0.1:1", "file:///etc/passwd", "127.0.0.1:1/a", "щ"]
        {
            assert_eq!(s.code("GET", &format!("/stream?link={link}&play&index=1"), "", ""), 400, "{link}");
        }
        assert_eq!((s.code("GET", "/stream?play", "", ""), s.code("GET", "/stream", "", "")), (400, 401));
        assert_eq!(s.code("GET", &format!("/play/{HASH}/1"), "", ""), 401);
        assert!(list().ends_with("[]"), "{}", list());

        let magnet = format!("magnet:?xt=urn:btih:{HASH}");
        let src = links::read(&magnet, 8090, false, None).ok().unwrap().0;
        s.app.lib.add(src, Card { title: "Своя".into(), ..Card::default() }, false).unwrap();
        let r = |q: &str| {
            let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
            let (app, seen) = (s.app.clone(), Arc::new(Mutex::new(None)));
            let out = seen.clone();
            let h = move |r: &mut Request| {
                let no = stranger::refuse(&app, r).map(|r| r.code);
                *out.lock().unwrap() = Some((no, r.query.clone()));
                Response::new(200)
            };
            let t = ts_http::Server::start(l, Arc::new(h), Default::default()).unwrap();
            let mut c = std::net::TcpStream::connect(t.addr()).unwrap();
            write!(c, "GET {q} HTTP/1.0\r\n\r\n").unwrap();
            c.read_to_end(&mut vec![]).unwrap();
            t.stop(Duration::from_secs(5));
            seen.lock().unwrap().take().unwrap()
        };
        let (no, q) = r(&format!("/stream/f?link={magnet}%26tr=http://127.0.0.1:1/&s%61ve&title=X&index=2&play&stat=1&link=http://a/"));
        assert_eq!((no, q.as_str()), (None, &*format!("link={HASH}&index=2&play")));
        assert_eq!(r(&format!("/stream?link={HASH}&stat")).0, Some(401));
        assert_eq!(r(&format!("/stream?link={HASH}&save")).0, Some(401));
        for (p, open) in [("play", true), ("subs", true), ("cache", false), ("ffp", false), ("gst", true)] {
            assert_eq!(r(&format!("/{p}/{HASH}/1")).0.is_none(), open, "{p}");
            assert!(r(&format!("/{p}/{OTHER}/1")).0.is_some(), "{p}");
        }
        assert_eq!(r(&format!("/playlist?hash={HASH}")).0, None);
        for (p, open) in [
            (format!("{HASH}.tv/seg/1.m4s"), true),
            (HASH.into(), false),
            ("settings/1".into(), false),
            (format!("remove?hash={HASH}"), false),
        ] {
            assert_eq!(r(&format!("/gst/{p}")).0.is_none(), open, "{p}");
        }

        // модулю пароль не нужен: он внутри сервера; снаружи те же адреса закрыты, это проверено выше
        let core = Inside { lib: s.app.lib.clone(), app: Arc::downgrade(&s.app), busy: Arc::default() };
        let inside = |p: &str, b: &str| ts_module::Core::ask(&core, "POST", p, b.as_bytes(), &mut || false);
        let a = inside("/torrents", r#"{"action":"list"}"#);
        assert!(a.code == 200 && String::from_utf8_lossy(&a.body).contains(HASH), "{a:?}");
        assert_eq!((inside("/modules", "{}").code, inside("/conf", "{}").code), (403, 403));

        // порт dlna пароля не спрашивает: телевизор его не введёт; остальные проверки те же. Фильм он
        // откроет по ссылке /play/<хеш>/<номер>, она проверена выше
        let home = s.app.home.clone();
        let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let dlna = move |r: &mut Request| home.check(r).unwrap_or_else(|| Response::new(200));
        let t = ts_http::Server::start(l, Arc::new(dlna), Default::default()).unwrap();
        let evil = "Host: evil.example\r\n";
        for (h, code) in [("Host: nas\r\n", "200"), (evil, "421"), ("Host: nas\r\nOrigin: http://lampa.land\r\n", "403")] {
            let mut c = std::net::TcpStream::connect(t.addr()).unwrap();
            write!(c, "POST /ctl HTTP/1.1\r\n{h}Connection: close\r\n\r\n").unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            assert_eq!(&out[9..12], code, "{h}");
        }
        t.stop(Duration::from_secs(5));
    }

    #[test]
    fn password_without_logins() {
        // непонятное слово — как без строки: пароль не задан, сервер открыт
        let s = Site::new("nologin-typo", "[modules]\npassword = что-то\n", "");
        assert_eq!(s.ask("GET", "/echo", "", "").0, 200);
        drop(s);

        let s = Site::new("nologin", "[modules]\npassword = yes\n", "");
        for h in ["", "Authorization: Basic YWRtaW46\r\n", "Authorization: Basic Og==\r\n", "Authorization: Basic \r\n"] {
            let (code, text) = s.ask("GET", "/", h, "");
            assert!(code == 401 && text.contains("логины не заданы"), "{h} {text}");
        }
        drop(s);

        // со страницы: сначала пароль, потом включение; оставить сервер без единого логина нельзя
        let s = Site::new("page", "", "");
        let js = "Content-Type: application/json\r\n";
        let set =
            |auth: &str, b: &str| s.ask("POST", "/modules", &format!("{js}{auth}"), &format!(r#"{{"action":"set","id":"password",{b}}}"#));
        assert_eq!(set("", r#""enabled":true"#).0, 400);
        let conf = r#"{"modules":[{"id":"password","enabled":true}]}"#;
        assert_eq!(s.code("POST", "/conf", js, conf), 400);
        assert_eq!(s.code("GET", "/modules", "", ""), 200);
        let (code, text) = set("", r#""enabled":true,"settings":{"password":"тайна"}"#);
        assert!(code == 200 && !text.contains("тайна"), "{text}");
        assert_eq!(s.code("GET", "/modules", "", ""), 401, "действует сразу");
        let good = "Authorization: Basic YWRtaW460YLQsNC50L3QsA==\r\n"; // «admin:тайна»
        let (code, text) = s.ask("GET", "/modules", good, "");
        assert!(code == 200 && !text.contains("тайна"), "{text}");
        for empty in ["null", r#""""#, r#"" ""#] {
            assert_eq!(set(good, &format!(r#""settings":{{"password":{empty}}}"#)).0, 400, "{empty}");
        }
        assert_eq!(set(good, r#""enabled":false"#).0, 200);
        for on in [r#""enabled":true,"settings":{"password":" "}"#, r#""enabled":true,"settings":{"password":null}"#] {
            assert_eq!(set("", on).0, 400, "{on}");
        }
        // стёрли пароль у выключенного и отменили выключение
        assert_eq!(set("", r#""settings":{"password":null}"#).0, 200);
        assert_eq!(s.code("POST", "/conf", js, r#"{"undo":true}"#), 400);
        assert_eq!(s.code("GET", "/modules", "", ""), 200);
    }

    /// Пути сертификата и занятый порт запросом не задать, какими бы буквами ни написали имя.
    #[test]
    fn cert_paths_any_case() {
        let s = Site::new("cert-case", "", "");
        let send = |s: &Site, new: &[(&str, serde_json::Value)]| {
            let mut sets = s.app.conf.old(true);
            new.iter().for_each(|(k, v)| sets[*k] = v.clone());
            s.code("POST", "/settings", "", &serde_json::json!({"action": "set", "sets": sets}).to_string())
        };
        assert_eq!(send(&s, &[("sslcert", "/x".into()), ("sslKEY", "/x".into()), ("friendlyname", "дом".into())]), 200);
        let old = s.app.conf.now().old.clone();
        assert_eq!((&old["SslCert"], &old["SslKey"], &old["FriendlyName"]), (&"".into(), &"".into(), &"дом".into()));
        drop(s);
        let s = Site::new("cert-port", "[modules]\nhttps = yes\n", "");
        assert_eq!((send(&s, &[("sslport", 8090.into())]), send(&s, &[("SslPort", 8090.into())])), (400, 400));
    }

    /// Предложение при первом входе: один раз, первый пароль одной записью, чужой его не перепишет.
    #[test]
    fn first_password() {
        let js = "Content-Type: application/json\r\n";
        let offers = |s: &Site, auth: &str| s.ask("GET", "/modules", auth, "").1.contains(r#""offer_password":true"#);
        let s = Site::new("first", "", "");
        let set = |b: &str| s.ask("POST", "/password", js, b);
        assert!(offers(&s, ""));
        let long = "я".repeat(129);
        for (u, p) in [
            ("", "п"),
            ("я", ""),
            (" ", "п"),
            ("я", " "),
            ("я ", "п"),
            ("я", " п"),
            ("a:b", "п"),
            ("я", "п\nп"),
            ("я", &long),
            (&long, "п"),
        ] {
            let (code, text) = set(&serde_json::json!({"user": u, "password": p}).to_string());
            assert!(code == 400 && offers(&s, "") && !text.contains(&long), "{u:?} {p:?} {text}");
        }
        for b in ["{}", "{", r#"{"user":"я"}"#, r#"{"user":1,"password":"п"}"#, r#"{"decline":"да"}"#] {
            assert_eq!(set(b).0, 400, "{b}");
        }
        let good = r#"{"user":"дом","password":"секрет"}"#;
        for (h, code) in
            [("Origin: http://evil.example\r\n", 403), ("Sec-Fetch-Site: cross-site\r\n", 403), ("Origin: null\r\n", 403), ("", 415)]
        {
            let kind = if code == 403 { js } else { "Content-Type: text/plain\r\n" };
            for b in [good, r#"{"decline":true}"#] {
                assert_eq!(s.code("POST", "/password", &format!("{kind}{h}"), b), code, "{h} {b}");
            }
        }
        assert!(offers(&s, ""), "отказы ничего не меняют");
        let (code, text) = set(good);
        assert!(code == 200 && !text.contains("секрет"), "{text}");
        let auth = "Authorization: Basic 0LTQvtC8OtGB0LXQutGA0LXRgg==\r\n";
        assert_eq!((s.code("GET", "/state", "", ""), s.code("GET", "/state", auth, "")), (401, 200), "действует сразу");
        assert!(!offers(&s, auth));
        // второй клиент: без пароля не войдёт, а с паролем через это окно не сменит
        let other = r#"{"user":"дом","password":"чужой"}"#;
        assert_eq!((set(other).0, s.code("POST", "/password", &format!("{js}{auth}"), other)), (401, 409));
        assert_eq!(s.code("GET", "/state", auth, ""), 200);
        let conf = std::fs::read_to_string(s.dir.join("torrserver.conf")).unwrap();
        assert!(conf.contains("password = yes") && conf.contains("user = дом") && !conf.contains("секрет"), "{conf}");
        assert!(Config::open(&s.dir, &[]).unwrap().0.now().module("password"), "и после перезапуска");
        // выключенный, но записанный тоже не переписать; предложения больше нет
        assert_eq!(s.code("POST", "/modules", &format!("{js}{auth}"), r#"{"action":"set","id":"password","enabled":false}"#), 200);
        assert!(set(other).0 == 409 && !offers(&s, ""));
        drop(s);

        // файл поправили руками, сервер этого ещё не заметил: вписанное не стираем
        let s = Site::new("hand", "", "");
        let path = s.dir.join("torrserver.conf");
        let hand = std::fs::read_to_string(&path).unwrap() + "[password]\npassword = п\n";
        std::fs::write(&path, &hand).unwrap();
        assert!(!offers(&s, "") && s.code("POST", "/password", js, good) == 409);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), hand);
        drop(s);

        // отказ запоминается на сервере, а включить потом можно
        let s = Site::new("later", "", "");
        assert_eq!(s.code("POST", "/password", js, r#"{"decline":true}"#), 200);
        assert!(!offers(&s, "") && Config::open(&s.dir, &[]).unwrap().0.section("PasswordDeclined").is_some());
        assert_eq!((s.code("GET", "/state", "", ""), s.code("POST", "/password", js, good)), (200, 200));
        assert_eq!(s.code("GET", "/state", "", ""), 401);
        drop(s);

        // где пароль уже настраивали, не предлагаем
        for (conf, accs, open) in [
            ("[modules]\npassword = no\n", "", true),
            ("[modules]\npassword = no\n[password]\npassword = п\n", "", true),
            ("", r#"{"дом":"секрет"}"#, true),
            ("[password]\nuser = дом\npassword = секрет\n", "", false),
        ] {
            let s = Site::new("asked", conf, accs);
            assert_eq!(s.code("GET", "/state", "", "") == 200, open, "{conf}");
            assert!(!offers(&s, auth), "{conf} {accs}");
        }
        let s = Site::new("readonly", "[server]\nread_only = yes\n", "");
        assert!(!offers(&s, "") && s.code("POST", "/password", js, good) == 403);
        drop(s);
        // файл закрыт от записи: пароль не остаётся записанным наполовину
        let s = Site::new("closed", "", "");
        let path = s.dir.join("torrserver.conf");
        let lock = |on: bool| {
            let mut p = std::fs::metadata(&path).unwrap().permissions();
            p.set_readonly(on);
            std::fs::set_permissions(&path, p).unwrap();
        };
        lock(true);
        let r = s.ask("POST", "/password", js, good);
        lock(false);
        assert!(r.0 == 409 && !r.1.contains("секрет") && s.code("GET", "/state", "", "") == 200 && offers(&s, ""), "{}", r.1);
    }

    #[test]
    fn forbidden_sites() {
        let s = Site::new("sites", "[sitefilter]\nsites = my.example\n", "");
        std::fs::write(s.dir.join("wip.txt"), "\u{feff}127.0.0.0/8\r\n# дом\r\n").unwrap();
        s.app.gate().reload_sites(&s.app.conf, &s.dir);
        assert!(s.dir.join("wip.txt.bak").exists() && !s.dir.join("wip.txt").exists());
        for h in [
            "Referer: https://a.bylampa.online/x\r\n",
            "Origin: http://my.example:81\r\n",
            "Origin: null\r\nReferer: http://lampa.land/\r\n",
            "Referer: http://127.0.0.1/\r\nX-Lampa-Origin: http://lampa.click/\r\n",
            "x-lampa-origin: https://a.my.example\r\n",
        ] {
            for (m, p) in [("GET", "/echo"), ("OPTIONS", "/torrents"), ("GET", "/stream"), ("GET", "/нет")] {
                let (code, text) = s.ask(m, p, h, "");
                assert!(code == 403 && text.ends_with("Banned") && !text.contains("Access-Control"), "{m} {p} {text}");
            }
        }
        assert_eq!(s.code("GET", "/echo", "Origin: http://other.example\r\n", ""), 200);
        assert_eq!(s.code("GET", "/echo", "X-Lampa-Origin: http://lampa.mx/\r\n", ""), 200);
        let lists = |w: &str, b: &str, r: &str| serde_json::json!({"whitelist": w, "blacklist": b, "referers": r}).to_string();
        let evil = "Origin: http://evil.example\r\n";
        assert_eq!((s.code("GET", "/waf", evil, ""), s.code("POST", "/waf", evil, &lists("", "", ""))), (403, 403));
        assert!(s.ask("GET", "/waf", "", "").1.contains("127.0.0.0/8"));
        let (code, text) = s.ask("POST", "/waf", "", &lists("", "8.8.8.8\n\nx", "evil.example"));
        assert!(code == 200 && text.contains(r#""warnings":[{"list":"blacklist","line":2,"code":"invalid_ip_range"}]"#), "{text}");
        assert_eq!(s.code("GET", "/echo", evil, ""), 403, "действует сразу");
        for b in ["{", r#"{"whitelist":""}"#, &lists("", "", "").replace("\"\"", "1")] {
            assert_eq!(s.code("POST", "/waf", "", b), 400, "{b}");
        }
        assert_eq!(Config::open(&s.dir, &[]).unwrap().0.section("waf").unwrap()["referers"][0], "evil.example");
        // выключенный модуль не отказывает никому, и ручки у него нет
        let off = r#"{"action":"set","id":"sitefilter","enabled":false}"#;
        assert_eq!(s.code("POST", "/modules", "Content-Type: application/json\r\n", off), 200);
        assert_eq!((s.code("GET", "/echo", evil, ""), s.code("GET", "/waf", "", "")), (200, 404));
        // свой адрес в чёрном списке: отказ, как у TorrServer
        let on = off.replace("false", "true");
        assert_eq!(s.code("POST", "/modules", "Content-Type: application/json\r\n", &on), 200);
        assert_eq!(s.code("POST", "/waf", "", &lists("", "127.0.0.0/8", "")), 200);
        assert_eq!(s.code("GET", "/echo", "", ""), 403);
    }

    /// Настоящий сервер с настоящими запросами: проверяет, что защита подключена, а не только написана.
    #[test]
    fn other_sites() {
        let dir = &std::env::temp_dir().join(format!("ts-app-{}", std::process::id()));
        std::fs::create_dir_all(dir).unwrap();
        let (tx, exit) = std::sync::mpsc::channel();
        let app = App::new(None, Config::open(dir, &[]).unwrap().0, Guard::new(&[]).unwrap(), dir, 8090, tx);
        let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let s = ts_http::Server::start(l, app.clone(), Default::default()).unwrap();
        let ask = |method: &str, path: &str, extra: &str, body: &str| -> u16 {
            let mut c = std::net::TcpStream::connect(s.addr()).unwrap();
            let host = if extra.contains("Host:") { "" } else { "Host: 192.168.1.5:8090\r\n" };
            write!(c, "{method} {path} HTTP/1.1\r\n{host}{extra}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                .unwrap();
            let mut out = String::new();
            c.read_to_string(&mut out).unwrap();
            out[9..12].parse().unwrap()
        };
        let (list, rem) = (r#"{"action":"list"}"#, r#"{"action":"rem","hash":"0123456789abcdef0123456789abcdef01234567"}"#);
        // подмена DNS: имя чужое, адрес наш
        for (m, p, b) in [("POST", "/torrents", list), ("GET", "/echo", ""), ("GET", "/", ""), ("GET", "/shutdown", "")] {
            assert_eq!(ask(m, p, "Host: evil.example\r\nOrigin: http://evil.example\r\n", b), 421, "{m} {p}");
        }
        for host in ["nas:8090", "nas.local", "[fd00::5]:8090", "localhost:8090"] {
            assert_eq!(ask("GET", "/echo", &format!("Host: {host}\r\n"), ""), 200, "{host}");
        }
        let (evil, own) = ("Origin: http://evil.example\r\n", "Origin: http://192.168.1.5:8090\r\n");
        // читать чужой странице можно, стирать нельзя; программам и своей странице можно всё
        assert_eq!(ask("POST", "/torrents", evil, list), 200);
        for (h, code) in [(evil, 403), ("Origin: null\r\n", 403), ("Referer: http://evil.example/a\r\n", 403), (own, 200), ("", 200)] {
            assert_eq!(ask("POST", "/torrents", h, rem), code, "rem {h}");
            assert_eq!(ask("POST", "/torrents", h, r#"{"action":"wipe"}"#), code, "wipe {h}");
            assert_eq!(ask("POST", "/torrents", h, &rem.replace("rem", "set")), code, "set {h}");
            assert_eq!(ask("POST", "/torrent/upload", h, ""), if code == 200 { 400 } else { code }, "upload {h}");
            assert_eq!(ask("GET", "/modules", h, ""), code, "modules {h}");
            for p in ["/modules", "/speed", "/check"] {
                assert_eq!(ask("POST", p, h, "{}"), if code == 200 { 415 } else { code }, "{p} {h}");
            }
        }
        // отметки: Lampa читает и ставит, стирает только своя страница и программы
        for (h, code) in [(evil, 403), (own, 200), ("", 200)] {
            for (a, want) in [("list", 200), ("set", 200), ("rem", code)] {
                let b = format!(r#"{{"action":"{a}","hash":"ab","file_index":1}}"#);
                assert_eq!(ask("POST", "/viewed", h, &b), want, "viewed {a} {h}");
            }
        }
        for b in [r#"{"action":"set"}"#, r#"{"action":"rem"}"#, r#"{"action":"set","hash":"ab","file_index":"1"}"#, "{"] {
            assert_eq!(ask("POST", "/viewed", "", b), 400, "{b}");
        }
        assert!(app.has("viewed"), "страница показывает отметки, только если модуль есть в списке");
        assert_eq!(ask("GET", "/tmdb/settings", evil, ""), 200);
        for (h, code) in [(evil, 403), ("User-Agent: Mozilla/5.0\r\n", 403), (own, 404), ("", 404)] {
            assert_eq!(ask("GET", "/tmdb/search?query=x", h, ""), code, "tmdb {h}"); // модуль выключен
        }
        // расширению — только то, что нужно TorrServer Adder; похожему на него сайту — ничего
        let wipe = r#"{"action":"wipe"}"#;
        for s in ["chrome-extension", "moz-extension", "safari-web-extension"] {
            let h = &format!("Origin: {s}://abc\r\n");
            assert_eq!((ask("POST", "/torrents", h, rem), ask("POST", "/torrent/upload", h, "")), (200, 400), "{h}");
            assert_eq!((ask("POST", "/torrents", h, wipe), ask("GET", "/shutdown", h, "")), (403, 403), "{h}");
            assert_eq!(ask("POST", "/torrents", &format!("Host: evil.example\r\n{h}"), rem), 421);
        }
        for o in ["https://chrome-extension.example.com", "x-extension://abc", "https://chrome-extension", "chrome-extension"] {
            let h = &format!("Origin: {o}\r\n");
            assert_eq!((ask("POST", "/torrents", h, rem), ask("POST", "/torrent/upload", h, "")), (403, 403), "{h}");
        }
        // msx: сайтам приложения открыты только ручки модуля и только пока он включён
        let (site, near) = ("Origin: http://tsmsx.yourok.ru\r\n", "Origin: http://tsmsx.yourok.ru.evil.example\r\n");
        let msx = [("GET", "/msx/proxy", 400), ("POST", "/msx/start.json", 400), ("GET", "/files", 200), ("GET", "/files/a", 404)];
        for (m, p, _) in msx {
            assert_eq!(ask(m, p, site, ""), 404, "модуль выключен: {p}");
        }
        let on = "Content-Type: application/json\r\n";
        assert_eq!(ask("POST", "/modules", on, r#"{"action":"set","id":"msx","enabled":true}"#), 200);
        let tv = "Referer: https://msx.benzac.de/interaction/play.html\r\n";
        for (m, p, code) in msx {
            for h in [site, tv, "Origin: https://TSMSX.yourok.ru:443\r\n", own, "User-Agent: python\r\n"] {
                assert_eq!(ask(m, p, h, ""), code, "{p} {h}");
            }
            let (named, glued) = ("Origin: http://evil-tsmsx.yourok.ru\r\n", "Origin: http://evil.example/tsmsx.yourok.ru\r\n");
            let hid = "Origin: null\r\nReferer: http://tsmsx.yourok.ru/\r\n";
            for h in [
                evil,
                near,
                named,
                glued,
                hid,
                "Origin: null\r\n",
                "Origin: ftp://tsmsx.yourok.ru\r\n",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: no-cors\r\n",
            ] {
                assert_eq!(ask(m, p, h, ""), 403, "{p} {h}");
            }
        }
        // адрес, набранный руками: файлы можно, в сеть нельзя
        assert_eq!(
            (ask("GET", "/files", "User-Agent: Mozilla/5.0\r\n", ""), ask("GET", "/msx/proxy", "User-Agent: Mozilla/5.0\r\n", "")),
            (200, 403)
        );
        for (m, p, b) in [("POST", "/torrents", rem), ("POST", "/torrents", wipe), ("GET", "/modules", ""), ("GET", "/shutdown", "")] {
            assert_eq!(ask(m, p, site, b), 403, "сайт приложения: {p} {b}");
        }
        // удаление из меню приложения: своей строкой, только им и только по одной
        let set = |line: &str| assert_eq!(ask("POST", "/modules", on, &format!(r#"{{"action":"set","id":"msx",{line}}}"#)), 200);
        set(r#""settings":{"remove":true}"#);
        for (h, b, code) in
            [(site, rem, 200), (site, wipe, 403), (evil, rem, 403), (near, rem, 403), (tv, rem, 403), ("Origin: null\r\n", rem, 403)]
        {
            assert_eq!(ask("POST", "/torrents", h, b), code, "remove: {h} {b}");
        }
        assert_eq!((ask("GET", "/modules", site, ""), ask("POST", "/torrents", site, &rem.replace("rem", "set"))), (403, 403));
        set(r#""enabled":false"#);
        assert_eq!(ask("POST", "/torrents", site, rem), 403, "модуль выключен");
        for h in [evil, "Referer: http://evil.example/\r\n", "User-Agent: Mozilla/5.0\r\n", "X-TorrServer-Own: 1\r\n"] {
            assert_eq!(ask("GET", "/shutdown", h, ""), 403, "shutdown {h}");
        }
        assert_eq!(ask("GET", "/shutdown?info_hash=1", "", ""), 403);
        assert!(exit.try_recv().is_err());
        assert_eq!(ask("GET", "/shutdown", "User-Agent: python\r\n", ""), 200);
        assert!(exit.try_recv().is_ok());
        assert!(s.stop(Duration::from_secs(5)));
        let _ = std::fs::remove_dir_all(dir);
    }
}
