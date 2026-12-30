//! Значок рядом с часами Windows: открыть страницу, остановить и запустить сервер, автозапуск, выход. Появляется
//! вместо чёрного окна, если программу запустили двойным щелчком или с ключом `--tray`.

use crate::version::{NAME, OLD_NAME};
use crate::{Exit, log};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use ts_sys::tray::{self, Item, Tray, View};

const PAGE: u16 = 1;
const STOP: u16 = 2;
const START: u16 = 3;
const AUTO: u16 = 4;
const QUIT: u16 = 5;

/// Что сервер делает сейчас.
#[derive(Clone, Debug, PartialEq)]
enum Now {
    /// Запускается или останавливается.
    Busy,
    /// Работает, страница — по этому адресу.
    Works(String),
    /// Остановлен из меню, программа ждёт.
    Rests,
}

/// Общее у сервера и меню.
pub struct Shared {
    now: Mutex<Now>,
    /// Остановить просили из меню: программа не выходит.
    rest: AtomicBool,
    /// Открыть страницу, как только сервер заработает.
    page: AtomicBool,
}

impl Shared {
    /// Остановка отныне значит выход: просит система или человек выбрал «Выйти».
    pub fn leave(&self) {
        self.rest.store(false, Release);
    }

    /// Сервер остановился. `true` — из меню, и теперь его просят запустить снова; `false` — пора выходить.
    fn wait(&self, exit: &Receiver<Exit>) -> bool {
        while self.rest.load(Acquire) {
            match exit.recv() {
                Ok(Exit::Restart) => {
                    self.leave();
                    return true;
                }
                Ok(_) => {}
                Err(_) => return false,
            }
        }
        false
    }

