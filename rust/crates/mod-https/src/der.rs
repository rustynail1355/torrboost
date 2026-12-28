//! Сертификат X.509 в двоичном виде (DER): сделать свой и прочитать то, что показываем на странице.
//! Подходит ли сертификат для шифрования, решает не этот разбор, а rustls.

use std::net::IpAddr;

const INT: u8 = 0x02;
const BITS: u8 = 0x03;
const OCTETS: u8 = 0x04;
const OID: u8 = 0x06;
const PRINTABLE: u8 = 0x13;
const SHORT_TIME: u8 = 0x17;
const LONG_TIME: u8 = 0x18;
const SEQ: u8 = 0x30;
const SET: u8 = 0x31;
/// Поля сертификата с номерами.
const VERSION: u8 = 0xa0;
const EXTRA: u8 = 0xa3;
const DNS: u8 = 0x82;
const IP: u8 = 0x87;

const SAN: &[u8] = &[0x55, 0x1d, 0x11];
/// Ключ P-256 до самих его 65 байт.
const P256: &[u8] = b"\x30\x59\x30\x13\x06\x07\x2a\x86\x48\xce\x3d\x02\x01\x06\x08\x2a\x86\x48\xce\x3d\x03\x01\x07\x03\x42\x00";
/// Подпись ECDSA с SHA-256.
const ECDSA: &[u8] = b"\x30\x0a\x06\x08\x2a\x86\x48\xce\x3d\x04\x03\x02";
const NAMES: &[(&[u8], &str)] = &[
    (&[0x55, 4, 3], "CN"),
    (&[0x55, 4, 5], "SERIALNUMBER"),
    (&[0x55, 4, 6], "C"),
    (&[0x55, 4, 7], "L"),
    (&[0x55, 4, 8], "ST"),
    (&[0x55, 4, 9], "STREET"),
    (&[0x55, 4, 10], "O"),
    (&[0x55, 4, 11], "OU"),
];

fn put(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = vec![tag];
    match len {
        0..0x80 => out.push(len as u8),
        0x80..0x100 => out.extend([0x81, len as u8]),
        _ => out.extend([0x82, (len >> 8) as u8, len as u8]), // длиннее 64 КБ своих не бывает
    }
    parts.iter().for_each(|p| out.extend(*p));
    out
}

/// Секунды Unix в год, месяц, день, час, минуту, секунду.
fn date(t: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (days, s) = (t.div_euclid(86400), t.rem_euclid(86400));
    // Счёт от 1 марта 0 года: високосный день — последний в году.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let d = z.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36524 - d / 146_096) / 365;
    let day = d - (365 * y + y / 4 - y / 100);
    let m = (5 * day + 2) / 153;
    let month = if m < 10 { m + 3 } else { m - 9 };
    (y + era * 400 + i64::from(month <= 2), month, day - (153 * m + 2) / 5 + 1, s / 3600, s / 60 % 60, s % 60)
}

fn unix(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    (era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468) * 86400
}

