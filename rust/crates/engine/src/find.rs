//! Запросы HTTP наружу: трекеры, ссылки на .torrent, роутер. Они ждут ответа, поэтому живут вне сетевого потока.
use crate::blocked::Blocked;
use crate::proxy::{Proxy, Stream, Timed, To, Wait};
use crate::torrent::{get, int, list, text};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr as Addr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
pub use ts_client::home;
use ts_client::neighbour;
use ts_contract::{OWN_HEADER, ProxyMode, PublicIp, Settings};

pub struct Me {
    pub ih: [u8; 20],
    pub id: [u8; 20],
    /// Порт снаружи: по IPv4 роутер мог дать другой, по IPv6 он всегда настоящий.
    pub port: u16,
    pub port6: u16,
    /// Имя нашего узла DHT.
    pub node: [u8; 20],
    pub net: Net,
    pub road: Road,
    /// Наши внешние адреса, если их назвали в настройках.
    pub public: Vec<IpAddr>,
    pub nodes: crate::nodes::Shelf,
}

/// Как идут запросы HTTP.
#[derive(Default)]
pub struct Road {
    pub proxy: Option<Arc<Proxy>>,
    /// Кого список запрещает спрашивать.
    pub blocked: Blocked,
    /// Внешние адреса своего роутера, если они вписаны в настройках: это тоже дом.
    pub public: Vec<IpAddr>,
    /// Адрес, назначенный для пиров: к трекерам идём с него же. Через прокси не нужен.
    pub ours: Option<IpAddr>,
    /// Раздачу закрыли или дорогу сменили: новых соединений не начинать, начатое бросить.
    pub gone: AtomicBool,
}

/// Как ходить наружу: на HTTP самого сервера нельзя, иначе чужая раздача управляла бы им.
#[derive(Clone, Copy)]
pub struct Net {
    pub own_port: u16,
    pub v6: bool,
}

pub const CLIENT: &str = "qBittorrent/4.3.9"; // так представляется и TorrServer: часть трекеров пускает только известных

/// Адрес этой машины: только с него можно отправить самому себе.
fn mine(ip: IpAddr) -> bool {
    ip.is_loopback() || ip.is_unspecified() || UdpSocket::bind((ip, 0)).is_ok()
}

pub fn compact(b: &[u8]) -> impl Iterator<Item = Addr> + '_ {
    b.as_chunks::<6>().0.iter().map(|c| ([c[0], c[1], c[2], c[3]], u16::from_be_bytes([c[4], c[5]])).into())
}

pub fn compact6(b: &[u8]) -> impl Iterator<Item = Addr> + '_ {
    b.as_chunks::<18>().0.iter().map(|c| {
        let ip: [u8; 16] = std::array::from_fn(|i| c[i]);
        (ip, u16::from_be_bytes([c[16], c[17]])).into()
    })
}

/// Адреса подряд, все одного вида.
pub fn packed(b: &[u8], v6: bool) -> Vec<Addr> {
    if v6 { compact6(b).take(ANSWER).collect() } else { compact(b).take(ANSWER).collect() }
}

impl Net {
    /// Это не HTTP самого сервера.
    pub fn allowed(self, a: &Addr) -> bool {
        a.port() != self.own_port || !mine(a.ip())
    }

    /// Адрес нужного вида по имени.
    pub fn find(self, host: &str, v6: bool) -> Option<Addr> {
        self.all(host, Some(v6)).into_iter().next()
    }

    /// Все подходящие адреса, IPv4 впереди. `v6` — только этого вида.
    fn all(self, host: &str, v6: Option<bool>) -> Vec<Addr> {
        let fits = |a: &Addr| v6.is_none_or(|v6| a.is_ipv6() == v6) && (self.v6 || a.is_ipv4()) && self.allowed(a);
        let mut l: Vec<Addr> = ts_names::find_at(host).unwrap_or_default().into_iter().map(ts_sys::net::plain).filter(fits).collect();
        l.sort_by_key(Addr::is_ipv6);
        l
    }
}

/// Кто назвал адрес: от этого зависит, можно ли по нему ходить домой.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trust {
    /// Человек, ссылкой на .torrent.
    User,
    /// Человек, в настройках. Сам адрес может быть и домашним, но перенаправить домой он не может.
    Settings,
    /// Раздача: дома только `…/announce`.
    Torrent,
    /// Скачанный список трекеров: дома ему делать нечего.
    List,
    /// Сюда перенаправил сайт из интернета: домой нельзя.
    Web,
}

impl Trust {
    /// `own` — внешние адреса своего роутера.
    pub fn fits(self, a: &Addr, path: &str, own: &[IpAddr]) -> bool {
        match self {
            Trust::User | Trust::Settings => true,
            Trust::Torrent => home_tracker(path) || !near(a, own),
            Trust::List | Trust::Web => crate::dial::fit(a) && !near(a, own) && !mine(a.ip()),
        }
    }
}

/// Дом: домашняя сеть, эта машина, сосед по IPv6, внешний адрес роутера (многие отвечают по нему и изнутри).
fn near(a: &Addr, own: &[IpAddr]) -> bool {
    home(a.ip()) || own.contains(&a.ip()) || neighbour(a.ip())
}

