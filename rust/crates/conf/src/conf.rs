//! Разбор `torrserver.conf`. Ошибка в строке запуску не мешает: строка берёт своё обычное
//! значение, остальные действуют. Исключение: ошибка в `until` и `then` выключает все правила
//! скорости. Для пароля, адреса пиров и прокси
//! исключений нет (решение владельца): защита, вписанная с ошибкой, не действует, и об этом сказано прямо.

use crate::expr::{self, Unit, Value, Vars};
use crate::keys::{GONE, KEYS, Val, find, module_keys, refuses, yes_no};
use crate::lines::check;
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
    /// Номер пропущенной строки, похожей на пароль или его включение.
    pass_lost: Option<usize>,
    vars: Vars,
}

const SKIPPED: &str = "Строка пропущена";
pub(crate) const FIRST: &str = "Действует первая строка";
const NO_SWITCH: &str = "Действует обычное: пароль спрашивается, только если он задан";
const NO_PASSWORD: &str =
    "Строка не действует. Если пароль не задан в другом месте, сервер его не спрашивает и открыт всем, кого пускает allow";
const NO_WORD: &str = "нужно yes или no";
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
    // `listen [fd00::2]` — адрес, а не заголовок: остальные строки раздела действуют.
    let bare = !line.contains('=') && !is_listen(line) && (line.ends_with(']') || is_section(&line.to_lowercase()));
    head(line).is_none() && (line.starts_with('[') || bare)
}

/// Буквы и цифры имени; русские буквы, неотличимые на вид, — как латинские. Кавычки, тире и невидимые
/// знаки отброшены.
fn plain_name(s: &str) -> String {
    let same = |c| "аеорсухкмтвн".chars().zip("aeopcyxkmtbh".chars()).find(|(a, _)| *a == c).map_or(c, |(_, b)| b);
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).map(same).collect()
}

/// Похоже на раздел `[password]`.
fn like_password(line: &str) -> bool {
    let name = plain_name(line);
    ["pas", "word", &plain_name("парол")].iter().any(|w| name.contains(w))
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
            pass_lost: None,
            vars: Vars::new(),
        }
    }
}

fn is_listen(line: &str) -> bool {
    line.split(|c: char| c.is_whitespace() || c == ':').next().is_some_and(|w| w.eq_ignore_ascii_case("listen"))
}

