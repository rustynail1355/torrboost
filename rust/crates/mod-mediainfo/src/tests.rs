use super::*;
use std::sync::atomic::Ordering::Relaxed;
use ts_contract::{Error, FileInfo, Phase, Reader, Stats, Torrent};
use ts_module::Card;

struct One;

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
        let _ = (hash, file);
        Err(Error::NoFile)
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

#[test]
fn refuses_before_running() {
    let i = Info { core: Arc::new(One), home: Arc::new(Nobody), on: On::default(), runs: AtomicUsize::new(0), ready: Mutex::default() };
    let h = "01".repeat(20);
    let ask = |hash: &str, id: &str| i.probe(Command::new("нет такой программы"), hash, id, &mut || Ok(()));
    for (hash, id, why) in [
        ("-i", "1", "wrong hash"),
        (&"02".repeat(20), "1", "torrent not found"),
        (&h, "0", "file not found"),
        (&h, "3", "file not found"),
        (&h, "-1", "file not found"),
        (&h, "x", "file not found"),
    ] {
        assert_eq!(ask(hash, id).unwrap_err(), why, "{hash} {id}");
    }
    assert!(ask(&h, "2").unwrap_err().starts_with("нет такой программы: "));
    assert_eq!(i.runs.load(Relaxed), 0, "место освобождено и после ошибки");
    // готовый ответ второй раз не считаем
    lock(&i.ready).push_front(((Hash([1; 20]), 2), b"{}".to_vec()));
    assert_eq!(ask(&h, "2").unwrap(), b"{}");
    // мест нет: готовый отдаём и так, остальных держим, пока ответ нужен
    i.runs.store(RUNS, Relaxed);
    assert_eq!(ask(&h, "2").unwrap(), b"{}");
    assert_eq!(i.probe(Command::new("x"), &h, "1", &mut || Err("client is gone")).unwrap_err(), "client is gone");
}

/// Номер `02` — тот же второй файл: в запомненный ответ чужая запись номера не попадает.
#[test]
fn own_number_in_answer() {
    let Some(sh) = ts_sys::find_program("sh") else { return };
    let i = Info { core: Arc::new(One), home: Arc::new(Nobody), on: On::default(), runs: AtomicUsize::new(0), ready: Mutex::default() };
    let mut c = Command::new(sh);
    c.args(["-c", r#"echo '{"streams":[],"format":{}}'"#]);
    let h = "01".repeat(20);
    let b = i.probe(c, &h, "02", &mut || Ok(())).unwrap();
    let text = String::from_utf8(b).unwrap();
    assert!(text.contains(&format!("/play/{h}/2\"")), "{text}");
}
