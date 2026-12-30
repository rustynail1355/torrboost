//! Правка `torrserver.conf` со страницы: проверка, запись, отмена и сброс. Рядом с файлом лежат
//! `.bak` — каким он был до последней правки, `.good` — с каким сервер работал перед перезапуском,
//! `.last` — последний принятый, на случай, если файл окажется пустым, `.bad` — сам пустой файл и
//! `.before` — целый, если новый оборван на середине.

use crate::conf::{Conf, is_rule, unquote};
use crate::keys::{Apply, KEYS, Kind, PACE, find, module_keys, refuses, yes_no};
use crate::modules::{FILE_ONLY, HIDES, shown};
use crate::old::{self, Old};
use crate::secrets::proxy_name;
use crate::text::{Edit, Text, cut_comment, lines_of, one_space};
use crate::url::{HIDDEN, Url, hide_password};
use crate::values::{Values, password_on};
use crate::{Config, NAME, Problem, State, stamp};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

const NEW: &str =
    "# TorrBoost settings. All the lines explained: torrserver.conf.example. Все строки с пояснениями: torrserver.conf.ru.example.\n";

/// Настройки из нескольких строк: на странице это одно поле.
pub(crate) const RULES: &str = "speed.rules";
pub(crate) const VARS: &str = "speed.vars";

/// `preload = 50%` в файле — уже свой выбор: обычное (№99) действует, только пока строки нет.
const PRELOAD: &str = "cache.preload";
/// У этих настроек строка в файле значит больше, чем её число: сброс строку выключает.
const OWN: &[&str] = &[PRELOAD, "cache.next_episode"];

/// Этими настройками можно отрезать себе доступ, поэтому общий сброс их не трогает.
const DANGER: &[&str] = &["server.port", "server.listen", "server.allow", "server.names", "server.read_only"];

/// Что изменится, если сохранить.
#[derive(Debug)]
pub struct Change {
    /// Когда подействует самая неторопливая из настроек.
    pub apply: Apply,
    /// Настройки, которыми можно отрезать себе доступ: спросить подтверждение.
    pub danger: Vec<String>,
    /// Новый порт и адреса, если меняются: проверить до записи, что их можно открыть.
    pub port: Option<u16>,
    pub listen: Option<Vec<String>>,
    /// Новый список, кого пускать; пусто — домашние сети.
    pub allow: Option<Vec<String>>,
    /// Изменились строки модулей.
    pub modules: bool,
    was: String,
    text: String,
    conf: Conf,
    edits: Vec<Edit>,
    secrets: BTreeMap<String, String>,
    /// Поля TorrServer, которые меняются: временная правка приложения для них кончается.
    fields: Vec<&'static str>,
    /// Строки из `OWN`, которые выключаем.
    off: Vec<&'static str>,
}

/// Правка не принята, ничего не изменилось.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Настройка и что в ней не так.
    Bad(BTreeMap<String, String>),
    Other(String),
}

#[derive(Debug)]
pub enum SaveError {
    /// Файл закрыт от записи; строки, которые можно вписать руками.
    Locked(String),
    Other(String),
}

/// Что сбросить к обычным значениям.
#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    One(&'a str),
    Section(&'a str),
    /// Кроме порта, адресов, доступа, прокси, модулей и паролей.
    All,
}

/// Строка, которую вернёт отмена. Пусто — строки нет, действует обычное.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct UndoLine {
    pub key: String,
    pub now: String,
    pub then: String,
}

type Mine = fn(&str) -> bool;

fn block(name: &str) -> Option<(&'static str, Mine)> {
    match name {
        RULES => Some(("speed", is_rule)),
        VARS => Some(("vars", |_| true)),
        _ => None,
    }
}

/// Поле страницы, к которому относится строка файла.
fn page_name(name: &str) -> String {
    match name.split_once('.') {
        Some(("vars", _)) => VARS.into(),
        Some(("speed", k)) if is_rule(k) => RULES.into(),
        _ => name.into(),
    }
}

pub(crate) fn block_text(c: &Conf, name: &str) -> String {
    let mine = c.lines.iter().filter(|(k, _)| page_name(k) == name);
    let line = |(k, v): &(String, String)| format!("{} = {v}", k.split_once('.').map_or(k.as_str(), |(_, k)| k));
    mine.map(line).collect::<Vec<_>>().join("\n")
}

fn parse_block(name: &str, section: &str, text: &str) -> Result<Vec<Edit>, String> {
    let mut out: Vec<Edit> = vec![];
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (key, val) = line.split_once('=').unwrap_or_default();
        let (mut key, val) = (one_space(key), val.trim());
        if key.is_empty() || val.is_empty() || key.starts_with(['#', '[']) {
            return Err("в каждой строке нужна запись вида «имя = значение»".into());
        }
        if name == RULES && !is_rule(&key) {
            key = format!("until {key}");
        }
        if out.iter().any(|e| e.key == key) {
            return Err(format!("«{key}» задано дважды"));
        }
        out.push(Edit { section: section.into(), key, val: val.into() });
    }
    Ok(out)
}

fn one_line(s: &str) -> bool {
    !s.contains(|c: char| c.is_control() && c != '\t')
}

pub(crate) fn apply_of(name: &str, pace: bool) -> Apply {
    if pace && (name == RULES || PACE.contains(&name)) {
        return Apply::Now;
    }
    find(name).map_or(Apply::Engine, |i| KEYS[i].apply)
}

impl State {
    pub(crate) fn pace(&self, new: &Conf) -> bool {
        !self.live.rules.is_empty() && !new.rules.is_empty()
    }

