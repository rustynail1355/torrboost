//! Разбор XML, сколько его нужно для Torznab: теги, их значения и текст. Имена — без приставки
//! (`torznab:attr` → `attr`). Свои сущности документа не поддерживаются: на них строят «бомбы».

use std::borrow::Cow;

#[derive(Debug, PartialEq)]
pub enum Event<'a> {
    /// Имя и то, что внутри тега после него; значения достаёт [`value`].
    Open(&'a str, &'a str),
    Close(&'a str),
    Text(Cow<'a, str>),
}

pub struct Reader<'a> {
    rest: &'a str,
    /// Открытые теги.
    open: Vec<&'a str>,
    /// Тег вида `<a/>`: закрыть следующим событием.
    single: bool,
    any: bool,
}

/// Глубже настоящие ответы не бывают.
const DEPTH: usize = 64;

fn bare(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// Отрезает от строки всё до `end`; `end` пропадает.
fn cut<'a>(s: &mut &'a str, end: &str) -> Result<&'a str, String> {
    let (a, b) = s.split_once(end).ok_or("the document is cut off")?;
    *s = b;
    Ok(a)
}

impl<'a> Reader<'a> {
    pub fn new(s: &'a str) -> Reader<'a> {
        Reader { rest: s.trim_start_matches('\u{feff}'), open: vec![], single: false, any: false }
    }

    /// `None` — документ кончился, и все теги закрыты.
    pub fn next(&mut self) -> Result<Option<Event<'a>>, String> {
        if self.single {
            self.single = false;
            return Ok(self.open.pop().map(|n| Event::Close(bare(n))));
        }
        loop {
            if self.open.is_empty() {
                self.rest = self.rest.trim_start();
                if self.any {
                    return Ok(None); // что после корневого тега, уже не важно
                }
                if !self.rest.starts_with('<') || self.rest.starts_with("<![CDATA[") {
                    return Err("this is not XML".into());
                }
            }
            if let Some(r) = self.rest.strip_prefix("<!--") {
                self.rest = r;
                cut(&mut self.rest, "-->")?;
            } else if let Some(r) = self.rest.strip_prefix("<![CDATA[") {
                self.rest = r;
                return Ok(Some(Event::Text(cut(&mut self.rest, "]]>")?.into())));
            } else if self.rest.starts_with("<?") {
                cut(&mut self.rest, "?>")?;
            } else if self.rest.starts_with("<!") {
                cut(&mut self.rest, ">")?;
            } else if let Some(r) = self.rest.strip_prefix("</") {
                self.rest = r;
                let name = cut(&mut self.rest, ">")?.trim_end();
                return match self.open.pop() {
                    Some(n) if n == name => Ok(Some(Event::Close(bare(n)))),
                    _ => Err("a tag is closed by another one".into()),
                };
            } else if let Some(r) = self.rest.strip_prefix('<') {
                self.rest = r;
                return self.tag().map(Some);
            } else {
                let i = self.rest.find('<').ok_or("the document is cut off")?;
                let (text, rest) = self.rest.split_at(i);
                self.rest = rest;
                return Ok(Some(Event::Text(plain(text))));
            }
        }
    }

    fn tag(&mut self) -> Result<Event<'a>, String> {
        // Знак > внутри кавычек тег не кончает.
        let mut quote = None;
        let end = self.rest.bytes().position(|b| {
            match quote {
                Some(q) if q == b => quote = None,
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None => return b == b'>',
                _ => {}
            }
            false
        });
        let (inside, rest) = self.rest.split_at(end.ok_or("the document is cut off")?);
        self.rest = &rest[1..];
        let inside = inside.strip_suffix('/').inspect(|_| self.single = true).unwrap_or(inside);
        let (name, sets) = inside.split_at(inside.find(|c: char| c.is_ascii_whitespace()).unwrap_or(inside.len()));
        if name.is_empty() || self.open.len() == DEPTH {
            return Err("wrong tag".into());
        }
        self.any = true;
        self.open.push(name);
        Ok(Event::Open(bare(name), sets))
    }
}

