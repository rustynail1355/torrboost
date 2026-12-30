use std::fs::{File, Metadata};
use std::io;
use std::net::TcpStream;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{Receiver, channel};

// У 32-битного Android место в файле по умолчанию 32 бита, а длинное — у отдельных функций.
#[cfg(target_os = "android")]
mod wide {
    pub use libc::{off64_t as off_t, sendfile64 as sendfile};
    unsafe extern "C" {
        // В libc этого объявления нет, в системе функция есть с Android 7.
        #[link_name = "pwritev64"]
        pub fn pwritev(fd: libc::c_int, iov: *const libc::iovec, count: libc::c_int, offset: off_t) -> libc::ssize_t;
    }
}
#[cfg(not(target_os = "android"))]
use libc as wide;

// Иначе фильмы больше 2 ГБ отдавались бы с неверного места.
const _: () = assert!(size_of::<wide::off_t>() == 8);

/// Спать ли компьютеру, здесь решает не сервер.
pub fn awake(_: bool) -> bool {
    false
}

/// Сколько процессоры простаивали и сколько прошло всего. Работа с пониженным приоритетом уступает нам — это простой.
pub fn cpu() -> Option<(u64, u64)> {
    let s = std::fs::read_to_string("/proc/stat").ok()?;
    let v: Vec<u64> = s.lines().next()?.strip_prefix("cpu ")?.split_whitespace().take(8).filter_map(|x| x.parse().ok()).collect();
    (v.len() >= 5).then(|| (v[1] + v[3] + v[4], v.iter().sum()))
}

pub fn sparse(_: &File) {}

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.read_at(buf, at)
}

pub fn send_file(s: &TcpStream, f: &File, at: u64, len: usize) -> io::Result<()> {
    let (mut off, mut left) = (at as wide::off_t, len);
    while left > 0 {
        let n = unsafe { wide::sendfile(s.as_raw_fd(), f.as_raw_fd(), &mut off, left) };
        if n > 0 {
            left -= n as usize;
            continue;
        }
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => {}
            // Файловая система не умеет sendfile.
            Some(libc::EINVAL | libc::ENOSYS) => return super::copy(s, f, off as u64, left),
            _ => return Err(e),
        }
    }
    Ok(())
}

/// `shutdown` здесь прерывает и начатое.
pub fn wake(_: &TcpStream) {}

pub fn same_file(a: &Path, b: &Path) -> bool {
    let id = |p: &Path| std::fs::metadata(p).ok().map(|m| (m.dev(), m.ino()));
    id(a).is_some_and(|a| id(b) == Some(a))
}

pub fn hosts_file() -> std::path::PathBuf {
    "/etc/hosts".into()
}

pub fn plain_name(_: &str) -> bool {
    true
}

static PIPE: AtomicI32 = AtomicI32::new(-1);

/// Не `SIG_IGN`: его унаследовали бы запущенные нами программы.
extern "C" fn nothing(_: libc::c_int) {}

extern "C" fn on_signal(_: libc::c_int) {
    // В обработчике сигнала можно только то, что не берёт замков: одна запись в трубу.
    unsafe { libc::write(PIPE.load(Ordering::Relaxed), [1u8].as_ptr() as _, 1) };
}

pub fn raise_file_limit() -> Option<u64> {
    let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } != 0 {
        return None;
    }
    let was = std::mem::replace(&mut l.rlim_cur, l.rlim_max);
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &l) } != 0 {
        return Some(was as _); // остаёмся с прежним
    }
    Some(l.rlim_cur as _)
}

pub fn browser(url: &str) -> Option<std::process::Command> {
    let mut c = std::process::Command::new(crate::find_program("xdg-open")?);
    c.arg(url);
    Some(c)
}

