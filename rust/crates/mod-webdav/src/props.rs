//! Свойства файлов и папок: что спросили в теле `PROPFIND` и ответ на это.
//!
//! Тело разбирает небольшой читатель XML: нужны только имена тегов и их пространства. Всё, чего в
//! таком запросе не бывает (DOCTYPE, своя кодировка), — ошибка.

use std::time::{Duration, UNIX_EPOCH};
use ts_tree::{Kind, Node};

const DAV: &str = "DAV:";
const DEPTH_MAX: usize = 16;
const NAMES_MAX: usize = 64;
/// Имена свойств возвращаются в ответе о каждом файле, поэтому длинных не берём.
const NAME_MAX: usize = 256;
/// Свойства из RFC 4918, которые у нас есть. Последние три — только у файлов.
const KNOWN: [&str; 6] = ["resourcetype", "displayname", "getlastmodified", "getcontentlength", "getcontenttype", "getetag"];
const DIR_KNOWN: usize = 3;

/// Имя с пространством имён.
#[derive(Clone, Debug, PartialEq)]
pub struct Name {
    space: String,
    local: String,
}

impl Name {
    fn dav(&self) -> Option<&str> {
        (self.space == DAV).then_some(&*self.local)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Asked {
    /// Все известные и ещё эти (`include`).
    All(Vec<Name>),
    /// Только имена свойств, без значений.
    Names,
    These(Vec<Name>),
}

enum Tag<'a> {
    Open(&'a str, &'a str, bool),
    Close(&'a str),
}

/// Следующий тег; `Ok(None)` — текст кончился.
fn tag<'a>(rest: &mut &'a str) -> Result<Option<Tag<'a>>, ()> {
    loop {
        let Some(i) = rest.find('<') else { return Ok(None) };
        let s = &rest[i + 1..];
        for (open, close) in [("!--", "-->"), ("?", "?>")] {
            if let Some(s) = s.strip_prefix(open) {
                *rest = &s[s.find(close).ok_or(())? + close.len()..];
            }
        }
        if s.starts_with(['?']) || s.starts_with("!--") {
            continue;
        }
        if s.starts_with('!') {
            return Err(());
        }
        // Знак `>` внутри кавычек тег не закрывает.
        let mut quote = None;
        let end = s.find(|c| match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
                false
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                false
            }
            None => c == '>',
        });
        let end = end.ok_or(())?;
        *rest = &s[end + 1..];
        let body = &s[..end];
        if let Some(name) = body.strip_prefix('/') {
            return Ok(Some(Tag::Close(name.trim_end())));
        }
        let (body, empty) = body.strip_suffix('/').map_or((body, false), |b| (b, true));
        let (name, attrs) = body.split_once(|c: char| c.is_ascii_whitespace()).unwrap_or((body, ""));
        return Ok(Some(Tag::Open(name, attrs, empty)));
    }
}

/// Объявления пространств в теге: приставка (пустая — для имён без приставки) и адрес.
fn spaces(mut attrs: &str) -> Result<Vec<(&str, String)>, ()> {
    let mut out = vec![];
    loop {
        attrs = attrs.trim_start();
        if attrs.is_empty() {
            return Ok(out);
        }
        let (name, rest) = attrs.split_once('=').ok_or(())?;
        let rest = rest.trim_start();
        let q = rest.chars().next().filter(|c| matches!(c, '"' | '\'')).ok_or(())?;
        let (value, rest) = rest[1..].split_once(q).ok_or(())?;
        attrs = rest;
        let name = name.trim_end();
        if let Some(prefix) = if name == "xmlns" { Some("") } else { name.strip_prefix("xmlns:") } {
            let value =
                value.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
            out.push((prefix, value));
        }
    }
}

/// Имя, которое можно вернуть в ответе как имя тега.
fn is_name(s: &str) -> bool {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') || c.is_alphabetic();
    s.chars().all(ok) && s.starts_with(|c: char| c == '_' || c.is_alphabetic())
}

impl Asked {
    /// Пустое тело — все свойства. `None` — разобрать нельзя.
    pub fn read(body: &[u8]) -> Option<Asked> {
        let s = std::str::from_utf8(body).ok()?;
        let s = s.trim_start_matches('\u{feff}').trim();
        if s.is_empty() {
            return Some(Asked::All(vec![]));
        }
        Asked::parse(s).ok().flatten()
    }

