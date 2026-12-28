//! Кого пускать: разбор строки `allow` и проверка адреса. Один на сервер и модули, чтобы одинаковая
//! запись везде значила одно и то же.

use std::fmt;
use std::net::IpAddr;
use std::str::FromStr;

/// Адрес или подсеть: 192.168.1.5, 192.168.1.0/24, fd00::/8.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Net {
    ip: IpAddr,
    bits: u8,
}

fn full(ip: IpAddr) -> u8 {
    if ip.is_ipv4() { 32 } else { 128 }
}

/// Адрес без маски. В ошибке сказано, что именно не так: её читает человек, который ошибся.
pub fn address(s: &str) -> Result<IpAddr, String> {
    s.parse().map_err(|_| wrong(s))
}

fn wrong(s: &str) -> String {
    // Чужой текст в журнал — коротко и в одну строку.
    let shown: String = s.chars().filter(|c| !c.is_control()).take(60).collect();
    if shown.is_empty() {
        return "пустое место в списке: лишняя запятая или нет адреса".into();
    }
    let parts: Vec<_> = s.split('.').collect();
    if s.contains(':') {
        return format!("адреса IPv6 {shown} не бывает");
    }
    if !s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return format!("«{shown}» — не адрес, нужны цифры, например 192.168.1.20");
    }
    if parts.len() != 4 || parts.contains(&"") {
        return format!("адрес {shown} неполный: в нём должно быть четыре числа через точку");
    }
    match parts.iter().find(|p| p.parse::<u8>().is_err()) {
        Some(big) => format!("адреса {shown} не бывает: {big} больше 255"),
        None => format!("адрес {shown} запишите без лишних нулей впереди"),
    }
}

impl FromStr for Net {
    type Err = String;

    fn from_str(s: &str) -> Result<Net, String> {
        let (ip, bits) = s.split_once('/').map_or((s, None), |(a, b)| (a, Some(b)));
        let ip = address(ip)?;
        let v4 = ip.to_canonical(); // ::ffff:192.168.1.2 — это 192.168.1.2
        let Some(bits) = bits else { return Ok(Net { ip: v4, bits: full(v4) }) };
        if v4 != ip {
            return Err(format!("{ip}/… запишите как обычную подсеть IPv4"));
        }
        let mask = || {
            let shown: String = bits.chars().filter(|c| !c.is_control()).take(20).collect();
            format!("маска /{shown} невозможна, бывает от 0 до {}", full(ip))
        };
        let bits = bits.parse().ok().filter(|b| *b <= full(ip)).ok_or_else(mask)?;
        Ok(Net { ip, bits })
    }
}

impl fmt::Display for Net {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if self.bits == full(self.ip) { self.ip.fmt(f) } else { write!(f, "{}/{}", self.ip, self.bits) }
    }
}

