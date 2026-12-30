//! Замена программы на новую с возвратом назад. Порядок такой, чтобы в любую секунду, хоть свет погаснет, на своём
//! месте лежала программа, которая уже работала (в Windows — кроме мига между двумя переименованиями):
//!
//! 1. новая лежит рядом под именем `torrserver.new` и отвечает, какой она версии;
//! 2. сервер останавливается, настройки копируются в `before-update`;
//! 3. новая запускается с ключом `--trial`: те же настройки, тот же порт, пять секунд работы и выход с особым кодом;
//! 4. получилось — файлы меняются местами, прежняя остаётся в `torrserver.prev`; нет — настройки возвращаются из
//!    копии, и этот же процесс продолжает работать.

use crate::version::{NAME, OLD_NAME, VERSION};
use crate::{Exit, log, update};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// Ключ пробного запуска.
pub const TRIAL: &str = "--trial";
/// С этим кодом выходит удачная проба: обычный 0 вернула бы и программа, которая ключа не поняла.
pub const PASSED: u8 = 86;
/// С этим — проба, которая не поняла строку, защищающую сервер: прежняя версия её понимала. Почему — в `stderr`.
pub const REFUSED: u8 = 87;
/// Имена таких строк, через запятую: их передаёт пробе прежняя версия.
const PROTECTED: &str = "TS_UPDATE_PROTECTED";
/// Есть, если в файле правка, которой прежняя версия не поняла; значение — номера исправленных строк.
const EDITED: &str = "TS_UPDATE_EDITED";
/// С чем работал сервер, который останавливается ради обновления.
static WORKING: Mutex<Option<ts_conf::Working>> = Mutex::new(None);
/// Сколько проба работает.
pub const TRIAL_TIME: Duration = Duration::from_secs(5);
/// Порт только что держала прежняя программа: система отпускает его не сразу.
pub const AFTER: &str = "TS_AFTER_UPDATE";
/// Запуск на медленном диске, пять секунд работы и остановка, на которую даётся до 20 секунд.
const TRIAL_MAX: Duration = Duration::from_secs(120);
const SAY_MAX: Duration = Duration::from_secs(20);
const COPY: &str = "before-update";
/// Лежит, пока идёт проба. Нашли при запуске — её оборвали, и настройки могли остаться от новой версии.
const MARK: &str = "before-update.trial";
/// Что новая версия вправе переписать по-своему. Кэш, базу поиска и описания открытых раздач не копируем: они большие
/// и восстановятся сами. По именам, а не всю папку: ею бывает и «Загрузки».
const FILES: &[&str] = &[
    "torrserver.conf",
    "settings.json",
    "secrets.json",
    "viewed.json",
    "accs.db",
    "peers.txt",
    "tg.cfg",
    "tg_langs.json",
    "transcode.json",
    "server.pem",
    "server.key",
    "wip.txt",
    "bip.txt",
];
const DIRS: &[&str] = &["torrents", "ssl", "downloads"];

/// Проверенная новая программа, которая ещё не на своём месте.
pub struct New {
    pub version: String,
    /// Где работает нынешняя.
    exe: PathBuf,
    file: PathBuf,
}

/// `torrserver.exe` → `torrserver.new.exe`: без `.exe` Windows программу не запустит.
fn beside(exe: &Path, mark: &str) -> PathBuf {
    let name = exe.file_stem().unwrap_or_default().to_string_lossy();
    exe.with_file_name(format!("{name}.{mark}{}", std::env::consts::EXE_SUFFIX))
}

impl New {
    /// Записывает программу рядом с нынешней и спрашивает её версию: так видно, что она запускается на этой системе.
    pub fn put(exe: PathBuf, version: &str, program: &[u8]) -> Result<New, String> {
        let new = New { version: version.into(), file: beside(&exe, "new"), exe };
        let write = || {
            ts_sys::save(&new.file, program)?;
            fs::set_permissions(&new.file, fs::metadata(&new.exe)?.permissions())
        };
        let r = write().map_err(|e| format!("новая программа не записана в {}: {e}", new.file.display())).and_then(|()| new.says_version());
        if r.is_err() {
            new.drop_file();
        }
        r.map(|()| new)
    }

