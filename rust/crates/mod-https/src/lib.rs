//! HTTPS: второй порт с шифрованием, как `--ssl` у TorrServer. На нём отвечает тот же сервер с теми же
//! проверками. Сертификат — свой (делается и обновляется сам), загруженный или файлы владельца; их замену
//! подхватываем на ходу. Адреса `/ssl/…` — как у TorrServer.

mod cert;
mod der;
#[cfg(test)]
mod tests;
mod tls;

use cert::{Loaded, Pair};
use rustls::server::{ClientHello, ResolvesServerCert, ServerConfig};
use rustls::sign::CertifiedKey;
use serde::Serialize;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use ts_http::{Handler, Limits, Request, Response, Server};
use ts_module::{Context, Core, Def, Home, Https, Mode, Module};

pub const DEF: Def = Def { id: "https", default: false, paths: &["/ssl"], events: false, start };

/// Как часто смотреть, не заменили ли файлы сертификата.
const LOOK: Duration = Duration::from_secs(5);
/// Как часто проверять срок и адреса своего.
const RENEW: Duration = Duration::from_secs(3600);
/// Прежний порт система отпускает не сразу.
const PORT_WAIT: Duration = Duration::from_secs(2);
const STOP: Duration = Duration::from_secs(3);

fn alive<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Чем отвечаем сейчас.
struct Now {
    key: Arc<CertifiedKey>,
    pair: Pair,
    stamp: cert::Stamp,
    looked: Instant,
}

/// Откуда берём сертификат.
struct Certs {
    dir: PathBuf,
    /// Из строк `cert` и `key`: тогда через `/ssl/…` его не сменить.
    fixed: Option<Pair>,
    core: Arc<dyn Core>,
    home: Arc<dyn Home>,
    shown: Arc<Https>,
    now: Mutex<Option<Now>>,
}

impl fmt::Debug for Certs {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Certs")
    }
}

impl Certs {
    fn pair(&self) -> Pair {
        if let Some(p) = &self.fixed {
            return p.clone();
        }
        let (cert, key) = (self.core.kept("SslCert"), self.core.kept("SslKey"));
        if cert.is_empty() || key.is_empty() { Pair::own(&self.dir) } else { Pair { cert: cert.into(), key: key.into() } }
    }

    fn is_own(&self, p: &Pair) -> bool {
        same(p, &Pair::own(&self.dir)) && cert::ours(p)
    }

    /// Пара, готовая к работе; свою при нужде делает.
    fn ready(&self, p: &Pair) -> Result<Loaded, String> {
        if same(p, &Pair::own(&self.dir)) { cert::ensure(p, self.home.listen()) } else { cert::load(p) }
    }

    fn take(&self, pair: Pair, l: &Loaded) {
        let own = self.is_own(&pair);
        self.shown.set_cert(own, if own { vec![] } else { l.info.dns.clone() });
        *alive(&self.now) = Some(Now { key: l.key.clone(), pair, stamp: l.stamp, looked: Instant::now() });
    }

    /// Файлы заменили или выбрали другие — берём новые; не годятся — остаёмся с прежними.
    fn look(&self, always: bool) -> Option<Arc<CertifiedKey>> {
        let mut now = alive(&self.now);
        let n = now.as_mut()?;
        if !always && n.looked.elapsed() < LOOK {
            return Some(n.key.clone());
        }
        n.looked = Instant::now();
        let pair = self.pair();
        let stamp = cert::stamp(&pair);
        if (&pair, &stamp) == (&n.pair, &n.stamp) {
            return Some(n.key.clone());
        }
        // Запоминаем и неудачу: в журнал о ней — один раз, а не на каждое подключение.
        (n.pair, n.stamp) = (pair.clone(), stamp);
        let was = n.key.clone();
        drop(now);
        match cert::load(&pair) {
            Ok(l) => {
                ts_sys::log!("https: взят новый сертификат {}, действует до {}", pair.cert.display(), der::rfc3339(l.info.to));
                let key = l.key.clone();
                self.take(pair, &l);
                Some(key)
            }
            Err(e) => {
                ts_sys::log!("https: новый сертификат не взят, остаёмся с прежним: {e}");
                Some(was)
            }
        }
    }
}

