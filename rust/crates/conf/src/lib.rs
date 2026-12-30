//! Настройки сервера: `torrserver.conf`, поверх него ключи запуска, под ним `settings.json`,
//! который меняют приложения. Файл они не меняют: строка из него меняется только до перезапуска.
//!
//! [`Config`] держит всё вместе, [`Values`] — снимок того, что действует сейчас.

mod conf;
mod expr;
mod keys;
mod lines;
mod modules;
mod old;
mod others;
mod protect;
mod save;
mod secrets;
mod text;
mod url;
mod values;
mod web;

#[cfg(test)]
mod manual;
#[cfg(test)]
mod tests;

pub use conf::{Conf, Problem};
pub use keys::{Apply, yes_no};
pub use lines::site;
pub use modules::{ModuleItem, ModuleSet};
pub use protect::Working;
pub use save::{Change, Refused, SaveError, Scope, UndoLine, forget_good, reset_files, restore_good};
pub use values::Values;
pub use web::Item;

use keys::{KEYS, PACE, Val, find};
use old::Old;
use secrets::Secrets;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

pub const NAME: &str = "torrserver.conf";

pub struct Config {
    dir: PathBuf,
    /// Ключи запуска, по номерам `KEYS`: главнее файла.
    flags: Vec<Option<Val>>,
    /// Ключи запуска для модулей: раздел (`modules` или имя модуля), строка, значение.
    mod_flags: BTreeMap<String, BTreeMap<String, String>>,
    ram: Option<u64>,
    state: Mutex<State>,
}

struct State {
    /// `settings.json`, раздел `BitTorr`.
    base: Old,
    /// Остальные его разделы: чужие, но терять их нельзя.
    others: Old,
    /// Файл есть, но не прочитан: писать нельзя, пропало бы всё, что в нём.
    old_closed: bool,
    /// Каким он был при запуске.
    old_boot: Vec<u8>,
    /// Что приложения изменили на время поверх файла.
    temp: Old,
    /// Файл, каким мы его прочитали или записали.
    disk: Conf,
    /// Его действующая часть: строки, ждущие перезапуска, здесь прежние.
    live: Conf,
    stamp: Stamp,
    /// Текст, с которым сервер запустился.
    boot: Option<String>,
    /// Файл при запуске был пуст: `boot` — из копии `.last`, а нет её — тоже пуст.
    empty: bool,
    /// Копия `.last` уже новее того, с чем сервер запустился.
    last_new: bool,
    /// Файл был, но не прочитан.
    lost: bool,
    /// Файл обрывается на середине прежнего: что об этом сказать на странице.
    cut: Option<String>,
    secrets: Secrets,
    now: Arc<Values>,
}

type Stamp = Option<(SystemTime, u64)>;

