//! Инструменты. Имена полей, ответы и слова отказов — как у TorrServer: помощники к ним привыкли.
//!
//! Отличия нарочно: описание раздачи ждём не дольше `WAIT`; в найденном остаются только magnet, потому что
//! в прочих ссылках Jackett и Prowlarr бывает их ключ; раздачи из базы ради поиска серии не открываются.

use crate::episode::{self, Show};
use crate::rpc::quoted;
use crate::{Mcp, names};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json as js};
use std::borrow::Cow;
use std::time::{Duration, Instant};
use ts_contract::{Hash, Phase, Torrent};
use ts_http::Request;
use ts_module::Card;

/// Клиенты протокола обычно сдаются через минуту: лучше успеть ответить «описания ещё нет».
const WAIT: Duration = Duration::from_secs(50);
const TICK: Duration = Duration::from_millis(500);
/// Сколько ждать запись в базу, когда описание уже есть: сервер пишет раз в секунду.
const SAVE: Duration = Duration::from_secs(3);
/// Больше файлов помощнику не перечисляем: сколько их всего, видно в `file_count`, а ссылку дадим на любой.
const FILES: usize = 5_000;
const FOUND: i64 = 25;
const FOUND_MAX: i64 = 50;

const BAD_HASH: &str = "invalid torrent hash";
const NO_TORRENT: &str = "torrent not found";

type Args = Map<String, Value>;
type Done = Result<Value, String>;

pub struct Tool {
    /// Описание целиком, каким его видит помощник.
    pub about: Value,
}

pub fn list() -> Result<Vec<Tool>, String> {
    let all: Vec<Value> = serde_json::from_str(include_str!("tools.json")).map_err(|e| e.to_string())?;
    Ok(all.into_iter().map(|about| Tool { about }).collect())
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.as_f64().is_some_and(|n| n.fract() == 0.) => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

impl Tool {
    pub fn name(&self) -> &str {
        self.about["name"].as_str().unwrap_or_default()
    }

    /// Сверяет поля с описанием инструмента: обязательные есть, лишних нет, каждое своего вида.
    pub fn check<'a>(&self, args: &'a Value) -> Result<Cow<'a, Args>, String> {
        let args = match args {
            Value::Null => Cow::Owned(Args::new()),
            Value::Object(o) => Cow::Borrowed(o),
            _ => return Err("validating \"arguments\": unmarshaling arguments: it is not an object".into()),
        };
        let bad = |why: String| Err(format!("validating \"arguments\": validating root: {why}"));
        let names = |l: Vec<&str>| l.into_iter().map(quoted).collect::<Vec<_>>().join(" ");
        let input = &self.about["inputSchema"];
        for (k, v) in args.iter() {
            let want = match &input["properties"][k]["type"] {
                Value::String(s) => vec![s.as_str()],
                Value::Array(l) => l.iter().filter_map(Value::as_str).collect(),
                _ => continue, // лишнее поле, о нём ниже
            };
            let is = kind(v);
            if !want.contains(&is) && !(is == "integer" && want.contains(&"number")) {
                let v = v.as_str().map_or_else(|| v.to_string(), |s| s.chars().take(100).collect());
                let one = if want.len() > 1 { "one of " } else { "" };
                return bad(format!("validating /properties/{k}: type: {v} has type \"{is}\", want {one}\"{}\"", want.join(", ")));
            }
        }
        let extra: Vec<_> = args.keys().map(String::as_str).filter(|k| input["properties"][*k].is_null()).collect();
        if !extra.is_empty() {
            return bad(format!("unexpected additional properties [{}]", names(extra)));
        }
        let need = input["required"].as_array().into_iter().flatten().filter_map(Value::as_str);
        let missing: Vec<_> = need.filter(|k| !args.contains_key(*k)).collect();
        if !missing.is_empty() {
            return bad(format!("required: missing properties: [{}]", names(missing)));
        }
        Ok(args)
    }
}

