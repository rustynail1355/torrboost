//! Настройки сервера: `/settings` и `/preset`. Ключи TMDB и Jackett в чат не попадают: ни в меню, ни в
//! выгрузку, ни в ответы. Того, что у нашего сервера ни на что не влияет (вид хранилища, SslCert,
//! ShowFSActiveTorr), в меню нет.

use crate::api::{Keys, key};
use crate::bot::{Done, Talk, mark};
use crate::text::{cut, escape, fill};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Сколько ждём ответа на вопрос.
const KEEP: Duration = Duration::from_secs(1800);
const QUESTIONS: usize = 64;
const SHOWN: usize = 50;

struct Question {
    user: i64,
    until: Instant,
    about: String,
}

/// Вопросы, на которые ещё не ответили: номер сообщения или метка кнопки → о чём спросили. Отвечает
/// тот, кого спросили, и один раз.
#[derive(Default)]
pub struct Questions(Mutex<BTreeMap<String, Question>>);

impl Questions {
    fn put(&self, id: String, user: i64, about: &str) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, q| q.until > Instant::now());
        if all.len() >= QUESTIONS
            && let Some(old) = all.iter().min_by_key(|(_, q)| q.until).map(|(id, _)| id.clone())
        {
            all.remove(&old);
        }
        all.insert(id, Question { user, until: Instant::now() + KEEP, about: about.into() });
    }

    pub fn take(&self, id: &str, user: i64) -> Option<String> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if all.get(id)?.user != user {
            return None;
        }
        all.remove(id).filter(|q| q.until > Instant::now()).map(|q| q.about)
    }
}

pub fn place(chat: i64, message: i64) -> String {
    format!("{chat}|{message}")
}

struct Switch {
    id: &'static str,
    name: &'static str,
    field: &'static str,
    /// Поле говорит «выключено».
    not: bool,
    page: &'static str,
}

const fn yes(page: &'static str, id: &'static str, name: &'static str, field: &'static str) -> Switch {
    Switch { id, name, field, not: false, page }
}

const fn no(page: &'static str, id: &'static str, name: &'static str, field: &'static str) -> Switch {
    Switch { id, name, field, not: true, page }
}

const SWITCHES: &[Switch] = &[
    yes("1a", "rutor", "RuTor", "EnableRutorSearch"),
    yes("1a", "torznab", "Torznab", "EnableTorznabSearch"),
    yes("1b", "dlna", "DLNA", "EnableDLNA"),
    yes("1b", "bonjour", "Bonjour", "EnableBonjour"),
    yes("1b", "ipv6", "IPv6", "EnableIPv6"),
    no("1b", "upload", "Upload", "DisableUpload"),
    no("1b", "dht", "DHT", "DisableDHT"),
    no("1b", "pex", "PEX", "DisablePEX"),
    no("1b", "tcp", "TCP", "DisableTCP"),
    no("1b", "utp", "UTP", "DisableUTP"),
    no("1b", "upnp", "UPNP", "DisableUPNP"),
    yes("1b", "encrypt", "Encrypt", "ForceEncrypt"),
    yes("1b", "debug", "Debug", "EnableDebug"),
    yes("1c", "cachedrop", "CacheDrop", "RemoveCacheOnDrop"),
    yes("1c", "responsive", "Responsive", "ResponsiveMode"),
    yes("1c", "usedisk", "UseDisk", "UseDisk"),
];

/// Числа, которые меняют кнопками: страница, имя, значок и что предлагаем.
const NUMBERS: &[(&str, &str, &str, &[i64])] = &[
    ("2a", "cache", "💾", &[64, 128, 256, 512]),
    ("2a", "preload", "📥", &[25, 50, 75, 95]),
    ("2a", "readahead", "📖", &[50, 75, 95, 100]),
    ("2b", "conn", "🔌", &[25, 50, 100]),
    ("2b", "timeout", "⏱", &[15, 30, 60, 120]),
    ("2b", "port", "🔌", &[0, 6881, 51413]),
    ("2c", "down", "⬇️", &[0, 1024, 5120, 10240]),
    ("2c", "up", "⬆️", &[0, 1024, 5120, 10240]),
    ("2c", "retr", "🔄", &[0, 1, 2, 3]),
];

