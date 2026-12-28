//! Папка, содержимое которой показывает сама программа (FUSE). Есть только в Linux; в остальных
//! системах [`Mount::new`] объясняет, почему её нет.

use std::io::{self, IoSlice};
use std::path::Path;

#[cfg(target_os = "linux")]
#[path = "fuse/linux.rs"]
mod os;
#[cfg(not(target_os = "linux"))]
#[path = "fuse/none.rs"]
mod os;

/// Подключённая папка. Запросы системы читает один поток, отвечать можно из любых.
pub struct Mount(os::Mount);

impl Mount {
    /// Подключает папку только для чтения; её нет — создаёт. Непустую не берёт: её файлы пропали
    /// бы из вида. Второе значение — видят ли папку другие пользователи компьютера.
    pub fn new(path: &Path) -> Result<(Mount, bool), String> {
        os::Mount::new(path).map(|(m, all)| (Mount(m), all))
    }

    /// Ждёт следующий запрос. `None` — папку отключили или вызван [`Mount::stop`].
    pub fn next(&self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        self.0.next(buf)
    }

    /// Отправляет один ответ целиком.
    pub fn send(&self, parts: &[IoSlice]) -> io::Result<()> {
        self.0.send(parts)
    }

    /// Убирает папку, даже если в ней открыт файл. Читающие получат ошибку, когда `Mount` уничтожат.
    pub fn stop(&self) {
        self.0.stop();
    }

    /// Чьими показывать файлы: номер пользователя и группы.
    pub fn owner(&self) -> (u32, u32) {
        self.0.owner()
    }
}