/// Можно ли верить адресу, который назвал `from`. Домашние адреса чужому знать неоткуда: по его слову сервер стучался бы
/// в роутер и другие домашние устройства. Сосед по дому называет их честно, а сосед по сети провайдера (100.64.0.0/10) —
/// только таких же соседей. `own` — внешние адреса своего роутера.
pub fn told_by(from: IpAddr, own: &[IpAddr]) -> impl Fn(&Addr) -> bool {
    let shared = |ip: IpAddr| matches!(ip.to_canonical(), IpAddr::V4(ip) if ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64);
    let (ours, near_isp) = (near(&(from, 0).into(), own) && !shared(from), shared(from));
    move |a| ours || !near(a, own) || near_isp && shared(a.ip())
}

/// Внешние адреса, которые человек назвал в настройках.
pub fn public(set: &Settings) -> Vec<IpAddr> {
    [&set.public_ipv4, &set.public_ipv6].into_iter().filter_map(|p| if let PublicIp::Is(ip) = p { Some(*ip) } else { None }).collect()
}

/// Дома трекером бывает только `/announce` или `/<ключ>/announce`: иначе раздача могла бы дёргать роутер и другие службы.
fn home_tracker(path: &str) -> bool {
    let file = |f: &str| matches!(f, "announce" | "announce.php");
    let key = |k: &str| k.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    let parts: Vec<&str> = path.split('?').next().unwrap_or("").split('/').collect();
    match parts[..] {
        [f] => file(f),
        [k, f] => key(k) && file(f),
        _ => false,
    }
}

/// GET по http или https; тело ответа, не больше `max` и не дольше 30 с. `tracker` — адрес взят из раздачи, иначе из ссылки.
#[cfg(test)]
pub fn fetch(url: &str, net: Net, tracker: bool, max: usize) -> Option<Vec<u8>> {
    fetch_by(url, net, &Road::default(), if tracker { Trust::Torrent } else { Trust::User }, max, None)
}

/// `v6` — каким видом адреса идти; `None` — IPv4, а если его у имени нет, то IPv6.
pub fn fetch_by(url: &str, net: Net, road: &Road, trust: Trust, max: usize, v6: Option<bool>) -> Option<Vec<u8>> {
    fetch_why(url, net, road, trust, max, v6).ok()
}

fn fetch_why(url: &str, net: Net, road: &Road, mut trust: Trust, max: usize, v6: Option<bool>) -> Result<Vec<u8>, Fail> {
    let wait = Wait { till: Instant::now() + Duration::from_secs(30), silence: Duration::from_secs(15) };
    let mut url = url.to_string();
    for _ in 0..6 {
        // HTTP/1.0: ответ частями таким трекерам не нужен.
        let ask = Ask { net, trust, max, wait, v6, tries: 1, version: "1.0", headers: "" };
        match get_once(&url, road, &ask)?.0 {
            Answer::Body(b) => return Ok(b),
            Answer::Moved(to) if to.contains("://") => url = to,
            Answer::Moved(to) if to.starts_with('/') => {
                let host = url.find("://").ok_or(Fail::Address)? + 3;
                url.truncate(url[host..].find('/').map_or(url.len(), |i| host + i));
                url += &to;
            }
            Answer::Moved(_) => return Err(Fail::Moves),
        }
        if trust == Trust::Settings {
            trust = Trust::List;
        }
    }
    Err(Fail::Moves)
}

#[derive(Debug)]
pub enum Answer {
    Body(Vec<u8>),
    Moved(String),
}

/// Почему ответа нет. Текст видит человек, адреса в нём нет: в ссылке бывает ключ.
#[derive(Debug, PartialEq)]
pub enum Fail {
    Address,
    Name,
    Refused,
    NoAnswer,
    Slow,
    Secure,
    /// Код ответа и слова после него.
    Status(String),
    Long,
    Broken,
    Moves,
}

impl std::fmt::Display for Fail {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Fail::Address => "wrong address",
            Fail::Name => "the site is not found",
            Fail::Refused => "this address is not allowed",
            Fail::NoAnswer => "no connection to the site",
            Fail::Slow => "the site takes too long to answer",
            Fail::Secure => "no secure connection to the site",
            Fail::Status(s) => return write!(f, "the site answered {s}"),
            Fail::Long => "the file is too long",
            Fail::Broken => "the site's answer is broken",
            Fail::Moves => "too many redirects",
        })
    }
}

/// Как спрашивать: у трекера и у ссылки человека пределы разные.
pub struct Ask<'a> {
    pub net: Net,
    pub trust: Trust,
    /// Не больше стольких байт.
    pub max: usize,
    pub wait: Wait,
    /// Каким видом адреса идти; `None` — IPv4, а если его у имени нет, то IPv6.
    pub v6: Option<bool>,
    /// Сколько адресов одного имени попробовать.
    pub tries: usize,
    pub version: &'a str,
    /// Готовые строки заголовка.
    pub headers: &'a str,
}

