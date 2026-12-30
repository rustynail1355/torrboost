//! Сверяет инструкцию (`docs/manual.md` и `docs/manual.ru.md`) с таблицей настроек: описана каждая настройка и
//! каждый модуль, лишних нет, а строка под заголовком (название на странице, обычное значение, пределы, когда
//! действует) совпадает с кодом. Эту строку руками не пишут: `MANUAL_FIX=1 cargo test -p ts-conf manual`.

use crate::keys::{Apply, KEYS, Key, Kind, MODULES, Val};
use std::collections::BTreeMap;

const EXAMPLE: &str = include_str!("../../../torrserver.conf.example");
/// Правила скорости и свои величины: имена у них любые, в таблице их нет.
const OWN: &[&str] = &["vars", "speed.until", "speed.then"];

struct Lang {
    file: &'static str,
    texts: &'static str,
    ru: bool,
}

const LANGS: [Lang; 2] = [
    Lang { file: "manual.md", texts: include_str!("../../../lang/en.txt"), ru: false },
    Lang { file: "manual.ru.md", texts: include_str!("../../../lang/ru.txt"), ru: true },
];

/// Названия со страницы: `cache.size` из раздела `[settings]`, `dlna` из `[modules]`.
fn titles(texts: &'static str) -> BTreeMap<&'static str, &'static str> {
    let (mut inside, mut all) = (false, BTreeMap::new());
    for l in texts.lines() {
        if l.starts_with('[') {
            inside = ["[settings]", "[modules]"].contains(&l.trim());
        } else if let Some((name, text)) = l.split_once('=')
            && inside
            && !l.starts_with('#')
        {
            all.insert(name.trim(), text.trim());
        }
    }
    all
}

/// Обычные значения строк модулей: в таблице их нет, есть только в образце.
fn usual() -> BTreeMap<String, String> {
    let (mut section, mut all) = (String::new(), BTreeMap::new());
    for l in EXAMPLE.lines() {
        if let Some(s) = l.strip_prefix('[').and_then(|l| l.split(']').next()) {
            section = s.into();
        } else if let Some((name, val)) = l.strip_prefix('#').and_then(|l| l.split_once('='))
            && !name.starts_with(' ')
        {
            let val = val.split_once(" #").map_or(val, |(v, _)| v).trim();
            all.insert(format!("{section}.{}", name.trim()), val.to_string());
        }
    }
    all
}

fn limits(k: &Key, ru: bool) -> String {
    let or = if ru { " или " } else { " or " };
    let words = |w: &[&str]| w.iter().map(|w| format!("`{w}`")).collect::<Vec<_>>().join(or);
    let text = match &k.kind {
        Kind::Num { word, lo, hi, .. } | Kind::Whole { word, lo, hi } => {
            let show = |v: f64| if v == 0. { "0".into() } else { k.show(&Val::Num(v)) };
            // Предел в один байт человеку ничего не говорит.
            let range = match (show(*lo), show(*hi)) {
                (lo, _) if lo.starts_with("0 KB") => String::new(),
                (lo, hi) if ru => format!("от `{lo}` до `{hi}`"),
                (lo, hi) => format!("from `{lo}` to `{hi}`"),
            };
            match (range.as_str(), *word) {
                (r, "") => r.into(),
                ("", w) => format!("`{w}`{or}{}", if ru { "размер" } else { "a size" }),
                (r, w) => format!("`{w}`{or}{r}"),
            }
        }
        Kind::Part if ru => "от `0` до `100%` или размер, например `200 MB`".into(),
        Kind::Part => "from `0` to `100%` or a size, for example `200 MB`".into(),
        Kind::Yes => words(&["yes", "no"]),
        Kind::Choice(all) => words(all),
        Kind::Path => if ru { "полный путь" } else { "a full path" }.into(),
        Kind::Line(_) | Kind::List { .. } => return String::new(),
    };
    if ru { format!(" Можно: {text}.") } else { format!(" Allowed: {text}.") }
}

