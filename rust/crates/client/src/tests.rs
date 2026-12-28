use super::*;
use std::io::BufRead;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::thread::JoinHandle;

/// Сервер отвечает по очереди готовыми ответами и возвращает то, что у него спросили.
fn server(answers: Vec<Vec<u8>>) -> (u16, JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let one = move |a: Vec<u8>| {
        let mut r = BufReader::new(l.accept().unwrap().0);
        let mut asked = String::new();
        while !asked.ends_with("\r\n\r\n") && r.read_line(&mut asked).unwrap() > 0 {}
        let len = asked.lines().find_map(|l| l.strip_prefix("Content-Length: ")).map_or(0, |n| n.parse().unwrap());
        let mut body = vec![0; len];
        r.read_exact(&mut body).unwrap();
        let _ = r.get_mut().write_all(&a); // от слишком длинного ответа отказываются на полуслове
        asked + &String::from_utf8(body).unwrap()
    };
    (port, std::thread::spawn(move || answers.into_iter().map(one).collect()))
}

fn get(url: &str) -> io::Result<Vec<u8>> {
    send(&Ask::get(url), Box::new(|| false))?.bytes(1000)
}

fn ok(head: &str, body: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\n{head}\r\n{body}").into()
}

#[test]
fn bodies() {
    for (answer, want) in [
        (ok("Content-Length: 3\r\n", "abcd"), Some("abc")),
        (ok("", "abc"), Some("abc")),
        (ok("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n"), Some("abcde")),
        (b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.0 200 OK\n\nab".to_vec(), Some("ab")),
        (b"HTTP/1.1 204 No Content\r\n\r\nab".to_vec(), Some("")),
        (ok("Content-Length: 9\r\n", "abc"), None),
        (ok("Content-Length: -1\r\n", "abc"), None),
        (ok("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n"), None),
        (ok("Transfer-Encoding: chunked\r\n", "3\r\nabcde\r\n0\r\n\r\n"), None),
        (ok("Transfer-Encoding: chunked\r\n", "щ\r\nabc\r\n0\r\n\r\n"), None),
        (ok("", &"x".repeat(1001)), None),
        (ok(&format!("X: {}\r\n", "x".repeat(70 << 10)), ""), None),
        (b"SSH-2.0-x\r\n\r\n".to_vec(), None),
        (vec![], None),
    ] {
        let name = String::from_utf8_lossy(&answer[..answer.len().min(80)]).to_string();
        let (p, t) = server(vec![answer]);
        let got = get(&format!("http://127.0.0.1:{p}/x"));
        assert_eq!(got.as_deref().ok(), want.map(str::as_bytes), "{name}");
        t.join().unwrap();
    }
}

#[test]
fn what_is_sent() {
    let (p, t) = server(vec![ok("", "")]);
    let url = format!("http://me:p%40ss@127.0.0.1:{p}/путь?a=b c#d");
    let ask = Ask { method: "POST", headers: &[("User-Agent", "x/1"), ("Content-Type", "t")], body: b"tail", ..Ask::get(&url) };
    send(&ask, Box::new(|| false)).unwrap();
    let asked = t.join().unwrap().remove(0);
    let want = [
        "POST /%D0%BF%D1%83%D1%82%D1%8C?a=b%20c HTTP/1.1\r\n",
        &format!("\r\nHost: 127.0.0.1:{p}\r\n"),
        "\r\nAuthorization: Basic bWU6cEBzcw==\r\n",
        "\r\nUser-Agent: x/1\r\n",
        "\r\nContent-Length: 4\r\n",
        &format!("\r\n{OWN_HEADER}: 1\r\n"),
        "\r\n\r\ntail",
    ];
    for w in want {
        assert!(asked.contains(w), "нет {w:?} в {asked:?}");
    }
    for (k, v) in [("X", "a\r\nY: b"), ("X\r\nY", "a"), ("", "a")] {
        assert!(send(&Ask { headers: &[(k, v)], ..Ask::get(&url) }, Box::new(|| false)).is_err());
    }
}

#[test]
fn redirects() {
    let moved = |to: &str| format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\n\r\n").into_bytes();
    let (other, t2) = server(vec![ok("", "far")]);
    let (p, t) = server(vec![
        moved("/b?x=1"),
        moved("c"),
        ok("", "near"),
        moved(&format!("http://localhost:{other}/z")),
        moved("file:///etc/passwd"),
    ]);
    let url = format!("http://me:secret@127.0.0.1:{p}/a/a");
    assert_eq!(get(&url).unwrap(), b"near");
    assert_eq!(get(&url).unwrap(), b"far");
    assert!(get(&url).is_err());
    let asked = t.join().unwrap();
    assert!(asked[1].starts_with("GET /b?x=1 ") && asked[2].starts_with("GET /c ") && asked[2].contains("Authorization"));
    assert!(!t2.join().unwrap()[0].contains("Authorization"), "пароль ушёл чужому серверу");
    // Ответ на POST с перенаправлением отдаём как есть, а хождение по кругу кончается.
    let (p, t) = server(vec![moved("/"); 7]);
    let url = format!("http://127.0.0.1:{p}/");
    assert_eq!(send(&Ask { method: "POST", ..Ask::get(&url) }, Box::new(|| false)).unwrap().code, 302);
    assert!(get(&url).unwrap_err().to_string().contains("redirects"));
    t.join().unwrap();
}

#[test]
fn addresses() {
    let u = |s: &str| Url::new(s).map(|u| (u.tls, u.host, u.port, u.path));
    assert_eq!(u("HTTPS://a.b"), Some((true, "a.b".into(), 443, "/".into())));
    assert_eq!(u("http://[::1]:81?x"), Some((false, "::1".into(), 81, "/?x".into())));
    for s in [
        "ftp://a",
        "a",
        "http://",
        "http://a:b:c",
        "http://a:99999",
        "http://a b",
        "http://a/\r\nX: y",
        "http://a%0d/",
        "http://[a]/",
        "http://пример/",
    ] {
        assert_eq!(u(s), None, "{s:?}");
    }
    let from = Url::new("https://a.b:81/x/y?q").unwrap();
    for (to, want) in [("//c/d", "c /d"), ("z", "a.b:81 /x/z"), ("?z", "a.b:81 /x/y?z"), ("/z?a:b", "a.b:81 /z?a:b"), ("https://c", "c /")]
    {
        let u = from.join(to).unwrap();
        assert_eq!(format!("{} {}", u.host_header(), u.path), want, "{to}");
    }
    assert!(from.join("javascript:alert(1)").is_none());
    assert_eq!(escape("Ф a&b,~"), "%D0%A4%20a%26b%2C~");
    assert_eq!(["", "a", "ab", "abc"].map(|s| url::base64(s.as_bytes())), ["", "YQ==", "YWI=", "YWJj"]);
}

#[test]
fn only_home() {
    for (ip, want) in
        [("192.168.1.1", true), ("100.64.0.1", true), ("::ffff:10.0.0.1", true), ("fd00::1", true), ("64:ff9b::c0a8:101", true)]
            .into_iter()
            .chain([("9.9.9.9", false), ("100.128.0.1", false), ("2001:db8::1", false)])
    {
        assert_eq!(home(ip.parse().unwrap()), want, "{ip}");
    }
    let (p, t) = server(vec![ok("", "home")]);
    let ask = |url: &str| send(&Ask { home_only: true, ..Ask::get(url) }, Box::new(|| false)).map(|r| r.bytes(9).unwrap());
    for u in ["http://9.9.9.9/", "http://example.com/", "http://127.1/", "http://0x7f000001/"] {
        assert!(ask(u).unwrap_err().to_string().contains("proxy"), "{u}");
    }
    assert_eq!(ask(&format!("http://localhost:{p}/")).unwrap(), b"home");
    t.join().unwrap();
    // Из интернета домой по перенаправлению не попасть: такой адрес просто не подходит.
    let url = Url::new("http://127.0.0.1:1/").unwrap();
    let soon = Duration::from_secs(5);
    let r = Wire::open(&url.host, url.port, Some(Instant::now() + soon), soon, |ip| !home(ip), false, Box::new(|| false));
    assert!(r.err().unwrap().to_string().contains("not allowed"));
}

/// Домашний сервер под любым именем: решает адрес, с которым соединяемся. Перенаправление из интернета
/// домой проверяет `rust/tests/msx.py`: здесь адреса из интернета взять негде.
#[test]
fn only_web() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    for host in ["127.0.0.1", "localhost", "0.0.0.0", "[::ffff:127.0.0.1]"] {
        let e = send(&Ask { web_only: true, ..Ask::get(&format!("http://{host}:{p}/")) }, Box::new(|| false)).err().unwrap();
        assert!(e.to_string().contains("not allowed"), "{host}: {e}");
    }
    l.set_nonblocking(true).unwrap();
    assert!(l.accept().is_err(), "соединения не было вовсе");
}