/// Ответ и признак, что ответил интернет, а не дом.
pub fn get_once(url: &str, road: &Road, ask: &Ask) -> Result<(Answer, bool), Fail> {
    let (net, trust, wait) = (ask.net, ask.trust, ask.wait);
    if road.gone.load(Relaxed) {
        return Err(Fail::NoAnswer);
    }
    if url.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(Fail::Address); // перевод строки в адресе дописал бы в запрос чужие заголовки
    }
    let (scheme, rest) = url.split_once("://").ok_or(Fail::Address)?;
    let tls = match scheme {
        "http" => false,
        "https" => true,
        _ => return Err(Fail::Address),
    };
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    // Двоеточие внутри [адреса IPv6] порт не отделяет.
    let (name, port) = match host.rfind(':').filter(|i| !host[*i..].contains(']')) {
        Some(i) => (&host[..i], &host[i + 1..]),
        None => (host, if tls { "443" } else { "80" }),
    };
    let bare = name.trim_matches(['[', ']']);
    // Прокси получает имя как есть: `x.org@router` или `192.168.1.1?x.org` он понял бы по-своему.
    if bare.parse::<IpAddr>().is_err() && !bare.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        return Err(Fail::Address);
    }
    let (mut start, mut more) = (String::new(), String::new());
    let mut far = false;
    let find = || net.all(&format!("{name}:{port}"), ask.v6);
    let c: Box<dyn Stream> = match &road.proxy {
        Some(p) => {
            let port = port.parse().map_err(|_| Fail::Address)?;
            let all = p.mode == ProxyMode::All;
            if !fits_afar(bare, port, path, net, trust, all, &road.public) || road.gone.load(Relaxed) {
                return Err(Fail::Refused);
            }
            if bare.parse().is_ok_and(|ip| road.blocked.has(ip)) {
                return Err(Fail::Refused);
            }
            // Нужно только ссылке человека: остальным домой и так нельзя.
            far = trust == Trust::User && fits_afar(bare, port, "", net, Trust::Torrent, all, &road.public);
            // Имя из скачанного списка прокси мог бы понять по-своему, как домашнее: называем ему проверенный адрес.
            // Идёт через прокси всё — имя сами не узнаём, остаётся судить по его виду.
            let known = if matches!(trust, Trust::List | Trust::Web) && p.mode != ProxyMode::All {
                let a = find().into_iter().next().filter(|a| trust.fits(a, path, &road.public) && !road.blocked.has(a.ip()));
                Some(a.ok_or(Fail::Refused)?)
            } else {
                None
            };
            if !tls && p.asks_itself() {
                (start, more) = (known.map_or(format!("http://{host}"), |a| format!("http://{a}")), p.pass());
                p.dial(wait).ok_or(Fail::NoAnswer)?
            } else {
                let to = known.or(bare.parse().ok().map(|ip: IpAddr| (ip, port).into()));
                p.tunnel(to.map_or(To::Name(bare, port), To::Ip), wait).ok_or(Fail::NoAnswer)?
            }
        }
        None => {
            let all = find();
            let mut why = if all.is_empty() { Fail::Name } else { Fail::Refused };
            let mut c = None;
            for a in all.iter().take(ask.tries) {
                if road.gone.load(Relaxed) {
                    return Err(Fail::NoAnswer);
                }
                if !trust.fits(a, path, &road.public) || road.blocked.has(a.ip()) {
                    continue;
                }
                c = Timed::connect(a, road.ours, wait).ok();
                if c.is_some() {
                    far = !near(a, &road.public);
                    break;
                }
                why = Fail::NoAnswer;
            }
            Box::new(c.ok_or(why)?)
        }
    };
    if road.gone.load(Relaxed) {
        return Err(Fail::NoAnswer);
    }
    let (version, headers) = (ask.version, ask.headers);
    let text =
        format!("GET {start}/{path} HTTP/{version}\r\nHost: {host}\r\nUser-Agent: {CLIENT}\r\n{OWN_HEADER}: 1\r\n{headers}{more}\r\n");
    let got =
        if tls { answer(crate::tls::wrap(bare, c).ok_or(Fail::Secure)?, &text, ask.max, true) } else { answer(c, &text, ask.max, false) };
    Ok((got?, far))
}

/// То же правило о домашних адресах, когда имя узнаёт прокси. `hidden` — сами мы имя не спрашиваем: его увидел бы
/// провайдер, поэтому судим по виду имени.
fn fits_afar(name: &str, port: u16, path: &str, net: Net, trust: Trust, hidden: bool, own: &[IpAddr]) -> bool {
    let fits = |a: Addr| net.allowed(&a) && trust.fits(&a, path, own);
    if let Ok(ip) = name.parse::<IpAddr>() {
        return fits(ts_sys::net::plain((ip, port).into()));
    }
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    let last = name.rsplit('.').next().unwrap_or("");
    // `127.1` и `0x7f000001` — тоже адреса, только записанные по-старому.
    if last.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    if hidden {
        return matches!(trust, Trust::User | Trust::Settings)
            || name.contains('.') && !["local", "lan", "home", "internal", "localhost", "arpa", "localdomain"].contains(&last);
    }
    ts_names::find(&name, port).map_or(true, |l| l.into_iter().all(|a| fits(ts_sys::net::plain(a))))
}

