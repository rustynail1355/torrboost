//! UPnP: просим домашний роутер открыть порт для пиров и закрываем его при остановке. Отвечает любой, кто
//! есть в домашней сети, поэтому ходим только на тот адрес, с которого пришёл ответ, и только домой.

use crate::disk::lock;
use crate::find::{self, Net};
use crate::proxy::{Timed, Wait};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ALL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);
/// Столько ждём ответов; роутерам велено ответить за две секунды.
const SEARCH: Duration = Duration::from_millis(2500);
const NAME: &str = "TorrServer Boost";

/// Служба роутера, которая открывает порты.
#[derive(Clone, Debug, PartialEq)]
struct Gate {
    at: SocketAddr,
    path: String,
    kind: String,
}

/// Что открыто: служба, протокол, порт.
type Opened = Vec<(Gate, &'static str, u16)>;

/// Открытые порты; уронили — порты закрываются.
pub struct Upnp {
    /// `None` — уже остановлены, открывать поздно.
    opened: Arc<Mutex<Option<Opened>>>,
    us: Ipv4Addr,
}

impl Upnp {
    /// Ищет роутер в стороне: качалка этого не ждёт.
    /// `us` — адрес, на котором слушаем; «любой» — тот, с которого виден роутер.
    pub fn start(us: Ipv4Addr, port: u16, net: Net, protocols: Vec<&'static str>) -> Upnp {
        let opened = Arc::new(Mutex::new(Some(vec![])));
        let list = opened.clone();
        find::spawn("upnp", move || {
            let gates = search(ALL, SEARCH, net);
            if gates.is_empty() {
                return crate::log!("UPnP: роутер не ответил, порт {port} сам не откроется");
            }
            for router in gates {
                for &p in &protocols {
                    if lock(&list).is_none() {
                        return; // уже остановлены
                    }
                    // Служб бывает две, работает одна.
                    let mut why = String::new();
                    let good = router.iter().find(|g| change(g, us, p, port, true).map_err(|e| why = e).is_ok());
                    let Some(g) = good else {
                        crate::log!("UPnP: роутер {} не открыл порт {port} {p}: {why}", router[0].at.ip());
                        continue;
                    };
                    crate::log!("UPnP: роутер {} открыл порт {port} {p}", g.at.ip());
                    if let Some(v) = &mut *lock(&list) {
                        v.push((g.clone(), p, port));
                        continue;
                    }
                    let _ = change(g, us, p, port, false); // пока открывали, нас остановили
                    return;
                }
            }
        });
        Upnp { opened, us }
    }
}

impl Drop for Upnp {
    fn drop(&mut self) {
        let Some(v) = lock(&self.opened).take().filter(|v| !v.is_empty()) else { return };
        let (us, (tx, rx)) = (self.us, channel());
        find::spawn("upnp", move || {
            v.iter().for_each(|(g, p, port)| drop(change(g, us, p, *port, false)));
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_secs(3)); // роутер завис — остановка его не ждёт
    }
}

/// Роутеры домашней сети и их службы.
fn search(to: SocketAddr, wait: Duration, net: Net) -> Vec<Vec<Gate>> {
    let Ok(s) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return vec![] };
    for v in 1..=2 {
        let ask = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\n\
             ST: urn:schemas-upnp-org:device:InternetGatewayDevice:{v}\r\n\r\n"
        );
        let _ = s.send_to(ask.as_bytes(), to);
    }
    let (till, mut b) = (Instant::now() + wait, [0; 2048]);
    let mut seen: Vec<(IpAddr, String)> = vec![];
    while let Some(left) = till.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        let _ = s.set_read_timeout(Some(left));
        let Ok((n, from)) = s.recv_from(&mut b) else { continue };
        let text = String::from_utf8_lossy(&b[..n]);
        if let Some(l) = find::field(&text, "location").filter(|_| seen.len() < 8 && find::home(from.ip()))
            && !seen.iter().any(|x| x.0 == from.ip())
        {
            seen.push((from.ip(), l.to_string()));
        }
    }
    seen.iter().map(|(ip, l)| services(*ip, l, net)).filter(|v| !v.is_empty()).collect()
}