    fn change<'a>(&self, was: String, text: String, names: impl Iterator<Item = &'a str>) -> Change {
        let conf = Conf::parse(&text);
        let mut ch = Change {
            apply: Apply::Now,
            danger: vec![],
            port: None,
            listen: None,
            allow: None,
            modules: false,
            was,
            text,
            conf,
            edits: vec![],
            secrets: BTreeMap::new(),
            fields: vec![],
            off: vec![],
        };
        let pace = self.pace(&ch.conf);
        for name in names {
            if name.split_once('.').is_some_and(|(s, _)| s == "modules" || module_keys(s).is_some()) {
                ch.modules = true;
                continue;
            }
            ch.fields.extend(find(name).and_then(|i| KEYS[i].field_name()));
            ch.apply = ch.apply.max(apply_of(name, pace));
            let val = find(name).map(|i| ch.conf.set[i].as_ref().map_or_else(|| crate::conf::usual(i), |l| l.val.clone()));
            use crate::keys::Val::*;
            match (name, val) {
                ("server.port", Some(Num(v))) => ch.port = Some(v as u16),
                ("server.listen", Some(List(v))) => ch.listen = Some(v),
                ("server.allow", Some(List(v))) => ch.allow = Some(v),
                ("server.read_only", Some(Yes(false))) => continue,
                _ => {}
            }
            if DANGER.contains(&name) && !ch.danger.iter().any(|d| d == name) {
                ch.danger.push(name.into());
            }
        }
        ch.danger.sort();
        ch
    }
}

/// В файл — обычные yes и no, как бы их ни прислали. Непонятное отклонит проверка.
fn plain_yes(val: &str, switch: bool) -> String {
    match yes_no(val) {
        Ok(on) if switch => if on { "yes" } else { "no" }.into(),
        _ => val.into(),
    }
}

impl Config {
    fn read_text(&self) -> Result<String, String> {
        match fs::read(self.path()) {
            Ok(b) if zeros(&b) => Ok(String::new()),
            Ok(b) if b.contains(&0) => Err(format!("{NAME} в UTF-16: сохраните его в UTF-8")),
            Ok(b) => String::from_utf8(b).map_err(|_| format!("{NAME} не в UTF-8: сохраните его в UTF-8, иначе русские буквы пропадут")),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(NEW.into()),
            Err(e) => Err(format!("{NAME} не прочитан: {e}")),
        }
    }

    /// Текст, в который впишем правку. В опустевший не пишем: от всего файла осталась бы одна эта строка.
    fn text_to_edit(&self) -> Result<String, Refused> {
        let text = self.read_text().map_err(Refused::Other)?;
        if self.state().emptied(&text) {
            let why = format!("{NAME} сейчас пуст, хотя настройки в нём были. Верните его содержимое или перезапустите сервер");
            return Err(Refused::Other(why));
        }
        Ok(text)
    }

    /// Проверяет присланные строки и готовит новый текст файла. Пустое значение — обычное. Ошибка
    /// хотя бы в одной — не меняется ничего.
    pub fn prepare(&self, set: &BTreeMap<String, String>) -> Result<Change, Refused> {
        self.prepare_over(set, self.text_to_edit()?)
    }

