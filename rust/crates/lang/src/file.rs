//! Разбор языкового файла: `[раздел]`, `имя = текст`, `#` — пояснение. Этим же кодом файлы читает сборка.

use serde_json::{Map, Value};

pub struct Line {
    pub section: String,
    pub key: String,
    pub text: String,
}

/// Код языка — имя файла без окончания: `de`, `pt-BR`. Других имён не бывает, поэтому из папки не выйти.
pub fn is_code(c: &str) -> bool {
    let (a, b) = c.split_once('-').unwrap_or((c, "xx"));
    (2..=3).contains(&a.len())
        && a.bytes().all(|c| c.is_ascii_lowercase())
        && (2..=4).contains(&b.len())
        && b.bytes().all(|c| c.is_ascii_alphanumeric())
}

/// Строки по порядку и номера тех, что не разобраны. Пустой текст — перевода нет, такая строка пропускается.
pub fn parse(src: &str) -> (Vec<Line>, Vec<usize>) {
    let (mut section, mut out, mut bad) = (String::new(), vec![], vec![]);
    for (i, l) in src.trim_start_matches('\u{feff}').lines().enumerate() {
        let l = l.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(s) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = s.trim().into();
            continue;
        }
        match l.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() && !section.is_empty() => {
                if !v.trim().is_empty() {
                    out.push(Line { section: section.clone(), key: k.trim().into(), text: v.trim().replace("\\n", "\n") });
                }
            }
            _ => bad.push(i + 1),
        }
    }
    (out, bad)
}

/// Тексты страницы в том виде, в каком их ждёт `app.js`. Чего в файле нет, того нет и здесь.
pub fn page(lines: &[Line]) -> Value {
    let mut root = Map::new();
    for l in lines {
        let (group, pair) = match l.section.as_str() {
            "language" if l.key == "name" => {
                root.insert("_".into(), l.text.clone().into());
                continue;
            }
            "modules" => (Some("m"), true),
            "settings" => (Some("s"), true),
            "firewall" => (Some("waf"), true),
            "groups" => (Some("g"), false),
            "page" => (None, false),
            s => match s.strip_prefix("page.") {
                Some(g) => (Some(g), false),
                None => continue,
            },
        };
        // Название и подсказка — пара, `имя.2` — место в списке.
        let (key, at) = if pair {
            l.key.strip_suffix(".hint").map_or((&*l.key, Some(0)), |k| (k, Some(1)))
        } else {
            let n = l.key.rsplit_once('.').and_then(|(k, n)| Some((k, n.parse::<usize>().ok().filter(|n| (1..100).contains(n))? - 1)));
            n.map_or((&*l.key, None), |(k, n)| (k, Some(n)))
        };
        let into = match group {
            Some(g) => root.entry(g).or_insert_with(|| Map::new().into()).as_object_mut(),
            None => Some(&mut root),
        };
        let Some(into) = into else { continue };
        let Some(at) = at else {
            into.insert(key.into(), l.text.clone().into());
            continue;
        };
        if let Value::Array(list) = into.entry(key).or_insert_with(|| Value::Array(vec![])) {
            while list.len() <= at {
                list.push("".into());
            }
            list[at] = l.text.clone().into();
        }
    }
    root.into()
}