pub fn rfc3339(t: i64) -> String {
    let (y, m, d, h, min, s) = date(t);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

fn time(t: i64) -> Vec<u8> {
    let (y, m, d, h, min, s) = date(t);
    let rest = format!("{m:02}{d:02}{h:02}{min:02}{s:02}Z");
    if y < 2050 {
        put(SHORT_TIME, &[format!("{:02}{rest}", y % 100).as_bytes()])
    } else {
        put(LONG_TIME, &[format!("{y}{rest}").as_bytes()])
    }
}

/// Сертификат, который сервер выдал сам себе. `key` — открытый ключ P-256, `sign` подписывает ECDSA с SHA-256.
pub fn own<E>(
    serial: &[u8; 16],
    from: i64,
    to: i64,
    key: &[u8],
    dns: &[String],
    ips: &[IpAddr],
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, E>,
) -> Result<Vec<u8>, E> {
    let word = |id: u8, s: &str| put(SET, &[&put(SEQ, &[&put(OID, &[&[0x55, 4, id]]), &put(PRINTABLE, &[s.as_bytes()])])]);
    let name = put(SEQ, &[&word(10, "TorrServer"), &word(3, "TorrServer")]);
    let mut serial = *serial;
    serial[0] = serial[0] & 0x7f | 0x40; // положительное и без нулей впереди
    let ext = |id: &[u8], must: &[u8], v: Vec<u8>| put(SEQ, &[&put(OID, &[id]), must, &put(OCTETS, &[&v])]);
    let must = &[1, 1, 0xff];
    let ip = |ip: &IpAddr| match ip {
        IpAddr::V4(a) => put(IP, &[&a.octets()]),
        IpAddr::V6(a) => put(IP, &[&a.octets()]),
    };
    let hosts: Vec<u8> = dns.iter().map(|n| put(DNS, &[n.as_bytes()])).chain(ips.iter().map(ip)).flatten().collect();
    let extra = put(
        SEQ,
        &[
            &ext(&[0x55, 0x1d, 0x0f], must, put(BITS, &[&[7, 0x80]])), // только подпись
            &ext(&[0x55, 0x1d, 0x25], &[], put(SEQ, &[&put(OID, &[b"\x2b\x06\x01\x05\x05\x07\x03\x01"])])), // для серверов
            &ext(&[0x55, 0x1d, 0x13], must, put(SEQ, &[])),            // других сертификатов не выдаёт
            &ext(SAN, &[], put(SEQ, &[&hosts])),
        ],
    );
    let body = put(
        SEQ,
        &[
            &put(VERSION, &[&put(INT, &[&[2]])]),
            &put(INT, &[&serial]),
            ECDSA,
            &name,
            &put(SEQ, &[&time(from), &time(to)]),
            &name,
            P256,
            key,
            &put(EXTRA, &[&extra]),
        ],
    );
    let sign = sign(&body)?;
    Ok(put(SEQ, &[&body, ECDSA, &put(BITS, &[&[0], &sign])]))
}

/// Что показываем о сертификате.
#[derive(Clone, Debug, PartialEq)]
pub struct Cert {
    pub subject: String,
    pub issuer: String,
    pub from: i64,
    pub to: i64,
    pub dns: Vec<String>,
    pub ips: Vec<IpAddr>,
    /// Его сделал сам сервер, этот или TorrServer: выдан самому себе на имя TorrServer.
    pub ours: bool,
}

/// Отделяет одно значение: тег и содержимое.
fn next<'a>(b: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (&tag, rest) = b.split_first()?;
    let (&n, mut rest) = rest.split_first()?;
    let mut len = usize::from(n);
    if n >= 0x80 {
        let more = usize::from(n & 0x7f);
        if !(1..=4).contains(&more) || rest.len() < more {
            return None;
        }
        len = rest[..more].iter().try_fold(0usize, |l, b| l.checked_mul(256)?.checked_add(usize::from(*b)))?;
        rest = &rest[more..];
    }
    if rest.len() < len {
        return None;
    }
    *b = &rest[len..];
    Some((tag, &rest[..len]))
}

fn want<'a>(b: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
    next(b).filter(|(t, _)| *t == tag).map(|(_, v)| v)
}

