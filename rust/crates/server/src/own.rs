//! Адреса, по которым сервер попал бы сам в себя. Ссылка или трекер из чужой раздачи вида
//! `http://127.0.0.1:8090/shutdown` иначе управляли бы сервером его же руками.

use std::net::{IpAddr, UdpSocket};

/// Адрес этой машины: только на нём можно открыть порт.
fn mine(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || ip.is_unspecified() || UdpSocket::bind((ip, 0)).is_ok()
}

/// Имя и порт из адреса. `Some(Err)` — порт не разобрать, `None` — это не адрес.
fn place(url: &str) -> Option<Result<(&str, u16), ()>> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#', '\\']).next().unwrap_or("").rsplit('@').next().unwrap_or("");
    let safe = scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss");
    let (name, port) = match host.rsplit_once(':').filter(|(n, _)| !n.contains(':') || n.ends_with(']')) {
        Some((n, p)) => (n, p.parse().ok()),
        None => (host, Some(if safe { 443 } else { 80 })),
    };
    Some(port.map(|p| (name.trim_start_matches('[').trim_end_matches(']'), p)).ok_or(()))
}

pub fn port(url: &str) -> Option<u16> {
    place(url)?.ok().map(|(_, p)| p)
}

/// `true` — ссылка ведёт на порт `port` этой машины или её адрес не разобрать. Ждёт DNS.
pub fn points_here(url: &str, port: u16) -> bool {
    match place(url) {
        None => false,
        Some(Err(())) => true,
        // Имя, которого нет, никуда не приведёт.
        Some(Ok(to)) => to.1 == port && ts_names::find(to.0, to.1).is_ok_and(|l| l.iter().any(|a| mine(a.ip()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_addresses() {
        for u in [
            "http://127.0.0.1:8090/shutdown",
            "udp://127.1.2.3:8090",
            "http://[::1]:8090/",
            "http://a@localhost:8090/x",
            "http://0.0.0.0:8090",
            "http://[::ffff:127.0.0.1]:8090/",
            "http://x:y",
        ] {
            assert!(points_here(u, 8090), "{u}");
        }
        for u in ["http://127.0.0.1:8091/a", "http://192.0.2.1:8090/a", "http://192.0.2.1/a", "magnet:?xt=1", "0123"] {
            assert!(!points_here(u, 8090), "{u}");
        }
        assert!(points_here("http://127.0.0.1/", 80) && points_here("https://127.0.0.1/", 443));
    }
}
