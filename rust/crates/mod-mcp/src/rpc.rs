//! Разговор: JSON-RPC внутри HTTP. Прежние версии протокола начинают со знакомства (`initialize`), новая
//! (2026-07-28) обходится без него: всё о клиенте лежит в `_meta` каждой просьбы, а метод и имя
//! инструмента повторены в заголовках. Коды и слова отказов — как у TorrServer.

use crate::{Mcp, refuse, tools};
use serde_json::{Map, Value, json as js};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ts_http::{Body, Chunk, Request, Response, Source};

/// Первая версия без знакомства.
pub const NEW: &str = "2026-07-28";
const LAST_OLD: &str = "2025-11-25";
/// С этой версии просьбы пачкой запрещены.
const NO_BATCH: &str = "2025-06-18";
pub const VERSIONS: [&str; 5] = [NEW, LAST_OLD, NO_BATCH, "2025-03-26", "2024-11-05"];
/// Просьб в одной пачке, сколько начинать новые из неё и сколько копить ответ. У TorrServer пределов нет.
const BATCH: usize = 50;
const BATCH_TIME: Duration = Duration::from_secs(50);
const BATCH_ANSWER: usize = 16 << 20;

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const META_CAN: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER: &str = "io.modelcontextprotocol/serverInfo";
const META_LISTEN: &str = "io.modelcontextprotocol/subscriptionId";

const NO_METHOD: i32 = -32601;
const BAD_PARAMS: i32 = -32602;
const BROKEN: i32 = -32603;
const BAD_HEADER: i32 = -32020;
const BAD_VERSION: i32 = -32022;

const ABOUT: &str = "TorrServer streams torrents over HTTP without requiring a full download.

Library categories: movie, tv, music, other (empty means uncategorized).
Viewed status is per torrent file (1-based file_index), not per show. Use mark_viewed after the user watches something, and get_next_unwatched to pick the next TV episode from filenames (SxxEyy / 1x05 / Season N).
Play URLs are ordinary HTTP links for VLC, mpv, or a browser. Prefer add_torrent with save=true so the torrent stays in the library.
Do not wipe the library or shut down the server; those operations are not exposed here.
Search (RuTor/Torznab) is optional and may be disabled in settings.
To install, configure or troubleshoot the server itself, read its manual on this same host: /llms.txt, then /manual.md (plain text, no password).";

/// Метод, весть ли это без ответа, обязательны ли `params`.
const METHODS: &[(&str, bool, bool)] = &[
    ("completion/complete", false, true),
    ("server/discover", false, false),
    ("initialize", false, true),
    ("ping", false, false),
    ("prompts/list", false, false),
    ("prompts/get", false, true),
    ("tools/list", false, false),
    ("tools/call", false, true),
    ("resources/list", false, false),
    ("resources/templates/list", false, false),
    ("resources/read", false, true),
    ("resources/subscribe", false, true),
    ("resources/unsubscribe", false, true),
    ("logging/setLevel", false, true),
    ("subscriptions/listen", false, true),
    ("notifications/cancelled", true, false),
    ("notifications/initialized", true, false),
    ("notifications/roots/list_changed", true, false),
    ("notifications/progress", true, true),
];

/// Просьба или весть (`id` пуст).
struct Msg {
    id: Option<Value>,
    method: String,
    /// `None` — поля нет; `null` — есть.
    params: Option<Value>,
}

struct Fault {
    code: i32,
    why: String,
    data: Option<Value>,
}

fn fault(code: i32, why: impl Into<String>) -> Fault {
    Fault { code, why: why.into(), data: None }
}

fn no_method(m: &str) -> Fault {
    fault(NO_METHOD, format!("method not found: {}", quoted(m)))
}

pub fn quoted(s: &str) -> String {
    Value::from(s).to_string()
}

/// Знаки `<`, `>` и `&` TorrServer пишет кодами и внутри текста ответа. Вне строк их не бывает, поэтому
/// заменяем везде.
pub fn text(v: &Value) -> String {
    let s = v.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        if matches!(c, '<' | '>' | '&' | '\u{2028}' | '\u{2029}') { out.push_str(&format!("\\u{:04x}", c as u32)) } else { out.push(c) }
    }
    out
}