impl Net {
    /// `ip` — уже без обёртки `::ffff:`.
    fn has(&self, ip: IpAddr) -> bool {
        let same = |a: &[u8], b: &[u8]| {
            let (whole, rest) = (self.bits as usize / 8, self.bits % 8);
            a[..whole] == b[..whole] && (rest == 0 || (a[whole] ^ b[whole]) >> (8 - rest) == 0)
        };
        match (ip, self.ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => same(&a.octets(), &b.octets()),
            (IpAddr::V6(a), IpAddr::V6(b)) => same(&a.octets(), &b.octets()),
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Allow {
    All,
    /// Домашние сети.
    Home,
    List(Vec<Net>),
}

impl Allow {
    /// Строка `allow` в разделе модуля: `all`, `home` или адреса и подсети через запятую. Пусто — `all`:
    /// модуль ничего не добавляет к правилам сервера. Сервер слова `all` не знает нарочно.
    pub fn parse(text: &str) -> Result<Allow, String> {
        match text.trim().to_lowercase().as_str() {
            "" | "all" => Ok(Allow::All),
            "home" => Ok(Allow::Home),
            _ => text
                .split(',')
                .map(|s| s.trim().parse())
                .collect::<Result<_, String>>()
                .map(Allow::List)
                .map_err(|e| format!("{e}. Можно all, home или адреса и подсети через запятую")),
        }
    }

    /// Сам компьютер сервера пускаем всегда.
    pub fn has(&self, ip: IpAddr) -> bool {
        let ip = ip.to_canonical();
        ip.is_loopback()
            || match self {
                Allow::All => true,
                Allow::Home => match ip {
                    IpAddr::V4(a) => a.is_private() || a.is_link_local(),
                    IpAddr::V6(a) => a.is_unique_local() || a.is_unicast_link_local(),
                },
                Allow::List(l) => l.iter().any(|n| n.has(ip)),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let check = |line: &str, list: &[(&str, bool)]| {
            let a = Allow::parse(line).unwrap();
            for (ip, ok) in list {
                assert_eq!(a.has(ip.parse().unwrap()), *ok, "{line}: {ip}");
            }
        };
        for all in ["", " All "] {
            check(all, &[("8.8.8.8", true), ("2001:db8::1", true)]);
        }
        check(
            "home",
            &[
                ("127.0.0.1", true),
                ("::1", true),
                ("192.168.1.5", true),
                ("::ffff:10.0.0.1", true),
                ("fe80::1", true),
                ("8.8.8.8", false),
                ("::ffff:8.8.8.8", false),
                ("2001:db8::1", false),
            ],
        );
        check(
            "192.168.10.0/23,8.8.8.8 , fd00::/8, ::ffff:9.9.9.9",
            &[
                ("192.168.11.200", true),
                ("::ffff:192.168.11.200", true),
                ("192.168.12.1", false),
                ("8.8.8.8", true),
                ("8.8.8.9", false),
                ("9.9.9.9", true),
                ("fd12::1", true),
                ("fe80::1", false),
                ("10.0.0.1", false),
                ("127.0.0.1", true),
            ],
        );
        check("0.0.0.0/0", &[("8.8.8.8", true), ("2001:db8::1", false)]);
    }

    /// Ошибка в одном адресе — ошибка всей строки: угадывать, кого хотели пустить, нельзя.
    #[test]
    fn mistakes() {
        for bad in [
            "nas",
            "10.0.0.0/33",
            "10.0.0.0/x",
            "10.0.0.0/",
            "::ffff:10.0.0.0/104",
            "10.0.0.1,",
            ",",
            "home, 10.0.0.1",
            "10.0.0.1 10.0.0.2",
        ] {
            assert!(Allow::parse(bad).is_err(), "{bad}");
        }
        for (bad, want) in [
            ("192.168.500.0/24", "адреса 192.168.500.0 не бывает: 500 больше 255"),
            ("192.168.1.0/40", "маска /40 невозможна, бывает от 0 до 32"),
            ("192.168.1.0/-1", "маска /-1 невозможна, бывает от 0 до 32"),
            ("fd00::/129", "маска /129 невозможна, бывает от 0 до 128"),
            ("fd00::12345/64", "адреса IPv6 fd00::12345 не бывает"),
            ("192.168.1/24", "адрес 192.168.1 неполный: в нём должно быть четыре числа через точку"),
            ("192.168.1.", "адрес 192.168.1. неполный: в нём должно быть четыре числа через точку"),
            ("192.168.01.1", "адрес 192.168.01.1 запишите без лишних нулей впереди"),
            ("тв", "«тв» — не адрес, нужны цифры, например 192.168.1.20"),
            ("", "пустое место в списке: лишняя запятая или нет адреса"),
        ] {
            assert_eq!(bad.parse::<Net>().unwrap_err(), want);
        }
        for (s, want) in
            [("::ffff:10.0.0.1", "10.0.0.1"), ("10.0.0.0/8", "10.0.0.0/8"), ("10.0.0.1/32", "10.0.0.1"), ("FD00::/8", "fd00::/8")]
        {
            assert_eq!(s.parse::<Net>().unwrap().to_string(), want);
        }
    }
}
