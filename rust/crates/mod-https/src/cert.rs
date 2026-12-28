//! Сертификат, которым отвечаем: свой, загруженный или файлы владельца. Сам ключ отсюда не выходит: ни в
//! ответы, ни в журнал, ни в тексты ошибок.

use crate::der::{self, Cert};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use rustls::RootCertStore;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use std::io::{self, Read};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Длиннее файлы сертификата и ключа не бывают.
pub const PEM_MAX: usize = 1 << 20;
const DAY: i64 = 86400;
/// Сколько действует свой сертификат; больше 398 дней не принимают устройства Apple.
const VALID: i64 = 365 * DAY;
/// За сколько до конца срока делать новый.
const RENEW: i64 = 30 * DAY;
/// Сколько прежних адресов переносить в новый: сеть, где они всё время меняются, его не раздует.
const KEPT: usize = 16;
/// Адресов в своём сертификате.
const ADDRS: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct Pair {
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl Pair {
    /// Имена файлов — как у TorrServer: его сертификат, которому устройства уже верят, продолжает работать.
    pub fn own(dir: &Path) -> Pair {
        Pair { cert: dir.join("server.pem"), key: dir.join("server.key") }
    }

    pub fn uploaded(dir: &Path) -> Pair {
        Pair { cert: dir.join("ssl/uploaded.crt"), key: dir.join("ssl/uploaded.key") }
    }
}

/// Прочитанная и проверенная пара.
pub struct Loaded {
    pub key: Arc<CertifiedKey>,
    pub info: Cert,
    /// Когда меняли файлы. Снято до чтения: замену посреди него заметим.
    pub stamp: Stamp,
}

pub type Stamp = [Option<SystemTime>; 2];

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn crypto() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

pub fn read(path: &Path) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    // Устройство или канал вместо файла читались бы вечно.
    if std::fs::metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err(format!("{}: это не файл", path.display()));
    }
    let r = std::fs::File::open(path).and_then(|f| f.take(PEM_MAX as u64 + 1).read_to_end(&mut out));
    match r {
        Err(e) => Err(format!("{}: {e}", path.display())),
        Ok(n) if n > PEM_MAX => Err(format!("{}: файл слишком большой", path.display())),
        Ok(_) => Ok(out),
    }
}

/// Только сертификаты: ключ может лежать в том же файле.
pub fn certs(pem: &[u8]) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_slice_iter(pem).filter_map(Result::ok).collect()
}

/// Подходят ли сертификат и ключ друг другу. На срок не смотрит.
fn fit(cert: &[u8], key: &[u8]) -> Result<Loaded, String> {
    let chain = certs(cert);
    let info = chain.first().and_then(|c| der::read(c)).ok_or("в файле сертификата нет сертификата в виде PEM")?;
    let text = String::from_utf8_lossy(key);
    if text.contains("BEGIN ENCRYPTED PRIVATE KEY") || text.contains("Proc-Type: 4,ENCRYPTED") {
        return Err("ключ закрыт паролем, нужен без пароля".into());
    }
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| "в файле ключа нет закрытого ключа в виде PEM")?;
    let key = CertifiedKey::from_der(chain, key, &crypto()).map_err(|e| match e {
        rustls::Error::InconsistentKeys(_) => "сертификат и ключ не от одной пары".to_string(),
        _ => "такой ключ не подходит: нужен RSA от 2048 бит, ECDSA P-256, P-384, P-521 или Ed25519".into(),
    })?;
    Ok(Loaded { key: Arc::new(key), info, stamp: [None; 2] })
}

fn timely(l: Loaded) -> Result<Loaded, String> {
    let t = now();
    if t < l.info.from {
        return Err(format!("сертификат начнёт действовать {}", der::rfc3339(l.info.from)));
    }
    if t > l.info.to {
        return Err(format!("срок сертификата кончился {}", der::rfc3339(l.info.to)));
    }
    Ok(l)
}

/// Годится ли пара: читается, подходит друг к другу, срок идёт.
pub fn check(cert: &[u8], key: &[u8]) -> Result<Loaded, String> {
    fit(cert, key).and_then(timely)
}

fn open(p: &Pair) -> Result<Loaded, String> {
    let stamp = stamp(p);
    fit(&read(&p.cert)?, &read(&p.key)?).map(|l| Loaded { stamp, ..l })
}