    /// Настройки и модули одной записью: иначе отмена вернула бы только последнюю из них.
    pub fn prepare_all(
        &self,
        set: &BTreeMap<String, String>,
        modules: &BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<Change, Refused> {
        if modules.is_empty() {
            return self.prepare(set);
        }
        let mut m = self.prepare_modules(modules)?;
        if set.is_empty() {
            return Ok(m);
        }
        let mut ch = self.prepare_over(set, std::mem::take(&mut m.text))?;
        (ch.was, ch.modules) = (m.was, true);
        ch.edits.extend(m.edits);
        ch.secrets.extend(m.secrets);
        Ok(ch)
    }

    fn prepare_over(&self, set: &BTreeMap<String, String>, was: String) -> Result<Change, Refused> {
        let s = self.state();
        let before = Conf::parse(&was);
        let (mut bad, mut text) = (BTreeMap::new(), Text::new(&was));
        let (mut edits, mut secrets, mut off) = (vec![], BTreeMap::new(), vec![]);
        let names: Vec<&str> = [VARS, RULES].into_iter().chain(KEYS.iter().map(|k| k.name)).collect();
        for name in set.keys().filter(|n| !names.contains(&n.as_str())) {
            bad.insert(name.clone(), "такой настройки нет".to_string());
        }
        // Порядок страницы, а не случайный.
        for (name, val) in names.iter().filter_map(|n| set.get(*n).map(|v| (*n, v))) {
            if let Some((section, mine)) = block(name) {
                match parse_block(name, section, val) {
                    Ok(lines) => {
                        text.set_block(section, mine, &lines);
                        edits.extend(lines);
                    }
                    Err(e) => drop(bad.insert(name.into(), e)),
                }
                continue;
            }
            match self.one(&s, &before, name, val.trim(), &mut secrets) {
                Ok(_) if val.trim().is_empty() && OWN.contains(&name) => {
                    text.unset(name);
                    off.extend(OWN.iter().filter(|n| **n == name));
                }
                Ok(val) => {
                    let e = Edit::new(name, &val);
                    text.set(&e);
                    edits.push(e);
                }
                Err(e) => drop(bad.insert(name.into(), e)),
            }
        }
        let mut ch = s.change(was, text.to_string(), set.keys().map(String::as_str));
        let known = |p: &Problem| before.problems.iter().any(|o| (&o.name, &o.what) == (&p.name, &p.what));
        for p in &ch.conf.problems {
            let name = page_name(&p.name);
            // Совет «задайте выше» — для файла, а не для страницы.
            let what = p.what.split(": задайте её").next().unwrap_or_default();
            if set.contains_key(&name) {
                let mark = if matches!(name.as_str(), "server.allow" | "server.listen") { "Ошибка: " } else { "" };
                bad.entry(name).or_insert(format!("{mark}{what}"));
            } else if !known(p) {
                // Например, убрали переменную, а она нужна другой строке.
                let blame = if set.contains_key(VARS) { VARS } else { RULES };
                let key = p.name.split_once('.').map_or("", |(_, k)| k);
                bad.entry(blame.into()).or_insert(format!("ошибка в строке {key}: {what}"));
            }
        }
        for e in &edits {
            let name = format!("{}.{}", e.section, e.key);
            match ch.conf.lines.iter().find(|(k, _)| *k == name) {
                Some((_, v)) if *v == e.val => {}
                Some(_) => {
                    bad.entry(page_name(&name)).or_insert("знак # после пробела начинает комментарий, так записать нельзя".into());
                }
                None => {
                    let why = format!("строка не встала на место, поправьте ошибки в {NAME}");
                    bad.entry(page_name(&name)).or_insert(why);
                }
            }
        }
        let clean = crate::values::merge(&s.base, &Conf::default(), &old::Old::new(), None);
        let disk = ch.conf.line("cache.place").map_or(old::yes(&clean, "UseDisk"), |l| l.val == crate::keys::Val::Text("disk".into()));
        let no_path = match ch.conf.line("cache.path") {
            Some(l) => l.text.is_empty(),
            None => old::text(&clean, "TorrentsSavePath").is_empty(),
        };
        if disk && no_path && (set.contains_key("cache.place") || set.contains_key("cache.path")) {
            bad.entry("cache.path".into()).or_insert("для кэша на диске укажите папку".into());
        }
        if !bad.is_empty() {
            return Err(Refused::Bad(bad));
        }
        (ch.edits, ch.secrets, ch.off) = (edits, secrets, off);
        Ok(ch)
    }

    /// Проверяет одно значение со страницы и возвращает то, что писать в файл.
    fn one(&self, s: &State, before: &Conf, name: &str, val: &str, secrets: &mut BTreeMap<String, String>) -> Result<String, String> {
        let i = find(name).ok_or("такой настройки нет")?;
        if self.flags[i].is_some() {
            return Err("задано ключом запуска".into());
        }
        if !one_line(val) {
            return Err("значение должно быть в одну строку".into());
        }
        if val.is_empty() {
            return Ok(KEYS[i].def.into());
        }
        // Иначе любой в домашней сети смог бы писать поверх чужих файлов.
        if matches!(name, "log.file" | "log.requests") && !self.log_inside(val) {
            return Err(format!("со страницы можно указать только файл .log в папке настроек {}", self.dir.display()));
        }
        if name == "network.proxy"
            && let Some(u) = Url::new(val).filter(Url::bare)
        {
            // Пароль, который странице не показали, она возвращает звёздочками.
            let was = before.line(name).map_or(String::new(), |l| s.secrets.join_proxy(&l.text));
            let known = Url::new(&was).filter(|k| k.place() == u.place()).and_then(|k| k.pass);
            let pass = match u.pass {
                Some(HIDDEN) => Some(known.ok_or("впишите пароль прокси заново")?),
                p => p,
            };
            secrets.insert(proxy_name(&u), pass.unwrap_or_default().into());
            return Ok(u.with_password(None));
        }
        Ok(plain_yes(val, matches!(KEYS[i].kind, Kind::Yes)))
    }

    fn log_inside(&self, name: &str) -> bool {
        let path = Path::new(name);
        let log = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("log"));
        let dir = |p: &Path| std::path::absolute(p).ok();
        let plain = !path.components().any(|c| c == std::path::Component::ParentDir);
        log && plain && path.is_absolute() && path.parent().and_then(dir) == dir(&self.dir)
    }

    /// Возврат к обычным значениям. Меняет только то, что сейчас не обычное.
    pub fn prepare_reset(&self, scope: Scope) -> Result<Change, Refused> {
        let mut set = BTreeMap::new();
        for it in self.items() {
            let section = if it.key == VARS { "vars" } else { it.key.split('.').next().unwrap_or_default() };
            let mine = match scope {
                Scope::One(k) => it.key == k,
                Scope::Section(n) => section == n,
                // Свои переменные нужны и строкам, которых сброс не трогает.
                Scope::All => {
                    it.key != VARS
                        && !DANGER.contains(&it.key.as_str())
                        && !["network.proxy", "network.proxy_mode", "network.listen"].contains(&it.key.as_str())
                }
            };
            let own = it.value != it.default || OWN.contains(&it.key.as_str()) && it.source != "default";
            if mine && it.edit && (own || self.state().disk.has_problem(&it.key)) {
                set.insert(it.key, String::new());
            }
        }
        if set.is_empty() {
            return Err(Refused::Other("здесь и так обычные значения".into()));
        }
        self.prepare(&set)
    }

    /// Что вернёт отмена последней правки.
    pub fn undo_lines(&self) -> Vec<UndoLine> {
        self.undo().map_or(vec![], |(_, l)| l)
    }