/// Поле, во сколько раз оно больше того, что пишут люди, и что в нём можно.
fn number(id: &str) -> Option<(&'static str, i64, std::ops::RangeInclusive<i64>)> {
    const ANY: i64 = 1 << 30;
    Some(match id {
        "cache" => ("CacheSize", 1 << 20, 1..=ANY),
        "preload" => ("PreloadCache", 1, 0..=100),
        "readahead" => ("ReaderReadAHead", 1, 5..=100),
        "conn" | "connections" => ("ConnectionsLimit", 1, 1..=ANY),
        "timeout" => ("TorrentDisconnectTimeout", 1, 1..=ANY),
        "port" => ("PeersListenPort", 1, 0..=65535),
        "down" | "download" => ("DownloadRateLimit", 1, 0..=ANY),
        "up" | "upload" => ("UploadRateLimit", 1, 0..=ANY),
        "retr" | "retrackers" => ("RetrackersMode", 1, 0..=3),
        _ => return None,
    })
}

/// `false` — такой настройки нет или значение не годится.
fn put(sets: &mut Value, id: &str, value: &str) -> bool {
    if let Some((field, per, range)) = number(id) {
        let n = match (field, value) {
            ("PeersListenPort", "auto") | ("DownloadRateLimit" | "UploadRateLimit", "inf" | "∞") | ("RetrackersMode", "off") => Some(0),
            ("RetrackersMode", "add") => Some(1),
            ("RetrackersMode", "rem" | "remove") => Some(2),
            ("RetrackersMode", "repl" | "replace") => Some(3),
            (_, v) => v.parse().ok(),
        };
        let good = n.filter(|n| range.contains(n) && (field != "PeersListenPort" || !(1..1024).contains(n)));
        good.inspect(|n| sets[field] = (n * per).into()).is_some()
    } else if let Some(s) = SWITCHES.iter().find(|s| s.id == id && matches!(id, "responsive" | "cachedrop")) {
        let on = match value {
            "1" | "on" | "true" | "yes" | "да" => true,
            "0" | "off" | "false" | "no" | "нет" => false,
            _ => return false,
        };
        sets[s.field] = on.into();
        true
    } else {
        false
    }
}

/// Готовые наборы TorrServer. Порт из первого убран: в Docker он проброшен, и сервер остался бы без
/// входящих подключений.
fn preset(name: &str) -> Option<&'static str> {
    Some(match name {
        "performance" | "perf" | "производительность" => {
            "cache 512 preload 95 readahead 100 conn 100 timeout 60 down 0 up 0 retr 1 responsive on"
        }
        "storage" | "store" | "хранение" => "cache 64 preload 25 readahead 50 cachedrop on",
        "streaming" | "stream" | "стриминг" => "cache 256 preload 75 readahead 95 conn 50 responsive on",
        "low" | "minimal" | "минимум" => "cache 64 preload 25 readahead 50 conn 25 timeout 30",
        _ => return None,
    })
}

/// Все пары «имя значение». Одна негодная — не меняем ничего.
fn put_all(sets: &mut Value, pairs: &str) -> bool {
    let words: Vec<_> = pairs.split_whitespace().collect();
    !words.is_empty() && words.len().is_multiple_of(2) && words.chunks(2).all(|p| put(sets, p[0], p[1]))
}

fn read(t: &Talk) -> Result<Value, String> {
    // Записать назад обрывок значило бы стереть остальное.
    t.bot.post("/settings", json!({ "action": "get" })).and_then(|v| if v.is_object() { Ok(v) } else { Err("wrong answer".into()) })
}

/// Настройки, которые сейчас меняют; остальные ждут `write`.
struct Edit<'a> {
    sets: Value,
    _turn: MutexGuard<'a, ()>,
}

fn turn<'a>(t: &'a Talk) -> MutexGuard<'a, ()> {
    t.bot.changing.lock().unwrap_or_else(PoisonError::into_inner)
}

