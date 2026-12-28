//! Настройки в том виде, в котором их знают приложения TorrServer: объект `BitTorr` из
//! `settings.json` и адреса `/settings`. Поля, которых сервер не знает, хранятся и отдаются назад.

use serde_json::{Map, Value, json};

pub type Old = Map<String, Value>;

pub const TRACKERS: &str = "http://retracker.local/announce
http://bt4.t-ru.org/ann?magnet
http://retracker.mgts.by:80/announce
http://tracker.city9x.com:2710/announce
http://tracker.electro-torrent.pl:80/announce
http://tracker.internetwarriors.net:1337/announce
http://tracker2.itzmx.com:6961/announce
udp://opentor.org:2710
udp://public.popcorn-tracker.org:6969/announce
udp://tracker.opentrackr.org:1337/announce
http://bt.svao-ix.ru/announce
udp://explodie.org:6969/announce
wss://tracker.btorrent.xyz
wss://tracker.openwebtorrent.com";

pub const CACHE: u64 = 64 << 20;

fn object(v: Value) -> Old {
    match v {
        Value::Object(m) => m,
        _ => unreachable!("здесь всегда объект"),
    }
}

/// Все поля TorrServer с нулевыми значениями: так он понимает пропущенные.
fn zero() -> Old {
    object(json!({
        "CacheSize": 0, "ReaderReadAHead": 0, "PreloadCache": 0,
        "UseDisk": false, "TorrentsSavePath": "", "RemoveCacheOnDrop": false,
        "ForceEncrypt": false, "RetrackersMode": 0, "TrackersListURL": "", "DefaultTrackers": "",
        "TorrentDisconnectTimeout": 0, "EnableDebug": false,
        "EnableDLNA": false, "EnableBonjour": false, "FriendlyName": "",
        "EnableRutorSearch": false, "EnableTorznabSearch": false, "TorznabUrls": null,
        "TMDBSettings": {"APIKey": "", "APIURL": "", "ImageURL": "", "ImageURLRu": ""},
        "EnableIPv6": false, "DisableTCP": false, "DisableUTP": false, "DisableUPNP": false, "DisableDHT": false,
        "DisablePEX": false, "DisableUpload": false, "DownloadRateLimit": 0, "UploadRateLimit": 0,
        "ConnectionsLimit": 0, "PeersListenPort": 0, "EnableLPD": false, "LPDIPv6": false,
        "SslPort": 0, "SslCert": "", "SslKey": "", "ResponsiveMode": false, "ShowFSActiveTorr": false,
        "StoreSettingsInJson": false, "StoreViewedInJson": false, "TrackTimecode": false, "MergeAllM3U": false
    }))
}

fn tmdb() -> Value {
    json!({"APIKey": "", "APIURL": "https://api.themoviedb.org", "ImageURL": "https://image.tmdb.org", "ImageURLRu": "https://imagetmdb.com"})
}

/// Обычные значения, как у TorrServer.
pub fn defaults() -> Old {
    let mut m = zero();
    m.extend(object(json!({
        "CacheSize": CACHE, "PreloadCache": 50, "ConnectionsLimit": 25, "RetrackersMode": 1, "DefaultTrackers": TRACKERS,
        "TorrentDisconnectTimeout": 30, "ReaderReadAHead": 95, "ResponsiveMode": true, "ShowFSActiveTorr": true,
        "StoreSettingsInJson": true, "EnableLPD": true, "EnableBonjour": true, "TMDBSettings": tmdb()
    })));
    m
}

fn rename(o: &mut Old, names: &[&str]) {
    let known = |k: String| names.iter().find(|n| n.eq_ignore_ascii_case(&k)).map_or(k, |n| n.to_string());
    *o = std::mem::take(o).into_iter().map(|(k, v)| (known(k), v)).collect();
}

/// Приводит присланный объект к полному. Имена — без учёта больших букв, как в Go; пропущенное поле
/// считается нулём. Поле не того вида — ошибка: иначе настройка молча пропала бы.
pub fn complete(sent: Old) -> Result<Old, String> {
    let mut m = zero();
    for (k, v) in sent {
        let known = if m.contains_key(&k) { Some(k.clone()) } else { m.keys().find(|n| n.eq_ignore_ascii_case(&k)).cloned() };
        let Some(name) = known else {
            m.insert(k, v);
            continue;
        };
        if v.is_null() {
            continue;
        }
        let ok = match &m[&name] {
            Value::Bool(_) => v.is_boolean(),
            Value::Number(_) => v.is_i64(),
            Value::String(_) => v.is_string(),
            Value::Object(_) => v.is_object(),
            _ => v.is_array(),
        };
        if !ok {
            return Err(format!("{name}: wrong type"));
        }
        m.insert(name.clone(), v);
        // Вложенные имена приводим тоже: по ним прячутся ключи от чужих страниц.
        match m.get_mut(&name) {
            Some(Value::Object(o)) => rename(o, &["APIKey", "APIURL", "ImageURL", "ImageURLRu"]),
            Some(Value::Array(l)) => {
                l.iter_mut().filter_map(Value::as_object_mut).for_each(|o| rename(o, &["Host", "Key", "Name", "Categories", "CatType"]));
            }
            _ => {}
        }
    }
    // Защита от нулей, как у TorrServer.
    for (k, usual) in [("CacheSize", CACHE), ("ConnectionsLimit", 25), ("TorrentDisconnectTimeout", 30)] {
        if num(&m, k) <= 0 {
            m.insert(k.into(), usual.into());
        }
    }
    // Срок простоя — не больше 30 дней, как в файле: с огромным числом сложение времени роняло поток.
    for (k, lo, hi) in [("ReaderReadAHead", 5, 100), ("PreloadCache", 0, 100), ("TorrentDisconnectTimeout", 1, 30 * 86400)] {
        let v = num(&m, k).clamp(lo, hi);
        m.insert(k.into(), v.into());
    }
    if text(&m, "TorrentsSavePath").is_empty() {
        m.insert("UseDisk".into(), false.into());
    }
    Ok(m)
}

/// То же для прочитанного из файла: старые файлы не знают части полей.
pub fn loaded(sent: Old) -> Result<Old, String> {
    let bonjour = sent.contains_key("EnableBonjour");
    let mut m = complete(sent)?;
    if !bonjour {
        m.insert("EnableBonjour".into(), true.into());
    }
    if m["TMDBSettings"]["APIURL"].as_str().unwrap_or("").is_empty() {
        m.insert("TMDBSettings".into(), tmdb());
    }
    if text(&m, "TrackersListURL").is_empty() && text(&m, "DefaultTrackers").is_empty() {
        m.insert("DefaultTrackers".into(), TRACKERS.into());
    }
    Ok(m)
}

pub fn num(m: &Old, k: &str) -> i64 {
    m.get(k).and_then(Value::as_i64).unwrap_or(0)
}

pub fn yes(m: &Old, k: &str) -> bool {
    m.get(k).and_then(Value::as_bool).unwrap_or(false)
}

pub fn text<'a>(m: &'a Old, k: &str) -> &'a str {
    m.get(k).and_then(Value::as_str).unwrap_or("")
}

/// Трекеры, добавленные к встроенному списку, и остальные.
pub fn trackers(m: &Old) -> (Vec<String>, Vec<String>) {
    let all = text(m, "DefaultTrackers").split_whitespace().map(String::from);
    all.partition(|t| !TRACKERS.lines().any(|b| b == t))
}
