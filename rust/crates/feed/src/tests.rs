use super::*;
use std::io::Write;
use std::net::TcpStream;
use std::time::Instant;
use ts_contract::{Error, FileInfo, Phase, Stats};
use ts_module::Card;

/// Раздача с файлом «0123456789».
struct One;

struct Digits;
impl Reader for Digits {
    fn size(&self) -> u64 {
        10
    }
    fn next(&mut self, at: u64, max: usize, _: Duration) -> ts_contract::Result<Option<ts_contract::Chunk>> {
        let data: Arc<[u8]> = b"0123456789"[..].into();
        Ok(Some(ts_contract::Chunk::Memory { data, at: at as usize, len: max.min(10 - at as usize) }))
    }
}

impl Core for One {
    fn list(&self) -> Vec<Torrent> {
        let file = |p: &str| FileInfo { path: p.into(), len: 10 };
        let files = vec![file("a.mkv"), file("b.mkv")].into();
        let (hash, stats) = (Hash([1; 20]), Stats::default());
        vec![Torrent { hash, name: "a".into(), phase: Phase::Working, size: 20, piece_len: 5, files, trackers: [].into(), stats }]
    }
    fn shelf(&self) -> Vec<(Torrent, Card)> {
        vec![]
    }
    fn open(&self, hash: Hash, _: Duration) -> Option<Torrent> {
        self.list().into_iter().find(|t| t.hash == hash)
    }
    fn stored(&self, _: Hash) -> bool {
        false
    }
    fn reader(&self, hash: Hash, file: usize) -> ts_contract::Result<Box<dyn Reader>> {
        if hash == Hash([1; 20]) && file == 2 { Ok(Box::new(Digits)) } else { Err(Error::NoFile) }
    }
}

/// Описания нет, а после первого вопроса человек закрыл раздачу; в списке она осталась, потому что записана.
struct Shut(std::sync::atomic::AtomicUsize);

impl Core for Shut {
    fn list(&self) -> Vec<Torrent> {
        let opened = self.0.load(std::sync::atomic::Ordering::SeqCst);
        let phase = if opened == 1 { Phase::GettingInfo } else { Phase::Closed };
        One.list().into_iter().map(|t| Torrent { phase, ..t }).collect()
    }
    fn shelf(&self) -> Vec<(Torrent, Card)> {
        vec![]
    }
    fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        None
    }
    fn stored(&self, _: Hash) -> bool {
        true
    }
    fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
        Err(Error::NoFile)
    }
}

#[test]
fn closed_while_waiting_stays_closed() {
    let (core, mut turns) = (Shut(Default::default()), 0);
    let r = torrent(&core, Hash([1; 20]), &mut || {
        turns += 1;
        if turns > 5 { Err("ждали бы дальше") } else { Ok(()) }
    });
    assert_eq!((r.err().as_deref(), core.0.into_inner()), (Some("torrent was closed"), 2));
}

fn ask(web: &Web, path: &str, extra: &str) -> String {
    let mut c = TcpStream::connect(web.server.as_ref().unwrap().addr()).unwrap();
    write!(c, "GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n{extra}\r\n").unwrap();
    let mut out = String::new();
    c.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn port_gives_one_file() {
    let web = Web::start(Arc::new(One), (Hash([1; 20]), 2), 10).unwrap();
    assert!(web.ip.is_loopback() && web.ip != Ipv4Addr::LOCALHOST);
    let part = ask(&web, &web.path, "Range: bytes=3-5\r\n");
    assert!(part.starts_with("HTTP/1.1 206") && part.ends_with("\r\n\r\n345"), "{part}");
    assert!(ask(&web, &web.path, "").ends_with("0123456789"));
    // так программа просит чужие адреса, записанные в файле
    for other in ["/", "/shutdown", "http://192.0.2.1/a", &format!("http://127.0.0.1:8090{}", web.path)] {
        let out = ask(&web, other, "");
        assert!(out.starts_with("HTTP/1.1 40") && !out.contains("0123"), "{other}: {out}");
    }
    let addr = web.server.as_ref().unwrap().addr();
    drop(web);
    // Соседний тест запускает программу: до своего старта она на миг держит копию порта.
    let t = Instant::now();
    while TcpStream::connect(addr).is_ok() {
        assert!(t.elapsed() < Duration::from_secs(3), "порт остался открытым");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Фильм и озвучка: у каждого свой адрес, а начало озвучки программе не показываем.
#[test]
fn port_gives_two_files() {
    let part = |skip| Part { key: (Hash([1; 20]), 2), len: 10, skip };
    let web = Web::with(Arc::new(One), vec![part(0), part(7)]).unwrap();
    let path = |i| web.url_of(i).strip_prefix(&web.site()).unwrap().to_string();
    assert!(ask(&web, &path(0), "").ends_with("\r\n\r\n0123456789"));
    assert!(ask(&web, &path(1), "").ends_with("\r\n\r\n789"));
    assert!(ask(&web, &path(1), "Range: bytes=1-\r\n").ends_with("\r\n\r\n89"));
    assert!(ask(&web, &path(2), "").starts_with("HTTP/1.1 404"));
}

/// Вместо ffprobe — сама программа тестов: она есть в любой системе.
fn me(args: &[&str]) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(args);
    c
}

/// Не тест: этой программой притворяется `me`.
#[test]
#[ignore]
fn sleeps() {
    std::thread::sleep(Duration::from_secs(30));
}

#[test]
fn runs_and_kills() {
    let mut go = || Ok(());
    match run(me(&["--list"]), 1 << 20, &mut go) {
        Ok(b) => assert!(String::from_utf8_lossy(&b).contains("runs_and_kills")),
        // Под QEMU чужой процессор запускает только сам QEMU, вложенный запуск невозможен.
        Err(e) if std::env::consts::ARCH != "x86_64" => return eprintln!("пропущено: {e}"),
        Err(e) => panic!("{e}"),
    }
    assert!(run(me(&["--list"]), 5, &mut go).unwrap_err().ends_with("answer is too long"));
    assert!(run(me(&["--нет-такого-ключа"]), 1 << 20, &mut go).is_err());
    assert!(run(Command::new("нет такой программы"), 1 << 20, &mut go).is_err());
    let t = Instant::now();
    let mut go = || if t.elapsed() > Duration::from_millis(300) { Err("too slow") } else { Ok(()) };
    assert_eq!(run(me(&["--ignored", "--exact", "tests::sleeps"]), 1 << 20, &mut go).unwrap_err(), "too slow");
    assert!(t.elapsed() < Duration::from_secs(10), "программу ждали, а не остановили");
}

#[test]
fn places() {
    let busy = AtomicUsize::new(0);
    let one = Place::wait(&busy, 1, &mut || Ok(())).unwrap();
    assert_eq!(Place::wait(&busy, 1, &mut || Err("client is gone")).err().unwrap(), "client is gone");
    drop(one);
    assert_eq!(busy.load(Acquire), 0);
    assert_eq!(torrent(&One, Hash([2; 20]), &mut || Ok(())).err().unwrap(), "torrent not found");
    let t = torrent(&One, Hash([1; 20]), &mut || Ok(())).unwrap();
    assert_eq!((file(&t, "2"), file(&t, "0").is_err(), file(&t, "-1").is_err(), file(&t, "3").is_err()), (Ok(2), true, true, true));
}
