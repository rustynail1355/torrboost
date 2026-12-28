use std::ffi::CString;
use std::fs::File;
use std::io::{self, IoSlice, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::*};

const DEVICE: &str = "/dev/fuse";
const NAME: &str = "torrserver-fuse";
const TYPE: &str = "fuse.torrserver";
/// Помощник, который подключает папку обычному пользователю: у него самого такого права нет.
const HELPERS: [&str; 2] = ["fusermount3", "fusermount"];

pub struct Mount {
    dev: File,
    /// Запись сюда будит поток, который ждёт запросов.
    wake: (UnixStream, UnixStream),
    path: PathBuf,
    owner: (u32, u32),
    /// Номер подключения, по которому отличаем свою папку от чужой на том же месте.
    id: Option<String>,
    /// Система сказала, что папку отключили: её номер мог достаться другой.
    gone: AtomicBool,
}

impl Mount {
    pub fn new(path: &Path) -> Result<(Mount, bool), String> {
        let at = path.display();
        let path = std::path::absolute(path).map_err(|e| format!("папка {at}: {e}"))?;
        // Осталась от сервера, который не успел её отключить.
        let dead = std::fs::metadata(&path).is_err_and(|e| e.raw_os_error() == Some(libc::ENOTCONN));
        // В списке подключений путь настоящий: без ссылок, `..` и слеша в конце.
        let real = path.parent().and_then(|p| Some(p.canonicalize().ok()?.join(path.file_name()?)));
        if let Some(real) = real.filter(|p| dead && top(p).is_some_and(|(_, kind)| kind == TYPE)) {
            detach(&real);
        }
        std::fs::create_dir_all(&path).map_err(|e| format!("папка {at} не создана: {e}"))?;
        // Дальше держимся за саму папку, а не за имя: его между проверкой и подключением могли бы
        // подменить ссылкой на чужую.
        let full = path.canonicalize().map_err(|e| format!("папка {at}: {e}"))?;
        let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_DIRECTORY;
        let dir = File::options().read(true).custom_flags(flags).open(&full).map_err(|e| format!("папка {at} не открылась: {e}"))?;
        let dir_path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
        let path = std::fs::read_link(&dir_path).map_err(|e| format!("папка {at}: {e}"))?;
        let mut inside = std::fs::read_dir(&dir_path).map_err(|e| format!("папка {at} не открылась: {e}"))?;
        if inside.next().is_some() {
            return Err(format!("папка {at} не пустая: раздачи закрыли бы её файлы"));
        }
        let wake = UnixStream::pair().map_err(|e| e.to_string())?;
        let owner = unsafe { (libc::getuid(), libc::getgid()) };
        let (dev, all) = connect(&dir_path, &path, owner).map_err(|e| format!("папка {at} не подключена: {e}"))?;
        let id = top(&path).filter(|(_, kind)| kind == TYPE).map(|(id, _)| id);
        let m = Mount { dev, wake, path, owner, id, gone: AtomicBool::new(false) };
        // Дальше ждём через poll: чтение не должно зависнуть, если запрос успели отменить.
        if unsafe { libc::fcntl(m.dev.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } != 0 {
            let e = io::Error::last_os_error();
            m.stop();
            return Err(e.to_string());
        }
        Ok((m, all))
    }

    pub fn next(&self, buf: &mut [u8]) -> io::Result<Option<usize>> {
        loop {
            let one = |fd: RawFd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let mut fds = [one(self.dev.as_raw_fd()), one(self.wake.0.as_raw_fd())];
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                match io::Error::last_os_error() {
                    e if e.kind() == io::ErrorKind::Interrupted => continue,
                    e => return Err(e),
                }
            }
            if fds[1].revents != 0 {
                return Ok(None);
            }
            match (&self.dev).read(buf) {
                Ok(n) => return Ok(Some(n)),
                Err(e) => match e.raw_os_error() {
                    // ENOENT — запрос отменили раньше, чем мы его прочитали.
                    Some(libc::EINTR | libc::EAGAIN | libc::ENOENT) => {}
                    Some(libc::ENODEV) => {
                        self.gone.store(true, Release);
                        return Ok(None);
                    }
                    _ => return Err(e),
                },
            }
        }
    }

    pub fn send(&self, parts: &[IoSlice]) -> io::Result<()> {
        (&self.dev).write_vectored(parts).map(drop)
    }