/// Строка; нет её или `null` — пустая.
fn string<'a>(a: &'a Args, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn number(a: &Args, k: &str) -> Option<i64> {
    let v = a.get(k)?;
    v.as_i64().or_else(|| v.as_f64().map(|n| n as i64))
}

fn small(s: &str) -> String {
    s.trim().to_lowercase()
}

fn hash(a: &Args) -> Result<Hash, String> {
    string(a, "hash").parse().map_err(|_| BAD_HASH.into())
}

/// Пустое в ответ не пишем, как и TorrServer.
fn put(o: &mut Value, k: &str, v: impl Into<Value>) {
    let v = v.into();
    if v != "" && v != 0 && v != 0. {
        o[k] = v;
    }
}

fn done(a: &Args, message: &str) -> Done {
    Ok(js!({ "ok": true, "hash": string(a, "hash"), "message": message }))
}

/// Отметка «просмотрено».
#[derive(Deserialize)]
struct Mark {
    hash: String,
    file_index: i64,
    #[serde(default)]
    timecode: Value,
}

/// То, что мы берём из ответа `/search` и `/torznab/search`. Поля `Link` здесь нет нарочно.
#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Hit {
    title: String,
    magnet: String,
    hash: String,
    size: String,
    seed: i64,
    peer: i64,
    tracker: String,
    categories: String,
    year: i64,
    #[serde(rename = "IMDBID")]
    imdb: String,
}

type Item = (Torrent, Card);

fn title((t, c): &Item) -> &str {
    if c.title.is_empty() { &t.name } else { &c.title }
}

fn summary(it: &Item, stored: bool) -> Value {
    let (t, c) = it;
    // У закрытой раздачи TorrServer имя и число файлов не показывает.
    let open = t.phase != Phase::Closed;
    let stat = match t.phase {
        Phase::GettingInfo => "Torrent getting info",
        Phase::Working if t.stats.preload_size > 0 => "Torrent preload",
        Phase::Working => "Torrent working",
        Phase::Closed if stored => "Torrent in db",
        Phase::Closed => "Torrent closed",
    };
    let mut o = js!({ "title": title(it), "hash": t.hash.to_string(), "stat": stat });
    put(&mut o, "name", if open { &*t.name } else { "" });
    put(&mut o, "category", &*c.category);
    put(&mut o, "poster", &*c.poster);
    put(&mut o, "size", t.size);
    put(&mut o, "loaded_size", t.stats.loaded);
    put(&mut o, "file_count", if open { t.files.len() } else { 0 });
    o
}

/// Просьба вместе с тем, кто её принёс.
struct Asked<'a, 'r, 'c> {
    m: &'a Mcp,
    r: &'r mut Request<'c>,
    /// Адрес сервера для ссылок.
    base: String,
}

pub fn call(m: &Mcp, r: &mut Request, name: &str, a: &Args) -> Done {
    let changes = matches!(name, "add_torrent" | "update_torrent" | "remove_torrent" | "mark_viewed" | "unmark_viewed");
    if changes && m.read_only {
        return Err("server is in read-only mode".into());
    }
    let mut q = Asked { base: ts_module::for_players(&*m.home, r).unwrap_or_else(|| names::server(r, m.home.port())), m, r };
    match name {
        "get_server_info" => q.info(),
        "list_torrents" => q.list(a),
        "get_torrent" => {
            let it = q.load(hash(a)?)?;
            q.whole(&it, true)
        }
        "add_torrent" => q.add(a),
        "update_torrent" => q.update(a),
        "remove_torrent" => q.close(a, "rem", "torrent removed"),
        "drop_torrent" => q.close(a, "drop", "torrent dropped from memory"),
        "get_play_url" => q.play(a),
        "get_playlist_url" => Ok(js!({ "playlist_url": names::playlist(&q.base, string(a, "hash"), string(a, "category")) })),
        "list_viewed" => q.viewed(a),
        "mark_viewed" => q.mark(a),
        "unmark_viewed" => q.unmark(a),
        "get_next_unwatched" => q.next(a),
        "search_torrents" => q.search(a),
        _ => Err(format!("unknown tool {}", quoted(name))), // описание есть, а работы нет: ловит тест
    }
}

