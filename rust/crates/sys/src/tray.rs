//! Значок программы рядом с часами Windows и запуск при входе. В остальных системах их нет: [`HAS`] — `false`,
//! а всё остальное ничего не делает.

use std::io;

#[cfg(windows)]
#[path = "tray/windows.rs"]
mod os;
#[cfg(not(windows))]
#[path = "tray/none.rs"]
mod os;

pub use os::HAS;

/// Строка меню. Пустой текст — черта.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    /// Что передать в `act`; 0 — ничего.
    pub id: u16,
    pub text: String,
    pub enabled: bool,
    /// Галочка.
    pub checked: bool,
}

/// Подсказка у значка и меню. Первая строка меню срабатывает и по щелчку на самом значке.
pub struct View {
    pub tip: String,
    pub items: Vec<Item>,
}

/// Значок. Пока он жив, выключение компьютера, выход из Windows и `taskkill` приходят в [`crate::stop_signal`].
/// Одного на программу достаточно, второй не заводить.
pub struct Tray(os::Tray);

impl Tray {
    /// `key` отличает эту копию программы от запущенной с другой папкой, см. [`knock`]. `view` и `act` зовёт поток значка.
    pub fn new(key: &str, view: impl Fn() -> View + Send + 'static, act: impl Fn(u16) + Send + 'static) -> io::Result<Tray> {
        os::Tray::new(key, Box::new(view), Box::new(act)).map(Tray)
    }

    /// Подсказка могла измениться.
    pub fn refresh(&self) {
        self.0.refresh();
    }
}

/// Это `act` получает вместо номера строки, когда человек запустил программу ещё раз.
pub const KNOCK: u16 = u16::MAX;

/// Говорит копии программы с таким же `key`, что её запустили ещё раз: у неё сработает [`KNOCK`]. `false` — такой копии нет.
pub fn knock(key: &str) -> bool {
    os::knock(key)
}

/// Программу запустили двойным щелчком: чёрное окно открыто только ради неё, и пишем мы в него.
pub fn clicked() -> bool {
    os::clicked()
}

/// Отпускает чёрное окно; открытое ради нас закроется.
pub fn hide_console() {
    os::hide_console();
}

/// Окно с сообщением; ждёт, пока его закроют.
pub fn alert(title: &str, text: &str) {
    os::alert(title, text);
}

/// На каком языке Windows говорит с человеком: `ru-RU`.
pub fn language() -> String {
    os::language()
}

/// Запускается ли при входе в Windows именно эта команда. Выключенное в диспетчере задач — не запускается.
pub fn autostart(name: &str, command: &str) -> bool {
    os::autostart(name, command)
}

/// Записывает команду в автозапуск этого пользователя или убирает её оттуда. Права администратора не нужны.
pub fn set_autostart(name: &str, command: Option<&str>) -> io::Result<()> {
    os::set_autostart(name, command)
}
