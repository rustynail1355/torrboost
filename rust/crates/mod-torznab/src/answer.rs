//! Ответ Jackett или Prowlarr и вид, в котором его отдаёт TorrServer.

use crate::xml::{Event, Reader, value};
use serde::Serialize;
use std::time::SystemTime;
use ts_http::unescape;

/// Поля и порядок — как в ответе TorrServer; `names`, `year` и остальные он тоже не заполняет.
#[derive(Serialize, Default)]
#[serde(rename_all = "PascalCase")]
pub struct Found {
    title: String,
    name: String,
    names: Option<()>,
    categories: &'static str,
    size: String,
    create_date: String,
    tracker: String,
    link: String,
    year: u8,
    peer: i64,
    seed: i64,
    magnet: String,
    hash: String,
    #[serde(rename = "IMDBID")]
    imdb: &'static str,
    video_quality: u8,
    audio_quality: u8,
}

#[derive(Default)]
struct Item {
    title: String,
    link: String,
    date: String,
    size: String,
    jackett: String,
    prowlarr: String,
    enclosure: Option<(String, String)>,
    magnet: String,
    seeds: String,
    peers: String,
}

/// Название длиннее не покажет никто, а в ответе оно стоит дважды, и каждая скобка в нём занимает шесть знаков.
const TITLE: usize = 1000;

fn num(s: &str) -> i64 {
    s.trim().parse().unwrap_or(0)
}

/// Что сервер сказал об ошибке: `<error code="100" description="Invalid API Key"/>`.
fn refusal(sets: &str) -> String {
    let get = |n| value(sets, n).filter(|v| !v.is_empty());
    format!("api error: {}", get("description").or(get("code")).unwrap_or_default().chars().take(300).collect::<String>())
}

/// Не больше `max` раздач.
pub fn found(xml: &str, max: usize) -> Result<Vec<Found>, String> {
    let (mut r, mut path, mut out, mut item) = (Reader::new(xml), vec![], vec![], Item::default());
    let mut root = "";
    while let Some(e) = r.next()? {
        match e {
            Event::Open("error", sets) if path.is_empty() => return Err(refusal(sets)),
            Event::Open(name, sets) => {
                if path.is_empty() {
                    root = name;
                }
                path.push(name);
                let get = |n| value(sets, n).unwrap_or_default().into_owned();
                match path.get(1..).unwrap_or_default() {
                    ["channel", "item"] => item = Item::default(),
                    ["channel", "item", "enclosure"] if item.enclosure.is_none() => item.enclosure = Some((get("url"), get("length"))),
                    ["channel", "item", "attr"] => match &*get("name") {
                        "magneturl" => item.magnet = get("value"),
                        "seeders" => item.seeds = get("value"),
                        "peers" => item.peers = get("value"),
                        _ => {}
                    },
                    ["channel", "item", field] => {
                        // Повторённое поле заменяет прежнее, как в Go.
                        if let Some(f) = item.field(field) {
                            f.clear();
                        }
                    }
                    _ => {}
                }
            }
            Event::Close(_) => {
                if path.get(1..) == Some(&["channel", "item"]) {
                    if out.len() >= max {
                        ts_sys::log!("search_torznab: раздач слишком много, беру первые {max}");
                        break;
                    }
                    out.push(std::mem::take(&mut item).found());
                }
                path.pop();
            }
            Event::Text(t) => {
                if let ["channel", "item", field] = path.get(1..).unwrap_or_default()
                    && let Some(f) = item.field(field)
                {
                    f.push_str(&t);
                }
            }
        }
    }
    // Вместо ответа бывает страница входа: пустой список без объяснений сбил бы с толку.
    if out.is_empty() && root != "rss" { Err(unexpected(root)) } else { Ok(out) }
}

fn unexpected(root: &str) -> String {
    format!("unexpected xml root: {}", root.chars().take(50).collect::<String>())
}

/// Ответ на `t=caps`: сервер на месте и ключ ему подошёл.
pub fn caps(xml: &str) -> Result<(), String> {
    match Reader::new(xml).next()? {
        Some(Event::Open("caps", _)) => Ok(()),
        Some(Event::Open("error", sets)) => Err(refusal(sets)),
        Some(Event::Open(name, _)) => Err(unexpected(name)),
        _ => Err("this is not XML".into()),
    }
}