    pub fn stop(&self) {
        // Нашу могли отключить без нас, а на её место подключить чужую.
        let ours = |(id, kind)| kind == TYPE && Some(id) == self.id;
        if !self.gone.load(Acquire) && top(&self.path).is_some_and(ours) {
            detach(&self.path);
        }
        let _ = (&self.wake.1).write(&[1]);
    }

    pub fn owner(&self) -> (u32, u32) {
        self.owner
    }
}

/// Номер и вид того, что подключено к папке последним. Самой папки не касается: наша ответила бы
/// только после запуска.
fn top(path: &Path) -> Option<(String, String)> {
    // Имена чужих дисков бывают и не в UTF-8.
    top_in(&String::from_utf8_lossy(&std::fs::read("/proc/self/mountinfo").ok()?), path)
}

fn top_in(info: &str, path: &Path) -> Option<(String, String)> {
    let want = path.to_string_lossy();
    info.lines().rev().find_map(|l| {
        let (left, right) = l.split_once(" - ")?;
        let mut left = left.split(' ');
        let id = left.next()?;
        (String::from_utf8_lossy(&plain(left.nth(3)?)) == want).then(|| (id.into(), right.split(' ').next().unwrap_or_default().into()))
    })
}

/// Пробел и ещё три знака в путях записаны там восьмеричным числом: `\\040`.
fn plain(s: &str) -> Vec<u8> {
    let (b, mut out, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        let code = (b[i] == b'\\').then(|| s.get(i + 1..i + 4)).flatten().and_then(|d| u8::from_str_radix(d, 8).ok());
        out.push(code.unwrap_or(b[i]));
        i += if code.is_some() { 4 } else { 1 };
    }
    out
}

/// Помощник по полному пути и без наших переменных окружения: в них бывают ключи.
fn command(name: &str) -> io::Result<Command> {
    let dirs = std::env::var_os("PATH").unwrap_or("/usr/bin:/bin".into());
    let full = std::env::split_paths(&dirs).filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|p| p.is_file());
    let mut c = Command::new(full.ok_or(io::ErrorKind::NotFound)?);
    c.env_clear().env("PATH", dirs).stdin(Stdio::null());
    Ok(c)
}

fn detach(path: &Path) {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return };
    if unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) } == 0 {
        return;
    }
    for name in HELPERS {
        let done = command(name).and_then(|mut c| c.args(["-u", "-z", "--"]).arg(path).output());
        if done.is_ok_and(|o| o.status.success()) {
            return;
        }
    }
}