/// `None` — это ответ клиента на нашу просьбу. Мы не просим ничего, поэтому он не нужен.
fn message(v: Value) -> Result<Option<Msg>, String> {
    let Value::Object(mut o) = v else { return Err("unmarshaling jsonrpc message: it is not an object".into()) };
    let tag = o.get("jsonrpc").and_then(Value::as_str).unwrap_or_default();
    if tag != "2.0" {
        return Err(format!("invalid message version tag {}; expected \"2.0\"", quoted(tag)));
    }
    let id = match o.remove("id") {
        None | Some(Value::Null) => None,
        Some(v @ Value::String(_)) => Some(v),
        Some(Value::Number(n)) => Some(n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.) as i64).into()),
        Some(_) => return Err("parse error: invalid ID type".into()),
    };
    match o.remove("method") {
        Some(Value::String(method)) => Ok(Some(Msg { id, method, params: o.remove("params") })),
        Some(_) => Err("unmarshaling jsonrpc message: method is not a string".into()),
        None if id.is_none() => Err("invalid request".into()),
        None => Ok(None),
    }
}

/// Просьбы и пришли ли они пачкой.
fn read(body: &[u8]) -> Result<(Vec<Msg>, bool), String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("unmarshaling jsonrpc message: {e}"))?;
    let batch = v.is_array();
    let list = match v {
        Value::Null => return Err("empty batch".into()),
        Value::Array(l) if l.is_empty() => return Err("empty batch".into()),
        Value::Array(l) if l.len() > BATCH => return Err(format!("more than {BATCH} messages in a batch")),
        Value::Array(l) => l.into_iter().map(message).collect::<Result<Vec<_>, _>>()?,
        one => vec![message(one)?],
    };
    Ok((list.into_iter().flatten().collect(), batch))
}

/// Можно ли такую просьбу принять вообще.
fn check(m: &Msg) -> Result<(), String> {
    let name = quoted(&m.method);
    let Some((_, news, params)) = METHODS.iter().find(|x| x.0 == m.method) else {
        return Err(format!("JSON RPC not handled: {name} unsupported"));
    };
    match (news, m.id.is_some()) {
        (true, true) => Err(format!("invalid request: unexpected id for {name}")),
        (false, false) => Err(format!("invalid request: missing id for {name}")),
        _ if *params && m.params.is_none() => Err("invalid request: missing required \"params\"".into()),
        _ => Ok(()),
    }
}

impl Msg {
    fn param(&self, k: &str) -> &Value {
        self.params.as_ref().map_or(&Value::Null, |p| &p[k])
    }

    /// Поле, которое обязано быть строкой; нет его — пустая.
    fn string(&self, k: &str) -> Result<&str, Fault> {
        match self.param(k) {
            Value::Null => Ok(""),
            v => v.as_str().ok_or_else(|| fault(BAD_PARAMS, format!("invalid params: {k} must be a string"))),
        }
    }

    fn meta(&self) -> &Value {
        self.param("_meta")
    }

    /// Новый протокол: заголовки обязаны повторять тело, чтобы их мог читать прокси.
    fn headers(&self, r: &Request, version: &str) -> Result<(), Fault> {
        let inside = self.meta()[META_VERSION].as_str().unwrap_or_default();
        let new = version >= NEW;
        if (new || !inside.is_empty()) && version != inside {
            return Err(match (version, inside) {
                ("", _) => fault(BAD_HEADER, format!("Mcp-Protocol-Version header is required for requests carrying \"{META_VERSION}\"")),
                (_, "") => fault(BAD_PARAMS, format!("missing or invalid _meta field \"{META_VERSION}\"")),
                _ => {
                    let (v, i) = (quoted(version), quoted(inside));
                    fault(BAD_HEADER, format!("Mcp-Protocol-Version header {v} does not match request {META_VERSION} {i}"))
                }
            });
        }
        if !new {
            return Ok(());
        }
        let same = |header: &str, body: &str| match r.header(header).unwrap_or_default() {
            "" if header == "Mcp-Name" => Err(format!("missing required Mcp-Name header for method {}", quoted(&self.method))),
            "" => Err(format!("missing required {header} header")),
            h if h != body => Err(format!("header mismatch: {header} header value '{h}' does not match body value '{body}'")),
            _ => Ok(()),
        };
        let name = match &*self.method {
            "tools/call" | "prompts/get" => Some(self.string("name")?),
            "resources/read" => Some(self.string("uri")?),
            _ => None,
        };
        same("Mcp-Method", &self.method).and_then(|()| name.map_or(Ok(()), |n| same("Mcp-Name", n))).map_err(|e| fault(BAD_HEADER, e))
    }

