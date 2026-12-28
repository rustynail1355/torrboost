use super::*;
use std::fs;
use std::sync::Mutex;
use ts_contract::{Hash, Reader, Result, Torrent};
use ts_module::{Card, Home, On};

/// База, которая понимает только «ok…» и умеет отказывать.
#[derive(Default)]
struct Base {
    got: Mutex<Vec<Vec<u8>>>,
    full: Mutex<bool>,
    closed: bool,
}

impl Core for Base {
    fn list(&self) -> Vec<Torrent> {
        vec![]
    }
    fn shelf(&self) -> Vec<(Torrent, Card)> {
        vec![]
    }
    fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
        None
    }
    fn store(&self, file: &[u8]) -> Result<Hash> {
        if self.closed {
            return Err(Error::Unsupported("только чтение"));
        }
        if !file.starts_with(b"ok") {
            return Err(Error::BadLink);
        }
        if *self.full.lock().unwrap() {
            return Err(Error::Io(io::Error::other("нет места")));
        }
        self.got.lock().unwrap().push(file.into());
        Ok(Hash([1; 20]))
    }
    fn stored(&self, _: Hash) -> bool {
        false
    }
    fn reader(&self, _: Hash, _: usize) -> Result<Box<dyn Reader>> {
        Err(Error::NoTorrent)
    }
}

struct Nobody;
impl Home for Nobody {
    fn port(&self) -> u16 {
        0
    }
    fn listen(&self) -> &[std::net::IpAddr] {
        &[]
    }
    fn version(&self) -> &'static str {
        ""
    }
    fn admit(&self, _: std::net::IpAddr) -> bool {
        false
    }
    fn check(&self, _: &ts_http::Request) -> Option<ts_http::Response> {
        None
    }
}

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ts-watch-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn open(dir: &Path, core: &Arc<Base>) -> Folder {
    let mut f = Folder::new(dir.into(), core.clone());
    f.begin(Path::new("нет такой папки")).unwrap();
    f
}

fn names(dir: &Path) -> Vec<String> {
    let mut l: Vec<_> = fs::read_dir(dir).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
    l.sort();
    l
}