/// Сначала своими силами, как можно root, и только потом через помощника.
fn connect(dir: &Path, path: &Path, owner: (u32, u32)) -> Result<(File, bool), String> {
    let own = mount(dir, owner);
    if let Ok(f) = own {
        return Ok((f, true));
    }
    let own = own.map(drop).unwrap_err();
    let docker = format!("контейнеру Docker нужны --device {DEVICE}, --cap-add SYS_ADMIN и --security-opt apparmor=unconfined");
    let mut why = match own.raw_os_error() {
        Some(libc::ENOENT | libc::ENODEV) => return Err(format!("нет {DEVICE}; {docker}")),
        Some(libc::EPERM | libc::EACCES) => format!("нет права: установите пакет fuse3 или запустите сервер от root; {docker}"),
        _ => own.to_string(),
    };
    // Показывать папку другим помощник разрешает, только если в /etc/fuse.conf есть user_allow_other.
    for all in [true, false] {
        for name in HELPERS {
            match helper(name, path, all) {
                Ok(f) => return Ok((f, all)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => why = format!("{name}: {e}"),
            }
        }
    }
    Err(why)
}

fn mount(path: &Path, (uid, gid): (u32, u32)) -> io::Result<File> {
    let dev = File::options().read(true).write(true).open(DEVICE)?;
    let text = |s: String| CString::new(s).map_err(io::Error::other);
    let set = text(format!("fd={},rootmode=40000,user_id={uid},group_id={gid},allow_other", dev.as_raw_fd()))?;
    let (path, name, kind) = (CString::new(path.as_os_str().as_bytes())?, text(NAME.into())?, text(TYPE.into())?);
    let flags = libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV;
    let r = unsafe { libc::mount(name.as_ptr(), path.as_ptr(), kind.as_ptr(), flags, set.as_ptr() as _) };
    if r == 0 { Ok(dev) } else { Err(io::Error::last_os_error()) }
}

/// Помощник подключает папку сам и присылает открытое устройство через сокет.
fn helper(name: &str, path: &Path, all: bool) -> io::Result<File> {
    let (own, his) = UnixStream::pair()?;
    let fd = his.as_raw_fd();
    let mut set = format!("ro,nosuid,nodev,fsname={NAME},subtype=torrserver");
    if all {
        set += ",allow_other";
    }
    let mut c = command(name)?;
    c.args(["-o", &set, "--"]).arg(path).env("_FUSE_COMMFD", fd.to_string()).stdout(Stdio::null());
    c.stderr(Stdio::piped());
    // Сокет должен пережить запуск другой программы, но только этой.
    unsafe {
        c.pre_exec(move || if libc::fcntl(fd, libc::F_SETFD, 0) == 0 { Ok(()) } else { Err(io::Error::last_os_error()) });
    }
    let child = c.spawn()?;
    drop(his);
    let got = receive(&own);
    let out = child.wait_with_output()?;
    match got? {
        Some(fd) if out.status.success() => Ok(File::from(fd)),
        _ => {
            let why = String::from_utf8_lossy(&out.stderr);
            Err(io::Error::other(why.lines().next().unwrap_or("папка не подключена").trim().to_string()))
        }
    }
}

/// Файл, присланный через сокет. `None` — помощник закрыл его, ничего не прислав.
fn receive(s: &UnixStream) -> io::Result<Option<OwnedFd>> {
    let mut byte = [0u8; 1];
    let mut iov = libc::iovec { iov_base: byte.as_mut_ptr() as _, iov_len: 1 };
    let mut room = [0u64; 8]; // u64 — ради выравнивания
    let mut m: libc::msghdr = unsafe { std::mem::zeroed() };
    (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
    (m.msg_control, m.msg_controllen) = (room.as_mut_ptr() as _, size_of_val(&room) as _);
    loop {
        if unsafe { libc::recvmsg(s.as_raw_fd(), &mut m, libc::MSG_CMSG_CLOEXEC) } >= 0 {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    unsafe {
        let h = libc::CMSG_FIRSTHDR(&m);
        if h.is_null() || (*h).cmsg_level != libc::SOL_SOCKET || (*h).cmsg_type != libc::SCM_RIGHTS {
            return Ok(None);
        }
        let fd = std::ptr::read_unaligned(libc::CMSG_DATA(h) as *const RawFd);
        Ok(Some(OwnedFd::from_raw_fd(fd)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_folder_is_refused() {
        let dir = std::env::temp_dir().join(format!("ts-fuse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "1").unwrap();
        assert!(Mount::new(&dir).err().unwrap().contains("не пустая"));
        assert!(Mount::new(&dir.join("a")).is_err()); // не папка
        assert!(dir.join("a").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn knows_whose_folder_it_is() {
        let info = "36 35 98:0 /m1 /mnt/a\\040b\\134 rw - ext3 /dev/r rw\n40 35 0:5 / /mnt/a\\040b\\134 ro shared:1 - fuse.torrserver x ro\n41 35 0:6 / /mnt ro - tmpfs x ro\n";
        let top = |p: &str| top_in(info, Path::new(p));
        assert_eq!(top("/mnt/a b\\"), Some(("40".into(), TYPE.into())));
        assert_eq!((top("/mnt").unwrap().0, top("/нет")), ("41".into(), None));
    }

    #[test]
    fn file_comes_through_socket() {
        let (a, b) = UnixStream::pair().unwrap();
        let f = File::open("/dev/null").unwrap();
        let mut byte = 0u8;
        let mut iov = libc::iovec { iov_base: &mut byte as *mut u8 as _, iov_len: 1 };
        let mut room = [0u64; 8];
        unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            (m.msg_iov, m.msg_iovlen) = (&mut iov, 1);
            (m.msg_control, m.msg_controllen) = (room.as_mut_ptr() as _, libc::CMSG_SPACE(4) as _);
            let h = libc::CMSG_FIRSTHDR(&m);
            ((*h).cmsg_level, (*h).cmsg_type, (*h).cmsg_len) = (libc::SOL_SOCKET, libc::SCM_RIGHTS, libc::CMSG_LEN(4) as _);
            std::ptr::write_unaligned(libc::CMSG_DATA(h) as *mut RawFd, f.as_raw_fd());
            assert_eq!(libc::sendmsg(a.as_raw_fd(), &m, 0), 1);
        }
        let got = receive(&b).unwrap().unwrap();
        assert!(got.as_raw_fd() != f.as_raw_fd() && File::from(got).metadata().is_ok());
        drop(a);
        assert!(receive(&b).unwrap().is_none());
    }
}