    fn parse(mut s: &str) -> Result<Option<Asked>, ()> {
        // Открытые теги: как записан, имя и сколько пространств объявлено до него.
        let mut stack: Vec<(&str, Name, usize)> = vec![];
        let mut seen: Vec<(&str, String)> = vec![];
        let (mut kind, mut names) = (None, vec![]);
        while let Some(t) = tag(&mut s)? {
            let (raw, attrs, empty) = match t {
                Tag::Close(raw) => {
                    let (was, _, spaces) = stack.pop().ok_or(())?;
                    if was != raw {
                        return Err(());
                    }
                    seen.truncate(spaces);
                    continue;
                }
                Tag::Open(raw, attrs, empty) => (raw, attrs, empty),
            };
            let before = seen.len();
            seen.extend(spaces(attrs)?);
            let (prefix, local) = raw.split_once(':').unwrap_or(("", raw));
            let space = seen.iter().rev().find(|(p, _)| *p == prefix).map(|(_, v)| v.clone());
            // Незнакомая приставка — ошибка, а имя без приставки бывает и вне пространств.
            let space = space.or(prefix.is_empty().then(String::new)).ok_or(())?;
            let name = Name { space, local: local.into() };
            if !is_name(local) || name.space.len().max(local.len()) > NAME_MAX || stack.len() >= DEPTH_MAX {
                return Err(());
            }
            match (stack.len(), name.dav(), stack.last().and_then(|(_, up, _)| up.dav())) {
                (0, Some("propfind"), _) if kind.is_none() => {}
                (0, ..) => return Err(()),
                (1, Some(k @ ("allprop" | "propname" | "prop")), _) => {
                    if kind.replace(k.to_string()).is_some() {
                        return Err(());
                    }
                }
                (2, _, Some("prop" | "include")) if !names.contains(&name) => {
                    if names.len() >= NAMES_MAX {
                        return Err(());
                    }
                    names.push(name.clone());
                }
                _ => {} // незнакомое пропускаем, так велит RFC
            }
            if empty {
                seen.truncate(before);
            } else {
                stack.push((raw, name, before));
            }
        }
        if !stack.is_empty() {
            return Err(());
        }
        Ok(match kind.as_deref() {
            Some("allprop") => Some(Asked::All(names)),
            Some("propname") => Some(Asked::Names),
            Some("prop") => Some(Asked::These(names)),
            _ => None,
        })
    }

    /// Дописывает ответ об одной папке или файле. `path` — его адрес, ещё не закодированный.
    pub fn answer(&self, out: &mut String, path: &str, n: &Node) {
        *out += "<D:response><D:href>";
        encode(out, path);
        // Со слешем в конце программы узнают папку, не дожидаясь свойств.
        *out += if n.kind == Kind::Dir { "/</D:href>" } else { "</D:href>" };
        let own = &KNOWN[..if n.kind == Kind::Dir { DIR_KNOWN } else { KNOWN.len() }];
        let has = |x: &&Name| x.dav().is_some_and(|l| own.contains(&l));
        *out += "<D:propstat><D:prop>";
        let mut missing: Vec<&Name> = vec![];
        let mut found = true;
        match self {
            Asked::Names => own.iter().for_each(|k| *out += &format!("<D:{k}/>")),
            Asked::All(more) => {
                own.iter().for_each(|k| value(out, k, n));
                missing.extend(more.iter().filter(|x| !has(x)));
            }
            Asked::These(l) => {
                let (yes, no): (Vec<&Name>, Vec<&Name>) = l.iter().partition(has);
                yes.iter().for_each(|x| value(out, &x.local, n));
                (missing, found) = (no, !yes.is_empty());
            }
        }
        if found || missing.is_empty() {
            *out += "</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat>";
            if !missing.is_empty() {
                *out += "<D:propstat><D:prop>";
            }
        }
        if !missing.is_empty() {
            for x in missing {
                match x.dav() {
                    Some(l) => *out += &format!("<D:{l}/>"),
                    None => {
                        *out += &format!("<{} xmlns=\"", x.local);
                        escape(out, &x.space);
                        *out += "\"/>";
                    }
                }
            }
            *out += "</D:prop><D:status>HTTP/1.1 404 Not Found</D:status></D:propstat>";
        }
        *out += "</D:response>";
    }
}

fn value(out: &mut String, key: &str, n: &Node) {
    let len = if let Kind::File(_, len) = n.kind { len } else { 0 };
    *out += &format!("<D:{key}>");
    match key {
        "resourcetype" if n.kind == Kind::Dir => *out += "<D:collection/>",
        "displayname" => escape(out, &n.name),
        "getlastmodified" => *out += &httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(n.time.min(253_402_300_799))),
        "getcontentlength" => *out += &len.to_string(),
        "getcontenttype" => *out += ts_http::mime::of(&n.name),
        "getetag" => escape(out, &crate::etag(n, len)),
        _ => {}
    }
    *out += &format!("</D:{key}>");
}

/// Чужой текст внутри XML. Знаки, которых в XML быть не может, заменяются: из-за одного такого
/// знака в названии не открылась бы вся папка.
fn escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => *out += "&amp;",
            '<' => *out += "&lt;",
            '>' => *out += "&gt;",
            '"' => *out += "&#34;",
            '\0'..='\x1f' | '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
}

