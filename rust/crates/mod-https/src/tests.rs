use super::*;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::sync::Weak;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use ts_http::{Body, Chunk, Source};
use ts_module::{Card, Manager};

const BIG: usize = 5 << 20;

/// Большой ответ: половина из файла, половина из памяти.
struct Film(Arc<std::fs::File>, usize);
impl Source for Film {
    fn next(&mut self, max: u64) -> std::io::Result<Chunk> {
        let (at, len) = (self.1, (1usize << 20).min(max as usize));
        self.1 += len;
        Ok(match at < BIG / 2 {
            true => Chunk::File { file: self.0.clone(), at: at as u64, len },
            false => Chunk::Memory { data: (at..at + len).map(|i| i as u8).collect(), at: 0, len },
        })
    }
}

struct World {
    dir: PathBuf,
    kept: Mutex<HashMap<String, String>>,
    https: Mutex<Option<Arc<Https>>>,
    mods: Manager,
    locked: AtomicBool,
    me: Weak<World>,
    port: u16,
}

impl Home for World {
    fn port(&self) -> u16 {
        1
    }
    fn listen(&self) -> &[IpAddr] {
        &[IpAddr::V4(Ipv4Addr::LOCALHOST)]
    }
    fn version(&self) -> &'static str {
        ""
    }
    fn admit(&self, _: IpAddr) -> bool {
        true
    }
    fn check(&self, r: &Request) -> Option<Response> {
        (r.header("Host") == Some("evil.example")).then(|| Response::new(421))
    }
    fn https(&self) -> Option<Arc<Https>> {
        alive(&self.https).clone()
    }
    fn set_https(&self, h: Option<Arc<Https>>) {
        *alive(&self.https) = h;
    }
}

impl Core for World {
    fn list(&self) -> Vec<ts_contract::Torrent> {
        vec![]
    }
    fn shelf(&self) -> Vec<(ts_contract::Torrent, Card)> {
        vec![]
    }
    fn open(&self, _: ts_contract::Hash, _: Duration) -> Option<ts_contract::Torrent> {
        None
    }
    fn stored(&self, _: ts_contract::Hash) -> bool {
        false
    }
    fn reader(&self, _: ts_contract::Hash, _: usize) -> ts_contract::Result<Box<dyn ts_contract::Reader>> {
        Err(ts_contract::Error::NoTorrent)
    }
    fn front(&self) -> Option<Arc<dyn Handler>> {
        self.me.upgrade().map(|w| w as Arc<dyn Handler>)
    }
    fn kept(&self, field: &str) -> String {
        alive(&self.kept).get(field).cloned().unwrap_or_default()
    }
    fn keep(&self, fields: &[(&str, &str)]) -> Result<(), String> {
        alive(&self.kept).extend(fields.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        Ok(())
    }
    fn read_only(&self) -> bool {
        self.locked.load(SeqCst)
    }
}

impl Handler for World {
    fn handle(&self, r: &mut Request) -> Response {
        match r.path.as_str() {
            "/film" => {
                let f = Arc::new(std::fs::File::open(self.dir.join("film")).unwrap());
                Response { body: Body::Stream { len: BIG as u64, source: Box::new(Film(f, 0)) }, ..Response::new(200) }
            }
            "/body" => Response::text(200, r.body(10 << 20).unwrap().len().to_string()),
            // выключение модуля запросом через него же
            "/slow-off" => {
                let r = self.mods.disable("https").is_ok();
                std::thread::sleep(Duration::from_secs(3)); // дольше, чем ждут чужие ответы
                Response::text(200, if r { "off" } else { "busy" })
            }
            "/off" => Response::text(200, if self.mods.disable("https").is_ok() { "off" } else { "busy" }),
            _ if r.path.starts_with("/ssl") => self.mods.handle(r).unwrap_or(Response::new(404)),
            p => Response::text(200, format!("{p} {}", r.secure)),
        }
    }
}

static DEFS: [Def; 1] = [DEF];

fn world(name: &str) -> Arc<World> {
    let dir = std::env::temp_dir().join(format!("ts-https-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("film"), (0..BIG).map(|i| i as u8).collect::<Vec<_>>()).unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    Arc::new_cyclic(|me| World {
        dir,
        kept: Mutex::default(),
        https: Mutex::default(),
        mods: Manager::new(&DEFS),
        locked: AtomicBool::new(false),
        me: me.clone(),
        port,
    })
}

impl World {
    fn on(&self, more: &[(&str, &str)]) -> Result<(), String> {
        let me = self.me.upgrade().unwrap();
        let mut set: HashMap<String, String> = more.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        set.insert("port".into(), self.port.to_string());
        self.mods.enable("https", Context { dir: self.dir.clone(), core: me.clone(), home: me, set, direct: true, on: Default::default() })
    }