pub fn load(p: &Pair) -> Result<Loaded, String> {
    open(p).and_then(timely)
}

/// Что в файле сертификата, даже если пара не годится.
pub fn peek(p: &Pair) -> Option<Cert> {
    der::read(certs(&read(&p.cert).ok()?).first()?)
}

/// Можно ли писать поверх: сертификат сделал сервер, или нет ни одного из двух файлов. Одинокий ключ не трогаем,
/// он может быть чужим; свой одиноким не остаётся, потому что сертификат пишется первым.
pub fn ours(p: &Pair) -> bool {
    match p.cert.try_exists() {
        Ok(false) => matches!(p.key.try_exists(), Ok(false)),
        _ => peek(p).is_some_and(|c| c.ours),
    }
}

/// Адрес, который меняется сам: временные адреса IPv6 система заменяет каждые несколько часов.
fn passing(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V6(a) if !a.is_loopback() && !a.is_unique_local() && !a.is_unicast_link_local())
}

fn names() -> Vec<String> {
    let host = ts_sys::lan::host_name();
    let host = host.trim_end_matches('.');
    let host = host.strip_suffix(".local").unwrap_or(host);
    let mut out = vec!["localhost".to_string()];
    // В сертификате имена только латиницей.
    if !host.is_empty() && host.bytes().all(|b| b.is_ascii_graphic()) {
        out.extend([host.to_string(), format!("{host}.local")]);
    }
    out
}

/// Адреса, по которым открывают сервер. `listen` — те, на которых он открыт; пусто — на всех.
fn addrs(listen: &[IpAddr]) -> Vec<IpAddr> {
    if !listen.is_empty() && listen.iter().all(|ip| !ip.is_unspecified()) {
        return listen.to_vec();
    }
    let all = ts_sys::lan::cards().unwrap_or_default().into_iter().flat_map(|c| c.addrs).map(|(ip, _)| ip);
    all.filter(|ip| !matches!(ip, IpAddr::V6(a) if a.is_unicast_link_local())).take(ADDRS).collect()
}

/// Свой сертификат: оставляет годный, иначе делает новый. Чужой на этом месте не трогает.
/// Новому устройства ещё не верят, поэтому зря не меняем: ни из-за имени (в Docker оно новое у каждого
/// контейнера), ни из-за ещё одного адреса, ни из-за отставших часов — их при включении поправит сеть.
pub fn ensure(p: &Pair, listen: &[IpAddr]) -> Result<Loaded, String> {
    let mut ips = addrs(listen);
    if !ours(p) {
        return load(p).map_err(|e| {
            format!(
                "сертификат {} не годится: {e}. Его сделал не сервер, поэтому он не тронут: исправьте или удалите оба файла",
                p.cert.display()
            )
        });
    }
    if let Ok(l) = open(p) {
        let mut steady = ips.iter().filter(|ip| !ip.is_loopback() && !passing(ip)).peekable();
        let moved = steady.peek().is_some() && !steady.any(|ip| l.info.ips.contains(ip));
        let why = if l.info.to - now() < RENEW {
            "кончается срок"
        } else if moved {
            "у сервера не осталось ни одного прежнего адреса"
        } else {
            let _ = ts_sys::only_owner(&p.key); // TorrServer прежних версий оставлял ключ открытым
            return Ok(l);
        };
        ts_sys::log!("https: новый сертификат: {why}");
        let old: Vec<_> = l.info.ips.into_iter().filter(|ip| !ip.is_loopback() && !passing(ip) && !ips.contains(ip)).take(KEPT).collect();
        ips.extend(old);
    }
    make(p, ips)
}

/// Делает и записывает новый свой сертификат.
pub fn renew(p: &Pair, listen: &[IpAddr]) -> Result<Loaded, String> {
    if !ours(p) {
        return Err(format!("сертификат {} сделал не сервер, поэтому он не тронут", p.cert.display()));
    }
    make(p, addrs(listen))
}

fn make(p: &Pair, more: Vec<IpAddr>) -> Result<Loaded, String> {
    let mut ips = vec!["127.0.0.1".parse().unwrap_or(IpAddr::from([127, 0, 0, 1])), IpAddr::from(std::net::Ipv6Addr::LOCALHOST)];
    more.into_iter().for_each(|ip| {
        if !ips.contains(&ip) {
            ips.push(ip)
        }
    });
    let (cert, key) = generate(&names(), &ips).map_err(|_| "сертификат не создан: отказала криптография")?;
    let made = check(&cert, &key)?;
    write(p, &cert, &key, true).map_err(|e| format!("сертификат не записан: {e}"))?;
    Ok(Loaded { stamp: stamp(p), ..made })
}

