//! Выход через SOCKS5. Имя сервера узнаёт сам прокси: провайдер не видит, куда мы идём.

use crate::bad;
use std::io::{self, Read, Write};

#[derive(Clone, PartialEq)]
pub struct Socks {
    pub(crate) host: String,
    pub(crate) port: u16,
    auth: Option<(String, String)>,
}

/// Пароль в журнал не попадает.
impl std::fmt::Debug for Socks {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Socks({}:{})", self.host, self.port)
    }
}

impl Socks {
    /// `адрес:порт`, `socks5://имя:пароль@адрес:порт`.
    pub fn new(s: &str) -> Option<Socks> {
        let s = s.trim();
        let rest = match s.split_once("://") {
            Some((k, rest)) if ["socks5", "socks5h"].contains(&k.to_ascii_lowercase().as_str()) => rest,
            Some(_) => return None,
            None => s,
        };
        // Разбор адреса общий; порт без указания у SOCKS свой.
        let url = crate::Url::new(&format!("http://{}", rest.trim_end_matches('/')))?;
        let place = rest.rsplit('@').next().unwrap_or("").trim_end_matches('/');
        let named = place.rsplit_once(':').is_some_and(|(_, p)| !p.contains(']'));
        let auth = match &url.auth {
            None => None,
            Some(a) => {
                let (name, password) = std::str::from_utf8(a).ok()?.split_once(':')?;
                // Длина каждого передаётся одним байтом.
                if name.len() > 255 || password.len() > 255 {
                    return None;
                }
                Some((name.into(), password.into()))
            }
        };
        (url.path == "/" && url.host.len() < 256).then_some(Socks { host: url.host, port: if named { url.port } else { 1080 }, auth })
    }

    /// Просит прокси соединить с `host:port`; дальше соединение — уже с ним.
    pub(crate) fn ask(&self, s: &mut (impl Read + Write), host: &str, port: u16) -> io::Result<()> {
        let kind: &[u8] = if self.auth.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] };
        s.write_all(kind)?;
        let mut two = [0; 2];
        s.read_exact(&mut two)?;
        match (two, &self.auth) {
            ([5, 0], _) => {}
            ([5, 2], Some((name, password))) => {
                let mut b = vec![1, name.len() as u8];
                b.extend(name.as_bytes());
                b.push(password.len() as u8);
                b.extend(password.as_bytes());
                s.write_all(&b)?;
                s.read_exact(&mut two)?;
                if two[1] != 0 {
                    return Err(bad("the proxy did not accept the password"));
                }
            }
            ([5, _], _) => return Err(bad("the proxy asks for a password")),
            _ => return Err(bad("this is not a SOCKS5 proxy")),
        }
        let len = u8::try_from(host.len()).map_err(|_| bad("wrong address"))?;
        let mut b = vec![5, 1, 0, 3, len];
        b.extend(host.as_bytes());
        b.extend(port.to_be_bytes());
        s.write_all(&b)?;
        let mut head = [0; 4];
        s.read_exact(&mut head)?;
        if head[0] != 5 || head[1] != 0 {
            return Err(bad("the proxy could not connect to the server"));
        }
        // Адрес, с которого вышел прокси, не нужен, но прочитать его надо.
        let len = match head[3] {
            1 => 4,
            4 => 16,
            3 => {
                let mut n = [0];
                s.read_exact(&mut n)?;
                n[0].into()
            }
            _ => return Err(bad("wrong answer of the proxy")),
        };
        s.read_exact(&mut vec![0; len + 2])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        answer: io::Cursor<Vec<u8>>,
        sent: Vec<u8>,
    }
    impl Read for Fake {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.answer.read(b)
        }
    }
    impl Write for Fake {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.sent.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn talk(proxy: &str, answer: &[u8]) -> (Result<(), String>, Vec<u8>, u64) {
        let mut f = Fake { answer: io::Cursor::new(answer.to_vec()), sent: vec![] };
        let r = Socks::new(proxy).unwrap().ask(&mut f, "a.b", 443).map_err(|e| e.to_string());
        (r, f.sent, f.answer.position())
    }

    #[test]
    fn addresses() {
        let s = |t: &str| Socks::new(t).map(|s| (s.host, s.port, s.auth));
        let me = Some(("me".to_string(), "p@s:s".to_string()));
        assert_eq!(s("1.2.3.4:9050"), Some(("1.2.3.4".into(), 9050, None)));
        assert_eq!(s(" socks5://proxy.lan "), Some(("proxy.lan".into(), 1080, None)));
        assert_eq!(s("SOCKS5H://me:p%40s:s@[::1]:80/"), Some(("::1".into(), 80, me)));
        for wrong in ["", "http://1.2.3.4:1", "1.2.3.4:x", "socks5://", "a/b", &format!("{}:x@a:1", "n".repeat(256))] {
            assert_eq!(s(wrong), None, "{wrong}");
        }
        assert!(!format!("{:?}", Socks::new("me:secret@a:1").unwrap()).contains("secret"));
    }

    #[test]
    fn talks() {
        let ask = [5, 1, 0, 3, 3, b'a', b'.', b'b', 1, 187];
        let ok = [5, 0, 5, 0, 0, 1, 1, 2, 3, 4, 0, 80, b'!'];
        let (r, sent, read) = talk("p:1", &ok);
        assert_eq!((r, sent, read), (Ok(()), [&[5, 1, 0][..], &ask].concat(), 12), "лишнего не прочитано");
        let (r, sent, _) = talk("me:pw@p:1", &[5, 2, 1, 0, 5, 0, 0, 3, 2, b'x', b'y', 0, 80]);
        assert_eq!((r, sent), (Ok(()), [&[5, 2, 0, 2, 1, 2, b'm', b'e', 2, b'p', b'w'][..], &ask].concat()));
        for (proxy, answer, why) in [
            ("me:pw@p:1", &[5, 2, 1, 1][..], "password"),
            ("p:1", &[5, 255], "password"),
            ("p:1", b"HTTP", "not a SOCKS5"),
            ("p:1", &[5, 0, 5, 5, 0, 1], "could not connect"),
            ("p:1", &[5, 0, 5], "fill"),
        ] {
            let r = talk(proxy, answer).0.unwrap_err();
            assert!(r.contains(why), "{r}");
        }
    }
}
