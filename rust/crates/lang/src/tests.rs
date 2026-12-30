//! Проверка языковых файлов и того, что код не показывает человеку строк мимо них.

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const LANG: &str = "../../lang";
const HIDDEN: &str = "not-shown.txt";

fn read(p: impl AsRef<Path>) -> String {
    let p = p.as_ref();
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display())).replace("\r\n", "\n")
}

/// `раздел/имя` → текст.
fn texts(code: &str) -> BTreeMap<String, String> {
    let (lines, _) = file::parse(&read(format!("{LANG}/{code}.txt")));
    let mut out = BTreeMap::new();
    for l in lines {
        let k = format!("{}/{}", l.section, l.key);
        assert!(out.insert(k.clone(), l.text).is_none(), "lang/{code}.txt: {k} записано дважды");
    }
    out
}

/// Подстановки `{1}`, `{size}` и разметка бота `<b>`: в переводе должны быть те же.
fn marks(section: &str, s: &str) -> Vec<String> {
    let cut = |open: char, close: char| {
        s.match_indices(open).filter_map(move |(i, _)| Some(s[i..=i + s[i..].find(close)?].to_string())).collect::<Vec<_>>()
    };
    let mut out = cut('{', '}');
    if section == "bot" {
        out.extend(cut('<', '>'));
    }
    out.sort();
    out
}