/// Службы из описания роутера `ip`, которое лежит по адресу `url`.
fn services(ip: IpAddr, url: &str, net: Net) -> Vec<Gate> {
    let Some((at, path)) = place(ip, url).filter(|p| net.allowed(&p.0)) else { return vec![] };
    let ask = format!("GET {path} HTTP/1.1\r\nHost: {at}\r\nConnection: close\r\n\r\n");
    let Ok(b) = talk(at, &ask) else { return vec![] };
    let text = String::from_utf8_lossy(&b);
    let mut out = vec![];
    for s in text.split("<service>").skip(1).take(100) {
        let s = s.split("</service>").next().unwrap_or("");
        let (Some(kind), Some(to)) = (tag(s, "serviceType"), tag(s, "controlURL")) else { continue };
        let known = ["WANIPConnection:", "WANPPPConnection:"].iter().any(|k| kind.contains(k));
        let clean = kind.bytes().all(|b| b.is_ascii_alphanumeric() || b":-._".contains(&b));
        let to = match place(ip, to) {
            Some(p) => p,
            None if to.contains("://") => continue,
            None => (at, format!("/{}", to.trim_start_matches('/'))),
        };
        if known && clean && proper(&to.1) && net.allowed(&to.0) {
            out.push(Gate { at: to.0, path: to.1, kind: kind.into() });
        }
    }
    out
}

/// Адрес и путь из `http://адрес:порт/путь`, если это тот самый роутер.
fn place(ip: IpAddr, url: &str) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let at = host.parse().or_else(|_| host.parse().map(|ip| SocketAddr::new(ip, 80))).ok()?;
    (at.ip() == ip && proper(path)).then(|| (at, format!("/{path}")))
}

/// Пробел или перевод строки в пути дописал бы в запрос чужое.
fn proper(path: &str) -> bool {
    path.bytes().all(|b| b > b' ' && b != 0x7f)
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let from = s.find(&format!("<{name}>"))? + name.len() + 2;
    s[from..].split('<').next().map(str::trim)
}