fn read_time(b: &mut &[u8]) -> Option<i64> {
    let (tag, v) = next(b)?;
    let v = std::str::from_utf8(v).ok()?.strip_suffix('Z')?;
    if !v.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (y, rest) = match (tag, v.len()) {
        (SHORT_TIME, 12) => (v[..2].parse::<i64>().ok()?, &v[2..]),
        (LONG_TIME, 14) => (v[..4].parse().ok()?, &v[4..]),
        _ => return None,
    };
    let y = if tag == LONG_TIME { y } else { y + if y < 50 { 2000 } else { 1900 } };
    let n = |i: usize| rest[2 * i..2 * i + 2].parse::<i64>().ok();
    let (m, d) = (n(0)?, n(1)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(unix(y, m, d) + n(2)? * 3600 + n(3)? * 60 + n(4)?)
}

/// «CN=TorrServer,O=TorrServer»: с конца, как показывает TorrServer.
fn read_name(mut b: &[u8]) -> Option<String> {
    let mut out = vec![];
    while !b.is_empty() {
        let mut set = want(&mut b, SET)?;
        while !set.is_empty() {
            let mut one = want(&mut set, SEQ)?;
            let id = want(&mut one, OID)?;
            let (_, v) = next(&mut one)?;
            let name = NAMES.iter().find(|(o, _)| *o == id).map_or("?", |(_, n)| n);
            let v: String = String::from_utf8_lossy(v).chars().filter(|c| !c.is_control()).collect();
            out.push(format!("{name}={v}"));
        }
    }
    out.reverse();
    Some(out.join(","))
}

/// `None` — это не сертификат или он испорчен.
pub fn read(mut der: &[u8]) -> Option<Cert> {
    let mut all = want(&mut der, SEQ)?;
    let mut b = want(&mut all, SEQ)?;
    if b.first() == Some(&VERSION) {
        next(&mut b)?;
    }
    want(&mut b, INT)?;
    want(&mut b, SEQ)?;
    let issuer = want(&mut b, SEQ)?;
    let mut dates = want(&mut b, SEQ)?;
    let (from, to) = (read_time(&mut dates)?, read_time(&mut dates)?);
    let subject = want(&mut b, SEQ)?;
    want(&mut b, SEQ)?;
    let (mut dns, mut ips) = (vec![], vec![]);
    while let Some((tag, mut v)) = next(&mut b) {
        if tag != EXTRA {
            continue;
        }
        let mut list = want(&mut v, SEQ)?;
        while !list.is_empty() {
            let mut one = want(&mut list, SEQ)?;
            if want(&mut one, OID)? != SAN {
                continue;
            }
            let mut v = std::iter::from_fn(|| next(&mut one)).find(|(t, _)| *t == OCTETS)?.1;
            let mut names = want(&mut v, SEQ)?;
            while let Some((tag, v)) = next(&mut names) {
                match (tag, v.len()) {
                    (DNS, _) => dns.push(String::from_utf8_lossy(v).chars().filter(|c| !c.is_control()).collect()),
                    (IP, 4) => ips.push(<[u8; 4]>::try_from(v).ok()?.into()),
                    (IP, 16) => ips.push(<[u8; 16]>::try_from(v).ok()?.into()),
                    _ => {}
                }
            }
        }
    }
    let (subject_text, issuer_text) = (read_name(subject)?, read_name(issuer)?);
    let ours = issuer == subject && subject_text.split(',').filter(|p| p.starts_with("O=")).eq(["O=TorrServer"]);
    Some(Cert { subject: subject_text, issuer: issuer_text, from, to, dns, ips, ours })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (t, want) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_827_696, "2000-02-29T12:34:56Z"),
            (1_798_761_599, "2026-12-31T23:59:59Z"),
            (4_107_542_400, "2100-03-01T00:00:00Z"),
        ] {
            assert_eq!(rfc3339(t), want);
            assert_eq!(read_time(&mut &time(t)[..]), Some(t));
        }
    }

    #[test]
    fn made_and_read() {
        let (dns, ips) =
            (vec!["localhost".to_string(), "nuc.local".into()], vec!["127.0.0.1".parse().unwrap(), "fd00::5".parse().unwrap()]);
        let der = own::<()>(&[0xff; 16], 1_700_000_000, 4_200_000_000, &[4; 65], &dns, &ips, |_| Ok(vec![1; 70])).unwrap();
        let c = read(&der).unwrap();
        let name = "CN=TorrServer,O=TorrServer".to_string();
        assert_eq!(c, Cert { subject: name.clone(), issuer: name, from: 1_700_000_000, to: 4_200_000_000, dns, ips, ours: true });
        // Обрезанный или испорченный в любом месте не роняет сервер.
        for i in 0..der.len() {
            assert!(read(&der[..i]).is_none());
            for x in [0, 1, 0x7f, 0x80, 0x84, 0xff] {
                let mut bad = der.clone();
                bad[i] = x;
                let _ = read(&bad);
            }
        }
    }
}
