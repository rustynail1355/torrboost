//! Загрузка базы: один GET по http. Перенаправлениям не следуем нарочно: ответ не зашифрован,
//! и подменивший его направил бы нас на адреса домашней сети, в том числе на сам сервер.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use ts_contract::OWN_HEADER;

const CONNECT: Duration = Duration::from_secs(30);
/// Столько ждём, если сайт замолчал посреди ответа.
const SILENCE: Duration = Duration::from_secs(60);
/// На всё вместе: по байту в минуту сайт не должен держать нас вечно.
const WHOLE: Duration = Duration::from_secs(3 * 60 * 60);
const HEAD_MAX: u64 = 16 << 10;

pub enum Reply {
    /// База на сайте та же, что у нас.
    Same,
    New {
        etag: String,
        body: Body,
    },
}

pub struct Body {
    from: BufReader<Timed>,
    left: Option<u64>,
}

struct Timed {
    s: TcpStream,
    until: Instant,
}

impl Read for Timed {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if Instant::now() > self.until { Err(io::ErrorKind::TimedOut.into()) } else { self.s.read(out) }
    }
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// `site` — имя с портом. `opened` получает соединение: закрыв его, загрузку прерывают.
pub fn get(site: &str, path: &str, etag: &str, opened: impl FnOnce(TcpStream) -> io::Result<()>) -> io::Result<Reply> {
    let until = Instant::now() + WHOLE;
    let mut last = bad("у сайта нет адреса");
    let mut s = None;
    for a in ts_names::find_at(site)? {
        match TcpStream::connect_timeout(&a, CONNECT) {
            Ok(c) => {
                s = Some(c);
                break;
            }
            Err(e) => last = e,
        }
    }
    let mut s = s.ok_or(last)?;
    opened(s.try_clone()?)?;
    s.set_read_timeout(Some(SILENCE))?;
    s.set_write_timeout(Some(CONNECT))?;
    let host = site.strip_suffix(":80").unwrap_or(site);
    let known = if etag.is_empty() { String::new() } else { format!("If-None-Match: {etag}\r\n") };
    // HTTP/1.0: ответ придёт сплошным, без разбивки на куски.
    s.write_all(format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: TorrServer\r\n{OWN_HEADER}: 1\r\n{known}\r\n").as_bytes())?;

    let mut from = BufReader::with_capacity(64 << 10, Timed { s, until });
    let mut head = (&mut from).take(HEAD_MAX);
    let mut line = || {
        let mut b = vec![];
        head.read_until(b'\n', &mut b)?;
        if b.pop() != Some(b'\n') {
            return Err(bad("ответ сайта обрывается или слишком длинный"));
        }
        Ok(String::from_utf8_lossy(&b).trim_end().to_string())
    };
    let first = line()?;
    let code = first.strip_prefix("HTTP/1.").and_then(|r| r.split(' ').nth(1)).unwrap_or("");
    let (mut len, mut tag) = (None, String::new());
    loop {
        let l = line()?;
        if l.is_empty() {
            break;
        }
        let (k, v) = l.split_once(':').unwrap_or((&l, ""));
        match k.to_ascii_lowercase().as_str() {
            "content-length" => len = Some(v.trim().parse().map_err(|_| bad("неверная длина ответа"))?),
            "etag" => tag = v.trim().to_string(),
            "transfer-encoding" => return Err(bad("сайт отвечает кусками, хотя его просили этого не делать")),
            _ => {}
        }
    }
    match code {
        "304" if !etag.is_empty() => Ok(Reply::Same),
        "200" => Ok(Reply::New { etag: tag, body: Body { from, left: len } }),
        _ => Err(bad(format!("сайт ответил {:?}", first.chars().take(80).collect::<String>()))),
    }
}

impl Read for Body {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let max = self.left.map_or(out.len(), |l| l.min(out.len() as u64) as usize);
        let n = self.from.read(&mut out[..max])?;
        if let Some(left) = &mut self.left {
            if n == 0 && max > 0 {
                return Err(bad("загрузка оборвалась"));
            }
            *left -= n as u64;
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Сайт на один запрос: отвечает `reply`, возвращает то, что у него спросили.
    fn ask(reply: &'static [u8], etag: &str) -> (io::Result<Reply>, String) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let site = l.local_addr().unwrap().to_string();
        let t = std::thread::spawn(move || {
            let mut r = BufReader::new(l.accept().unwrap().0);
            let mut asked = String::new();
            while !asked.ends_with("\r\n\r\n") {
                r.read_line(&mut asked).unwrap();
            }
            let _ = r.get_mut().write_all(reply); // от слишком длинного ответа отказываются на полуслове
            asked
        });
        let r = get(&site, "/x", etag, |_| Ok(()));
        (r, t.join().unwrap())
    }

    fn read(r: io::Result<Reply>) -> io::Result<(String, String)> {
        let Reply::New { etag, mut body } = r? else { panic!("304") };
        let mut s = String::new();
        body.read_to_string(&mut s)?;
        Ok((etag, s))
    }

    #[test]
    fn replies() {
        let (r, asked) = ask(b"HTTP/1.1 200 OK\r\nETAG: \"a\"\r\nContent-Length: 3\r\n\r\nabcd", "");
        assert_eq!(read(r).unwrap(), ("\"a\"".into(), "abc".into()));
        assert!(asked.starts_with("GET /x HTTP/1.0\r\nHost: 127.0.0.1:") && !asked.contains("If-None-Match"), "{asked}");
        let (r, asked) = ask(b"HTTP/1.1 304 Not Modified\r\n\r\n", "\"a\"");
        assert!(matches!(r, Ok(Reply::Same)) && asked.contains("\r\nIf-None-Match: \"a\"\r\n"));
        assert_eq!(read(ask(b"HTTP/1.0 200 OK\n\nabc", "").0).unwrap().1, "abc");
    }

    #[test]
    fn refuses() {
        static LONG: [u8; 20 << 10] = [b'a'; 20 << 10];
        for bad in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc"[..],
            b"HTTP/1.1 200 OK\r\nContent-Length: -1\r\n\r\nabc",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n0\r\n\r\n",
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:8090/shutdown\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nX: ",
            b"HTTP/1.1 304 Not Modified\r\n\r\n", // мы ни о чём таком не спрашивали
            b"SSH-2.0-x\r\n\r\n",
            b"",
            &LONG,
        ] {
            assert!(read(ask(bad, "").0).is_err(), "{:?}", String::from_utf8_lossy(&bad[..bad.len().min(60)]));
        }
    }
}
