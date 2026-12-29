//! Запись файлов целиком и память машины.

use crate::os;
use std::fs::{self, File, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Создаёт новый файл, который видит только владелец: в файлах сервера бывают пароли.
pub fn create_private(path: &Path) -> io::Result<File> {
    os::create_private(path)
}

/// Оставляет файлу прежнего владельца: в Docker сервер работает от root, а файл правит человек.
/// Не вышло — не беда: права от этого шире не становятся.
pub fn same_owner(path: &Path, like: &Metadata) {
    os::same_owner(path, like);
}

/// Закрывает файл от всех, кроме владельца; в Windows — ещё системы и администраторов. Где диск прав не хранит, Windows
/// оставляет файл как есть, об этом — строка в журнале.
pub fn only_owner(path: &Path) -> io::Result<()> {
    os::only_owner(path)
}

/// По чему узнать папку: если на её место подключили другой диск или отключили этот, путь остался
/// прежним, а место другое.
pub fn place(m: &Metadata) -> (u64, u64) {
    os::place(m)
}

/// Сколько памяти доступно процессу: вся память машины или предел контейнера либо службы,
/// смотря что меньше. 32-битной программе больше 3 ГБ не адресовать, сколько бы их ни стояло.
pub fn memory() -> Option<u64> {
    let all = os::memory();
    if cfg!(target_pointer_width = "32") { Some(all.map_or(3 << 30, |m| m.min(3 << 30))) } else { all }
}

/// Объём диска, на котором лежит папка.
pub fn disk_size(dir: &Path) -> Option<u64> {
    os::disk_size(dir)
}

/// Сколько байт ещё можно записать в папку: место, которое диск бережёт для администратора, не в счёт.
pub fn free(dir: &Path) -> Option<u64> {
    os::free(dir)
}

/// Когда включили систему, секунды от 1970 года; 0 — неизвестно.
pub fn booted() -> u64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    os::uptime().and_then(|up| now.checked_sub(up)).map_or(0, |d| d.as_secs())
}

/// Записывает файл целиком или не трогает прежний, что бы ни случилось посередине, вплоть до
/// выключения питания. Права и владелец остаются прежними, у нового файла — 0600.
pub fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    put(path, data, false)
}

/// То же для файла с паролями или ключом. В Windows обычный новый файл видят все, кому видна папка, а этот — нет.
pub fn save_secret(path: &Path, data: &[u8]) -> io::Result<()> {
    put(path, data, true)
}

fn put(path: &Path, data: &[u8], secret: bool) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = fs::remove_file(&tmp);
    let r = write(path, &tmp, data, secret);
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn write(path: &Path, tmp: &Path, data: &[u8], secret: bool) -> io::Result<()> {
    let mut f = create_private(tmp)?;
    if secret {
        only_owner(tmp)?; // раньше, чем в нём появятся данные
    }
    f.write_all(data)?;
    if let Ok(old) = fs::metadata(path) {
        same_owner(tmp, &old);
        fs::set_permissions(tmp, old.permissions())?;
    }
    f.sync_all()?;
    drop(f);
    fs::rename(tmp, path)?;
    sync_dir(path);
    Ok(())
}

/// Создаёт папку, которая переживёт выключение питания.
pub fn create_dir(path: &Path) -> io::Result<()> {
    if !path.is_dir() {
        fs::create_dir_all(path)?;
        sync_dir(path);
    }
    Ok(())
}

/// Удаляет файл так, чтобы после выключения питания он не вернулся. Нет файла — не ошибка.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => {
            sync_dir(path);
            Ok(())
        }
    }
}

/// Переименование и удаление переживают выключение питания только вместе с папкой. Windows папку
/// открыть не даёт, там это делает сама файловая система.
fn sync_dir(path: &Path) {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_whole() {
        let dir = std::env::temp_dir().join(format!("ts-files-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a");
        fs::write(dir.join("a.tmp"), "остаток после сбоя").unwrap();
        for text in ["раз", "два"] {
            for save in [save, save_secret] {
                save(&path, text.as_bytes()).unwrap();
                assert_eq!(fs::read_to_string(&path).unwrap(), text);
            }
        }
        assert!(!dir.join("a.tmp").exists());
        assert!(save(&dir.join("нет/a"), b"").is_err());
        remove(&path).unwrap();
        remove(&path).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn knows_when_the_system_started() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert!((1_600_000_000..=now).contains(&booted()), "{}", booted());
    }

    #[test]
    fn knows_memory() {
        assert!(memory().unwrap() > 64 << 20);
    }
}
