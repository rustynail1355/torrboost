//! Служебные адреса TorrServer, которые читает человек или старая страница: `/stat`, `/magnets` и
//! `/storage/settings`.

use crate::app::{App, error, json};
use crate::guard::{danger, private_but_sites};
use serde_json::{Value, json as js};
use std::fmt::Write;
use ts_http::{Request, Response, unescape};

/// `GET /stat`: качалка словами, для поиска неполадок. Здесь адреса пиров, поэтому чужим сайтам закрыто.
pub fn stat(app: &App, r: &Request) -> Result<Response, Response> {
    private_but_sites(r, &[])?;
    let mut out = String::new();
    let Ok(engine) = app.lib.engine() else { return Ok(Response::text(200, "Torrent client is not connected\n")) };
    let list = engine.list();
    let _ = writeln!(out, "TorrServer Boost {}\nListen port: {}\nTorrents: {}", crate::version::VERSION, engine.port(), list.len());
    for t in list {
        let s = &t.stats;
        let _ = writeln!(out, "\n{}\n{} {:?}, {} bytes, pieces of {}", line(&t.name), t.hash, t.phase, t.size, t.piece_len);
        let _ = writeln!(out, "down {:.0} B/s, up {:.0} B/s, cached {}", s.down_speed, s.up_speed, s.loaded);
        let _ = writeln!(out, "read {} (useful {}), written {}", s.read, s.read_useful, s.written);
        let _ = writeln!(out, "pieces good {}, bad {}; blocks wasted {}", s.pieces_good, s.pieces_bad, s.blocks_wasted);
        let _ = writeln!(
            out,
            "peers: {} active ({} seeders, {} uTP), {} known, {} pending, {} dialing",
            s.peers_active, s.seeders, s.peers_utp, s.peers_known, s.peers_pending, s.peers_dialing
        );
        for (from, o) in ts_contract::Origin::ALL.iter().zip(s.origins).filter(|x| x.1 != Default::default()) {
            let _ = writeln!(out, "  from {}: {} known, {} answered, {} active", from.name(), o.known, o.met, o.active);
        }
        for p in engine.peers(t.hash).unwrap_or_default() {
            let how = if p.utp { "uTP" } else { "TCP" };
            let _ = writeln!(
                out,
                "  {} {how} from {}{}{} has {:.0}%, down {:.0} B/s, up {:.0} B/s, useful {}, {}",
                p.addr,
                p.origin.name(),
                if p.encrypted { " encrypted" } else { "" },
                if p.choked { " choked" } else { "" },
                p.has * 100.,
                p.down_speed,
                p.up_speed,
                p.useful,
                line(&p.client)
            );
        }
    }
    Ok(Response::text(200, out).with("Cache-Control", "no-store").with("X-Content-Type-Options", "nosniff"))
}

/// Имена присылают чужие люди: перевод строки в них подделал бы соседнюю строку.
fn line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// `GET /magnets`: страница со ссылками magnet на всё, что записано в базе.
pub fn magnets(app: &App, r: &Request) -> Result<Response, Response> {
    private_but_sites(r, &[])?;
    let mut out = String::from("<div>");
    for (t, _) in app.lib.all().iter().filter(|(t, _)| app.lib.stored(t.hash)) {
        let mut link = format!("magnet:?xt=urn:btih:{}", t.hash);
        if !t.name.is_empty() {
            link += &format!("&dn={}", query(&t.name));
        }
        t.trackers.iter().for_each(|a| link += &format!("&tr={}", query(a)));
        let _ = write!(out, "<p><a href='{link}'>magnet:?xt=urn:btih:{}</a></p>", t.hash);
    }
    out += "</div>";
    let resp = Response::new(200).with("Content-Type", "text/html; charset=utf-8");
    Ok(resp.with("Content-Security-Policy", "default-src 'none'").bytes(out.into()))
}

/// Как `url.QueryEscape` в Go: пробел — плюс, остаются буквы, цифры и `-_.~`. Кавычек и скобок не
/// остаётся, поэтому в разметку можно вставлять как есть.
fn query(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b' ' => out.push('+'),
            b if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) => out.push(b as char),
            b => out += &format!("%{b:02X}"),
        }
    }
    out
}

/// `/storage/settings`: где лежат настройки и отметки. У нас всегда в файлах JSON, поэтому `bbolt` —
/// отказ, а не молчаливое согласие.
pub fn storage(app: &App, r: &mut Request) -> Result<Response, Response> {
    if r.method == "GET" {
        return Ok(json(&js!({ "settings": "json", "viewed": "json", "viewedCount": app.viewed.all().len() })));
    }
    danger(r)?;
    if app.conf.now().yes("server.read_only") {
        return Err(error(403, "Read-only mode"));
    }
    let form = r.header("Content-Type").is_some_and(|t| t.starts_with("application/x-www-form-urlencoded"));
    let body = r.body(16 << 10)?;
    let asked: Vec<(String, String)> = if form {
        let text = String::from_utf8_lossy(&body).into_owned();
        let pair = |p: &str| p.split_once('=').map(|(k, v)| (unescape(k, true), unescape(v, true)));
        text.split('&').filter_map(pair).filter(|(_, v)| !v.is_empty()).collect()
    } else {
        let v: Value = serde_json::from_slice(&body).map_err(|e| error(400, &e.to_string()))?;
        let all = v.as_object().ok_or_else(|| error(400, "an object is needed"))?;
        let text = |(k, v): (&String, &Value)| Some((k.clone(), v.as_str()?.to_string()));
        all.iter().map(text).collect::<Option<_>>().ok_or_else(|| error(400, "values must be strings"))?
    };
    if asked.is_empty() {
        return Err(error(400, "No preferences provided"));
    }
    for (k, v) in asked.iter().filter(|(k, v)| ["settings", "viewed"].contains(&k.as_str()) && !v.is_empty()) {
        match v.as_str() {
            "json" => {}
            "bbolt" => return Err(error(400, "this server keeps everything in json files, bbolt is not supported")),
            _ => return Err(error(400, &format!("Invalid {k} storage value"))),
        }
    }
    Ok(json(&js!({ "status": "ok" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping() {
        assert_eq!(query("a b'<\"&Ф~"), "a+b%27%3C%22%26%D0%A4~");
        assert_eq!(line("a\r\nb\tc"), "a  b c");
    }
}