    fn own(&self) -> Vec<u8> {
        std::fs::read(self.dir.join("server.pem")).unwrap()
    }

    fn line(&self, trust: &[u8], name: &str) -> std::io::Result<StreamOwned<ClientConnection, TcpStream>> {
        let mut roots = RootCertStore::empty();
        roots.add(cert::certs(trust).remove(0)).unwrap();
        let c = ClientConfig::builder_with_provider(cert::crypto()).with_safe_default_protocol_versions().unwrap();
        let c = c.with_root_certificates(roots).with_no_client_auth();
        let mut tls = ClientConnection::new(Arc::new(c), ServerName::try_from(name.to_string()).unwrap()).unwrap();
        let mut s = TcpStream::connect(("127.0.0.1", self.port))?;
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        while tls.is_handshaking() {
            tls.complete_io(&mut s)?;
        }
        Ok(StreamOwned::new(tls, s))
    }

    /// Запрос по HTTPS с проверкой сертификата `trust`; код и тело.
    fn ask_as(&self, trust: &[u8], method: &str, path: &str, kind: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut s = self.line(trust, "127.0.0.1").unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        s.write_all(head.as_bytes()).unwrap();
        s.write_all(body).unwrap();
        let mut out = vec![];
        s.read_to_end(&mut out).expect("ответ оборван"); // без прощания TLS здесь была бы ошибка
        let i = out.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        (std::str::from_utf8(&out[9..12]).unwrap().parse().unwrap(), out[i + 4..].to_vec())
    }

    fn ask(&self, method: &str, path: &str, kind: &str, body: &[u8]) -> (u16, Vec<u8>) {
        self.ask_as(&self.own(), method, path, kind, body)
    }