fn stamp(path: &Path) -> Stamp {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// Есть ли у модулей такая строка: `modules.dlna`, `fuse.path`.
fn known(section: &str, key: &str) -> bool {
    section == "modules" && keys::module_keys(key).is_some()
        || keys::module_keys(section).is_some_and(|m| m.keys.iter().any(|(k, _)| *k == key))
}

impl State {
    /// Строки в файле были, а теперь он пуст: его, скорее всего, как раз переписывают.
    fn emptied(&self, text: &str) -> bool {
        save::blank(text) && !self.disk.lines.is_empty()
    }
}

impl Config {
    /// Читает настройки. `flags` — ключи запуска: имя строки файла и значение; ошибка в них
    /// останавливает запуск. Ошибки в файлах — нет: они во втором значении, для журнала.
    pub fn open(dir: &Path, flags: &[(&str, String)]) -> Result<(Config, Vec<String>), String> {
        Config::open_with(dir, flags, ts_sys::memory())
    }

    fn open_with(dir: &Path, flags: &[(&str, String)], ram: Option<u64>) -> Result<(Config, Vec<String>), String> {
        let (mut set, mut mod_flags) = (vec![None; KEYS.len()], BTreeMap::<String, BTreeMap<String, String>>::new());
        for (name, val) in flags {
            if let Some((s, k)) = name.split_once('.').filter(|(s, k)| known(s, k)) {
                mod_flags.entry(s.into()).or_default().insert(k.into(), val.trim().into());
                continue;
            }
            let i = find(name).ok_or_else(|| format!("нет настройки {name}"))?;
            set[i] = Some(KEYS[i].parse(val, &Default::default()).map_err(|e| format!("ключ запуска для {name}: {e}"))?);
        }
        let mut notes = vec![];
        let old_path = dir.join("settings.json");
        // Читаем один раз: открыться файл может и тогда, когда прочесть его нельзя.
        let read = std::fs::read(&old_path);
        let old_closed = read.as_ref().is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound);
        let (base, others) = load_old(dir, read, &mut notes);
        let old_boot = std::fs::read(&old_path).unwrap_or(b"{}".into());
        let path = dir.join(NAME);
        let at = stamp(&path);
        let mut lost = false;
        let read = std::fs::read(&path).and_then(fit);
        let boot = match read {
            Ok(b) => Some(String::from_utf8(b).unwrap_or_else(|e| {
                notes.push(format!("ОШИБКА: {NAME} не в UTF-8, русские буквы не прочитаны; сохраните его в UTF-8"));
                String::from_utf8_lossy(e.as_bytes()).into()
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                notes.push(format!("ОШИБКА: {NAME} не прочитан, работаем без него и считаем, что пароль включён: {e}"));
                lost = true;
                None
            }
        };
        let empty = boot.as_deref().is_some_and(save::blank);
        let last = if empty { save::last(dir) } else { None };
        let taken = if last.is_some() { save::with_end(&path, save::LAST) } else { path };
        // Нули в разбор не пускаем: вышла бы «строка с ошибкой».
        let boot = last.or(if empty { Some(String::new()) } else { boot });
        if empty && boot.as_deref().is_some_and(|b| !save::blank(b)) {
            notes.push(format!("ОШИБКА: {NAME} пуст, действуют последние рабочие настройки из копии"));
        }
        let mut disk = Conf::parse(boot.as_deref().unwrap_or(""));
        if lost {
            // Был ли пароль включён и кого пускали в dlna, узнать нельзя.
            disk.modules.insert("password".into(), true);
            disk.module_sets.insert("dlna".into(), [("error".into(), format!("{NAME} не прочитан"))].into());
        }
        if boot.is_some() {
            notes.push(format!("Настройки взяты из {}", taken.display()));
        }
        notes.extend(disk.problems.iter().map(|p| format!("ОШИБКА в {NAME}: {p}")));
        let (secrets, note) = Secrets::load(dir);
        notes.extend(note);
        let now = Arc::new(Values::new(dir, &base, &disk, &Old::new(), &set, &secrets, ram).with_flags(&mod_flags));
        if now.module_set("password").get("password").is_some_and(|p| !p.is_empty()) {
            if !now.module("password") {
                notes.push("Пароль задан, но не спрашивается: в разделе [modules] стоит password = no".into());
            } else if !disk.modules.contains_key("password") {
                notes.push("Пароль задан, поэтому спрашивается; чтобы не спрашивать, впишите password = no в раздел [modules]".into());
            }
        }
        let line = disk.module_sets.get("password").and_then(|l| l.get("password"));
        if line.is_some_and(|p| p.is_empty()) && !now.module("password") && !disk.modules.contains_key("password") {
            notes.push(
                "Строка password в разделе [password] пустая, поэтому пароль не спрашивается. Пароль, который начинается с #, пишут в кавычках"
                    .into(),
            );
        }
        let on_disk = disk.line("cache.place").is_some_and(|l| !l.bad && l.text.trim().eq_ignore_ascii_case("disk"));
        if on_disk && !disk.has_problem("cache.path") && now.engine().cache_dir.is_none() {
            notes.push("Кэш будет в памяти: в разделе [cache] стоит place = disk, а папка path не указана".into());
        }
        // Говорим, если размер кэша получился не тот, что просили.
        let asked = disk.line("cache.size").map_or(old::num(&base, "CacheSize") as f64, |l| if let Val::Num(v) = l.val { v } else { 0. });
        if now.num("cache.size") < asked {
            notes.push(format!("Кэш уменьшен до {} МБ: в памяти он не займёт больше 60 % её объёма", now.num("cache.size") as u64 >> 20));
        }
        let state = State {
            base,
            others,
            old_closed,
            old_boot,
            temp: Old::new(),
            live: disk.clone(),
            disk,
            stamp: at,
            boot,
            empty,
            last_new: false,
            lost,
            cut: None,
            secrets,
            now,
        };
        Ok((Config { dir: dir.into(), flags: set, mod_flags, ram, state: Mutex::new(state) }, notes))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn path(&self) -> PathBuf {
        self.dir.join(NAME)
    }

    fn refresh(&self, s: &mut State) {
        let now = Values::new(&self.dir, &s.base, &s.live, &s.temp, &self.flags, &s.secrets, self.ram);
        s.now = Arc::new(now.with_flags(&self.mod_flags));
    }

    /// Что действует сейчас.
    pub fn now(&self) -> Arc<Values> {
        self.state().now.clone()
    }

    pub fn read_only(&self) -> bool {
        self.now().yes("server.read_only")
    }

    /// Ошибки файла, как он есть на диске.
    pub fn problems(&self) -> Vec<String> {
        let s = self.state();
        s.cut.iter().cloned().chain(s.disk.problems.iter().map(Problem::to_string)).collect()
    }

    /// Ответ на `/settings` `get`. `secrets` — вместе с ключами: странице чужого сайта их не отдаём.
    pub fn old(&self, secrets: bool) -> Value {
        let mut m = self.now().old.clone();
        if !secrets {
            if let Some(k) = m.get_mut("TMDBSettings").and_then(|t| t.get_mut("APIKey")) {
                *k = "".into();
            }
            for t in m.get_mut("TorznabUrls").and_then(Value::as_array_mut).into_iter().flatten() {
                if let Some(k) = t.get_mut("Key") {
                    *k = "".into();
                }
                if let Some(Value::String(h)) = t.get_mut("Host") {
                    *h = url::hide_inside(h);
                }
            }
        }
        Value::Object(m)
    }

    /// `/settings` `set`: приложение присылает все поля разом. Поля, которыми распоряжается файл,
    /// меняются до перезапуска, остальные — насовсем. Не присланное поле файла остаётся как есть, остальные
    /// не присланные — ноль, как у TorrServer.
    pub fn set_old(&self, sent: Value) -> Result<(), String> {
        let Value::Object(mut sent) = sent else { return Err("sets must be an object".into()) };
        let mut s = self.state();
        if s.now.yes("server.read_only") {
            return Ok(()); // TorrServer тоже молчит
        }
        let (file, now) = (values::merge(&s.base, &s.live, &Old::new(), self.ram), &s.now.old);
        let governed = values::governed(&s.live);
        let given = |k: &str| sent.iter().any(|(n, v)| n.eq_ignore_ascii_case(k) && !v.is_null());
        let silent: Vec<&str> = governed.iter().copied().filter(|k| !given(k)).collect();
        // До разбора: он смотрит и на соседей, без папки кэш ушёл бы с диска в память.
        for k in &silent {
            sent.retain(|n, _| !n.eq_ignore_ascii_case(k));
            sent.extend(now.get(*k).map(|v| (k.to_string(), v.clone())));
        }
        let sent = old::complete(sent)?;
        // Доля, в которую мы сами перевели размер из файла: вернулась такой же — её не меняли, даже если кэш другой.
        let ours = |k: &str| k == values::PRELOAD_FIELD && values::by_size(&s.live).is_some() && !s.temp.contains_key(k);
        let (mut keep, mut temp) = (sent.clone(), Old::new());
        for (k, v) in &sent {
            let by_file = governed.contains(&k.as_str());
            if silent.contains(&k.as_str()) {
                temp.extend(s.temp.get(k).map(|was| (k.clone(), was.clone())));
            } else if by_file && (if ours(k) { now.get(k) } else { file.get(k) }) != Some(v) {
                temp.insert(k.clone(), v.clone());
            }
            // Второе условие — кэш, урезанный по памяти: приложение вернуло то, что прочитало.
            if by_file || now.get(k) == Some(v) {
                match s.base.get(k) {
                    Some(was) => drop(keep.insert(k.clone(), was.clone())),
                    None => drop(keep.remove(k)),
                }
            }
        }
        self.keep_old(&mut s, keep)?;
        s.temp = temp;
        self.refresh(&mut s);
        Ok(())
    }

    /// `/settings` `def`: обычные значения; строки файла остаются.
    pub fn default_old(&self) -> Result<(), String> {
        let mut s = self.state();
        if s.now.yes("server.read_only") {
            return Ok(());
        }
        self.keep_old(&mut s, old::defaults())?;
        s.temp.clear();
        self.refresh(&mut s);
        Ok(())
    }

    fn keep_old(&self, s: &mut State, new: Old) -> Result<(), String> {
        let path = self.dir.join("settings.json");
        if new != s.base || !path.exists() {
            self.write_old(s, &new, &s.others)?;
            s.base = new;
        }
        Ok(())
    }

    fn write_old(&self, s: &State, base: &Old, others: &Old) -> Result<(), String> {
        if s.old_closed {
            return Err("settings.json не читается, посмотрите права на него".into());
        }
        let mut all = others.clone();
        all.insert("BitTorr".into(), Value::Object(base.clone()));
        let text = serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?;
        ts_sys::save(&self.dir.join("settings.json"), &text).map_err(|e| format!("settings.json не записан: {e}"))
    }

    /// Подхватывает правку файла руками: вызывать раз в несколько секунд. Сразу действует то, что не
    /// прерывает просмотр, остальное ждёт перезапуска. Файл с новой ошибкой не берётся: его,
    /// возможно, ещё не дописали. `None` — файл прежний, иначе — строки для журнала.
    pub fn poll(&self) -> Option<Vec<String>> {
        let mut s = self.state();
        let at = stamp(&self.path());
        if at == s.stamp || at.is_none() {
            return None;
        }
        s.stamp = at;
        let read = std::fs::read(self.path()).and_then(fit);
        let text = match read.and_then(|b| String::from_utf8(b).map_err(std::io::Error::other)) {
            // Редактор сначала обнуляет файл, потом пишет: пустым он бывает на миг, и прокси пропал бы.
            Ok(t) if s.emptied(&t) => {
                return Some(vec![format!("Правка {NAME} не принята: файл пуст, действуют прежние настройки")]);
            }
            Ok(t) if save::blank(&t) => String::new(),
            Ok(t) => t,
            Err(e) => return Some(vec![format!("ОШИБКА: правка {NAME} не прочитана ({e}), действуют прежние настройки")]),
        };
        let new = Conf::parse(&text);
        let known = |p: &&Problem| !s.disk.problems.iter().any(|o| (&o.name, &o.what) == (&p.name, &p.what));
        let bad: Vec<String> = new.problems.iter().filter(known).map(|p| format!("ОШИБКА в {NAME}: {p}")).collect();
        if !bad.is_empty() {
            return Some([bad, vec![format!("Правка {NAME} не принята, действуют прежние настройки")]].concat());
        }
        let pace = !s.live.rules.is_empty() && !new.rules.is_empty();
        for (i, k) in KEYS.iter().enumerate() {
            // Прокси ждать не может: до перезапуска сервер ходил бы в сеть мимо него.
            if k.apply == Apply::Now || ["network.proxy", "network.proxy_mode"].contains(&k.name) || pace && PACE.contains(&k.name) {
                s.live.set[i] = new.set[i].clone();
            }
        }
        if pace {
            s.live.rules = new.rules.clone();
        }
        s.disk = new;
        self.refresh(&mut s);
        let mut notes = vec![format!("Правка {NAME} принята; то, что меняется только при запуске, ждёт перезапуска")];
        notes.extend(self.take_last(&mut s, &text));
        Some(notes)
    }
}

/// Текст ли это, который можно разобрать по строкам.
fn fit(b: Vec<u8>) -> std::io::Result<Vec<u8>> {
    match b.contains(&0) && !save::zeros(&b) {
        true => Err(std::io::Error::other("он в UTF-16, сохраните его в UTF-8")), // так пишет PowerShell
        // Весь файл был бы одной строкой, а с # в начале — одним пояснением.
        false if b.contains(&b'\r') && !b.contains(&b'\n') => {
            Err(std::io::Error::other("в нём нет обычных концов строк, сохраните его заново"))
        }
        false => Ok(b),
    }
}

/// `settings.json`: раздел `BitTorr` и остальные. Испорченный откладывается в сторону.
fn load_old(dir: &Path, read: std::io::Result<Vec<u8>>, notes: &mut Vec<String>) -> (Old, Old) {
    let path = dir.join("settings.json");
    let mut spoiled = |why: String| {
        let kept = std::fs::rename(&path, dir.join("settings.json.bad")).is_ok();
        notes.push(format!(
            "ОШИБКА: settings.json не прочитан, взяты обычные значения{}: {why}",
            if kept { ", прежний — в settings.json.bad" } else { "" }
        ));
        (old::defaults(), Old::new())
    };
    let bytes = match read {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (old::defaults(), Old::new()),
        Err(e) => {
            notes.push(format!("ОШИБКА: settings.json не прочитан, взяты обычные значения: {e}"));
            return (old::defaults(), Old::new());
        }
    };
    let mut all: Old = match serde_json::from_slice(&bytes) {
        Ok(all) => all,
        Err(e) => return spoiled(format!("строка {}", e.line())),
    };
    // Ошибка в одном разделе не должна стирать остальные: там и список, кого пускать.
    let rest = |base, all: Old| {
        if !all.is_empty()
            && !path.exists()
            && let Ok(b) = serde_json::to_vec_pretty(&all)
        {
            let _ = ts_sys::save(&path, &b);
        }
        (base, all)
    };
    match all.remove("BitTorr") {
        None => (old::defaults(), all),
        Some(Value::Object(m)) => match old::loaded(m) {
            Ok(m) => (m, all),
            Err(e) => rest(spoiled(e).0, all),
        },
        Some(_) => rest(spoiled("BitTorr не объект".into()).0, all),
    }
}
