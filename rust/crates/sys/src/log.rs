//! Журнал: на экран или в файл, и отдельно запросы. В файл пишет свой поток: поток сети и отдача
//! фильма не ждут диска. Не успевает диск — строки пропадают, а сколько их было, написано следом.
//!
//! Паролей, ключей и ссылок целиком сюда не передавать: журнал пересылают, когда просят помощи.

use std::fmt::{Arguments, Write as _};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

/// Строк в очереди к диску.
const QUEUE: usize = 4096;
/// Сколько собрать, прежде чем писать: одно обращение к диску на много строк.
const BATCH: usize = 64 << 10;
/// Сколько ждать диск, когда журнал открывают: зависший не должен задержать запуск сервера.
const OPEN: Duration = Duration::from_secs(5);
/// Длиннее строка не бывает: названия и адреса приходят от чужих людей.
const LINE: usize = 4096;

static FILE: AtomicBool = AtomicBool::new(false);
static REQUESTS: AtomicBool = AtomicBool::new(false);
static DEBUG: AtomicBool = AtomicBool::new(false);
static LOST: AtomicU64 = AtomicU64::new(0);
static WRITER: OnceLock<SyncSender<Msg>> = OnceLock::new();

enum Msg {
    Line(String),
    Request(String),
    Open(Want, SyncSender<Opened>),
    /// Ответить, когда всё, что раньше, записано.
    Flush(SyncSender<()>),
}

/// Строка в журнал. В отличие от `eprintln!` не падает, если журнал закрыли.
#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { $crate::log::line(format_args!($($a)*)) };
}

/// Строка подробного журнала: только при `[log] debug = yes`. Иначе доводы не вычисляются.
#[macro_export]
macro_rules! debug {
    ($($a:tt)*) => { if $crate::log::debug() { $crate::log::line(format_args!($($a)*)) } };
}

pub fn line(a: Arguments) {
    let text = stamped(a);
    if FILE.load(Relaxed) {
        send(Msg::Line(text));
    } else {
        let _ = io::stderr().write_all(text.as_bytes());
    }
}

/// Строка в файл запросов. Звать, только если `requests()`.
pub fn request(a: Arguments) {
    send(Msg::Request(stamped(a)));
}

/// Журнал идёт в файл, а не на экран.
pub fn in_file() -> bool {
    FILE.load(Relaxed)
}

pub fn requests() -> bool {
    REQUESTS.load(Relaxed)
}

pub fn debug() -> bool {
    DEBUG.load(Relaxed)
}

pub fn set_debug(on: bool) {
    DEBUG.store(on, Relaxed);
}

/// Куда писать: файл журнала, файл запросов, сколько места занять каждому вместе с прежним файлом.
/// Файл не открылся — журнал остаётся на экране; что не так, возвращаем.
pub fn open(file: Option<&Path>, requests: Option<&Path>, max: u64) -> Vec<String> {
    if file.is_none() && requests.is_none() && WRITER.get().is_none() {
        return vec![];
    }
    let until = Instant::now() + OPEN;
    let (tx, rx) = sync_channel(1);
    let want = Want { log: file.map(Into::into), web: requests.map(Into::into), max };
    let sent = writer().map(|w| put(w, Msg::Open(want, tx), until));
    let r = match sent {
        Ok(true) => rx.recv_timeout(until.saturating_duration_since(Instant::now())).ok(),
        _ => None,
    };
    let r = r.unwrap_or_else(|| Opened {
        bad: vec!["ОШИБКА: журнал в файл не пишется: диск не отвечает".into()], ..Opened::default()
    });
    FILE.store(r.log, Relaxed);
    REQUESTS.store(r.web, Relaxed);
    r.bad
}

