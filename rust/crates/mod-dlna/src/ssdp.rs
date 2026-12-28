//! Объявление медиасервера в сети (SSDP): телевизор спрашивает «кто здесь?», мы отвечаем адресом
//! описания. Раз в полминуты напоминаем о себе сами. Слова и сроки — как у TorrServer.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use ts_allow::Allow;
use ts_lan::{Out, Talk};

pub static GROUPS: [SocketAddr; 1] = [SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900)];
/// За столько секунд без напоминаний телевизор нас забудет.
const MAX_AGE: u64 = 75;
/// Дольше телевизор ответа не ждёт, что бы он ни просил (UPnP 1.1).
const MX: u64 = 5;

pub struct Ssdp {
    /// `uuid:…`
    pub uuid: String,
    /// Порт, на котором лежит описание.
    pub port: u16,
    /// Кому отвечать. Напоминания слышит вся сеть, но в них только адрес: ни имени, ни раздач.
    pub allow: Allow,
}

impl Ssdp {
    /// Всё, чем мы себя называем.
    fn kinds(&self) -> Vec<&str> {
        let mut v = vec!["upnp:rootdevice", &self.uuid, "urn:schemas-upnp-org:device:MediaServer:1"];
        v.extend(crate::SERVICES.iter().map(|s| s.kind));
        v
    }

    fn usn(&self, kind: &str) -> String {
        if kind == self.uuid { kind.into() } else { format!("{}::{kind}", self.uuid) }
    }

    fn location(&self, ip: IpAddr) -> String {
        format!("http://{}/rootDesc.xml", SocketAddr::new(ip, self.port))
    }

    fn notify(&self, kind: &str, word: &str, more: &str) -> Vec<u8> {
        let (all, server, usn) = (GROUPS[0], crate::SERVER, self.usn(kind));
        format!("NOTIFY * HTTP/1.1\r\nHOST: {all}\r\nNT: {kind}\r\nNTS: ssdp:{word}\r\nSERVER: {server}\r\nUSN: {usn}\r\n{more}\r\n")
            .into_bytes()
    }

    fn reply(&self, kind: &str, ip: IpAddr) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nCache-Control: max-age={MAX_AGE}\r\nExt: \r\nLocation: {}\r\nServer: {}\r\nSt: {kind}\r\nUsn: {}\r\nContent-Length: 0\r\n\r\n",
            self.location(ip),
            crate::SERVER,
            self.usn(kind),
        )
        .into_bytes()
    }
}

/// О чём спросили и сколько секунд ждут ответа. `None` — это не вопрос.
fn search(data: &[u8]) -> Option<(String, u64)> {
    let text = std::str::from_utf8(data).ok()?;
    let mut lines = text.split("\r\n");
    lines.next().filter(|l| l.starts_with("M-SEARCH * HTTP/"))?;
    let field = |name: &str| {
        let (_, v) = text.split("\r\n").skip(1).filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name))?;
        Some(v.trim())
    };
    field("man").filter(|m| *m == "\"ssdp:discover\"")?;
    let mx = field("mx").and_then(|v| v.parse().ok()).unwrap_or(1);
    Some((field("st")?.into(), mx.clamp(1, MX)))
}

/// Случайная задержка: иначе все ответы сети пришли бы телевизору разом.
fn within(d: Duration) -> Duration {
    let mut b = [0; 4];
    ts_sys::random(&mut b);
    d.mul_f64(u32::from_le_bytes(b) as f64 / u32::MAX as f64)
}

impl Talk for Ssdp {
    fn beat(&mut self, out: &mut Out) {
        for ear in 0..out.ears.len() {
            // Адреса IPv6 не называем: группа работает по IPv4, и часть телевизоров на них теряется.
            let addrs: Vec<IpAddr> = out.ears[ear].link.addrs.iter().copied().filter(IpAddr::is_ipv4).collect();
            for ip in addrs {
                let more = format!("CACHE-CONTROL: max-age={MAX_AGE}\r\nLOCATION: {}\r\n", self.location(ip));
                for kind in self.kinds() {
                    out.send(ear, None, within(Duration::from_millis(100)), self.notify(kind, "alive", &more));
                }
            }
        }
    }

    fn heard(&mut self, out: &mut Out, ear: usize, from: SocketAddr, data: &[u8]) {
        if !self.allow.has(from.ip()) {
            return;
        }
        let Some((st, mx)) = search(data) else { return };
        // Спросивший из чужой сети по нашему адресу не придёт.
        let Some(ip) = out.ears[ear].link.facing(from.ip()) else { return };
        for kind in self.kinds().into_iter().filter(|k| st == "ssdp:all" || st == *k) {
            out.send(ear, Some(from), within(Duration::from_secs(mx)), self.reply(kind, ip));
        }
    }

    fn bye(&mut self, out: &mut Out) {
        for ear in 0..out.ears.len() {
            self.kinds().iter().for_each(|k| out.send(ear, None, Duration::ZERO, self.notify(k, "byebye", "")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_searches() {
        let ask = |s: &str| search(s.replace('\n', "\r\n").as_bytes());
        let ok = |st: &str, mx| Some((st.to_string(), mx));
        assert_eq!(
            ask("M-SEARCH * HTTP/1.1\nHOST: 239.255.255.250:1900\nMAN: \"ssdp:discover\"\nMX: 3\nST: ssdp:all\n\n"),
            ok("ssdp:all", 3)
        );
        assert_eq!(ask("M-SEARCH * HTTP/1.1\nst:upnp:rootdevice\nman:\"ssdp:discover\"\nmx: 100\n\n"), ok("upnp:rootdevice", MX));
        assert_eq!(ask("M-SEARCH * HTTP/1.1\nMAN: \"ssdp:discover\"\nMX: x\nST: a\n\n"), ok("a", 1));
        for bad in [
            "",
            "NOTIFY * HTTP/1.1\nMAN: \"ssdp:discover\"\nST: a\n\n",
            "M-SEARCH * HTTP/1.1\nST: a\n\n",
            "M-SEARCH * HTTP/1.1\nMAN: \"ssdp:discover\"\n\n",
        ] {
            assert_eq!(ask(bad), None, "{bad:?}");
        }
        assert!(search(&[0xff; 100]).is_none());
        assert!((0..100).all(|_| within(Duration::from_secs(1)) <= Duration::from_secs(1)));
    }

    #[test]
    fn says_who_we_are() {
        let s = Ssdp { uuid: "uuid:1".into(), port: 9080, allow: Allow::All };
        assert_eq!(s.kinds().len(), 6);
        let r = String::from_utf8(s.reply("upnp:rootdevice", "192.168.1.5".parse().unwrap())).unwrap();
        assert!(r.contains("Location: http://192.168.1.5:9080/rootDesc.xml\r\n") && r.contains("Usn: uuid:1::upnp:rootdevice\r\n"), "{r}");
        let n = String::from_utf8(s.notify("uuid:1", "byebye", "")).unwrap();
        assert!(n.contains("USN: uuid:1\r\n") && n.ends_with("\r\n\r\n"), "{n}");
    }
}