fn edit<'a>(t: &'a Talk) -> Result<Edit<'a>, String> {
    let _turn = turn(t);
    Ok(Edit { sets: read(t)?, _turn })
}

fn write(t: &Talk, e: Edit) -> Result<(), String> {
    t.bot.post("/settings", json!({ "action": "set", "sets": e.sets })).map(drop)
}

fn reset(t: &Talk) -> Result<(), String> {
    // Иначе правка, начатая до сброса, записала бы прежние настройки поверх обычных.
    let _turn = turn(t);
    t.bot.post("/settings", json!({ "action": "def" })).map(drop)
}

fn on(sets: &Value, s: &Switch) -> bool {
    (sets[s.field] == true) != s.not
}

fn icon(on: bool) -> &'static str {
    if on { "✅" } else { "❌" }
}

fn states(sets: &Value, ids: &[&str]) -> String {
    let one = |id: &&str| SWITCHES.iter().find(|s| s.id == *id).map(|s| format!("{} {}", s.name, icon(on(sets, s))));
    ids.iter().filter_map(one).collect::<Vec<_>>().join(" · ")
}

/// Действующее значение в тех единицах, в которых его пишут люди.
fn now(sets: &Value, id: &str) -> i64 {
    number(id).map_or(0, |(field, per, _)| sets[field].as_i64().unwrap_or(0) / per)
}

fn named(id: &str, n: i64) -> String {
    match (id, n) {
        ("port", 0) => "auto".into(),
        ("down" | "up", 0) => "∞".into(),
        ("down" | "up", n) if n % 1024 == 0 => format!("{}M", n / 1024),
        ("retr", 0..=3) => ["off", "add", "rem", "repl"][n as usize].into(),
        ("preload" | "readahead", n) => format!("{n}%"),
        ("timeout", n) => format!("{n}s"),
        _ => n.to_string(),
    }
}

/// Адрес без имени, пароля и параметров: там бывает ключ.
fn bare(host: &str) -> String {
    let host = host.split(['?', '#']).next().unwrap_or_default();
    let (scheme, rest) = host.split_once("://").unwrap_or(("http", host));
    let (at, path) = rest.split_once('/').map_or((rest, String::new()), |(a, p)| (a, format!("/{p}")));
    format!("{scheme}://{}{path}", at.rsplit('@').next().unwrap_or(at))
}

/// Настройки без ключей.
fn open(mut sets: Value) -> Value {
    if let Some(k) = sets.pointer_mut("/TMDBSettings/APIKey") {
        *k = "".into();
    }
    for s in sets["TorznabUrls"].as_array_mut().into_iter().flatten() {
        *s = json!({ "Host": bare(s["Host"].as_str().unwrap_or_default()), "Name": s["Name"], "Categories": s["Categories"], "CatType": s["CatType"] });
    }
    sets
}

