use std::fs::{File, Metadata};
use std::io;
use std::net::TcpStream;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, AsRawSocket};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Foundation::{HANDLE, TRUE};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::IO::{CancelIoEx, DeviceIoControl};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

/// Строка для Windows: UTF-16 с нулём в конце.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Запрещает и разрешает сон, пока жив этот поток. `false` — Windows отказала.
pub fn awake(on: bool) -> bool {
    use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
    let ok = unsafe {
        if !on {
            // Отсчёт до сна начинаем заново: мышь не трогали с начала фильма, и компьютер уснул бы сразу после него.
            SetThreadExecutionState(ES_SYSTEM_REQUIRED);
        }
        SetThreadExecutionState(if on { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS }) != 0
    };
    if !ok {
        crate::log!("Windows не дала {} сон", if on { "запретить" } else { "разрешить" });
    }
    ok
}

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
pub fn is_service() -> bool {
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

/// Просит сервер остановиться.
pub fn tell(last: bool) {
    if let Some(tx) = STOP.get().and_then(|m| m.lock().ok()) {
        let _ = tx.send(last);
    }
}

unsafe extern "system" fn on_ctrl(event: u32) -> windows_sys::core::BOOL {
    let Some(last) = ending(event, is_service()) else { return TRUE };
    tell(last);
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

pub fn sparse(f: &File) {
    const FSCTL_SET_SPARSE: u32 = 0x900C4;
    let mut n = 0;
    let none = std::ptr::null_mut();
    unsafe { DeviceIoControl(f.as_raw_handle() as HANDLE, FSCTL_SET_SPARSE, none, 0, none, 0, &mut n, none as _) };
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

/// Права такого файла берутся от папки. Файл с паролями закрывает `only_owner`.
pub fn create_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)
}

pub fn append_private(path: &Path) -> io::Result<File> {
    std::fs::OpenOptions::new().append(true).create(true).open(path)
}

pub fn same_owner(_: &Path, _: &Metadata) {}

/// Не вышло — не отказ: на флешке с FAT прав нет вовсе, а пароль записать надо.
pub fn only_owner(path: &Path) -> io::Result<()> {
    if let Err(e) = close_to_others(path) {
        crate::log!("файл {} могут прочитать другие пользователи этого компьютера: права не изменились ({e})", path.display());
    }
    Ok(())
}

/// Файл видят тот, от чьего имени работает сервер, система и администраторы; права папки на него не переходят.
fn close_to_others(path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SetFileSecurityW};
    let rights = format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{})", user()?);
    let rights: Vec<u16> = rights.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut sd = std::ptr::null_mut();
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(rights.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let ok = SetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, sd) != 0;
        let r = if ok { Ok(()) } else { Err(io::Error::last_os_error()) };
        LocalFree(sd);
        r
    }
}

/// Номер (SID) пользователя, от чьего имени работает сервер.
fn user() -> io::Result<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // Сам номер лежит в этой же памяти, следом за указателем на него. Числа по 8 байт — ради выравнивания.
    let (mut b, mut len, mut text) = ([0u64; 32], 0, std::ptr::null_mut());
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let got = GetTokenInformation(token, TokenUser, b.as_mut_ptr().cast(), size_of_val(&b) as u32, &mut len) != 0
            && ConvertSidToStringSidW((*b.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut text) != 0;
        let e = io::Error::last_os_error();
        CloseHandle(token);
        if !got {
            return Err(e);
        }
        let n = (0..).take_while(|&i| *text.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        Ok(s)
    }
}

/// Сколько работает система.
pub fn uptime() -> Option<std::time::Duration> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    Some(std::time::Duration::from_millis(unsafe { GetTickCount64() }))
}

pub fn free(dir: &Path) -> Option<u64> {
    space(dir).map(|s| s.0)
}

pub fn disk_size(dir: &Path) -> Option<u64> {
    space(dir).map(|s| s.1)
}