impl ResolvesServerCert for Certs {
    fn resolve(&self, _: ClientHello) -> Option<Arc<CertifiedKey>> {
        self.look(false)
    }
}

fn same(a: &Pair, b: &Pair) -> bool {
    let full = |p: &Path| std::path::absolute(p).unwrap_or(p.into());
    full(&a.cert) == full(&b.cert) && full(&a.key) == full(&b.key)
}

/// То, что отвечает на порту HTTPS.
struct Front {
    core: Arc<dyn Core>,
    home: Arc<dyn Home>,
    mode: Mode,
}

impl Handler for Front {
    fn admit(&self, ip: std::net::IpAddr) -> bool {
        self.core.front().is_some_and(|h| h.admit(ip))
    }

    fn handle(&self, r: &mut Request) -> Response {
        // Обычный HTTP на этот порт: адрес перепутали, показываем правильный.
        if !r.secure {
            return self.home.check(r).unwrap_or_else(|| self.mode.moved(r));
        }
        self.core.front().map_or_else(|| Response::new(503), |h| h.handle(r))
    }
}

struct Ssl {
    certs: Arc<Certs>,
    servers: Vec<Server>,
    /// Уронили — поток обновления уходит.
    _renew: Sender<()>,
    /// Сертификат меняют по одному.
    turn: Mutex<()>,
}

impl Drop for Ssl {
    fn drop(&mut self) {
        self.certs.home.set_https(None);
        for s in self.servers.drain(..) {
            s.stop(STOP);
        }
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let mode = Mode::read(&c.set, c.home.port())?;
    let path = |k: &str| c.set.get(k).map(|v| v.trim()).filter(|v| !v.is_empty()).map(PathBuf::from);
    let fixed = path("cert").zip(path("key")).map(|(cert, key)| Pair { cert, key });
    let shown = Arc::new(Https::new(mode));
    let certs = Arc::new(Certs { dir: c.dir, fixed, core: c.core.clone(), home: c.home.clone(), shown, now: Mutex::default() });
    let pair = certs.pair();
    let l = certs.ready(&pair).map_err(|e| format!("сертификат: {e}"))?;
    certs.take(pair, &l);

    let config = ServerConfig::builder_with_provider(cert::crypto()).with_safe_default_protocol_versions();
    let config = config.map_err(|e| e.to_string())?.with_no_client_auth().with_cert_resolver(certs.clone());
    let tls = Arc::new(tls::Tls { config: Arc::new(config), told: Arc::default() });
    let until = Instant::now() + PORT_WAIT;
    let ports = loop {
        match ts_sys::listen_all(c.home.listen(), mode.port) {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(100)),
            r => break r?,
        }
    };
    let (tx, rx) = channel::<()>();
    let mut me = Ssl { certs: certs.clone(), servers: vec![], _renew: tx, turn: Mutex::default() };
    let front = Arc::new(Front { core: c.core, home: c.home.clone(), mode });
    for l in ports {
        let s = Server::start_secret(l, front.clone(), Limits::default(), tls.clone()).map_err(|e| e.to_string())?;
        ts_sys::log!("HTTPS слушает {}", s.addr());
        me.servers.push(s);
    }
    let watched = Arc::downgrade(&certs);
    let renew = move || {
        while rx.recv_timeout(RENEW) == Err(RecvTimeoutError::Timeout) {
            let Some(c) = watched.upgrade() else { return };
            let pair = c.pair();
            if c.is_own(&pair)
                && let Err(e) = c.ready(&pair)
            {
                ts_sys::log!("https: свой сертификат не обновлён: {e}");
            }
            c.look(true);
        }
    };
    std::thread::Builder::new().name("https".into()).stack_size(256 << 10).spawn(renew).map_err(|e| e.to_string())?;
    if !mode.plain_media() && certs.shown.own_cert() {
        ts_sys::log!(
            "https: плееры и телевизоры обычно не принимают сертификат, который сервер сделал сам. Нужен доверенный, а дома — redirect вместе с http_media"
        );
    }
    c.home.set_https(Some(certs.shown.clone()));
    Ok(Box::new(me))
}