fn view(t: &Talk, sets: &Value, page: &str) -> (String, Keys) {
    let n = |id| now(sets, id);
    let hidden = |v: &Value| if v.as_str().is_none_or(str::is_empty) { "—" } else { "***" };
    let text = |v: &Value, max| v.as_str().filter(|s| !s.is_empty()).map_or("—".into(), |s| escape(&cut(s, max)));
    let speed = |id| if n(id) == 0 { "∞".into() } else { n(id).to_string() };
    let modes = ["off", "add", "remove", "replace"];
    let retr = modes.get(n("retr") as usize).unwrap_or(&"?");
    let cache = |name: &str| format!("{name} {} MB · Preload {}% · ReadAhead {}%", n("cache"), n("preload"), n("readahead"));
    let conn = |name: &str| format!("{name} {} · Port {} · Timeout {}s", n("conn"), named("port", n("port")), n("timeout"));
    let mut s = format!("⚙️ <b>{}</b>", t.tr("settings_title"));
    let title = |s: &mut String, keys: &[&'static str]| {
        let names: Vec<_> = keys.iter().map(|k| t.tr(k)).collect();
        let _ = write!(s, " — {}", names.join(" · "));
    };
    let go = |icon: &str, name, page: &str| key(format!("{icon} {}", t.tr(name)), "fset", &format!("page|{page}"));
    let back = |to| vec![go("◀️", "settings_back", to)];
    let ask = |icon: &str, name, what: &str| key(format!("{icon} {}", t.tr(name)), "fset", &format!("ask|{what}"));
    let mut keys: Keys = vec![];
    match page {
        "1a" | "1b" | "1c" => {
            title(
                &mut s,
                &[["settings_section_search", "settings_section_network", "settings_section_other"]
                    [usize::from(page.as_bytes()[1] - b'a')]],
            );
            let here: Vec<_> = SWITCHES.iter().filter(|x| x.page == page).collect();
            let rows: Vec<_> = here.chunks(6).map(|r| states(sets, &r.iter().map(|x| x.id).collect::<Vec<_>>())).collect();
            let _ = write!(s, "\n\n{}", rows.join("\n"));
            keys.push(back("1"));
            let button = |x: &&Switch| key(format!("{} {}", x.name, icon(on(sets, x))), "fset", &format!("{}|{page}", x.id));
            keys.extend(here.chunks(4).map(|r| r.iter().map(button).collect()));
        }
        "2" => {
            title(&mut s, &["settings_page2"]);
            let (a, b, c) = (t.tr("settings_limits_cache"), t.tr("settings_limits_connections"), t.tr("settings_limits_speed"));
            let _ = writeln!(s, "\n\n💾 {}", cache(&format!("{a}:")));
            let _ = writeln!(s, "🔌 {}", conn(&format!("{b}:")));
            let _ = write!(s, "⬇️ {c}: Down {} · Up {} · Retr {retr}", speed("down"), speed("up"));
            keys.push(vec![
                go("💾", "settings_limits_cache", "2a"),
                go("🔌", "settings_limits_connections", "2b"),
                go("⬇️", "settings_limits_speed", "2c"),
            ]);
            keys.push(vec![go("◀️", "settings_back", "1"), go("✏️", "settings_nav_paths", "3"), go("💾", "settings_nav_storage", "4")]);
        }
        "2a" | "2b" | "2c" => {
            let (name, what) = match page {
                "2a" => ("settings_limits_cache", cache("Cache")),
                "2b" => ("settings_limits_connections", conn("Connections")),
                _ => ("settings_limits_speed", format!("Down {} · Up {} · Retrackers {retr}", speed("down"), speed("up"))),
            };
            title(&mut s, &["settings_page2", name]);
            let _ = write!(s, "\n\n{what}");
            keys.push(back("2"));
            for (_, id, icon, all) in NUMBERS.iter().filter(|x| x.0 == page) {
                let button = |(i, v): (usize, &i64)| {
                    let (icon, tick) = (if i == 0 { format!("{icon} ") } else { String::new() }, if n(id) == *v { " ✓" } else { "" });
                    key(format!("{icon}{}{tick}", named(id, *v)), "fset", &format!("{id}|{v}|{page}"))
                };
                keys.push(all.iter().enumerate().map(button).collect());
            }
        }
        "3" => {
            title(&mut s, &["settings_page3"]);
            let _ = writeln!(s, "\n\n📺 DLNA: {} · 💾 Path: {}", text(&sets["FriendlyName"], 25), text(&sets["TorrentsSavePath"], SHOWN));
            let count = sets["TorznabUrls"].as_array().map_or(0, Vec::len);
            let _ = write!(s, "🔑 TMDB: {} · Torznab: {count}", hidden(&sets["TMDBSettings"]["APIKey"]));
            keys.push(vec![go("◀️", "settings_back", "1"), go("📊", "settings_nav_cache", "2"), go("💾", "settings_nav_storage", "4")]);
            keys.push(vec![ask("✏️", "settings_set_friendlyname", "friendlyname")]);
            keys.push(vec![ask("✏️", "settings_set_path", "torrentssavepath")]);
            keys.push(vec![ask("🎬", "settings_set_tmdbkey", "tmdbkey")]);
            let clear = key(format!("🗑 {}", t.tr("settings_clear_torznab")), "fset", "torznab_clear");
            keys.push(vec![ask("🔍", "settings_torznab_test", "torznab_test"), ask("➕", "settings_add_torznab", "torznab_add"), clear]);
        }
        "4" => {
            title(&mut s, &["settings_page4"]);
            let tmdb = &sets["TMDBSettings"];
            let _ = write!(s, "\n\n🔑 TMDB: {} · 🖼 URL: {}", hidden(&tmdb["APIKey"]), text(&tmdb["ImageURL"], SHOWN));
            keys.push(vec![go("◀️", "settings_back", "1"), go("📊", "settings_nav_cache", "2"), go("✏️", "settings_nav_paths", "3")]);
            keys.push(vec![key(format!("🔄 {}", t.tr("settings_reset")), "fset", "reset_confirm")]);
        }
        _ => {
            let _ = writeln!(s, "\n\n🔍 {}: {}", t.tr("settings_section_search"), states(sets, &["rutor", "torznab"]));
            let net = states(sets, &["dlna", "bonjour", "ipv6", "dht", "pex", "tcp", "utp"]);
            let _ = writeln!(s, "📺 {}: {net}", t.tr("settings_section_network"));
            let _ = write!(s, "📦 {}: {}", t.tr("settings_section_other"), states(sets, &["cachedrop", "usedisk"]));
            keys.push(vec![
                go("🔍", "settings_section_search", "1a"),
                go("📺", "settings_section_network", "1b"),
                go("📦", "settings_section_other", "1c"),
            ]);
            let export = key(format!("📥 {}", t.tr("settings_export")), "fset", "export");
            keys.push(vec![
                export,
                go("📊", "settings_nav_cache", "2"),
                go("✏️", "settings_nav_paths", "3"),
                go("💾", "settings_nav_storage", "4"),
            ]);
        }
    }
    (s, keys)
}

