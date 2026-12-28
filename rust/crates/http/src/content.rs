//! Отдача файла по частям: `Range`, `If-Range`, `If-None-Match` и остальные условия, в том же
//! порядке, что `http.ServeContent` в Go: на него опираются плееры.

use crate::message::{Body, Request, Response, Source};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub struct Meta {
    pub len: u64,
    /// В кавычках, как в заголовке.
    pub etag: String,
    /// Секунды Unix; 0 — неизвестно.
    pub modified: u64,
}

/// Дополняет `resp` кодом, частью файла и заголовками. `open` вызывается, только если тело нужно.
pub fn content<E>(r: &Request, mut resp: Response, m: &Meta, open: impl FnOnce(u64) -> Result<Box<dyn Source>, E>) -> Result<Response, E> {
    if !m.etag.is_empty() {
        resp = resp.with("ETag", m.etag.clone());
    }
    if m.modified > 0 {
        resp = resp.with("Last-Modified", httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(m.modified)));
    }
    let read = r.method == "GET" || r.method == "HEAD";
    // Заголовок с датой: `true`, если файл с тех пор не менялся.
    let same = |name: &str| {
        r.header(name).and_then(|v| httpdate::parse_http_date(v).ok()).filter(|_| m.modified > 0).map(|t| m.modified <= secs(t))
    };
    let failed = match r.header("If-Match") {
        Some(v) => !matches(v, &m.etag, false),
        None => same("If-Unmodified-Since") == Some(false),
    };
    if failed {
        resp.code = 412;
        return Ok(resp);
    }
    let known = match r.header("If-None-Match") {
        Some(v) => matches(v, &m.etag, true),
        None => read && same("If-Modified-Since") == Some(true),
    };
    if known {
        resp.code = if read { 304 } else { 412 };
        let tagged = resp.has("ETag"); // при метке дата в ответе лишняя
        resp.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type") && !(tagged && k.eq_ignore_ascii_case("last-modified")));
        return Ok(resp);
    }
    let fresh = match r.header("If-Range") {
        None => true,
        Some(v) if v.starts_with('"') => v == m.etag,
        Some(v) => httpdate::parse_http_date(v).is_ok_and(|t| m.modified > 0 && secs(t) == m.modified),
    };
    let (from, len) = match r.header("Range").filter(|_| fresh).map(|v| range(v, m.len)) {
        Some(Range::Part(a, b)) => {
            resp.code = 206;
            resp = resp.with("Content-Range", format!("bytes {a}-{}/{}", b - 1, m.len));
            (a, b - a)
        }
        Some(Range::Bad) => {
            // Ошибка — уже не файл: метка и дата файла к ней не относятся, остальное остаётся.
            resp.headers
                .retain(|(k, _)| !["etag", "last-modified", "content-encoding", "cache-control"].iter().any(|x| k.eq_ignore_ascii_case(x)));
            resp.code = 416;
            return Ok(resp
                .with("Accept-Ranges", "bytes")
                .with("Content-Range", format!("bytes */{}", m.len))
                .with("Content-Type", "text/plain; charset=utf-8")
                .with("X-Content-Type-Options", "nosniff")
                .bytes(b"invalid range: failed to overlap\n".to_vec()));
        }
        _ => (0, m.len),
    };
    resp = resp.with("Accept-Ranges", "bytes").with("Content-Length", len.to_string());
    if r.method != "HEAD" && len > 0 {
        resp.body = Body::Stream { len, source: open(from)? };
    }
    Ok(resp)
}

fn secs(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn matches(list: &str, etag: &str, weak: bool) -> bool {
    let bare = |s: &str| if weak { s.trim_start_matches("W/").to_string() } else { s.to_string() };
    list.trim() == "*" || !etag.is_empty() && list.split(',').any(|t| bare(t.trim()) == bare(etag))
}

#[derive(Debug, PartialEq)]
enum Range {
    /// С какого места и до какого, конец не входит.
    Part(u64, u64),
    /// Весь файл. Сюда же — несколько частей сразу: их можно не поддерживать (RFC 9110, 14.2).
    All,
    Bad,
}

fn range(v: &str, len: u64) -> Range {
    let Some(v) = v.strip_prefix("bytes=") else { return Range::Bad };
    let mut parts = v.split(',').map(str::trim).filter(|p| !p.is_empty());
    let (Some(v), None) = (parts.next(), parts.next()) else { return Range::All };
    if len == 0 {
        return Range::All;
    }
    let Some((a, b)) = v.split_once('-').map(|(a, b)| (a.trim(), b.trim())) else { return Range::Bad };
    let num = |s: &str| s.bytes().all(|c| c.is_ascii_digit()).then(|| s.parse().unwrap_or(u64::MAX));
    match (a.is_empty(), b.is_empty()) {
        (true, true) => Range::Bad,
        (true, false) => match num(b) {
            Some(n) if n > 0 => Range::Part(len.saturating_sub(n), len),
            _ => Range::Bad,
        },
        (false, _) => match (num(a), if b.is_empty() { Some(u64::MAX) } else { num(b) }) {
            (Some(a), Some(b)) if a < len && a <= b => Range::Part(a, b.saturating_add(1).min(len)),
            _ => Range::Bad,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        for (v, want) in [
            ("bytes=0-", Range::Part(0, 100)),
            ("bytes=0-0", Range::Part(0, 1)),
            ("bytes=5-1000", Range::Part(5, 100)),
            ("bytes=-10", Range::Part(90, 100)),
            ("bytes=-1000", Range::Part(0, 100)),
            ("bytes=99-99999999999999999999999", Range::Part(99, 100)),
            ("bytes=1-2,4-5", Range::All),
            ("bytes=0-10,", Range::Part(0, 11)),
            ("bytes=100-", Range::Bad),
            ("bytes=7-3", Range::Bad),
            ("bytes=-0", Range::Bad),
            ("bytes=-", Range::Bad),
            ("bytes=a-b", Range::Bad),
            ("byte=0-1", Range::Bad),
        ] {
            assert_eq!(range(v, 100), want, "{v}");
        }
        assert_eq!(range("bytes=0-", 0), Range::All);
    }
}