    fn plain(&self, text: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(text.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn serves_and_redirects() {
    let w = world("serve");
    w.on(&[("redirect", "yes")]).unwrap();
    assert_eq!(w.ask("GET", "/a", "", b""), (200, b"/a true".to_vec()));
    let (code, film) = w.ask("GET", "/film", "", b"");
    assert!(code == 200 && film.len() == BIG && film.iter().enumerate().all(|(i, b)| *b == i as u8), "{}", film.len());
    assert_eq!(w.ask("POST", "/body", "", &vec![7; 3 << 20]).1, b"3145728");
    // два запроса в одном соединении
    let mut s = w.line(&w.own(), "localhost").unwrap();
    for _ in 0..2 {
        s.write_all(b"GET /b HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        let mut got = vec![];
        while !got.ends_with(b"/b true") {
            let mut b = [0; 1];
            s.read_exact(&mut b).unwrap();
            got.push(b[0]);
        }
    }
    // обычный HTTP на том же порту: правильный адрес, а чужому имени — отказ
    let to = w.plain("GET /%D1%8F?a=%2F HTTP/1.1\r\nHost: nas:5\r\nConnection: close\r\n\r\n");
    assert!(to.starts_with("HTTP/1.1 307") && to.contains(&format!("Location: https://nas:{}/%D1%8F?a=%2F\r\n", w.port)), "{to}");
    let to = w.plain("GET http://evil.example/ HTTP/1.1\r\nHost: nas\r\nConnection: close\r\n\r\n");
    assert!(to.starts_with("HTTP/1.1 400"), "{to}");
    assert!(w.plain("GET / HTTP/1.1\r\nHost: evil.example\r\nConnection: close\r\n\r\n").starts_with("HTTP/1.1 421"));
    // мусор вместо рукопожатия и молчание порт не роняют
    let mut bad = TcpStream::connect(("127.0.0.1", w.port)).unwrap();
    bad.write_all(b"\x16\x03\x01\x00\x05aaaaa").unwrap();
    let _silent = TcpStream::connect(("127.0.0.1", w.port)).unwrap();
    assert_eq!(w.ask("GET", "/a", "", b"").0, 200);

    // выключили запросом через сам HTTPS: ответ дошёл, порт закрыт
    assert_eq!(w.ask("GET", "/off", "", b""), (200, b"off".to_vec()));
    assert!(w.https().is_none() && TcpStream::connect(("127.0.0.1", w.port)).is_err());
    w.on(&[]).unwrap();
    assert_eq!(w.ask("GET", "/a", "", b"").0, 200, "тот же порт открывается снова");
    assert_eq!(w.ask("GET", "/slow-off", "", b""), (200, b"off".to_vec()));
}

fn form(cert: &[u8], key: &[u8]) -> (String, Vec<u8>) {
    let part = |n: &str, b: &[u8]| {
        [format!("--XX\r\nContent-Disposition: form-data; name=\"{n}\"; filename=\"a\"\r\n\r\n").as_bytes(), b, b"\r\n"].concat()
    };
    ("multipart/form-data; boundary=XX".into(), [part("cert", cert), part("key", key), b"--XX--\r\n".to_vec()].concat())
}

#[test]
fn changes_certificate() {
    let w = world("change");
    w.on(&[]).unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    let secret = |t: &str| !t.contains("PRIVATE");
    let (code, st) = w.ask("GET", "/ssl/status", "", b"");
    let st = text(st);
    assert!(code == 200 && secret(&st) && st.contains(r#""source":"self-signed""#) && st.contains(r#""trusted":false"#), "{st}");
    let first = w.own();
    assert_eq!(w.ask("GET", "/ssl/cert", "", b""), (200, first.clone()));

    // чужая пара: та же, что делаем сами, но из другой папки
    let o = world("other");
    o.on(&[]).unwrap();
    let other = Pair { cert: o.dir.join("both.pem"), key: o.dir.join("both.pem") };
    let key = std::fs::read(o.dir.join("server.key")).unwrap();
    std::fs::write(&other.cert, [key.clone(), o.own()].concat()).unwrap(); // ключ в одном файле с сертификатом

    // негодное не принимается, и работает прежнее
    let (kind, body) = form(&o.own(), &std::fs::read(w.dir.join("server.key")).unwrap());
    let (code, why) = w.ask("POST", "/ssl/upload", &kind, &body);
    assert!(code == 400 && secret(&text(why)));
    for (c, k) in [(&b"x"[..], &key[..]), (&o.own(), b"-----BEGIN ENCRYPTED PRIVATE KEY-----\n"), (&o.own(), b"")] {
        let (kind, body) = form(c, k);
        assert_eq!(w.ask("POST", "/ssl/upload", &kind, &body).0, 400);
    }

    let both = std::fs::read(&other.cert).unwrap();
    let (kind, body) = form(&both, &key);
    let (code, st) = w.ask("POST", "/ssl/upload", &kind, &body);
    let st = text(st);
    assert!(code == 200 && st.contains(r#""source":"uploaded""#) && secret(&st), "{st}");
    let ask = |m: &str, p: &str, b: &[u8]| w.ask_as(&o.own(), m, p, "", b);
    let (code, pem) = ask("GET", "/ssl/cert", b"");
    assert!(code == 200 && secret(&text(pem.clone())) && pem == o.own());
    assert!(secret(&std::fs::read_to_string(w.dir.join("ssl/uploaded.crt")).unwrap()));
    assert_eq!(ask("POST", "/ssl/regenerate", b"").0, 409, "чужой сертификат заново не делаем");

    // пути запросом не задать
    let paths = serde_json::json!({"cert": other.cert, "key": other.key}).to_string();
    assert_eq!(ask("POST", "/ssl/paths", paths.as_bytes()).0, 403);
    assert_eq!(w.https().unwrap().names()[0], "localhost");

    // обратно к своему: он прежний, устройства ему уже верят
    assert_eq!(ask("POST", "/ssl/selfsigned", b"").0, 200);
    assert!(w.own() == first && !w.dir.join("ssl/uploaded.key").exists(), "загруженная копия удалена вместе с ключом");
    assert_eq!(w.ask("POST", "/ssl/regenerate", "", b"").0, 200);
    assert_ne!(w.own(), first);
    assert_eq!(w.ask("GET", "/a", "", b"").0, 200, "новый действует сразу");

    w.locked.store(true, SeqCst);
    assert_eq!(w.ask("POST", "/ssl/regenerate", "", b"").0, 403);
    w.locked.store(false, SeqCst);
    // пути из файла настроек сменить нельзя
    let path = other.cert.to_str().unwrap();
    w.on(&[("cert", path), ("key", path)]).unwrap();
    assert_eq!(w.ask_as(&o.own(), "POST", "/ssl/selfsigned", "", b"").0, 409);
    let (_, pem) = w.ask_as(&o.own(), "GET", "/ssl/cert", "", b"");
    assert!(secret(&text(pem)), "ключ из общего файла не отдаётся");
    assert!(cert::read(std::path::Path::new("/dev/zero")).is_err());
    w.mods.stop_all();
    o.mods.stop_all();
}

#[test]
fn keeps_and_renews_own() {
    let w = world("keep");
    let me = &[IpAddr::V4(Ipv4Addr::LOCALHOST)][..];
    let p = Pair::own(&w.dir);
    let l = cert::ensure(&p, me).unwrap();
    assert!(l.info.ours && !cert::trusted(&l));
    let first = w.own();
    cert::ensure(&p, me).unwrap();
    assert_eq!(w.own(), first, "годный остаётся");
    // новый адрес: сертификат новый, прежние адреса в нём остались
    let l = cert::ensure(&p, &["10.9.8.7".parse().unwrap()]).unwrap();
    let l2 = cert::ensure(&p, &["10.9.8.6".parse().unwrap()]).unwrap();
    assert!(l.info.ips.len() == 3 && l2.info.ips.len() == 4 && l2.info.ips.contains(&"10.9.8.7".parse().unwrap()));
    // ещё один адрес рядом с прежним: доверие устройств дороже
    let kept = w.own();
    cert::ensure(&p, &["10.9.8.6".parse().unwrap(), "10.9.8.5".parse().unwrap()]).unwrap();
    assert_eq!(w.own(), kept);
    // временный адрес IPv6 нового не требует
    let kept = w.own();
    cert::ensure(&p, &["2001:db8::1".parse().unwrap()]).unwrap();
    assert_eq!(w.own(), kept);
    // испорченный ключ — делаем заново
    std::fs::write(&p.key, "мусор").unwrap();
    assert!(cert::ensure(&p, me).is_ok() && w.own() != kept);
    // чужое на том же месте не трогаем
    std::fs::remove_file(&p.cert).unwrap();
    assert!(cert::ensure(&p, me).is_err() && cert::renew(&p, me).is_err() && p.key.exists());
    std::fs::write(&p.cert, "чужой").unwrap();
    assert!(cert::ensure(&p, me).is_err());
    assert_eq!(std::fs::read_to_string(&p.cert).unwrap(), "чужой");
}

#[test]
fn bad_start_changes_nothing() {
    let w = world("bad");
    for set in [&[("cert", "/нет.pem"), ("key", "/нет.key")][..], &[("only", "может")], &[("http_media", "yes")]] {
        assert!(w.on(set).is_err() && w.https().is_none(), "{set:?}");
    }
    let busy = std::net::TcpListener::bind(("127.0.0.1", w.port)).unwrap();
    assert!(w.on(&[]).unwrap_err().contains("не открыт") && w.https().is_none());
    drop(busy);
    w.on(&[]).unwrap();
    w.mods.stop_all();
    assert!(w.https().is_none());
}

#[test]
fn forms() {
    let (kind, body) = form(b"a\r\nb", b"");
    assert_eq!(form_file(&kind, &body, "cert"), Some(&b"a\r\nb"[..]));
    assert_eq!(form_file("multipart/form-data; boundary=\"XX\"", &body, "key"), Some(&b""[..]));
    for (k, b, n) in [
        ("", &body[..], "cert"),
        (&kind, b"--XX\r\n", "cert"),
        (&kind, b"", "cert"),
        (&kind, &body, "other"),
        ("a; boundary=", &body, "cert"),
    ] {
        assert_eq!(form_file(k, b, n), None);
    }
    let _: Vec<CertificateDer> = cert::certs(b"-----BEGIN CERTIFICATE-----\n!!\n-----END CERTIFICATE-----\n");
}