fn talk(at: SocketAddr, ask: &str) -> Result<Vec<u8>, String> {
    let c = TcpStream::connect_timeout(&at, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let wait = Wait { till: Instant::now() + Duration::from_secs(5), silence: Duration::from_secs(3) };
    let c = Timed::over(c, wait).map_err(|e| e.to_string())?;
    match find::answer(c, ask, 1 << 20, false) {
        Ok(find::Answer::Body(b)) => Ok(b),
        _ => Err("отказ; порт может быть занят другим устройством".into()),
    }
}

/// Открыть или закрыть порт.
fn change(g: &Gate, us: Ipv4Addr, protocol: &str, port: u16, open: bool) -> Result<(), String> {
    let us = UdpSocket::bind((us, 0)).and_then(|s| s.connect(g.at).and_then(|_| s.local_addr()));
    let us = us.map_err(|e| e.to_string())?.ip();
    let (verb, more) = if open {
        let more = format!(
            "<NewInternalPort>{port}</NewInternalPort><NewInternalClient>{us}</NewInternalClient><NewEnabled>1</NewEnabled>\
             <NewPortMappingDescription>{NAME}</NewPortMappingDescription><NewLeaseDuration>0</NewLeaseDuration>"
        );
        ("AddPortMapping", more)
    } else {
        ("DeletePortMapping", String::new())
    };
    let Gate { at, path, kind } = g;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{verb} xmlns:u=\"{kind}\">\
         <NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>{protocol}</NewProtocol>{more}\
         </u:{verb}></s:Body></s:Envelope>\r\n"
    );
    let ask = format!(
        "POST {path} HTTP/1.1\r\nHost: {at}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{kind}#{verb}\"\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    talk(*at, &ask).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;
    const NET: Net = Net { own_port: 1, v6: false };

    /// Роутер: описание и ответы на просьбы. Возвращает свой адрес и всё, что у него спросили.
    fn router(services: &str, answers: usize) -> (SocketAddr, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind((HERE, 0)).unwrap();
        let at = l.local_addr().unwrap();
        let xml = format!("<root><serviceList>{services}</serviceList></root>");
        let t = std::thread::spawn(move || {
            let one = |_| {
                let (mut c, mut b, mut all) = (l.accept().unwrap().0, [0; 4000], vec![]);
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                loop {
                    let n = c.read(&mut b).unwrap();
                    all.extend_from_slice(&b[..n]);
                    if all.starts_with(b"GET") && all.ends_with(b"\r\n\r\n") || all.ends_with(b"Envelope>\r\n") {
                        break;
                    }
                }
                let ok = !all.windows(6).any(|w| w == b"/wrong");
                let head = if ok { "200 OK" } else { "500 Internal Server Error" };
                write!(c, "HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{xml}", xml.len()).unwrap();
                String::from_utf8(all).unwrap()
            };
            (0..answers).map(one).collect()
        });
        (at, t)
    }

    fn service(kind: &str, url: &str) -> String {
        format!("<service><serviceType>urn:schemas-upnp-org:service:{kind}</serviceType><controlURL>{url}</controlURL></service>")
    }

    #[test]
    fn port_opens_and_closes() {
        let (at, t) = router(&[service("Layer3Forwarding:1", "/l3"), service("WANIPConnection:1", "ctl/ip")].concat(), 3);
        let udp = UdpSocket::bind((HERE, 0)).unwrap();
        let to = udp.local_addr().unwrap();
        let answer = std::thread::spawn(move || {
            let mut b = [0; 1000];
            let (n, from) = udp.recv_from(&mut b).unwrap();
            assert!(b[..n].starts_with(b"M-SEARCH * HTTP/1.1\r\n"));
            udp.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: http://{at}/desc.xml\r\n\r\n").as_bytes(), from).unwrap();
        });
        let found = search(to, Duration::from_millis(500), NET);
        answer.join().unwrap();
        let g = Gate { at, path: "/ctl/ip".into(), kind: "urn:schemas-upnp-org:service:WANIPConnection:1".into() };
        assert_eq!(found, [[g.clone()]]);
        change(&g, ANY, "UDP", 5000, true).unwrap();
        change(&g, ANY, "UDP", 5000, false).unwrap();
        let asked = t.join().unwrap();
        assert!(asked[0].starts_with("GET /desc.xml HTTP/1.1\r\n"));
        for part in [
            "POST /ctl/ip ",
            "WANIPConnection:1#AddPortMapping\"",
            "<NewExternalPort>5000<",
            "<NewProtocol>UDP<",
            "<NewInternalClient>127.0.0.1<",
        ] {
            assert!(asked[1].contains(part), "{part}: {}", asked[1]);
        }
        assert!(asked[2].contains("#DeletePortMapping\"") && !asked[2].contains("NewInternalClient"));
    }

    #[test]
    fn refusal_is_an_error() {
        let (at, t) = router("", 1);
        let g = Gate { at, path: "/wrong".into(), kind: "x".into() };
        assert!(change(&g, ANY, "TCP", 1, true).is_err());
        t.join().unwrap();
    }

    /// Ответить может кто угодно в сети: посылать нас к другим устройствам и дописывать запрос ему нельзя.
    #[test]
    fn liar_cannot_send_us_elsewhere() {
        for url in [
            "http://192.168.1.1/a",
            "https://127.0.0.1/a",
            "http://127.0.0.1:80/a b",
            "http://127.0.0.1:80/a\r\nX: y",
            "http://router/a",
            "file:///a",
            "",
        ] {
            assert_eq!(place(HERE, url), None, "{url}");
        }
        assert_eq!(place(HERE, "http://127.0.0.1/a?b"), Some(("127.0.0.1:80".parse().unwrap(), "/a?b".into())));
        let bad = [
            service("WANIPConnection:1", "http://192.168.1.1/reboot"),
            service("WANIPConnection:1", "/a b"),
            service("WANIPConnection:1\"\r\nX: y", "/a"),
            service("Other:1", "/a"),
            "<service><serviceType>WANIPConnection:1".into(),
        ];
        let (at, t) = router(&bad.concat(), 1);
        assert_eq!(services(HERE, &format!("http://{at}/"), NET), []);
        t.join().unwrap();
        assert_eq!(services(HERE, "http://127.0.0.1:5/", Net { own_port: 5, v6: false }), [], "это мы сами");
    }
}