/// Сколько ещё можно записать и сколько всего.
fn space(dir: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let (mut ours, mut all) = (0, 0);
    (unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut ours, &mut all, std::ptr::null_mut()) } != 0).then_some((ours, all))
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

pub fn seat(_: &Path) -> Option<crate::Seat> {
    None
}

/// Работающую программу Windows удалить не даёт, а переименовать — даёт.
pub fn replace_program(exe: &Path, new: &Path, prev: &Path) -> Result<(), (PathBuf, io::Error)> {
    let at = |p: &Path| {
        let p = p.to_path_buf();
        move |e| (p, e)
    };
    std::fs::metadata(new).map_err(at(new))?;
    let old = |f: &Path| f.file_name().is_some_and(|n| n.to_string_lossy().starts_with("torrserver.old-"));
    let list = exe.parent().and_then(|d| std::fs::read_dir(d).ok());
    list.into_iter().flatten().flatten().filter(|f| old(&f.path())).for_each(|f| drop(std::fs::remove_file(f.path())));
    // Прежнюю может ещё держать процесс, который ждёт нынешнюю.
    if prev.exists() && std::fs::remove_file(prev).is_err() {
        std::fs::rename(prev, exe.with_file_name(format!("torrserver.old-{}.exe", std::process::id()))).map_err(at(prev))?;
    }
    std::fs::rename(exe, prev).map_err(at(exe))?;
    std::fs::rename(new, exe).inspect_err(|_| drop(std::fs::rename(prev, exe))).map_err(at(exe))
}

pub fn hand_over(mut c: std::process::Command, stay: bool) -> io::Error {
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(e) => return e,
    };
    if !stay {
        std::process::exit(0);
    }
    // Снимут этот процесс — уйдёт и сервер, а не останется без хозяина.
    die_together(&child);
    let code = child.wait().ok().and_then(|s| s.code());
    std::process::exit(code.unwrap_or(1));
}

fn die_together(child: &std::process::Child) {
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let mut set: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        // Браузер, который откроет сервер, под это не попадает.
        set.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const set).cast(), size_of_val(&set) as u32);
        AssignProcessToJobObject(job, std::os::windows::io::AsRawHandle::as_raw_handle(child));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Ни «все», ни «пользователи» в правах закрытого файла не остаются, а сам сервер его читает и меняет.
    #[test]
    fn secrets_are_closed_to_others() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1};
        use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GetFileSecurityW};
        let path = std::env::temp_dir().join(format!("ts-secret-{}", std::process::id()));
        std::fs::write(&path, "a").unwrap();
        close_to_others(&path).unwrap();
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let (mut b, mut len, mut text, mut n) = ([0u64; 512], 0, std::ptr::null_mut(), 0);
        let rights = unsafe {
            assert_ne!(GetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, b.as_mut_ptr().cast(), 4096, &mut len), 0);
            let sd = b.as_mut_ptr().cast();
            let ok =
                ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, &mut n);
            assert_ne!(ok, 0);
            String::from_utf16_lossy(std::slice::from_raw_parts(text, n as usize))
        };
        assert!(rights.starts_with("D:") && ![";WD)", ";BU)", ";AU)"].iter().any(|w| rights.contains(w)), "{rights}");
        std::fs::write(&path, "b").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "b");
        std::fs::remove_file(path).unwrap();
    }

    /// Windows помнит, что просили в прошлый раз, и отвечает этим на следующую просьбу.
    #[test]
    fn sleep_is_forbidden_and_allowed() {
        use windows_sys::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};
        let was = |now| unsafe { SetThreadExecutionState(now) };
        let mut a = crate::Awake::default();
        assert!(!a.set(false) && a.set(true) && !a.set(true));
        assert_eq!(was(ES_CONTINUOUS | ES_SYSTEM_REQUIRED), ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        assert!(a.set(false));
        assert_eq!(was(ES_CONTINUOUS), ES_CONTINUOUS);
        a.set(true);
        drop(a);
        assert_eq!(was(ES_CONTINUOUS), ES_CONTINUOUS, "забытый запрет");
    }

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