impl Conf {
    pub fn parse(text: &str) -> Conf {
        let mut c = Conf::default();
        let (mut section, mut known, mut rules_bad, mut seen) = (String::new(), true, false, HashSet::new());
        for (n, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let (n, line) = (n + 1, cut_comment(line).trim());
            if line.is_empty() {
                continue;
            }
            if let Some(name) = head(line) {
                known = is_section(&name);
                if !known {
                    // В скобках бывает и сам пароль: `[password: тайна]`.
                    let shown = match name.contains([':', '=']) {
                        _ if like_password(&name) => ", похоже на [password]".into(),
                        true => String::new(),
                        false => format!(" [{name}]"),
                    };
                    c.problem(n, "", format!("неизвестный раздел{shown}"), "Раздел пропущен");
                    c.skipped(n, "password", &name);
                }
                section = name;
                continue;
            }
            if broken_head(line) {
                // Строки ниже — не из прежнего раздела, а чьи, сказать нельзя.
                c.problem(n, "", "заголовок раздела пишется отдельной строкой в скобках: [имя]", "Раздел пропущен");
                // «[password] password = тайна» и «password: тайна]».
                c.skipped(n, &section, line.split_once(']').filter(|_| line.starts_with('[')).map_or(line, |(_, rest)| rest.trim()));
                (known, section) = (false, String::new());
                continue;
            }
            if !known {
                c.skipped(n, "", line);
                continue;
            }
            let (key, val) = line.split_once('=').unwrap_or(("", ""));
            let (mut key, val) = (one_space(key), val.trim());
            if section != "vars" {
                key = key.to_lowercase(); // `Password = yes` и `Allow = …` не должны молча пропасть
            }
            if key.is_empty() {
                // `listen 10.8.0.2:50000` без знака «=»: о защите говорим и здесь.
                let word = line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').next().unwrap_or_default().to_lowercase();
                c.problem(n, "", "нужна запись вида «имя = значение»", format!("{SKIPPED}{}", follows(&format!("{section}.{word}"))));
                c.skipped(n, &section, line);
                continue;
            }
            if section.is_empty() {
                c.problem(n, "", "строка стоит до первого раздела", SKIPPED);
                c.skipped(n, "", line);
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
                c.problem(n, &shown, "задано второй раз", FIRST);
                c.skipped(n, &section, line);
                continue;
            }
            if hidden {
                c.problem(n, "", format!("в разделе [{section}] такой настройки нет"), SKIPPED);
                c.skipped(n, &section, line);
                continue;
            }
            c.lines.push((name.clone(), val.into()));
            if section == "vars" {
                if let Err(e) = c.var(&key, val) {
                    // Ошибка повторяет значение, а это может быть пароль, вписанный не туда.
                    let e = if astray_password(line) { "значение не разобрать".into() } else { e };
                    c.problem(n, &shown, e, NO_VAR);
                    c.skipped(n, "", line);
                }
            } else if section == "modules" {
                // `password = nikita85` начинается с n, но это не «нет», а ошибка.
                let said = yes_no(val).and_then(|on| if key == "password" && !on && !refuses(val) { Err(NO_WORD.into()) } else { Ok(on) });
                match (module_keys(&key), said) {
                    (None, _) => {
                        c.problem(n, &name, "такого модуля нет", SKIPPED);
                        c.skipped(n, &section, line);
                    }
                    (_, Err(e)) if key == "password" => c.problem(n, &name, e, NO_SWITCH),
                    // Не «как без этой строки»: модуль могли включить в приложении, а строкой хотели закрыть.
                    (Some(m), Err(e)) => {
                        let usual = if m.default {
                            "Модуль включён, как обычно"
                        } else {
                            "Модуль выключен, как обычно"
                        };
                        c.problem(n, &name, e, usual);
                        c.modules.insert(key, m.default);
                    }
                    (_, Ok(on)) => drop(c.modules.insert(key, on)),
                }
            } else if let Some(m) = module_keys(&section) {
                if m.keys.iter().any(|(k, _)| *k == key) {
                    let val = check(&name, unquote(val)).unwrap_or_else(|(e, usual, note)| {
                        c.problem(
                            n,
                            &name,
                            e,
                            format!("Взято обычное значение: {}{note}", if usual.is_empty() { "не задано" } else { usual }),
                        );
                        usual.into()
                    });
                    c.module_sets.entry(section.clone()).or_default().insert(key, val);
                } else {
                    c.problem(n, &name, "такой настройки нет", SKIPPED);
                    c.skipped(n, &section, line);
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
        let given = c.module_sets.get("password").and_then(|l| l.get("password")).is_some_and(|p| !p.is_empty());
        if let Some(n) = c.pass_lost
            && !given
            && !c.modules.contains_key("password")
        {
            c.problem(n, "", "похоже на строку о пароле, но она не на месте или написана с ошибкой", NO_PASSWORD);
        }
        // Сертификат и ключ — пара: без одного второй не годится.
        if (c.has_problem("https.cert") || c.has_problem("https.key"))
            && let Some(s) = c.module_sets.get_mut("https")
        {
            s.remove("cert");
            s.remove("key");
        }
        // Без перевода на HTTPS она не работает, а верной её делала строка с ошибкой.
        if c.has_problem("https.redirect")
            && let Some(s) = c.module_sets.get_mut("https").filter(|s| s.get("redirect").is_none_or(|v| v != "yes"))
        {
            s.remove("http_media");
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

    /// Строка не действует. Если в ней пароль или его включение, скажем в конце отдельно: сервер, который
    /// владелец считает закрытым, может оказаться открыт.
    fn skipped(&mut self, n: usize, section: &str, line: &str) {
        if astray_password(line) || section == "password" && records_password(line) {
            self.pass_lost.get_or_insert(n);
        }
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
        let val_ok = got.unwrap_or_else(|e| {
            let mut instead = format!("Взято обычное значение: {}", if k.def.is_empty() { "не задано" } else { k.def });
            instead += follows(name);
            self.problem(n, name, e, instead);
            usual(i)
        });
        self.set[i] = Some(Line { text: val.into(), val: val_ok, bad });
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

/// Что следует из того, что строка не действует.
fn follows(name: &str) -> &'static str {
    match name {
        "cache.place" | "cache.path" => ". Кэш будет в памяти: размер — из строки size, но не больше 60 % всей памяти",
        "network.listen" => ". Качаем на всех адресах: если здесь был адрес VPN, закачка идёт мимо него",
        "network.proxy" => ". Качаем без прокси, напрямую",
        "network.proxy_mode" => ". Через прокси идут только трекеры, пиры — напрямую",
        "download.path" => ". Скачивание выключено",
        "dlna.allow" => ". Раздачи увидят все, кого пускает сервер",
        _ => "",
    }
}

/// Обычное значение настройки.
pub fn usual(i: usize) -> Val {
    KEYS[i].parse(KEYS[i].def, &Vars::new()).expect("обычные значения разбираются: это проверяет тест")
}