pub fn answer(mut c: impl Read + Write, ask: &str, max: usize, tls: bool) -> Result<Answer, Fail> {
    let lost = |e: std::io::Error| match e.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => Fail::Slow,
        ErrorKind::InvalidData if tls => Fail::Secure, // так rustls сообщает о негодном сертификате
        _ => Fail::NoAnswer,
    };
    c.write_all(ask.as_bytes()).and_then(|()| c.flush()).map_err(lost)?;
    let (mut b, mut part) = (vec![], [0; 8 << 10]);
    // `false` — собеседник закончил.
    let mut read = |b: &mut Vec<u8>| {
        loop {
            return match c.read(&mut part) {
                Ok(0) => Ok(false),
                Ok(n) => {
                    b.extend_from_slice(&part[..n]);
                    Ok(true)
                }
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false), // TLS закрыли без прощания
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => Err(lost(e)),
            };
        }
    };
    let (code, head) = loop {
        let Some(i) = b.windows(4).position(|w| w == b"\r\n\r\n") else {
            if b.len() > 64 << 10 {
                return Err(Fail::Broken);
            }
            if !read(&mut b)? {
                return Err(if b.is_empty() { Fail::NoAnswer } else { Fail::Broken });
            }
            continue;
        };
        let head = String::from_utf8_lossy(&b[..i]).to_string();
        b.drain(..i + 4);
        let code: u16 = head.split(' ').nth(1).and_then(|c| c.get(..3)?.parse().ok()).ok_or(Fail::Broken)?;
        // 100 и 103 — предупреждения, сам ответ идёт следом.
        if !(100..200).contains(&code) || code == 101 {
            break (code, head);
        }
    };
    // Тело отказа и перенаправления не нужно, а ждать его можно долго.
    match code {
        200..300 => {}
        300..400 if field(&head, "location").is_some() => {
            return Ok(Answer::Moved(field(&head, "location").unwrap_or_default().to_string()));
        }
        _ => {
            let line = head.lines().next().and_then(|l| l.split_once(' ')).map_or("", |l| l.1);
            return Err(Fail::Status(line.chars().filter(|c| !c.is_control()).take(80).collect()));
        }
    }
    let parts = field(&head, "transfer-encoding").is_some_and(|v| v.eq_ignore_ascii_case("chunked"));
    let size = field(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).filter(|_| !parts);
    if size.is_some_and(|n| n > max) {
        return Err(Fail::Long);
    }
    let mut seen = 0;
    let body = loop {
        if let Some(n) = size.filter(|n| b.len() >= *n) {
            b.truncate(n);
            break b;
        }
        // Конец ответа частями виден по последней: не все серверы закрывают соединение сразу.
        if parts && ended(&b, &mut seen) {
            break unchunk(&b).ok_or(Fail::Broken)?;
        }
        if b.len() > max {
            return Err(Fail::Long);
        }
        if !read(&mut b)? {
            if size.is_some() {
                return Err(Fail::Broken);
            }
            break if parts { unchunk(&b).ok_or(Fail::Broken)? } else { b };
        }
    };
    let packed = field(&head, "content-encoding").is_some_and(|v| ["gzip", "x-gzip"].iter().any(|g| v.eq_ignore_ascii_case(g)));
    if !packed || body.is_empty() {
        return Ok(Answer::Body(body));
    }
    let mut out = vec![];
    flate2::read::MultiGzDecoder::new(&body[..]).take(max as u64 + 1).read_to_end(&mut out).map_err(|_| Fail::Broken)?;
    if out.len() > max { Err(Fail::Long) } else { Ok(Answer::Body(out)) }
}

/// Поле заголовка ответа; имя — маленькими буквами.
pub fn field<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// Строка с длиной части и строки после последней: длиннее бывает только мусор.
const LINE: usize = 8 << 10;

/// Пришла ли последняя часть. `at` — начало первой ещё не просмотренной: каждую смотрим один раз. Дальше [`LINE`] конец
/// строки не ищем: ответ, который идёт по байту, иначе просматривался бы заново целиком на каждый байт.
fn ended(b: &[u8], at: &mut usize) -> bool {
    loop {
        let rest = b.get(*at..).unwrap_or_default();
        let line = &rest[..rest.len().min(LINE)];
        let full = line.len() == LINE;
        let Some(i) = line.windows(2).position(|w| w == b"\r\n") else { return full };
        let n = std::str::from_utf8(&line[..i]).ok().and_then(|s| s.split(';').next()).map(str::trim);
        match n.and_then(|n| usize::from_str_radix(n, 16).ok()) {
            // После последней части бывают ещё строки заголовка, конец — пустая строка.
            Some(0) => return full || line[i..].windows(4).any(|w| w == b"\r\n\r\n"),
            Some(n) if n < b.len() && *at + i + n + 4 <= b.len() => *at += i + n + 4,
            Some(_) => return false,
            None => return true, // испорчено: разбор это и скажет
        }
    }
}

/// Ответ частями: в HTTP/1.0 так нельзя, но некоторые трекеры отвечают и так.
fn unchunk(mut b: &[u8]) -> Option<Vec<u8>> {
    let mut out = vec![];
    loop {
        let i = b.windows(2).position(|w| w == b"\r\n")?;
        let n = std::str::from_utf8(&b[..i]).ok()?.split(';').next()?.trim();
        let n = usize::from_str_radix(n, 16).ok()?;
        if n == 0 {
            return Some(out);
        }
        out.extend_from_slice(b.get(i + 2..)?.get(..n)?);
        b = b.get(i + 2..)?.get(n..)?.get(2..)?;
    }
}