/// Строка под заголовком. `None` — такой настройки нет.
fn line(name: &str, l: &Lang, titles: &BTreeMap<&str, &str>, usual: &BTreeMap<String, String>) -> Option<String> {
    let ru = l.ru;
    let title = |id: &str| {
        let t = titles.get(id).unwrap_or_else(|| panic!("нет названия {id}"));
        if ru { format!("«{t}»") } else { format!("“{t}”") }
    };
    let value = |v: &str| match v {
        "" if ru => "не задано".to_string(),
        "" => "not set".into(),
        v => format!("`{v}`"),
    };
    let (on_page, normal) = if ru { ("На странице", "Обычно") } else { ("On the page", "Default") };
    if let Some(m) = MODULES.iter().find(|m| m.id == name) {
        let state = match (m.default, ru) {
            (true, true) => "включён",
            (false, true) => "выключен",
            (true, false) => "on",
            (false, false) => "off",
        };
        return Some(format!("{on_page}: {}. {normal}: {state}.", title(name)));
    }
    if let Some(k) = KEYS.iter().find(|k| k.name == name) {
        let when = match (k.apply, ru) {
            (Apply::Now, true) => "Действует сразу.",
            (Apply::Engine, true) => "Действует со страницы сразу.",
            (Apply::Restart, true) => "Действует после перезапуска.",
            (Apply::Now, false) => "Takes effect at once.",
            (Apply::Engine, false) => "Takes effect at once when changed on the page.",
            (Apply::Restart, false) => "Takes effect after a restart.",
        };
        return Some(format!("{on_page}: {}. {normal}: {}.{} {when}", title(name), value(k.def), limits(k, ru)));
    }
    let (module, key) = name.split_once('.')?;
    MODULES.iter().find(|m| m.id == module)?.keys.iter().find(|(k, _)| *k == key)?;
    Some(format!("{on_page}: {}. {normal}: {}.", title(name), value(&usual[name])))
}

/// `#### `[cache] size`` → `cache.size`, `### `dlna` — …` → `dlna`.
fn heading(l: &str) -> Option<String> {
    let name = |l: &str| l.split_once('`').map(|(n, _)| n.to_string());
    if let Some(l) = l.strip_prefix("#### `[") {
        return Some(name(l)?.replacen("] ", ".", 1).trim_end_matches(']').into());
    }
    l.strip_prefix("### `").and_then(name)
}

#[test]
fn manual_is_true() {
    let usual = usual();
    for l in &LANGS {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs").join(l.file);
        let was = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
        let titles = titles(l.texts);
        let mut lines: Vec<String> = was.lines().map(String::from).collect();
        let mut seen = vec![];
        for i in 0..lines.len() {
            let Some(name) = heading(&lines[i]) else { continue };
            assert!(!seen.contains(&name), "{}: {name} описано дважды", l.file);
            if !OWN.contains(&name.as_str()) {
                let want = line(&name, l, &titles, &usual).unwrap_or_else(|| panic!("{}: настройки {name} нет", l.file));
                if std::env::var_os("MANUAL_FIX").is_none() {
                    assert_eq!(lines[i + 2], want, "{}: {name}; исправит MANUAL_FIX=1 cargo test -p ts-conf manual", l.file);
                }
                lines[i + 2] = want;
            }
            seen.push(name);
        }
        let of = |m: &crate::keys::ModuleKeys| m.keys.iter().map(|(k, _)| format!("{}.{k}", m.id)).collect::<Vec<_>>();
        let all = KEYS.iter().map(|k| k.name.to_string());
        let all = all.chain(MODULES.iter().map(|m| m.id.into())).chain(MODULES.iter().flat_map(of));
        let lost: Vec<_> = all.filter(|k| !seen.contains(k)).collect();
        assert!(lost.is_empty(), "{}: не описаны {lost:?}", l.file);
        let new = lines.join("\n") + "\n";
        if new != was && std::env::var_os("MANUAL_FIX").is_some() {
            std::fs::write(&path, new).unwrap();
        }
    }
}