impl Asked<'_, '_, '_> {
    /// Спрашивает сервер. Ошибка — словами сервера.
    fn ask(&mut self, method: &str, target: &str, body: &Value) -> Result<Vec<u8>, String> {
        #[derive(Deserialize)]
        struct Why {
            error: String,
        }
        let body = if body.is_null() { vec![] } else { body.to_string().into_bytes() };
        let a = self.m.core.ask(method, target, &body, &mut || self.m.needless(self.r));
        match a.code {
            200 => Ok(a.body),
            code => Err(serde_json::from_slice::<Why>(&a.body).map_or_else(|_| format!("the server answered {code}"), |w| w.error)),
        }
    }

    /// Ответ-список; `null` вместо него — пустой.
    fn rows<T: DeserializeOwned>(&mut self, method: &str, target: &str, body: &Value) -> Result<Vec<T>, String> {
        let b = self.ask(method, target, body)?;
        serde_json::from_slice::<Option<Vec<T>>>(&b).map(Option::unwrap_or_default).map_err(|_| "wrong answer of the server".into())
    }

    fn find(&self, h: Hash) -> Result<Item, String> {
        self.m.core.shelf().into_iter().find(|(t, _)| t.hash == h).ok_or_else(|| NO_TORRENT.into())
    }

    /// Ждёт список файлов. `false` — не дождались или ответ уже не нужен.
    fn wait(&mut self, h: Hash) -> bool {
        let until = Instant::now() + WAIT;
        loop {
            let from = Instant::now();
            if self.m.core.open(h, TICK).is_some_and(|t| !t.files.is_empty()) {
                return true;
            }
            // Раздачи уже нет или качалка стоит: `open` вернулся раньше срока.
            let early = from.elapsed() < TICK / 2;
            if early || Instant::now() > until || self.m.needless(self.r) {
                return false;
            }
        }
    }

    /// Открывает раздачу, как TorrServer: пока помощник отдаёт ссылку, пиры уже ищутся. Не открылась —
    /// остаётся то, что записано в базе.
    fn load(&mut self, h: Hash) -> Result<Item, String> {
        self.find(h)?;
        self.wait(h);
        self.find(h)
    }

    /// Раздача с файлами.
    fn whole(&mut self, it: &Item, files: bool) -> Done {
        let (t, _) = it;
        let h = t.hash.to_string();
        let mut o = summary(it, self.m.core.stored(t.hash));
        o["playlist_url"] = names::playlist(&self.base, &h, "").into();
        if !files || t.files.is_empty() {
            return Ok(o);
        }
        let marks = self.marks(&h)?;
        let file = |(f, id): (&ts_contract::FileInfo, i64)| {
            let mark = marks.iter().find(|m| m.file_index == id);
            let mut o = js!({ "id": id, "path": f.path, "mime": names::mime(&f.path), "viewed": mark.is_some() });
            put(&mut o, "length", f.len);
            put(&mut o, "play_url", names::play(&self.base, &h, &f.path, id));
            if let Some(m) = mark.filter(|m| !m.timecode.is_null()) {
                put(&mut o, "timecode", m.timecode.clone());
            }
            if let Some((season, episode)) = episode::parse(&f.path) {
                put(&mut o, "season", season);
                put(&mut o, "episode", episode);
                put(&mut o, "code", episode::code(season, episode));
            }
            o
        };
        o["files"] = t.files.iter().zip(1..).take(FILES).map(file).collect();
        Ok(o)
    }

    fn info(&self) -> Done {
        let on = |id| self.m.on.is_on(id);
        Ok(js!({
            "name": "torrserver", "version": self.m.home.version(), "mcp_endpoint": format!("{}/mcp", self.base), "base_url": self.base,
            "categories": ["movie", "tv", "music", "other"], "auth_required": on("password"), "read_only": self.m.read_only,
            "rutor_search": on("search_rutor"), "torznab_search": on("search_torznab"), "track_timecode": self.m.keep_position,
        }))
    }

    fn list(&self, a: &Args) -> Done {
        let (category, search) = (small(string(a, "category")), small(string(a, "search")));
        let fits = |it: &Item| {
            let own = small(&it.1.category);
            let kind = match &*category {
                "" | "all" => true,
                "uncategorized" => own.is_empty(),
                c => own == c,
            };
            kind && (title(it).to_lowercase().contains(&search) || it.0.name.to_lowercase().contains(&search))
        };
        let all = self.m.core.shelf();
        let l: Vec<Value> = all.iter().filter(|it| fits(it)).map(|it| summary(it, it.0.phase == Phase::Closed)).collect();
        Ok(js!({ "count": l.len(), "torrents": l }))
    }

    fn add(&mut self, a: &Args) -> Done {
        let mut link = string(a, "link").trim().to_string();
        if link.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("torrs://")) {
            link.replace_range(..8, "torrs://");
        }
        let save = a.get("save").and_then(Value::as_bool).unwrap_or(true);
        let t = |k| string(a, k);
        let asked = js!({ "action": "add", "link": link, "title": t("title"), "poster": t("poster"), "category": t("category"), "save_to_db": save });
        let b = self.ask("POST", "/torrents", &asked)?;
        let h =
            serde_json::from_slice::<Value>(&b).ok().and_then(|v| v["hash"].as_str()?.parse::<Hash>().ok()).ok_or("torrent not created")?;
        let got = self.wait(h);
        // «Записано» говорим, только когда это так: диск мог и отказать.
        let until = Instant::now() + SAVE;
        while got && save && !self.m.core.stored(h) && Instant::now() < until && !self.m.needless(self.r) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let it = self.find(h)?;
        let mut o = self.whole(&it, true)?;
        let saved = got && save && self.m.core.stored(h);
        o["saved"] = saved.into();
        o["message"] = match (got, save && !saved) {
            (false, _) => "added but metadata timed out; files may appear later via get_torrent",
            (true, true) => "torrent added, but it is not saved to the library yet",
            (true, false) => "torrent added",
        }
        .into();
        Ok(o)
    }

    fn update(&mut self, a: &Args) -> Done {
        let h = hash(a)?;
        let it = self.find(h)?;
        let new = |k: &str, old: &str| a.get(k).and_then(Value::as_str).unwrap_or(old).to_string();
        let (title, poster, category) = (new("title", title(&it)), new("poster", &it.1.poster), new("category", &it.1.category));
        let set = js!({ "action": "set", "hash": h.to_string(), "title": title, "poster": poster, "category": category });
        self.ask("POST", "/torrents", &set)?;
        let it = self.find(h)?;
        self.whole(&it, it.0.phase != Phase::Closed)
    }

    fn close(&mut self, a: &Args, action: &str, message: &str) -> Done {
        let h = hash(a)?;
        self.find(h)?;
        self.ask("POST", "/torrents", &js!({ "action": action, "hash": h.to_string() }))?;
        if action == "rem" {
            ts_sys::log!("mcp: раздача {h} удалена по просьбе {}", self.r.from.ip().to_canonical());
        }
        done(a, message)
    }

    fn play(&mut self, a: &Args) -> Done {
        let (h, n) = (hash(a)?, number(a, "file_index").unwrap_or(0));
        // Такого файла не бывает: описания раздачи не ждём.
        let it = if n < 1 { self.find(h)? } else { self.load(h)? };
        let file = usize::try_from(n).ok().and_then(|n| it.0.files.get(n.checked_sub(1)?));
        let f = file.ok_or_else(|| format!("file index {n} not found"))?;
        let h = it.0.hash.to_string();
        Ok(js!({
            "play_url": names::play(&self.base, &h, &f.path, n), "short_play_url": names::short_play(&self.base, &h, n),
            "file_path": f.path, "title": title(&it),
        }))
    }

    /// Отметки раздачи, пустой хеш — всех. Модуль `viewed` выключен — отметок нет.
    fn marks(&mut self, hash: &str) -> Result<Vec<Mark>, String> {
        if !self.m.on.is_on("viewed") {
            return Ok(vec![]);
        }
        self.rows("POST", "/viewed", &js!({ "action": "list", "hash": hash }))
    }

    fn viewed(&mut self, a: &Args) -> Done {
        let h = if string(a, "hash").is_empty() { String::new() } else { hash(a)?.to_string() };
        let row = |m: Mark| js!({ "hash": m.hash, "file_index": m.file_index, "timecode": m.timecode });
        let l: Vec<Value> = self.marks(&h)?.into_iter().map(row).collect();
        Ok(js!({ "count": l.len(), "viewed": l }))
    }

    /// Меняет отметки. Хеш — всегда маленькими буквами: иначе отметку никто бы не нашёл.
    fn remark(&mut self, a: &Args, mut set: Value, message: &str) -> Done {
        set["hash"] = hash(a)?.to_string().into();
        if !self.m.on.is_on("viewed") {
            return Err("viewed marks are disabled in settings".into());
        }
        self.ask("POST", "/viewed", &set)?;
        done(a, message)
    }

    fn mark(&mut self, a: &Args) -> Done {
        hash(a)?;
        let n = number(a, "file_index").unwrap_or(0);
        if n < 1 {
            return Err("file_index must be >= 1".into());
        }
        let time = a.get("timecode").cloned().unwrap_or(0.into());
        self.remark(a, js!({ "action": "set", "file_index": n, "timecode": time }), "marked viewed")
    }

    fn unmark(&mut self, a: &Args) -> Done {
        let n = number(a, "file_index").unwrap_or(-1);
        self.remark(a, js!({ "action": "rem", "file_index": n }), "viewed status cleared")
    }

    fn next(&mut self, a: &Args) -> Done {
        let one = string(a, "hash").trim();
        // Чужой хеш — не ошибка: просто ничего не подойдёт.
        let marks = if one.is_empty() || one.parse::<Hash>().is_ok() { self.marks(&one.to_lowercase())? } else { vec![] };
        let all = self.m.core.shelf();
        let show = |it| -> Show {
            let (t, c): &Item = it;
            let h = t.hash.to_string();
            let viewed = marks.iter().filter(|m| m.hash.eq_ignore_ascii_case(&h)).map(|m| m.file_index).collect();
            Show { title: title(it), category: &c.category, files: t.files.iter().map(|f| &*f.path).collect(), viewed, hash: h }
        };
        let shows: Vec<Show> = all.iter().map(show).collect();
        let category = Some(string(a, "category").trim()).filter(|c| !c.is_empty()).unwrap_or("tv");
        let found = episode::next(&shows, string(a, "query"), category, one);

        let mut o = js!({ "caught_up": found.next.is_none(), "matched_torrents": found.shows, "remaining_unwatched": found.left });
        if let Some(l) = &found.last {
            let (season, episode) = l.at.unwrap_or_default();
            o["last_watched"] = js!({ "parsed": l.at.is_some() });
            put(&mut o["last_watched"], "season", season);
            put(&mut o["last_watched"], "episode", episode);
            put(&mut o, "last_watched_title", l.show.title);
            put(&mut o, "last_watched_path", l.path);
        }
        // Всё просмотрено — показываем последнюю.
        if let Some(v) = found.next.as_ref().or(found.last.as_ref()) {
            let (season, episode) = v.at.unwrap_or_default();
            put(&mut o, "show_title", v.show.title);
            put(&mut o, "season", season);
            put(&mut o, "episode", episode);
            put(&mut o, "code", episode::code(season, episode));
            o["hash"] = (*v.show.hash).into();
            o["file_index"] = v.file.into();
            o["file_path"] = v.path.into();
            o["play_url"] = names::play(&self.base, &v.show.hash, v.path, v.file).into();
            o["short_play_url"] = names::short_play(&self.base, &v.show.hash, v.file).into();
            o["playlist_url"] = names::playlist(&self.base, &v.show.hash, "").into();
        }
        o["message"] = match (&found.next, &found.last) {
            _ if found.shows == 0 => "no matching torrents",
            (Some(v), _) if v.at.is_some_and(|(season, _)| season > 0) => "next unwatched episode",
            (Some(_), _) => "next unwatched video file",
            (None, Some(_)) => "all matching episodes are marked viewed",
            (None, None) => "no video files found in matching torrents",
        }
        .into();
        Ok(o)
    }

    fn search(&mut self, a: &Args) -> Done {
        let query = string(a, "query").trim();
        if query.is_empty() {
            return Err("query is required".into());
        }
        let on = |id| self.m.on.is_on(id);
        let (rutor, torznab) = (on("search_rutor"), on("search_torznab"));
        let nothing = |why: &str| Ok(js!({ "count": 0, "message": why, "results": [] }));
        let places = match &*small(string(a, "source")) {
            "rutor" if !rutor => return nothing("RuTor search is disabled"),
            "torznab" if !torznab => return nothing("Torznab search is disabled"),
            "" | "all" if !rutor && !torznab => return nothing("search is disabled in settings"),
            "rutor" => (true, false),
            "torznab" => (false, true),
            "" | "all" => (rutor, torznab),
            _ => return Err("source must be all, rutor, or torznab".into()),
        };
        let limit = match number(a, "limit").unwrap_or(0) {
            ..=0 => FOUND,
            n => n.min(FOUND_MAX),
        } as usize;
        // Приложения кодируют запрос дважды, и сервер дважды его раскодирует.
        let query = ts_client::escape(&ts_client::escape(query));
        let ask = |path: &str| self.rows("GET", &format!("{path}?query={query}&limit={limit}"), &Value::Null);
        let (hits, message) = gather(places, limit, ask)?;
        let l: Vec<Value> = hits.into_iter().map(shown).collect();
        let mut o = js!({ "count": l.len(), "results": l });
        put(&mut o, "message", message);
        Ok(o)
    }
}

