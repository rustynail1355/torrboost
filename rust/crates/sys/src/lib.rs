//! Всё, что в Linux, Android и Windows делается по-разному. В остальных частях сервера
//! `cfg(unix)`, `cfg(windows)` и `libc` быть не должно: это проверяет `check.sh`.

mod awake;
mod cores;
mod priority;

pub use awake::Awake;
pub use cores::limit_cores;
pub use priority::low_priority;
use std::fs::File;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::Receiver;
use std::time::Duration;

mod files;
pub mod fuse;
pub mod lan;
pub mod log;
pub mod net;
mod program;
pub mod tray;
pub use files::{booted, create_dir, create_private, disk_size, free, memory, only_owner, place, remove, same_owner, save, save_secret};
pub use program::{Seat, calm, command, find_program, hand_over, hidden, limit_memory, replace_program, seat};

#[cfg(unix)]
#[path = "unix.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;

/// Читает с указанного места, не двигая общую позицию файла.
pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    os::read_at(f, buf, at)
}

/// Отправляет кусок файла в соединение. В Linux и Android данные идут из кэша диска сразу
/// в сеть, минуя память сервера.
pub fn send_file(s: &TcpStream, f: &File, at: u64, len: usize) -> io::Result<()> {
    os::send_file(s, f, at, len)
}

/// Пишет части подряд с указанного места одним обращением к диску, где система это умеет.
pub fn write_at(f: &File, parts: &[io::IoSlice], at: u64) -> io::Result<()> {
    os::write_at(f, parts, at)
}

/// Файл, в который пишут не по порядку: пропуски места не занимают и нулями заранее не заполняются. В Linux все файлы
/// такие; в Windows запись в конец пустого файла иначе ждала бы, пока система обнулит всё до него. Не вышло — не беда.
pub fn sparse(f: &File) {
    os::sparse(f);
}

/// Один ли это каталог или файл, даже если путей к нему два: в Docker папку подключают в несколько мест.
pub fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    os::same_file(a, b)
}

/// Простое имя файла или папки: не путь, не диск, не устройство и не поток NTFS.
pub fn plain_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0']) && os::plain_name(name)
}

/// Занятость всех процессоров вместе, считая чужие программы.
#[derive(Default)]
pub struct Cpu(Option<(u64, u64)>);

impl Cpu {
    /// Занятая доля с прошлого вызова; `None` — вызов первый или система не говорит, как Android приложениям.
    pub fn busy(&mut self) -> Option<f64> {
        let (idle, all) = os::cpu()?;
        let (was_idle, was_all) = self.0.replace((idle, all))?;
        let all = all.checked_sub(was_all).filter(|v| *v > 0)?;
        Some(1.0 - (idle.saturating_sub(was_idle) as f64 / all as f64).min(1.0))
    }
}

/// Случайные байты от системы: ключи шифрования и номера.
pub fn random(b: &mut [u8]) {
    os::random(b);
}

/// Поднимает предел открытых файлов и соединений до разрешённого системой и возвращает его. Обычно
/// он 1024, а открытая раздача держит до двух десятков: на шестидесятой не записалась бы база.
/// `None` — предела нет (Windows) или он не известен.
pub fn raise_file_limit() -> Option<u64> {
    os::raise_file_limit()
}

/// Файл `hosts`: имена, которые вписал человек. Нет его — пусто.
pub fn hosts() -> String {
    std::fs::read(os::hosts_file()).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default()
}

/// Приходит одно сообщение, когда систему или человек просит сервер завершиться. `true` — отказаться нельзя:
/// закрыли окно Windows или выключают компьютер, и через несколько секунд процесс снимут.
pub fn stop_signal() -> io::Result<Receiver<bool>> {
    os::stop_signal()
}

/// Открывает адрес в браузере этого компьютера.
pub fn open_page(url: &str) -> io::Result<()> {
    let mut c = os::browser(url).ok_or_else(|| io::Error::other("нечем открыть браузер"))?;
    // Ключам сервера в браузере делать нечего.
    for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().to_uppercase().starts_with("TS_")) {
        c.env_remove(k);
    }
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let mut child = c.spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Открывает порт. `[::]` принимает и IPv4: в Linux так по умолчанию, в Windows — нет.
pub fn listen(addr: SocketAddr) -> io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
    if addr.is_ipv6() {
        s.set_only_v6(!addr.ip().is_unspecified())?;
    }
    // В Windows этот флаг разрешил бы второму серверу занять тот же порт.
    #[cfg(unix)]
    s.set_reuse_address(true)?;
    s.bind(&addr.into())?;
    s.listen(128)?;
    Ok(s.into())
}