/// Домашнее устройство с обычным адресом IPv6 — тоже дом. Настоящий такой адрес в тесте взять негде, проверяем само сравнение.
#[test]
fn neighbours_by_ipv6() {
    let same = |a: &str, b: &str| same_net(a.parse().unwrap(), b.parse().unwrap());
    assert!(same("2001:db8:1:2::7", "2001:db8:1:2:9::9") && !same("2001:db8:1:2::7", "2001:db8:1:3::7"));
    assert!(["9.9.9.9", "::ffff:9.9.9.9"].iter().all(|ip| !near(ip.parse().unwrap())), "IPv4 соседом по IPv6 не бывает");
    assert!(near("::1".parse().unwrap()));
}

#[test]
fn stops_quickly() {
    // Сервер принял соединение и молчит.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}/?apikey=secret", l.local_addr().unwrap().port());
    let asked = Arc::new(AtomicUsize::new(0));
    let n = asked.clone();
    let t = Instant::now();
    let e = send(&Ask::get(&url), Box::new(move || n.fetch_add(1, SeqCst) >= 2)).err().unwrap();
    assert!(e.kind() == io::ErrorKind::ConnectionAborted && t.elapsed() < Duration::from_secs(4), "{e} {:?}", t.elapsed());
    assert!(asked.load(SeqCst) < 10);
    let t = Instant::now();
    let e = send(&Ask { silence: Duration::from_millis(500), ..Ask::get(&url) }, Box::new(|| false)).err().unwrap();
    assert!(e.kind() == io::ErrorKind::TimedOut && t.elapsed() < Duration::from_secs(4) && !e.to_string().contains("secret"), "{e}");
}