    fn undo(&self) -> Option<(String, Vec<UndoLine>)> {
        let mut bak = fs::read_to_string(with_end(&self.path(), ".bak")).ok()?;
        let (now, mut then) = (Conf::parse(&fs::read_to_string(self.path()).ok()?), Conf::parse(&bak));
        let get = |c: &Conf, k: &str| c.lines.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        // Сам пароль лежит в secrets.json, и отмена его не стирает: без явного отказа он остался бы включён.
        let plain = !then.modules.contains_key("password") && get(&then, "password.password").is_none_or(|v| unquote(&v).is_empty());
        if plain && get(&now, "modules.password").is_some_and(|v| !refuses(&v)) {
            let mut t = Text::new(&bak);
            t.set(&Edit::new("modules.password", "no"));
            bak = t.to_string();
            then = Conf::parse(&bak);
        }
        let mut out = vec![];
        let on = |c: &Conf| password_on(c, &self.state().secrets);
        let (a, b) = (on(&now), on(&then));
        if a != b && get(&now, "modules.password") == get(&then, "modules.password") {
            // Пароль включала не строка в [modules], а сам записанный пароль: сказать об этом прямо.
            let word = |on| if on { "yes" } else { "no" }.to_string();
            out.push(UndoLine { key: "modules.password".into(), now: word(a), then: word(b) });
        }
        let gone = then.lines.iter().filter(|(k, _)| get(&now, k).is_none());
        for (k, _) in now.lines.iter().chain(gone) {
            let (a, b) = (get(&now, k), get(&then, k));
            // Имя с двоеточием — ошибка в строке, и в нём может быть кусок пароля.
            if a == b || k.contains(':') {
                continue;
            }
            let show = |v: Option<String>| match k.split_once('.') {
                // Там бывают пароли и ключи. Кого пускать — не тайна, и отменять это вслепую нельзя.
                Some((s, _)) if s != "modules" && module_keys(s).is_some() && k != "dlna.allow" => String::new(),
                _ if k == "network.proxy" => hide_password(&v.unwrap_or_default()),
                _ => v.unwrap_or_default(),
            };
            out.push(UndoLine { key: k.clone(), now: show(a), then: show(b) });
        }
        Some((bak, out))
    }

    /// Готовит возврат файла, каким он был до последней правки.
    pub fn prepare_undo(&self) -> Result<Change, Refused> {
        let was = self.read_text().map_err(Refused::Other)?;
        let (text, lines) = self.undo().filter(|(_, l)| !l.is_empty()).ok_or(Refused::Other("отменять нечего".into()))?;
        let names: Vec<String> = lines.iter().map(|l| page_name(&l.key)).collect();
        Ok(self.state().change(was, text, names.iter().map(String::as_str)))
    }

    /// Включает, выключает и настраивает модули: раздел (`modules` или имя модуля), строка, значение.
    /// Пароли и ключи уходят в `secrets.json`.
    pub fn prepare_modules(&self, set: &BTreeMap<String, BTreeMap<String, String>>) -> Result<Change, Refused> {
        let was = self.text_to_edit()?;
        let before = Conf::parse(&was);
        let (mut text, mut bad) = (Text::new(&was), BTreeMap::new());
        let (mut edits, mut secrets) = (vec![], BTreeMap::new());
        let mut set = set.clone();
        // Пароль со страницы уходит в secrets.json. Без строки в этом файле потеря того открыла бы сервер.
        let told = |l: Option<&BTreeMap<String, String>>| l.is_some_and(|l| l.contains_key("password"));
        if set.get("password").and_then(|l| l.get("password")).is_some_and(|p| !p.trim().is_empty())
            && !told(set.get("modules"))
            && !told(self.mod_flags.get("modules"))
            && !before.modules.contains_key("password")
        {
            set.entry("modules".into()).or_default().insert("password".into(), "yes".into());
        }
        for (section, key, val) in set.iter().flat_map(|(s, l)| l.iter().map(move |(k, v)| (s, k, v.trim()))) {
            let name = format!("{section}.{key}");
            let secret = module_keys(section).and_then(|m| m.keys.iter().find(|(k, _)| k == key)).map(|(_, secret)| *secret);
            let known = if section == "modules" { module_keys(key).is_some() } else { secret.is_some() };
            if !known || !one_line(val) {
                let why = if known {
                    "значение должно быть в одну строку"
                } else {
                    "такой настройки нет"
                };
                bad.insert(name, why.to_string());
                continue;
            }
            if self.mod_flags.get(section).is_some_and(|l| l.contains_key(key)) {
                bad.insert(name, "задано ключом запуска".into());
                continue;
            }
            // Иначе любой в домашней сети прочёл бы через `/files` весь диск. Убрать папку можно и отсюда.
            if (section.as_str(), key.as_str()) == ("msx", "folder")
                && !val.is_empty()
                && self.state().now.module_set(section).get(key).is_none_or(|v| v != val)
            {
                bad.insert(name, "папка задаётся только в файле torrserver.conf".into());
                continue;
            }
            if name == "password.user" && val.contains(':') {
                bad.insert(name, "в имени не должно быть двоеточия".into()); // браузер отделяет им пароль: войти не вышло бы
                continue;
            }
            // Пароль включён без строки в [modules], потому что записан: стереть его — молча открыть сервер.
            if name == "password.password" && val.is_empty() && !set.get("modules").is_some_and(|m| m.contains_key("password")) {
                let s = self.state();
                if s.now.module("password") && !before.modules.contains_key("password") {
                    bad.insert(name, "пароль включён, сначала выключите его".into());
                    continue;
                }
            }
            let mut val = plain_yes(val, section == "modules" && (key != "password" || refuses(val) || yes_no(val) == Ok(true)));
            if FILE_ONLY.contains(&(section.as_str(), key.as_str())) {
                if self.state().now.module_set(section).remove(key).unwrap_or_default() != val {
                    bad.insert(name, format!("это можно задать только в файле {NAME}"));
                }
                continue;
            }
            // Спрятанную часть адреса страница возвращает звёздочками.
            if (section.as_str(), key.as_str()) == HIDES && val.contains(HIDDEN) {
                let old = self.state().now.module_set(section).remove(key).unwrap_or_default();
                if val != shown(section, key, old.clone()) {
                    bad.insert(name, format!("впишите заново то, что скрыто за {HIDDEN}"));
                    continue;
                }
                val = old;
            }
            if secret == Some(true) {
                secrets.insert(name.clone(), std::mem::take(&mut val));
                if !before.lines.iter().any(|(k, v)| *k == name && !v.is_empty()) {
                    continue; // в файле его и не было
                }
            }
            if val.contains(['#', '"']) {
                val = format!("\"{val}\"");
            }
            let e = Edit { section: section.clone(), key: key.clone(), val };
            text.set(&e);
            edits.push(e);
        }
        let mut ch = self.state().change(was, text.to_string(), [].into_iter());
        for e in &edits {
            let name = format!("{}.{}", e.section, e.key);
            let written = ch.conf.lines.iter().any(|(k, v)| *k == name && *v == e.val && cut_comment(v) == v);
            let why = ch.conf.problems.iter().find(|p| p.name == name).map(|p| format!("Ошибка: {}", p.what));
            if let Some(why) = why.or_else(|| (!written).then(|| "такое значение в файл не записать".into())) {
                bad.insert(name, why);
            }
        }
        if !bad.is_empty() {
            return Err(Refused::Bad(bad));
        }
        (ch.edits, ch.secrets, ch.modules) = (edits, secrets, true);
        Ok(ch)
    }