/// Спрашивает RuTor и Torznab. Отказ одного найденного другим не отменяет, о нём говорит второе значение.
fn gather(
    (rutor, torznab): (bool, bool),
    limit: usize,
    mut ask: impl FnMut(&str) -> Result<Vec<Hit>, String>,
) -> Result<(Vec<Hit>, &'static str), String> {
    let (mut hits, mut trouble) = (vec![], None);
    if rutor {
        match ask("/search/") {
            Ok(l) => hits.extend(l),
            Err(e) => trouble = Some((e, "RuTor search failed, only Torznab results are shown")),
        }
    }
    // Jackett опрашивает трекеры до двух минут: не спрашиваем, если ответ уже полон.
    if torznab && hits.len() < limit {
        match ask("/torznab/search/") {
            Ok(l) => hits.extend(l),
            Err(e) => trouble = Some((e, "Torznab search failed, only RuTor results are shown")),
        }
    }
    hits.truncate(limit);
    match trouble {
        Some((e, _)) if hits.is_empty() => Err(e),
        t => Ok((hits, t.map_or("", |t| t.1))),
    }
}

fn shown(h: Hit) -> Value {
    let mut o = js!({ "title": h.title });
    // Prowlarr и здесь бывает пишет свой адрес с ключом.
    let magnet = h.magnet.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("magnet:"));
    put(&mut o, "magnet", if magnet { h.magnet } else { String::new() });
    put(&mut o, "hash", h.hash);
    put(&mut o, "size", h.size);
    put(&mut o, "seed", h.seed);
    put(&mut o, "peer", h.peer);
    put(&mut o, "tracker", h.tracker);
    put(&mut o, "categories", h.categories);
    put(&mut o, "year", h.year);
    put(&mut o, "imdb_id", h.imdb);
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields() {
        let all = list().unwrap();
        let check = |name: &str, v: Value| all.iter().find(|t| t.name() == name).unwrap().check(&v).map(|a| a.len());
        assert_eq!(check("list_torrents", Value::Null), Ok(0));
        assert_eq!(check("get_play_url", js!({ "hash": "a", "file_index": 1.0 })), Ok(2));
        assert_eq!(check("mark_viewed", js!({ "hash": "a", "file_index": 1, "timecode": 5 })), Ok(3));
        assert_eq!(check("add_torrent", js!({ "link": "a", "save": null })), Ok(2));
        let root = "validating \"arguments\": validating root: ";
        for (name, v, why) in [
            ("get_play_url", js!({}), "required: missing properties: [\"hash\" \"file_index\"]"),
            (
                "get_play_url",
                js!({ "hash": "a", "file_index": 1.5 }),
                "validating /properties/file_index: type: 1.5 has type \"number\", want \"integer\"",
            ),
            (
                "add_torrent",
                js!({ "link": "a", "save": "да" }),
                "validating /properties/save: type: да has type \"string\", want one of \"null, boolean\"",
            ),
            ("list_torrents", js!({ "x": 1 }), "unexpected additional properties [\"x\"]"),
        ] {
            assert_eq!(check(name, v), Err(format!("{root}{why}")), "{name}");
        }
        assert!(check("list_torrents", js!([])).is_err());
    }

    /// Отказ RuTor не отменяет Torznab, и наоборот; причину видно, когда не нашлось ничего.
    #[test]
    fn one_search_fails() {
        let run = |places, limit, rutor: Result<usize, &str>, torznab: Result<usize, &str>| {
            let mut asked = 0;
            let r = gather(places, limit, |path| {
                asked += 1;
                let r = if path == "/search/" { rutor } else { torznab };
                r.map(|n| (0..n).map(|_| Hit::default()).collect()).map_err(String::from)
            });
            (r.map(|(hits, message)| (hits.len(), message)), asked)
        };
        let both = (true, true);
        assert_eq!(run(both, 5, Err("a"), Ok(2)), (Ok((2, "RuTor search failed, only Torznab results are shown")), 2));
        assert_eq!(run(both, 5, Ok(2), Err("b")), (Ok((2, "Torznab search failed, only RuTor results are shown")), 2));
        assert_eq!(run(both, 5, Ok(2), Ok(9)), (Ok((5, "")), 2));
        assert_eq!(run(both, 5, Ok(5), Err("b")), (Ok((5, "")), 1), "ответ уже полон");
        assert_eq!(run(both, 5, Err("a"), Ok(0)), (Err("a".into()), 2));
        assert_eq!(run(both, 5, Ok(0), Err("b")), (Err("b".into()), 2));
        assert_eq!(run((true, false), 5, Err("a"), Ok(2)), (Err("a".into()), 1));
    }

    /// Ссылку с ключом Jackett или Prowlarr помощник не видит, где бы она ни лежала.
    #[test]
    fn keys_stay_home() {
        let v = js!({ "Title": "a", "Link": "http://jackett/dl?apikey=KEY", "Magnet": "http://prowlarr/dl?apikey=KEY", "Names": null, "Seed": 0 });
        let got = shown(serde_json::from_value(v).unwrap());
        assert_eq!(got, js!({ "title": "a" }));
        let v = js!({ "Title": "a", "Magnet": "MAGNET:?xt=1", "Year": 2024, "IMDBID": "tt1" });
        assert_eq!(
            shown(serde_json::from_value(v).unwrap()),
            js!({ "title": "a", "magnet": "MAGNET:?xt=1", "year": 2024, "imdb_id": "tt1" })
        );
    }
}
