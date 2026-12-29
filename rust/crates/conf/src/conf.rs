//! Разбор `torrserver.conf`. Ошибка в строке запуску не мешает: строка берёт своё обычное
//! значение, остальные действуют. Исключения: ошибка в `until` и `then` выключает все правила
//! скорости, ошибка в месте или папке кэша переносит его в память, 64 МБ.

use crate::expr::{self, Unit, Value, Vars};
use crate::keys::{GONE, KEYS, Val, find, module_keys, refuses, yes_no};
use crate::text::{cut_comment, head, one_space};
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;
use ts_contract::{PaceRule, PaceSpeed, Until};

#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    /// Ноль — ошибка не в одной строке.
    pub line: usize,
    /// «раздел.имя»; пусто — строку не удалось отнести ни к чему.
    pub name: String,
    /// Что не так. Само значение сюда не пишем: в строке может быть пароль.
    pub what: String,
    /// Что взято вместо неё.
    pub instead: String,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let mut at = vec![];
        if self.line > 0 {
            at.push(format!("строка {}", self.line));
        }
        if let Some((section, key)) = self.name.split_once('.') {
            at.push(format!("[{section}] {key}"));
        }
        let colon = if at.is_empty() { "" } else { ": " };
        write!(f, "{}{colon}{}. {}", at.join(", "), self.what, self.instead)
    }
}

/// Строка файла: как написана и что значит.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    pub val: Val,
    /// В строке ошибка, `val` — обычное значение.
    pub bad: bool,
    /// Только для `[network] listen`: адрес назвали, но с ошибкой. Качать со всех вместо него нельзя.
    pub lost: bool,
}

#[derive(Clone, Debug)]
pub struct Conf {
    /// Все строки по порядку: «раздел.имя» и значение как написано.
    pub lines: Vec<(String, String)>,
    /// По номерам `KEYS`; `None` — строки нет.
    pub set: Vec<Option<Line>>,
    pub rules: Vec<PaceRule>,
    pub modules: BTreeMap<String, bool>,
    pub module_sets: BTreeMap<String, BTreeMap<String, String>>,
    pub problems: Vec<Problem>,
    /// Место кэша задано с ошибкой: размер подбирали под диск, в памяти столько занимать нельзя.
    pub cache_lost: bool,
    /// Строка раздела `[password]`, которая похожа на сам пароль, но не действует из-за ошибки.
    pass_typo: Option<usize>,
    /// Пароль сервера, вписанный не в `[password]`: номер строки.
    pass_astray: Option<usize>,
    vars: Vars,
}

const NO_LISTEN: &str = "Запущенный с такой строкой, сервер качать не будет, чтобы не выйти в сеть мимо этого адреса. \
     Исправьте её и перезапустите сервер";
const ANY_LISTEN: &str = "Адреса здесь нет: запущенный с такой строкой, сервер качает на всех, порт — из строки port раздела [peers]";
const SKIPPED: &str = "Строка пропущена";
const FIRST: &str = "Действует первая строка";
const NO_VAR: &str = "Переменная не создана";
const RULES_OFF: &str = "Правила until и then выключены, качаем на полной скорости";

pub fn is_rule(key: &str) -> bool {
    key == "then" || key.starts_with("until ")
}

fn is_section(s: &str) -> bool {
    let core = KEYS.iter().any(|k| k.name.split_once('.').is_some_and(|(sec, _)| sec == s));
    core || s == "vars" || s == "modules" || module_keys(s).is_some_and(|m| !m.keys.is_empty())
}

/// Заголовок раздела, в котором потеряна скобка или обе.
pub(crate) fn broken_head(line: &str) -> bool {
    // `listen [fd00::2]` — адрес, а не заголовок: пропустить его вместе с разделом значило бы качать мимо VPN.
    let bare = !line.contains('=') && !is_listen(line) && (line.ends_with(']') || is_section(&line.to_lowercase()));
    head(line).is_none() && (line.starts_with('[') || bare)
}

/// Буквы и цифры имени; русские буквы, неотличимые на вид, — как латинские. Кавычки, тире и невидимые
/// знаки отброшены.
fn plain_name(s: &str) -> String {
    let same = |c| "аеорсухкмтвн".chars().zip("aeopcyxkmtbh".chars()).find(|(a, _)| *a == c).map_or(c, |(_, b)| b);
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).map(same).collect()
}

