use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use ts_contract::{Error, FileInfo, Phase, Reader, Stats};
use ts_module::{Card, Home, Manager};

/// Раздача без пиров: описание есть только у первой, а данных нет у обеих.
#[derive(Default)]
struct Stuck {
    reading: Arc<AtomicUsize>,
}

struct Never(Arc<AtomicUsize>);

impl Reader for Never {
    fn size(&self) -> u64 {
        10
    }
    fn next(&mut self, _: u64, _: usize, wait: Duration) -> ts_contract::Result<Option<Chunk>> {
        self.0.fetch_add(1, SeqCst);
        std::thread::sleep(wait);
        Ok(None)
    }
}

impl Core for Stuck {
    fn list(&self) -> Vec<Torrent> {
        let file = |p: &str| FileInfo { path: p.into(), len: 10 };
        let one = |b| Torrent {
            hash: Hash([b; 20]),
            name: "a".into(),
            phase: Phase::Working,
            size: 20,
            piece_len: 5,
            files: vec![file("a.mkv"), file("a.srt")].into(),
            trackers: vec![].into(),
            stats: Stats::default(),
        };
        vec![one(1), one(2)]
    }
    fn shelf(&self) -> Vec<(Torrent, Card)> {
        vec![]
    }
    fn open(&self, hash: Hash, wait: Duration) -> Option<Torrent> {
        if hash != Hash([1; 20]) {
            std::thread::sleep(wait);
            return None;
        }
        self.list().into_iter().find(|t| t.hash == hash)
    }
    fn stored(&self, _: Hash) -> bool {
        false
    }
    fn reader(&self, _: Hash, file: usize) -> ts_contract::Result<Box<dyn Reader>> {
        if file == 2 { Ok(Box::new(Never(self.reading.clone()))) } else { Err(Error::NoFile) }
    }
}

struct Nobody;
impl Home for Nobody {
    fn port(&self) -> u16 {
        8090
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
    fn check(&self, _: &Request) -> Option<Response> {
        None
    }
}

static DEFS: [Def; 1] = [DEF];

/// Клиент ушёл или модуль выключили: ни описания, ни очереди, ни данных больше не ждём.
#[test]
fn stops_when_needless() {
    let core = Stuck::default();
    let reading = core.reading.clone();
    let m = Manager::new(&DEFS);
    let (dir, core, home) = (std::path::PathBuf::new(), Arc::new(core), Arc::new(Nobody));
    m.enable("subtitles", Context { dir, core, home, set: Default::default(), direct: true, on: On::default() }).unwrap();
    let ask = |hash: &str, gone: &AtomicBool| {
        let url = format!("/subs/{}/1?track=2", hash.repeat(20));
        Request::inside("GET", &url, vec![], gone, |r| m.handle(r)).unwrap().code
    };
    let (leaves, stays, left) = (AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(true));
    let soon = |t: Instant| assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    std::thread::scope(|s| {
        let a = s.spawn(|| ask("01", &leaves));
        let b = s.spawn(|| ask("01", &stays));
        let t = Instant::now();
        while reading.load(SeqCst) < 2 {
            soon(t);
            std::thread::sleep(Duration::from_millis(5));
        }
        let t = Instant::now();
        assert_eq!(ask("01", &left), 504, "мест для чтения нет");
        assert_eq!(ask("02", &left), 500, "описания нет");
        soon(t);
        leaves.store(true, SeqCst);
        assert_eq!(a.join().unwrap(), 504);
        soon(t);
        assert_eq!(m.disable("subtitles"), Ok(()), "чтение держит выключенный модуль");
        assert_eq!(b.join().unwrap(), 504);
        soon(t);
    });
}