#[test]
fn languages_match() {
    let en = texts("en");
    let mut wrong = vec![];
    for (code, _) in NAMES {
        let own = texts(code);
        for (k, t) in &own {
            let section = k.split('/').next().unwrap();
            match en.get(k) {
                None => wrong.push(format!("{code}: строки {k} нет в en.txt")),
                Some(e) if marks(section, e) != marks(section, t) => {
                    wrong.push(format!("{code}: {k}: в английском {:?}, здесь {:?}", marks(section, e), marks(section, t)));
                }
                _ => {}
            }
            // Страница вставляет эти тексты в разметку как есть.
            if (section.starts_with("page") || section == "firewall") && t.contains(['<', '>', '&', '"']) {
                wrong.push(format!("{code}: {k}: знаки < > & \" на странице нельзя, кавычки — “ ” или « »"));
            }
        }
        // Русский и английский ведём сами, в остальных непереведённое покажется по-английски.
        if *code == "ru" {
            wrong.extend(en.keys().filter(|k| !own.contains_key(*k)).map(|k| format!("ru: нет строки {k}")));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Всё, что просит сценарий страницы, есть в файле, и слов мимо файла в нём нет.
#[test]
fn page_has_no_words_of_its_own() {
    let page: serde_json::Value = serde_json::from_str(page("en")).unwrap();
    let mut wrong = vec![];
    // Имена, которые сценарий складывает из частей.
    let glued = "test404 test409 test410 test422 chkok chkbad chkunknown why_space why_rights why_full why_big failed unavailable mistake";
    wrong.extend(glued.split(' ').filter(|k| page.get(k).is_none()).map(|k| format!("app.js берёт {k}, а в lang/en.txt его нет")));
    for f in std::fs::read_dir("../modules/page").unwrap().map(|f| f.unwrap().path()) {
        let name = f.file_name().unwrap().to_string_lossy().into_owned();
        if !name.ends_with(".js") {
            continue;
        }
        let src = read(&f);
        for used in src.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')) {
            if let Some(k) = used.strip_prefix("L.").and_then(|k| k.split('.').next()).filter(|k| page.get(k).is_none()) {
                wrong.push(format!("{name}: L.{k} нет в lang/en.txt"));
            }
        }
        // В двойных и обратных кавычках слов тоже нет. «Сезон» ищут в именах файлов.
        for (i, l) in without_notes(&src).lines().enumerate().filter(|(_, l)| cyrillic(&l.replace("сезон", ""))) {
            wrong.push(format!("{name}:{}: русские буквы вне lang: {}", i + 1, l.chars().take(90).collect::<String>()));
        }
        for (line, s) in js_strings(&src) {
            // Русские слова и английские слова между знаками разметки или в подписи.
            let shown = s.split('>').skip(1).map(|p| p.split('<').next().unwrap());
            let label = ["title=\"", "placeholder=\"", "aria-label=\"", "alt=\""];
            let label = label.iter().filter_map(|l| Some(s.split_once(l)?.1.split('"').next().unwrap()));
            let word = |t: &str| t.split(|c: char| !c.is_alphabetic()).any(|w| w.len() > 3) && !t.starts_with("TorrBoost");
            // `msg('Saved successfully')`: слова подряд без знаков разметки и кода.
            let words: Vec<_> = s.split(' ').collect();
            let phrase = words.len() > 1
                && words.iter().all(|w| w.len() > 1 && w.trim_end_matches(['.', ',', '!', '?']).chars().all(char::is_alphabetic));
            if cyrillic(&s) || (phrase && !["Dolby Vision", "tbody tr"].contains(&s.as_str())) || shown.chain(label).any(word) {
                wrong.push(format!("{name}:{line}: «{s}» — впишите текст в lang/en.txt и lang/ru.txt"));
            }
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

/// Пояснения `/* … */` заменены пустыми строками, чтобы номера строк не сбились.
fn without_notes(src: &str) -> String {
    let mut parts = src.split("/*");
    let first = parts.next().unwrap().to_string();
    parts.fold(first, |s, p| {
        let (note, rest) = p.split_once("*/").unwrap_or((p, ""));
        s + &"\n".repeat(note.matches('\n').count()) + rest
    })
}

/// Строки в одинарных кавычках вне пояснений.
fn js_strings(src: &str) -> Vec<(usize, String)> {
    let (mut out, mut i) = (vec![], 0);
    let b = src.as_bytes();
    while i < b.len() {
        if src[i..].starts_with("/*") {
            i += src[i..].find("*/").unwrap() + 2;
        } else if b[i] == b'\'' && !(i > 0 && matches!(b[i - 1], b'"' | b'\\')) {
            let from = i + 1;
            i = from;
            while i < b.len() && b[i] != b'\'' && b[i] != b'\n' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            out.push((src[..from].matches('\n').count() + 1, src[from..i.min(b.len())].to_string()));
            i += 1;
        } else {
            i += src[i..].chars().next().unwrap().len_utf8();
        }
    }
    out
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for p in std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()) {
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(p);
        }
    }
}

/// Русские строки кода вне тестов, пояснений, журнала и проверок «такого не бывает».
fn rust_strings(src: &str) -> Vec<(usize, String)> {
    let end = src.match_indices("#[cfg(").find(|(i, _)| {
        let mut l = src[*i..].lines();
        l.next().is_some_and(|l| l.contains("test"))
            && l.find(|l| !l.starts_with("#[")).is_some_and(|l| l.contains("mod ") && l.ends_with('{'))
    });
    let src = end.map_or(src, |(i, _)| &src[..i]);
    let silent = ["log!(", "debug!(", "panic!(", "unreachable!(", "assert!(", "assert_eq!(", "assert_ne!(", ".expect("];
    let (mut out, mut deep, mut i) = (vec![], vec![], 0);
    while let Some(c) = src[i..].chars().next() {
        let rest = &src[i..];
        let raw = rest.strip_prefix('r').map(|r| r.len() - r.trim_start_matches('#').len());
        let raw = raw.filter(|n| rest[1 + n..].starts_with('"') && !src[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_'));
        let mut add = |s: String| {
            if cyrillic(&s) && !deep.contains(&true) {
                out.push((src[..i].matches('\n').count() + 1, s));
            }
        };
        if rest.starts_with("//") {
            i += rest.find('\n').unwrap_or(rest.len());
        } else if rest.starts_with("/*") {
            i += rest.find("*/").unwrap() + 2;
        } else if let Some(n) = raw {
            let close = format!("\"{}", "#".repeat(n));
            let len = rest[2 + n..].find(&close).unwrap();
            add(rest[2 + n..][..len].into());
            i += 2 + n + len + close.len();
        } else if c == '"' {
            let (b, mut e) = (rest.as_bytes(), 1);
            while b[e] != b'"' {
                e += if b[e] == b'\\' { 2 } else { 1 };
            }
            // `\` в конце строки склеивает её со следующей.
            let mut parts = rest[1..e].split("\\\n");
            let first = parts.next().unwrap().to_string();
            add(parts.fold(first, |s, p| s + p.trim_start()).replace("\\n", "\n").replace("\\\"", "\""));
            i += e + 1;
        } else if c == '\'' {
            // Знак в кавычках, а не время жизни.
            let len = rest.strip_prefix("'\\").and_then(|r| r.find('\'')).filter(|n| (1..10).contains(n)).map(|n| n + 3);
            let one =
                rest[1..].chars().next().map(|c| 1 + c.len_utf8()).filter(|n| !rest.starts_with("'\\") && rest[*n..].starts_with('\''));
            i += len.or(one.map(|n| n + 1)).unwrap_or(1);
        } else {
            match c {
                '(' | '[' | '{' => deep.push(silent.iter().any(|s| src[..=i].ends_with(s))),
                ')' | ']' | '}' => drop(deep.pop()),
                _ => {}
            }
            i += c.len_utf8();
        }
    }
    out
}

/// Вместо `{name}` и `{:.1}` — то, что там бывает.
fn filled(s: &str) -> String {
    let (mut out, mut rest) = (String::new(), s);
    while let Some((a, b)) = rest.split_once('{') {
        out += a;
        rest = b.split_once('}').map_or("", |(_, r)| r);
        out += "X1";
    }
    (out + rest).trim_start_matches([',', '.', ';', ' ']).trim().into()
}

/// Каждая русская строка кода либо переводится, либо перечислена в `not-shown.txt`: человек её не увидит.
#[test]
fn errors_are_translated() {
    let hidden = read(HIDDEN);
    let hidden: BTreeSet<_> = hidden.lines().filter(|l| !l.starts_with("//") && !l.is_empty()).collect();
    let (mut files, mut seen, mut wrong, mut used) = (vec![], BTreeSet::new(), vec![], BTreeSet::new());
    sources(Path::new(".."), &mut files);
    let samples = texts("ru");
    for f in files.iter().filter(|f| !f.starts_with("../lang")) {
        for (line, s) in rust_strings(&read(f)) {
            let one = s.trim().replace('\n', "\\n");
            if hidden.contains(one.as_str()) {
                // Одно слово бывает и в журнале, и в ошибке.
                used.extend(known(&one).map(|(k, _)| k));
                seen.insert(one);
                continue;
            }
            let s = filled(s.strip_prefix("ОШИБКА: ").unwrap_or(&s)); // это слово со страницы убирает `all_problems`
            used.extend(known(&s).into_iter().chain(s.split(". ").filter_map(known)).map(|(k, _)| k));
            if cyrillic(&error("en", &s)) {
                wrong.push(format!("{}:{line}\t{one}", f.display()));
            }
        }
    }
    let help =
        "Эти строки не переведены. Увидит человек — впишите их в [errors] в lang/ru.txt и lang/en.txt, нет — в crates/lang/not-shown.txt";
    assert!(wrong.is_empty(), "{help}\n{}", wrong.join("\n"));
    let old: Vec<_> = hidden.iter().filter(|l| !seen.contains(**l)).collect();
    assert!(old.is_empty(), "в not-shown.txt лишнее, в коде такого уже нет:\n{old:#?}");
    // Склеенные при выводе и части других фраз в коде целиком не встречаются.
    let glued = ["строка ", "[{1}] {2} (строка ", "неизвестный раздел", "нет переменной"];
    let old: Vec<_> = samples.iter().filter_map(|(k, t)| Some((k.strip_prefix("errors/")?, t))).collect();
    let old: Vec<_> = old.iter().filter(|(k, t)| !used.contains(k) && !glued.iter().any(|g| t.starts_with(g))).collect();
    assert!(old.is_empty(), "в [errors] есть фразы, которых в коде уже нет или они там другие:\n{old:#?}");
}

#[test]
fn error_in_parts() {
    for (ru, en) in [
        ("такого модуля нет", "there is no such module"),
        (
            "строка 5, [server] port: нужно число от 1 до 65535. Взято обычное значение: 8090",
            "line 5, [server] port: use a number from 1 to 65535. The default is used: 8090",
        ),
        (
            "строка 7: в разделе [cache] такой настройки нет. Строка пропущена",
            "line 7: section [cache] has no such setting. The line is ignored",
        ),
        ("ошибка в строке cache.size: нет переменной «мой_кэш»", "error in line cache.size: there is no variable “мой_кэш”"),
        (
            "адреса 1.2.3.500 не бывает: 500 больше 255. Можно all, home или адреса и подсети через запятую",
            "1.2.3.500 is not a possible IPv4 address: 500 is greater than 255. Use all, home, or addresses and subnets separated by commas",
        ),
        ("сеть недоступна: Permission denied (os error 13)", "the network is not available: Permission denied (os error 13)"),
        ("url: нужен полный путь; нужно yes или no", "url: a full path is needed; use yes or no"),
        ("такого мы ещё не писали", "такого мы ещё не писали"),
        ("plain text", "plain text"),
    ] {
        assert_eq!(error("en", ru), en);
        assert_eq!(error("ru", ru), ru);
    }
    // Отказ от обновления: восемь непонятых строк подряд.
    let one = "[password] password (строка 5 в torrserver.conf): такой строки она не знает. Без неё сервер остался бы без этого пароля. ";
    let told = error(
        "en",
        &format!(
            "Версия 3.2.0 не поставлена, работает прежняя. Новая версия не понимает строку, которая защищает ваш сервер. {}Что сделать: исправьте строку и, не перезапуская сервер, обновите ещё раз",
            one.repeat(8)
        ),
    );
    assert!(!cyrillic(&told), "{told}");
    // Присланное чужим не занимает процессор.
    let now = std::time::Instant::now();
    for one in ["я, ", "непонятно «", "строка 1: ", "папка : я. "] {
        for len in [LONG / 40, LONG / 20, 1 << 18] {
            error("en", &format!("непонятно «{}»", one.repeat(len)));
        }
    }
    assert!(now.elapsed().as_secs() < 20, "{:?}", now.elapsed());
}

#[test]
fn places_and_languages() {
    assert_eq!(fill("{2} b {1} {3} {x}", &["{2}", "2"]), "2 b {2} {3} {x}");
    assert_eq!(fill("100% {", &["x"]), "100% {");
    assert_eq!((pick("ru-RU"), pick("RU"), pick("xx"), pick("")), ("ru", "ru", "en", "en"));
    for (c, ok) in [("de", true), ("pt-BR", true), ("../x", false), ("de-.", false), ("DE", false), ("not-shown", false), ("README", false)]
    {
        assert_eq!(file::is_code(c), ok, "{c}");
    }
    let (l, bad) = file::parse(
        "\u{feff}# x\nпотеряна = 1\n[language]\r\nname = Deutsch\n[page]\nadd = a = b\\nc\nwatch =\nмусор\nunits.2 = KB\n[settings]\nserver.port.hint = h\n[bot]\nx = y\n",
    );
    assert_eq!(bad, [2, 8]);
    let want = serde_json::json!({"_": "Deutsch", "add": "a = b\nc", "units": ["", "KB"], "s": {"server.port": ["", "h"]}});
    assert_eq!(file::page(&l), want);
}

const INSTALLER: &str = "../../linux/install.sh";
const FROM: &str = "# >>> Тексты";
const TO: &str = "# <<<\n";

/// Тексты установщика для `sh`. Он приходит одним файлом через `curl | sudo sh`, и взять их рядом ему негде.
fn for_shell() -> String {
    let own = |code: &str| {
        let all = texts(code).into_iter();
        all.filter_map(|(k, t)| Some((k.strip_prefix("install/")?.to_string(), t))).collect::<BTreeMap<_, _>>()
    };
    let mut out =
        format!("{FROM} из lang/*.txt, раздел [install]. Правьте там, сюда их переносит LANG_FIX=1 cargo test -p ts-lang installer\n");
    let codes: Vec<_> = NAMES.iter().map(|(c, _)| *c).collect();
    out += &format!("LANGS='{}'\ntext() {{ # имя строки; ответ — в $T\n  case $lang/$1 in\n", codes.join(" "));
    // Английский последним и под звёздочкой: он же вместо непереведённого.
    for (code, before) in codes.iter().filter(|c| **c != "en").map(|c| (*c, *c)).chain([("en", "*")]) {
        for (k, t) in own(code) {
            assert!(k.bytes().all(|b| b.is_ascii_lowercase() || b"._".contains(&b)), "[install] {k}: имя из латинских букв, точки и _");
            out += &format!("    {before}/{k}) T='{}' ;;\n", t.replace('\'', r"'\''"));
        }
    }
    out + "    *) T=$1 ;;\n  esac\n}\n" + TO
}

#[test]
fn installer_has_the_same_texts() {
    let src = read(INSTALLER);
    let (before, rest) = src.split_once(FROM).unwrap();
    let (_, after) = rest.split_once(TO).unwrap();
    let want = format!("{before}{}{after}", for_shell());
    if std::env::var_os("LANG_FIX").is_some() {
        return std::fs::write(INSTALLER, want).unwrap();
    }
    assert!(src == want, "тексты в linux/install.sh не те, что в lang: LANG_FIX=1 cargo test -p ts-lang installer");
    // Слова мимо lang и имена, которых там нет.
    let (code, en) = (format!("{before}{after}"), texts("en"));
    let mut used = BTreeSet::new();
    for (i, l) in code.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with('#')) {
        let (l, at) = (l.split(" # ").next().unwrap(), format!("install.sh, строка {} без учёта текстов", i + 1));
        assert!(!cyrillic(l), "{at}: слова мимо lang: {l}");
        for call in ["say ", "die ", "fill ", "text "] {
            for (from, _) in l.match_indices(call).filter(|(i, _)| *i == 0 || l[..*i].ends_with([' ', ';', '{'])) {
                let rest = &l[from + call.len()..];
                if rest.starts_with("\"$@\"") || rest.starts_with("\"$1\"") {
                    continue;
                }
                let key = rest.split([' ', ';', ')']).next().unwrap();
                let text = en.get(&format!("install/{key}")).unwrap_or_else(|| panic!("{at}: {key} нет в lang/en.txt"));
                assert_eq!(text.contains("{1}"), rest[key.len()..].starts_with(" \""), "{at}: {key}: значение и {{1}} расходятся");
                used.insert(format!("install/{key}"));
            }
        }
    }
    let old: Vec<_> = en.keys().filter(|k| k.starts_with("install/") && !used.contains(*k)).collect();
    assert!(old.is_empty(), "в [install] лишнее, установщик такого не говорит: {old:?}");
}
