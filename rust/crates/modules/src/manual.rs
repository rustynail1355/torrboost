//! Инструкция: `/manual.md`, `/manual.ru.md` и указатель для ИИ-помощников `/llms.txt`. Те же файлы лежат на
//! GitHub в `docs`, их же показывает вкладка страницы. Текст общий для всех, настроек и состояния сервера в нём
//! нет, поэтому он открыт и без пароля, и при выключенном модуле `web`.

use crate::web::packed;
use std::io::Read;
use ts_http::{Request, Response};

macro_rules! gz {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".gz"))
    };
}
static FILES: &[(&str, &[u8])] = &[("manual.md", gz!("manual.md")), ("manual.ru.md", gz!("manual.ru.md")), ("llms.txt", gz!("llms.txt"))];

fn find(path: &str) -> Option<&'static [u8]> {
    FILES.iter().find(|f| path.strip_prefix('/') == Some(f.0)).map(|f| f.1)
}

/// Открыт ли этот адрес всем, кого пускает сервер.
pub fn is_manual(path: &str) -> bool {
    find(path).is_some()
}

pub fn manual(r: &Request) -> Option<Response> {
    let gz = find(&r.path)?;
    // Простым текстом: `text/markdown` часть браузеров не показывает, а скачивает.
    let resp = Response::new(200).with("Content-Type", "text/plain; charset=utf-8").with("Cache-Control", "no-cache");
    Some(packed(r, resp.with("Vary", "Accept-Encoding").with("X-Content-Type-Options", "nosniff"), gz))
}

/// Для ключа `--manual`: когда сервер не запускается, спросить его самого нельзя.
pub fn manual_text(ru: bool) -> String {
    let mut out = String::new();
    let gz = find(if ru { "/manual.ru.md" } else { "/manual.md" }).unwrap_or_default();
    flate2::read::GzDecoder::new(gz).read_to_string(&mut out).map_or_else(|e| e.to_string(), |_| out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLES: [[u8; 4]; 3] = [[10, 0, 0, 5], [10, 8, 0, 2], [192, 168, 2, 0]];

    /// Якорь заголовка, как его делают GitHub и страница (`slug` в `app.js`).
    fn slug(s: &str) -> String {
        let keep = |c: &char| c.is_ascii_alphanumeric() || ('а'..='я').contains(c) || "ё _-".contains(*c);
        s.to_lowercase().chars().filter(keep).map(|c| if c == ' ' { '-' } else { c }).collect()
    }

    /// Заголовки и строки вне примеров кода.
    fn parts(text: &str) -> (Vec<(usize, String)>, Vec<&str>) {
        let (mut code, mut heads, mut rest) = (false, vec![], vec![]);
        for l in text.lines() {
            let level = l.bytes().take_while(|b| *b == b'#').count();
            if l.starts_with("```") {
                code = !code;
            } else if !code && level > 0 && l[level..].starts_with(' ') {
                heads.push((level, slug(&l[level + 1..])));
            } else if !code {
                rest.push(l);
            }
        }
        assert!(!code, "пример кода не закрыт");
        (heads, rest)
    }

    #[test]
    fn links_lead_somewhere() {
        let (en, ru) = (manual_text(false), manual_text(true));
        let levels = |t: &str| parts(t).0.into_iter().map(|h| h.0).collect::<Vec<_>>();
        assert_eq!(levels(&en), levels(&ru), "в двух языках разные главы");
        for t in [&en, &ru] {
            let (heads, lines) = parts(t);
            for (i, h) in heads.iter().enumerate() {
                assert!(!heads[..i].iter().any(|o| o.1 == h.1), "два заголовка с якорем {}", h.1);
            }
            for l in &lines {
                for to in l.split("](").skip(1).map(|s| s.split(')').next().unwrap()) {
                    let ok = match to.strip_prefix('#') {
                        Some(a) => heads.iter().any(|h| h.1 == a),
                        None => to.starts_with("https://") || is_manual(&format!("/{to}")),
                    };
                    assert!(ok, "ссылка в никуда: {to}");
                }
            }
        }
    }

    #[test]
    fn manual_is_whole() {
        for (name, gz) in FILES {
            let mut s = String::new();
            flate2::read::GzDecoder::new(*gz).read_to_string(&mut s).unwrap();
            assert!(s.starts_with("# "), "{name}");
            // Домашние адреса в тексте — только выдуманные, как в примерах.
            for ip in
                s.split(|c: char| !c.is_ascii_digit() && c != '.').filter_map(|w| w.trim_matches('.').parse::<std::net::Ipv4Addr>().ok())
            {
                assert!(!ip.is_private() || ip.octets()[..3] == [192, 168, 1] || EXAMPLES.contains(&ip.octets()), "{name}: {ip}");
            }
        }
    }
}