impl Item {
    fn field(&mut self, name: &str) -> Option<&mut String> {
        Some(match name {
            "title" => &mut self.title,
            "link" => &mut self.link,
            "pubDate" => &mut self.date,
            "size" => &mut self.size,
            "jackettindexer" => &mut self.jackett,
            "prowlarrindexer" => &mut self.prowlarr,
            _ => return None,
        })
    }

    fn found(mut self) -> Found {
        if let Some((at, _)) = self.title.char_indices().nth(TITLE) {
            self.title.truncate(at);
            self.title.shrink_to_fit();
        }
        let (link, len) = self.enclosure.unwrap_or((self.link, self.size));
        let magnet = if self.magnet.is_empty() && link.starts_with("magnet:") { link.clone() } else { self.magnet };
        Found {
            name: self.title.clone(),
            title: self.title,
            size: size(num(&len)),
            create_date: date(&self.date).or_else(|| date(&httpdate::fmt_http_date(SystemTime::now()))).unwrap_or_default(),
            tracker: if self.jackett.is_empty() { self.prowlarr } else { self.jackett },
            link,
            peer: num(&self.peers),
            seed: num(&self.seeds),
            hash: hash(&magnet).unwrap_or_default(),
            magnet,
            ..Found::default()
        }
    }
}

fn hash(magnet: &str) -> Option<String> {
    let xt = magnet.strip_prefix("magnet:?")?.split('&').find_map(|p| p.strip_prefix("xt="))?;
    unescape(xt, true).strip_prefix("urn:btih:").map(Into::into)
}

fn size(n: i64) -> String {
    if n < 1024 {
        return format!("{n} B");
    }
    let step = n.ilog2() / 10;
    format!("{:.1} {}iB", n as f64 / (1u64 << (10 * step)) as f64, ["", "K", "M", "G", "T", "P", "E"][step as usize])
}

