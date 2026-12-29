//! Проверка строк в разделах модулей. Сам модуль тоже их проверяет и с негодной не запускается: так он
//! отвечает на ключ запуска. А строка файла с ошибкой до него не доходит: действует обычное значение.

use crate::keys::yes_no;
use crate::url::Url;

/// Переключатели, их обычное значение и что из него следует.
const SWITCHES: &[(&str, &str, &str)] = &[
    ("password.open_search", "no", ""),
    ("https.redirect", "no", ". Строка http_media без неё тоже не действует"),
    ("https.http_media", "no", ""),
    ("https.only", "no", ". Обычный порт открыт"),
    ("msx.remove", "no", ""),
    ("transcode.gpu", "yes", ""),
    ("transcode.fast", "no", ""),
    ("transcode.subtitles", "yes", ""),
];

const CONVERT: &[&str] = &["h264", "h265", "hevc", "av1", "vp9", "vp8", "avi", "hdr", "no"];
const AUDIO: &[&str] = &["ac3", "eac3", "opus", "flac", "mp3", "no"];

/// Что не так в строке, обычное значение вместо неё и что из него следует. Написанного в строке здесь нет:
/// там бывает ключ.
type Wrong = (String, &'static str, &'static str);

/// Значение строки модуля, каким его получит модуль. Пустое — «не задано», оно годится всегда.
pub fn check(name: &str, val: &str) -> Result<String, Wrong> {
    if val.trim().is_empty() {
        return Ok(val.into());
    }
    if let Some((_, usual, note)) = SWITCHES.iter().find(|(n, ..)| *n == name) {
        return yes_no(val.trim()).map(|on| if on { "yes" } else { "no" }.into()).map_err(|e| (e, *usual, *note));
    }
    let number = |lo: i64, hi: i64| match val.trim().parse::<i64>() {
        Ok(n) if (lo..=hi).contains(&n) => Ok(()),
        _ => Err(format!("нужно число от {lo} до {hi}")),
    };
    let every = |good: &dyn Fn(&str) -> bool, why: &str| {
        let all = val.split(',').map(str::trim).filter(|w| !w.is_empty()).all(good);
        if all { Ok(()) } else { Err(why.to_string()) }
    };
    let words =
        |known: &[&str]| every(&|w| known.contains(&w.to_lowercase().as_str()), &format!("нужны слова из списка: {}", known.join(", ")));
    let path = || if std::path::Path::new(val.trim()).is_absolute() { Ok(()) } else { Err("нужен полный путь".into()) };
    let address = |scheme: &str| {
        let s = val.trim();
        let s = if s.contains("://") { s.into() } else { format!("{scheme}://{}", s.trim_start_matches('/')) };
        let known = |u: &Url| ["http", "https"].iter().any(|k| u.scheme.eq_ignore_ascii_case(k)) && host_fits(u.host);
        if Url::new(&s).is_some_and(|u| known(&u)) {
            Ok(s)
        } else {
            Err("нужен адрес вида http://192.168.1.10:9117/…".to_string())
        }
    };
    let mirror = || {
        address("https")
            .and_then(|s| if s.contains(['?', '#']) { Err("в адресе не должно быть ? и #".into()) } else { Ok(()) })
    };
    let (done, usual) = match name {
        "password.user" if val.contains(':') => (Err("в имени не должно быть двоеточия".into()), "admin"),
        "dlna.allow" => (ts_allow::Allow::parse(val).map(drop), "all"),
        // Опечатка в пути видна только так: файла нет. Сертификат сервер тогда сделает сам.
        "https.cert" | "https.key" if !std::path::Path::new(val.trim()).is_file() => (Err("такого файла нет".into()), ""),
        "https.port" => (number(1, 65535), "8091"),
        "search_torznab.url" => (address("http").map(drop), ""),
        "search_torznab.categories" => {
            let good = |w: &str| w.eq_ignore_ascii_case("all") || w.bytes().all(|b| b.is_ascii_digit());
            (every(&good, "нужны номера через запятую или all"), "5000,2000")
        }
        "tmdb.url" => (mirror(), "https://api.themoviedb.org"),
        "tmdb.images" => (mirror(), "https://image.tmdb.org"),
        "tmdb.images_ru" => (mirror(), "https://imagetmdb.com"),
        "watch_folder.path" | "fuse.path" | "msx.folder" => (path(), ""),
        "msx.sites" => {
            // Сервер сравнивает имена целиком: `http://a.example/` должно стать `a.example`.
            let names: Option<Vec<&str>> = val.split(',').map(str::trim).filter(|s| !s.is_empty()).map(site).collect();
            return names.map(|n| n.join(", ")).ok_or((SITES.into(), "tsmsx.yourok.ru, msx.benzac.de", ""));
        }
        "sitefilter.sites" => (every(&|s| site(s).is_some(), SITES), ""),
        "transcode.convert" => (words(CONVERT), "no"),
        "transcode.keep_audio" => (words(AUDIO), "no"),
        "transcode.bitrate" => (number(100, 200_000), "10000"),
        "transcode.audio_bitrate" => (number(16, 1024), "256"),
        "transcode.audio_channels" => (number(0, 8), "0"),
        "transcode.max" => (number(1, 16), "4"),
        _ => (Ok(()), ""),
    };
    let note = match name {
        "dlna.allow" => ". Раздачи увидят все, кого пускает сервер",
        "https.cert" | "https.key" => ". Сервер сделает сертификат сам, браузер о нём предупредит",
        _ => "",
    };
    done.map(|()| val.into()).map_err(|e| (e, usual, note))
}

const SITES: &str = "нужны имена сайтов через запятую, например example.com";

/// Имя с портом или без, как его поймёт запрос наружу.
fn host_fits(at: &str) -> bool {
    let name = at.rsplit_once(':').filter(|(_, p)| !p.contains(']')).map_or(at, |(h, _)| h);
    match name.strip_prefix('[') {
        Some(v6) => v6.strip_suffix(']').is_some_and(|h| h.parse::<std::net::Ipv6Addr>().is_ok()),
        None => !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)),
    }
}

/// Имя сайта из строки вида `example.com`, `http://example.com/`, `пример.рф`: без порта и скобок.
pub fn site(s: &str) -> Option<&str> {
    let at = match s.split_once("://") {
        Some((scheme, rest)) if ["http", "https"].iter().any(|s| s.eq_ignore_ascii_case(scheme)) => rest.strip_suffix('/').unwrap_or(rest),
        Some(_) => return None,
        None => s,
    };
    if at.contains(['/', '?', '#', '@', '*']) {
        return None;
    }
    let name = match at.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(v6),
        None if at.matches(':').count() == 1 => at.split(':').next().unwrap_or(at),
        None => at,
    };
    let bare = name.trim().trim_end_matches('.');
    let word = |l: &str| !l.is_empty() && !l.starts_with('-') && !l.ends_with('-') && l.chars().all(|c| c.is_alphanumeric() || c == '-');
    (bare.parse::<std::net::IpAddr>().is_ok() || bare.split('.').all(word)).then_some(name)
}