pub fn command(t: &Talk) -> Done {
    match read(t) {
        Ok(sets) => {
            let (text, keys) = view(t, &sets, "1");
            t.send_keys(&text, keys).map(drop)
        }
        Err(e) => t.fail(&e),
    }
}

/// Меню на месте сообщения, под которым нажали; не вышло — новым сообщением.
fn show(t: &Talk, text: &str, keys: Keys) -> Done {
    match t.pressed_message() {
        Some(id) if t.edit(id, text, keys.clone()).is_ok() => Ok(()),
        _ => t.send_keys(text, keys).map(drop),
    }
}

pub fn button(t: &Talk, args: &[&str]) -> Done {
    let r = pressed(t, args);
    match r {
        Ok(note) => t.pop(note),
        Err(e) => t.pop(&cut(&fill(t.tr("settings_error"), &[&t.bot.api.plain(&e)]), 200)),
    }
    Ok(())
}

/// Что показать всплывающим ответом.
fn pressed(t: &Talk, args: &[&str]) -> Result<&'static str, String> {
    let sent = |r: Done| r.map_err(|e| e.text);
    let menu = |page: &str| {
        let (text, keys) = view(t, &read(t)?, page);
        sent(show(t, &text, keys))
    };
    let locked = t.bot.read_only;
    match args {
        ["page", page] => menu(page).map(|()| ""),
        ["export"] => {
            let body = serde_json::to_vec_pretty(&open(read(t)?)).map_err(|e| e.to_string())?;
            sent(t.document("torrserver_settings.json", &body, &format!("⚙️ {}", t.tr("settings_export_caption"))))?;
            Ok(t.tr("settings_exported"))
        }
        ["input_cancel"] => {
            // Вопрос другому человеку в той же группе не трогаем.
            let Some(id) = t.pressed_message() else { return Ok("") };
            if t.bot.asked_about.take(&place(t.chat(), id), t.user.id).is_none() {
                return Ok(t.tr("old_question"));
            }
            t.delete(id);
            Ok(t.tr("canceled"))
        }
        _ if locked => Ok(t.tr("settings_readonly")),
        ["ask", what] => {
            let Some(hint) = hint(what) else { return Ok(t.tr("callback_unknown")) };
            let cancel = key(format!("❌ {}", t.tr("canceled")), "fset", "input_cancel");
            let text = format!("✏️ {}\n\n{}", t.tr("settings_input_reply"), t.tr(hint));
            let id = t.send_keys(&text, vec![vec![cancel]]).map_err(|e| e.text)?;
            t.bot.asked_about.put(place(t.chat(), id), t.user.id, what);
            Ok("")
        }
        ["reset_confirm" | "torznab_clear"] => {
            let (page, act, why) = match args[0] {
                "reset_confirm" => ("4", "reset_def", "settings_reset_confirm"),
                _ => ("3", "torznab_clear", "settings_torznab_confirm"),
            };
            let (text, _) = view(t, &read(t)?, page);
            let id = mark();
            t.bot.asked_about.put(id.clone(), t.user.id, act);
            let keys = vec![vec![key(t.tr("btn_yes"), "fset", &format!("{act}|1|{id}")), key(t.tr("btn_no"), "fset", &format!("{act}|0"))]];
            sent(show(t, &format!("{text}\n\n⚠️ {}", t.tr(why)), keys)).map(|()| "")
        }
        ["reset_def", "1", id] if t.bot.asked_about.take(id, t.user.id).is_some() => {
            reset(t)?;
            menu("4").map(|()| t.tr("settings_reset_done"))
        }
        ["reset_def", ..] => menu("4").map(|()| t.tr("canceled")),
        ["torznab_clear", "1", id] if t.bot.asked_about.take(id, t.user.id).is_some() => {
            let mut e = edit(t)?;
            e.sets["TorznabUrls"] = json!([]);
            write(t, e)?;
            menu("3").map(|()| t.tr("settings_saved"))
        }
        ["torznab_clear", ..] => menu("3").map(|()| t.tr("canceled")),
        [id, value, rest @ ..] if number(id).is_some() => {
            let mut e = edit(t)?;
            if !put(&mut e.sets, id, value) {
                return Ok(t.tr("callback_unknown"));
            }
            write(t, e)?;
            menu(rest.first().copied().filter(|p| ["2a", "2b", "2c"].contains(p)).unwrap_or("2")).map(|()| t.tr("settings_saved"))
        }
        [id, rest @ ..] => {
            let Some(s) = SWITCHES.iter().find(|s| s.id == *id) else { return Ok(t.tr("callback_unknown")) };
            let mut e = edit(t)?;
            let sets = &mut e.sets;
            // Без папки сервер оставил бы кэш в памяти и ничего бы не сказал.
            if s.id == "usedisk" && !on(sets, s) && sets["TorrentsSavePath"].as_str().is_none_or(str::is_empty) {
                return Ok(t.tr("settings_disk_path"));
            }
            sets[s.field] = (on(sets, s) == s.not).into();
            write(t, e)?;
            menu(rest.first().copied().filter(|p| *p == s.page).unwrap_or("1")).map(|()| t.tr("settings_saved"))
        }
        [] => Ok(t.tr("callback_unknown")),
    }
}