    fn says_version(&self) -> Result<(), String> {
        let bad = |e: String| format!("новая программа не запускается на этой системе: {e}");
        let mut c = ts_sys::command(&self.file);
        let mut child =
            c.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| bad(e.to_string()))?;
        let until = Instant::now() + SAY_MAX;
        while child.try_wait().map_err(|e| bad(e.to_string()))?.is_none() {
            if Instant::now() > until {
                let _ = child.kill();
                let _ = child.wait();
                return Err(bad("молчит".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output().map_err(|e| bad(e.to_string()))?;
        let said = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() {
            return Err(bad(out.status.to_string()));
        }
        // Номер внутри разошёлся с номером выпуска: обновлялись бы без конца.
        if ![NAME, OLD_NAME].iter().any(|n| said.trim() == format!("{n} {}", self.version)) {
            return Err(format!(
                "в файле выпуска {} другая программа: «{}»",
                self.version,
                said.trim().chars().take(80).collect::<String>()
            ));
        }
        Ok(())
    }

    pub fn drop_file(&self) {
        let _ = fs::remove_file(&self.file);
    }
}

fn ours(name: &str) -> bool {
    FILES.iter().any(|f| name.strip_prefix(f).is_some_and(|rest| rest.is_empty() || rest.starts_with('.') && !rest.ends_with(".tmp")))
}

/// В `downloads` рядом со списком скачиваний могут лежать сами фильмы: их не копируем.
fn wanted(sub: &str, name: &str) -> bool {
    match sub {
        "" => ours(name),
        "downloads" => name == "list.json" || name.ends_with(".map") || name.ends_with(".info"),
        _ => true,
    }
}

/// Свои файлы папки `dir`, пути — от неё.
fn listed(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = vec![];
    for sub in [""].iter().chain(DIRS) {
        let list = match fs::read_dir(dir.join(sub)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            l => l?,
        };
        for f in list {
            let f = f?;
            if f.path().is_file() && wanted(sub, &f.file_name().to_string_lossy()) {
                out.push(Path::new(sub).join(f.file_name()));
            }
        }
    }
    Ok(out)
}

fn secret(f: &Path) -> bool {
    let name = f.to_string_lossy();
    f.starts_with("ssl") || ["secrets", "torrserver.conf", "server.key", "accs", "tg.cfg"].iter().any(|s| name.starts_with(s))
}

/// Копия настроек и списка раздач. Прежняя уходит, только когда готова новая. `working` — файл настроек, с которым сервер
/// работал, если на диске лежит правка, которой он не понял: вернётся он, а правка останется в `.bak`.
fn keep(dir: &Path, working: Option<&str>) -> io::Result<()> {
    let (copy, tmp) = (dir.join(COPY), dir.join(format!("{COPY}.tmp")));
    let clear = |d: &Path| match fs::remove_dir_all(d) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    clear(&tmp)?;
    fs::create_dir(&tmp)?;
    for f in listed(dir)? {
        let to = tmp.join(&f);
        fs::create_dir_all(to.parent().unwrap_or(&tmp))?;
        let mut out = ts_sys::create_private(&to)?;
        if secret(&f) {
            ts_sys::only_owner(&to)?;
        }
        io::copy(&mut fs::File::open(dir.join(&f))?, &mut out)?;
        out.sync_all()?;
    }
    if let Some(text) = working {
        let to = tmp.join(ts_conf::NAME);
        match fs::rename(&to, tmp.join(format!("{}.bak", ts_conf::NAME))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        ts_sys::save_secret(&to, text.as_bytes())?;
    }
    // Метка от прошлого раза без копии под ней опасна: свет может погаснуть между этими строками.
    ts_sys::remove(&dir.join(MARK))?;
    clear(&copy)?;
    fs::rename(&tmp, &copy)?;
    ts_sys::save(&dir.join(MARK), b"")
}

/// Файл, на который указывает ссылка: иначе вместо неё лёг бы обычный.
fn real(p: PathBuf) -> PathBuf {
    fs::canonicalize(&p).unwrap_or(p)
}

/// Возвращает из копии то, что проба успела изменить, и убирает то, что она добавила. Одна неудача остальным не мешает.
fn restore(dir: &Path) -> Result<(), String> {
    let copy = dir.join(COPY);
    // Без копии все свои файлы показались бы добавленными пробой, и мы стёрли бы настройки и раздачи.
    if !copy.is_dir() {
        let _ = ts_sys::remove(&dir.join(MARK));
        return Err(format!("папки {COPY} нет, настройки оставлены как есть"));
    }
    let all = |d: &Path| listed(d).map_err(|e| format!("{}: {e}", d.display()));
    let (was, now) = (all(&copy)?, all(dir)?);
    let mut bad = vec![];
    for f in &was {
        let put = || -> io::Result<()> {
            let (data, to) = (fs::read(copy.join(f))?, real(dir.join(f)));
            if fs::read(&to).ok().as_ref() == Some(&data) {
                return Ok(());
            }
            fs::create_dir_all(to.parent().unwrap_or(dir))?;
            if secret(f) { ts_sys::save_secret(&to, &data) } else { ts_sys::save(&to, &data) }
        };
        bad.extend(put().err().map(|e| format!("{}: {e}", f.display())));
    }
    for f in now.iter().filter(|f| !was.contains(f)) {
        bad.extend(ts_sys::remove(&dir.join(f)).err().map(|e| format!("{}: {e}", f.display())));
    }
    if !bad.is_empty() {
        return Err(bad.join("; "));
    }
    ts_sys::remove(&dir.join(MARK)).map_err(|e| format!("{MARK}: {e}"))
}

/// При запуске: пробу оборвали, например погас свет. Настройки возвращаем прежние.
pub fn unfinished(dir: &Path) {
    if dir.join(MARK).exists() {
        match restore(dir) {
            Ok(()) => log!(
                "Обновление оборвалось посреди пробы новой версии: настройки возвращены из {COPY}. Если перед этим вы правили {0}, правка лежит в {0}.bak",
                ts_conf::NAME
            ),
            Err(e) => log!("ОШИБКА: обновление оборвалось, а прежние настройки не вернулись из {COPY}: {e}"),
        }
    }
}

pub fn remember(was: ts_conf::Working) {
    *WORKING.lock().unwrap_or_else(|e| e.into_inner()) = Some(was);
}

/// Для пробы: почему с этими настройками обновляться нельзя.
pub fn refusal(conf: &ts_conf::Config) -> Option<String> {
    let start = format!("Версия {VERSION} не поставлена, работает прежняя");
    if let Some(told) = conf.not_taken(&std::env::var(PROTECTED).unwrap_or_default()) {
        return Some(format!(
            "{start}. Новая версия не понимает строку, которая защищает ваш сервер. {told}. Что сделать: найдите в описании версии \
             {VERSION}, как теперь пишется эта строка, исправьте её и, не перезапуская сервер, обновите ещё раз. Если эта защита \
             больше не нужна, удалите строку"
        ));
    }
    let told = conf.bad_edit(&std::env::var(EDITED).ok()?)?;
    Some(format!(
        "{start}. В {} есть правка, которую не понимает и новая версия, а с ней пропала бы защита, которая действует сейчас. \
         {told}. Что сделать: исправьте строку и, не перезапуская сервер, обновите ещё раз",
        ts_conf::NAME
    ))
}

/// Ключи, с которыми запустили нас. Страницу ещё раз не открываем.
fn args(tray: bool) -> Vec<std::ffi::OsString> {
    let ui = |a: &std::ffi::OsString| a.to_str().is_some_and(|a| matches!(a.split('=').next(), Some("--ui" | "-u")));
    let mut all: Vec<_> = std::env::args_os().skip(1).filter(|a| !ui(a)).collect();
    // Двойной щелчок ключей не передаёт, а новую запускаем мы.
    if tray && !all.iter().any(|a| a.to_str().is_some_and(|a| a.starts_with("--tray"))) {
        all.push("--tray".into());
    }
    all
}

/// Чем кончилась проба.
#[derive(Debug, PartialEq)]
enum Trial {
    Passed,
    Bad(String),
    /// Новая версия не поняла защитную строку.
    Refused(String),
    /// Во время пробы попросили остановиться.
    Stopped,
}

fn trial(mut c: Command, exit: &Receiver<Exit>, max: Duration) -> Trial {
    let mut child = match c.stdin(Stdio::null()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return Trial::Bad(e.to_string()),
    };
    // Журнал пробы идёт туда же, куда наш, а последнюю строку покажем на странице: в ней причина.
    let err = child.stderr.take().map(BufReader::new);
    let last = std::thread::spawn(move || {
        let (mut last, mut err, mut line) = (String::new(), err, vec![]);
        while err.as_mut().is_some_and(|e| e.read_until(b'\n', &mut line).is_ok_and(|n| n > 0)) {
            let text = String::from_utf8_lossy(&line);
            if ts_sys::log::in_file() {
                log!("Проба: {}", text.trim_end());
            } else {
                let _ = io::stderr().write_all(&line);
            }
            if !text.trim().is_empty() {
                last = text.trim().chars().take(4000).collect();
            }
            line.clear();
        }
        last
    });
    let until = Instant::now() + max;
    let end = loop {
        match child.try_wait() {
            Ok(Some(code)) => break Ok(code),
            Ok(None) if exit.try_iter().any(|e| e == Exit::Stop) => break Err(Trial::Stopped),
            Ok(None) if Instant::now() > until => break Err(Trial::Bad(format!("не справилась за {} секунд", max.as_secs()))),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => break Err(Trial::Bad(e.to_string())),
        }
    };
    match end {
        Ok(code) if code.code() == Some(PASSED.into()) => Trial::Passed,
        Ok(code) => {
            let last = last.join().unwrap_or_default();
            if code.code() == Some(REFUSED.into()) && !last.is_empty() {
                return Trial::Refused(last);
            }
            let last: String = last.chars().take(300).collect();
            Trial::Bad(if last.is_empty() { code.to_string() } else { format!("{code}. {last}") })
        }
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            e
        }
    }
}

/// Сервер остановлен. Пробует новую программу и, если она работает, отдаёт ей место: тогда не возвращается.
/// `false` — работаем дальше прежней, `true` — пока пробовали, попросили выйти.
pub fn run(dir: &Path, flags: &[(&str, String)], exit: &Receiver<Exit>, tray: bool, drop_icon: impl FnOnce()) -> bool {
    let Some(new) = update::take_ready() else { return false };
    let conf = ts_conf::Config::open(dir, flags).ok().map(|c| c.0);
    let was = WORKING.lock().unwrap_or_else(|e| e.into_inner()).take();
    let edited = was.as_ref().and_then(|w| conf.as_ref()?.edited(w));
    let working = was.as_ref().filter(|_| edited.is_some()).and_then(|w| w.text.as_deref());
    let back = |mut why: String| {
        // Метки нет — до пробы не дошло, возвращать нечего.
        let tried = dir.join(MARK).exists();
        let r = if tried { restore(dir) } else { Ok(()) };
        // Копия не записалась, но правка защиту снять не должна и тут.
        let put = |text: &str| {
            let (file, bak) = (dir.join(ts_conf::NAME), dir.join(format!("{}.bak", ts_conf::NAME)));
            fs::read(&file)
                .and_then(|b| ts_sys::save_secret(&bak, &b))
                .and_then(|()| ts_sys::save_secret(&real(file), text.as_bytes()))
                .is_ok()
        };
        let safe = working.is_some_and(|w| if tried { r.is_ok() } else { put(w) });
        if edited.is_some() {
            why += &if safe {
                format!(
                    ". Вашу правку {0} прежняя версия не понимает: она вернула настройки, с которыми работала, а правка лежит в {0}.bak",
                    ts_conf::NAME
                )
            } else {
                format!(
                    ". ОШИБКА: правку {} прежняя версия не понимает, и часть защиты сейчас не действует; исправьте файл и перезапустите сервер",
                    ts_conf::NAME
                )
            };
        }
        if let Err(e) = r {
            why += &format!(". ОШИБКА: прежние настройки не вернулись, их копия в папке {COPY}: {e}");
        }
        new.drop_file();
        update::failed(why);
        false
    };
    if let Err(e) = keep(dir, working) {
        return back(format!("настройки не скопировать, без копии не обновляю: {e}"));
    }
    log!("Пробую версию {}", new.version);
    ts_sys::log::flush(Duration::from_secs(2));
    // Предел ядер наследуется: новая посчитала бы его всеми, какие есть.
    let _ = ts_sys::limit_cores(0);
    let start = |file: &Path| {
        let mut c = Command::new(file);
        c.args(args(tray)).env(AFTER, "1");
        c
    };
    let mut c = start(&new.file);
    c.arg(TRIAL);
    // Что в файле понятно нам, должно быть понятно и ей. Опечатки, которые были раньше, сюда не попадают.
    if let Some(conf) = &conf {
        c.env(PROTECTED, conf.protected().join(","));
    }
    if let Some(lines) = &edited {
        c.env(EDITED, lines);
    }
    ts_sys::hidden(&mut c, tray);
    match trial(c, exit, TRIAL_MAX) {
        Trial::Passed => {}
        Trial::Bad(why) => return back(format!("версия {} не запустилась: {why}. Работает прежняя", new.version)),
        Trial::Refused(why) => return back(why),
        Trial::Stopped => {
            unfinished(dir);
            new.drop_file();
            return true;
        }
    }
    let prev = beside(&new.exe, "prev");
    if let Err((file, e)) = ts_sys::replace_program(&new.exe, &new.file, &prev) {
        return back(format!("новая версия работает, но файл {} не заменить: {e}", file.display()));
    }
    log!("Версия {} работает, прежняя программа — {}", new.version, prev.display());
    // Новой версии эти настройки уже подошли.
    if let Err(e) = ts_sys::remove(&dir.join(MARK)) {
        log!("ОШИБКА: {MARK} не удалён, при запуске вернутся прежние настройки: {e}");
    }
    ts_sys::log::flush(Duration::from_secs(2));
    // Просьба остановиться вместе с этим процессом пропала бы. Файл уже новый, он и запустится в следующий раз.
    if exit.try_iter().any(|e| e == Exit::Stop) {
        return true;
    }
    drop_icon();
    let mut c = start(&new.exe);
    ts_sys::hidden(&mut c, tray);
    let e = ts_sys::hand_over(c, !tray);
    // Новая только что работала, поэтому сюда почти не попасть. Возвращаем прежний файл.
    let undo = ts_sys::replace_program(&new.exe, &prev, &new.file);
    let more = undo.err().map_or(String::new(), |(_, e)| format!("; прежний файл не вернулся: {e}"));
    let _ = ts_sys::save(&dir.join(MARK), b""); // вернуть и настройки
    back(format!("новая версия не запустилась: {e}{more}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn place(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ts-swap-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("torrents")).unwrap();
        dir
    }

    #[test]
    fn settings_come_back() {
        let dir = place("copy");
        let put = |f: &str, t: &str| fs::write(dir.join(f), t).unwrap();
        for f in ["torrserver.conf", "torrserver.conf.last", "secrets.json", "torrents/a.json", "фильм.mkv", "torrserver.log"] {
            put(f, "было");
        }
        keep(&dir, None).unwrap();
        assert!(!dir.join(COPY).join("фильм.mkv").exists() && !dir.join(COPY).join("torrserver.log").exists(), "чужое не копируем");
        put("torrserver.conf", "стало");
        put("фильм.mkv", "стало");
        fs::remove_file(dir.join("torrents/a.json")).unwrap();
        put("torrents/new.json", "от пробы");
        assert!(dir.join(MARK).exists());
        unfinished(&dir);
        assert!(!dir.join(MARK).exists() && !dir.join("torrents/new.json").exists());
        let read = |f: &str| fs::read_to_string(dir.join(f)).unwrap();
        assert_eq!((read("torrserver.conf"), read("torrents/a.json"), read("фильм.mkv")), ("было".into(), "было".into(), "стало".into()));
        keep(&dir, None).unwrap(); // прежняя копия не мешает новой, и сама в неё не попадает
        assert!(!dir.join(COPY).join(COPY).exists());
        // Правка, которой сервер не понял: возвращается то, с чем он работал, а она остаётся рядом.
        put("torrserver.conf", "правка");
        keep(&dir, Some("рабочее")).unwrap();
        assert_eq!(read("torrserver.conf"), "правка", "проба видит правку");
        put("torrserver.conf", "от пробы");
        unfinished(&dir);
        assert_eq!((read("torrserver.conf"), read("torrserver.conf.bak")), ("рабочее".into(), "правка".into()));
        fs::remove_dir_all(dir).unwrap();
    }

    /// Копию стёрли, а метка пробы осталась: возвращать нечего, и своё стирать нельзя.
    #[test]
    fn nothing_is_erased_without_the_copy() {
        let dir = place("nocopy");
        for f in ["torrserver.conf", "accs.db", "torrents/a.json"] {
            fs::write(dir.join(f), "было").unwrap();
        }
        keep(&dir, None).unwrap();
        fs::remove_dir_all(dir.join(COPY)).unwrap();
        unfinished(&dir);
        for f in ["torrserver.conf", "accs.db", "torrents/a.json"] {
            assert_eq!(fs::read_to_string(dir.join(f)).unwrap_or_default(), "было", "{f}");
        }
        assert!(!dir.join(MARK).exists(), "второй раз об этом не говорим");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn downloads_come_back_without_films() {
        let dir = place("downloads");
        fs::create_dir(dir.join("downloads")).unwrap();
        let put = |f: &str, t: &str| fs::write(dir.join("downloads").join(f), t).unwrap();
        let read = |f: &str| fs::read_to_string(dir.join("downloads").join(f)).unwrap();
        let own = ["list.json", "a-1.map", "a-1.info"];
        for f in own.iter().chain(&["фильм.mkv", "list.json.bad"]) {
            put(f, "было");
        }
        keep(&dir, None).unwrap();
        let mut kept: Vec<_> = fs::read_dir(dir.join(COPY).join("downloads")).unwrap().map(|f| f.unwrap().file_name()).collect();
        kept.sort();
        assert_eq!(kept, ["a-1.info", "a-1.map", "list.json"], "фильмы не копируем");
        put("list.json", "стало");
        put("фильм.mkv", "стало");
        put("b-2.map", "от пробы");
        put("новый.mkv", "от пробы");
        fs::remove_file(dir.join("downloads/a-1.map")).unwrap();
        unfinished(&dir);
        assert_eq!(own.map(read), ["было"; 3]);
        assert!(!dir.join("downloads/b-2.map").exists());
        assert_eq!((read("фильм.mkv"), read("новый.mkv")), ("стало".into(), "от пробы".into()), "фильмы проба не теряет");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn own_files_only() {
        for (n, want) in [
            ("torrserver.conf", true),
            ("secrets.json.bad", true),
            ("torrserver.conf.tmp", false),
            ("settings.json5", false),
            ("my-settings.json", false),
        ] {
            assert_eq!(ours(n), want, "{n}");
        }
        assert_eq!(
            beside(Path::new("/a/torrserver"), "new").file_name().unwrap().to_str().unwrap(),
            format!("torrserver.new{}", std::env::consts::EXE_SUFFIX)
        );
    }

    /// Сама программа тестов ключа `--trial` не знает и выходит с другим кодом: пробой это не считается.
    #[test]
    fn stranger_does_not_pass() {
        let me = std::env::current_exe().unwrap();
        let (tx, rx) = channel();
        let run = |arg: &str, max| {
            let mut c = Command::new(&me);
            c.args(["--exact", arg]).stdout(Stdio::null());
            trial(c, &rx, max)
        };
        // Под QEMU чужой процессор запускает только сам QEMU.
        if !matches!(run("нет такого теста", Duration::from_secs(60)), Trial::Bad(e) if e.contains('0')) {
            assert_eq!(std::env::consts::ARCH, "aarch64");
            return;
        }
        assert!(matches!(run("swap::tests::hangs", Duration::from_millis(300)), Trial::Bad(_)));
        tx.send(Exit::Stop).unwrap();
        assert_eq!(run("swap::tests::hangs", Duration::from_secs(60)), Trial::Stopped);
        assert!(matches!(trial(Command::new("нет-такой-программы"), &rx, Duration::from_secs(1)), Trial::Bad(_)));
    }

    /// Не тест: им притворяется зависшая программа. Сам по себе проходит сразу.
    #[test]
    fn hangs() {
        if std::env::args().any(|a| a == "--exact") {
            std::thread::sleep(Duration::from_secs(20));
        }
    }
}
