//! Записи базы: чтение по одной из потока и вид, в котором их отдаёт TorrServer.

use serde::{Deserialize, Deserializer, Serialize};
use std::io::{self, BufRead};

/// Длиннее этого запись не бывает (самая большая — 2,5 КБ), значит, файл испорчен.
pub const TOO_LONG: usize = 64 << 10;

/// Поля и порядок — как в ответе TorrServer. Остальные (KPID) он отбрасывает.
#[derive(Deserialize, Serialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct Record {
    #[serde(deserialize_with = "or_default")]
    pub title: String,
    #[serde(deserialize_with = "or_default")]
    pub name: String,
    pub names: Option<Vec<Option<String>>>,
    #[serde(deserialize_with = "or_default")]
    categories: String,
    #[serde(deserialize_with = "or_default")]
    size: String,
    #[serde(deserialize_with = "or_default")]
    create_date: String,
    #[serde(deserialize_with = "or_default")]
    tracker: String,
    #[serde(deserialize_with = "or_default")]
    link: String,
    #[serde(deserialize_with = "or_default")]
    pub year: i64,
    #[serde(deserialize_with = "or_default")]
    peer: i64,
    #[serde(deserialize_with = "or_default")]
    seed: i64,
    #[serde(deserialize_with = "or_default")]
    magnet: String,
    #[serde(deserialize_with = "or_default")]
    hash: String,
    #[serde(rename = "IMDBID", deserialize_with = "or_default")]
    imdbid: String,
    #[serde(deserialize_with = "or_default")]
    video_quality: i64,
    #[serde(deserialize_with = "or_default")]
    audio_quality: i64,
}

fn or_default<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

impl Record {
    /// Запись и её время в секундах с 1970 года; None — TorrServer такую пропустил бы.
    pub fn parse(raw: &[u8]) -> Option<(Record, i64)> {
        let mut r: Record = serde_json::from_str(&String::from_utf8_lossy(raw)).ok()?;
        for n in r.names.iter_mut().flatten() {
            n.get_or_insert_default();
        }
        if r.create_date.is_empty() {
            r.create_date = "0001-01-01T00:00:00Z".into();
        }
        let (secs, text) = date(&r.create_date)?;
        r.create_date = text;
        Some((r, secs))
    }

    /// JSON байт в байт как у Go: он прячет знаки, опасные внутри HTML.
    pub fn json(&self, out: &mut Vec<u8>) {
        out.clear();
        let mut to = serde_json::Serializer::with_formatter(out, AsGo);
        self.serialize(&mut to).expect("строки и числа");
    }
}

struct AsGo;

impl serde_json::ser::Formatter for AsGo {
    fn write_string_fragment<W: ?Sized + io::Write>(&mut self, w: &mut W, text: &str) -> io::Result<()> {
        let (b, mut from) = (text.as_bytes(), 0);
        for i in 0..b.len() {
            let (hidden, n): (&[u8], usize) = match b[i] {
                b'<' => (b"\\u003c", 1),
                b'>' => (b"\\u003e", 1),
                b'&' => (b"\\u0026", 1),
                0xe2 if b[i..].starts_with("\u{2028}".as_bytes()) => (b"\\u2028", 3),
                0xe2 if b[i..].starts_with("\u{2029}".as_bytes()) => (b"\\u2029", 3),
                _ => continue,
            };
            w.write_all(&b[from..i])?;
            w.write_all(hidden)?;
            from = i + n;
        }
        w.write_all(&b[from..])
    }
}