fn hint(what: &str) -> Option<&'static str> {
    Some(match what {
        "friendlyname" => "settings_hint_friendlyname",
        "torrentssavepath" => "settings_hint_path",
        "tmdbkey" => "settings_hint_tmdbkey",
        "torznab_add" => "settings_hint_torznab",
        "torznab_test" => "settings_hint_torznab_test",
        _ => return None,
    })
}

/// Ответ на вопрос из меню; `message` — в каком сообщении.
pub fn input(t: &Talk, what: &str, value: &str, message: i64) -> Done {
    if matches!(what, "tmdbkey" | "torznab_add" | "torznab_test") {
        // В нём ключ. В группе без права удалять чужое он остался бы у всех на виду.
        if !t.delete(message) {
            t.send(t.tr("settings_key_visible"))?;
        }
    }
    if value.is_empty() {
        return t.send(t.tr("canceled")); // прислали не текст
    }
    if t.locked() {
        return Ok(());
    }
    match apply(t, what, value) {
        Ok(text) => t.send(&text),
        Err(e) => t.send(&fill(t.tr("settings_input_error"), &[&escape(&t.bot.api.plain(&e))])),
    }
}

fn apply(t: &Talk, what: &str, value: &str) -> Result<String, String> {
    let clear = value == "-" || ["clear", "очистить"].contains(&&*value.to_lowercase());
    let value = if clear { "" } else { value };
    let shown = if clear { "(cleared)".into() } else { escape(&cut(value, SHOWN)) };
    let done = |name, shown: &str| fill(t.tr("settings_input_done"), &[name, shown]);
    if what == "torznab_test" {
        return torznab_test(t, value);
    }
    let mut e = edit(t)?;
    let sets = &mut e.sets;
    let text = match what {
        "friendlyname" => {
            sets["FriendlyName"] = value.into();
            done("FriendlyName", &shown)
        }
        "torrentssavepath" => {
            if !clear && !Path::new(value).is_absolute() {
                return Err(t.tr("settings_path_whole").into());
            }
            (sets["TorrentsSavePath"], sets["UseDisk"]) = (value.into(), (!clear).into());
            done("TorrentsSavePath", &shown)
        }
        "tmdbkey" => {
            sets["TMDBSettings"]["APIKey"] = value.into();
            done("TMDB API Key", if clear { &shown } else { "***" })
        }
        "torznab_add" => {
            let Some((host, [key, name, cats, kind])) = server(value) else { return Ok(t.tr("settings_input_torznab_usage").into()) };
            let text = fill(t.tr("settings_input_torznab_added"), &[&escape(&bare(&host))]);
            let one = json!({ "Host": host, "Key": key, "Name": name, "Categories": cats, "CatType": kind });
            match sets["TorznabUrls"].as_array_mut() {
                Some(all) => all.push(one),
                None => sets["TorznabUrls"] = json!([one]),
            }
            text
        }
        _ => return Ok(t.tr("callback_unknown").into()),
    };
    write(t, e)?;
    Ok(text)
}

