//! Запуск чужих программ.

use crate::os;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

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
