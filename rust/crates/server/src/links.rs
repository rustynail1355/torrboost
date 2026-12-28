//! Ссылка от приложения: хеш, magnet, адрес .torrent, `torrs://`.

use crate::app::error;
use crate::library::Card;
use crate::{own, torrs};
use ts_contract::{Hash, Settings, Source};
use ts_http::Response;

/// Разбирает ссылку; карточка заполнена тем, что было в самой ссылке. `bare` — принять и
/// `torrs` без приставки, как это делает `/stream`. Адреса, ведущие на этот же сервер,
/// отбрасываются; качалка обязана проверять то же сама: `Settings::own_port`.
pub fn read(link: &str, port: u16, bare: bool, set: Option<&Settings>) -> Result<(Source, Card), Response> {
    if link.starts_with("torrs://") || bare && link.len() > 45 && torrs::is_base62(link) {
        let t = torrs::unpack(link).map_err(|e| error(400, &format!("error parse torrshash: {e}")))?;
        let card = Card { title: t.title.clone(), poster: t.poster, category: t.category, ..Card::default() };
        let src = Source { hash: t.hash, name: t.title, trackers: t.trackers, peers: vec![], info: vec![] };
        return Ok((clean(src, port), card));
    }
    // Перевод строки дописал бы к запросу качалки второй, чужой. Пробел в названии — обычное дело.
    if link.contains(char::is_control) {
        return Err(error(400, "error parse link: wrong symbol"));
    }
    // У magnet адреса трекеров внутри: их проверит `clean`, когда они разобраны.
    let mut link = link.to_string();
    if ["http://", "https://"].iter().any(|s| link.get(..s.len()).is_some_and(|l| l.eq_ignore_ascii_case(s))) {
        if own::points_here(&link, port) {
            return Err(error(400, "error parse link: it points to this server"));
        }
        let (scheme, rest) = link.split_once(':').unwrap_or_default();
        link = format!("{}:{}", scheme.to_ascii_lowercase(), rest.replace(' ', "%20"));
    }
    let src = ts_engine::link(&link, set).map_err(|e| error(400, &format!("error parse link: {e}")))?;
    Ok((clean(src, port), Card::default()))
}

/// Больше трекеров качалка не спрашивает.
const TRACKERS: usize = 40;
/// Столько трекеров с портом сервера проверяем: каждый может стоить долгого запроса DNS.
const SUSPECTS: usize = 3;

/// Трекер на адресе самого сервера управлял бы сервером его же руками, а перевод строки в
/// адресе дописал бы к запросу качалки второй, чужой.
pub fn clean(mut src: Source, port: u16) -> Source {
    src.trackers.retain(|t| !t.contains(|c: char| c.is_control() || c == ' '));
    src.trackers.truncate(TRACKERS);
    let mut suspects = 0;
    src.trackers.retain(|t| {
        let same = own::port(t).is_none_or(|p| p == port);
        suspects += usize::from(same);
        !same || suspects <= SUSPECTS && !own::points_here(t, port)
    });
    src
}

/// Хеш, который назвало приложение: 40 знаков или 32, как в старых magnet.
pub fn hash(s: &str) -> Option<Hash> {
    match s.len() {
        40 => s.parse().ok(),
        // Только знаки base32: всё остальное качалка сочла бы адресом и пошла бы по нему в сеть.
        32 if s.bytes().all(|c| c.is_ascii_alphabetic() || (b'2'..=b'7').contains(&c)) => ts_engine::link(s, None).ok().map(|s| s.hash),
        _ => None,
    }
}

/// Название из magnet, как его чистит TorrServer.
pub fn title(name: &str) -> String {
    name.replace("rutor.info", "").replace('_', " ").trim_matches(' ').into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trackers() {
        let own = "http://127.0.0.1:8090/x".to_string();
        let bad = "http://a/ HTTP/1.1\r\nHost: b\r\n\r\nPOST /c".to_string();
        let mut l = vec![own, bad, "http://192.0.2.1/a".into()];
        l.extend((0..100).map(|i| format!("udp://192.0.2.1:{i}")));
        let s = clean(Source { hash: Hash([0; 20]), name: String::new(), trackers: l, peers: vec![], info: vec![] }, 8090);
        assert_eq!((s.trackers.len(), s.trackers[0].as_str()), (TRACKERS - 1, "http://192.0.2.1/a"));
    }

    #[test]
    fn many_own_port_names() {
        let l = (0..40).map(|i| format!("http://192.0.2.{i}:8090/a")).collect();
        let s = clean(Source { hash: Hash([0; 20]), name: String::new(), trackers: l, peers: vec![], info: vec![] }, 8090);
        assert_eq!(s.trackers.len(), SUSPECTS);
    }

    #[test]
    fn links() {
        let h = "ab".repeat(20);
        let code = |l: &str| read(l, 8090, true, None).map(|(s, _)| s.trackers).map_err(|r| r.code);
        assert_eq!(code(&format!("magnet:?xt=urn:btih:{h}&tr=udp://192.0.2.1:1337&dn=X")).unwrap(), ["udp://192.0.2.1:1337"]);
        assert_eq!(code(&format!("magnet:?xt=urn:btih:{h}&tr=http://127.0.0.1:8090/shutdown")).unwrap(), Vec::<String>::new());
        // каждый трекер проверяется сам: свой адрес и перевод строки выбрасывают только его
        let many = "&tr=http%3A%2F%2F127.0.0.1%3A8090%2Fshutdown&tr=http://192.0.2.1/a%0D%0AX&tr=http://192.0.2.1:8090/b&dn=a b";
        assert_eq!(
            code(&format!("magnet:?xt=urn:btih:{h}&tr=udp://192.0.2.1:1337{many}")).unwrap(),
            ["udp://192.0.2.1:1337", "http://192.0.2.1:8090/b"]
        );
        assert_eq!(code(&format!("magnet:?xt=urn:btih:{h}&dn=a\r\nb")), Err(400));
        for l in ["http://192.0.2.1/ HTTP/1.1\r\nHost: a\r\n\r\nPOST /", "HTTP://127.0.0.1:8090/shutdown", "file:///etc/hostname", "щ"] {
            assert_eq!(code(l), Err(400), "{l:?}");
        }
    }

    #[test]
    fn names() {
        assert_eq!(title(" rutor.info_Фильм_2024 "), "Фильм 2024");
        assert!(hash("http://127.0.0.1:008090/shutdown").is_none() && hash(&"a".repeat(32)).is_some());
        assert!(hash("zz").is_none() && hash(&"щ".repeat(16)).is_none() && hash(&"ab".repeat(20)).is_some());
    }
}