fn generate(dns: &[String], ips: &[IpAddr]) -> Result<(Vec<u8>, Vec<u8>), aws_lc_rs::error::Unspecified> {
    let rng = SystemRandom::new();
    let secret = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)?;
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, secret.as_ref())?;
    let mut serial = [0; 16];
    rng.fill(&mut serial)?;
    let from = now() - 3600; // часы телефона могут немного отставать
    let sign = |b: &[u8]| pair.sign(&rng, b).map(|s| s.as_ref().to_vec());
    let der = der::own(&serial, from, from + VALID, pair.public_key().as_ref(), dns, ips, sign)?;
    Ok((pem("CERTIFICATE", &der), pem("PRIVATE KEY", secret.as_ref())))
}

/// Ключ видит только владелец. Не записалось второе — возвращаем первое: иначе после перезапуска пара не сошлась бы.
fn write(p: &Pair, cert: &[u8], key: &[u8], cert_first: bool) -> io::Result<()> {
    if let Some(d) = p.cert.parent() {
        ts_sys::create_dir(d)?;
    }
    if p.key.try_exists()? {
        ts_sys::only_owner(&p.key)?; // права прежнего файла переходят на новый
    }
    let (first, second) = if cert_first { ((&p.cert, cert), (&p.key, key)) } else { ((&p.key, key), (&p.cert, cert)) };
    let was = std::fs::read(first.0).ok();
    let save = |to: &Path, b: &[u8]| if to == p.key { ts_sys::save_secret(to, b) } else { ts_sys::save(to, b) };
    save(first.0, first.1)?;
    save(second.0, second.1).inspect_err(|_| {
        let _ = match was {
            Some(b) => save(first.0, &b),
            None => ts_sys::remove(first.0),
        };
    })
}

/// Записывает загруженную пару. Ключ — первым: пока сертификат прежний, пара не сходится, и сервер отвечает
/// тем, что уже в памяти.
pub fn upload(p: &Pair, cert: &[u8], key: &[u8]) -> Result<Loaded, String> {
    let l = check(cert, key)?;
    // Только сертификаты: чтобы ключ, лежавший в том же файле, не попал в файл, который отдаём.
    let bare: Vec<u8> = certs(cert).iter().flat_map(|c| pem("CERTIFICATE", c)).collect();
    write(p, &bare, key, false).map_err(|e| format!("сертификат не записан: {e}"))?;
    Ok(Loaded { stamp: stamp(p), ..l })
}

pub fn pem(kind: &str, der: &[u8]) -> Vec<u8> {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = format!("-----BEGIN {kind}-----\n").into_bytes();
    for line in der.chunks(48) {
        for c in line.chunks(3) {
            let n = c.iter().fold(0, |n, b| n << 8 | usize::from(*b)) << (8 * (3 - c.len()));
            out.extend((0..4).map(|i| if i <= c.len() { SIGNS[n >> (18 - 6 * i) & 63] } else { b'=' }));
        }
        out.push(b'\n');
    }
    out.extend(format!("-----END {kind}-----\n").bytes());
    out
}

/// Поверит ли такому сертификату обычный браузер. Набор корневых — тот же, что у запросов наружу.
pub fn trusted(l: &Loaded) -> bool {
    let name = l.info.dns.first().map(|n| n.replacen('*', "a", 1)).or(l.info.ips.first().map(|ip| ip.to_string()));
    let Some(name) = name.and_then(|n| ServerName::try_from(n).ok()) else { return false };
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let Ok(v) = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), crypto()).build() else { return false };
    let t = UnixTime::since_unix_epoch(Duration::from_secs(now().max(0) as u64));
    l.key.cert.split_first().is_some_and(|(c, more)| v.verify_server_cert(c, more, &name, &[], t).is_ok())
}

/// Когда файлы меняли.
pub fn stamp(p: &Pair) -> Stamp {
    [&p.cert, &p.key].map(|f| std::fs::metadata(f).and_then(|m| m.modified()).ok())
}