/// Похоже на раздел `[modules]`.
fn like_modules(line: &str) -> bool {
    plain_name(line).contains("modul")
}

/// Похоже на раздел `[password]`.
fn like_password(line: &str) -> bool {
    let name = plain_name(line);
    !like_modules(line) && ["pas", "word", &plain_name("парол")].iter().any(|w| name.contains(w))
}

/// Строка, в которую вписали сам пароль: имя похоже, значение есть и это не отказ вроде `password: no`.
fn records_password(line: &str) -> bool {
    let line = line.trim_start_matches(|c: char| !c.is_alphanumeric());
    let has = |(key, val): (&str, &str)| {
        let key = plain_name(key);
        let like = key.contains("pas") || key.contains(&plain_name("парол"));
        let val = val.trim_matches(|c: char| c.is_whitespace() || "=:\"".contains(c));
        like && !val.is_empty() && !refuses(val)
    };
    line.split_once(['=', ':']).is_some_and(has) || line.split_once(char::is_whitespace).is_some_and(has)
}

/// Строка чужого раздела, похожая на пароль сервера. Имя сверяем строже, чем в `[password]`: `proxy_password` и
/// `passive` — не о нём.
fn astray_password(line: &str) -> bool {
    let line = line.trim_start_matches(|c: char| !c.is_alphanumeric());
    let own = |key: &str| {
        let key = plain_name(key.rsplit('.').next().unwrap_or(key));
        let like = |start: &str| key.starts_with(start) && ["wor", "wd", "wr"].iter().any(|w| key.contains(w));
        ["pass", "pwd", "pswd"].contains(&key.as_str()) || like("pas") || key.starts_with(&plain_name("парол"))
    };
    let key = line.split_once(['=', ':']).or_else(|| line.split_once(char::is_whitespace)).map_or("", |(k, _)| k);
    own(key.trim()) && records_password(line)
}

/// Значение строки модуля: в кавычках можно всё, даже пробел с решёткой.
pub fn unquote(val: &str) -> &str {
    val.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(val)
}

impl Default for Conf {
    fn default() -> Conf {
        Conf {
            lines: vec![],
            set: vec![None; KEYS.len()],
            rules: vec![],
            modules: BTreeMap::new(),
            module_sets: BTreeMap::new(),
            problems: vec![],
            cache_lost: false,
            pass_typo: None,
            pass_astray: None,
            vars: Vars::new(),
        }
    }
}

pub(crate) fn is_listen(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || c == ':').next().is_some_and(|w| w.eq_ignore_ascii_case("listen"))
}