pub fn stop_signal() -> io::Result<Receiver<bool>> {
    let mut fds = [0; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    PIPE.store(fds[1], Ordering::Relaxed);
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // Закрыли окно терминала — это не просьба остановиться, как и у TorrServer.
        let h = if sig == libc::SIGHUP { nothing } else { on_signal } as extern "C" fn(libc::c_int);
        if unsafe { libc::signal(sig, h as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    let (tx, rx) = channel();
    std::thread::Builder::new().name("signal".into()).stack_size(64 << 10).spawn(move || {
        let mut b = [0u8; 1];
        loop {
            let n = unsafe { libc::read(fds[0], b.as_mut_ptr() as _, 1) };
            if n == 1 && tx.send(false).is_err() || n == 0 {
                return;
            }
        }
    })?;
    Ok(rx)
}

pub fn write_at(f: &File, parts: &[io::IoSlice], mut at: u64) -> io::Result<()> {
    for part in parts.chunks(512) {
        let len: usize = part.iter().map(|p| p.len()).sum();
        // IoSlice по устройству — то же, что iovec: это обещает стандартная библиотека.
        let n = unsafe { wide::pwritev(f.as_raw_fd(), part.as_ptr() as _, part.len() as i32, at as wide::off_t) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        // Записалось не всё (кончается место): остаток — по одному, там и будет ошибка.
        let mut skip = n as usize;
        if skip < len {
            let mut to = at;
            for p in part {
                let k = skip.min(p.len());
                f.write_all_at(&p[k..], to + k as u64)?;
                (skip, to) = (skip - k, to + p.len() as u64);
            }
        }
        at += len as u64;
    }
    Ok(())
}

/// На сколько секунд местное время в этот миг опережает Гринвич.
#[allow(deprecated)] // musl: libc собирается сменить размер time_t, нам он не важен
pub fn utc_offset(t: u64) -> i32 {
    let (t, mut tm) = (t as libc::time_t, unsafe { std::mem::zeroed::<libc::tm>() });
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() { 0 } else { tm.tm_gmtoff as i32 }
}

pub fn random(b: &mut [u8]) {
    use std::io::Read;
    // Не getrandom: на старых Android её нет. Файл открыт один раз, при запуске: потом открытых
    // файлов может и не хватить, а случайные числа нужны каждому соединению.
    static FILE: std::sync::OnceLock<File> = std::sync::OnceLock::new();
    let mut f = FILE.get_or_init(|| File::open("/dev/urandom").expect("/dev/urandom"));
    f.read_exact(b).expect("/dev/urandom");
}

pub fn create_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)
}

pub fn append_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(path)
}

pub fn same_owner(path: &Path, like: &Metadata) {
    let _ = std::os::unix::fs::chown(path, Some(like.uid()), Some(like.gid()));
}

pub fn only_owner(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut p = std::fs::metadata(path)?.permissions();
    if p.mode() & 0o077 == 0 {
        return Ok(());
    }
    p.set_mode(0o600);
    std::fs::set_permissions(path, p)
}

/// Сколько работает система, вместе со сном.
pub fn uptime() -> Option<std::time::Duration> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut t: libc::timespec = unsafe { std::mem::zeroed() };
    (unsafe { libc::clock_gettime(CLOCK, &mut t) } == 0).then(|| std::time::Duration::from_secs(t.tv_sec as u64))
}

pub fn free(dir: &Path) -> Option<u64> {
    space(dir).map(|s| s.0)
}

pub fn disk_size(dir: &Path) -> Option<u64> {
    space(dir).map(|s| s.1)
}

/// Сколько ещё можно записать и сколько всего.
fn space(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // Ширина этих чисел в разных системах своя.
    #[allow(clippy::unnecessary_cast)]
    (unsafe { libc::statvfs(path.as_ptr(), &mut s) } == 0)
        .then(|| (s.f_bavail as u64 * s.f_frsize as u64, s.f_blocks as u64 * s.f_frsize as u64))
}

pub fn memory() -> Option<u64> {
    memory_at(Path::new("/"))
}

fn memory_at(root: &Path) -> Option<u64> {
    let read = |p: &str| std::fs::read_to_string(root.join(p)).unwrap_or_default();
    let mut found: Vec<u64> = vec![];
    for l in read("proc/meminfo").lines() {
        if let Some(kb) = l.strip_prefix("MemTotal:").and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok()) {
            found.push(kb << 10);
        }
    }
    // Пределы контейнера и службы systemd: своя группа и все над ней, cgroup v2 и v1.
    let mut limits = vec!["sys/fs/cgroup/memory.max".to_string(), "sys/fs/cgroup/memory/memory.limit_in_bytes".into()];
    for l in read("proc/self/cgroup").lines() {
        let mut f = l.splitn(3, ':').skip(1);
        let (Some("" | "memory"), Some(dir)) = (f.next(), f.next()) else { continue };
        let mut dir = dir.trim_matches('/');
        while !dir.is_empty() && !dir.split('/').any(|d| d == "..") {
            limits.push(format!("sys/fs/cgroup/{dir}/memory.max"));
            limits.push(format!("sys/fs/cgroup/memory/{dir}/memory.limit_in_bytes"));
            dir = dir.rsplit_once('/').map_or("", |(up, _)| up);
        }
    }
    found.extend(limits.iter().filter_map(|p| read(p).trim().parse::<u64>().ok()).filter(|&n| n > 0));
    found.into_iter().min()
}

