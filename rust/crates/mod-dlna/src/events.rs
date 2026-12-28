//! Подписка телевизора на изменения папок. Шлём только первое событие, как и TorrServer: дальше
//! телевизор спрашивает номер обновления сам. Без подтверждения и этого события часть телевизоров не покажет сервер.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::time::Duration;
use ts_http::{Request, Response};

const TIME: u64 = 1800;
/// Первых событий одновременно: каждое — недолгий поток.
const BUSY: usize = 4;
const WAIT: Duration = Duration::from_secs(2);
const BODY: &str = "<?xml version=\"1.0\"?>\n<e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">\n  <e:property>\n    \
                    <SystemUpdateID>{n}</SystemUpdateID>\n  </e:property>\n</e:propertyset>";

#[derive(Default)]
pub struct Events {
    busy: Arc<AtomicUsize>,
}

struct Turn(Arc<AtomicUsize>);

impl Drop for Turn {
    fn drop(&mut self) {
        self.0.fetch_sub(1, AcqRel);
    }
}

impl Events {
    /// `update` — номер обновления папок.
    pub fn answer(&self, r: &Request, update: u32) -> Response {
        match r.method.as_str() {
            "SUBSCRIBE" => {}
            "UNSUBSCRIBE" => return Response::new(200),
            _ => return Response::new(405).with("Allow", "SUBSCRIBE, UNSUBSCRIBE"),
        }
        let asked = r.header("TIMEOUT").and_then(|t| t.strip_prefix("Second-")?.parse().ok()).unwrap_or(TIME);
        let good = |sid: &str| Response::new(200).with("SID", sid).with("TIMEOUT", format!("Second-{}", asked.clamp(1, TIME)));
        // Продление. Подписок мы не помним: слать по ним больше нечего.
        if let Some(sid) = r.header("SID") {
            return good(sid);
        }
        let Some((to, path)) = r.header("CALLBACK").and_then(|c| callback(c, r.from.ip().to_canonical())) else {
            return Response::new(412);
        };
        let mut b = [0; 16];
        ts_sys::random(&mut b);
        let h: String = b.iter().map(|b| format!("{b:02x}")).collect();
        let sid = format!("uuid:{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]);
        let turn = Turn(self.busy.clone());
        if self.busy.fetch_add(1, AcqRel) < BUSY {
            let sid = sid.clone();
            let _ = std::thread::Builder::new().name("dlna-event".into()).stack_size(128 << 10).spawn(move || {
                let _turn = turn;
                // Ответ на подписку должен прийти раньше самого события.
                std::thread::sleep(Duration::from_millis(100));
                let _ = notify(to, &path, &sid, update);
            });
        }
        good(&sid)
    }
}

/// Куда слать событие. Только тому, кто подписался: иначе нас можно было бы послать с запросом к
/// любому устройству сети. TorrServer идёт по любому адресу.
fn callback(list: &str, from: IpAddr) -> Option<(SocketAddr, String)> {
    let one = |s: &str| {
        let url = s.split('>').next()?.strip_prefix("http://")?;
        let (at, path) = url.split_at(url.find('/').unwrap_or(url.len()));
        let at = at.parse().or_else(|_| at.trim_matches(['[', ']']).parse().map(|ip| SocketAddr::new(ip, 80))).ok()?;
        let clean = path.bytes().all(|b| b.is_ascii_graphic());
        (at.ip().to_canonical() == from && clean).then(|| (at, if path.is_empty() { "/".into() } else { path.to_string() }))
    };
    list.split('<').skip(1).take(8).find_map(one)
}

fn notify(to: SocketAddr, path: &str, sid: &str, update: u32) -> std::io::Result<()> {
    let body = BODY.replace("{n}", &update.to_string());
    let mut s = TcpStream::connect_timeout(&to, WAIT)?;
    s.set_write_timeout(Some(WAIT))?;
    s.set_read_timeout(Some(WAIT))?;
    let own = ts_contract::OWN_HEADER;
    let text = format!(
        "NOTIFY {path} HTTP/1.1\r\nHOST: {to}\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nNT: upnp:event\r\nNTS: upnp:propchange\r\n\
         SID: {sid}\r\nSEQ: 0\r\n{own}: 1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(text.as_bytes())?;
    // Ответ не нужен, но без чтения телевизор увидел бы обрыв.
    s.read(&mut [0; 512]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn only_to_the_one_who_asked() {
        let tv: IpAddr = "192.168.1.7".parse().unwrap();
        let get = |s: &str| callback(s, tv).map(|(a, p)| format!("{a} {p}"));
        assert_eq!(get("<http://192.168.1.7:49152/a?b=1>").as_deref(), Some("192.168.1.7:49152 /a?b=1"));
        assert_eq!(get("<http://10.0.0.1/x><http://192.168.1.7>").as_deref(), Some("192.168.1.7:80 /"));
        for bad in [
            "",
            "http://192.168.1.7/",
            "<http://192.168.1.1/>",
            "<http://tv.local/>",
            "<https://192.168.1.7/>",
            "<http://192.168.1.7/a b>",
            "<http://1@192.168.1.7/>",
        ] {
            assert_eq!(get(bad), None, "{bad}");
        }
    }

    #[test]
    fn first_event_comes() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = l.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let mut got = vec![0; 4096];
            let mut n = 0;
            while !got[..n].ends_with(b"</e:propertyset>") {
                n += c.read(&mut got[n..]).unwrap();
            }
            c.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            String::from_utf8_lossy(&got[..n]).into_owned()
        });
        notify(to, "/e", "uuid:1", 7).unwrap();
        let got = t.join().unwrap();
        assert!(
            got.starts_with("NOTIFY /e HTTP/1.1\r\n") && got.contains("SID: uuid:1\r\n") && got.contains("<SystemUpdateID>7<"),
            "{got}"
        );
    }
}