/// В строке `[network] listen` назван хоть какой-то адрес, пусть и с ошибкой. Пустая и `:50000` не называют никакого:
/// защищать нечего, и качаем, как без строки.
fn names_address(val: &str) -> bool {
    !val.is_empty() && !val.strip_prefix(':').is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

impl Conf {
    pub fn parse(text: &str) -> Conf {
        let mut c = Conf::default();
        let (mut section, mut known, mut rules_bad, mut seen) = (String::new(), true, false, HashSet::new());
        let (mut told, mut last, mut password) = (0, (0, ""), false);
        // Строки ниже, возможно, выключатели: раздел похож на [modules] или его ещё не было.
        let mut switches = true;
        // Заголовок [password] угадан по опечатке: чужие строки под ним могут быть из другого раздела.
        let mut guessed = false;
        for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            password |= c.shut(&section, guessed, &mut told, last);
            let (n, line) = (n + 1, cut_comment(line).trim());
            last = (n, line);
            if line.is_empty() {
                continue;
            }
            if let Some(name) = head(line) {
                guessed = false;
                switches = like_modules(&name);
                known = is_section(&name);
                if !known && like_password(&name) {
                    // Иначе пароль записан, а сервер открыт всем.
                    c.password_head(n, &name);
                    (known, guessed, section) = (true, true, "password".into());
                    told = c.problems.len();
                    continue;
                }
                if !known {
                    let shown = if name.contains([':', '=']) { String::new() } else { format!(" [{name}]") };
                    c.problem(n, "", format!("неизвестный раздел{shown}"), "Раздел пропущен");
                }
                section = name;
                continue;
            }
            if broken_head(line) {
                // `[password` или `[password] password = тайна`; слово password в [modules] — выключатель, он ниже.
                let (name, rest) = line.split_once(']').unwrap_or((line, ""));
                if like_password(name) && (line.starts_with('[') || section != "modules" && !name.contains(':')) {
                    c.password_head(n, name);
                    if records_password(rest) {
                        c.pass_typo.get_or_insert(n);
                    } else {
                        password |= c.lost(n, rest.trim(), false);
                    }
                    told = c.problems.len();
                    (known, guessed, switches, section) = (true, true, false, "password".into());
                    continue;
                }
                // Строки ниже — не из прежнего раздела, а чьи, сказать нельзя.
                c.problem(n, "", "заголовок раздела пишется отдельной строкой в скобках: [имя]", "Раздел пропущен");
                // «[modules] password = yes» или одно слово password в разделе [modules].
                password |= match line.split_once(']') {
                    Some((name, rest)) => c.lost(n, rest.trim(), like_modules(name)),
                    None => !line.starts_with('[') && c.lost(n, line, section == "modules"),
                };
                // «[server] password = тайна» и «password: тайна]» в чужом разделе.
                let rest = line.split_once(']').filter(|_| line.starts_with('[')).map_or(line, |(_, rest)| rest);
                if (section != "password" || line.starts_with('[')) && astray_password(rest) {
                    c.pass_astray.get_or_insert(n);
                }
                // «password: тайна]» — не заголовок.
                if section == "password" && !line.starts_with('[') && records_password(line) {
                    c.pass_typo.get_or_insert(n);
                }
                told = c.problems.len();
                switches = like_modules(line);
                (known, guessed, section) = (false, false, String::new());
                continue;
            }
            if !known {
                password |= c.lost(n, line, switches);
                if astray_password(line) {
                    c.pass_astray.get_or_insert(n);
                }
                told = c.problems.len();
                continue;
            }
            let (key, val) = line.split_once('=').unwrap_or(("", ""));
            let (mut key, val) = (one_space(key), val.trim());
            if section != "vars" {
                key = key.to_lowercase(); // `Password = yes` и `Allow = …` не должны молча пропасть
            }
            if key != "listen" && section == "network" && is_listen(line) {
                c.listen_astray(n, line);
                continue;
            }
            if key.is_empty() {
                c.problem(n, "", "нужна запись вида «имя = значение»", SKIPPED);
                continue;
            }
            if section.is_empty() {
                c.problem(n, "", "строка стоит до первого раздела", SKIPPED);
                continue;
            }
            let name = format!("{section}.{key}");
            // В строке `password: сек=рет` имя — уже кусок пароля: не показываем его ни в журнале, ни на странице.
            let colon = key.contains(':');
            let block = section == "vars" || section == "speed" && is_rule(&key);
            let stray = section == "password" && !module_keys(&section).is_some_and(|m| m.keys.iter().any(|(k, _)| *k == key));
            // Пароль сервера в чужом разделе: значение не показываем и там.
            let own = find(&name).is_some() || module_keys(&section).is_some_and(|m| m.keys.iter().any(|(k, _)| *k == key));
            let astray = !own && !block && section != "modules" && astray_password(line);
            let hidden = stray || colon && !block || astray;
            let shown = match (hidden, colon, section.as_str()) {
                (true, ..) => String::new(),
                (_, true, "vars") => "vars.…".into(),
                (_, true, _) => "speed.until …".into(),
                _ => name.clone(),
            };
            if !seen.insert(name.clone()) {
                let mut instead = FIRST;
                // Первая строка пустая, а адрес назван здесь: ради него и не качаем.
                if name == "network.listen"
                    && names_address(val)
                    && let Some(l) = find(&name).and_then(|i| c.set[i].as_mut()).filter(|l| l.bad)
                {
                    (l.lost, instead) = (true, NO_LISTEN);
                }
                c.problem(n, &shown, "задано второй раз", instead);
                continue;
            }
            if hidden {
                c.problem(n, "", format!("в разделе [{section}] такой настройки нет"), SKIPPED);
                continue;
            }
            c.lines.push((name.clone(), val.into()));
            if section == "vars" {
                if let Err(e) = c.var(&key, val) {
                    // Ошибка повторяет значение, а это может быть пароль, вписанный не туда.
                    let e = if astray_password(line) { "значение не разобрать".into() } else { e };
                    c.problem(n, &shown, e, NO_VAR);
                }
            } else if section == "modules" {
                match (module_keys(&key), yes_no(val)) {
                    (None, _) => c.problem(n, &name, "такого модуля нет", SKIPPED),
                    // Сервер, который владелец считает закрытым, не должен открыться из-за опечатки в значении.
                    (_, said) if key == "password" => {
                        let on = !refuses(val);
                        if on && said != Ok(true) {
                            c.problem(n, &name, "нужно yes или no", "Считаем, что пароль включён");
                        }
                        c.modules.insert(key, on);
                    }
                    // Не «как без этой строки»: модуль могли включить в приложении, а строкой хотели закрыть.
                    (Some(m), Err(e)) => {
                        c.problem(
                            n,
                            &name,
                            e,
                            if m.default {
                                "Модуль включён, как обычно"
                            } else {
                                "Модуль выключен, как обычно"
                            },
                        );
                        c.modules.insert(key, m.default);
                    }
                    (_, Ok(on)) => drop(c.modules.insert(key, on)),
                }
            } else if let Some(m) = module_keys(&section) {
                if (section.as_str(), key.as_str()) == ("dlna", "allow")
                    && let Err(e) = ts_allow::Allow::parse(unquote(val))
                {
                    c.problem(n, &name, e, "Модуль не запустится");
                }
                if m.keys.iter().any(|(k, _)| *k == key) {
                    c.module_sets.entry(section.clone()).or_default().insert(key, unquote(val).into());
                } else {
                    c.problem(n, &name, "такой настройки нет", SKIPPED);
                }
            } else if section == "speed" && is_rule(&key) {
                if let Err(e) = c.rule(&key, val) {
                    c.problem(n, &shown, e, RULES_OFF);
                    rules_bad = true;
                }
            } else {
                c.core(n, &name, val);
            }
        }
        password |= c.shut(&section, guessed, &mut told, last);
        // Явный отказ в [modules] главнее, а он может стоять и ниже. Записанный как надо пароль — тоже.
        let given = c.module_sets.get("password").and_then(|l| l.get("password")).is_some_and(|p| !p.is_empty());
        if let Some(n) = c.pass_typo
            && !given
            && !c.modules.contains_key("password")
        {
            c.problem(n, "", "похоже на сам пароль, но строка написана с ошибкой", "Считаем, что пароль включён");
            password = true;
        }
        if let Some(n) = c.pass_astray
            && !given
            && !c.modules.contains_key("password")
        {
            let instead = "Считаем, что пароль включён, и никого не пускаем: перенесите строку в [password]";
            c.problem(n, "", "похоже на пароль сервера, но строка не в разделе [password]", instead);
            password = true;
        }
        if password {
            c.modules.insert("password".into(), true);
        }
        if !rules_bad && c.rules.last().is_some_and(|r| r.until != Until::Always) {
            c.problem(0, "speed.then", "после строк until нужна строка then", RULES_OFF);
            rules_bad = true;
        }
        if rules_bad {
            c.rules.clear();
        }
        c
    }

    /// Ошибка в разделе, где сказано, кого пускать: может быть, это и есть список, просто с опечаткой в
    /// имени. Модуль узнаёт о ней из строки `error` и не запускается, иначе он открылся бы всем.
    /// `last` — номер и текст последней строки. Ответ — считать ли, что пароль включён.
    fn shut(&mut self, section: &str, guessed: bool, told: &mut usize, last: (usize, &str)) -> bool {
        let new = self.problems.get(*told).map(|p| (p.to_string(), [SKIPPED, FIRST, NO_VAR].contains(&p.instead.as_str())));
        if let Some((e, _)) = &new
            && module_keys(section).is_some_and(|m| m.keys.iter().any(|(k, _)| *k == "allow"))
        {
            self.module_sets.entry(section.into()).or_default().entry("error".into()).or_insert(e.clone());
        }
        let skipped = new.is_some_and(|(_, skipped)| skipped);
        if skipped && !["", "modules", "password"].contains(&section) && astray_password(last.1) {
            // Повтор своей строки модуля, если такая появится, сюда не попадает: у неё есть хозяин.
            let key = one_space(last.1.split_once('=').map_or("", |(k, _)| k)).to_lowercase();
            if !module_keys(section).is_some_and(|m| m.keys.iter().any(|(k, _)| *k == key)) {
                self.pass_astray.get_or_insert(last.0);
            }
        }
        if skipped && section == "password" && records_password(last.1) {
            self.pass_typo.get_or_insert(last.0);
        }
        let on = skipped && (section != "password" || guessed) && self.lost(last.0, last.1, section == "modules" || section.is_empty());
        *told = self.problems.len();
        on
    }

    /// Строка не действует: стоит не в своём разделе, повторяется или написана с ошибкой. Если она
    /// включала пароль, он включён, а если говорила, кого пускать, dlna не запустится: иначе опечатка,
    /// хотя бы и в заголовке раздела, открыла бы то, что хотели закрыть. `sure` — раздел `[modules]`: там
    /// это точно выключатель, а в других местах может быть и сам пароль.
    fn lost(&mut self, n: usize, line: &str, sure: bool) -> bool {
        let line = line.trim_start_matches(|c: char| !c.is_alphanumeric());
        let (key, val) = line.split_once(['=', ':']).or_else(|| line.split_once(char::is_whitespace)).unwrap_or((line, ""));
        let key = plain_name(key.rsplit('.').next().unwrap_or(key));
        let val = unquote(val.trim()).to_lowercase();
        if key == "allow" {
            let e = format!("строка {n}: allow стоит не в своём разделе, повторяется или написана с ошибкой");
            self.module_sets.entry("dlna".into()).or_default().entry("error".into()).or_insert(e);
        }
        let yes = ["y", "yes", "on", "true", "да", "1", "вкл", "enable", "enabled"];
        let on = ["pas", "auth", &plain_name("парол")].iter().any(|w| key.contains(w))
            && if sure { !refuses(&val) } else { yes.contains(&val.as_str()) };
        if on {
            self.problem(n, "", "похоже на включение пароля, но строка не на месте или с ошибкой", "Считаем, что пароль включён");
        }
        on
    }

    /// Заголовок раздела `[password]` написан с ошибкой. В скобках может быть и сам пароль: его не показываем.
    fn password_head(&mut self, n: usize, name: &str) {
        self.problem(n, "", "ошибка в заголовке раздела, похоже на [password]", "Считаем разделом [password]");
        if records_password(name) {
            self.pass_typo.get_or_insert(n);
        }
    }

    /// `listen 10.8.0.2:50000` без знака «=»: адрес задать хотели, и все адреса вместо него не годятся.
    fn listen_astray(&mut self, n: usize, line: &str) {
        let Some(i) = find("network.listen") else { return };
        let l = self.set[i].get_or_insert(Line { text: String::new(), val: usual(i), bad: true, lost: false });
        l.lost |= l.bad && names_address(line["listen".len()..].trim());
        let instead = match (l.bad, l.lost) {
            (false, _) => SKIPPED,
            (_, true) => NO_LISTEN,
            _ => ANY_LISTEN,
        };
        self.problem(n, "network.listen", "нужна запись вида «listen = 192.168.1.10:50000»", instead);
    }

    fn problem(&mut self, line: usize, name: &str, what: impl Into<String>, instead: impl Into<String>) {
        self.problems.push(Problem { line, name: name.into(), what: what.into(), instead: instead.into() });
    }

    fn core(&mut self, n: usize, name: &str, val: &str) {
        let Some(i) = find(name) else {
            if !GONE.contains(&name) {
                self.problem(n, name, "такой настройки нет", SKIPPED);
            }
            return;
        };
        let k = &KEYS[i];
        let got =
            if val.is_empty() && !k.def.is_empty() { Err("значение не указано".into()) } else { k.parse(val, &self.vars) };
        let bad = got.is_err();
        // Адрес могли назвать и выше, в строке без «=»: пустая его не отменяет.
        let above = self.set[i].as_ref().is_some_and(|l| l.lost);
        let lost = name == "network.listen" && bad && (above || names_address(val));
        let val_ok = got.unwrap_or_else(|e| {
            let mut instead = format!("Взято обычное значение: {}", if k.def.is_empty() { "не задано" } else { k.def });
            if matches!(name, "cache.place" | "cache.path") {
                self.cache_lost = true;
                instead += ". Кэш будет в памяти, 64 MB";
            }
            if name.starts_with("network.proxy") {
                instead += ". Пока здесь ошибка, а прокси задан, сервер не качает, чтобы не выйти в сеть мимо него";
            }
            if name == "network.listen" {
                instead = if lost { NO_LISTEN } else { ANY_LISTEN }.into();
            }
            self.problem(n, name, e, instead);
            usual(i)
        });
        self.set[i] = Some(Line { text: val.into(), val: val_ok, bad, lost });
    }

    fn var(&mut self, key: &str, val: &str) -> Result<(), String> {
        if !expr::is_name(key) {
            return Err("в имени переменной можно буквы, цифры и _, первой — буква".into());
        }
        if key == "bitrate" {
            return Err("имя bitrate занято: это битрейт фильма".into());
        }
        let v = expr::eval(val, &self.vars)?;
        self.vars.insert(key.into(), v);
        Ok(())
    }

    fn rule(&mut self, key: &str, val: &str) -> Result<(), String> {
        if self.rules.last().is_some_and(|r| r.until == Until::Always) {
            return Err("строка then должна быть последней".into());
        }
        let until = match key.strip_prefix("until ") {
            None => Until::Always,
            Some(src) => {
                let v = expr::eval(src, &self.vars)?;
                if v.v <= 0. {
                    return Err("порог должен быть больше нуля".into());
                }
                match v.unit {
                    Unit::Time => Until::Time(Duration::try_from_secs_f64(v.v).map_err(|_| "порог слишком большой")?),
                    Unit::Size => Until::Size(v.v as u64),
                    _ => return Err("порог задаётся временем (5 min) или объёмом (4 GB)".into()),
                }
            }
        };
        let out_of_order = self.rules.iter().any(|r| match (r.until, until) {
            (Until::Time(a), Until::Time(b)) => a >= b,
            (Until::Size(a), Until::Size(b)) => a >= b,
            _ => false,
        });
        if out_of_order {
            return Err("пороги until должны идти по возрастанию".into());
        }
        let speed = self.speed(val)?;
        self.rules.push(PaceRule { until, speed });
        Ok(())
    }

    /// Скорость правила: постоянная часть и сколько раз взять битрейт фильма.
    fn speed(&self, src: &str) -> Result<PaceSpeed, String> {
        let mut vars = self.vars.clone();
        let mut at = |bitrate: f64| {
            vars.insert("bitrate".into(), Value { v: bitrate, unit: Unit::Rate });
            let v = expr::eval(src, &vars)?;
            if v.unit == Unit::Rate && v.v > 0. {
                Ok(v.v)
            } else {
                Err("нужна скорость больше нуля, например 350 Mbit".to_string())
            }
        };
        let (a, b, c) = (at(1e6)?, at(2e6)?, at(4e6)?);
        let times = (b - a) / 1e6;
        if (c - b - 2. * (b - a)).abs() > 1e-6 * c.abs().max(1.) {
            return Err("bitrate можно умножать на число и складывать со скоростью, другие расчёты с ним не годятся".into());
        }
        let clean = |v: f64, near: f64| if v.abs() < 1e-9 * near.max(1.) { 0. } else { v };
        Ok(PaceSpeed { fixed: clean(a - times * 1e6, a), bitrates: clean(times, 1.) })
    }

    pub fn line(&self, name: &str) -> Option<&Line> {
        self.set[find(name)?].as_ref()
    }

    pub fn has_problem(&self, name: &str) -> bool {
        self.problems.iter().any(|p| p.name == name)
    }
}

/// Обычное значение настройки.
pub fn usual(i: usize) -> Val {
    KEYS[i].parse(KEYS[i].def, &Vars::new()).expect("обычные значения разбираются: это проверяет тест")
}
