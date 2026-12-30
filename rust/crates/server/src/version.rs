//! Единственное место, где написано, кто мы и какой версии. Правила номеров — `README.md`.

/// Чистый номер X.Y.Z из `Cargo.toml` рабочего пространства: его же берут пакеты и Docker-образ.
const NUMBER: &str = env!("CARGO_PKG_VERSION");

/// Имя программы: Mini — та же программа без необязательных модулей.
pub const NAME: &str = if cfg!(feature = "full") { "TorrBoost" } else { "TorrBoost Mini" };

/// Имя до 3.3.0. Его ещё печатает `--version`: кнопка обновления и `install.sh` из 3.2.0 другую программу не примут.
/// Под ним же записан автозапуск в Windows, см. `tray.rs`. Как перейти на новое — `docs/update.md`, «Смена имени».
pub const OLD_NAME: &str = if cfg!(feature = "full") { "TorrServer Boost" } else { "TorrServer Boost Mini" };

/// Наша настоящая версия: журнал, `--version`, веб-страница. Рабочая сборка дополняет номер:
/// `3.0.0-dev+4046ad99`.
pub const VERSION: &str = match option_env!("TS_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// Ответ `/echo`. Только цифры: на словах и хвостах падает дополнение TSC для Kodi. Старые
/// приложения открывают часть возможностей, лишь увидев обычный TorrServer: для них настройка.
pub fn echo(as_torrserver: bool) -> &'static str {
    if as_torrserver { "MatriX.152" } else { NUMBER }
}