/// Ответ трекера.
#[derive(Debug, PartialEq)]
pub struct Reply {
    pub peers: Vec<Addr>,
    /// Через сколько секунд он просит прийти снова.
    pub every: u64,
    /// Раньше скольких секунд приходить запретил; не все об этом говорят.
    pub least: Option<u64>,
}

/// Почему трекер не дал адресов.
#[derive(Debug, PartialEq)]
pub enum Miss {
    /// Не дозвались: сеть, срок, сбой на его стороне. Можно попробовать ещё раз.
    Lost(Fail),
    /// Ответил отказом: повторять чаще незачем.
    Refused(String),
    /// Код 5xx: сбой у самого трекера.
    Down(String),
}

impl std::fmt::Display for Miss {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Miss::Lost(e) => write!(f, "сбой: {e}"),
            Miss::Refused(s) => write!(f, "отказ: {s}"),
            Miss::Down(s) => write!(f, "сбой: {s}"),
        }
    }
}

/// Ключ, по которому трекер узнаёт нас, даже если адрес сменился: случайный, один до перезапуска. Без него некоторые закрытые
/// трекеры пиров не дают.
pub fn key() -> u32 {
    static KEY: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *KEY.get_or_init(|| {
        let mut b = [0; 4];
        ts_sys::random(&mut b);
        u32::from_ne_bytes(b)
    })
}

/// `first` — первый запрос этой раздачи: о нём трекеру говорят отдельно.
pub fn http(url: &str, me: &Me, v6: bool, trust: Trust, first: bool) -> Result<Reply, Miss> {
    let esc = |b: &[u8]| b.iter().map(|b| format!("%{b:02x}")).collect::<String>();
    let sep = if url.contains('?') { '&' } else { '?' };
    let ours: String = me.public.iter().map(|ip| format!("&ip={ip}&{}={ip}", if ip.is_ipv4() { "ipv4" } else { "ipv6" })).collect();
    let event = if first { "&event=started" } else { "" };
    // У некоторых трекеров `key` в адресе — личный ключ человека: второго такого же слова не дописываем.
    let query = url.split_once('?').map_or("", |q| q.1);
    let key = if query.split('&').any(|p| p.starts_with("key=")) { String::new() } else { format!("&key={:08X}", key()) };
    let b = fetch_why(
        &format!(
            "{url}{sep}info_hash={}&peer_id={}&port={}&uploaded=0&downloaded=0&left=1{key}&compact=1&numwant=200{event}{ours}",
            esc(&me.ih),
            esc(&me.id),
            if v6 { me.port6 } else { me.port }
        ),
        me.net,
        &me.road,
        trust,
        2 << 20,
        Some(v6),
    )
    .map_err(|e| match e {
        // 5xx — сбой у трекера, остальные коды — его решение. Слова после кода чужие, в журнал идёт только он сам.
        Fail::Status(s) => {
            let code = format!("код {}", s.chars().take_while(char::is_ascii_digit).take(3).collect::<String>());
            if s.starts_with('5') { Miss::Down(code) } else { Miss::Refused(code) }
        }
        Fail::Address | Fail::Refused | Fail::Long | Fail::Moves => Miss::Refused(e.to_string()),
        _ => Miss::Lost(e),
    })?;
    let every = get(&b, "interval").and_then(int).unwrap_or(1800);
    let least = get(&b, "min interval").and_then(int);
    let more = get(&b, "peers6").and_then(text);
    let broken = || Miss::Refused("ответ не разобрать".into());
    let p = get(&b, "peers").or(more.map(|_| &b""[..])).ok_or_else(|| {
        // Слова чужие: в них бывает и ключ, и адрес. Берём только, что это отказ.
        if get(&b, "failure reason").is_some() { Miss::Refused("раздачу не обслуживает".into()) } else { broken() }
    })?;
    let mut v: Vec<Addr> = match p.first() {
        None => vec![],
        Some(b'l') => list(p)
            .filter_map(|d| {
                let ip: IpAddr = std::str::from_utf8(get(d, "ip").and_then(text)?).ok()?.parse().ok()?;
                Some(Addr::new(ip, get(d, "port").and_then(int)?.try_into().ok()?))
            })
            .take(ANSWER)
            .collect(),
        _ => packed(text(p).ok_or_else(broken)?, false),
    };
    v.extend(packed(more.unwrap_or_default(), true));
    Ok(Reply { peers: v, every, least })
}

pub fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    let r = std::thread::Builder::new().name(name.into()).stack_size(512 << 10).spawn(f);
    if let Err(e) = &r {
        crate::log!("поток {name} не запущен: {e}");
    }
    r.is_ok()
}