#[test]
fn takes_only_new() {
    let dir = folder("new");
    fs::write(dir.join("old.torrent"), "ok old").unwrap();
    let core = Arc::new(Base::default());
    let mut f = open(&dir, &core);
    let mut look = || f.look(&|| false);
    let got = || std::mem::take(&mut *core.got.lock().unwrap());
    fs::write(dir.join("a.txt"), "ok").unwrap();
    fs::create_dir(dir.join("dir.torrent")).unwrap();
    fs::write(dir.join("part.TORRENT"), "o").unwrap(); // ещё копируется
    look();
    look();
    assert!(got().is_empty() && names(&dir).len() == 4);
    fs::write(dir.join("part.TORRENT"), "ok part").unwrap();
    fs::write(dir.join("b.torrent"), "ok b").unwrap();
    look();
    let mut l = got();
    l.sort();
    assert_eq!(
        (l, names(&dir)),
        (vec![b"ok b".to_vec(), b"ok part".to_vec()], ["a.txt", "dir.torrent", "old.torrent"].map(String::from).to_vec())
    );
    // прежний файл унесли и вернули — он новый, как и в TorrServer
    fs::rename(dir.join("old.torrent"), dir.join("x")).unwrap();
    look();
    fs::rename(dir.join("x"), dir.join("old.torrent")).unwrap();
    look();
    assert_eq!(got(), [b"ok old"]);
    // слишком большой не читаем целиком и не удаляем
    fs::File::create(dir.join("big.torrent")).unwrap().set_len(FILE_MAX + 1).unwrap();
    look();
    assert!(got().is_empty() && dir.join("big.torrent").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn nothing_is_lost() {
    let dir = folder("keep");
    let core = Arc::new(Base::default());
    let mut f = open(&dir, &core);
    // база не приняла: файл на месте и пробуется снова, хотя и не изменился
    *core.full.lock().unwrap() = true;
    fs::write(dir.join("a.torrent"), "ok a").unwrap();
    f.look(&|| false);
    *core.full.lock().unwrap() = false;
    f.look(&|| false);
    assert!(dir.join("a.torrent").exists(), "рано");
    f.seen.values_mut().for_each(|s| s.again = Some(Instant::now()));
    f.look(&|| false);
    assert!(!dir.join("a.torrent").exists() && core.got.lock().unwrap().len() == 1);
    // просят остановиться: больше ничего не берём
    fs::write(dir.join("b.torrent"), "ok b").unwrap();
    f.look(&|| true);
    assert!(dir.join("b.torrent").exists());
    // на место папки подключили диск с коллекцией: она не новая
    f.place = (1, 1);
    f.look(&|| false);
    f.look(&|| false);
    assert!(dir.join("b.torrent").exists());
    // папка пропала и вернулась
    let away = dir.with_extension("away");
    fs::rename(&dir, &away).unwrap();
    f.look(&|| false);
    assert!(f.lost);
    // на её месте другой диск с коллекцией: она тоже не новая, а положенное после — новое
    fs::write(away.join("c.torrent"), "ok c").unwrap();
    fs::rename(&away, &dir).unwrap();
    f.look(&|| false);
    assert!(!f.lost && dir.join("b.torrent").exists());
    f.look(&|| false);
    assert_eq!(names(&dir), ["b.torrent", "c.torrent"]);
    fs::write(dir.join("d.torrent"), "ok d").unwrap();
    f.look(&|| false);
    assert_eq!(names(&dir), ["b.torrent", "c.torrent"]);
    fs::remove_dir_all(dir).unwrap();
}

/// Файл, о котором система не смогла ответить, не становится новым.
#[test]
fn trouble_is_not_news() {
    let link = |to: &Path, at: &Path| std::process::Command::new("ln").arg("-s").args([to, at]).status().is_ok_and(|s| s.success());
    let dir = folder("trouble");
    let core = Arc::new(Base::default());
    fs::write(dir.join("old.torrent"), "ok old").unwrap();
    let mut f = open(&dir, &core);
    // ссылка сама на себя: metadata отвечает ошибкой, но не NotFound
    let ring = dir.join("ring.torrent");
    if !link(&ring, &ring) || !ring.is_symlink() {
        return eprintln!("пропущено: ссылок здесь не сделать");
    }
    fs::rename(dir.join("old.torrent"), dir.join("x")).unwrap();
    f.look(&|| false);
    assert!(f.lost);
    fs::rename(dir.join("x"), dir.join("old.torrent")).unwrap();
    fs::remove_file(&ring).unwrap();
    f.look(&|| false);
    f.look(&|| false);
    assert!(!f.lost && dir.join("old.torrent").exists() && core.got.lock().unwrap().is_empty());
    // база под другим именем, как в Docker
    let conf = folder("trouble-conf");
    assert!(link(&dir, &conf.join("torrents")));
    assert!(Folder::new(dir.clone(), core).begin(&conf).is_err());
    fs::remove_dir_all(dir).unwrap();
    fs::remove_dir_all(conf).unwrap();
}

#[test]
fn starts_and_stops() {
    let dir = folder("run");
    fs::create_dir_all(dir.join("conf/torrents")).unwrap();
    fs::create_dir_all(dir.join("in")).unwrap();
    let core = Arc::new(Base::default());
    let run = |path: String, core: Arc<Base>| {
        let set = [("path".to_string(), path)].into();
        start(Context { dir: dir.join("conf"), core, home: Arc::new(Nobody), set, direct: true, on: On::default() })
    };
    let at = |p: &str| dir.join(p).to_str().unwrap().to_string();
    for bad in ["".into(), "in".into(), at("нет"), at("conf/torrents"), at("in/../conf/torrents")] {
        assert!(run(bad.clone(), core.clone()).is_err(), "{bad}");
    }
    assert_eq!(run(at("in"), Arc::new(Base { closed: true, ..Base::default() })).err().unwrap(), "только чтение");
    let m = run(at("in"), core.clone()).unwrap();
    fs::write(dir.join("in/a.torrent"), "ok a").unwrap();
    let t = Instant::now();
    while core.got.lock().unwrap().is_empty() {
        assert!(t.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(m); // поток закончился вместе с модулем: базу больше никто не держит
    assert_eq!(Arc::strong_count(&core), 1);
    fs::remove_dir_all(dir).unwrap();
}
