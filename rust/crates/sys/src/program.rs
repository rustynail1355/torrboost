//! Запуск чужих программ.

use crate::os;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// Ищет программу в папках `PATH`, потом рядом с сервером. Папки берём только с полным путём: в
/// текущей могла бы лежать чужая программа с тем же именем.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let own = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_path_buf()));
    let path = std::env::var_os("PATH").unwrap_or_default();
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&path).chain(own).filter(|d| d.is_absolute()).map(|d| d.join(&file)).find(|p| os::runs(p))
}

/// Запуск без окна и без окружения сервера: в нём бывают ключи. Остаётся то, без чего программа не
/// найдёт свои библиотеки и папку для временных файлов.
pub fn command(program: &Path) -> Command {
    let mut c = Command::new(program);
    c.env_clear();
    for k in ["PATH", "LD_LIBRARY_PATH", "HOME", "TMPDIR", "TEMP", "TMP", "SystemRoot"] {
        if let Some(v) = std::env::var_os(k) {
            c.env(k, v);
        }
    }
    os::no_window(&mut c);
    c
}

/// Понижает важность запущенной программы: сервер и плеер на этом же компьютере важнее.
pub fn calm(c: &Child) {
    os::calm(c);
}

/// Больше `bytes` памяти запущенная программа не получит: лишнее система ей не даст, а сервер и соседи
/// этого не заметят. В Windows не действует.
pub fn limit_memory(c: &mut Command, bytes: u64) {
    os::limit_memory(c, bytes);
}

/// Может ли программа заменить сама себя.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seat {
    Free,
    /// В её папку серверу нельзя писать.
    Closed,
    /// Её поставил `install.sh`: программа принадлежит администратору, он и обновляет.
    Script,
    /// Образ Docker: замена пропала бы вместе с контейнером.
    Container,
    /// Внутри приложения для Android.
    App,
}

pub fn seat(exe: &Path) -> Seat {
    /// Спросить могут два запроса сразу.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    os::seat(exe).unwrap_or_else(|| {
        // Права, диск «только для чтения», запреты службы — всё это видно, только если попробовать.
        let probe = exe.with_file_name(format!(".torrserver-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
        let free = os::create_private(&probe).is_ok();
        if free && std::fs::remove_file(&probe).is_ok() { Seat::Free } else { Seat::Closed }
    })
}

/// Запуск без чёрного окна Windows: у программы со значком его нет, и новая открыла бы своё.
pub fn hidden(c: &mut Command, yes: bool) {
    if yes {
        os::no_window(c);
    }
}

/// Ставит `new` на место `exe`, прежняя программа остаётся в `prev`. Ошибка — на месте прежняя; вместе с ней файл, который
/// помешал.
pub fn replace_program(exe: &Path, new: &Path, prev: &Path) -> Result<(), (PathBuf, io::Error)> {
    os::replace_program(exe, new, prev)
}

/// Уступает место программе `c`; возвращается, только если она не запустилась. В Linux и Android она занимает этот же
/// процесс, и служба ничего не замечает. Windows так не умеет: с `stay` этот процесс ждёт её и выходит с её кодом, чтобы
/// служба или окно не решили, что сервер закончил; без `stay` — выходит сразу.
pub fn hand_over(c: Command, stay: bool) -> io::Error {
    os::hand_over(c, stay)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_only_programs() {
        assert!(find_program("нет такой программы").is_none());
        let me = std::env::current_exe().unwrap();
        let name = me.file_stem().unwrap().to_str().unwrap();
        assert_eq!(find_program(name).unwrap().file_name(), me.file_name());
        let c = command(&me);
        assert!(c.get_envs().all(|(k, _)| k != "CARGO_MANIFEST_DIR"));
    }

    /// Прежнюю программу держит другая: мешает она, а не та, что работает.
    #[cfg(windows)]
    #[test]
    fn names_the_busy_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("ts-busy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [exe, new, prev] = ["a", "a.new", "a.prev"].map(|n| dir.join(n));
        [&exe, &new, &prev].iter().for_each(|p| std::fs::write(p, "1").unwrap());
        for busy in [&prev, &exe] {
            let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(busy).unwrap();
            assert_eq!(&replace_program(&exe, &new, &prev).unwrap_err().0, busy);
            drop(held);
        }
        assert!(exe.exists() && new.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_and_returns() {
        let dir = std::env::temp_dir().join(format!("ts-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let [exe, new, prev] = ["a", "a.new", "a.prev"].map(|n| dir.join(n));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        for (p, t) in [(&exe, "1"), (&new, "2"), (&prev, "0")] {
            std::fs::write(p, t).unwrap();
        }
        replace_program(&exe, &new, &prev).unwrap();
        assert_eq!((read(&exe), read(&prev), new.exists()), ("2".into(), "1".into(), false));
        replace_program(&exe, &prev, &new).unwrap();
        assert_eq!((read(&exe), read(&new)), ("1".into(), "2".into()));
        assert!(replace_program(&exe, &dir.join("нет"), &prev).is_err() && read(&exe) == "1", "прежняя осталась на месте");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Не тест: этой программой притворяется `memory_is_limited`.
    #[test]
    #[ignore]
    fn eats() {
        assert_eq!(std::hint::black_box(vec![1u8; 300 << 20]).len(), 300 << 20);
    }

    /// Под QEMU чужой процессор запускает только сам QEMU, в Windows предела нет.
    #[test]
    fn memory_is_limited() {
        if !cfg!(target_os = "linux") || std::env::consts::ARCH != "x86_64" {
            return;
        }
        let runs = |mb: u64| {
            let mut c = command(&std::env::current_exe().unwrap());
            limit_memory(c.args(["--ignored", "--exact", "program::tests::eats"]), mb << 20);
            c.output().unwrap().status.success()
        };
        assert!(runs(600) && !runs(200));
    }
}