/// Время RFC 3339: секунды с 1970 года и та же строка в записи Go. Доли секунды в сортировке
/// не участвуют: в базе их нет.
fn date(s: &str) -> Option<(i64, String)> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> {
        let d = b.get(from..from + len)?;
        d.iter().all(u8::is_ascii_digit).then(|| d.iter().fold(0, |n, c| n * 10 + (c - b'0') as i64))
    };
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    if !(at(4, b'-') && at(7, b'-') && at(10, b'T') && at(13, b':') && at(16, b':')) {
        return None;
    }
    let (y, m, d, h, min, sec) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = [31, 28 + leap as i64, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if !(1..=12).contains(&m) || d < 1 || d > days[m as usize - 1] || h > 23 || min > 59 || sec > 59 {
        return None;
    }
    let mut i = 19;
    if at(i, b'.') {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        if i == 20 {
            return None;
        }
    }
    let shift = match b.get(i)? {
        b'Z' if b.len() == i + 1 => 0,
        c @ (b'+' | b'-') if b.len() == i + 6 && at(i + 3, b':') => {
            let (zh, zm) = (num(i + 1, 2)?, num(i + 4, 2)?);
            if zh > 23 || zm > 59 {
                return None;
            }
            (zh * 60 + zm) * if *c == b'-' { -60 } else { 60 }
        }
        _ => return None,
    };
    let mut text = s[..i].to_string();
    if i > 19 {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    text += if shift == 0 { "Z" } else { &s[i..] };
    // Дней от 1970-01-01 по григорианскому календарю; год считаем с марта.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let era = y.div_euclid(400);
    let doy = (153 * m + 2) / 5 + d - 1;
    let yoe = y.rem_euclid(400);
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some((days * 86400 + h * 3600 + min * 60 + sec - shift, text))
}

/// Отдаёт объекты массива JSON по одному, не разбирая их. Ошибка — массив не закончен.
pub fn each(mut src: impl BufRead, mut f: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let bad = |why| Err(io::Error::new(io::ErrorKind::InvalidData, why));
    let (mut item, mut depth, mut text, mut slash, mut open) = (Vec::new(), 0u32, false, false, false);
    loop {
        let buf = src.fill_buf()?;
        if buf.is_empty() {
            return bad("файл базы обрывается");
        }
        let n = buf.len();
        for &c in buf {
            if !open {
                match c {
                    b'[' => open = true,
                    b' ' | b'\n' | b'\r' | b'\t' => {}
                    _ => return bad("это не база Rutor"),
                }
                continue;
            }
            if depth == 0 && c == b']' {
                return Ok(());
            }
            if depth == 0 && c != b'{' {
                continue;
            }
            if item.len() == TOO_LONG {
                return bad("файл базы испорчен");
            }
            item.push(c);
            if text {
                match c {
                    _ if slash => slash = false,
                    b'\\' => slash = true,
                    b'"' => text = false,
                    _ => {}
                }
                continue;
            }
            match c {
                b'"' => text = true,
                b'{' | b'[' => depth += 1,
                b'}' | b']' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                f(&item)?;
                item.clear();
            }
        }
        src.consume(n);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(s: &str) -> Option<String> {
        let mut out = vec![];
        Record::parse(s.as_bytes())?.0.json(&mut out);
        Some(String::from_utf8(out).unwrap())
    }

    /// Образец получен программой на Go из той же структуры, что в TorrServer.
    #[test]
    fn json_as_in_go() {
        let src = r#"{"Title":"<a> & \"б\"\u2028\t\u0001\/","Names":["x",null],"KPID":"1","CreateDate":"2012-08-15T00:00:00.500+04:00","Year":1980,"Peer":null}"#;
        let want = r#"{"Title":"\u003ca\u003e \u0026 \"б\"\u2028\t\u0001/","Name":"","Names":["x",""],"Categories":"","Size":"","CreateDate":"2012-08-15T00:00:00.5+04:00","Tracker":"","Link":"","Year":1980,"Peer":0,"Seed":0,"Magnet":"","Hash":"","IMDBID":"","VideoQuality":0,"AudioQuality":0}"#;
        assert_eq!(turn(src).unwrap(), want);
        assert!(turn("{}").unwrap().contains(r#""Names":null,"Categories":"","Size":"","CreateDate":"0001-01-01T00:00:00Z""#));
        assert!(turn(r#"{"Year":"x"}"#).is_none());
        assert!(turn(r#"{"CreateDate":"вчера"}"#).is_none());
    }

    #[test]
    fn dates() {
        assert_eq!(date("1970-01-01T00:00:00Z").unwrap(), (0, "1970-01-01T00:00:00Z".into()));
        assert_eq!(date("2012-08-15T00:00:00+04:00").unwrap().0, 1344974400);
        assert_eq!(date("2024-02-29T23:59:59-01:30").unwrap().0, 1709256599);
        assert_eq!(date("0001-01-01T00:00:00Z").unwrap().0, -62135596800);
        assert_eq!(date("2020-01-01T00:00:00.000+00:00").unwrap().1, "2020-01-01T00:00:00Z");
        for s in [
            "",
            "2023-02-29T00:00:00Z",
            "2020-01-01T00:00:00",
            "2020-01-01T00:00:00.Z",
            "2020-01-01 00:00:00Z",
            "2020-01-01T00:00:00Zz",
            "2020-01-01T00:00:00+0400",
        ] {
            assert!(date(s).is_none(), "{s}");
        }
    }

    #[test]
    fn splits_array() {
        let run = |s: &str| {
            let mut out = vec![];
            each(io::BufReader::with_capacity(3, s.as_bytes()), |b| {
                out.push(String::from_utf8_lossy(b).into_owned());
                Ok(())
            })
            .map(|_| out)
        };
        assert_eq!(run(r#" [{"a":"}\"]"}, null, {"b":[{}]}] "#).unwrap(), [r#"{"a":"}\"]"}"#, r#"{"b":[{}]}"#]);
        assert_eq!(run("[]").unwrap(), Vec::<String>::new());
        // Предел действует и внутри строки: иначе одна запись заняла бы всю память.
        let long = "x".repeat(TOO_LONG);
        assert!(run(&format!("[{{\"a\":\"{long}")).unwrap_err().to_string().contains("испорчен"));
        assert!(run(&format!("[{{\"a\":\"{long}\"}}]")).is_err());
        assert!(run(r#"[{"a":1}"#).is_err() && run("<html>").is_err() && run("").is_err());
    }
}
