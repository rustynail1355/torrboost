//! Медиасервер DLNA: телевизор видит раздачи без приложения. У модуля свой порт, а само видео
//! телевизор берёт с порта сервера, `/play`. Ответы — как у TorrServer (библиотека anacrolix/dms),
//! без того, что в ней лишнее: чтения файлов с диска, запуска программ и отладочных страниц.

mod events;
mod ssdp;
mod tree;
mod xml;

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::Duration;
use tree::Tree;
use ts_allow::Allow;
use ts_http::{Handler, Limits, Request, Response, Server};
use ts_lan::Caster;
use ts_module::{Context, Def, Home, Module};
use xml::{escape, field};

pub const DEF: Def = Def { id: "dlna", default: false, paths: &[], events: false, start };

const PORTS: std::ops::RangeInclusive<u16> = 9080..=9179;
/// Запрос телевизора — это килобайт.
const MAX_ASK: usize = 64 << 10;
/// Этими словами и названием модели представляется и TorrServer: по ним телевизоры решают, как с нами говорить.
const SERVER: &str = "Linux/3.4 DLNADOC/1.50 UPnP/1.0 dms/1";
const ICONS: [(u32, &[u8]); 2] = [(48, include_bytes!("../files/icon-48.png")), (120, include_bytes!("../files/icon-120.png"))];

struct Service {
    kind: &'static str,
    id: &'static str,
    /// Описание службы лежит по адресу `/scpd/<name>.xml`.
    name: &'static str,
    text: &'static str,
    events: &'static str,
}

const SERVICES: [Service; 3] = [
    Service {
        kind: "urn:schemas-upnp-org:service:ContentDirectory:1",
        id: "urn:upnp-org:serviceId:ContentDirectory",
        name: "ContentDirectory",
        text: include_str!("../files/ContentDirectory.xml"),
        events: EVENTS,
    },
    Service {
        kind: "urn:schemas-upnp-org:service:ConnectionManager:1",
        id: "urn:upnp-org:serviceId:ConnectionManager",
        name: "ConnectionManager",
        text: include_str!("../files/ConnectionManager.xml"),
        events: "",
    },
    Service {
        kind: "urn:microsoft.com:service:X_MS_MediaReceiverRegistrar:1",
        id: "urn:microsoft.com:serviceId:X_MS_MediaReceiverRegistrar",
        name: "X_MS_MediaReceiverRegistrar",
        text: include_str!("../files/X_MS_MediaReceiverRegistrar.xml"),
        events: "",
    },
];
const EVENTS: &str = "/evt/ContentDirectory";

struct Dlna {
    caster: Option<Caster>,
    web: Vec<Server>,
    stop: Arc<AtomicBool>,
}

impl Module for Dlna {}