    /// Есть ли пароль в самом файле, пусть правку руками ещё не подхватили или не приняли из-за ошибки.
    pub fn password_in_file(&self) -> bool {
        let Ok(text) = self.read_text() else { return true };
        let c = Conf::parse(&text);
        let line = c.module_sets.get("password").and_then(|l| l.get("password"));
        c.modules.get("password") == Some(&true) || line.is_some_and(|p| !p.is_empty())
    }

    /// Что будет действовать, когда эту правку запишут и сервер перезапустится.
    pub fn after(&self, ch: &Change) -> Values {
        let s = self.state();
        Values::new(&self.dir, &s.base, &ch.conf, &s.temp, &self.flags, &s.secrets.with(&ch.secrets), self.ram).with_flags(&self.mod_flags)
    }

    /// Записывает файл и включает его. Качалке новые настройки передаёт вызвавший, если
    /// `apply` не `Now`.
    pub fn commit(&self, ch: Change) -> Result<(), SaveError> {
        let mut s = self.state();
        if s.now.yes("server.read_only") {
            return Err(SaveError::Other("сервер запущен только для чтения".into()));
        }
        if self.read_text().map_err(SaveError::Other)? != ch.was {
            return Err(SaveError::Other("файл только что изменился, обновите страницу и повторите".into()));
        }
        // Пароль раньше файла: наоборот сбой оставил бы адрес без пароля.
        let before = ch.secrets.keys().map(|k| (k.clone(), s.secrets.get(k).unwrap_or_default().to_string())).collect();
        s.secrets.set(&ch.secrets).map_err(|e| SaveError::Other(format!("пароль не записан: {e}")))?;
        let base = s.base.clone();
        // Число, которое прислало приложение, тоже забыть.
        if ch.off.contains(&PRELOAD) && old::num(&base, "PreloadCache") != 50 {
            let mut new = base.clone();
            new.insert("PreloadCache".into(), 50.into());
            if let Err(e) = self.keep_old(&mut s, new) {
                let _ = s.secrets.set(&before);
                return Err(SaveError::Other(e));
            }
        }
        if ch.text != ch.was
            && let Err(e) = write_conf(&self.path(), &ch.text)
        {
            let r = if closed(&e) { self.old_way(&mut s, &ch) } else { Err(SaveError::Other(format!("{NAME} не записан: {e}"))) };
            if r.is_err() {
                let _ = s.secrets.set(&before); // правка не принята целиком, и пароль тоже
                if s.base != base {
                    let _ = self.keep_old(&mut s, base);
                }
            }
            return r;
        }
        s.temp.retain(|k, _| !ch.fields.contains(&k.as_str()));
        s.stamp = stamp(&self.path());
        let mut live = ch.conf.clone();
        for i in (0..KEYS.len()).filter(|&i| KEYS[i].apply == Apply::Restart) {
            live.set[i] = s.live.set[i].clone();
        }
        (s.disk, s.live, s.cut) = (ch.conf, live, None);
        self.refresh(&mut s);
        self.save_last(&mut s, &ch.text);
        Ok(())
    }