pub fn place(m: &Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

/// Файл, который можно запустить.
pub fn runs(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
}

pub fn no_window(_: &mut std::process::Command) {}

pub fn calm(c: &std::process::Child) {
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, c.id() as _, 5);
    }
}

/// Считается своя память программы вместе со стеками потоков, но без кода библиотек: у обычного
/// ffprobe их больше сотни мегабайт.
pub fn limit_memory(c: &mut std::process::Command, bytes: u64) {
    let l = libc::rlimit { rlim_cur: bytes as _, rlim_max: bytes as _ };
    let set = move || if unsafe { libc::setrlimit(libc::RLIMIT_DATA, &l) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    // Между fork и запуском программы можно только то, что не берёт замков: один вызов системы.
    unsafe { std::os::unix::process::CommandExt::pre_exec(c, set) };
}

/// `None` — решает проба записи.
pub fn seat(exe: &Path) -> Option<crate::Seat> {
    if cfg!(target_os = "android") && exe.extension().is_some_and(|e| e == "so") {
        return Some(crate::Seat::App);
    }
    // Переменную задаёт наш образ; два файла — Docker и Podman.
    if std::env::var_os("TS_CONF_PATH").is_some() || ["/.dockerenv", "/run/.containerenv"].iter().any(|f| Path::new(f).exists()) {
        return Some(crate::Seat::Container);
    }
    exe.starts_with("/opt/torrserver-boost").then_some(crate::Seat::Script)
}

pub fn replace_program(exe: &Path, new: &Path, prev: &Path) -> Result<(), (PathBuf, io::Error)> {
    let at = |p: &Path| {
        let p = p.to_path_buf();
        move |e| (p, e)
    };
    std::fs::metadata(new).map_err(at(new))?;
    match std::fs::remove_file(prev) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(at(prev)(e)),
        _ => {}
    }
    // Вторых имён у файла на FAT и exFAT не бывает.
    std::fs::hard_link(exe, prev).or_else(|_| std::fs::copy(exe, prev).map(drop)).map_err(at(prev))?;
    std::fs::rename(new, exe).map_err(at(exe))
}

pub fn hand_over(mut c: std::process::Command, _: bool) -> io::Error {
    let e = std::os::unix::process::CommandExt::exec(&mut c);
    // Перед заменой std вернула закрытому соединению право убить процесс, а мы работаем дальше.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_IGN) };
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_limit() {
        let max = raise_file_limit().unwrap();
        // На единицу меньше: соседним тестам предел нужен.
        let less = libc::rlimit { rlim_cur: (max - 1) as _, rlim_max: max as _ };
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &less) }, 0);
        assert_eq!(raise_file_limit(), Some(max));
        let mut now = less;
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut now) }, 0);
        assert_eq!(now.rlim_cur, now.rlim_max);
    }

    #[test]
    fn memory_limits() {
        let root = std::env::temp_dir().join(format!("ts-mem-{}", std::process::id()));
        let put = |name: &str, text: &str| {
            let p = root.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        assert_eq!(memory_at(&root), None);
        put("proc/meminfo", "MemTotal: 8000000 kB\nMemAvailable: 4000000 kB\n");
        put("sys/fs/cgroup/memory.max", "max\n");
        assert_eq!(memory_at(&root), Some(8000000 << 10));
        put("proc/self/cgroup", "0::/system.slice/ts.service\n");
        put("sys/fs/cgroup/system.slice/memory.max", "3000000000\n");
        put("sys/fs/cgroup/system.slice/ts.service/memory.max", "max\n");
        assert_eq!(memory_at(&root), Some(3000000000));
        put("sys/fs/cgroup/memory.max", "2147483648\n");
        assert_eq!(memory_at(&root), Some(2 << 30));
        std::fs::remove_dir_all(root).unwrap();
    }
}
