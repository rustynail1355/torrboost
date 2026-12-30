//! Таблица настроек: имя, обычное значение, какие значения годятся, где та же настройка лежит у
//! TorrServer и когда она начинает действовать. Новая настройка — строка здесь и в образце.

use crate::expr::{self, Unit, Vars};
use crate::old::{self, Old};
use crate::url::Url;
use std::net::{IpAddr, SocketAddr};

/// Когда начинает действовать правка.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Apply {
    Now,
    /// Сообщить качалке; просмотр может прерваться.
    Engine,
    /// После перезапуска сервера.
    Restart,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    /// Байты, секунды, байты в секунду, доля или штуки. Слово вместо числа (no, all, auto) — ноль.
    Num(f64),
    /// Байты там, где обычно пишут долю.
    Size(f64),
    Yes(bool),
    /// Пусто — auto, all или «не задано».
    Text(String),
    List(Vec<String>),
}

type Item = fn(&str) -> Result<String, String>;

/// `Part` — доля кэша или размер: 1% и 200 MB.
pub enum Kind {
    Num { unit: Unit, word: &'static str, lo: f64, hi: f64 },
    Whole { word: &'static str, lo: f64, hi: f64 },
    Part,
    Yes,
    Choice(&'static [&'static str]),
    Path,
    Line(Item),
    List { word: &'static str, item: Item },
}

/// Поле TorrServer с той же настройкой.
#[derive(Clone, Copy)]
pub enum Field {
    None,
    /// Число; второе — сколько наших единиц в одной единице TorrServer.
    Num(&'static str, f64),
    Yes(&'static str),
    Not(&'static str),
    Text(&'static str),
    Disk,
    Mode,
    List,
    Extra,
}

pub struct Key {
    pub name: &'static str,
    pub def: &'static str,
    pub kind: Kind,
    pub field: Field,
    pub apply: Apply,
}

const MODES: [&str; 4] = ["keep", "add", "remove", "replace"];

impl Key {
    pub fn parse(&self, val: &str, vars: &Vars) -> Result<Val, String> {
        let word = |w: &str| !w.is_empty() && val.to_lowercase() == w;
        let number = |unit: Unit, lo: f64, hi: f64| {
            let v = expr::eval(val, vars)?;
            if v.unit != unit {
                return Err(format!("здесь нужно значение вида «{}»", unit.example()));
            }
            if v.v < lo || v.v > hi { Err("значение вне допустимых пределов".into()) } else { Ok(v.v) }
        };
        Ok(match &self.kind {
            Kind::Num { word: w, .. } | Kind::Whole { word: w, .. } if word(w) => Val::Num(0.),
            Kind::Num { unit, lo, hi, .. } => Val::Num(number(*unit, *lo, *hi)?),
            Kind::Whole { lo, hi, .. } => match number(Unit::Number, *lo, *hi)? {
                v if v.fract() == 0. => Val::Num(v),
                _ => return Err("нужно целое число".into()),
            },
            Kind::Part => match expr::eval(val, vars)? {
                v if v.unit == Unit::Number && (0. ..=1.).contains(&v.v) => Val::Num(v.v),
                v if v.unit == Unit::Size && (0. ..1.).contains(&v.v) => Val::Num(0.),
                v if v.unit == Unit::Size && (1. ..=(1u64 << 50) as f64).contains(&v.v) => Val::Size(v.v),
                _ => return Err("нужны проценты от 0 до 100% или размер, например 200 MB".into()),
            },
            Kind::Yes => Val::Yes(yes_no(val)?),
            Kind::Choice(words) => match words.iter().find(|w| word(w)) {
                Some(w) => Val::Text(w.to_string()),
                None => return Err(format!("нужно одно из: {}", words.join(", "))),
            },
            Kind::Path if !val.is_empty() && !std::path::Path::new(val).is_absolute() => return Err("нужен полный путь".into()),
            Kind::Path => Val::Text(val.into()),
            Kind::Line(item) => Val::Text(item(val)?),
            Kind::List { word: w, .. } if val.is_empty() || word(w) => Val::List(vec![]),
            Kind::List { item, .. } => Val::List(val.split(',').map(|s| item(s.trim())).collect::<Result<_, _>>()?),
        })
    }

    /// Значение из полей TorrServer.
    pub fn read_old(&self, m: &Old) -> Option<Val> {
        Some(match self.field {
            Field::None => return None,
            Field::Num(f, per) => Val::Num(old::num(m, f) as f64 * per),
            Field::Yes(f) => Val::Yes(old::yes(m, f)),
            Field::Not(f) => Val::Yes(!old::yes(m, f)),
            Field::Text(f) => Val::Text(old::text(m, f).into()),
            Field::Disk => Val::Text(if old::yes(m, "UseDisk") { "disk" } else { "ram" }.into()),
            Field::Mode => Val::Text(MODES.get(old::num(m, "RetrackersMode") as usize).unwrap_or(&"keep").to_string()),
            Field::List => Val::Text(old::text(m, "TrackersListURL").into()),
            Field::Extra => Val::List(old::trackers(m).0),
        })
    }

    /// Кладёт значение в поля TorrServer.
    pub fn write_old(&self, v: &Val, m: &mut Old) {
        let cache = old::num(m, "CacheSize") as f64;
        let mut put = |f: &str, v: serde_json::Value| drop(m.insert(f.into(), v));
        match (self.field, v) {
            // Поле целое, а ноль в нём — «нет» или «выключено»: доля единицы (0.3%) — это 1, а не 0.
            (Field::Num(f, per), Val::Num(v)) => put(f, ((v / per + 1e-6) as i64).max((*v > 0.) as i64).into()),
            // Размера у TorrServer нет, только доля кэша: тоже не меньше 1.
            (Field::Num(f, per), Val::Size(v)) => put(f, ((v / cache.max(1.) / per + 1e-6) as i64).clamp(1, 100).into()),
            (Field::Yes(f), Val::Yes(v)) => put(f, (*v).into()),
            (Field::Not(f), Val::Yes(v)) => put(f, (!v).into()),
            (Field::Text(f), Val::Text(v)) => put(f, v.as_str().into()),
            (Field::Disk, Val::Text(v)) => put("UseDisk", (v == "disk").into()),
            (Field::Mode, Val::Text(v)) => put("RetrackersMode", MODES.iter().position(|m| m == v).unwrap_or(0).into()),
            (Field::List, Val::Text(v)) => put("TrackersListURL", if v == "no" { "" } else { v }.into()),
            // Строка файла заменяет трекеры, добавленные приложением: встроенный список остаётся.
            (Field::Extra, Val::List(v)) => {
                let all = [old::trackers(m).1, v.clone()].concat();
                m.insert("DefaultTrackers".into(), all.join("\n").into());
            }
            _ => {}
        }
    }

    /// Имя поля TorrServer; у нескольких настроек оно своё, поэтому поле однозначно.
    pub fn field_name(&self) -> Option<&'static str> {
        Some(match self.field {
            Field::None => return None,
            Field::Num(f, _) | Field::Yes(f) | Field::Not(f) | Field::Text(f) => f,
            Field::Disk => "UseDisk",
            Field::Mode => "RetrackersMode",
            Field::List => "TrackersListURL",
            Field::Extra => "DefaultTrackers",
        })
    }

    /// Значение текстом, как его пишут в файле.
    pub fn show(&self, v: &Val) -> String {
        match (v, &self.kind) {
            (Val::Yes(v), _) => if *v { "yes" } else { "no" }.into(),
            (Val::Num(0.), Kind::Num { word, .. } | Kind::Whole { word, .. }) if !word.is_empty() => word.to_string(),
            (Val::Num(v), Kind::Num { unit: Unit::Size, .. }) => size_text(*v),
            (Val::Num(v), Kind::Num { unit: Unit::Time, .. }) => time_text(*v),
            (Val::Num(v), Kind::Num { unit: Unit::Rate, .. }) => rate_text(*v),
            (Val::Size(v), _) => size_text(*v),
            (Val::Num(v), Kind::Num { .. } | Kind::Part) => format!("{}%", (v * 1e4).round() / 1e2),
            (Val::Num(v), _) => v.to_string(),
            (Val::Text(v), _) if v.is_empty() => self.def.into(),
            (Val::Text(v), _) => v.clone(),
            (Val::List(v), _) if v.is_empty() => self.def.into(),
            (Val::List(v), _) => v.join(", "),
        }
    }
}

fn size_text(v: f64) -> String {
    let n = v as u64;
    let unit = [(40, "TB"), (30, "GB"), (20, "MB")].into_iter().find(|(b, _)| n >> b > 0 && n.is_multiple_of(1 << b));
    let (bits, name) = unit.unwrap_or((10, "KB"));
    format!("{} {name}", n >> bits)
}

fn time_text(v: f64) -> String {
    let n = v as u64;
    match [(86400, "days"), (3600, "h"), (60, "min")].into_iter().find(|(k, _)| n >= *k && n.is_multiple_of(*k)) {
        Some((k, name)) if v.fract() == 0. => format!("{} {name}", n / k),
        _ => format!("{v} s"),
    }
}

/// Мегабиты, если в пересчёте на КБ/с TorrServer они дают то же самое.
fn rate_text(v: f64) -> String {
    let kb = (v / 1024.) as u64;
    let mbit = (v * 8. / 1e6 * 100.).ceil() / 100.;
    if (mbit * 1e6 / 8. / 1024.) as u64 == kb { format!("{mbit} Mbit") } else { format!("{kb} KB/s") }
}

/// Хватает первой буквы, y или n: опечатка дальше (`yess`) смысла не меняет.
pub fn yes_no(val: &str) -> Result<bool, String> {
    let val = val.to_lowercase();
    match val.as_str() {
        "on" | "true" | "да" => Ok(true),
        "off" | "false" | "нет" => Ok(false),
        v if v.starts_with('y') => Ok(true),
        v if v.starts_with('n') => Ok(false),
        _ => Err("нужно yes или no".into()),
    }
}

/// Отказ от пароля — только эти слова, первая буква здесь не решает: `password = nikita85` пароль
/// включает, а не выключает (решение владельца).
pub fn refuses(val: &str) -> bool {
    ["n", "no", "off", "false", "нет"].contains(&val.to_lowercase().as_str())
}

fn ip(s: &str) -> Result<String, String> {
    if s.contains('/') {
        return Err("нужен адрес самого сервера, без маски".into());
    }
    ts_allow::address(s).map(|a| a.to_string())
}

/// Адрес или подсеть: 192.168.1.5, 192.168.1.0/24, fd00::/8.
fn allow(s: &str) -> Result<String, String> {
    s.parse::<ts_allow::Net>().map(|n| n.to_string())
}

/// Имя сервера, под которым его открывают в браузере: без адреса, порта и пути.
fn host_name(s: &str) -> Result<String, String> {
    let label = |l: &str| !l.is_empty() && l.len() < 64 && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if s.len() < 254 && s.split('.').all(label) {
        Ok(s.to_ascii_lowercase())
    } else {
        Err("нужны имена через запятую, без http:// и порта, например tv.example.com".into())
    }
}

fn tracker(s: &str) -> Result<String, String> {
    match Url::new(s) {
        Some(u) if ["udp", "http", "https", "wss"].contains(&u.scheme) => Ok(s.into()),
        _ => Err("адрес трекера начинается с udp://, http://, https:// или wss://".into()),
    }
}

fn tracker_list(s: &str) -> Result<String, String> {
    match s.to_lowercase().as_str() {
        "auto" => return Ok(String::new()),
        "no" => return Ok("no".into()),
        _ => {}
    }
    match Url::new(s) {
        Some(u) if ["http", "https"].contains(&u.scheme) => Ok(s.into()),
        _ => Err("нужно auto, no или адрес https://…".into()),
    }
}

/// Сам адрес в ошибку не пишем: в нём бывает пароль.
fn proxy(s: &str) -> Result<String, String> {
    if s.is_empty() {
        return Ok(String::new());
    }
    let u = Url::new(s).filter(Url::bare).ok_or("нужен адрес вида socks5://user:password@127.0.0.1:1080")?;
    if ["socks5", "socks5h", "socks4", "socks4a", "http", "https"].contains(&u.scheme) {
        Ok(s.into())
    } else {
        Err("прокси бывает http, https, socks4, socks4a, socks5 или socks5h".into())
    }
}

fn peers_listen(s: &str) -> Result<String, String> {
    if s.eq_ignore_ascii_case("all") {
        return Ok(String::new());
    }
    match s.parse::<SocketAddr>() {
        Ok(a) if a.port() > 0 => Ok(s.into()),
        _ => Err("нужны адрес и порт, например 192.168.1.10:50000".into()),
    }
}

fn public(s: &str, v4: bool, example: &str) -> Result<String, String> {
    match s.to_lowercase().as_str() {
        "auto" => return Ok(String::new()),
        "no" => return Ok("no".into()),
        _ => {}
    }
    match s.parse::<IpAddr>() {
        Ok(a) if a.is_ipv4() == v4 => Ok(a.to_string()),
        _ => Err(format!("нужно auto, no или адрес, например {example}")),
    }
}

/// `system` остаётся словом: это единственный «адрес» в списке.
fn dns(s: &str) -> Result<String, String> {
    if s.eq_ignore_ascii_case("system") {
        return Ok("system".into());
    }
    let one = s.parse::<SocketAddr>().or_else(|_| s.parse::<IpAddr>().map(|a| SocketAddr::new(a, 53)));
    one.map(|a| a.to_string()).map_err(|_| "нужно auto, system или адреса через запятую: 9.9.9.9, 1.1.1.1".into())
}

const KB: f64 = 1024.;
const MB: f64 = 1048576.;
const RATE_MAX: f64 = i32::MAX as f64;
const HOUR: f64 = 3600.;
const DAY: f64 = 86400.;

const fn key(name: &'static str, def: &'static str, kind: Kind, field: Field, apply: Apply) -> Key {
    Key { name, def, kind, field, apply }
}
const fn num(unit: Unit, word: &'static str, lo: f64, hi: f64) -> Kind {
    Kind::Num { unit, word, lo, hi }
}
const fn whole(word: &'static str, lo: f64, hi: f64) -> Kind {
    Kind::Whole { word, lo, hi }
}
const fn time(lo: f64, hi: f64) -> Kind {
    num(Unit::Time, "", lo, hi)
}

/// Порядок — как на странице.
pub static KEYS: &[Key] = {
    use Apply::*;
    use Kind::{Choice, Line, List, Path, Yes};
    use Unit::*;
    const NO: Field = Field::None;
    &[
        key("server.port", "8090", whole("", 1., 65535.), NO, Restart),
        key("server.listen", "all", List { word: "all", item: ip }, NO, Restart),
        key("server.allow", "home", List { word: "home", item: allow }, NO, Restart),
        key("server.names", "", List { word: "", item: host_name }, NO, Now),
        key("server.idle_timeout", "30 s", time(1., 30. * DAY), Field::Num("TorrentDisconnectTimeout", 1.), Engine),
        key("server.responsive", "yes", Yes, Field::Yes("ResponsiveMode"), Engine),
        key("server.max_file", "no", num(Size, "no", 1., (1u64 << 60) as f64), NO, Now),
        key("server.keep_position", "no", Yes, Field::Yes("TrackTimecode"), Now),
        key("server.merge_playlist", "no", Yes, Field::Yes("MergeAllM3U"), Now),
        key("server.viewed_days", "30", whole("", 0., 36500.), NO, Now),
        key("server.read_only", "no", Yes, NO, Restart),
        key("server.as_torrserver", "no", Yes, NO, Now),
        //
        key("speed.max", "no", num(Rate, "no", 16. * KB, RATE_MAX), Field::Num("DownloadRateLimit", KB), Engine),
        key("speed.upload", "no", num(Rate, "no", KB, RATE_MAX), Field::Num("UploadRateLimit", KB), Engine),
        key("speed.smooth", "2 min", time(0., HOUR), NO, Engine),
        //
        key("cache.place", "ram", Choice(&["ram", "disk"]), Field::Disk, Engine),
        key("cache.path", "", Path, Field::Text("TorrentsSavePath"), Engine),
        key("cache.size", "64 MB", num(Size, "", 32. * MB, (1u64 << 50) as f64), Field::Num("CacheSize", 1.), Engine),
        key("cache.ahead", "95%", num(Number, "", 0.05, 1.), Field::Num("ReaderReadAHead", 0.01), Engine),
        key("cache.preload", "50%", Kind::Part, Field::Num("PreloadCache", 0.01), Engine),
        key("cache.next_episode", "32 MB", num(Size, "no", 0., 1024. * MB), NO, Engine),
        key("cache.clear_on_stop", "no", Yes, Field::Yes("RemoveCacheOnDrop"), Engine),
        //
        key("download.path", "", Path, NO, Now),
        key("download.free", "1 GB", num(Size, "no", 0., (1u64 << 50) as f64), NO, Now),
        key("download.active", "3", whole("no", 1., 100_000.), NO, Now),
        key("download.max", "no", num(Rate, "no", 16. * KB, RATE_MAX), NO, Engine),
        key("download.stalled", "5 min", num(Time, "no", 5., 30. * DAY), NO, Now),
        key("download.retry", "30 min", time(5., 30. * DAY), NO, Now),
        key("download.part", "no", Yes, NO, Now),
        key("download.seeds", "3", whole("no", 1., 100_000.), NO, Now),
        key("download.seed_ratio", "1", num(Number, "no", 0., 1000.), NO, Now),
        key("download.seed_time", "24 h", num(Time, "no", 60., 3650. * DAY), NO, Now),
        //
        key("cpu.cores", "all", whole("all", 1., 1024.), NO, Restart),
        //
        key("peers.connections", "25", whole("", 1., 1000.), Field::Num("ConnectionsLimit", 1.), Engine),
        key("peers.port", "auto", whole("auto", 1., 65535.), Field::Num("PeersListenPort", 1.), Engine),
        key("peers.upnp", "yes", Yes, Field::Not("DisableUPNP"), Engine),
        key("peers.upload", "yes", Yes, Field::Not("DisableUpload"), Engine),
        key("peers.tcp", "yes", Yes, Field::Not("DisableTCP"), Engine),
        key("peers.utp", "yes", Yes, Field::Not("DisableUTP"), Engine),
        key("peers.utp_buffer", "4 MB", num(Size, "", 64. * KB, 256. * MB), NO, Engine),
        key("peers.dht", "yes", Yes, Field::Not("DisableDHT"), Engine),
        key("peers.pex", "yes", Yes, Field::Not("DisablePEX"), Engine),
        key("peers.lpd", "yes", Yes, Field::Yes("EnableLPD"), Engine),
        key("peers.lpd_ipv6", "no", Yes, Field::Yes("LPDIPv6"), Engine),
        key("peers.ipv6", "no", Yes, Field::Yes("EnableIPv6"), Engine),
        key("peers.encrypt", "no", Yes, Field::Yes("ForceEncrypt"), Engine),
        key("peers.encrypt_incoming", "no", Yes, NO, Engine),
        key("peers.plain_first", "yes", Yes, NO, Engine),
        //
        key("trackers.mode", "add", Choice(&["add", "replace", "remove", "keep"]), Field::Mode, Engine),
        key("trackers.list", "auto", Line(tracker_list), Field::List, Engine),
        key("trackers.extra", "", List { word: "", item: tracker }, Field::Extra, Engine),
        key("trackers.refresh", "12 h", time(60., 30. * DAY), NO, Engine),
        //
        key("known_peers.save", "yes", Yes, NO, Engine),
        key("known_peers.good_speed", "1 MB/s", num(Rate, "", 16. * KB, RATE_MAX), NO, Engine),
        key("known_peers.good_queue", "64", whole("", 2., 250.), NO, Engine),
        key("known_peers.dead_after", "3", whole("", 1., 100.), NO, Engine),
        key("known_peers.keep", "7 days", time(HOUR, 365. * DAY), NO, Engine),
        key("known_peers.keep_max", "90 days", time(HOUR, 3650. * DAY), NO, Engine),
        key("known_peers.dropped", "30 min", time(1., 7. * DAY), NO, Engine),
        key("known_peers.size", "300", whole("", 1., 100000.), NO, Engine),
        //
        key("network.proxy", "", Line(proxy), NO, Engine),
        key("network.proxy_mode", "tracker", Choice(&["tracker", "peers", "full"]), NO, Engine),
        key("network.listen", "all", Line(peers_listen), NO, Restart),
        key("network.public_ipv4", "auto", Line(|s| public(s, true, "203.0.113.5")), NO, Restart),
        key("network.public_ipv6", "auto", Line(|s| public(s, false, "2001:db8::5")), NO, Restart),
        key("network.dns", "auto", List { word: "auto", item: dns }, NO, Restart),
        //
        key("urgent.delay", "0.15 s", time(0.02, 5.), NO, Engine),
        key("urgent.window", "2 s", time(0.5, 60.), NO, Engine),
        key("urgent.copies", "3", whole("", 1., 10.), NO, Engine),
        //
        key("log.file", "", Path, NO, Restart),
        key("log.requests", "", Path, NO, Restart),
        key("log.max_size", "100 MB", num(Size, "", MB, (1u64 << 40) as f64), NO, Restart),
        key("log.stall_after", "5 s", time(0.5, 600.), NO, Engine),
        key("log.debug", "no", Yes, Field::Yes("EnableDebug"), Engine),
        //
        key("expert.connect_timeout", "20 s", time(3., 120.), NO, Engine),
        key("expert.handshake_timeout", "8 s", time(1., 60.), NO, Engine),
        key("expert.half_open", "100", whole("", 1., 500.), NO, Engine),
        key("expert.reserve", "2000", whole("", 50., 10000.), NO, Engine),
        key("expert.repeat_after", "1 s", time(0.1, 60.), NO, Engine),
        key("expert.start_queue", "32", whole("", 2., 250.), NO, Restart),
        key("expert.trials", "5", whole("", 1., 100.), NO, Engine),
        key("expert.top_share", "25%", num(Number, "", 0.01, 0.5), NO, Engine),
        key("expert.top_min", "10", whole("", 1., 1000.), NO, Engine),
        key("expert.silent_after", "15 s", time(1., 600.), NO, Engine),
        key("expert.choked_after", "30 s", time(1., HOUR), NO, Engine),
        key("expert.prove_time", "30 s", time(5., HOUR), NO, Engine),
        key("expert.replace_every", "2 s", time(0.1, 600.), NO, Engine),
        key("expert.ban_after", "2", whole("", 1., 100.), NO, Engine),
        key("expert.slow_down", "10 s", time(0.1, 600.), NO, Engine),
        key("expert.speed_up", "2 s", time(0.1, 600.), NO, Engine),
        key("expert.player_gap", "10 s", time(1., 600.), NO, Engine),
        key("expert.keep_ends", "8 MB", num(Size, "", MB, 64. * MB), NO, Now),
    ]
};

/// Эти настройки правят скорость на ходу, пока правила `until` и `then` включены.
pub const PACE: &[&str] = &["speed.max", "speed.smooth", "expert.slow_down", "expert.speed_up", "expert.player_gap"];

/// Были в прежних файлах, качалке не нужны: такие строки пропускаем без замечаний.
pub const GONE: &[&str] = &["known_peers.good_timeout", "expert.stream_buffer"];

pub fn find(name: &str) -> Option<usize> {
    KEYS.iter().position(|k| k.name == name)
}

/// Раздел модуля: имя, включён ли обычно, строки. `true` у строки — пароль или ключ: на странице
/// и в ответах его не показывают, а со страницы он пишется в `secrets.json`, а не в файл настроек.
pub struct ModuleKeys {
    pub id: &'static str,
    pub default: bool,
    pub keys: &'static [(&'static str, bool)],
}

const fn module(id: &'static str, default: bool, keys: &'static [(&'static str, bool)]) -> ModuleKeys {
    ModuleKeys { id, default, keys }
}

pub static MODULES: &[ModuleKeys] = &[
    module("web", true, &[]),
    module("viewed", true, &[]),
    module("password", false, &[("user", false), ("password", true), ("open_search", false)]),
    module("search_rutor", false, &[]),
    module("webdav", false, &[]),
    module("discovery", true, &[("name", false)]),
    module("subtitles", true, &[]),
    module("mediainfo", true, &[]),
    module("sitefilter", true, &[("sites", false)]),
    module("dlna", false, &[("name", false), ("allow", false)]),
    module("search_torznab", false, &[("url", false), ("key", true), ("categories", false)]),
    module("watch_folder", false, &[("path", false)]),
    module(
        "https",
        false,
        &[("port", false), ("cert", false), ("key", false), ("redirect", false), ("http_media", false), ("only", false)],
    ),
    module("msx", false, &[("sites", false), ("folder", false), ("remove", false)]),
    module("fuse", false, &[("path", false)]),
    module("telegram", false, &[("token", true)]),
    module("tmdb", false, &[("key", true), ("url", false), ("images", false), ("images_ru", false)]),
    module("mcp", false, &[]),
    module(
        "transcode",
        false,
        &[
            ("convert", false),
            ("keep_audio", false),
            ("bitrate", false),
            ("audio_bitrate", false),
            ("audio_channels", false),
            ("gpu", false),
            ("fast", false),
            ("subtitles", false),
            ("max", false),
        ],
    ),
    module("api_docs", false, &[]),
];

pub fn module_keys(id: &str) -> Option<&'static ModuleKeys> {
    MODULES.iter().find(|m| m.id == id)
}