    /// Файл закрыт. Если все строки есть и у TorrServer, сохраняем их в `settings.json`.
    fn old_way(&self, s: &mut State, ch: &Change) -> Result<(), SaveError> {
        let here = ch.off.iter().filter(|n| s.disk.line(n).is_some()).filter_map(|n| find(n));
        let off: Vec<_> = here.map(|i| Edit::new(&KEYS[i].name.replacen('.', ".#", 1), KEYS[i].def)).collect();
        if !off.is_empty() {
            // Выключить строку можно только в самом файле.
            return Err(SaveError::Locked(lines_of(&[&ch.edits[..], &off].concat())));
        }
        let mut base = s.base.clone();
        for e in &ch.edits {
            let i = find(&format!("{}.{}", e.section, e.key));
            let fits = i.filter(|&i| {
                s.disk.set[i].is_none() && KEYS[i].field_name().is_some() && !(KEYS[i].name == "trackers.list" && e.val == "no")
            });
            // Размер в целых процентах не сохранить: 200 MB от 45 GB стали бы 460 MB.
            let line = i.and_then(|i| ch.conf.set[i].as_ref()).filter(|l| !matches!(l.val, crate::keys::Val::Size(_)));
            let (Some(i), Some(line)) = (fits, line) else { return Err(SaveError::Locked(lines_of(&ch.edits))) };
            KEYS[i].write_old(&line.val, &mut base);
        }
        if ch.edits.is_empty() {
            return Err(SaveError::Locked(String::new()));
        }
        self.keep_old(s, base).map_err(SaveError::Other)?;
        self.refresh(s);
        Ok(())
    }

    /// Перед перезапуском: оставить настройки, с которыми сервер работал. Порт, кэш и прочее — какими
    /// были при запуске, а модули и пароли — какие сейчас: они действуют сразу, и включённый пароль
    /// неудачный перезапуск снимать не должен.
    pub fn keep_good(&self) -> io::Result<()> {
        let s = self.state();
        let boot = s.boot.as_deref().unwrap_or(NEW);
        let (mut text, was) = (Text::new(boot), Conf::parse(boot));
        let get = |c: &Conf, k: &str| c.lines.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        for (name, _) in was.lines.iter().chain(&s.live.lines) {
            let Some((section, key)) = name.split_once('.').filter(|(s, _)| *s == "modules" || module_keys(s).is_some()) else { continue };
            let now = get(&s.live, name);
            if get(&was, name) != now {
                let usual = || if section == "modules" { plain_default(key) } else { String::new() };
                text.set(&Edit { section: section.into(), key: key.into(), val: now.unwrap_or_else(usual) });
            }
        }
        // Пароль действует и без своей строки в [modules]: возврат его не снимает.
        if password_on(&s.live, &s.secrets) && Conf::parse(&text.to_string()).modules.get("password") != Some(&true) {
            text.set(&Edit::new("modules.password", "yes"));
        }
        // Защиту, которую вписали в файл руками перед самым перезапуском, возврат тоже не снимает.
        let hand = Conf::parse(&self.read_text().unwrap_or_default());
        if password_on(&hand, &s.secrets) {
            text.set(&Edit::new("modules.password", "yes"));
            for (name, val) in hand.lines.iter().filter(|(n, _)| n.starts_with("password.")) {
                text.set(&Edit::new(name, val));
            }
        }
        if let Some(l) = hand.line("server.allow").filter(|l| !l.bad && l.text != "home") {
            text.set(&Edit::new("server.allow", &l.text));
        }
        // С чем сервер работал бы, не известно; пустой файл на месте прежнего открыл бы его.
        let text = if s.lost { fs::read(self.path())? } else { text.to_string().into_bytes() };
        let mut old: Old = serde_json::from_slice(&s.old_boot).unwrap_or_default();
        let base = old.remove("BitTorr");
        let old = if old == s.others {
            s.old_boot.clone()
        } else {
            let mut all = s.others.clone();
            all.extend(base.map(|b| ("BitTorr".to_string(), b)));
            serde_json::to_vec_pretty(&all)?
        };
        let secrets = if s.secrets.changed() { s.secrets.bytes()? } else { s.secrets.boot.clone() };
        for (name, was) in [(NAME, &text), (OLD, &old), (SECRETS, &secrets)] {
            let good = with_end(&self.dir.join(name), ".good");
            if name == OLD && s.old_closed {
                let _ = ts_sys::remove(&good); // что было в непрочитанном файле, не известно: возвращать нечего
                continue;
            }
            if name == SECRETS { ts_sys::save_secret(&good, was)? } else { ts_sys::save(&good, was)? }
        }
        Ok(())
    }
}

impl Config {
    /// Файл при запуске оказался пустым: пишет вместо него последние рабочие настройки, с ними сервер
    /// уже и запущен, а если копии нет — образец, как при установке. `None` — файл не пуст, его нет
    /// или менять настройки нельзя; иначе — строка для журнала.
    pub fn refill(&self, sample: &str) -> Option<String> {
        if self.read_only() {
            return None;
        }
        let (mut s, path) = (self.state(), self.path());
        // Пуст и при запуске, и сейчас: настройки, которые мы уже прочли, не затираем.
        let empty = std::mem::take(&mut s.empty);
        let last = s.boot.clone().filter(|b| !blank(b));
        let text = last.as_deref().unwrap_or(sample);
        let was = fs::read(&path).ok().filter(|b| empty && blank(&String::from_utf8_lossy(b)))?;
        let real = fs::canonicalize(&path).ok().filter(|p| p.is_file())?; // не ссылка на /dev/null
        let mut kept = false;
        // Закрытый от записи не подменяем. И не через `write_file`: он положил бы пустой файл в `.bak`,
        // а там могут быть прежние настройки.
        let r = OpenOptions::new().write(true).open(&real).and_then(|_| {
            kept = ts_sys::save(&with_end(&path, ".bad"), &was).is_ok();
            put(&real, text.as_bytes(), Some(&was))
        });
        if let Err(e) = r {
            let what = if last.is_some() { "последние рабочие" } else { "обычные" };
            return Some(format!("ОШИБКА: {NAME} пуст, замена ему не записана ({e}); действуют {what} настройки"));
        }
        let bad = if kept { format!("; прежний — в {NAME}.bad") } else { String::new() };
        if last.is_some() {
            s.stamp = stamp(&path);
            return Some(format!("ОШИБКА: {NAME} был пуст, в него возвращены последние рабочие настройки{bad}"));
        }
        (s.boot, s.disk, s.stamp) = (Some(sample.into()), Conf::parse(sample), stamp(&path));
        let mut note = format!("ОШИБКА: {NAME} был пуст, вместо него записан образец с обычными настройками, как при установке{bad}");
        if fs::read_to_string(with_end(&path, ".bak")).is_ok_and(|b| !Conf::parse(&b).lines.is_empty()) {
            note += &format!(". Настройки до последней правки со страницы — в {NAME}.bak");
        }
        note += ". Если в нём были свои порт, прокси или список, кого пускать, впишите их заново";
        if !s.now.module("password") {
            note += ". Пароль сейчас не спрашивается: если он был, задайте его заново";
        }
        Some(note)
    }

