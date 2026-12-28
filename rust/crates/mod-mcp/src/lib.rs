//! Доступ для ИИ-помощников по Model Context Protocol: `POST /mcp`, вид «Streamable HTTP» без сеансов.
//! Инструменты, их поля и ответы — как в TorrServer MatriX.152; описания в `tools.json` сняты с него же.
//!
//! Пароль, список доступа и чужие сайты сервер проверяет раньше модуля. Настроек сервера модуль не
//! спрашивает вовсе: в них ключи TMDB и Jackett, а помощнику они не нужны.

mod episode;
mod names;
mod rpc;
mod tools;

use std::sync::Arc;
use ts_http::{Request, Response};
use ts_module::{Context, Core, Def, Home, Module, On};

pub const DEF: Def = Def { id: "mcp", default: false, paths: &["/mcp"], events: false, start };

/// Длиннее просьбы не бывает: самое большое в ней — ссылка.
const BODY: usize = 1 << 20;

pub(crate) struct Mcp {
    core: Arc<dyn Core>,
    home: Arc<dyn Home>,
    on: On,
    read_only: bool,
    /// Сервер помнит минуту, на которой остановились.
    keep_position: bool,
    tools: Vec<tools::Tool>,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let yes = |k: &str| c.set.get(k).is_some_and(|v| v == "yes");
    let (read_only, keep_position) = (yes("read_only"), yes("keep_position"));
    Ok(Box::new(Mcp { core: c.core, home: c.home, on: c.on, read_only, keep_position, tools: tools::list()? }))
}

impl Mcp {
    /// Модуль выключают или помощник ушёл: ответ никому не нужен.
    fn needless(&self, r: &mut Request) -> bool {
        !self.on.is_on(DEF.id) || r.gone()
    }
}

pub(crate) fn refuse(code: u16, why: &str) -> Response {
    Response::text(code, format!("{why}\n")).with("X-Content-Type-Options", "nosniff")
}

impl Module for Mcp {
    fn handle(&self, r: &mut Request) -> Response {
        let version = r.header("Mcp-Protocol-Version").unwrap_or_default().to_string();
        if !version.is_empty() && version.as_str() < rpc::NEW && !rpc::VERSIONS.contains(&&*version) {
            let list = rpc::VERSIONS.join(",");
            return refuse(400, &format!("Bad Request: Unsupported protocol version (supported versions: {list})"));
        }
        if r.method != "POST" {
            return refuse(405, "Method Not Allowed").with("Allow", "POST");
        }
        if !is_json(r.header("Content-Type").unwrap_or_default()) {
            return refuse(415, "Content-Type must be 'application/json'");
        }
        if !accepts(r) {
            return refuse(400, "Accept must contain both 'application/json' and 'text/event-stream'");
        }
        if r.header("Last-Event-ID").is_some() {
            return refuse(400, "can't send Last-Event-ID for POST request");
        }
        match r.body(BODY) {
            Ok(b) if b.is_empty() => refuse(400, "POST requires a non-empty body"),
            Ok(b) => self.talk(r, &version, &b),
            Err(e) => e.into(),
        }
    }
}

/// `application/json`, возможно с параметрами вида `charset=utf-8`.
fn is_json(v: &str) -> bool {
    let mut parts = v.split(';').map(str::trim);
    let json = parts.next().is_some_and(|t| t.eq_ignore_ascii_case("application/json"));
    let mut rest: Vec<_> = parts.collect();
    rest.pop_if(|p| p.is_empty());
    json && rest.iter().all(|p| p.contains('='))
}

/// Протокол требует, чтобы клиент понимал и простой ответ, и поток событий.
fn accepts(r: &Request) -> bool {
    let (mut json, mut stream) = (false, false);
    for (_, v) in r.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("Accept")) {
        for t in v.split(',') {
            let t = t.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            json |= matches!(&*t, "application/json" | "application/*" | "*/*");
            stream |= matches!(&*t, "text/event-stream" | "text/*" | "*/*");
        }
    }
    json && stream
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_types() {
        for v in ["application/json", "Application/JSON; charset=utf-8", "application/json;"] {
            assert!(is_json(v), "{v}");
        }
        for v in ["", "text/plain", "application/json;;", "application/jsonp", "application/json; x"] {
            assert!(!is_json(v), "{v}");
        }
    }
}