/// `Tue, 01 Dec 2026 10:00:00 +0300` → `2026-12-01T10:00:00+03:00`. Пояс, названный буквами, считается
/// всемирным временем, как в Go.
fn date(s: &str) -> Option<String> {
    let w: Vec<&str> = s.split_once(',')?.1.split_whitespace().collect();
    let [day, month, year, time, zone] = w[..] else { return None };
    let two = |s: &str, top: u32| s.parse::<u32>().ok().filter(|n| s.len() <= 2 && *n <= top);
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = months.iter().position(|m| *m == month)? + 1;
    let year = year.parse::<u32>().ok().filter(|_| year.len() == 4)?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, 28 + leap as u32, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
    let day = two(day, days).filter(|d| *d > 0)?;
    let t: Vec<u32> = time.split(':').zip([23, 59, 59]).map(|(p, top)| two(p, top)).collect::<Option<_>>()?;
    let [h, m, sec] = t[..] else { return None };
    let zone = match zone.as_bytes() {
        [b'+' | b'-', rest @ ..] if rest.len() == 4 && rest.iter().all(u8::is_ascii_digit) => {
            if rest == b"0000" {
                "Z".into()
            } else {
                format!("{}:{}", &zone[..3], &zone[3..])
            }
        }
        z if (3..=4).contains(&z.len()) && z.iter().all(u8::is_ascii_uppercase) => "Z".into(),
        _ => return None,
    };
    Some(format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{sec:02}{zone}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_in_go() {
        for (n, want) in [
            (-1, "-1 B"),
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1610612736, "1.5 GiB"),
            (1048575, "1024.0 KiB"),
            (i64::MAX, "8.0 EiB"),
        ] {
            assert_eq!(size(n), want);
        }
        for (s, want) in [
            ("Tue, 01 Dec 2026 10:00:00 +0300", Some("2026-12-01T10:00:00+03:00")),
            ("Tue, 01 Dec 2026 10:00:00 GMT", Some("2026-12-01T10:00:00Z")),
            ("Thu, 29 Feb 2024 23:59:59 -0000", Some("2024-02-29T23:59:59Z")),
            ("Sat, 29 Feb 2025 00:00:00 GMT", None),
            ("Tue, 01 Dec 2026 24:00:00 GMT", None),
            ("Tue, 01 Dec 2026 10:00 GMT", None),
            ("Tue, 01 Dec 2026 10:00:00 +щ1", None),
            ("2026-12-01", None),
            ("", None),
        ] {
            assert_eq!(date(s).as_deref(), want, "{s}");
        }
        assert_eq!(hash("magnet:?dn=a&xt=urn%3Abtih%3AABC&tr=x").as_deref(), Some("ABC"));
        assert!(hash("magnet:?xt=urn:btmh:1").is_none() && hash("http://a").is_none());
    }

    #[test]
    fn items() {
        let xml = r#"<rss><channel><title>не раздача</title><atom:link href="x"/>
            <item><title>Ф &amp; <![CDATA[<1>]]></title><link>http://l/1</link><size> 512 </size><jackettindexer id="a">R</jackettindexer>
            <torznab:attr name="magneturl" value="magnet:?xt=urn:btih:ABC&amp;tr=x"/><torznab:attr name="seeders" value="7"/><newznab:attr name="peers" value="щ"/></item>
            <item><title>2</title><link>http://l/2</link><prowlarrindexer>P</prowlarrindexer><enclosure url="magnet:?xt=urn:btih:D" length="1024"/><enclosure url="z"/></item>
            <item/></channel></rss>"#;
        let f = found(xml, 9).unwrap();
        assert_eq!(found(xml, 2).unwrap().len(), 2);
        let show = |f: &Found| format!("{}|{}|{}|{}|{}|{}|{}|{}", f.title, f.link, f.size, f.tracker, f.magnet, f.hash, f.seed, f.peer);
        assert_eq!(show(&f[0]), "Ф & <1>|http://l/1|512 B|R|magnet:?xt=urn:btih:ABC&tr=x|ABC|7|0");
        assert_eq!(show(&f[1]), "2|magnet:?xt=urn:btih:D|1.0 KiB|P|magnet:?xt=urn:btih:D|D|0|0");
        assert_eq!((f.len(), f[2].size.as_str(), f[2].create_date.len()), (3, "0 B", 20));
        assert_eq!(found(r#"<error code="100" description="Invalid API Key"/>"#, 9).err().unwrap(), "api error: Invalid API Key");
        assert!(found("<rss><channel/></rss>", 9).unwrap().is_empty() && found("<html><body>вход</body></html>", 9).is_err());
        assert!(found("<rss><channel><item>", 9).is_err());
        let long = format!("<rss><channel><item><title><![CDATA[{}]]></title></item></channel></rss>", "<я".repeat(TITLE));
        assert_eq!(found(&long, 9).unwrap()[0].name, "<я".repeat(TITLE / 2));
    }

    /// Что бы ни прислал сервер, поиск не падает.
    #[test]
    fn spoiled() {
        let good = "<rss><channel><item><title>Ф&amp;</title><attr name='magneturl' value='magnet:?xt=urn:btih:A'/><pubDate>Tue, 01 Dec 2026 10:00:00 +0300</pubDate><enclosure url='a' length='99999'/></item></channel></rss>";
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize
        };
        for _ in 0..20_000 {
            let mut s: Vec<char> = good.chars().collect();
            for _ in 0..1 + next() % 3 {
                let (a, b) = (next() % s.len(), next() % 40);
                match next() % 3 {
                    0 => drop(s.drain(a..(a + b).min(s.len()))),
                    1 => s[a] = ['<', '>', '/', '&', '\'', '"', 'щ', '-', '+'][b % 9],
                    _ => s.truncate(a.max(1)),
                }
                if s.is_empty() {
                    break;
                }
            }
            let s: String = s.into_iter().collect();
            let _ = (found(&s, 9), caps(&s));
        }
        assert!(found("<![CDATA[x]]>", 9).is_err());
    }

    #[test]
    fn is_it_there() {
        assert!(caps("<?xml version='1.0'?><caps><server/></caps>").is_ok());
        assert_eq!(caps("<error code='100'/>").unwrap_err(), "api error: 100");
        assert_eq!(caps("<html>").unwrap_err(), "unexpected xml root: html");
        assert!(caps("Не найдено").is_err());
    }
}
