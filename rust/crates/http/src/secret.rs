//! Место для шифрования. Само оно живёт в модуле `https`: без него программе хватает этих двух договоров.

use std::io;
use std::net::{SocketAddr, TcpStream};

/// Первый байт любого соединения TLS. С него не начинается ни один запрос HTTP.
pub(crate) const HELLO: u8 = 0x16;

pub trait Cipher: Send + Sync {
    /// Начинает шифрование с тем, кто пришёл с адреса `from`. В сеть здесь не ходить: ещё идёт приём.
    fn begin(&self, from: SocketAddr) -> io::Result<Box<dyn Secret>>;
}

/// Шифрование одного соединения.
pub trait Secret: Send {
    /// Читает из сети не больше одного раза. `Interrupted` — пришло служебное, данных ещё нет.
    fn read(&mut self, s: &TcpStream, b: &mut [u8]) -> io::Result<usize>;

    /// Отправляет всё.
    fn write(&mut self, s: &TcpStream, b: &[u8]) -> io::Result<()>;

    /// Прощается: по этому клиент отличает конец ответа от обрыва.
    fn end(&mut self, s: &TcpStream);
}