    /// Новый протокол: что клиент обязан сказать о себе.
    fn introduced(&self, version: &str) -> Result<(), Fault> {
        let bad = |k: &str, how: &str| Err(fault(BAD_PARAMS, format!("{how} _meta field \"{k}\"")));
        let m = self.meta();
        if m.get(META_CLIENT).is_some_and(|c| !c.is_object()) {
            return bad(META_CLIENT, "invalid");
        }
        if !m[META_CAN].is_object() {
            return bad(META_CAN, "missing or invalid");
        }
        if !VERSIONS.contains(&version) {
            let data = Some(js!({ "supported": VERSIONS, "requested": version }));
            return Err(Fault { code: BAD_VERSION, why: "unsupported protocol version".into(), data });
        }
        match &*self.method {
            m @ ("initialize" | "ping" | "logging/setLevel" | "resources/subscribe" | "resources/unsubscribe") => Err(no_method(m)),
            _ => Ok(()),
        }
    }
}

fn refusal(id: &Value, f: &Fault) -> String {
    let mut e = js!({ "code": f.code, "message": f.why });
    if let Some(d) = &f.data {
        e["data"] = d.clone();
    }
    text(&js!({ "jsonrpc": "2.0", "id": id, "error": e }))
}

/// Отказ до работы или отказ в новом протоколе: простым ответом, а не событием.
fn refused(id: Option<Value>, f: &Fault) -> Response {
    let code = if f.code == NO_METHOD { 404 } else { 400 };
    Response::new(code).with("Content-Type", "application/json").bytes(refusal(&id.unwrap_or_default(), f).into_bytes())
}

fn event(data: &str) -> String {
    format!("event: message\ndata: {data}\n\n")
}

fn stream() -> Response {
    Response::new(200).with("Cache-Control", "no-cache, no-transform").with("Content-Type", "text/event-stream")
}

/// Подписка: подтверждение сразу, а дальше тишина. Список инструментов не меняется, но клиент держит
/// соединение открытым и на обрыв отвечал бы новой подпиской.
struct Listen(Option<Arc<[u8]>>);

impl Source for Listen {
    fn next(&mut self, _: u64) -> io::Result<Chunk> {
        if let Some(data) = self.0.take() {
            return Ok(Chunk::Memory { at: 0, len: data.len(), data });
        }
        std::thread::sleep(Duration::from_millis(500)); // ждать обязан источник, иначе сервер спрашивает без остановки
        Ok(Chunk::Wait)
    }
}

impl Mcp {
    fn about(&self) -> Value {
        js!({ "name": "torrserver", "title": "TorrServer", "version": self.home.version() })
    }

    pub fn talk(&self, r: &mut Request, version: &str, body: &[u8]) -> Response {
        let (list, batch) = match read(body) {
            Ok(x) => x,
            Err(e) => return refuse(400, &format!("malformed payload: {e}")),
        };
        if batch && version >= NO_BATCH {
            return refuse(400, &format!("JSON-RPC batching is not supported in {NO_BATCH} and later (request version: {version})"));
        }
        let new = version >= NEW;
        for m in &list {
            if let Err(e) = check(m) {
                let unknown = new && m.id.is_some() && !METHODS.iter().any(|x| x.0 == m.method);
                return if unknown { refused(m.id.clone(), &fault(NO_METHOD, e)) } else { refuse(400, &e) };
            }
            if let Err(f) = m.headers(r, version) {
                return refused(m.id.clone(), &f);
            }
        }
        let mut out = String::new();
        let until = Instant::now() + BATCH_TIME;
        for m in &list {
            if batch && self.needless(r) {
                break; // модуль выключают или помощник ушёл: остальное не выполняем
            }
            // Вести нас не касаются: отменять нечего, просьба выполняется сразу.
            let Some(id) = &m.id else { continue };
            let done = match new {
                true => m.introduced(version),
                false if batch && (Instant::now() > until || out.len() > BATCH_ANSWER) => {
                    Err(fault(BROKEN, "the batch is too long, this request was not executed"))
                }
                false => Ok(()),
            };
            let result = match done.and_then(|()| self.answer(r, m, new)) {
                Err(f) if new => return refused(Some(id.clone()), &f).with("Cache-Control", "no-cache, no-transform"),
                Err(f) => refusal(id, &f),
                Ok(mut o) => {
                    let agreed = o.remove(META_LISTEN);
                    if new {
                        o.insert("resultType".into(), "complete".into());
                        o.insert("_meta".into(), js!({ META_SERVER: self.about() }));
                    }
                    if let Some(agreed) = agreed {
                        let params = js!({ "_meta": { META_LISTEN: id }, "notifications": agreed });
                        let ack = event(&text(
                            &js!({ "jsonrpc": "2.0", "method": "notifications/subscriptions/acknowledged", "params": params }),
                        ));
                        if agreed.as_object().is_some_and(|a| !a.is_empty()) {
                            let mut resp = stream();
                            resp.body = Body::Flow(Box::new(Listen(Some(ack.into_bytes().into()))));
                            return resp;
                        }
                        out.push_str(&ack);
                        o.entry("_meta").or_insert_with(|| js!({}))[META_LISTEN] = id.clone();
                    }
                    text(&js!({ "jsonrpc": "2.0", "id": id, "result": o }))
                }
            };
            out.push_str(&event(&result));
        }
        if out.is_empty() { Response::new(202) } else { stream().bytes(out.into_bytes()) }
    }