    /// Программу запустили ещё раз: человек хочет увидеть страницу, что бы сервер сейчас ни делал.
    fn knock(&self, tx: &Sender<Exit>) {
        let now = self.now();
        match &*now {
            Now::Works(url) => open(url),
            other => {
                self.page.store(true, Release);
                if *other == Now::Rests {
                    let _ = tx.send(Exit::Restart);
                }
            }
        }
    }

    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn open(url: &str) {
    if let Err(e) = ts_sys::open_page(url) {
        log!("Браузер не открылся ({e}), адрес страницы: {url}");
    }
}

pub struct Icon {
    tray: Tray,
    pub shared: Arc<Shared>,
}

/// Значок есть, и об ошибке, из-за которой программа выходит, надо сказать в окне: чёрного уже нет.
static SHOWN: AtomicBool = AtomicBool::new(false);

pub fn complain(e: &str) {
    if SHOWN.load(Acquire) {
        tray::alert(NAME, &ts_lang::error(ts_lang::pick(&tray::language()), e));
    }
}

/// Имя записи автозапуска не меняем вместе с именем программы: у тех, кто его уже включил, появилась бы вторая запись, и
/// при входе в Windows программа запускалась бы дважды. Диспетчер задач показывает имя из самого файла.
const AUTOSTART: &str = OLD_NAME;

/// Команда для автозапуска. Папка — полным путём: при входе в Windows текущая папка другая.
fn command(exe: &Path, dir: &Path) -> Option<String> {
    let (exe, dir) = (exe.to_str()?, dir.to_str()?);
    // Черта перед кавычкой отменила бы её: `"C:\"`.
    let dot = if dir.ends_with('\\') { "." } else { "" };
    Some(format!("\"{exe}\" --tray --path \"{dir}{dot}\""))
}

fn view(now: &Now, lang: &str, auto: bool) -> View {
    let say = |key| say(lang, key).to_string();
    let item = |id, text, enabled| Item { id, text, enabled, checked: false };
    let (state, works) = match now {
        Now::Busy => (say("wait"), false),
        Now::Works(url) => (url.clone(), true),
        Now::Rests => (say("stopped"), false),
    };
    let switch = match now {
        Now::Rests => item(START, say("start"), true),
        _ => item(STOP, say("stop"), works),
    };
    let items = vec![
        item(PAGE, say("open"), works),
        switch,
        Item::default(),
        Item { checked: auto, ..item(AUTO, say("auto"), true) },
        Item::default(),
        item(QUIT, say("exit"), true),
    ];
    View { tip: format!("{NAME}: {state}"), items }
}

fn say(lang: &str, key: &'static str) -> &'static str {
    ts_lang::text(ts_lang::WINDOWS, lang, key)
}

/// Показывает значок и отпускает чёрное окно. `Ok(None)` — сервер с этой папкой уже запущен, его страница открыта.
/// `plain` — ключей, которые автозапуск потерял бы, нет.
pub fn show(dir: &Path, plain: bool, tx: &Sender<Exit>) -> Result<Option<Icon>, String> {
    // Черта в конце пути той же папки не меняет.
    let dir: PathBuf = std::path::absolute(dir).map_err(|e| e.to_string())?.components().collect();
    let key = dir.to_string_lossy().into_owned();
    if tray::knock(&key) {
        return Ok(None);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let command = command(&exe, &dir).ok_or("в пути к программе или папке знаки не из Unicode")?;
    let shared = Arc::new(Shared { now: Mutex::new(Now::Busy), rest: AtomicBool::new(false), page: AtomicBool::new(false) });
    let lang = ts_lang::pick(&tray::language());
    let (s, c) = (shared.clone(), command.clone());
    let look = move || view(&s.now().clone(), lang, tray::autostart(AUTOSTART, &c));
    let (s, tx) = (shared.clone(), tx.clone());
    let act = move |id| match id {
        PAGE => {
            if let Now::Works(url) = &*s.now() {
                open(url);
            }
        }
        tray::KNOCK => s.knock(&tx),
        STOP => {
            s.rest.store(true, Release);
            let _ = tx.send(Exit::Stop);
        }
        START => {
            let _ = tx.send(Exit::Restart);
        }
        AUTO => {
            if let Err(e) = switch(&command, plain, lang) {
                log!("Автозапуск не изменён: {e}");
                tray::alert(NAME, &e);
            }
        }
        QUIT => {
            s.leave();
            let _ = tx.send(Exit::Stop);
        }
        _ => {}
    };
    let tray = Tray::new(&key, look, act).map_err(|e| e.to_string())?;
    SHOWN.store(true, Release);
    tray::hide_console();
    Ok(Some(Icon { tray, shared }))
}

/// Включает или выключает автозапуск.
fn switch(command: &str, plain: bool, lang: &str) -> Result<(), String> {
    let on = !tray::autostart(AUTOSTART, command);
    if on && !plain {
        return Err(say(lang, "keys").into());
    }
    tray::set_autostart(AUTOSTART, on.then_some(command)).map_err(|e| ts_lang::error(lang, &e.to_string()))?;
    log!("Запуск при входе в Windows {}", if on { "включён" } else { "выключен" });
    Ok(())
}

impl Icon {
    fn set(&self, now: Now) {
        *self.shared.now() = now;
        self.tray.refresh();
    }

    /// Сервер работает, страница — по этому адресу.
    pub fn works(&self, url: String) {
        self.set(Now::Works(url.clone()));
        if self.shared.page.swap(false, AcqRel) {
            open(&url);
        }
    }

    pub fn busy(&self) {
        self.set(Now::Busy);
    }

    /// Сервер остановился. `true` — из меню, и теперь его просят запустить снова; `false` — пора выходить.
    pub fn wait(&self, exit: &Receiver<Exit>) -> bool {
        if self.shared.rest.load(Acquire) {
            log!("Сервер остановлен из меню значка");
            self.set(Now::Rests);
        }
        let again = self.shared.wait(exit);
        self.busy();
        again
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Другое имя — вторая запись автозапуска у тех, кто включил его в 3.2.0.
    #[test]
    fn autostart_keeps_its_name() {
        assert!(["TorrServer Boost", "TorrServer Boost Mini"].contains(&AUTOSTART));
    }

    #[test]
    fn autostart_command() {
        let c = |d: &str| command(Path::new(r"C:\Мои программы\torrserver.exe"), Path::new(d)).unwrap();
        assert_eq!(c(r"D:\ts data"), r#""C:\Мои программы\torrserver.exe" --tray --path "D:\ts data""#);
        assert_eq!(c(r"D:\"), r#""C:\Мои программы\torrserver.exe" --tray --path "D:\.""#);
    }

    #[test]
    fn stopped_from_the_menu() {
        use std::sync::mpsc::channel;
        let s = |rest| Shared { now: Mutex::new(Now::Rests), rest: AtomicBool::new(rest), page: AtomicBool::new(false) };
        let (tx, rx) = channel();
        assert!(!s(false).wait(&rx), "остановили не из меню — выходим");
        let sh = s(true);
        tx.send(Exit::Ports).unwrap();
        tx.send(Exit::Restart).unwrap();
        assert!(sh.wait(&rx) && !sh.wait(&rx), "после запуска обычная остановка — снова выход");
        // «Остановить», потом «Выйти» или выключение компьютера
        let sh = Arc::new(s(true));
        let t = std::thread::spawn({
            let sh = sh.clone();
            move || sh.wait(&rx)
        });
        sh.leave();
        let _ = tx.send(Exit::Stop); // поток мог уже выйти сам и закрыть канал
        assert!(!t.join().unwrap());
        // программу запустили ещё раз
        let (tx, rx) = channel();
        let sh = s(true);
        sh.knock(&tx);
        assert!(sh.page.load(Acquire) && sh.wait(&rx));
        *sh.now() = Now::Busy;
        sh.knock(&tx);
        assert!(rx.try_recv().is_err(), "и так запускается");
    }

    /// Чего сейчас сделать нельзя, выбрать нельзя; выйти можно всегда.
    #[test]
    fn menu_follows_the_server() {
        let ids = |n: &Now| view(n, "ru", false).items.iter().filter(|i| i.enabled).map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(&Now::Works("http://127.0.0.1:8090/".into())), [PAGE, STOP, AUTO, QUIT]);
        assert_eq!(ids(&Now::Rests), [START, AUTO, QUIT]);
        assert_eq!(ids(&Now::Busy), [AUTO, QUIT]);
        for (lang, auto) in [("ru", true), ("en", false)] {
            let v = view(&Now::Rests, lang, auto);
            assert!(v.items[0].id == PAGE && v.items.iter().any(|i| i.checked) == auto);
        }
    }
}