impl Drop for Dlna {
    fn drop(&mut self) {
        // Сначала прощаемся, потом закрываем порт: иначе телевизор успел бы прийти на закрытый.
        self.caster.take();
        // Кто ждёт список файлов раздачи, больше не ждёт.
        self.stop.store(true, Release);
        for s in self.web.drain(..) {
            let _ = s.stop(Duration::from_secs(3));
        }
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    if ts_lan::closed(&*c.home) {
        return Err("сервер открыт только этому компьютеру, телевизор до него не дойдёт".into());
    }
    // `error` — файл настроек не прочитан вовсе, и кого пускать, неизвестно. Опечатка в самой строке сюда не
    // доходит: вместо неё уже стоит обычное `all`. С негодным ключом запуска модуль не запускается.
    if let Some(e) = c.set.get("error") {
        return Err(format!("ошибка в файле настроек: {e}"));
    }
    let allow = Allow::parse(c.set.get("allow").map_or("", |a| a)).map_err(|e| format!("не понята строка allow, кого пускать: {e}"))?;
    let open = |p| ts_sys::listen_all(c.home.listen(), p).ok().map(|l| (p, l));
    let (port, list) = PORTS.into_iter().find_map(open).ok_or(format!("нет свободного порта с {} по {}", PORTS.start(), PORTS.end()))?;
    let name = c.set.get("name").map(|n| n.trim()).filter(|n| !n.is_empty()).map_or_else(default_name, str::to_string);
    let web = Arc::new(Web::new(&name, c.home.clone(), allow.clone(), Tree { core: c.core }));
    // Телевизоров немного, а соединения они держат подолгу.
    let lim = Limits { conns: 64, per_ip: 16, ..Limits::default() };
    let mut me = Dlna { caster: None, web: vec![], stop: web.stop.clone() };
    for l in list {
        me.web.push(Server::start(l, web.clone(), lim).map_err(|e| e.to_string())?);
    }
    let talk = Box::new(ssdp::Ssdp { uuid: web.uuid.clone(), port, allow });
    me.caster = Some(Caster::start("dlna", &ssdp::GROUPS, 2, c.home, talk).map_err(|e| format!("сеть недоступна: {e}"))?);
    Ok(Box::new(me))
}

fn default_name() -> String {
    match ts_sys::lan::host_name() {
        n if n.is_empty() => "TorrServer".into(),
        n => format!("TorrServer: {n}"),
    }
}

/// Номер устройства. Телевизор помнит по нему наши папки, поэтому он зависит только от имени и
/// переживает перезапуск. FNV-1a: от подделки такой номер не защищает и у TorrServer.
fn uuid(name: &str) -> String {
    let h = name.bytes().fold(0x6c62272e07bb014262b821756295c58d_u128, |h, b| (h ^ b as u128).wrapping_mul(0x1000000000000000000013b));
    let h = format!("{h:032x}");
    format!("uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// То, что отвечает на порту модуля.
struct Web {
    uuid: String,
    about: String,
    home: Arc<dyn Home>,
    /// Кого пускать, в придачу к правилам сервера.
    allow: Allow,
    tree: Tree,
    events: events::Events,
    stop: Arc<AtomicBool>,
}

/// Поля ответа по порядку или ошибка UPnP.
type Answer = Result<Vec<(&'static str, String)>, (u16, String)>;

impl Handler for Web {
    fn admit(&self, ip: IpAddr) -> bool {
        self.home.admit(ip) && self.allow.has(ip)
    }

    fn handle(&self, r: &mut Request) -> Response {
        let no = self.home.check(r).or_else(|| (!self.allow.has(r.from.ip())).then(|| Response::text(403, "forbidden\n")));
        no.unwrap_or_else(|| self.route(r)).with("Ext", "").with("Server", SERVER)
    }
}

fn xml(code: u16, body: impl Into<String>) -> Response {
    Response::new(code).with("Content-Type", "text/xml; charset=\"utf-8\"").bytes(body.into().into_bytes())
}

impl Web {
    fn new(name: &str, home: Arc<dyn Home>, allow: Allow, tree: Tree) -> Web {
        let uuid = uuid(name);
        Web { about: about(name, &uuid), uuid, home, allow, tree, events: events::Events::default(), stop: Arc::default() }
    }

    fn route(&self, r: &mut Request) -> Response {
        let read = r.method == "GET" || r.method == "HEAD";
        match r.path.as_str() {
            "/rootDesc.xml" if read => xml(200, self.about.clone()),
            "/ctl" if r.method == "POST" => self.control(r),
            EVENTS => self.events.answer(r, self.tree.update()),
            // Это «страница устройства»: ведём на страницу сервера.
            "/" if read => Response::new(302).with("Location", self.link(r, "")),
            p if read => {
                let scpd = p.strip_prefix("/scpd/").and_then(|p| p.strip_suffix(".xml"));
                if let Some(s) = scpd.and_then(|n| SERVICES.iter().find(|s| s.name == n)) {
                    return xml(200, s.text);
                }
                let icon = p.strip_prefix("/deviceIcon/").and_then(|n| n.parse::<usize>().ok()).and_then(|i| ICONS.get(i));
                icon.map_or(Response::new(404), |(_, b)| Response::new(200).with("Content-Type", "image/png").bytes(b.to_vec()))
            }
            _ => Response::new(404),
        }
    }

    /// Адрес на порту сервера с тем же именем, по которому телевизор пришёл к нам.
    fn link(&self, r: &Request, p: &str) -> String {
        let name = ts_module::host_name(r.header("Host").unwrap_or_default());
        match self.home.https().map(|h| h.mode).filter(|m| !m.plain_media()) {
            Some(m) => format!("https://{name}:{}/{p}", m.port),
            None => format!("http://{name}:{}/{p}", self.home.port()),
        }
    }

    /// Команда телевизора (SOAP).
    fn control(&self, r: &mut Request) -> Response {
        let body = match r.body(MAX_ASK) {
            Ok(b) => b,
            Err(e) => return e.into(),
        };
        let body = String::from_utf8_lossy(&body);
        // "urn:…:service:ContentDirectory:1#Browse"
        let action = r.header("SOAPACTION").unwrap_or_default().trim().trim_matches('"').to_string();
        let (kind, action) = action.rsplit_once('#').unwrap_or_default();
        let answer = match SERVICES.iter().position(|s| s.kind == kind) {
            Some(0) => self.directory(r, action, &body),
            Some(1) => connections(action),
            Some(_) => match action {
                "IsAuthorized" | "IsValidated" => Ok(vec![("Result", "1".into())]),
                "RegisterDevice" => Ok(vec![("RegistrationRespMsg", self.uuid.clone())]),
                _ => Err(unknown()),
            },
            None => Err((401, "Invalid service".into())),
        };
        let (code, inner) = match answer {
            Ok(list) => {
                let list: Vec<String> = list.iter().map(|(k, v)| format!("<{k}>{}</{k}>", escape(v))).collect();
                (200, format!("<u:{action}Response xmlns:u=\"{kind}\">{}</u:{action}Response>", list.join("\n")))
            }
            Err((n, why)) => (
                500,
                format!(
                    "<Fault xmlns=\"http://schemas.xmlsoap.org/soap/envelope/\">\n  \
                     <faultcode>http://schemas.xmlsoap.org/soap/envelope/:Client</faultcode>\n  \
                     <faultstring>UPnPError</faultstring>\n  <detail>\n    \
                     <UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\">\n      <errorCode>{n}</errorCode>\n      \
                     <errorDescription>{}</errorDescription>\n    </UPnPError>\n  </detail>\n</Fault>",
                    escape(&why)
                ),
            ),
        };
        // Телевизоры Samsung Frame не показывают папку, если кавычки внутри записаны кодом.
        let inner = inner.replace("&#34;", "\"");
        xml(
            code,
            format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\" standalone=\"yes\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
                 s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body>{inner}</s:Body></s:Envelope>"
            ),
        )
    }

    fn directory(&self, r: &mut Request, action: &str, body: &str) -> Answer {
        let update = || self.tree.update().to_string();
        match action {
            "GetSystemUpdateID" => Ok(vec![("Id", update())]),
            "GetSortCapabilities" => Ok(vec![("SortCaps", "dc:title".into())]),
            "GetSearchCapabilities" => Ok(vec![("SearchCaps", String::new())]),
            "X_GetFeatureList" => Ok(vec![("FeatureList", include_str!("../files/samsung.xml").trim_end().into())]),
            "X_SetBookmark" => Ok(vec![]),
            "Browse" => {
                let get = |n| field(body, n).unwrap_or_default();
                let num = |n| get(n).trim().parse::<usize>().unwrap_or(0);
                let id = get("ObjectID");
                let p = tree::place(&id).ok_or_else(|| (701, format!("bad ObjectID {id}")))?;
                let base = self.link(r, "");
                let (list, all) = match &*get("BrowseFlag") {
                    "BrowseDirectChildren" => {
                        let (from, count) = (num("StartingIndex"), num("RequestedCount"));
                        self.tree.children(&p, &base, from, count, &mut || !self.stop.load(Acquire) && !r.gone())
                    }
                    "BrowseMetadata" => (vec![self.tree.about(&p, &base).ok_or((501, "meta not found".to_string()))?], 1),
                    f => return Err((600, format!("unhandled browse flag: {f}"))),
                };
                let result = format!(
                    "<DIDL-Lite xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" \
                     xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dlna=\"urn:schemas-dlna-org:metadata-1-0/\">{}</DIDL-Lite>",
                    list.concat()
                );
                Ok(vec![
                    ("Result", result),
                    ("NumberReturned", list.len().to_string()),
                    ("TotalMatches", all.to_string()),
                    ("UpdateID", update()),
                ])
            }
            _ => Err(unknown()),
        }
    }
}

fn unknown() -> (u16, String) {
    (401, "Invalid Action".into())
}

fn connections(action: &str) -> Answer {
    match action {
        "GetProtocolInfo" => Ok(vec![("Source", include_str!("../files/protocols.txt").trim_end().into()), ("Sink", String::new())]),
        "GetCurrentConnectionIDs" => Ok(vec![("ConnectionIDs", String::new())]),
        "GetCurrentConnectionInfo" => Ok([
            ("ConnectionID", "0"),
            ("RcsID", "-1"),
            ("AVTransportID", "-1"),
            ("ProtocolInfo", ""),
            ("PeerConnectionManager", ""),
            ("PeerConnectionID", "-1"),
            ("Direction", "Output"),
            ("Status", "OK"),
        ]
        .map(|(k, v)| (k, v.to_string()))
        .into()),
        _ => Err(unknown()),
    }
}

/// Описание устройства, `/rootDesc.xml`.
fn about(name: &str, uuid: &str) -> String {
    let icon = |(i, (size, _)): (usize, &(u32, &[u8]))| {
        format!(
            "       <icon>\n         <mimetype>image/png</mimetype>\n         <width>{size}</width>\n         <height>{size}</height>\n         \
             <depth>24</depth>\n         <url>/deviceIcon/{i}</url>\n       </icon>\n"
        )
    };
    let service = |s: &Service| {
        format!(
            "       <service>\n         <serviceType>{}</serviceType>\n         <serviceId>{}</serviceId>\n         \
             <SCPDURL>/scpd/{}.xml</SCPDURL>\n         <controlURL>/ctl</controlURL>\n         <eventSubURL>{}</eventSubURL>\n       </service>\n",
            s.kind, s.id, s.name, s.events
        )
    };
    include_str!("../files/rootDesc.xml")
        .trim_end()
        .replace("{icons}\n", &ICONS.iter().enumerate().map(icon).collect::<String>())
        .replace("{services}\n", &SERVICES.iter().map(service).collect::<String>())
        .replace("{uuid}", uuid)
        .replace("{name}", &escape(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;

    /// Сервер, у которого проверки входа настоящие по смыслу: свой только 127.0.0.1, имя — цифры.
    struct Fake(bool);
    impl Home for Fake {
        fn port(&self) -> u16 {
            8090
        }
        fn listen(&self) -> &[IpAddr] {
            &[]
        }
        fn version(&self) -> &'static str {
            "1"
        }
        fn admit(&self, _: IpAddr) -> bool {
            self.0
        }
        fn check(&self, r: &Request) -> Option<Response> {
            let named = r.header("Host").is_some_and(|h| h.contains("evil"));
            if !self.0 { Some(Response::text(403, "")) } else { named.then(|| Response::text(421, "")) }
        }
    }

    fn server(open: bool) -> Server {
        let web = Web::new("Зал <1>", Arc::new(Fake(open)), Allow::All, Tree { core: Arc::new(tree::tests::fake()) });
        Server::start(ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap(), Arc::new(web), Limits::default()).unwrap()
    }

    fn ask(s: &Server, head: &str, body: &str) -> String {
        let mut c = TcpStream::connect(s.addr()).unwrap();
        let host = if head.contains("Host:") { "" } else { "Host: [fd00::1]:9080\r\n" };
        write!(c, "{head}\r\n{host}Connection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut out = vec![];
        c.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }

    fn browse(s: &Server, id: &str, flag: &str, more: &str) -> String {
        let head = "POST /ctl HTTP/1.1\r\nSOAPACTION: \"urn:schemas-upnp-org:service:ContentDirectory:1#Browse\"";
        ask(s, head, &format!("<s:Body><u:Browse><ObjectID>{id}</ObjectID><BrowseFlag>Browse{flag}</BrowseFlag>{more}</u:Browse></s:Body>"))
    }

    #[test]
    fn television_browses() {
        let s = server(true);
        let r = ask(&s, "GET /rootDesc.xml HTTP/1.1", "");
        assert!(r.contains("<friendlyName>Зал &lt;1&gt;</friendlyName>") && !r.contains("{") && r.contains(SERVER), "{r}");
        for p in ["/scpd/ContentDirectory.xml", "/deviceIcon/1"] {
            assert!(ask(&s, &format!("GET {p} HTTP/1.1"), "").starts_with("HTTP/1.1 200"), "{p}");
        }
        assert!(ask(&s, "GET / HTTP/1.1", "").contains("Location: http://[fd00::1]:8090/\r\n"));
        // чего у библиотеки TorrServer быть не должно, того нет
        for p in
            ["/res?path=/etc/passwd", "/debug/pprof/", "/icon?path=x", "/subtitle?path=x", "/deviceIcon/2", "/deviceIcon/-1", "/scpd/x.xml"]
        {
            assert!(ask(&s, &format!("GET {p} HTTP/1.1"), "").starts_with("HTTP/1.1 404"), "{p}");
        }
        let a = "aa".repeat(20);
        let r = browse(&s, &format!("%2F{a}"), "DirectChildren", "");
        assert!(
            r.contains(&format!("&gt;http://[fd00::1]:8090/play/{a}/1&lt;/res&gt;")) && r.contains("<NumberReturned>2</NumberReturned>"),
            "{r}"
        );
        let r = browse(&s, &format!("%2F{a}"), "DirectChildren", "<StartingIndex>1</StartingIndex><RequestedCount>5</RequestedCount>");
        assert!(r.contains("<NumberReturned>1</NumberReturned>\n<TotalMatches>2</TotalMatches>") && !r.contains("01 a.mkv"), "{r}");
        let file = format!("%2F{a}%2F%D0%98%D0%BC%D1%8F%2F01%20a.mkv");
        let r = browse(&s, &file, "Metadata", "");
        assert!(r.contains(&format!("&lt;item id=\"{file}\"")) && r.contains(&format!("/play/{a}/1&lt;/res&gt;")), "{r}");
        let r = browse(&s, "0", "DirectChildren", "<StartingIndex>99999999999999999999</StartingIndex><RequestedCount>-1</RequestedCount>");
        assert!(r.contains("<NumberReturned>1</NumberReturned>"), "{r}");
        for (id, flag, code) in [
            ("нет", "DirectChildren", 701),
            ("0", "x", 600),
            (&"dd".repeat(20), "Metadata", 701),
            (&format!("/{}", "dd".repeat(20)), "Metadata", 501),
        ] {
            let r = browse(&s, id, flag, "");
            assert!(r.starts_with("HTTP/1.1 500") && r.contains(&format!("<errorCode>{code}<")), "{id} {flag}: {r}");
        }
        for (kind, action, want) in [
            ("schemas-upnp-org:service:ConnectionManager", "GetProtocolInfo", "http-get:*:video/*:*"),
            ("microsoft.com:service:X_MS_MediaReceiverRegistrar", "IsAuthorized", "<Result>1</Result>"),
            ("schemas-upnp-org:service:ContentDirectory", "X_GetFeatureList", "samsung.com_BASICVIEW"),
            ("schemas-upnp-org:service:ContentDirectory", "Destroy", "<errorCode>401<"),
            ("schemas-upnp-org:service:Нет", "Browse", "<errorCode>401<"),
        ] {
            let r = ask(&s, &format!("POST /ctl HTTP/1.1\r\nSOAPACTION: \"urn:{kind}:1#{action}\""), "");
            assert!(r.contains(want), "{kind} {action}: {r}");
        }
        assert!(ask(&s, "POST /ctl HTTP/1.1", "").contains("<errorCode>401<"));
        s.stop(Duration::from_secs(5));
    }

    /// Порт у модуля свой, а правила входа — сервера.
    #[test]
    fn strangers_stay_out() {
        let (s, shut) = (server(true), server(false));
        for p in ["GET /rootDesc.xml", "POST /ctl", "GET /", "SUBSCRIBE /evt/ContentDirectory", "GET /deviceIcon/0"] {
            assert!(ask(&s, &format!("{p} HTTP/1.1\r\nHost: evil.example:9080"), "").starts_with("HTTP/1.1 421"), "{p}: чужое имя");
            let r = ask(&shut, &format!("{p} HTTP/1.1"), "");
            assert!(r.starts_with("HTTP/1.1 403") && !r.contains("Зал"), "{p}: чужой адрес: {r}");
        }
        s.stop(Duration::from_secs(5));
        shut.stop(Duration::from_secs(5));
    }

    /// Строка `allow` только сужает правила сервера, а с ошибкой модуль не запускается вовсе.
    #[test]
    fn list_narrows() {
        let core = || Arc::new(tree::tests::fake());
        for (server, line, ip, ok) in [
            (true, "", "192.168.1.7", true),
            (true, "all", "8.8.8.8", true),
            (true, "home", "8.8.8.8", false),
            (true, "192.168.1.7", "192.168.1.7", true),
            (true, "192.168.1.7", "::ffff:192.168.1.7", true),
            (true, "192.168.1.7", "192.168.1.8", false),
            (false, "all", "192.168.1.7", false),
            (false, "192.168.1.7", "192.168.1.7", false),
        ] {
            let w = Web::new("a", Arc::new(Fake(server)), Allow::parse(line).unwrap(), Tree { core: core() });
            assert_eq!(w.admit(ip.parse().unwrap()), ok, "{server} {line} {ip}");
        }
        let set = [("allow".to_string(), "192.168.1.7, тв".to_string())].into();
        let c = Context { dir: Default::default(), core: core(), home: Arc::new(Fake(true)), set, direct: true, on: Default::default() };
        assert!(start(c).err().is_some_and(|e| e.contains("allow") && e.contains("тв")));
    }

    #[test]
    fn number_depends_on_name() {
        assert_eq!(uuid("Зал"), uuid("Зал"));
        assert_ne!(uuid("Зал"), uuid("Дом"));
        let parts: Vec<_> = uuid("a").strip_prefix("uuid:").unwrap().split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
    }
}