    fn answer(&self, r: &mut Request, m: &Msg, new: bool) -> Result<Map<String, Value>, Fault> {
        let list = |name: &str, items: Value| match m.string("cursor")? {
            "" => Ok(js!({ "ttlMs": 0, "cacheScope": "public", name: items })),
            _ => Err(fault(BAD_PARAMS, "invalid params")), // страница одна, продолжений мы не выдаём
        };
        let can = js!({ "logging": {}, "tools": { "listChanged": true } });
        let v = match &*m.method {
            "initialize" => {
                if m.params.as_ref().is_none_or(Value::is_null) {
                    return Err(fault(0, "handling 'initialize': missing required \"params\""));
                }
                let asked = m.string("protocolVersion")?;
                let version = VERSIONS[1..].iter().find(|v| **v == asked).unwrap_or(&LAST_OLD);
                js!({ "capabilities": can, "instructions": ABOUT, "protocolVersion": version, "serverInfo": self.about() })
            }
            "server/discover" if new => {
                js!({ "ttlMs": 0, "cacheScope": "public", "supportedVersions": VERSIONS, "capabilities": can, "instructions": ABOUT })
            }
            "ping" | "logging/setLevel" => js!({}),
            "tools/list" => list("tools", self.tools.iter().map(|t| t.about.clone()).collect())?,
            "prompts/list" => list("prompts", js!([]))?,
            "resources/list" => list("resources", js!([]))?,
            "resources/templates/list" => list("resourceTemplates", js!([]))?,
            "prompts/get" => return Err(fault(BAD_PARAMS, format!("unknown prompt {}", quoted(m.string("name")?)))),
            "resources/read" => {
                let data = Some(js!({ "uri": m.string("uri")? }));
                return Err(Fault { code: BAD_PARAMS, why: "Resource not found".into(), data });
            }
            "completion/complete" if m.param("ref").is_null() => {
                return Err(fault(BAD_PARAMS, "invalid params: missing required 'ref' field"));
            }
            "subscriptions/listen" => {
                let Some(want) = m.param("notifications").as_object() else {
                    return Err(fault(BAD_PARAMS, "invalid params: missing required 'notifications' field"));
                };
                let tools = want.get("toolsListChanged") == Some(&Value::Bool(true));
                js!({ META_LISTEN: if tools { js!({ "toolsListChanged": true }) } else { js!({}) } })
            }
            "tools/call" => {
                let name = m.string("name")?;
                let Some(tool) = self.tools.iter().find(|t| t.name() == name) else {
                    return Err(fault(BAD_PARAMS, format!("unknown tool {}", quoted(name))));
                };
                let done = tool.check(m.param("arguments")).and_then(|args| tools::call(self, r, name, &args));
                match done {
                    Ok(v) => js!({ "content": [{ "type": "text", "text": text(&v) }], "structuredContent": v }),
                    Err(e) => js!({ "content": [{ "type": "text", "text": e }], "isError": true }),
                }
            }
            other => return Err(no_method(other)),
        };
        let Value::Object(o) = v else { return Err(no_method(&m.method)) };
        Ok(o)
    }
}