    /// Сервер запустился: этот файл рабочий. Файла нет — нет и копии: без него запустились нарочно.
    pub fn keep_last(&self) {
        let mut s = self.state();
        match s.boot.clone() {
            _ if s.last_new => {} // пока запускались, файл уже поправили
            Some(text) => {
                if let Some(note) = self.take_last(&mut s, &text) {
                    ts_sys::log!("{note}");
                }
            }
            None if !s.lost && !s.now.yes("server.read_only") => drop(ts_sys::remove(&with_end(&self.path(), LAST))),
            None => {}
        }
    }

    /// `save_last` для файла, который правили не мы. Если он — начало прежнего, его могло оборвать внезапное
    /// выключение, а мог укоротить и человек. Поэтому сами ничего не возвращаем: прежний, целый, откладываем
    /// в `.before` и говорим об этом.
    pub(crate) fn take_last(&self, s: &mut State, text: &str) -> Option<String> {
        s.cut = None;
        // И с `.before`: после следующего запуска оборванный файл уже лежит и в `.last`, а сказать надо снова.
        let path = with_end(&self.path(), BEFORE);
        let before = copy(&path).filter(|w| is_cut(text, w));
        let old = copy(&with_end(&self.path(), LAST)).filter(|w| is_cut(text, w));
        // Второй обрыв подряд: в `.before` уже лежит более полный.
        let kept = before.as_ref().is_some_and(|b| old.as_ref().is_none_or(|o| b.starts_with(o.trim_end_matches('\u{fffd}'))));
        let whole = if kept { before } else { old };
        let Some(whole) = whole else {
            self.save_last(s, text);
            return None;
        };
        let mut note = format!("ОШИБКА: {NAME} обрывается там, где раньше были ещё настройки, действует то, что осталось");
        let flag = self.mod_flags.get("modules").is_some_and(|m| m.contains_key("password"));
        // Смотрим на сам файл: принятый на ходу действует для модулей только после перезапуска.
        if !flag && password_on(&Conf::parse(&whole), &s.secrets) && !password_on(&s.disk, &s.secrets) {
            note += ". Пароль был в пропавшей части: если её не вернуть, сервер не будет его спрашивать";
        }
        // Без этих строк сервер выходит в сеть иначе или пускает других.
        let has = |c: &Conf, k: &str| c.lines.iter().any(|(n, _)| n == k);
        let (was, now) = (Conf::parse(&whole), Conf::parse(text));
        let gone: Vec<_> =
            ["network.listen", "network.proxy", "server.allow"].into_iter().filter(|k| has(&was, k) && !has(&now, k)).collect();
        if !gone.is_empty() {
            note += &format!(". Пропали и важные строки: {}", gone.join(", "));
        }
        let read_only = s.now.yes("server.read_only");
        let saved = if kept || read_only { Ok(()) } else { ts_sys::save(&path, whole.as_bytes()) };
        match saved {
            Ok(()) => {
                let place = if kept || !read_only { BEFORE } else { LAST };
                note += &format!(". Если вы его не сокращали, целый — рядом, в {NAME}{place}; если сокращали, удалите его");
                self.save_last(s, text);
            }
            Err(e) => note += &format!(". Если вы его не сокращали, целый — рядом, в {NAME}{LAST}; отложить его не вышло: {e}"),
        }
        s.cut = Some(note.clone());
        Some(note)
    }

    /// Не записалась — убираем и прежнюю: она вернула бы старый пароль или список, кого пускать.
    pub(crate) fn save_last(&self, s: &mut State, text: &str) {
        s.last_new = true;
        let path = with_end(&self.path(), LAST);
        if blank(text) || s.now.yes("server.read_only") || fs::read(&path).ok().as_deref() == Some(text.as_bytes()) {
            return;
        }
        if let Err(e) = ts_sys::save(&path, text.as_bytes()) {
            let left =
                if ts_sys::remove(&path).is_err() { ", а прежняя не удалена и уже устарела" } else { "" };
            ts_sys::log!("ОШИБКА: копия {NAME} на случай, если он окажется пустым, не записана: {e}{left}");
        }
    }
}

pub(crate) const LAST: &str = ".last";
const BEFORE: &str = ".before";

/// `text` — начало файла `whole`, а настроек в нём меньше или последняя не дописана.
fn is_cut(text: &str, whole: &str) -> bool {
    // Обрыв посреди русской буквы при чтении превращается в этот знак.
    let [start, whole] = [text, whole].map(|t| t.trim_end_matches('\u{fffd}'));
    !blank(start) && start.len() < whole.len() && whole.starts_with(start) && Conf::parse(start).lines != Conf::parse(whole).lines
}

