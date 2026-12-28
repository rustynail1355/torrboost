use std::fs::{File, Metadata};
use std::io;
use std::net::TcpStream;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawSocket;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HANDLE, TRUE};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::IO::CancelIoEx;
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// Сколько процессоры простаивали и сколько прошло всего.
pub fn cpu() -> Option<(u64, u64)> {
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::GetSystemTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (zero, zero, zero);
    if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
        return None;
    }
    let n = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    Some((n(idle), n(kernel) + n(user))) // простой входит в kernel
}

pub fn read_at(f: &File, buf: &mut [u8], at: u64) -> io::Result<usize> {
    f.seek_read(buf, at)
}

pub fn send_file(s: &TcpStream, f: &File, at: u64, len: usize) -> io::Result<()> {
    super::copy(s, f, at, len)
}

/// Начатую отправку `shutdown` не прерывает: плеер на паузе держал бы поток, пока не дочитает. Снимаем её сами;
/// следующая вернёт ошибку, потому что соединение уже закрыто.
pub fn wake(s: &TcpStream) {
    unsafe { CancelIoEx(s.as_raw_socket() as HANDLE, std::ptr::null()) };
}

pub fn same_file(a: &Path, b: &Path) -> bool {
    a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
}

pub fn hosts_file() -> std::path::PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or(r"C:\Windows".into());
    Path::new(&root).join(r"System32\drivers\etc\hosts")
}

/// `a.txt:x` и `a::$INDEX_ALLOCATION` — потоки NTFS, `NUL` и `COM1` — устройства, точку и пробел в конце
/// Windows отбрасывает.
pub fn plain_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let port = ["COM", "LPT"]
        .iter()
        .any(|p| stem.strip_prefix(p).is_some_and(|n| matches!(n, "¹" | "²" | "³") || n.len() == 1 && n.as_bytes()[0].is_ascii_digit()));
    let device = matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || port;
    !device && !name.ends_with(['.', ' ']) && !name.contains(|c: char| c.is_control() || r#"<>:"|?*\"#.contains(c))
}

static STOP: OnceLock<Mutex<Sender<bool>>> = OnceLock::new();

#[link(name = "kernel32")]
unsafe extern "system" {
    // В windows-sys она за отдельной возможностью Win32_System_RemoteDesktop.
    fn ProcessIdToSessionId(process: u32, session: *mut u32) -> windows_sys::core::BOOL;
}

/// Службы живут в нулевом сеансе, пользователи — в остальных.
fn is_service() -> bool {
    let mut session = u32::MAX;
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session) != 0 && session == 0 }
}

/// Что значит событие: `None` — ничего, `true` — вернёмся из обработчика, и процесса сразу не станет. Это
/// закрытое окно (2), выключение компьютера (6) и выход пользователя (5). Выход любого пользователя видят и
/// службы, но для них это не конец.
fn ending(event: u32, service: bool) -> Option<bool> {
    match event {
        5 if service => None,
        2 | 5 | 6 => Some(true),
        _ => Some(false),
    }
}

unsafe extern "system" fn on_ctrl(event: u32) -> windows_sys::core::BOOL {
    let Some(last) = ending(event, is_service()) else { return TRUE };
    if let Some(tx) = STOP.get().and_then(|m| m.lock().ok()) {
        let _ = tx.send(last);
    }
    if last {
        // Сервер остановится и выйдет сам, а не успеет — его снимет система.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
    }
    TRUE
}

pub fn raise_file_limit() -> Option<u64> {
    None
}

pub fn browser(url: &str) -> Option<std::process::Command> {
    // По одному имени Windows сначала искала бы рядом с сервером.
    let system = std::path::PathBuf::from(std::env::var_os("SystemRoot")?).join("System32");
    let mut c = std::process::Command::new(system.join("rundll32.exe"));
    c.args(["url.dll,FileProtocolHandler", url]);
    Some(c)
}

pub fn stop_signal() -> io::Result<Receiver<bool>> {
    let (tx, rx) = channel();
    STOP.set(Mutex::new(tx)).map_err(|_| io::Error::other("stop_signal вызван дважды"))?;
    if unsafe { SetConsoleCtrlHandler(Some(on_ctrl), TRUE) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rx)
}

pub fn write_at(f: &File, parts: &[io::IoSlice], mut at: u64) -> io::Result<()> {
    for p in parts {
        let mut p: &[u8] = p;
        while !p.is_empty() {
            let n = f.seek_write(p, at)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            p = &p[n..];
            at += n as u64;
        }
    }
    Ok(())
}

/// На сколько секунд местное время опережает Гринвич. Только для «сейчас»: другого времени журналу не нужно.
pub fn utc_offset(_: u64) -> i32 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    let mut z: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    // 1 — обычное время, 2 — летнее, 0 — без перехода.
    let more = match unsafe { GetTimeZoneInformation(&mut z) } {
        1 => z.StandardBias,
        2 => z.DaylightBias,
        0 => 0,
        _ => return 0,
    };
    -60 * (z.Bias + more)
}

pub fn random(b: &mut [u8]) {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let r = unsafe { BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), b.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert_eq!(r, 0, "система не дала случайных чисел");
}

/// Папка настроек в Windows лежит у пользователя, и права файла берутся от неё.
pub fn create_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

pub fn append_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().append(true).create(true).open(path)
}

pub fn same_owner(_: &Path, _: &Metadata) {}

pub fn only_owner(_: &Path) -> io::Result<()> {
    Ok(())
}

pub fn memory() -> Option<u64> {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // Wine изредка отвечает нулём, когда спрашивают сразу два потока: это «неизвестно», а не «памяти нет».
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0 && m.ullTotalPhys > 0).then_some(m.ullTotalPhys)
}

/// Отключённый диск в Windows папки не оставляет вовсе, поэтому различать нечего. Время создания не
/// годится: на сетевых дисках и в Wine оно меняется вместе с содержимым.
pub fn place(_: &Metadata) -> (u64, u64) {
    (0, 0)
}

pub fn runs(path: &Path) -> bool {
    path.is_file()
}

pub fn limit_memory(_: &mut std::process::Command, _: u64) {}

/// Иначе на экране мелькало бы чёрное окно, если сервер запущен без своего.
pub fn no_window(c: &mut std::process::Command) {
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    std::os::windows::process::CommandExt::creation_flags(c, CREATE_NO_WINDOW);
}

pub fn calm(c: &std::process::Child) {
    use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, SetPriorityClass};
    unsafe {
        SetPriorityClass(std::os::windows::io::AsRawHandle::as_raw_handle(c), BELOW_NORMAL_PRIORITY_CLASS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn log_off() {
        assert_eq!((ending(5, true), ending(5, false)), (None, Some(true)));
        for service in [true, false] {
            assert_eq!([0, 1, 2, 6].map(|e| ending(e, service)), [Some(false), Some(false), Some(true), Some(true)]);
        }
    }

    /// Ctrl+C обработчик отпускает сразу, а закрытие окна держит: иначе система сняла бы сервер до остановки.
    #[test]
    fn closed_window_waits() {
        let rx = stop_signal().unwrap();
        let wait = Duration::from_secs(5);
        assert_eq!(unsafe { on_ctrl(0) }, TRUE);
        assert_eq!(rx.recv_timeout(wait), Ok(false));
        let t = std::thread::spawn(|| unsafe { on_ctrl(2) });
        assert_eq!(rx.recv_timeout(wait), Ok(true));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!t.is_finished());
    }
}