/// Открывает порт на всех названных адресах; пустой список — на всех, какие есть.
pub fn listen_all(ips: &[IpAddr], port: u16) -> Result<Vec<TcpListener>, String> {
    let all = [Ipv6Addr::UNSPECIFIED.into()];
    let one = |ip: &IpAddr| {
        let addr = SocketAddr::new(*ip, port);
        // Систему без IPv6 узнаём по отказу: тогда хватит IPv4.
        let l = listen(addr).or_else(|e| match ip.is_unspecified() && ip.is_ipv6() && e.kind() != io::ErrorKind::AddrInUse {
            true => listen(SocketAddr::new([0, 0, 0, 0].into(), port)),
            false => Err(e),
        });
        l.map_err(|e| format!("порт {addr} не открыт: {e}"))
    };
    if ips.is_empty() { &all } else { ips }.iter().map(one).collect()
}

/// Пропавший без прощания клиент (выключили телевизор) иначе держал бы поток вечно.
pub fn tune(s: &TcpStream) -> io::Result<()> {
    s.set_nodelay(true)?;
    let alive = socket2::TcpKeepalive::new().with_time(Duration::from_secs(60)).with_interval(Duration::from_secs(15));
    socket2::SockRef::from(s).set_tcp_keepalive(&alive)
}

/// Клиент закрыл соединение. Непрочитанные данные от него значат, что он ещё здесь.
pub fn gone(s: &TcpStream) -> bool {
    if s.set_nonblocking(true).is_err() {
        return true;
    }
    let r = s.peek(&mut [0]);
    let back = s.set_nonblocking(false);
    back.is_err() || matches!(r, Ok(0)) || matches!(r, Err(e) if e.kind() != io::ErrorKind::WouldBlock)
}

/// Обрывает соединение, которое обслуживает другой поток: тот сразу выходит из чтения и записи.
pub fn cut(s: &TcpStream) {
    let _ = s.shutdown(std::net::Shutdown::Both);
    os::wake(s);
}

/// Отправка через память: там, где система не умеет иначе.
fn copy(s: &TcpStream, f: &File, mut at: u64, mut len: usize) -> io::Result<()> {
    use std::io::Write;
    let mut buf = vec![0; len.min(256 << 10)];
    while len > 0 {
        let want = len.min(buf.len());
        let n = read_at(f, &mut buf[..want], at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        (&mut &*s).write_all(&buf[..n])?;
        at += n as u64;
        len -= n;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn pair() -> (TcpStream, TcpStream) {
        let l = listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        (a, l.accept().unwrap().0)
    }

    #[test]
    fn plain_names() {
        for n in ["a.txt", "под б", ".скрытый", "nul_.txt", "Coma.mkv", "com"] {
            assert!(plain_name(n), "{n}");
        }
        for n in ["", ".", "..", "a/b", "a\0"] {
            assert!(!plain_name(n), "{n:?}");
        }
        for n in ["C:", "a.txt:x", "cfg::$INDEX_ALLOCATION", "..\\..", "NUL", "con.txt", "com1", "cfg.", "cfg "] {
            assert_eq!(plain_name(n), cfg!(unix), "{n}");
        }
    }

    #[test]
    fn sends_exact_part() {
        let path = std::env::temp_dir().join(format!("ts-sys-{}", std::process::id()));
        let data: Vec<u8> = (0..700_000u32).map(|i| (i % 251) as u8).collect();
        File::create(&path).unwrap().write_all(&data).unwrap();
        let f = File::open(&path).unwrap();
        for send in [send_file, copy] {
            let (mut a, b) = pair();
            let t = std::thread::spawn(move || {
                let mut got = vec![];
                a.read_to_end(&mut got).unwrap();
                got
            });
            send(&b, &f, 12_345, 600_000).unwrap();
            drop(b);
            assert!(t.join().unwrap() == data[12_345..612_345]);
            let (_a, b) = pair();
            assert_eq!(send(&b, &f, 699_999, 5).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn sees_closed_client() {
        let (a, b) = pair();
        assert!(!gone(&b));
        drop(a);
        std::thread::sleep(Duration::from_millis(50));
        assert!(gone(&b));
    }

    /// Сосед ничего не читает и не шлёт, поток стоит в записи или в чтении: обрыв его отпускает.
    #[test]
    fn cut_lets_go() {
        use std::sync::atomic::{AtomicUsize, Ordering::*};
        use std::sync::mpsc::channel;
        for write in [true, false] {
            let (_a, b) = pair();
            let (mut c, sent, (tx, rx)) = (b.try_clone().unwrap(), std::sync::Arc::new(AtomicUsize::new(0)), channel());
            let n = sent.clone();
            std::thread::spawn(move || {
                let mut buf = vec![7; 1 << 20];
                tx.send(()).unwrap();
                while (if write { c.write(&buf) } else { c.read(&mut buf) }).is_ok_and(|x| x > 0) {
                    n.fetch_add(1, Release);
                }
                tx.send(()).unwrap();
            });
            rx.recv().unwrap();
            // Буферы системы заполнились: дальше запись не идёт.
            let mut was = usize::MAX;
            while std::mem::replace(&mut was, sent.load(Acquire)) != was {
                std::thread::sleep(Duration::from_millis(300));
            }
            cut(&b);
            assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok(), "поток остался ждать, запись: {write}");
        }
    }
}
