//! Ошибки на языке страницы. В коде и журнале они по-русски, а странице нужен язык человека: его она называет в
//! `X-Lang`. Приложения этого заголовка не шлют, их ответы не меняются.

use serde_json::Value;
use ts_http::{Body, Request, Response};

const HEADER: &str = "X-Lang";
/// Поля, в которых лежит причина для человека.
const FIELDS: [&str; 4] = ["error", "errors", "problems", "why"];
/// Ответ с ошибкой мал, а список раздач бывает большим: зря его не разбираем.
const MAX: usize = 1 << 20;

pub fn translate(lang: Option<&str>, mut resp: Response) -> Response {
    let Some(lang) = lang.filter(|l| *l != "ru") else { return resp };
    let plain = resp.code >= 400 && resp.headers.iter().any(|(k, v)| *k == "Content-Type" && v.starts_with("text/plain"));
    if let Body::Bytes(b) = &mut resp.body
        && plain
        && let Ok(s) = std::str::from_utf8(b)
    {
        *b = ts_lang::error(lang, s.trim_end()).into_bytes();
        return resp;
    }
    if let Body::Bytes(b) = &mut resp.body
        && b.len() <= MAX
        && b.first() == Some(&b'{')
        && FIELDS.iter().any(|f| has(b, f))
        && let Ok(mut v) = serde_json::from_slice(b)
    {
        walk(&mut v, false, lang);
        *b = v.to_string().into_bytes();
    }
    resp
}

/// Язык страницы, если ответ нужен ей.
pub fn lang(r: &Request) -> Option<&'static str> {
    r.header(HEADER).map(ts_lang::pick)
}

/// Есть ли непустое поле с таким именем: `"error":"…`, `"problems":["…`.
fn has(b: &[u8], field: &str) -> bool {
    let name = format!("\"{field}\":");
    let empty = |rest: &[u8]| [&b"\"\""[..], b"[]", b"{}", b"null"].iter().any(|e| rest.starts_with(e));
    b.windows(name.len()).enumerate().any(|(i, w)| w == name.as_bytes() && !empty(&b[i + name.len()..]))
}

fn walk(v: &mut Value, ours: bool, lang: &str) {
    match v {
        Value::String(s) if ours => *s = ts_lang::error(lang, s),
        Value::Array(l) => l.iter_mut().for_each(|v| walk(v, ours, lang)),
        Value::Object(m) => m.iter_mut().for_each(|(k, v)| walk(v, ours || FIELDS.contains(&k.as_str()), lang)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reasons_are_translated() {
        let go = |lang, s: &str| {
            let r = translate(lang, Response::json(400, s));
            let Body::Bytes(b) = r.body else { panic!() };
            String::from_utf8(b).unwrap()
        };
        let src = r#"{"error":"такого модуля нет","list":[{"error":"","title":"такого модуля нет"}],"problems":["строка 5, [cache] size: значение не указано. Взято обычное значение: 1 GB"]}"#;
        assert_eq!(go(None, src), src);
        assert_eq!(go(Some("ru"), src), src);
        let v: Value = serde_json::from_str(&go(Some("en"), src)).unwrap();
        assert_eq!(v["error"], "there is no such module");
        assert_eq!(v["list"][0]["title"], "такого модуля нет", "название раздачи — не ошибка");
        assert_eq!(v["problems"][0], "line 5, [cache] size: the value is missing. The default is used: 1 GB");
        let Body::Bytes(b) = translate(Some("en"), Response::text(503, "модуль выключен\n")).body else { panic!() };
        assert_eq!(b, b"the module is off");
        for same in [r#"{ "error":"", "title":"я" }"#, "[]", "такого модуля нет"] {
            assert_eq!(go(Some("en"), same), same);
        }
    }
}