/// Имена полей — как у TorrServer.
#[derive(Serialize)]
struct Status {
    enabled: bool,
    port: String,
    http_port: String,
    http_enabled: bool,
    force_https: bool,
    http_media: bool,
    read_only: bool,
    /// Сертификат задан ключами или строками `[https]`: здесь его не сменить.
    cert_from_flags: bool,
    cert: Info,
}

#[derive(Serialize, Default)]
struct Info {
    source: &'static str,
    cert_file: String,
    key_file: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    subject: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    issuer: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dns_names: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    ips: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    not_before: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    not_after: String,
    trusted: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    error: String,
}

type Answer = Result<Response, Response>;

fn no(code: u16, why: &str) -> Response {
    Response::json(code, serde_json::json!({ "error": why }).to_string())
}

impl Module for Ssl {
    fn handle(&self, r: &mut Request) -> Response {
        let answer = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/ssl/status") => Ok(self.status()),
            ("GET", "/ssl/cert") => self.download(),
            ("POST", "/ssl/upload") => self.change(r, |r| self.upload(r)),
            // Путь из запроса показал бы, какие файлы есть на диске, а в Windows увёл бы на чужой сервер.
            ("POST", "/ssl/paths") => {
                Err(no(403, "пути к файлам задаются только в torrserver.conf: раздел [https], строки cert и key. Или загрузите сами файлы"))
            }
            ("POST", "/ssl/selfsigned") => self.change(r, |_| self.own()),
            ("POST", "/ssl/regenerate") => self.change(r, |_| self.renew()),
            _ => Err(Response::text(404, "404 page not found").with("Content-Type", "text/plain")),
        };
        answer.unwrap_or_else(|e| e)
    }
}

impl Ssl {
    fn status(&self) -> Response {
        let c = &self.certs;
        let (pair, mode) = (c.pair(), c.shown.mode);
        let source = if c.is_own(&pair) {
            "self-signed"
        } else if same(&pair, &Pair::uploaded(&c.dir)) {
            "uploaded"
        } else {
            "user"
        };
        let text = |p: &Path| p.display().to_string();
        let mut info = Info { source, cert_file: text(&pair.cert), key_file: text(&pair.key), ..Info::default() };
        let seen = match cert::load(&pair) {
            Ok(l) => {
                info.trusted = cert::trusted(&l);
                Some(l.info)
            }
            Err(e) => {
                info.error = e;
                cert::peek(&pair)
            }
        };
        if let Some(s) = seen {
            (info.subject, info.issuer, info.dns_names) = (s.subject, s.issuer, s.dns);
            info.ips = s.ips.iter().map(|ip| ip.to_string()).collect();
            (info.not_before, info.not_after) = (der::rfc3339(s.from), der::rfc3339(s.to));
        }
        let s = Status {
            enabled: true,
            port: mode.port.to_string(),
            http_port: c.home.port().to_string(),
            http_enabled: !mode.only,
            force_https: mode.redirect,
            http_media: mode.http_media,
            read_only: c.core.read_only(),
            cert_from_flags: c.fixed.is_some(),
            cert: info,
        };
        serde_json::to_vec(&s).map_or(Response::new(500), |b| Response::json(200, b))
    }

    /// Только сертификат, даже если ключ лежит в том же файле: чтобы устройство ему поверило.
    fn download(&self) -> Answer {
        let pair = self.certs.pair();
        let pem = cert::read(&pair.cert).map_err(|_| no(404, "certificate file is not readable"))?;
        let bare: Vec<u8> = cert::certs(&pem).iter().flat_map(|c| cert::pem("CERTIFICATE", c)).collect();
        if bare.is_empty() {
            return Err(no(404, "no certificate configured"));
        }
        let name = "attachment; filename=\"torrserver.crt\"";
        Ok(Response::new(200).with("Content-Type", "application/x-x509-ca-cert").with("Content-Disposition", name).bytes(bare))
    }

