//! Немного XML: экранирование и чтение простых полей из запроса телевизора.

use std::borrow::Cow;

/// Чужой текст внутри XML. Знаки, которых в XML быть не может, заменяются: имена раздач пишут кто
/// угодно, а из-за одного такого знака телевизор не показал бы всю папку.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + s.len() / 8);
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&#34;",
            '\'' => out += "&#39;",
            '\t' => out += "&#x9;",
            '\n' => out += "&#xA;",
            '\r' => out += "&#xD;",
            '\0'..='\x1f' | '\u{fffe}' | '\u{ffff}' => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out
}

/// Текст первого элемента с таким именем; приставка (`u:`) не важна.
pub fn field<'a>(xml: &'a str, name: &str) -> Option<Cow<'a, str>> {
    let mut rest = xml;
    while let Some(i) = rest.find('<') {
        rest = &rest[i + 1..];
        let end = rest.find('>')?;
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let full = tag.split(|c: char| c.is_whitespace() || c == '/').next().unwrap_or_default();
        if full.rsplit(':').next() == Some(name) {
            let text = if tag.ends_with('/') { "" } else { &rest[..rest.find('<')?] };
            return Some(unescape(text));
        }
    }
    None
}

fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('&') {
        return s.into();
    }
    let (mut out, mut rest) = (String::with_capacity(s.len()), s);
    while let Some(i) = rest.find('&') {
        out += &rest[..i];
        rest = &rest[i..];
        // Самое длинное, что мы понимаем, — &#x10FFFF;
        let word = rest.bytes().take(12).position(|b| b == b';').map(|e| &rest[1..e]);
        let code = |w: &str| {
            let n = w.strip_prefix('#')?;
            let n = n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok())?;
            char::from_u32(n)
        };
        let c = match word {
            Some("amp") => Some('&'),
            Some("lt") => Some('<'),
            Some("gt") => Some('>'),
            Some("quot") => Some('"'),
            Some("apos") => Some('\''),
            Some(w) => code(w),
            None => None,
        };
        // Незнакомое остаётся как есть.
        out.push(c.unwrap_or('&'));
        rest = &rest[c.map_or(1, |_| word.map_or(1, |w| w.len() + 2))..];
    }
    (out + rest).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes() {
        let x = r#"<?xml version="1.0"?><s:Envelope><s:Body><u:Browse xmlns:u="a"><ObjectID>%2FTR&amp;&#1071;&#x44F;&nbsp;&</ObjectID><Filter/><n:Count a="1">5</n:Count><SortCriteria></SortCriteria>"#;
        let get = |n: &str| field(x, n).map(|v| v.into_owned());
        assert_eq!(get("ObjectID").as_deref(), Some("%2FTR&Яя&nbsp;&"));
        assert_eq!((get("Filter").as_deref(), get("Count").as_deref(), get("SortCriteria").as_deref()), (Some(""), Some("5"), Some("")));
        assert_eq!((get("ID"), field("<a", "a"), field("<a>b", "a"), field("", "a")), (None, None, None, None));
        assert_eq!(escape("a<b>&\"'\n\u{1}\u{ffff}я"), "a&lt;b&gt;&amp;&#34;&#39;&#xA;\u{fffd}\u{fffd}я");
    }
}
