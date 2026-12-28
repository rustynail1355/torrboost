//! Ссылка от человека: хеш, magnet или адрес .torrent. Пределы — как у TorrServer: Jackett сам ждёт трекер
//! десятки секунд, а вместо файла может прислать перенаправление на magnet.

use crate::api::{refusal, source, torrent_file};
use crate::find::{Answer, Ask, Fail, Net, Road, Trust, get_once, public};
use crate::proxy::{Proxy, Wait, base64};
use crate::torrent;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ts_client::Url;
use ts_contract as api;
use ts_contract::{Error, Result};

/// На всё вместе с перенаправлениями. Пульт ждёт 90 с и после этого считает сервер зависшим.
const TIME: Duration = Duration::from_secs(60);
/// Описание раздачи на миллион кусков — 20 МБ. Столько же берёт и загрузка файла со страницы.
const FILE: usize = 32 << 20;
const MOVES: usize = 10;

/// Не ведёт ли ссылка на сам сервер, проверяет сервер. За .torrent ходим той же дорогой, что и к трекерам: `set` —
/// настройки с прокси и внешним адресом. Без них в сеть лучше не ходить.
pub fn link(s: &str, set: Option<&api::Settings>) -> Result<api::Source> {
    let proxy = set.and_then(|s| s.proxy.as_ref());
    if s.starts_with("magnet:") {
        return torrent::magnet(s).map(source).ok_or(Error::BadLink);
    }
    if let Some(ih) = torrent::hash(s) {
        return Ok(source(torrent::Source { ih, name: String::new(), trackers: vec![], peers: vec![], info: vec![] }));
    }
    let url = Url::new(s).ok_or(Error::BadLink)?;
    if let Some(why) = refusal(proxy) {
        return Err(Error::Unsupported(why));
    }
    let road = Road { proxy: proxy.and_then(Proxy::new).map(Arc::new), public: set.map(public).unwrap_or_default(), ..Road::default() };
    let host = url.host.clone();
    open(url, &road, TIME).map_err(|why| {
        // Приложения показывают только код 400, поэтому причина нужна и в журнале. Ссылки там быть не должно.
        crate::log!("файл .torrent с {host} не получен: {why}");
        Error::Link(why)
    })
}

