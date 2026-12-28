//! Имена и адреса в том виде, в котором их пишет TorrServer.

use ts_http::Request;

const VIDEO: &[&str] = &[
    "3g2", "3gp", "aaf", "asf", "avchd", "avi", "drc", "dv", "flv", "iso", "m2ts", "m2v", "m4p", "m4v", "mkv", "mng", "mov", "mp2", "mp4",
    "mpe", "mpeg", "mpg", "mpv", "mts", "mxf", "nsv", "ogv", "qt", "rm", "rmvb", "roq", "svi", "ts", "vob", "webm", "wmv", "yuv",
];
const AUDIO: &[&str] = &[
    "aac", "ac3", "aiff", "ape", "au", "dff", "dsf", "flac", "gsm", "it", "m3u", "m4a", "mid", "mod", "mp3", "mpa", "mpga", "oga", "ogg",
    "opus", "pls", "ra", "s3m", "sid", "spx", "wav", "weba", "wma", "wv", "wvc", "xm",
];

/// Имя без папок.
pub fn base(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or("")
}

/// Не настоящий тип, а род файла: так его называет инструмент TorrServer.
pub fn mime(path: &str) -> &'static str {
    let ext = base(path).rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match &*ext {
        e if VIDEO.contains(&e) => "video/*",
        e if AUDIO.contains(&e) => "audio/*",
        _ => "*/*",
    }
}

/// Имя файла внутри пути: эти знаки там разрешены.
fn escape_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "$&+=:@".contains(c) { out.push(c) } else { out.push_str(&ts_client::escape(c.encode_utf8(&mut [0; 4]))) }
    }
    out
}

/// Значение параметра: пробел — плюсом.
fn escape_query(s: &str) -> String {
    ts_client::escape(s).replace("%20", "+")
}

/// Адрес сервера, каким его видит помощник. За обратным прокси — тот, который назвал прокси.
pub fn server(r: &Request, port: u16) -> String {
    let first = |k: &str| r.header(k).and_then(|v| v.split(',').next()).map(str::trim).filter(|v| !v.is_empty());
    let scheme = if first("X-Forwarded-Proto").is_some_and(|p| p.eq_ignore_ascii_case("https")) || r.secure { "https" } else { "http" };
    match first("X-Forwarded-Host").or(first("Host")) {
        Some(host) => format!("{scheme}://{host}"),
        None => format!("http://127.0.0.1:{port}"),
    }
}

pub fn play(server: &str, hash: &str, path: &str, file: i64) -> String {
    let name = Some(base(path)).filter(|n| !n.is_empty()).unwrap_or("file");
    format!("{server}/stream/{}?link={hash}&index={file}&play", escape_path(name))
}

pub fn short_play(server: &str, hash: &str, file: i64) -> String {
    format!("{server}/play/{hash}/{file}")
}

/// Плейлист раздачи; без хеша — всех раздач или одного вида.
pub fn playlist(server: &str, hash: &str, category: &str) -> String {
    match (hash, category) {
        ("", "") => format!("{server}/playlistall/all.m3u"),
        ("", c) => format!("{server}/playlistall/all.m3u?category={}", escape_query(c)),
        (h, _) => format!("{server}/playlist?hash={}", escape_query(h)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        for (p, want) in
            [("a/b.MKV", "video/*"), ("a.mp2", "video/*"), ("a.flac", "audio/*"), ("a.srt", "*/*"), ("mkv", "*/*"), ("a.mkv/b", "*/*")]
        {
            assert_eq!(mime(p), want, "{p}");
        }
    }

    #[test]
    fn addresses() {
        assert_eq!(play("http://a", "h", "x/a b+(1)/ё;.mkv", 2), "http://a/stream/%D1%91%3B.mkv?link=h&index=2&play");
        assert_eq!(escape_path("a b+(1)&=:@$,/?#%"), "a%20b+%281%29&=:@$%2C%2F%3F%23%25");
        assert_eq!(playlist("http://a", "", "a b&/~*"), "http://a/playlistall/all.m3u?category=a+b%26%2F~%2A");
        assert_eq!((playlist("s", "", ""), playlist("s", "x y", "tv")), ("s/playlistall/all.m3u".into(), "s/playlist?hash=x+y".into()));
    }
}