/// Последние рабочие настройки, если есть.
pub(crate) fn last(dir: &Path) -> Option<String> {
    copy(&with_end(&dir.join(NAME), LAST))
}

fn copy(path: &Path) -> Option<String> {
    let bytes = fs::read(path).and_then(crate::fit).ok()?;
    String::from_utf8(bytes).ok().filter(|t| !blank(t))
}

/// В файле нет ничего, кроме пробелов, пустых строк и нулей: их оставляет внезапное выключение.
pub(crate) fn blank(text: &str) -> bool {
    text.trim_start_matches('\u{feff}').chars().all(|c| c.is_whitespace() || c == '\0')
}

/// Нули есть, а кроме них и пробелов — ничего. В UTF-16 нули тоже есть, но между буквами.
pub(crate) fn zeros(b: &[u8]) -> bool {
    b.contains(&0) && b.iter().all(|c| *c == 0 || c.is_ascii_whitespace())
}

fn plain_default(id: &str) -> String {
    if module_keys(id).is_some_and(|m| m.default) { "yes" } else { "no" }.into()
}

const OLD: &str = "settings.json";
const SECRETS: &str = "secrets.json";

/// Сервер запустился: запасные файлы не нужны.
pub fn forget_good(dir: &Path) {
    for name in [NAME, OLD, SECRETS] {
        let _ = ts_sys::remove(&with_end(&dir.join(name), ".good"));
    }
}

/// С новыми настройками сервер не запустился: возвращает прежние, новые остаются в `.bak`.
/// `false` — возвращать нечего.
pub fn restore_good(dir: &Path) -> io::Result<bool> {
    let mut changed = false;
    for name in [NAME, OLD, SECRETS] {
        let path = dir.join(name);
        let good = match fs::read(with_end(&path, ".good")) {
            Ok(b) => b,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        // Файла не было и нет — это тоже «прежний».
        let same = match fs::read(&path) {
            Ok(b) => b == good,
            Err(_) => good == b"{}" || good == NEW.as_bytes(),
        };
        if !same {
            write_file(&path, &good)?;
            if name == SECRETS {
                // В Windows новый файл видят все, кому видна папка.
                [path.clone(), with_end(&path, ".bak")].iter().filter(|p| p.exists()).for_each(|p| drop(ts_sys::only_owner(p)));
            }
            changed = true;
        }
    }
    forget_good(dir);
    Ok(changed)
}

/// `--reset-settings`: образец, как при установке, без запуска сервера, для случая, когда страница не
/// открывается. Прежние файлы остаются с окончанием `.bak`. Раздачи и отметки не трогает.
pub fn reset_files(dir: &Path, sample: &str) -> io::Result<()> {
    if ![NAME, OLD, SECRETS].iter().any(|n| dir.join(n).exists()) {
        return Err(io::Error::new(ErrorKind::NotFound, "здесь нет файлов настроек, укажите папку ключом --path"));
    }
    let path = dir.join(NAME);
    let last = with_end(&path, LAST);
    let old = match fs::read(&path) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let spent = old.as_deref().is_none_or(|b| blank(&String::from_utf8_lossy(b)));
    if spent {
        // Прежние настройки могли уцелеть в `.bak` или в копии: пустым их не затираем.
        if let Some(b) = &old {
            let real = fs::canonicalize(&path).unwrap_or(path.clone());
            OpenOptions::new().write(true).open(&real)?;
            put(&real, sample.as_bytes(), Some(b))?;
        }
        match fs::rename(&last, with_end(&path, ".bak")) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    } else {
        write_conf(&path, sample)?;
        ts_sys::remove(&last)?; // копия вернула бы то, что сейчас сбросили
    }
    for name in [OLD, SECRETS] {
        match fs::rename(dir.join(name), dir.join(format!("{name}.bak"))) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(end);
    p.into()
}

fn closed(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem)
}

/// Записывает файл целиком или не трогает его. Прежний остаётся рядом как `.bak`.
fn write_conf(path: &Path, text: &str) -> io::Result<()> {
    write_file(path, text.as_bytes())
}

fn write_file(path: &Path, text: &[u8]) -> io::Result<()> {
    let real = fs::canonicalize(path).unwrap_or(path.into()); // файл может быть ссылкой
    let old = match fs::read(&real) {
        Ok(b) => Some(b),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if old.is_some() {
        // Закрыт от записи — подменять его через папку нельзя.
        OpenOptions::new().write(true).open(&real)?;
    }
    let bak = old.as_deref().unwrap_or(NEW.as_bytes());
    if bak != text {
        ts_sys::save(&with_end(path, ".bak"), bak).or_else(|e| if closed(&e) { Ok(()) } else { Err(e) })?;
    }
    put(&real, text, old.as_deref())
}

/// `old` — что в файле сейчас, `None` — файла нет.
fn put(real: &Path, text: &[u8], old: Option<&[u8]>) -> io::Result<()> {
    let r = ts_sys::save(real, text);
    let (Err(e), Some(old)) = (&r, old) else { return r };
    // Файл подключён в контейнер отдельно или папка закрыта: подменить его нельзя, пишем внутрь.
    if !closed(e) && !matches!(e.kind(), ErrorKind::ResourceBusy | ErrorKind::CrossesDevices) {
        return r;
    }
    overwrite(real, text).inspect_err(|_| {
        let _ = overwrite(real, old);
    })
}

fn overwrite(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).open(path)?;
    f.write_all(data)?;
    f.set_len(data.len() as u64)?;
    f.sync_all()
}