fn open(mut url: Url, road: &Road, time: Duration) -> std::result::Result<api::Source, String> {
    let wait = Wait { till: Instant::now() + time, silence: time };
    let mut trust = Trust::User;
    for _ in 0..=MOVES {
        let pass = url.auth.as_ref().map(|a| format!("Authorization: Basic {}\r\n", base64(a))).unwrap_or_default();
        let headers = format!("Accept-Encoding: gzip\r\nConnection: close\r\n{pass}");
        let net = Net { own_port: 0, v6: true };
        let ask = Ask { net, trust, max: FILE, wait, v6: None, tries: 4, version: "1.1", headers: &headers };
        let (got, far) = get_once(&url.text(), road, &ask).map_err(|e| e.to_string())?;
        if far {
            trust = Trust::Web; // как в `ts_client`: раз ответил интернет, домой цепочка уже не вернётся
        }
        match got {
            Answer::Body(b) => return torrent_file(&b).map_err(|_| "the site sent something else, not a .torrent file".into()),
            Answer::Moved(to) if to.get(..7).is_some_and(|m| m.eq_ignore_ascii_case("magnet:")) => {
                let to = format!("magnet:{}", &to[7..]);
                let fine = Some(to).filter(|t| !t.contains(char::is_control));
                return fine.and_then(|t| torrent::magnet(&t)).map(source).ok_or("the site sent a wrong magnet link".into());
            }
            Answer::Moved(to) => url = url.join(&to).ok_or(Fail::Address.to_string())?,
        }
    }
    Err(Fail::Moves.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    fn file() -> Vec<u8> {
        [&b"d8:announce11:http://tr/a4:infod6:lengthi5e4:name1:x12:piece lengthi16384e6:pieces20:"[..], &[7; 20], b"ee"].concat()
    }

    fn ok(headers: &str, body: &[u8]) -> Vec<u8> {
        [format!("HTTP/1.1 200 OK\r\n{headers}\r\n").as_bytes(), body].concat()
    }

    fn moved(to: &str) -> Vec<u8> {
        format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\n\r\n").into_bytes()
    }

    /// Отвечает по очереди; `hold` — соединение после ответа не закрывает.
    fn server(answers: Vec<Vec<u8>>, hold: bool) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let mut open = vec![];
            let one = |a: Vec<u8>| {
                let mut c = l.accept().unwrap().0;
                let mut b = [0; 4000];
                let n = c.read(&mut b).unwrap();
                let _ = c.write_all(&a);
                if hold {
                    open.push(c);
                }
                String::from_utf8_lossy(&b[..n]).to_string()
            };
            answers.into_iter().map(one).collect()
        });
        (port, t)
    }

    fn ask(port: u16, path: &str, secs: u64) -> std::result::Result<api::Source, String> {
        open(Url::new(&format!("http://127.0.0.1:{port}{path}")).unwrap(), &Road::default(), Duration::from_secs(secs))
    }

    #[test]
    fn a_link_may_lead_to_a_magnet() {
        for to in [
            format!("magnet:?xt=urn:btih:{HASH}&dn=a&tr=udp%3A%2F%2F192.0.2.1%3A1337"),
            format!("magnet:?xt=urn:btih:{HASH}&dn=a&tr=udp://192.0.2.1:1337"),
            format!("MAGNET:?xt=urn:btih:{HASH}&dn=a&tr=udp://192.0.2.1:1337"),
        ] {
            let (p, _) = server(vec![moved("/next"), moved(&to)], true);
            let s = ask(p, "/dl?a=1", 5).unwrap();
            assert_eq!(
                (s.hash.to_string().as_str(), s.name.as_str(), &s.trackers[..]),
                (HASH, "a", &["udp://192.0.2.1:1337".to_string()][..])
            );
        }
        let (p, _) = server(vec![moved("magnet:?dn=a")], false);
        assert!(ask(p, "/", 5).unwrap_err().contains("magnet"));
    }

    #[test]
    fn redirects_of_every_kind() {
        let done = || ok("", &file());
        let to = ["b?u=http://a/", "/c?u=http://a/", "?d", "/русское имя#x"].map(moved);
        let (p, t) = server(to.into_iter().chain([done()]).collect(), false);
        assert_eq!(ask(p, "/x/a", 5).unwrap().name, "x");
        let paths: Vec<_> = t.join().unwrap().iter().map(|r| r.split(' ').nth(1).unwrap().to_string()).collect();
        assert_eq!(paths[..4], ["/x/a", "/x/b?u=http://a/", "/c?u=http://a/", "/c?d"]);
        assert!(paths[4].starts_with("/%D1%80") && paths[4].ends_with("%D1%8F"), "{}", paths[4]);
        let (p, _) = server((0..=MOVES).map(|_| moved("/again")).collect(), false);
        assert_eq!(ask(p, "/", 5).unwrap_err(), Fail::Moves.to_string());
    }

    /// Сайт из интернета перенаправляет на домашнее устройство. Сайт здесь — имя за прокси: напрямую 127.0.0.1 сам домашний.
    #[test]
    fn a_site_does_not_lead_home() {
        let by_proxy = |to: Vec<Vec<u8>>| {
            let (p, _) = server(to, false);
            let (socks, n) = crate::proxy::tests::socks5();
            let proxy = Proxy::new(&api::Proxy { url: format!("socks5://127.0.0.1:{socks}"), mode: api::ProxyMode::All });
            let road = Road { proxy: proxy.map(Arc::new), ..Road::default() };
            let got = open(Url::new(&format!("http://tracker.test:{p}/a")).unwrap(), &road, Duration::from_secs(5));
            (got.map(|s| s.name), n.load(std::sync::atomic::Ordering::Relaxed))
        };
        let (home, _) = server(vec![ok("", &file())], false);
        let lead = moved(&format!("http://127.0.0.1:{home}/x"));
        assert_eq!(by_proxy(vec![moved("/b"), lead]), (Err(Fail::Refused.to_string()), 2), "к домашнему не ходили");
        assert_eq!(by_proxy(vec![moved("/b"), ok("", &file())]), (Ok("x".into()), 2));
    }

    #[test]
    fn packed_and_chunked_answers() {
        let mut z = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        z.write_all(&file()).unwrap();
        let packed = z.finish().unwrap();
        let part = |b: &[u8]| [format!("{:x}\r\n", b.len()).as_bytes(), b, b"\r\n"].concat();
        let chunks = |b: &[u8]| [&part(&b[..9])[..], &part(&b[9..]), b"0\r\nX: y\r\n\r\n"].concat();
        let early =
            [&b"HTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n"[..], &ok(&format!("Content-Length: {}\r\n", file().len()), &file())]
                .concat();
        let all = vec![
            ok(&format!("Content-Encoding: gzip\r\nContent-Length: {}\r\n", packed.len()), &packed),
            ok("Transfer-Encoding: chunked\r\n", &chunks(&file())),
            ok("Transfer-Encoding: chunked\r\nContent-Encoding: gzip\r\n", &chunks(&packed)),
            early,
        ];
        let n = all.len();
        // Соединение остаётся открытым: конец ответа виден и без этого.
        let (p, t) = server(all, true);
        let start = Instant::now();
        for i in 0..n {
            assert_eq!(ask(p, "/", 20).map(|s| s.name), Ok("x".into()), "ответ {i}");
        }
        assert!(start.elapsed() < Duration::from_secs(10));
        let first = &t.join().unwrap()[0];
        assert!(
            first.contains(" HTTP/1.1\r\n")
                && first.contains("\r\nAccept-Encoding: gzip\r\n")
                && first.contains("\r\nConnection: close\r\n")
        );
    }

    #[test]
    fn a_password_in_the_link_stays_with_its_site() {
        let (other, far) = server(vec![ok("", &file())], false);
        let (p, near) = server(vec![moved("/b"), moved(&format!("http://127.0.0.1:{other}/c"))], false);
        let url = Url::new(&format!("http://me:p%40ss@127.0.0.1:{p}/a")).unwrap();
        assert!(open(url, &Road::default(), Duration::from_secs(5)).is_ok());
        assert!(near.join().unwrap().iter().all(|r| r.contains("\r\nAuthorization: Basic bWU6cEBzcw==\r\n")));
        assert!(!far.join().unwrap()[0].contains("Authorization"));
    }

    #[test]
    fn the_reason_is_told() {
        let long = ok(&format!("Content-Length: {}\r\n", FILE + 1), b"");
        let page = ok("", b"<html>login</html>");
        let all = vec![
            b"HTTP/1.1 404 Not Found\r\n\r\n".to_vec(),
            long,
            page,
            ok("Content-Length: 500\r\n", b"d"),
            b"HTTP/1.1 304 X\r\n\r\n".to_vec(),
        ];
        let (p, _) = server(all, false);
        let why = [(); 5].map(|()| ask(p, "/?key=secret", 5).unwrap_err());
        assert_eq!(why[0], "the site answered 404 Not Found");
        assert_eq!(why[1], Fail::Long.to_string());
        assert!(why[2].contains("not a .torrent"));
        assert_eq!(why[3], Fail::Broken.to_string());
        assert_eq!(why[4], "the site answered 304 X");
        assert!(why.iter().all(|w| !w.contains("secret")));
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        assert_eq!(ask(free, "/", 5).unwrap_err(), Fail::NoAnswer.to_string());
        assert!(matches!(link("не ссылка", None), Err(Error::BadLink)));
    }

    /// Срок общий: сервер, который шлёт по байту, его не продлевает.
    #[test]
    fn a_dripping_site_does_not_hold() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut c = l.accept().unwrap().0;
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n");
            while c.write_all(b"d").is_ok() {
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let start = Instant::now();
        assert_eq!(ask(p, "/", 1).unwrap_err(), Fail::Slow.to_string());
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