/// Значение `name="..."` внутри тега.
pub fn value<'a>(mut sets: &'a str, name: &str) -> Option<Cow<'a, str>> {
    loop {
        let (key, rest) = sets.split_once('=')?;
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (val, rest) = rest[1..].split_once(quote)?;
        if bare(key.trim()) == name {
            return Some(plain(val));
        }
        sets = rest;
    }
}

/// Раскрывает `&amp;`, `&#1076;` и подобные. Незнакомое остаётся как есть.
fn plain(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return s.into();
    }
    let (mut out, mut rest) = (String::with_capacity(s.len()), s);
    while let Some((before, after)) = rest.split_once('&') {
        out.push_str(before);
        // Дальше десятка знаков конца не ищем: иначе строка из одних & стоила бы квадрата.
        let end = after.bytes().take(12).position(|b| b == b';');
        let c = end.and_then(|i| match &after[..i] {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            n => {
                let n = n.strip_prefix('#')?;
                let n = n.strip_prefix(['x', 'X']).map_or_else(|| n.parse(), |h| u32::from_str_radix(h, 16));
                n.ok().and_then(char::from_u32)
            }
        });
        out.push(c.unwrap_or('&'));
        rest = if let (Some(_), Some(i)) = (c, end) { &after[i + 1..] } else { after };
    }
    out.push_str(rest);
    out.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(s: &str) -> Result<String, String> {
        let (mut r, mut out) = (Reader::new(s), String::new());
        while let Some(e) = r.next()? {
            out += &match e {
                Event::Open(n, _) => format!("<{n}"),
                Event::Close(n) => format!("{n}>"),
                Event::Text(t) => format!("[{t}]"),
            };
        }
        Ok(out)
    }

    #[test]
    fn reads() {
        let s = "\u{feff}<?xml version='1.0'?><!DOCTYPE a><!-- <z> --><x:a b='>'>1&amp;2<![CDATA[<i>&amp;]]><c/><c d=\"/\" />&#1076;&#x434;&щ;&&#99999999;</x:a >\n";
        assert_eq!(all(s).unwrap(), "<a[1&2][<i>&amp;]<cc><cc>[дд&щ;&&#99999999;]a>");
        for bad in [
            "",
            "текст",
            "<![CDATA[x]]>",
            "<!-- --><![CDATA[x]]><a/>",
            "<a>",
            "<a></b>",
            "<a",
            "<a b='>",
            "<a>&lt;",
            "<a><!-- </a>",
            "<a><![CDATA[</a>",
            "<>",
            "</a>",
            &"<a>".repeat(100),
        ] {
            assert!(all(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values() {
        let s = " a='1' x:b = \"2&quot;='\" c=''";
        let get = |n| value(s, n).map(|v| v.to_string());
        assert_eq!([get("a"), get("b"), get("c"), get("d")], [Some("1".into()), Some("2\"='".into()), Some("".into()), None]);
        assert!(value(" a", "a").is_none() && value(" a=1", "a").is_none() && value(" a='1", "a").is_none() && value(" a=", "a").is_none());
    }

    /// Испорченный ответ — ошибка или мусор, но не падение и не вечный цикл.
    #[test]
    fn spoiled() {
        let good = "<rss><channel><item a='1&amp;'><title>Ф&#x41;</title><b/><![CDATA[x]]></item></channel></rss>";
        let mut seed = 1u32;
        for _ in 0..20_000 {
            let mut b = good.as_bytes().to_vec();
            for _ in 0..3 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (at, by) = ((seed >> 8) as usize % b.len(), b"<>/&;'\"=![]- \xd0"[(seed >> 24) as usize % 14]);
                b[at] = by;
            }
            let s = String::from_utf8_lossy(&b);
            let mut r = Reader::new(&s);
            let mut n = 0;
            while let Ok(Some(e)) = r.next() {
                if let Event::Open(_, sets) = e {
                    value(sets, "zz");
                }
                n += 1;
                assert!(n < 1000);
            }
        }
    }
}