/// Сервер шлёт понемногу, но без конца: `stop` и общий срок действуют и тогда.
#[test]
fn stops_a_trickle() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        for _ in 0..2 {
            let mut c = l.accept().unwrap().0;
            let _ = c.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
            while c.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    });
    let t0 = Instant::now();
    let far = |ms| move || t0.elapsed() > Duration::from_millis(ms);
    let e = send(&Ask { time: Duration::MAX, ..Ask::get(&url) }, Box::new(far(700))).unwrap().bytes(1 << 20).unwrap_err();
    assert!(e.kind() == io::ErrorKind::ConnectionAborted && t0.elapsed() < Duration::from_secs(4), "{e}");
    let t0 = Instant::now();
    let e = send(&Ask { time: Duration::from_millis(700), ..Ask::get(&url) }, Box::new(|| false)).unwrap().bytes(1 << 20).unwrap_err();
    assert!(e.kind() == io::ErrorKind::TimedOut && t0.elapsed() < Duration::from_secs(4), "{e}");
    t.join().unwrap();
}

/// Большой запрос медленному читателю доходит целиком.
#[test]
fn long_body() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let body: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
    let want = body.clone();
    let t = std::thread::spawn(move || {
        let mut c = BufReader::new(l.accept().unwrap().0);
        let mut s = String::new();
        while !s.ends_with("\r\n\r\n") {
            c.read_line(&mut s).unwrap();
        }
        std::thread::sleep(Duration::from_millis(700));
        let mut got = vec![0; want.len()];
        c.read_exact(&mut got).unwrap();
        c.get_mut().write_all(b"HTTP/1.1 200 OK\r\n\r\nok").unwrap();
        got == want
    });
    let r = send(&Ask { method: "POST", body: &body, ..Ask::get(&url) }, Box::new(|| false)).unwrap();
    assert!(r.bytes(9).unwrap() == b"ok" && t.join().unwrap());
}

#[test]
fn body_from_a_reader() {
    let (port, t) = server(vec![ok("", "1")]);
    let url = format!("http://127.0.0.1:{port}/");
    let ask = Ask { method: "POST", body: b"head ", ..Ask::get(&url) };
    let mut body = (&b"mid"[..]).chain(&b"dle"[..]).chain(&b" extra"[..]);
    let answer = Duration::from_secs(5);
    let mut long = Long { from: &mut body, left: 6, answer };
    assert_eq!(send_from(&ask, &mut long, Box::new(|| false)).unwrap().bytes(9).unwrap(), b"1");
    let asked = t.join().unwrap().remove(0);
    assert!(asked.contains("Content-Length: 11\r\n") && asked.ends_with("\r\n\r\nhead middle"), "{asked}");
    // короче обещанного — ошибка, а не вечное ожидание; у GET тела нет
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let mut long = Long { from: &mut &b"ab"[..], left: 3, answer };
    let e = send_from(&Ask { method: "POST", ..Ask::get(&url) }, &mut long, Box::new(|| false)).err().unwrap();
    assert_eq!(e.to_string(), "the body is shorter than promised");
    assert!(send_from(&Ask::get(&url), &mut Long { from: &mut &b"ab"[..], left: 2, answer }, Box::new(|| false)).is_err());
}