    /// Чужим сайтам эти адреса закрыл сервер.
    fn change(&self, r: &mut Request, act: impl FnOnce(&mut Request) -> Result<(), Response>) -> Answer {
        if self.certs.core.read_only() {
            return Err(no(403, "Read-only mode"));
        }
        if self.certs.fixed.is_some() {
            return Err(no(409, "сертификат задан ключами запуска или строками cert и key в разделе [https]"));
        }
        let _turn = alive(&self.turn);
        act(r)?;
        self.certs.look(true);
        Ok(self.status())
    }

    /// Запоминает выбор и берёт его сразу. От загруженной копии отказались — удаляем вместе с ключом.
    fn choose(&self, pair: &Pair, l: &Loaded) -> Result<(), Response> {
        let c = &self.certs;
        let was = c.pair();
        let own = same(pair, &Pair::own(&c.dir));
        let text = |p: &Path| if own { String::new() } else { p.to_string_lossy().into_owned() };
        c.core.keep(&[("SslCert", &text(&pair.cert)), ("SslKey", &text(&pair.key))]).map_err(|e| no(500, &e))?;
        c.take(c.pair(), l);
        let copy = Pair::uploaded(&c.dir);
        if same(&was, &copy) && !same(pair, &copy) {
            for f in [&copy.key, &copy.cert] {
                if let Err(e) = ts_sys::remove(f) {
                    ts_sys::log!("https: загруженный сертификат не удалён, {}: {e}", f.display());
                }
            }
        }
        Ok(())
    }

    fn upload(&self, r: &mut Request) -> Result<(), Response> {
        let kind = r.header("Content-Type").unwrap_or_default().to_string();
        let body = r.body(2 * cert::PEM_MAX + (64 << 10))?;
        let part = |name| match form_file(&kind, &body, name) {
            None => Err(no(400, &format!("{name}: file is required"))),
            Some(b) if b.len() > cert::PEM_MAX => Err(no(400, &format!("{name}: file is too large"))),
            Some(b) => Ok(b),
        };
        let pair = absolute(&Pair::uploaded(&self.certs.dir));
        let l = cert::upload(&pair, part("cert")?, part("key")?).map_err(|e| no(400, &e))?;
        self.choose(&pair, &l)
    }

    /// Прежний свой сертификат остаётся: устройства ему, возможно, уже верят.
    fn own(&self) -> Result<(), Response> {
        let pair = Pair::own(&self.certs.dir);
        let l = cert::ensure(&pair, self.certs.home.listen()).map_err(|e| no(500, &e))?;
        self.choose(&pair, &l)
    }

    fn renew(&self) -> Result<(), Response> {
        let pair = self.certs.pair();
        if !self.certs.is_own(&pair) {
            return Err(no(409, "not using the self-signed certificate"));
        }
        let l = cert::renew(&pair, self.certs.home.listen()).map_err(|e| no(500, &e))?;
        self.certs.take(pair, &l);
        Ok(())
    }
}

fn absolute(p: &Pair) -> Pair {
    let full = |p: &Path| std::path::absolute(p).unwrap_or(p.into());
    Pair { cert: full(&p.cert), key: full(&p.key) }
}

/// Файл из формы (`multipart/form-data`) по имени поля.
fn form_file<'a>(kind: &str, body: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let edge = kind.split(';').find_map(|p| p.trim().strip_prefix("boundary="))?.trim_matches('"');
    if edge.is_empty() {
        return None;
    }
    let (open, close) = (format!("--{edge}\r\n"), format!("\r\n--{edge}"));
    let find = |b: &[u8], what: &[u8]| b.windows(what.len()).position(|w| w == what);
    let mut rest = &body[find(body, open.as_bytes())? + open.len()..];
    loop {
        let end = find(rest, b"\r\n\r\n")?;
        let head = String::from_utf8_lossy(&rest[..end]).into_owned();
        let data = &rest[end + 4..];
        let len = find(data, close.as_bytes())?;
        let mine = head.lines().any(|l| {
            let (k, v) = l.split_once(':').unwrap_or_default();
            k.eq_ignore_ascii_case("content-disposition") && v.split(';').any(|p| p.trim() == format!("name=\"{name}\""))
        });
        if mine {
            return Some(&data[..len]);
        }
        rest = data[len + close.len()..].strip_prefix(b"\r\n")?;
    }
}
