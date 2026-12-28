//! Адрес запроса: разбор, перенаправления, кодирование.

use std::net::IpAddr;

#[derive(Clone, Debug, PartialEq)]
pub struct Url {
    pub tls: bool,
    /// Имя или адрес, у IPv6 — без скобок.
    pub host: String,
    pub port: u16,
    /// Путь с параметрами.
    pub path: String,
    /// `имя:пароль`, уже раскодированные.
    pub auth: Option<Vec<u8>>,
}

impl Url {
    pub fn new(s: &str) -> Option<Url> {
        if s.contains(char::is_control) {
            return None;
        }
        let (scheme, rest) = s.split_once("://")?;
        let tls = match scheme.to_ascii_lowercase().as_str() {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        let rest = rest.split('#').next().unwrap_or("");
        let (place, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (who, place) = place.rsplit_once('@').map_or((None, place), |(w, p)| (Some(w), p));
        // Двоеточие внутри [адреса IPv6] порт не отделяет.
        let (host, port) = match place.rsplit_once(':').filter(|(_, p)| !p.contains(']')) {
            Some((h, p)) => (h, p.parse().ok()?),
            None => (place, if tls { 443 } else { 80 }),
        };
        let host = match host.strip_prefix('[') {
            Some(v6) => v6.strip_suffix(']').filter(|h| h.parse::<std::net::Ipv6Addr>().is_ok())?,
            None => host,
        };
        let name = |h: &str| !h.is_empty() && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
        if host.parse::<IpAddr>().is_err() && !name(host) {
            return None;
        }
        // Русские буквы и пробелы в адресе кодируем, готовые %xx не трогаем.
        let mut full = String::from(if path.starts_with('/') { "" } else { "/" });
        for b in path.bytes() {
            if b.is_ascii_graphic() { full.push(b as char) } else { full.push_str(&format!("%{b:02X}")) }
        }
        let auth = who.map(|w| {
            let w = unescape(w);
            if w.contains(&b':') { w } else { [&w[..], b":"].concat() }
        });
        Some(Url { tls, host: host.into(), port, path: full, auth })
    }

    /// Адрес целиком, без имени и пароля.
    pub fn text(&self) -> String {
        format!("{}://{}{}", if self.tls { "https" } else { "http" }, self.host_header(), self.path)
    }

    /// Чей это сервер: на другой пароли и ключи не уходят.
    pub fn place(&self) -> (bool, String, u16) {
        (self.tls, self.host.to_ascii_lowercase(), self.port)
    }

    pub fn host_header(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == if self.tls { 443 } else { 80 } { host } else { format!("{host}:{}", self.port) }
    }

    /// Куда ведёт перенаправление с этого адреса.
    pub fn join(&self, to: &str) -> Option<Url> {
        let scheme = if self.tls { "https" } else { "http" };
        let bare = self.path.split('?').next().unwrap_or("/");
        let path = match to {
            _ if to.split(['/', '?', '#']).next().is_some_and(|s| s.contains(':')) => return Url::new(to),
            _ if to.starts_with("//") => return Url::new(&format!("{scheme}:{to}")),
            _ if to.starts_with('/') => to.to_string(),
            _ if to.starts_with('?') => format!("{bare}{to}"),
            _ => format!("{}/{to}", bare.rsplit_once('/').map_or("", |(dir, _)| dir)),
        };
        let next = Url::new(&format!("{scheme}://{}{path}", self.host_header()))?;
        Some(Url { auth: self.auth.clone(), ..next })
    }
}

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let hex = |i: usize| b.get(i).and_then(|c| (*c as char).to_digit(16));
    let (mut out, mut i) = (vec![], 0);
    while i < b.len() {
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(x), Some(y)) => {
                out.push((x << 4 | y) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Значение параметра в адресе.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { out.push(b as char) } else { out.push_str(&format!("%{b:02X}")) }
    }
    out
}

pub fn base64(b: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c.iter().fold(0u32, |n, b| n << 8 | *b as u32) << (8 * (3 - c.len()));
        for i in 0..4 {
            out.push(if i <= c.len() { ABC[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    out
}