/// Видно, дошёл ли запрос целиком, а отказ посреди тела не теряется.
#[test]
fn long_body_is_refused() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let head = |c: &mut BufReader<TcpStream>| {
            let mut s = String::new();
            while !s.ends_with("\r\n\r\n") {
                c.read_line(&mut s).unwrap();
            }
        };
        // Отказал и больше не читает: отправка упирается в полный приёмник.
        let mut deaf = BufReader::new(l.accept().unwrap().0);
        head(&mut deaf);
        deaf.get_mut().write_all(b"HTTP/1.1 413 Too Large\r\nContent-Length: 2\r\n\r\nno").unwrap();
        // Прочитал всё и молчит.
        let mut mute = BufReader::new(l.accept().unwrap().0);
        head(&mut mute);
        mute.read_exact(&mut [0; 5]).unwrap();
        // Молчит, не дочитав.
        let mut busy = BufReader::new(l.accept().unwrap().0);
        head(&mut busy);
        std::thread::sleep(Duration::from_secs(8));
        drop((deaf, mute));
    });
    let ask = Ask { method: "POST", silence: Duration::from_millis(500), time: Duration::MAX, ..Ask::get(&url) };
    let ask_long = |left, answer| {
        let mut from = io::repeat(7);
        let mut long = Long { from: &mut from, left, answer };
        let t = Instant::now();
        let r = send_from(&ask, &mut long, Box::new(|| false)).map(|r| (r.code, r.bytes(9).unwrap()));
        (r, long.left, t.elapsed())
    };
    let far = Duration::from_secs(60);
    let (r, left, _) = ask_long(1 << 30, far);
    assert!(left > 0 && r.unwrap() == (413, b"no".to_vec()));
    let (r, left, time) = ask_long(5, Duration::from_millis(1500));
    assert!(r.unwrap_err().kind() == io::ErrorKind::TimedOut && left == 0 && time >= Duration::from_millis(1400), "{time:?}");
    let (r, left, time) = ask_long(1 << 30, far);
    assert!(r.unwrap_err().kind() == io::ErrorKind::TimedOut && left > 0 && time < Duration::from_secs(8), "{time:?}");
    t.join().unwrap();
}

#[test]
fn https_needs_a_real_certificate() {
    // Свой сертификат сервера никто не подписывал: соединение должно сорваться, а не пройти молча.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("https://127.0.0.1:{}/", l.local_addr().unwrap().port());
    let t = std::thread::spawn(move || {
        let (mut c, mut b) = (l.accept().unwrap().0, [0; 2000]);
        let n = c.read(&mut b).unwrap();
        c.write_all(b"\x15\x03\x03\0\x02\x02\x28").unwrap();
        (n, b[0], b[1])
    });
    assert!(get(&url).is_err());
    let (n, a, b) = t.join().unwrap();
    assert!(n > 100 && (a, b) == (0x16, 3), "шифрования не было");
}

/// Настоящий сайт с настоящим сертификатом; нужен интернет: `cargo test -p ts-client -- --ignored`.
#[test]
#[ignore]
fn real_site() {
    let ask = Ask { home_only: false, ..Ask::get("https://raw.githubusercontent.com/YouROK/TorrServer/master/README.md") };
    let r = send(&ask, Box::new(|| false)).unwrap();
    assert!(r.code == 200 && r.bytes(1 << 20).unwrap().len() > 1000);
    assert!(send(&Ask::get("https://self-signed.badssl.com/"), Box::new(|| false)).is_err());
}

/// Имя сервера узнаёт прокси, а запрос доходит до сервера целиком.
#[test]
fn through_a_proxy() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy = crate::Socks::new(&format!("me:pw@127.0.0.1:{}", l.local_addr().unwrap().port())).unwrap();
    let run = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut read = |n: usize, answer: &[u8]| {
            let mut b = vec![0; n];
            s.read_exact(&mut b).unwrap();
            s.write_all(answer).unwrap();
            b
        };
        assert_eq!(read(4, &[5, 2]), [5, 2, 0, 2]);
        assert_eq!(read(7, &[1, 0]), b"\x01\x02me\x02pw");
        assert_eq!(read(20, &[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]), b"\x05\x01\x00\x03\x0dhost.internet\x00\x50"[..20]);
        let mut head = vec![];
        while !head.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            s.read_exact(&mut b).unwrap();
            head.push(b[0]);
        }
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
        String::from_utf8(head).unwrap()
    });
    // В сеть выходит прокси, поэтому запрет ходить мимо него не мешает.
    let ask = Ask { socks: Some(&proxy), home_only: true, ..Ask::get("http://host.internet/a") };
    assert_eq!(send(&ask, Box::new(|| false)).unwrap().bytes(9).unwrap(), b"ok");
    let head = run.join().unwrap();
    assert!(head.starts_with("GET /a HTTP/1.1\r\nHost: host.internet\r\n"), "{head}");
    assert!(send(&Ask { web_only: true, ..ask }, Box::new(|| false)).is_err());
}