/// Ставит в очередь, даже если она полна, но не дольше чем до `until`.
fn put(w: &SyncSender<Msg>, mut m: Msg, until: Instant) -> bool {
    loop {
        match w.try_send(m) {
            Ok(()) => return true,
            Err(TrySendError::Full(back)) if Instant::now() < until => m = back,
            Err(_) => return false,
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ждёт, пока записанное дойдёт до файла: перед выходом. Диск может и висеть, поэтому не дольше `max`.
pub fn flush(max: Duration) {
    let Some(w) = WRITER.get() else { return };
    let (tx, rx) = sync_channel(1);
    let until = Instant::now() + max;
    if put(w, Msg::Flush(tx), until) {
        let _ = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
    }
}

fn send(m: Msg) {
    if WRITER.get().is_none_or(|w| w.try_send(m).is_err()) {
        LOST.fetch_add(1, Relaxed);
    }
}

fn writer() -> io::Result<&'static SyncSender<Msg>> {
    static START: Mutex<()> = Mutex::new(());
    let _one = START.lock().unwrap_or_else(|e| e.into_inner());
    if WRITER.get().is_none() {
        let (tx, rx) = sync_channel(QUEUE);
        std::thread::Builder::new().name("log".into()).stack_size(128 << 10).spawn(move || write(rx))?;
        let _ = WRITER.set(tx);
    }
    WRITER.get().ok_or(io::ErrorKind::Other.into())
}

struct Want {
    log: Option<PathBuf>,
    web: Option<PathBuf>,
    max: u64,
}

/// Что вышло: идёт ли журнал в файл, пишутся ли запросы, что не так.
#[derive(Default)]
struct Opened {
    log: bool,
    web: bool,
    bad: Vec<String>,
}

#[derive(Default)]
struct Files {
    log: Option<Rolling>,
    web: Option<Rolling>,
    /// Запросы — в файл журнала.
    same: bool,
}

impl Files {
    fn open(want: Want) -> (Files, Vec<String>) {
        let mut bad = vec![];
        let mut one = |what: &str, p: Option<&PathBuf>| {
            let p = p?;
            Rolling::open(p, want.max).map_err(|e| bad.push(format!("ОШИБКА: {what} {} не открылся: {e}", p.display()))).ok()
        };
        let log = one("файл журнала", want.log.as_ref());
        // Один файл на оба журнала, как в TorrServer: два писателя мешали бы друг другу его заменять.
        let same = log.is_some() && want.log.as_ref().zip(want.web.as_ref()).is_some_and(|(a, b)| a == b || crate::same_file(a, b));
        let web = if same { None } else { one("файл запросов", want.web.as_ref()) };
        (Files { log, web, same }, bad)
    }
}

fn write(rx: Receiver<Msg>) {
    let mut f = Files::default();
    while let Ok(first) = rx.recv() {
        let (mut log, mut web, mut next, mut done) = (String::new(), String::new(), Some(first), None);
        while let Some(m) = next.take() {
            match m {
                Msg::Line(s) => log += &s,
                Msg::Request(s) if f.same => log += &s,
                Msg::Request(s) => web += &s,
                m => {
                    done = Some(m);
                    break;
                }
            }
            if log.len() + web.len() < BATCH {
                next = rx.try_recv().ok();
            }
        }
        let lost = LOST.swap(0, Relaxed);
        if lost > 0 {
            let s = stamped(format_args!("диск не успевал, пропущено строк журнала и запросов: {lost}"));
            if f.log.is_some() { &mut log } else { &mut web }.push_str(&s);
        }
        if !log.is_empty() && !f.log.as_mut().is_some_and(|f| f.write(log.as_bytes())) {
            let _ = io::stderr().write_all(log.as_bytes());
        }
        if let Some(f) = f.web.as_mut().filter(|_| !web.is_empty()) {
            f.write(web.as_bytes());
        }
        match done {
            Some(Msg::Open(want, tx)) => {
                drop(std::mem::take(&mut f)); // прежние закрыты раньше, чем открыты новые: имя может быть то же
                let (new, bad) = Files::open(want);
                f = new;
                let _ = tx.send(Opened { log: f.log.is_some(), web: f.same || f.web.is_some(), bad });
            }
            Some(Msg::Flush(tx)) => drop(tx.send(())),
            _ => {}
        }
    }
}

/// Файл, который вместе со своим прежним видом (`имя.old`) занимает не больше заданного.
struct Rolling {
    path: PathBuf,
    /// `None` — после ошибки: откроем заново.
    file: Option<File>,
    len: u64,
    /// Половина предела: вторая — у прежнего файла.
    half: u64,
    told: bool,
}

/// Начинается ли файл как журнал, наш или TorrServer: со строки с датой. Чужой файл, вписанный по ошибке, мы бы стёрли.
fn ours(path: &Path) -> io::Result<bool> {
    let mut b = [0; 16];
    let n = File::open(path)?.read(&mut b)?;
    let b = b[..n].trim_ascii_start();
    let b = b.strip_prefix(b"UTC0 ").unwrap_or(b);
    let like =
        |b: &[u8]| b.iter().zip(b"0000-00-00").all(|(c, want)| if *want == b'-' { matches!(c, b'-' | b'/') } else { c.is_ascii_digit() });
    Ok(n == 0 || b.len() >= 10 && like(b))
}

impl Rolling {
    fn open(path: &Path, max: u64) -> io::Result<Rolling> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        // По ссылке заменяем сам файл, а не ссылку: иначе место осталось бы занятым.
        let path = if path.is_symlink() { path.canonicalize()? } else { path.into() };
        if path.metadata().is_ok_and(|m| m.is_file()) && !ours(&path)? {
            return Err(io::Error::other("это не журнал: в нём что-то другое, не трогаю"));
        }
        let mut r = Rolling { path, file: None, len: 0, half: (max / 2).max(1), told: false };
        r.reopen()?;
        // Предел могли уменьшить.
        let old = r.old();
        if old.metadata().is_ok_and(|m| m.is_file() && m.len() > r.half) && ours(&old).unwrap_or(false) {
            let _ = std::fs::remove_file(old);
        }
        Ok(r)
    }

    fn old(&self) -> PathBuf {
        let mut old = self.path.clone().into_os_string();
        old.push(".old");
        old.into()
    }

    fn reopen(&mut self) -> io::Result<()> {
        let f = crate::os::append_private(&self.path)?;
        let m = f.metadata()?;
        // /dev/stdout и труба размера не имеют, и заменять их нельзя.
        self.len = if m.is_file() { m.len() } else { 0 };
        if !m.is_file() {
            self.half = u64::MAX;
        }
        self.file = Some(f);
        Ok(())
    }

    /// Освобождает место: журнал становится прежним, а прежний пропадает.
    fn turn(&mut self) -> io::Result<()> {
        self.file = None; // Windows не переименует открытый
        let old = self.old();
        // Файл больше половины бывает от прежнего предела: хранить его значило бы предел превысить.
        let keep = self.len <= self.half && (!old.exists() || ours(&old).unwrap_or(false));
        if !keep || std::fs::rename(&self.path, &old).is_err() {
            // В Docker подключают и один файл, без папки: переименовать его нельзя, начинаем заново в нём же.
            OpenOptions::new().write(true).truncate(true).open(&self.path)?;
        }
        self.reopen()
    }

    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            self.reopen()?;
        }
        if self.len > 0 && self.len.saturating_add(b.len() as u64) > self.half {
            self.turn()?;
        }
        if let Some(f) = &mut self.file {
            f.write_all(b)?;
            self.len += b.len() as u64;
        }
        Ok(())
    }

    /// `false` — не записано. На экран об этом говорим один раз, пока снова не получится.
    fn write(&mut self, b: &[u8]) -> bool {
        let r = self.put(b);
        if let Err(e) = &r {
            self.file = None;
            if !std::mem::replace(&mut self.told, true) {
                let s = stamped(format_args!("ОШИБКА: {} не пишется: {e}", self.path.display()));
                let _ = io::stderr().write_all(s.as_bytes());
            }
        } else {
            self.told = false;
        }
        r.is_ok()
    }
}