fn encode(out: &mut String, path: &str) {
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            b => *out += &format!("%{b:02X}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(l: &[(&str, &str)]) -> Vec<Name> {
        l.iter().map(|(s, l)| Name { space: s.to_string(), local: l.to_string() }).collect()
    }

    #[test]
    fn reads_requests() {
        let read = |s: &str| Asked::read(s.as_bytes());
        assert_eq!(read(""), Some(Asked::All(vec![])));
        assert_eq!(read("\u{feff}<?xml version=\"1.0\"?>\n<propfind xmlns=\"DAV:\"><propname/></propfind>"), Some(Asked::Names));
        // Windows, Finder и Kodi: приставки разные, чужие пространства рядом
        let s = "<?xml version='1.0' encoding='utf-8'?><!-- > --><a:propfind xmlns:a='DAV:' xmlns:b=\"urn:x?a&amp;b>\">\
                 <a:prop><a:resourcetype/><b:Attr /><getetag xmlns=\"DAV:\"></getetag><x/></a:prop></a:propfind>";
        let want = names(&[("DAV:", "resourcetype"), ("urn:x?a&b>", "Attr"), ("DAV:", "getetag"), ("", "x")]);
        assert_eq!(read(s), Some(Asked::These(want)));
        let s = "<D:propfind xmlns:D='DAV:'><D:allprop/><D:include><D:owner/></D:include></D:propfind>";
        assert_eq!(read(s), Some(Asked::All(names(&[("DAV:", "owner")]))));
        let deep = format!("{}{}", "<a>".repeat(100), "</a>".repeat(100));
        let many: String = (0..100).map(|i| format!("<D:p{i}/>")).collect();
        for bad in [
            "мусор",
            "<",
            "<a/>",
            "<D:propfind/>",
            "<D:propfind xmlns:D='DAV:'/>",
            "<D:propfind xmlns:D='DAV:'><D:prop>",
            "<D:propfind xmlns:D='DAV:'><D:prop></D:propfind></D:prop>",
            "<D:propfind xmlns:D='DAV:'><D:prop/><D:allprop/></D:propfind>",
            "<D:propfind xmlns:D='DAV:'><D:prop><D:a<b/></D:prop></D:propfind>",
            "<!DOCTYPE a [<!ENTITY x 'y'>]><propfind xmlns='DAV:'><allprop/></propfind>",
            &format!("<propfind xmlns='DAV:'><prop>{deep}</prop></propfind>"),
            &format!("<D:propfind xmlns:D='DAV:'><D:prop>{many}</D:prop></D:propfind>"),
        ] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert_eq!(Asked::read(b"\xff\xfe<\0"), None);
    }

    #[test]
    fn answers() {
        let file = Node { name: "а&b <1>.mkv".into(), kind: Kind::File(1, 5), time: 0, hash: None };
        let dir = Node { name: "d".into(), kind: Kind::Dir, time: 0, hash: None };
        let show = |a: &Asked, p: &str, n: &Node| {
            let mut s = String::new();
            a.answer(&mut s, p, n);
            s
        };
        let s = show(&Asked::All(vec![]), "/dav/а&b <1>.mkv", &file);
        for part in [
            "<D:href>/dav/%D0%B0%26b%20%3C1%3E.mkv</D:href>",
            "<D:displayname>а&amp;b &lt;1&gt;.mkv</D:displayname>",
            "<D:getcontentlength>5</D:getcontentlength>",
            "<D:getcontenttype>video/x-matroska</D:getcontenttype>",
            "<D:getlastmodified>Thu, 01 Jan 1970 00:00:00 GMT</D:getlastmodified>",
            "<D:resourcetype></D:resourcetype>",
        ] {
            assert!(s.contains(part), "{part}\n{s}");
        }
        assert!(!s.contains("404"));
        let want = names(&[("DAV:", "resourcetype"), ("DAV:", "getcontentlength"), ("a\"<", "x")]);
        assert_eq!(
            show(&Asked::These(want.clone()), "/dav/d", &dir),
            "<D:response><D:href>/dav/d/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop>\
             <D:status>HTTP/1.1 200 OK</D:status></D:propstat><D:propstat><D:prop><D:getcontentlength/><x xmlns=\"a&#34;&lt;\"/></D:prop>\
             <D:status>HTTP/1.1 404 Not Found</D:status></D:propstat></D:response>"
        );
        // ничего знакомого — только 404, ничего не спросили — пустой 200
        assert!(!show(&Asked::These(want[2..].to_vec()), "/", &dir).contains("200 OK"));
        assert!(show(&Asked::These(vec![]), "/", &dir).contains("<D:prop></D:prop><D:status>HTTP/1.1 200 OK"));
        assert!(show(&Asked::Names, "/", &dir).contains("<D:displayname/>"));
    }
}