/// Столько адресов берём из одного ответа.
pub const ANSWER: usize = 1000;

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn address_cannot_add_lines_to_the_request() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let p = l.local_addr().unwrap().port();
        for tail in ["announce HTTP/1.1\r\nHost: a\r\n\r\nPOST /y", "announce\nX: y", "announce\x7f", "a b"] {
            assert!(fetch(&format!("http://127.0.0.1:{p}/{tail}"), Net { own_port: 1, v6: false }, true, 1 << 20).is_none());
        }
        // свой же порт и другие службы этой машины и дома
        assert!(fetch(&format!("http://127.0.0.1:{p}/announce"), Net { own_port: p, v6: false }, true, 1 << 20).is_none());
        assert!(fetch(&format!("http://127.0.0.1:{p}/api?x=/announce"), Net { own_port: 1, v6: false }, true, 1 << 20).is_none());
        for path in ["cgi-bin/x.cgi/announce", "announce.cgi", "announce%2f..%2fx", "a/b/announce", "../announce", "announce#x"] {
            assert!(fetch(&format!("http://127.0.0.1:{p}/{path}"), Net { own_port: 1, v6: false }, true, 1 << 20).is_none(), "{path}");
        }
        assert!(l.accept().is_err(), "к службе всё-таки подключились");
    }

    #[test]
    fn answer_has_a_limit() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let p = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            for size in [1000, 200_000] {
                let mut c = l.accept().unwrap().0;
                let _ = c.read(&mut [0; 1000]);
                let _ = c.write_all(&[&b"HTTP/1.0 200 OK\r\n\r\n"[..], &vec![b'x'; size]].concat());
            }
        });
        let get = || fetch(&format!("http://127.0.0.1:{p}/announce"), Net { own_port: 1, v6: false }, true, 100_000);
        assert_eq!(get().map(|b| b.len()), Some(1000));
        assert!(get().is_none());
        t.join().unwrap();
    }

    #[test]
    fn home_addresses() {
        let at = |s: &str| home(s.parse().unwrap());
        for a in ["127.0.0.1", "192.168.1.1", "100.64.0.1", "::1", "::", "fd00::1", "fe80::1", "64:ff9b::192.168.1.1"] {
            assert!(at(a), "{a}");
        }
        for a in ["9.9.9.9", "100.128.0.1", "2001:db8::1", "64:ff9b::9.9.9.9"] {
            assert!(!at(a), "{a}");
        }
        let inside: Addr = "100.64.0.1:80".parse().unwrap();
        assert!(!Trust::Torrent.fits(&inside, "x", &[]) && Trust::Torrent.fits(&inside, "announce", &[]));
        for path in ["announce", "announce?k=/x", "announce.php?k=1", "some-Key_1/announce"] {
            assert!(home_tracker(path), "{path}");
        }
        let out: Addr = "9.9.9.9:80".parse().unwrap();
        assert!(Trust::Torrent.fits(&out, "a/b/x.cgi/announce", &[]), "в интернете путь любой");
        // Внешний адрес своего роутера — тоже дом: по нему отвечает и его страница.
        let own = [out.ip()];
        assert!(!Trust::Torrent.fits(&out, "cgi-bin/x", &own) && Trust::Torrent.fits(&out, "announce", &own));
        assert!(!Trust::List.fits(&out, "announce", &own) && !Trust::Web.fits(&out, "x", &own));
    }

    #[test]
    fn peers_of_both_kinds() {
        let mut six = [0x20, 1, 0xd, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1].to_vec();
        six.extend(80u16.to_be_bytes());
        assert_eq!(packed(&six, true), ["[2001:db8::1]:80".parse().unwrap()]);
        // адреса IPv6 в отдельном поле; байты вне ASCII тестовый сервер не пронесёт, поэтому порт и адрес — из букв
        let ok = |b: &str| format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{b}", b.len());
        let (p, t) = server(vec![
            ok("d8:intervali900e12:min intervali300e6:peers618:aaaaaaaaaaaaaaaaaae"),
            ok("d8:intervali900e5:peers6:aaaaaa6:peers618:aaaaaaaaaaaaaaaaaae"),
        ]);
        let me = Me {
            ih: [1; 20],
            id: [2; 20],
            port: 5,
            port6: 5,
            node: [3; 20],
            net: Net { own_port: 9, v6: true },
            road: Road::default(),
            public: vec![],
            nodes: Default::default(),
        };
        let v6 = "[6161:6161:6161:6161:6161:6161:6161:6161]:24929".parse().unwrap();
        let url = format!("http://127.0.0.1:{p}/announce");
        let ask = |v6, first| http(&url, &me, v6, Trust::Torrent, first);
        assert_eq!(ask(false, true), Ok(Reply { peers: vec![v6], every: 900, least: Some(300) }));
        assert_eq!(ask(false, false), Ok(Reply { peers: vec!["97.97.97.97:24929".parse().unwrap(), v6], every: 900, least: None }));
        assert!(ask(true, true).is_err(), "по IPv6 у этого адреса спрашивать нечего");
        let asked = t.join().unwrap();
        assert!(asked[0].contains("&event=started") && !asked[1].contains("event="), "{asked:?}");
        // Ключ, по которому трекер узнаёт нас и после смены адреса: один на все запросы до перезапуска.
        let key = |s: &str| s.split_once("&key=").map(|(_, k)| k[..8].to_string());
        assert!(key(&asked[0]).is_some_and(|k| k.bytes().all(|b| b.is_ascii_hexdigit())) && key(&asked[0]) == key(&asked[1]), "{asked:?}");
        let (p, t) = server(vec![ok("de")]);
        let _ = http(&format!("http://127.0.0.1:{p}/announce?uid=1&key=PASS"), &me, false, Trust::Torrent, true);
        assert_eq!(t.join().unwrap()[0].matches("key=").count(), 1, "в адресе трекера свой key: это ключ человека, его не подменяем");
        // Сбой — можно повторить скоро, отказ — нельзя.
        for (answer, lost) in [
            ("HTTP/1.1 502 Bad Gateway\r\n\r\n".to_string(), true),
            (String::new(), true),
            ("HTTP/1.1 429 key\r\n\r\n".into(), false),
            (ok("d14:failure reason3:key8:intervali5ee"), false),
            (ok("<html>"), false),
        ] {
            let (p, t) = server(vec![answer.clone()]);
            let r = http(&format!("http://127.0.0.1:{p}/announce"), &me, false, Trust::Torrent, true).unwrap_err();
            assert_eq!(!matches!(r, Miss::Refused(_)), lost, "{answer} {r}");
            assert!(!r.to_string().contains("key"), "слова трекера в журнал не идут");
            t.join().unwrap();
        }
    }

    /// Сервер отвечает по очереди готовыми ответами.
    fn server(answers: Vec<String>) -> (u16, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let one = |a: String| {
                let mut c = l.accept().unwrap().0;
                let mut b = [0; 2000];
                let n = c.read(&mut b).unwrap();
                c.write_all(a.as_bytes()).unwrap();
                String::from_utf8_lossy(&b[..n]).to_string()
            };
            answers.into_iter().map(one).collect()
        });
        (port, t)
    }

    #[test]
    fn redirects_chunks_and_errors() {
        let ok = |h: &str, b: &str| format!("HTTP/1.1 200 OK\r\n{h}\r\n{b}");
        let moved = |to: &str| format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\n\r\n");
        let all = vec![
            moved("/b?x=1"),
            ok("Content-Length: 3\r\n", "abc"),
            ok("Transfer-Encoding: chunked\r\n", "3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n"),
            "HTTP/1.1 404 Not Found\r\n\r\nd5:peers0:e".into(),
            ok("Content-Length: 30\r\n", "оборвано"),
            moved("file:///etc/passwd"),
            moved("http://127.0.0.1:1/reboot"),
        ];
        let (p, t) = server(all);
        let get = |path: &str| fetch(&format!("http://127.0.0.1:{p}{path}"), Net { own_port: 9, v6: false }, true, 1000);
        assert_eq!(get("/announce/announce").as_deref(), None, "после перенаправления правило то же");
        assert_eq!(get("/announce").as_deref(), Some(&b"abc"[..]));
        for _ in 0..5 {
            let r = get("/announce");
            assert!(r.is_none() || r.as_deref() == Some(b"abcde"));
        }
        let asked = t.join().unwrap();
        assert!(asked[0].contains(&format!("\r\n{OWN_HEADER}: 1\r\n")) && asked[1].starts_with("GET /"));
    }

    /// Строка без конца: ждать её незачем, а искать конец заново на каждый байт — тем более.
    #[test]
    fn endless_line_of_a_chunk_is_the_end() {
        let long = |start: &[u8]| [start, &[b'x'; 10_000]].concat();
        for start in [&b"5;"[..], b"0\r\n", b"3\r\nabc\r\n5;"] {
            assert!(ended(&long(start), &mut 0));
        }
        assert!(unchunk(&long(b"5;")).is_none());
        let mut at = 0;
        assert!(!ended(b"3\r\nabc\r\n5;x", &mut at) && at == 8);
        assert!(!ended(&long(b"4000\r\n"), &mut 0), "сама часть бывает и длиннее");
    }

    #[test]
    fn https_needs_a_real_certificate() {
        // свой сертификат сервера никто не подписывал: соединение должно сорваться, а не пройти молча
        let (p, t) = server(vec!["\x15\x03\x03\0\x02\x02\x28".into()]);
        assert!(fetch(&format!("https://127.0.0.1:{p}/announce"), Net { own_port: 9, v6: false }, true, 1000).is_none());
        assert_eq!(t.join().unwrap()[0].as_bytes()[..2], [0x16, 3], "шифрования не было");
    }

    #[test]
    fn names_behind_a_proxy() {
        let net = Net { own_port: 9, v6: false };
        for (name, path, hidden, ok) in [
            ("bt.example.org", "ann?x", true, true),
            ("192.168.1.1", "reboot", true, false),
            ("192.168.1.1", "announce", true, true),
            ("127.1", "announce", true, false),
            ("0x7f000001", "announce", false, false),
            ("router", "x", true, false),
            ("Router.LAN.", "x", true, false),
            ("localhost", "x", false, false),
            ("::ffff:192.168.1.1", "x", true, false),
            ("no-such-name.invalid", "x", false, true),
        ] {
            assert_eq!(fits_afar(name, 80, path, net, Trust::Torrent, hidden, &[]), ok, "{name}/{path}");
        }
        assert!(!fits_afar("127.0.0.1", 9, "announce", net, Trust::Torrent, true, &[]), "свой же порт");
    }

    /// Скачанный список домой не пускаем совсем, даже на `announce`; и перенаправлением тоже.
    #[test]
    fn downloaded_list_never_leads_home() {
        for a in [
            "127.0.0.1:80",
            "192.168.1.1:80",
            "10.0.0.1:80",
            "169.254.1.1:80",
            "100.64.0.1:80",
            "0.0.0.0:80",
            "255.255.255.255:80",
            "[fd00::1]:80",
        ] {
            assert!([Trust::List, Trust::Web].iter().all(|t| !t.fits(&a.parse().unwrap(), "announce", &[])), "{a}");
        }
        assert!(["9.9.9.9:80", "100.128.0.1:80"].iter().all(|a| Trust::List.fits(&a.parse().unwrap(), "x", &[])));
        let net = Net { own_port: 9, v6: false };
        assert!(!fits_afar("192.168.1.1", 80, "announce", net, Trust::List, true, &[]));
        assert!(!fits_afar("localhost", 80, "announce", net, Trust::List, false, &[]));
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let home = format!("http://{}/announce", l.local_addr().unwrap());
        l.set_nonblocking(true).unwrap();
        let get = |url: &str, trust| fetch_by(url, net, &Road::default(), trust, 1000, None);
        assert!(get(&home, Trust::List).is_none());
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab".to_string();
        let (p, t) = server(vec![format!("HTTP/1.1 302 Found\r\nLocation: {home}\r\n\r\n"), ok]);
        assert!(get(&format!("http://127.0.0.1:{p}/list"), Trust::Settings).is_none());
        assert_eq!(get(&format!("http://127.0.0.1:{p}/list"), Trust::Settings).as_deref(), Some(&b"ab"[..]));
        t.join().unwrap();
        assert!(l.accept().is_err(), "список привёл домой");
    }

    #[test]
    fn requests_through_a_proxy() {
        use crate::proxy::tests::socks5;
        let road = |url: String| {
            let p = Proxy::new(&ts_contract::Proxy { url, mode: ProxyMode::All });
            Road { proxy: p.map(Arc::new), ..Road::default() }
        };
        let get = |road: &Road, url: &str| fetch_by(url, Net { own_port: 9, v6: false }, road, Trust::Torrent, 1000, None);
        let ok = || "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nab".to_string();
        // SOCKS: имя узнаёт прокси
        let (p, t) = server(vec![ok()]);
        let (socks, n) = socks5();
        let r = road(format!("socks5://127.0.0.1:{socks}"));
        assert_eq!(get(&r, &format!("http://tracker.test:{p}/ann?a=1")).as_deref(), Some(&b"ab"[..]));
        assert!(t.join().unwrap()[0].starts_with("GET /ann?a=1 HTTP/1.0\r\n") && n.load(Relaxed) == 1);
        // HTTP: запрос целиком отдан прокси, вместе с именем и паролем для него
        let (p, t) = server(vec![ok()]);
        let r = road(format!("http://u:p@127.0.0.1:{p}"));
        assert_eq!(get(&r, "http://tracker.test/announce").as_deref(), Some(&b"ab"[..]));
        let asked = t.join().unwrap().remove(0);
        assert!(
            asked.starts_with("GET http://tracker.test/announce HTTP/1.0\r\n") && asked.contains("\r\nProxy-Authorization: Basic dTpw\r\n")
        );
        r.gone.store(true, Relaxed);
        assert!(get(&r, "http://tracker.test/announce").is_none());
        // Имя, которого мы сами не узнали, из скачанного списка прокси не получает: у него оно может оказаться домашним.
        let (socks, n) = socks5();
        let p = Proxy::new(&ts_contract::Proxy { url: format!("socks5://127.0.0.1:{socks}"), mode: ProxyMode::Trackers });
        let r = Road { proxy: p.map(Arc::new), ..Road::default() };
        let net = Net { own_port: 9, v6: false };
        assert!(fetch_by("http://tracker.test:1/ann", net, &r, Trust::List, 1000, None).is_none() && n.load(Relaxed) == 0);
        // Запрещённый адрес не спрашиваем и через прокси.
        let (p, _t) = server(vec![ok()]);
        let ann = &format!("http://127.0.0.1:{p}/ann");
        let r = Road { blocked: crate::blocked::Blocked::of("а:127.0.0.1-127.0.0.1"), ..r };
        assert!(fetch_by(ann, net, &r, Trust::User, 1000, None).is_none() && n.load(Relaxed) == 0);
        let r = Road { blocked: Default::default(), ..r };
        assert!(fetch_by(ann, net, &r, Trust::User, 1000, None).is_some() && n.load(Relaxed) == 1, "без запрета прокси спросили");
        // Имя с хитростью до прокси не доходит.
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let r = road(format!("http://127.0.0.1:{}", l.local_addr().unwrap().port()));
        for bad in ["x.org@router/reboot", "192.168.1.1?x.org/a", "router#x.org/a", "x.org%40router/a"] {
            assert!(get(&r, &format!("http://{bad}")).is_none(), "{bad}");
        }
        assert!(l.accept().is_err());
    }
}