/// Одна строка со временем. Перевод строки внутри заменяем: чужое название подделало бы соседнюю запись.
fn stamped(a: Arguments) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let mut s = time(now, crate::os::utc_offset(now));
    let from = s.len();
    let _ = s.write_fmt(a);
    if s.len() > from + LINE {
        let mut end = from + LINE;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
        s.push('…');
    }
    if s[from..].contains(char::is_control) {
        let clean: String = s[from..].chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        s.truncate(from);
        s += &clean;
    }
    s.push('\n');
    s
}

/// `2026-12-26 19:25:01 +03:00 `: время машины и его сдвиг, чтобы журналы с разных машин можно было сравнить.
fn time(t: u64, offset: i32) -> String {
    let local = t as i64 + i64::from(offset);
    let (days, s) = (local.div_euclid(86400), local.rem_euclid(86400));
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let (sign, o) = (if offset < 0 { '-' } else { '+' }, offset.unsigned_abs() / 60);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} {sign}{:02}:{:02} ", s / 3600, s / 60 % 60, s % 60, o / 60, o % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(time(951_782_400, 0), "2000-02-29 00:00:00 +00:00 ");
        assert_eq!(time(1_798_201_500, 10_800), "2026-12-25 15:25:00 +03:00 ");
        assert_eq!(time(1_798_156_800, -12_600), "2026-12-24 20:30:00 -03:30 ");
        assert!(crate::os::utc_offset(1_798_201_500).abs() <= 14 * 3600);
    }

    #[test]
    fn one_line() {
        let s = stamped(format_args!("а\r\nб\u{1b}[0m"));
        assert!(s.ends_with("а  б [0m\n") && s.matches('\n').count() == 1, "{s:?}");
        let s = stamped(format_args!("{}", "я".repeat(9000)));
        assert!(s.len() < LINE + 40 && s.ends_with("я…\n"));
    }

    /// Всё в одном тесте: журнал у программы один.
    #[test]
    fn files() {
        let dir = std::env::temp_dir().join(format!("ts-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("новая/a.log"), dir.join("b.log"));
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
        let old = |p: &Path| PathBuf::from(format!("{}.old", p.display()));
        let wait = || flush(Duration::from_secs(10));

        // Рядом идут другие тесты этой программы, их строки попадают сюда же.
        assert!(!requests() && !debug());
        assert_eq!(open(Some(&a), Some(&b), 20_000), Vec::<String>::new());
        line(format_args!("раз"));
        request(format_args!("GET"));
        wait();
        assert!(read(&a).contains(" раз\n") && read(&b).ends_with(" GET\n"));

        // Предел действует на ходу, последние строки целы, места занято не больше него.
        for i in 0..3000 {
            line(format_args!("строка {i}"));
            if i % 50 == 0 {
                wait();
            }
        }
        wait();
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        assert!(size(&old(&a)) > 5_000 && size(&a) + size(&old(&a)) <= 20_000);
        let all = read(&old(&a)) + &read(&a);
        let last: Vec<_> = all.lines().filter(|l| l.contains("строка")).rev().take(100).collect();
        assert!(last.iter().zip((0..3000).rev()).all(|(l, i)| l.ends_with(&format!("строка {i}"))));

        // Журнал, который больше нового предела, начинается заново, и прежним не остаётся.
        let day = "2026/12/26 10:00:00 UTC0 строка TorrServer\n";
        std::fs::write(&b, day.repeat(1000)).unwrap();
        std::fs::write(old(&b), day.repeat(1000)).unwrap();
        assert!(open(None, Some(&b), 20_000).is_empty() && !in_file() && !old(&b).exists());
        request(format_args!("два"));
        wait();
        assert!(size(&b) < 100 && !old(&b).exists());

        // Один файл на оба журнала.
        assert!(open(Some(&b), Some(&b), 20_000).is_empty());
        line(format_args!("журнал"));
        request(format_args!("запрос"));
        wait();
        assert!(read(&b).contains("журнал\n") && read(&b).contains("запрос\n"));

        // Чужое не трогаем: ни вместо журнала, ни рядом с ним.
        let film = dir.join("фильм.mkv");
        std::fs::write(&film, "не журнал").unwrap();
        assert!(open(None, Some(&film), 20_000).len() == 1 && !requests() && read(&film) == "не журнал");
        std::fs::write(old(&b), "не журнал").unwrap();
        assert!(open(None, Some(&b), 200).is_empty());
        for _ in 0..20 {
            request(format_args!("запрос"));
            wait();
        }
        assert!(read(&old(&b)) == "не журнал" && size(&b) <= 100 && size(&b) > 0);

        // Негодный путь журнал не выключает.
        assert_eq!(open(Some(&dir), None, 20_000).len(), 1);
        assert!(!in_file() && !requests());
        assert!(open(None, None, 1).is_empty());
        wait();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
