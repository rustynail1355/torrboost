//! Подсказка `--help`. Слова лежат в `lang/*.txt`, раздел `[help]`, а здесь — какие ключи есть и в каком порядке.

use crate::{absent, swap, version};
use std::io::Write;

/// Ключи, имя пояснения и имя слова, которое стоит на месте значения.
const KEYS: &[(&str, &str, &str)] = &[
    ("-d, --path", "path", "folder"),
    ("-p, --port", "port", "port"),
    ("-i, --ip", "ip", "address"),
    ("    --allow", "allow", "net"),
    ("-a, --httpauth", "httpauth", ""),
    ("-s, --searchwa", "searchwa", ""),
    ("-r, --rdb", "rdb", ""),
    ("-k, --dontkill", "dontkill", ""),
    ("-u, --ui", "ui", ""),
    ("    --tray", "tray", ""),
    ("-l, --logpath", "logpath", "file"),
    ("-w, --weblogpath", "weblogpath", "file"),
    ("-t, --torrentsdir", "torrentsdir", "folder"),
    ("-m, --maxsize", "maxsize", "bytes"),
    ("    --torrentaddr", "torrentaddr", "address"),
    ("-4, --pubipv4", "pubipv4", "address"),
    ("-6, --pubipv6", "pubipv6", "address"),
    ("    --proxyurl", "proxyurl", "address"),
    ("    --proxymode", "proxymode", "what"),
    ("-T, --tgtoken", "tgtoken", "key"),
    ("-f, --fusepath", "fusepath", "folder"),
    ("    --webdav", "webdav", ""),
    ("    --ssl", "ssl", ""),
    ("    --sslport", "sslport", "port"),
    ("    --sslcert, --sslkey", "sslcert", "file"),
    ("    --force-https", "force-https", ""),
    ("    --http-media", "http-media", ""),
    ("    --https-only", "https-only", ""),
    ("    --as-torrserver", "as-torrserver", ""),
    ("    --reset-settings", "reset-settings", ""),
    ("    --trial", "trial", ""),
    ("    --manual[=ru]", "manual", ""),
    ("    --version", "version", ""),
    ("-h, --help[=ru]", "help", ""),
];

/// Слова на месте значения лежат в том же разделе под именами `value.*`.
const VALUES: &[(&str, &str)] = &[
    ("folder", "value.folder"),
    ("port", "value.port"),
    ("address", "value.address"),
    ("net", "value.net"),
    ("file", "value.file"),
    ("bytes", "value.bytes"),
    ("what", "value.what"),
    ("key", "value.key"),
];

/// Язык просят ключом, `--help=ru`; иначе он как у системы, а незнакомый — английский.
pub fn show(asked: Option<&str>) {
    let lang = asked.map_or_else(language, pick);
    // Не print!: с `| head` он упал бы, когда читать перестали.
    let _ = std::io::stdout().write_all(text(lang).as_bytes());
}

/// Ответ на ключ запуска — на языке системы, журнал остаётся русским. Проба новой версии тоже говорит по-русски: её
/// слова показывает страница и переводит их сама.
pub fn say(text: &str) -> String {
    if std::env::args().any(|a| a == swap::TRIAL) { text.into() } else { ts_lang::error(language(), text) }
}

/// `ru_RU.UTF-8` → `ru`.
fn pick(want: &str) -> &'static str {
    ts_lang::pick(&want.split(['.', '@']).next().unwrap_or("").replace('_', "-"))
}

/// Переменные — в том порядке, в каком их читают программы Linux. В Windows их обычно нет, там спрашиваем систему.
pub fn language() -> &'static str {
    let set = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().filter_map(|k| std::env::var(k).ok()).find(|v| !v.is_empty());
    pick(&set.unwrap_or_else(ts_sys::tray::language))
}

fn text(lang: &str) -> String {
    let say = |key| ts_lang::text(ts_lang::HELP, lang, key);
    let shown = KEYS.iter().filter(|(k, ..)| absent::works(k) && (ts_sys::tray::HAS || !k.contains("--tray")));
    let rows: Vec<_> = shown
        .map(|(keys, name, value)| {
            let value = VALUES.iter().find(|(v, _)| v == value).map_or(String::new(), |(_, k)| format!(" {}", say(k)));
            (format!("{keys}{value}"), say(name))
        })
        .collect();
    // Столбец — по самому длинному ключу: слова в переводах разной длины.
    let wide = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    let codes: Vec<_> = ts_lang::NAMES.iter().map(|(c, _)| *c).collect();
    let rows: String = rows.iter().map(|(k, t)| format!("  {k:wide$}  {}\n", ts_lang::fill(t, &[codes.join(", ")]))).collect();
    format!("{}\n{}\n\n{rows}\n{}\n", version::NAME, say("intro"), say("more"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_has_words() {
        for (lang, own) in ts_lang::HELP.iter().filter(|(c, _)| ["en", "ru"].contains(c)) {
            let used = KEYS.iter().map(|k| k.1).chain(VALUES.iter().map(|v| v.1)).chain(["intro", "more"]);
            let mut used: Vec<_> = used.collect();
            let mut there: Vec<_> = own.iter().map(|(k, _)| *k).collect();
            used.sort();
            there.sort();
            assert_eq!(used, there, "{lang}: раздел [help] и таблица ключей расходятся");
        }
        assert!(KEYS.iter().all(|(_, _, v)| v.is_empty() || VALUES.iter().any(|(n, _)| n == v)));
        // Ключ, который сервер понимает, но в подсказке его нет.
        let main = include_str!("main.rs");
        for k in main.lines().filter_map(|l| l.trim().strip_prefix("\"--")?.split_once('"')).filter(|(_, l)| l.contains("=>")) {
            assert!(KEYS.iter().any(|(keys, ..)| keys.contains(&format!("--{}", k.0))), "--{} нет в --help", k.0);
        }
    }

    #[test]
    fn languages() {
        for (want, lang) in [("ru", "ru"), ("ru_RU.UTF-8", "ru"), ("en_US.UTF-8", "en"), ("C.UTF-8", "en"), ("POSIX", "en"), ("", "en")] {
            assert_eq!(pick(want), lang, "{want}");
        }
        let (en, ru) = (text("en"), text("ru"));
        assert!(en.contains("--path FOLDER ") && ru.contains("--path ПАПКА "));
        assert!(!en.contains(|c| ('\u{400}'..='\u{4ff}').contains(&c)), "{en}");
        // Пояснения в обоих языках стоят ровным столбцом.
        for t in [en, ru] {
            let rows = t.lines().filter(|l| l.starts_with("  ")).map(|l| l.chars().collect::<Vec<_>>());
            let at: std::collections::BTreeSet<_> =
                rows.map(|l| l.windows(3).rposition(|w| w[0] == ' ' && w[1] == ' ' && w[2] != ' ')).collect();
            assert_eq!(at.len(), 1, "{t}");
        }
    }
}