/// `адрес|ключ|имя|разделы|вид`. Пробел в адресе — это ключ, который отделили не той чертой: показать
/// такой адрес в ответе значило бы показать ключ.
fn server(value: &str) -> Option<(String, [String; 4])> {
    let mut parts = value.split('|').map(str::trim);
    let host = parts.next().filter(|h| !h.is_empty() && !h.contains(char::is_whitespace))?;
    let host = if host.starts_with("http://") || host.starts_with("https://") { host.into() } else { format!("https://{host}") };
    Some((host, std::array::from_fn(|_| parts.next().unwrap_or_default().to_string())))
}

fn torznab_test(t: &Talk, value: &str) -> Result<String, String> {
    let Some((host, [key, ..])) = server(value) else { return Ok(t.tr("settings_input_torznab_usage").into()) };
    let r = t.bot.post("/torznab/test", json!({ "host": host, "key": key }));
    let r = r.map_err(|e| if e == "status 404" { t.tr("search_disabled_torznab").into() } else { e })?;
    let why = r["error"].as_str().unwrap_or_default();
    Ok(match r["success"] == true {
        true => t.tr("settings_torznab_test_ok").into(),
        false => fill(t.tr("settings_torznab_test_fail"), &[&escape(&t.bot.api.plain(why))]),
    })
}

pub fn preset_command(t: &Talk, args: &[&str]) -> Done {
    if t.locked() {
        return Ok(());
    }
    let words = args.join(" ").to_lowercase();
    let pairs = match &*words {
        "default" | "def" | "сброс" => "default",
        w => preset(w).unwrap_or(w),
    };
    if pairs != "default" && !put_all(&mut json!({}), pairs) {
        return t.send(t.tr("preset_usage"));
    }
    let id = mark();
    t.bot.asked_about.put(id.clone(), t.user.id, pairs);
    let keys = vec![vec![key(t.tr("btn_yes"), "fpreset", &format!("1|{id}")), key(t.tr("btn_no"), "fpreset", &format!("0|{id}"))]];
    let what = if pairs == words { String::new() } else { format!("\n{pairs}") };
    t.send_keys(&format!("{}\n\n<code>{}{what}</code>", t.tr("preset_confirm"), escape(&words)), keys).map(drop)
}

pub fn preset_button(t: &Talk, yes: bool, id: &str) -> Done {
    let Some(pairs) = t.bot.asked_about.take(id, t.user.id) else {
        t.pop(t.tr("old_question"));
        return Ok(());
    };
    t.delete_pressed();
    if !yes {
        t.pop(t.tr("canceled"));
        return Ok(());
    }
    if t.bot.read_only {
        t.pop(t.tr("settings_readonly"));
        return Ok(());
    }
    t.pop("");
    let r = match &*pairs {
        "default" => reset(t),
        pairs => edit(t).and_then(|mut e| if put_all(&mut e.sets, pairs) { write(t, e) } else { Err("wrong preset".into()) }),
    };
    match r {
        Err(e) => t.fail(&e),
        Ok(()) if pairs == "default" => t.send(t.tr("settings_reset_done")),
        Ok(()) => t.send(&format!("{}{}", t.tr("preset_applied"), escape(&pairs))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_whole() {
        for p in ["perf", "storage", "stream", "минимум"] {
            assert!(put_all(&mut json!({}), preset(p).unwrap()), "{p}");
        }
        let mut s = json!({ "ConnectionsLimit": 7 });
        assert!(put_all(&mut s, "cache 128 port auto down inf up 100 retr repl cachedrop да"));
        let want = json!({ "ConnectionsLimit": 7, "CacheSize": 128 << 20, "PeersListenPort": 0, "DownloadRateLimit": 0, "UploadRateLimit": 100,
            "RetrackersMode": 3, "RemoveCacheOnDrop": true });
        assert_eq!(s, want);
        for bad in [
            "",
            "cache",
            "cache 0",
            "cache -1",
            "cache x",
            "preload 101",
            "port 80",
            "port 65536",
            "нет 1",
            "cache 128 conn",
            "retr 4",
            "dht on",
        ] {
            assert!(!put_all(&mut json!({}), bad), "{bad}");
        }
    }

    #[test]
    fn keys_do_not_leave() {
        let s = open(json!({ "CacheSize": 1, "TMDBSettings": { "APIKey": "KEY", "ImageURL": "u" },
            "TorznabUrls": [{ "Host": "http://me:KEY@h:1/a/KE?apikey=KEY#KEY", "Key": "KEY", "Name": "n", "новое": "KEY" }] }));
        assert!(!s.to_string().contains("KEY"), "{s}");
        assert_eq!((&s["TorznabUrls"][0]["Host"], &s["TMDBSettings"]["ImageURL"]), (&json!("http://h:1/a/KE"), &json!("u")));
        assert_eq!((bare("h:1"), bare("https://u:p@h")), ("http://h:1".into(), "https://h".into()));
    }

    #[test]
    fn server_in_one_line() {
        let s = |v| server(v).map(|(h, rest)| (h, rest.join(",")));
        assert_eq!(s(" h:1/api | k | имя"), Some(("https://h:1/api".into(), "k,имя,,".into())));
        assert_eq!(s("http://h|k|n|2000|all|x"), Some(("http://h".into(), "k,n,2000,all".into())));
        assert_eq!((s("http://h KEY"), s("|k"), s("")), (None, None, None));
    }

    #[test]
    fn one_answer_from_the_one_who_was_asked() {
        let q = Questions::default();
        q.put("a".into(), 1, "x");
        assert_eq!((q.take("a", 2), q.take("a", 1), q.take("a", 1)), (None, Some("x".into()), None));
        for i in 0..=QUESTIONS {
            q.put(i.to_string(), 1, "x");
        }
        assert!(q.take("0", 1).is_none() && q.take("1", 1).is_some());
    }

    #[test]
    fn every_switch_and_number_is_known() {
        for (page, id, _, all) in NUMBERS {
            assert!(all.iter().all(|v| put(&mut json!({}), id, &v.to_string())) && ["2a", "2b", "2c"].contains(page), "{id}");
        }
        assert!(SWITCHES.iter().all(|s| s.not == s.field.starts_with("Disable")));
    }
}
