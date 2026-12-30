//! Качалка целиком: одна отдаёт, другая качает, по настоящей сети внутри машины.

use crate::api::launch;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use ts_contract::*;

const PIECE: usize = 64 << 10;

/// Заказанные сбои: у какой качалки (её порт), в какой раздаче и где. Каждый случается один раз.
static FALLS: std::sync::Mutex<Vec<(u16, [u8; 20], &str)>> = std::sync::Mutex::new(vec![]);

pub fn fall(port: u16, ih: [u8; 20], at: &[&str]) -> Option<&'static str> {
    let mut f = crate::disk::lock(&FALLS);
    let i = f.iter().position(|x| (x.0, x.1) == (port, ih) && at.contains(&x.2))?;
    Some(f.swap_remove(i).2)
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        // Номер — чтобы два теста с одним именем папки не стирали её друг у друга.
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d = std::env::temp_dir().join(format!("ts-engine-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn data(len: usize, seed: u32) -> Vec<u8> {
    let mut x = seed * 2 + 1;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

/// Раздача из двух файлов.
fn film(seed: u32) -> (Source, Vec<u8>, [usize; 2]) {
    let len = [1_500_001, 700_003];
    let d = data(len[0] + len[1], seed);
    let sums: Vec<u8> = d.chunks(PIECE).flat_map(|c| crate::mse::sha1(&[c])).collect();
    let mut i = format!(
        "d5:filesld6:lengthi{}e4:pathl5:a.mkveed6:lengthi{}e4:pathl5:b.mkveee4:name4:film12:piece lengthi{PIECE}e6:pieces{}:",
        len[0],
        len[1],
        sums.len()
    )
    .into_bytes();
    i.extend(sums);
    i.push(b'e');
    (Source { hash: Hash(crate::mse::sha1(&[&i])), name: "film".into(), trackers: vec![], peers: vec![], info: i }, d, len)
}

/// Свободный порт ниже тех, что система раздаёт исходящим соединениям: такой не займёт сосед, пока качалка
/// запускается или поднимает сеть заново.
fn free_port() -> u16 {
    static NEXT: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
    loop {
        let p = 20_000 + NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 10_000;
        if std::net::TcpListener::bind(("0.0.0.0", p)).is_ok() && std::net::UdpSocket::bind(("0.0.0.0", p)).is_ok() {
            return p;
        }
    }
}

fn settings(dir: &Path) -> Settings {
    Settings {
        cache_dir: Some(dir.into()),
        cache_size: 64 << 20,
        read_ahead: 90,
        next_episode: 0,
        peers_file: Some(dir.join("peers.txt")),
        port: free_port(),
        own_port: 1,
        connections: 20,
        down_limit: 0,
        up_limit: 0,
        upload: true,
        tcp: true,
        utp: true,
        dht: false,
        upnp: false,
        pex: true,
        lpd: false,
        trackers: Trackers::Own,
        default_trackers: vec![],
        ..Settings::default()
    }
}

/// Качалка, у которой всё уже скачано, и её адрес.
fn seed(dir: &Path, films: &[&(Source, Vec<u8>, [usize; 2])], tune: impl Fn(&mut Settings)) -> (Arc<dyn Engine>, SocketAddr) {
    for (src, d, _) in films {
        let f = dir.join(src.hash.to_string());
        std::fs::create_dir_all(&f).unwrap();
        d.chunks(PIECE).enumerate().for_each(|(i, c)| std::fs::write(f.join(format!("{i}.ok")), c).unwrap());
    }
    let mut set = settings(dir);
    tune(&mut set);
    let e = launch(&set, |n| n.w.generous = true).unwrap();
    films.iter().for_each(|f| e.add(f.0.clone()).unwrap());
    // Поток диска прочёл, что в раздачах есть: раньше ответили бы «пока пусто».
    let ready = |f: &(Source, Vec<u8>, [usize; 2])| e.cache(f.0.hash).is_some_and(|c| c.list.len() == c.pieces as usize);
    films.iter().for_each(|f| wait("раздающий готов", || ready(f)));
    (e, (Ipv4Addr::LOCALHOST, set.port).into())
}

fn read(e: &dyn Engine, h: Hash, file: usize, from: u64, unverified: bool) -> Vec<u8> {
    let mut r = e.open(h, file, ReadOptions { unverified }).unwrap();
    let (mut out, till) = (vec![], Instant::now() + Duration::from_secs(30));
    while from + (out.len() as u64) < r.size() {
        assert!(Instant::now() < till, "не дочитали: {} байт, {:?}", out.len(), e.get(h).map(|t| t.stats));
        let (file, at, len) = match r.next(from + out.len() as u64, 1 << 20, Duration::from_millis(300)).unwrap() {
            Some(Chunk::File { file, at, len }) => (file, at, len),
            Some(Chunk::Memory { data, at, len }) => {
                out.extend_from_slice(&data[at..at + len]);
                continue;
            }
            None => continue,
        };
        let mut f = &*file;
        f.seek(SeekFrom::Start(at)).unwrap();
        let n = out.len();
        out.resize(n + len, 0);
        f.read_exact(&mut out[n..]).unwrap();
    }
    out
}

fn wait(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Без описания: его качалка узнаёт у пира.
fn magnet(f: &Source, from: SocketAddr) -> Source {
    Source { info: vec![], peers: vec![from], ..f.clone() }
}

fn whole(name: &str, tune: impl Fn(&mut Settings), unverified: bool) {
    let (a, b) = (Dir::new(&format!("{name}-a")), Dir::new(&format!("{name}-b")));
    let f = film(1);
    let (s, addr) = seed(&a.0, &[&f], &tune);
    let mut set = settings(&b.0);
    tune(&mut set);
    let e = launch(&set, |_| {}).unwrap();
    let h = f.0.hash;
    e.add(magnet(&f.0, addr)).unwrap();
    let t = e.wait_info(h, Duration::from_secs(20)).expect("нет описания");
    assert_eq!(t.files.iter().map(|f| (&f.path[..], f.len)).collect::<Vec<_>>(), [("film/a.mkv", 1_500_001), ("film/b.mkv", 700_003)]);
    assert_eq!(&e.info(h).unwrap()[..], &f.0.info[..]);
    assert!(read(&*e, h, 1, 0, unverified) == f.1[..f.2[0]]);
    assert!(read(&*e, h, 2, 600_000, unverified) == f.1[f.2[0] + 600_000..]);
    e.stop();
    s.stop();
}

#[test]
fn magnet_over_tcp() {
    whole("tcp", |s| s.utp = false, true);
}

#[test]
fn magnet_over_utp_verified_only() {
    whole("utp", |s| s.tcp = false, false);
}

#[test]
fn over_ipv6() {
    if std::net::UdpSocket::bind((std::net::Ipv6Addr::LOCALHOST, 0)).is_err() {
        return ts_sys::log!("IPv6 в системе нет, проверять не на чем");
    }
    for tcp in [true, false] {
        let (a, b) = (Dir::new("six-a"), Dir::new("six-b"));
        let f = film(22);
        let (_s, addr) = seed(&a.0, &[&f], |s| s.ipv6 = true);
        let mut set = settings(&b.0);
        (set.ipv6, set.tcp, set.utp) = (true, tcp, !tcp);
        let e = launch(&set, |_| {}).unwrap();
        e.add(magnet(&f.0, (std::net::Ipv6Addr::LOCALHOST, addr.port()).into())).unwrap();
        assert!(e.wait_info(f.0.hash, Duration::from_secs(20)).is_some(), "нет описания, TCP: {tcp}");
        assert!(read(&*e, f.0.hash, 2, 0, true) == f.1[f.2[0]..]);
        assert!(e.peers(f.0.hash).unwrap().iter().all(|p| p.addr.is_ipv6() && p.utp != tcp));
        set.ipv6 = false;
        assert!(!e.configure(&set).unwrap(), "смена IPv6 требует перезапуска");
    }
}

#[test]
fn two_torrents_two_players_close_and_restart() {
    let (a, b) = (Dir::new("two-a"), Dir::new("two-b"));
    let (f, g) = (film(2), film(3));
    let (s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    for x in [&f, &g] {
        e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
    }
    assert_eq!(e.list().len(), 2);
    std::thread::scope(|t| {
        for (x, file) in [(&f, 1), (&f, 2), (&g, 1)] {
            let e = &e;
            t.spawn(move || {
                let from = if file == 1 { 0 } else { x.2[0] };
                assert!(read(&**e, x.0.hash, file, 0, true) == x.1[from..from + x.2[file - 1]]);
            });
        }
    });
    wait("все куски проверены", || e.get(f.0.hash).unwrap().stats.loaded == f.1.len() as u64);
    assert!(e.peers(f.0.hash).is_some());
    assert!(e.cache(f.0.hash).unwrap().list.iter().all(|p| p.verified));
    // закрытая раздача отпускает читателя сразу; кэш стёрт, у второй — цел
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    e.close(f.0.hash, true).unwrap();
    assert!(matches!(r.next(0, 1, Duration::from_secs(5)), Err(Error::Closed)));
    assert!(e.get(f.0.hash).is_none());
    wait("кэш стёрт", || !b.0.join(f.0.hash.to_string()).exists());
    let t = Instant::now();
    e.stop();
    assert!(t.elapsed() < Duration::from_secs(2), "остановка заняла {:?}", t.elapsed());
    s.stop();
    // после перезапуска кэш на месте и сеть не нужна
    let e = launch(&set, |_| {}).unwrap();
    e.add(g.0.clone()).unwrap();
    assert!(read(&*e, g.0.hash, 1, 0, false) == g.1[..g.2[0]]);
}

/// Диск закрытой раздачи занят: сеть отвечает остальным, а та же раздача, открытая снова, дожидается его и видит свой кэш.
#[test]
fn a_busy_disk_does_not_hold_the_network() {
    let a = Dir::new("busy-disk");
    let (f, g) = (film(60), film(61));
    let (e, _) = seed(&a.0, &[&f, &g], |_| {});
    let hold = crate::disk::hold(f.0.hash.0);
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    assert!(r.next(0, 1000, Duration::from_secs(5)).unwrap().is_some());
    let began = Instant::now();
    e.close(f.0.hash, false).unwrap();
    e.add(f.0.clone()).unwrap();
    assert!(e.peers(g.0.hash).is_some() && e.peers(f.0.hash).is_some(), "сеть отвечает");
    assert!(began.elapsed() < Duration::from_secs(1));
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    assert!(r.next(0, 1000, Duration::from_millis(300)).unwrap().is_none(), "прежний поток диска ещё не закончил");
    drop(hold);
    assert!(r.next(0, 1000, Duration::from_secs(5)).unwrap().is_some(), "кэш на месте: качать не у кого");
}

/// Раздачу стирают, диск ещё занят, а поток сети упал и поднялся: открытая заново раздача ждёт конца уборки.
#[test]
fn erasing_outlives_a_fallen_network() {
    let (a, b) = (Dir::new("late-fall-a"), Dir::new("late-fall-b"));
    let (f, g) = (film(62), film(63));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    let add = |x: &(Source, Vec<u8>, [usize; 2])| e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
    add(&f);
    add(&g);
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
    let hold = crate::disk::hold(f.0.hash.0);
    e.close(f.0.hash, true).unwrap();
    crate::disk::lock(&FALLS).push((e.port(), g.0.hash.0, "сеть"));
    wait("сеть упала", || e.get(g.0.hash).is_none());
    add(&f);
    let mut r = e.open(f.0.hash, 2, ReadOptions { unverified: false }).unwrap();
    assert!(r.next(0, 1000, Duration::from_millis(300)).unwrap().is_none(), "папку ещё стирают");
    drop((r, hold));
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
    let dir = b.0.join(f.0.hash.to_string());
    assert!(std::fs::read_dir(&dir).is_ok_and(|d| d.count() > 0), "новый кэш на месте");
}

#[test]
fn erase_reaches_closed_torrents() {
    let (a, b) = (Dir::new("late-a"), Dir::new("late-b"));
    let (f, g) = (film(12), film(13));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    let dir = |x: &(Source, Vec<u8>, [usize; 2])| b.0.join(x.0.hash.to_string());
    for x in [&f, &g] {
        e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
        assert!(read(&*e, x.0.hash, 1, 0, false) == x.1[..x.2[0]]);
        e.close(x.0.hash, false).unwrap();
    }
    assert!(dir(&f).exists() && dir(&g).exists());
    e.close(f.0.hash, true).unwrap();
    wait("стёрта", || !dir(&f).exists());
    assert!(dir(&g).join("0.ok").exists(), "соседняя цела");
    e.close(f.0.hash, true).unwrap(); // папки уже нет — не ошибка
    assert!(matches!(e.close(f.0.hash, false), Err(Error::NoTorrent)));
    // стирают и открывают одновременно: открытая последней должна работать
    std::thread::scope(|t| {
        t.spawn(|| (0..100).for_each(|_| e.close(f.0.hash, true).unwrap()));
        t.spawn(|| (0..100).for_each(|_| e.add(f.0.clone()).unwrap()));
    });
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
}

#[test]
fn preload_brings_both_ends() {
    let (a, b) = (Dir::new("pre-a"), Dir::new("pre-b"));
    let f = film(4);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.preload(f.0.hash, 1, 300_000).unwrap();
    assert_eq!(e.get(f.0.hash).unwrap().stats.preload_size, 300_000);
    wait("предзагрузка", || e.get(f.0.hash).unwrap().stats.preload_size == 0);
    assert_eq!(e.get(f.0.hash).unwrap().stats.preloaded, 300_000);
    e.preload(f.0.hash, 2, 300_000).unwrap();
    e.preload(f.0.hash, 2, 0).unwrap();
    let s = e.get(f.0.hash).unwrap().stats;
    assert_eq!((s.preload_size, s.preloaded), (0, 0));
}

#[test]
fn busy_port_and_bad_info_are_errors() {
    let d = Dir::new("busy");
    let set = settings(&d.0);
    let _l = std::net::TcpListener::bind(("0.0.0.0", set.port)).unwrap();
    assert!(matches!(launch(&set, |_| {}).err(), Some(Error::Io(_))));
    let e = launch(&settings(&d.0), |_| {}).unwrap();
    let (mut f, ..) = film(5);
    f.info[20] ^= 1;
    assert!(matches!(e.add(f), Err(Error::BadLink)));
    assert!(matches!(e.close(Hash([1; 20]), false), Err(Error::NoTorrent)));
}

#[test]
fn torrent_file_is_checked() {
    let (f, ..) = film(7);
    let mut t = b"d8:announce10:udp://a:804:info".to_vec();
    t.extend(&f.info);
    t.push(b'e');
    let s = crate::torrent_file(&t).unwrap();
    assert_eq!((s.hash, s.info.len(), &s.trackers[..]), (f.hash, f.info.len(), &["udp://a:80".to_string()][..]));
    // обрезанный в любом месте, пустой, с вложенностью без конца и с огромной длиной — ошибка, а не падение
    assert!((0..t.len() - 1).all(|n| crate::torrent_file(&t[..n]).is_err()));
    for bad in [
        &b"l".repeat(1 << 20)[..],
        b"d4:infod6:pieces99999999999:",
        b"d4:infod6:lengthi-1e4:name1:a12:piece lengthi16384e6:pieces0:ee",
        b"d4:infodee",
    ] {
        assert!(crate::torrent_file(bad).is_err());
    }
    // любой испорченный байт — тоже
    let mut x = 1u32;
    for _ in 0..3000 {
        let mut b = t.clone();
        for _ in 0..3 {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let i = (x >> 8) as usize % 200.min(b.len());
            b[i] = (x >> 3) as u8;
        }
        let _ = crate::torrent_file(&b);
    }
}

#[test]
fn old_cache_counts_and_leaves_first() {
    let d = Dir::new("old");
    let old = d.0.join("ab".repeat(20));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("0"), vec![0; 3 << 20]).unwrap(); // кусок прежнего TorrServer
    std::fs::write(old.join("note.txt"), "чужое").unwrap();
    let e = launch(&Settings { cache_size: 1 << 20, ..settings(&d.0) }, |_| {}).unwrap();
    wait("старый кусок стёрт", || !old.join("0").exists());
    assert!(old.join("note.txt").exists());
    drop(e);
}

#[test]
fn disk_failure_does_not_stop_the_engine() {
    let (a, b) = (Dir::new("disk-a"), Dir::new("disk-b"));
    let f = film(6);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let dir = b.0.join(f.0.hash.to_string());
    std::thread::sleep(Duration::from_millis(200));
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "").unwrap(); // просто удалённую папку сервер создал бы снова
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::from_secs(2)), Ok(None)));
    std::fs::remove_file(&dir).unwrap();
    assert!(read(&*e, f.0.hash, 1, 0, true) == f.1[..f.2[0]]);
}

/// Пир, который говорит что хочет: рукопожатие без шифра и словарь расширений. `add` только ставит раздачу в очередь
/// потоку сети: пока он её не взял, рукопожатие с ней обрывают, поэтому стучимся до ответа.
fn liar(e: &Settings, h: Hash, dict: &str) -> TcpStream {
    caller(e, h, 0, dict)
}

/// `flags` — последний байт признаков в рукопожатии.
fn caller(e: &Settings, h: Hash, flags: u8, dict: &str) -> TcpStream {
    named(e, h, flags, e.port as u32, dict)
}

/// `id` — чем этот пир отличается от остальных с того же адреса.
fn named(e: &Settings, h: Hash, flags: u8, id: u32, dict: &str) -> TcpStream {
    let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\x10\0"[..], &[flags], &h.0, b"-XX0000-", &data(12, id)].concat();
    let knock = || {
        let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, e.port))?;
        c.write_all(&hello)?;
        c.read_exact(&mut [0; 68])?;
        Ok::<_, std::io::Error>(c)
    };
    let mut c = None;
    wait("раздача ответила на рукопожатие", || {
        c = knock().ok();
        c.is_some()
    });
    let mut c = c.unwrap();
    say(&mut c, 20, &[b"\0", dict.as_bytes()].concat());
    c
}

fn say(c: &mut TcpStream, id: u8, body: &[u8]) {
    let _ = c.write_all(&[&(body.len() as u32 + 1).to_be_bytes()[..], &[id], body].concat());
}

#[test]
fn wrong_size_of_info_does_not_block_a_magnet() {
    let (a, b) = (Dir::new("liar-a"), Dir::new("liar-b"));
    let f = film(8);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _c = liar(&set, f.0.hash, "d1:md11:ut_metadatai2ee13:metadata_sizei1000000ee");
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(20)).is_some());
}

#[test]
fn blocks_nobody_asked_for_are_not_taken() {
    let b = Dir::new("unasked");
    let f = film(9);
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::ZERO), Ok(None)));
    let mut c = liar(&set, f.0.hash, "d1:mde4:reqqi2ee"); // у него можно просить только два блока
    say(&mut c, 5, &[255; 5]);
    say(&mut c, 1, &[]);
    wait("пир дал качать", || e.peers(f.0.hash).unwrap().len() == 1);
    std::thread::sleep(Duration::from_millis(300));
    let block = |n: u32| [&0u32.to_be_bytes()[..], &(n * 16384).to_be_bytes(), &[7; 16384]].concat();
    say(&mut c, 7, &block(3));
    std::thread::sleep(Duration::from_millis(300));
    assert!(matches!(r.next(3 * 16384, 1000, Duration::from_millis(200)), Ok(None)), "непрошеный блок отдан плееру");
    say(&mut c, 7, &block(0));
    assert!(matches!(r.next(0, 1000, Duration::from_secs(5)), Ok(Some(_))), "а прошеный — нет");
}

#[test]
fn rubbish_from_peers_does_not_stop_the_engine() {
    let (a, b) = (Dir::new("junk-a"), Dir::new("junk-b"));
    let f = film(10);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    for i in 0..60u32 {
        let mut c = liar(&set, f.0.hash, "d1:md11:ut_metadatai2e6:ut_pexi1eee");
        let junk = data(400, i + 1);
        for (k, m) in junk.chunks(20).enumerate() {
            say(&mut c, m[0] % 21, &m[1..1 + k % 14]);
        }
        for d in [
            "d8:msg_typei0e5:piecei99999999999999e",
            "d8:msg_typei1e5:piecei-1ee",
            "d5:added9999:",
            "d8:msg_typei0e5:piecei18446744073709551615ee",
        ] {
            say(&mut c, 20, &[&[2 - (i % 2) as u8], d.as_bytes()].concat());
        }
        (0..500).for_each(|_| say(&mut c, 20, b"\x02d8:msg_typei0e5:piecei0ee")); // ответы не забирает
        let _ = c.write_all(&junk);
    }
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(read(&*e, f.0.hash, 2, 0, true) == f.1[f.2[0]..]);
}

#[test]
fn speed_test_ignores_the_limit_and_ends_itself() {
    let (a, b) = (Dir::new("speed-a"), Dir::new("speed-b"));
    let f = film(11);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&Settings { down_limit: 20_000, ..settings(&b.0) }, |_| {}).unwrap();
    let (h, long) = (f.0.hash, Duration::from_secs(60));
    // описание приходит вторым добавлением, без пиров
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    assert!(matches!(e.speed_test(h, long, 1), Err(Error::NoTorrent)));
    e.add(f.0.clone()).unwrap();
    e.wait_info(h, Duration::from_secs(5)).unwrap();
    e.speed_test(h, long, u64::MAX / 2).unwrap();
    assert!(e.speed_test(h, long, 1).is_err(), "вторая сразу");
    e.speed_test(h, long, 0).unwrap();
    wait("проверку прервали", || e.speed_test(h, Duration::from_millis(500), 1 << 30).is_ok());
    wait("время вышло", || e.speed_test(h, long, 1 << 30).is_ok());
    e.add(magnet(&f.0, addr)).unwrap();
    // 2,2 МБ на 20 КБ/с шли бы почти две минуты
    wait("скачано без предела", || e.get(h).unwrap().stats.loaded == f.1.len() as u64);
    wait("кончилась сама", || e.speed_test(h, long, 1).is_ok());
}

#[test]
fn cache_in_memory() {
    let a = Dir::new("mem-a");
    let f = film(12);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let memory = |size| Settings { cache_dir: None, peers_file: None, cache_size: size, ..settings(&a.0) };
    // мало места: фильм целиком не влезает, а читается верно
    let small = launch(&memory(512 << 10), |_| {}).unwrap();
    small.add(magnet(&f.0, addr)).unwrap();
    small.wait_info(f.0.hash, Duration::from_secs(20)).unwrap();
    for unverified in [true, false] {
        assert!(read(&*small, f.0.hash, 1, 0, unverified) == f.1[..f.2[0]]);
        wait("лишнее вытеснено", || small.get(f.0.hash).unwrap().stats.loaded <= 512 << 10);
    }
    // предзагрузка почти во весь кэш, двумя частями
    small.preload(f.0.hash, 2, 1 << 30).unwrap();
    wait("предзагрузка", || small.get(f.0.hash).unwrap().stats.preload_size == 0);
    // места много: из памяти раздаём другому
    let set = memory(64 << 20);
    let big = launch(&set, |n| n.w.generous = true).unwrap();
    big.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    read(&*big, f.0.hash, 1, 0, true);
    read(&*big, f.0.hash, 2, 0, true);
    let last = launch(&memory(64 << 20), |_| {}).unwrap();
    last.add(magnet(&f.0, (Ipv4Addr::LOCALHOST, set.port).into())).unwrap();
    last.wait_info(f.0.hash, Duration::from_secs(20)).unwrap();
    assert!(read(&*last, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
    last.close(f.0.hash, true).unwrap();
    assert!(last.get(f.0.hash).is_none());
}

/// Кэш стёрли руками, пока раздача открыта: качаем заново, а не ждём вечно.
#[test]
fn cache_deleted_behind_our_back() {
    let (a, b) = (Dir::new("gone-a"), Dir::new("gone-b"));
    let f = film(13);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    read(&*e, f.0.hash, 1, 0, false);
    let dir = b.0.join(f.0.hash.to_string());
    std::fs::read_dir(&dir).unwrap().flatten().for_each(|x| std::fs::remove_file(x.path()).unwrap());
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
}

/// Лжец называет огромный размер и тянет время, присылая по части: честного размера это не задерживает.
#[test]
fn a_dribbling_liar_does_not_hold_a_magnet() {
    let (a, b) = (Dir::new("dribble-a"), Dir::new("dribble-b"));
    let f = film(41);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut c = liar(&set, f.0.hash, "d1:md11:ut_metadatai2ee13:metadata_sizei16777216ee");
    std::thread::spawn(move || {
        for k in 0..60 {
            std::thread::sleep(Duration::from_secs(1));
            say(&mut c, 20, &[format!("\x02d8:msg_typei1e5:piecei{k}e10:total_sizei16777216ee").as_bytes(), &[7; 16384]].concat());
        }
    });
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(20)).is_some());
}

/// Все раздающие отвечают через `late` секунд, дольше, чем мы ждём до просьбы к следующему: описание всё равно собираем.
fn slow_answers(name: &str, late: u64) {
    let b = Dir::new(name);
    let f = film(43);
    let info = f.0.info.clone();
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    for i in 0..3 {
        let mut c = named(&set, f.0.hash, 0, 70_000 + i, &format!("d1:md11:ut_metadatai2ee13:metadata_sizei{}ee", info.len()));
        let info = info.clone();
        std::thread::spawn(move || {
            loop {
                let ask = hear(&mut c, 20);
                let text = String::from_utf8_lossy(&ask).to_string();
                let Some(k) = text.split("5:piecei").nth(1).and_then(|t| t.split('e').next()).and_then(|t| t.parse::<usize>().ok()) else {
                    continue;
                };
                let part = info[k * 16384..].chunks(16384).next().unwrap().to_vec();
                let (mut c, all) = (c.try_clone().unwrap(), info.len());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs(late));
                    let head = format!("\x02d8:msg_typei1e5:piecei{k}e10:total_sizei{all}ee");
                    say(&mut c, 20, &[head.as_bytes(), &part].concat());
                });
            }
        });
    }
    assert!(e.wait_info(f.0.hash, Duration::from_secs(40)).is_some());
}

#[test]
fn a_magnet_from_slow_peers_opens() {
    slow_answers("slow-3", 3);
}

#[test]
fn a_magnet_from_very_slow_peers_opens() {
    slow_answers("slow-7", 7);
}

/// Девять пиров назвали верный размер и молчат, отвечает только десятый: до него доходим быстро.
#[test]
fn silent_peers_do_not_hold_a_magnet() {
    let (a, b) = (Dir::new("silent-a"), Dir::new("silent-b"));
    let f = film(46);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    let dict = format!("d1:md11:ut_metadatai2ee13:metadata_sizei{}ee", f.0.info.len());
    let _c: Vec<TcpStream> = (0..9).map(|i| named(&set, f.0.hash, 0, 70_000 + i, &dict)).collect();
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(30)).is_some());
}

/// Трое молчат, а настоящий первую просьбу потерял: очередь доходит до него снова, а не стоит на первом молчащем.
#[test]
fn a_lost_first_ask_does_not_stop_a_magnet() {
    let b = Dir::new("lost-ask");
    let f = film(47);
    let info = f.0.info.clone();
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    let dict = format!("d1:md11:ut_metadatai2ee13:metadata_sizei{}ee", info.len());
    let _c: Vec<TcpStream> = (0..3).map(|i| named(&set, f.0.hash, 0, 70_000 + i, &dict)).collect();
    let mut c = named(&set, f.0.hash, 0, 70_003, &dict);
    std::thread::spawn(move || {
        c.set_read_timeout(None).unwrap();
        let mut n = 0;
        loop {
            let mut len = [0; 4];
            c.read_exact(&mut len).unwrap();
            let mut m = vec![0; u32::from_be_bytes(len) as usize];
            c.read_exact(&mut m).unwrap();
            if m.first() != Some(&20) || !String::from_utf8_lossy(&m).contains("msg_typei0e") {
                continue;
            }
            n += 1;
            if n > 1 {
                let head = format!("\x02d8:msg_typei1e5:piecei0e10:total_sizei{}ee", info.len());
                say(&mut c, 20, &[head.as_bytes(), &info].concat());
            }
        }
    });
    assert!(e.wait_info(f.0.hash, Duration::from_secs(90)).is_some());
}

/// Четверо пришли раньше и называют всё новые размеры: место для настоящего всё равно найдётся.
#[test]
fn liars_that_change_the_size_do_not_hold_a_magnet() {
    let (a, b) = (Dir::new("sizes-a"), Dir::new("sizes-b"));
    let f = film(44);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    let size = |n: usize| format!("d1:md11:ut_metadatai2ee13:metadata_sizei{n}ee");
    for i in 0..4 {
        let mut c = named(&set, f.0.hash, 0, 70_000 + i as u32, &size(1_000_000 + i));
        std::thread::spawn(move || {
            for k in 1..60 {
                std::thread::sleep(Duration::from_secs(1));
                say(&mut c, 20, &[b"\0", size(1_000_000 + i + 10 * k).as_bytes()].concat());
            }
        });
    }
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(20)).is_some());
}

/// Четверо назвали большой размер и присылают по 16 КБ в секунду: место для настоящего освобождается быстро.
#[test]
fn slow_liars_do_not_hold_a_magnet() {
    let (a, b) = (Dir::new("slow-a"), Dir::new("slow-b"));
    let f = film(48);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    for i in 0..4 {
        let size = 4_000_000 + i;
        let mut c = named(&set, f.0.hash, 0, 70_000 + i, &format!("d1:md11:ut_metadatai2ee13:metadata_sizei{size}ee"));
        std::thread::spawn(move || {
            for k in 0..60 {
                std::thread::sleep(Duration::from_secs(1));
                say(&mut c, 20, &[format!("\x02d8:msg_typei1e5:piecei{k}e10:total_sizei{size}ee").as_bytes(), &[7; 16384]].concat());
            }
        });
    }
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(25)).is_some());
}

/// Описание с верным хешем, но с куском не по правилам: раздача закрывается сразу, а не ждёт вечно.
#[test]
fn a_magnet_we_cannot_play_ends_at_once() {
    let b = Dir::new("unfit");
    let info = [&b"d6:lengthi150000e4:name1:a12:piece lengthi100000e6:pieces40:"[..], &[1; 40], b"e"].concat();
    let hash = Hash(crate::mse::sha1(&[&info]));
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { hash, name: "a".into(), trackers: vec![], peers: vec![], info: vec![] }).unwrap();
    let mut c = liar(&set, hash, &format!("d1:md11:ut_metadatai2ee13:metadata_sizei{}ee", info.len()));
    while !hear(&mut c, 20).starts_with(b"\x02d8:msg_typei0e") {}
    say(&mut c, 20, &[format!("\x02d8:msg_typei1e5:piecei0e10:total_sizei{}ee", info.len()).as_bytes(), &info].concat());
    let began = Instant::now();
    assert!(e.wait_info(hash, Duration::from_secs(20)).is_none());
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(e.get(hash).is_none());
}

/// Назвал размер и молчит, а место у нас одно: оно достаётся следующему.
#[test]
fn a_silent_liar_leaves_the_only_seat() {
    let (a, b) = (Dir::new("seat-a"), Dir::new("seat-b"));
    let f = film(42);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = Settings { connections: 1, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _c = liar(&set, f.0.hash, "d1:md11:ut_metadatai2ee13:metadata_sizei1000000ee");
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(40)).is_some());
}

/// Пир знает размер описания, но не умеет его отдавать: выбирать его незачем.
#[test]
fn magnet_does_not_wait_for_a_peer_without_the_extension() {
    let (a, b) = (Dir::new("mute-a"), Dir::new("mute-b"));
    let f = film(14);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = Settings { connections: 1, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { info: vec![], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _c = liar(&set, f.0.hash, "d1:mde13:metadata_sizei1000ee"); // занял единственное место
    std::thread::sleep(Duration::from_millis(300));
    e.add(magnet(&f.0, addr)).unwrap();
    assert!(e.wait_info(f.0.hash, Duration::from_secs(30)).is_some());
}

/// Испорченный блок: с «сразу» он доходит до плеера, с «только проверенное» — никогда.
#[test]
fn only_checked_data_when_asked() {
    let (a, b) = (Dir::new("checked-a"), Dir::new("checked-b"));
    let f = film(20);
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut now = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    let mut safe = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    assert!(matches!(now.next(0, 1000, Duration::ZERO), Ok(None)) && matches!(safe.next(0, 1000, Duration::ZERO), Ok(None)));
    let mut c = liar(&set, f.0.hash, "d1:mde4:reqqi2ee");
    say(&mut c, 5, &[255; 5]);
    say(&mut c, 1, &[]);
    wait("пир дал качать", || e.peers(f.0.hash).unwrap().len() == 1);
    std::thread::sleep(Duration::from_millis(300));
    say(&mut c, 7, &[&[0; 8][..], &[7; 16384]].concat());
    assert!(matches!(now.next(0, 1000, Duration::from_secs(5)), Ok(Some(_))));
    assert!(matches!(safe.next(0, 1000, Duration::from_millis(500)), Ok(None)), "непроверенное отдано");
    drop((c, now, safe));
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
}

/// Сытая раздача не забирает скорость у той, которую только открыли.
#[test]
fn speed_is_counted_for_each_torrent() {
    let (a, b) = (Dir::new("each-a"), Dir::new("each-b"));
    let (f, g) = (film(41), film(42));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let mut set = settings(&b.0);
    let rule = |until, fixed| PaceRule { until, speed: PaceSpeed { fixed, bitrates: 0.0 } };
    let ms = Duration::from_millis;
    let (smooth, slow_down, speed_up, player_gap) = (ms(0), ms(1), ms(1), ms(500));
    // Сытой почти ничего не положено: сколько бы ни шёл тест, скачанное ею — чужая доля.
    let rules = vec![rule(Until::Size(200_000), 400e3), rule(Until::Always, 1e3)];
    set.pace = Some(Pace { rules, smooth, slow_down, speed_up, player_gap });
    set.down_limit = 1_000_000; // пока плеер ждёт, действует только он
    let e = launch(&set, |_| {}).unwrap();
    let loaded = |x: &(Source, Vec<u8>, [usize; 2])| e.get(x.0.hash).unwrap().stats.loaded;
    let (mut readers, mut at) = (vec![], None);
    for x in [&f, &g] {
        e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
        let mut r = e.open(x.0.hash, 1, ReadOptions { unverified: true }).unwrap();
        assert!(matches!(r.next(0, 1000, Duration::from_secs(10)), Ok(Some(_))), "раздаче не досталось ничего");
        readers.push(r);
        wait("раздача набрала запас", || loaded(x) >= 200_000);
        if at.is_none() {
            // После порога скорость спадает не сразу.
            wait("сытая успокоилась", || {
                let was = at.replace(loaded(x));
                std::thread::sleep(ms(500));
                was == Some(loaded(x))
            });
        }
    }
    let more = loaded(&f) - at.unwrap();
    assert!(more < loaded(&g) / 2, "сытая раздача скачала ещё {more} байт, пока вторая — {}", loaded(&g));
}

/// Доля кэша — ровно два куска: окно всё равно заходит в следующий, иначе плеер вставал бы на каждой границе.
#[test]
fn tight_cache_still_looks_ahead() {
    let (a, b) = (Dir::new("tight-a"), Dir::new("tight-b"));
    let f = film(45);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    for memory in [true, false] {
        let mut set = Settings { cache_size: 2 * PIECE as u64, ..settings(&b.0) };
        if memory {
            set.cache_dir = None;
        }
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        let mut players: Vec<_> = (0..2).map(|_| e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap()).collect();
        let at = [0, 4 * PIECE as u64];
        for (r, at) in players.iter_mut().zip(at) {
            assert!(matches!(r.next(at, 1000, Duration::from_secs(10)), Ok(Some(_))));
        }
        let have = |p: u32| e.cache(f.0.hash).unwrap().list.iter().any(|x| x.id == p && x.have > 0);
        wait("следующий кусок качается заранее", || have(1) && have(5));
    }
}

/// IPv6 выключен — соседа по IPv6 не принимаем, даже если порт его слышит.
#[test]
fn no_ipv6_when_it_is_off() {
    use std::net::Ipv6Addr;
    if std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).is_err() {
        return;
    }
    let any = |port| SocketAddr::from((Ipv6Addr::UNSPECIFIED, port));
    for ipv6 in [true, false] {
        let a = Dir::new("v6-off");
        let f = film(43);
        let port = std::net::TcpListener::bind(any(0)).unwrap().local_addr().unwrap().port();
        let e = launch(&Settings { listen: Some(any(port)), ipv6, ..settings(&a.0) }, |_| {}).unwrap();
        e.add(f.0.clone()).unwrap();
        let hi = [&b"\x13BitTorrent protocol\0\0\0\0\0\0\0\0"[..], &f.0.hash.0, &[7; 20]].concat();
        let greets = |ip: std::net::IpAddr| {
            let mut c = TcpStream::connect((ip, port)).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            c.write_all(&hi).is_ok() && c.read_exact(&mut [0; 68]).is_ok()
        };
        // По IPv4 отвечают всегда; заодно ждём, пока раздача откроется.
        wait("ответ по IPv4", || greets(Ipv4Addr::LOCALHOST.into()));
        assert_eq!(greets(Ipv6Addr::LOCALHOST.into()), ipv6);
    }
}

/// Предел кэша общий: предзагрузки нескольких раздач сразу делят его между собой.
#[test]
fn preloads_together_fit_the_cache() {
    let a = Dir::new("many-a");
    let films: Vec<_> = (30..34).map(film).collect();
    let (_s, addr) = seed(&a.0, &films.iter().collect::<Vec<_>>(), |_| {});
    // Лишнее убираем не мгновенно: в памяти раз в 50 мс, на диске раз в полсекунды.
    for (memory, size, late) in [(false, 3_000_000u64, 600_000), (true, 3_000_000, 200_000), (true, 200_000, 0)] {
        let b = Dir::new("many-b");
        let mut set = Settings { cache_size: size, down_limit: 1_000_000, ..settings(&b.0) };
        if memory {
            set.cache_dir = None;
        }
        let e = launch(&set, |_| {}).unwrap();
        let hashes: Vec<Hash> = films.iter().map(|f| f.0.hash).collect();
        for f in &films {
            e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
            e.preload(f.0.hash, 1, 2_500_000).unwrap();
        }
        let filled = || hashes.iter().flat_map(|h| e.cache(*h).unwrap().list).map(|p| p.have).sum::<u64>();
        let mut most = 0;
        wait("все предзагрузки закончились", || {
            most = most.max(filled());
            hashes.iter().all(|h| e.get(*h).unwrap().stats.preload_size == 0)
        });
        assert!(most <= size + late, "в кэше {most} при пределе {size}, память: {memory}");
        wait("в кэше не больше предела", || filled() <= size);
        assert!(size < 1_000_000 || filled() > size / 2, "место пропадает: {}", filled());
    }
}

#[test]
fn speed_follows_the_stock() {
    let (a, b) = (Dir::new("pace-a"), Dir::new("pace-b"));
    let f = film(21);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let mut set = settings(&b.0);
    let rule = |until, fixed| PaceRule { until, speed: PaceSpeed { fixed, bitrates: 0.0 } };
    let ms = Duration::from_millis;
    set.pace = Some(Pace {
        rules: vec![rule(Until::Size(300_000), 600e3), rule(Until::Always, 20e3)],
        smooth: ms(0),
        slow_down: ms(1),
        speed_up: ms(1),
        player_gap: ms(500),
    });
    set.down_limit = 600_000; // пока плеер ждёт, действует только он
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::from_secs(20)), Ok(Some(_))));
    let loaded = || e.get(f.0.hash).unwrap().stats.loaded;
    // Правило замечает запас через 0,5-0,8 с: к этому времени около 750 КБ. Без правила за 3 с пришло бы 1,8 МБ.
    std::thread::sleep(Duration::from_secs(3));
    assert!((300_000..1_300_000).contains(&loaded()), "запас набран, а скорость прежняя: {}", loaded());
    set.pace = None;
    assert!(e.configure(&set).unwrap());
    wait("без правил — полная скорость", || loaded() >= 1_500_000);
}

/// Чужой шлёт блоки, о которых не просили: закачка у остальных идёт как шла, а предел скорости им не занят.
#[test]
fn blocks_nobody_asked_for_do_not_stop_the_rest() {
    use std::io::Write;
    let (a, b) = (Dir::new("junk-a"), Dir::new("junk-b"));
    let f = film(51);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = Settings { down_limit: 1_000_000, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (hash, port, end) = (f.0.hash.0, set.port, stop.clone());
    let bad = std::thread::spawn(move || {
        let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\0\0\0"[..], &hash, b"-XX0000-abcdefghijkl"].concat();
        let block = [&[0, 0, 0x40, 9, 7, 0, 0, 0, 1, 0, 0, 0, 0][..], &[7; 16 << 10]].concat();
        let mut sent = 0;
        while !end.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", port)) else { continue };
            if c.write_all(&hello).is_err() {
                continue;
            }
            while !end.load(std::sync::atomic::Ordering::Relaxed) && c.write_all(&block).is_ok() {
                sent += 1;
            }
        }
        sent
    });
    std::thread::sleep(Duration::from_millis(500));
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    // Займи чужой поток предел — не дочитали бы и за 30 с. Точный счёт — в `peer.rs`: на занятых ядрах время не судья.
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let sent = bad.join().unwrap();
    assert!(sent > 60, "чужой ничего не прислал: {sent}");
}

/// Пиры и трекеры через прокси: по имени, которое знает только он. Прокси пропал на ходу — мимо него не качаем.
#[test]
fn everything_goes_through_the_proxy() {
    use std::sync::atomic::Ordering::Relaxed;
    let (a, b) = (Dir::new("proxy-a"), Dir::new("proxy-b"));
    let f = film(61);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let (port, n) = crate::proxy::tests::socks5();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let asked = Arc::new(std::sync::Mutex::new(vec![]));
    let asked2 = asked.clone();
    let tracker = format!("http://tracker.test:{}/ann", l.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut b = [0; 2000];
            let n = c.read(&mut b).unwrap_or(0);
            asked2.lock().unwrap().push(String::from_utf8_lossy(&b[..n]).into_owned());
            let _ = c.write_all(
                &[&b"HTTP/1.0 200 OK\r\n\r\nd8:intervali900e5:peers6:\x7f\0\0\x01"[..], &addr.port().to_be_bytes(), b"e"].concat(),
            );
        }
    });
    let proxy = |url: String, mode| Some(ts_contract::Proxy { url, mode });
    let good = format!("socks5://127.0.0.1:{port}");
    let public_ipv4 = PublicIp::Is(Ipv4Addr::new(9, 8, 7, 6).into());
    let mut set = Settings { public_ipv4, proxy: proxy(good.clone(), ProxyMode::All), dht: true, down_limit: 600_000, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { trackers: vec![tracker], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::from_secs(20)), Ok(Some(_))));
    assert!(n.load(Relaxed) >= 2, "и трекер, и пир");
    assert!(!asked.lock().unwrap().concat().contains("9.8.7.6"), "свой адрес через прокси не называем");
    // Прокси пропал: старые соединения закрыты, новых нет.
    let all = f.1.len() as u64;
    set.proxy = proxy("socks5://127.0.0.1:1".into(), ProxyMode::All);
    e.configure(&set).unwrap();
    wait("пиров нет", || e.peers(f.0.hash).unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(500));
    let had = e.get(f.0.hash).unwrap().stats.loaded;
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_secs(2));
    assert!(e.get(f.0.hash).unwrap().stats.loaded == had && had < all, "качаем мимо прокси: {had}");
    // Только трекеры: пиры напрямую.
    let was = n.load(Relaxed);
    set.proxy = proxy(good, ProxyMode::Trackers);
    e.configure(&set).unwrap();
    drop(r);
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    // Пир ответил напрямую, трекер через прокси может быть ещё в пути.
    wait("трекер спросили через прокси", || {
        n.load(Relaxed) > was && asked.lock().unwrap().last().unwrap().contains("&ip=")
    });
    assert_eq!(n.load(Relaxed), was + 1);
    assert!(asked.lock().unwrap().last().unwrap().contains("&ip=9.8.7.6&ipv4=9.8.7.6"));
    // Такой прокси пирам не годится: качалка выключается.
    set.proxy = proxy("https://127.0.0.1:1".into(), ProxyMode::All);
    assert!(!e.configure(&set).unwrap() && e.get(f.0.hash).is_none() && matches!(launch(&set, |_| {}), Err(Error::Unsupported(_))));
}

/// Раздачу открыли раньше, чем скачался список: его трекеры добавляются к ней сами. Список идёт через прокси
/// (имя знает только он), а домашний адрес из списка никто не спрашивает.
#[test]
fn downloaded_trackers_join_an_open_torrent() {
    let (a, b) = (Dir::new("list-a"), Dir::new("list-b"));
    let f = film(62);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let (port, _) = crate::proxy::tests::socks5();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    let asked = Arc::new(std::sync::Mutex::new(String::new()));
    let asked2 = asked.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut b = [0; 2000];
            let n = c.read(&mut b).unwrap_or(0);
            let ask = String::from_utf8_lossy(&b[..n]).into_owned();
            let body = if ask.starts_with("GET /list ") {
                std::thread::sleep(Duration::from_millis(500));
                format!("http://127.0.0.1:{p}/announce?home\n\nhttp://tracker.test:{p}/ann\n").into_bytes()
            } else {
                [&b"d8:intervali900e5:peers6:\x7f\0\0\x01"[..], &addr.port().to_be_bytes(), b"e"].concat()
            };
            asked2.lock().unwrap().push_str(&ask);
            let _ = c.write_all(&[&b"HTTP/1.0 200 OK\r\n\r\n"[..], &body].concat());
        }
    });
    let set = Settings {
        proxy: Some(ts_contract::Proxy { url: format!("socks5://127.0.0.1:{port}"), mode: ProxyMode::All }),
        trackers: Trackers::Add,
        trackers_list: TrackersList::Url(format!("http://tracker.test:{p}/list")),
        ..settings(&b.0)
    };
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    std::thread::sleep(Duration::from_millis(500)); // запросы идут в разных потоках: домашний мог опоздать
    let asked = asked.lock().unwrap();
    assert!(asked.contains("GET /ann?info_hash=") && !asked.contains("home"), "{asked}");
}

/// Прокси включили позже сервера, uTP выключили на ходу: единственного пира зовём снова через секунды, а не минуту.
#[test]
fn peers_are_not_punished_for_the_proxy_and_utp() {
    let (a, b, c) = (Dir::new("again-a"), Dir::new("again-b"), Dir::new("again-c"));
    let f = film(71);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    // Порт занят, но пока никто не отвечает.
    let l = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    l.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, 0)).into()).unwrap();
    let place = l.local_addr().unwrap().as_socket().unwrap();
    let proxy = Some(ts_contract::Proxy { url: format!("socks5://{place}"), mode: ProxyMode::Peers });
    let e = launch(&Settings { proxy, ..settings(&b.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(e.get(f.0.hash).unwrap().stats.peers_active, 0);
    l.listen(16).unwrap();
    let (_, n) = crate::proxy::tests::socks5_on(l.into());
    wait("пир через ожившего прокси", || n.load(std::sync::atomic::Ordering::Relaxed) > 0);
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);

    let mut set = Settings { tcp: false, down_limit: 100_000, ..settings(&c.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 2, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::from_secs(20)), Ok(Some(_))));
    wait("пир по uTP", || e.get(f.0.hash).unwrap().stats.peers_utp == 1);
    (set.tcp, set.utp, set.down_limit) = (true, false, 0);
    e.configure(&set).unwrap();
    drop(r);
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
}

/// Пир обещал куски, но на просьбы молчит: через время просим заново, а не ждём вечно.
#[test]
fn ignored_requests_are_asked_again() {
    let b = Dir::new("mute");
    let f = film(72);
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut c = liar(&set, f.0.hash, "de");
    let n = f.1.len().div_ceil(PIECE);
    let bits: Vec<u8> = (0..n.div_ceil(8)).map(|i| (0..8).filter(|k| i * 8 + k < n).map(|k| 128 >> k).sum()).collect();
    say(&mut c, 5, &bits);
    say(&mut c, 1, &[]);
    let film = f.1.clone();
    let peer = std::thread::spawn(move || {
        let (mut ignored, mut taken_back) = (0, false);
        loop {
            let mut len = [0; 4];
            if c.read_exact(&mut len).is_err() {
                return (ignored, taken_back);
            }
            let mut m = vec![0; u32::from_be_bytes(len) as usize];
            c.read_exact(&mut m).unwrap();
            let num = |i: usize| u32::from_be_bytes(m[i..i + 4].try_into().unwrap()) as usize;
            match m.first() {
                Some(8) => taken_back = true,
                Some(6) if !taken_back => ignored += 1,
                Some(6) => {
                    let at = num(1) * PIECE + num(5);
                    say(&mut c, 7, &[&m[1..9], &film[at..at + num(9)]].concat());
                }
                _ => {}
            }
        }
    });
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
    drop(e);
    let (ignored, taken_back) = peer.join().unwrap();
    assert!(ignored > 0 && taken_back, "{ignored} {taken_back}");
}

/// Пир, который ждёт звонков, говорит только без шифра и имеет всё. `talk` получает номер разговора, соединение и фильм.
fn callee(f: &(Source, Vec<u8>, [usize; 2]), talk: impl Fn(usize, TcpStream, &[u8]) + Send + Sync + 'static) -> SocketAddr {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket2::SockRef::from(&l).set_recv_buffer_size(16 << 10).unwrap(); // окно собеседника маленькое
    let addr = l.local_addr().unwrap();
    let (h, film, talk) = (f.0.hash, Arc::new(f.1.clone()), Arc::new(talk));
    std::thread::spawn(move || {
        let mut n = 0;
        for c in l.incoming() {
            let (mut c, mut b) = (c.unwrap(), [0; 68]);
            if c.read_exact(&mut b[..20]).is_err() || b[..20] != *b"\x13BitTorrent protocol" || c.read_exact(&mut b[20..]).is_err() {
                continue;
            }
            n += 1;
            let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\0\0\0"[..], &h.0, b"-XX0000-", &data(12, 5)].concat();
            let _ = c.write_all(&hello);
            let k = film.len().div_ceil(PIECE);
            let bits: Vec<u8> = (0..k.div_ceil(8)).map(|i| (0..8).filter(|j| i * 8 + j < k).map(|j| 128 >> j).sum()).collect();
            say(&mut c, 5, &bits);
            say(&mut c, 1, &[]);
            let (film, talk) = (film.clone(), talk.clone());
            std::thread::spawn(move || talk(n, c, &film));
        }
    });
    addr
}

/// Отвечает на `n` просьб о блоках.
fn give(c: &mut TcpStream, film: &[u8], mut n: usize) {
    while n > 0 {
        let mut len = [0; 4];
        if c.read_exact(&mut len).is_err() {
            return;
        }
        let mut m = vec![0; u32::from_be_bytes(len) as usize];
        if c.read_exact(&mut m).is_err() {
            return;
        }
        if m.first() == Some(&6) {
            let num = |i: usize| u32::from_be_bytes(m[i..i + 4].try_into().unwrap()) as usize;
            let at = num(1) * PIECE + num(5);
            say(c, 7, &[&m[1..9], &film[at..at + num(9)]].concat());
            n -= 1;
        }
    }
}

/// Дорога к пирам пропала посреди фильма, как после перезапуска роутера: старое соединение молчит, но не закрыто, а новые
/// проходят. Звоним заново сами.
#[test]
fn a_lost_road_is_found_again() {
    let b = Dir::new("road");
    let f = film(83);
    let deaf = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let deaf2 = deaf.clone();
    let addr = callee(&f, move |n, mut c, film| {
        give(&mut c, film, if n == 1 { 8 } else { usize::MAX });
        if n == 1 {
            deaf2.store(ts_sys::net::deaf(&c), std::sync::atomic::Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(40));
        }
    });
    // QEMU, в котором идут тесты ARM, этого сведения о соединении не передаёт; на настоящем ARM ядро Linux то же самое.
    if ts_sys::net::unheard(&TcpStream::connect(addr).unwrap().into()).is_none() {
        eprintln!("пропущено: система не говорит, дошло ли отправленное");
        return;
    }
    let e = launch(&Settings { utp: false, ..settings(&b.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    let began = Instant::now();
    let _ = r.next(0, 1 << 20, Duration::from_secs(2));
    if !deaf.load(std::sync::atomic::Ordering::Relaxed) {
        eprintln!("пропущено: в этой системе дорогу не оборвать");
        return;
    }
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    assert!(began.elapsed() < Duration::from_secs(15), "ждали {:?}", began.elapsed());
}

/// Проводник пакетов до раздающего по uTP; `stop` — дальше не проводит ничего, будто программа там замерла.
fn guide(to: SocketAddr, stop: Arc<std::sync::atomic::AtomicBool>) -> SocketAddr {
    use std::net::UdpSocket;
    let bind = || {
        let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        Arc::new(s)
    };
    let (near, far, from) = (bind(), bind(), Arc::new(std::sync::Mutex::new(None)));
    let addr = near.local_addr().unwrap();
    for there in [true, false] {
        let (near, far, from, stop) = (near.clone(), far.clone(), from.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut b = [0; 2048];
            while let Ok((n, a)) = if there { near.recv_from(&mut b) } else { far.recv_from(&mut b) } {
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    continue;
                }
                if there {
                    *from.lock().unwrap() = Some(a);
                    let _ = far.send_to(&b[..n], to);
                } else if let Some(a) = *from.lock().unwrap() {
                    let _ = near.send_to(&b[..n], a);
                }
            }
        });
    }
    addr
}

/// Двое раздают по uTP. Замер один — соединение с ним остаётся; замерли оба — это обрыв, и ждать его четверть минуты,
/// как сам uTP, не нужно.
#[test]
fn one_frozen_utp_peer_stays_until_all_are_silent() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let (a, b, c) = (Dir::new("ice-a"), Dir::new("ice-b"), Dir::new("ice-c"));
    let f = film(89);
    let slow = |s: &mut Settings| s.up_limit = 60_000;
    let (_a, a_addr) = seed(&a.0, &[&f], slow);
    let (_b, b_addr) = seed(&b.0, &[&f], slow);
    let stop = [(); 2].map(|_| Arc::new(AtomicBool::new(false)));
    let (one, two) = (guide(a_addr, stop[0].clone()), guide(b_addr, stop[1].clone()));
    let e = launch(&Settings { tcp: false, ..settings(&c.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![one, two], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    let here = |a: SocketAddr| e.peers(f.0.hash).unwrap().iter().any(|p| p.addr == a);
    wait("оба подключены", || {
        let _ = r.next(0, 1 << 20, Duration::from_millis(50));
        here(one) && here(two)
    });
    let both = ts_contract::Origins { known: 2, met: 2, active: 2 };
    wait("оба из ссылки", || e.get(f.0.hash).unwrap().stats.origins[ts_contract::Origin::Link as usize] == both);
    std::thread::sleep(Duration::from_secs(1));
    stop[0].store(true, Relaxed);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(8) {
        let _ = r.next(0, 1 << 20, Duration::from_millis(50));
        assert!(here(one), "замерший пир отключён через {:?}", began.elapsed());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(here(two));
    stop[1].store(true, Relaxed);
    let began = Instant::now();
    wait("обрыв замечен", || !here(two));
    assert!(began.elapsed() < Duration::from_secs(10), "ждали {:?}", began.elapsed());
}

/// Живой, но молчащий пир позвонил второй раз: остаётся первое соединение.
#[test]
fn a_silent_living_peer_keeps_its_first_connection() {
    let b = Dir::new("twice");
    let f = film(88);
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    let mut first = named(&set, f.0.hash, 0, 5, "de");
    let n = f.1.len().div_ceil(PIECE);
    let bits: Vec<u8> = (0..n.div_ceil(8)).map(|i| (0..8).filter(|k| i * 8 + k < n).map(|k| 128 >> k).sum()).collect();
    say(&mut first, 5, &bits);
    say(&mut first, 1, &[]);
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    let _ = r.next(0, 1 << 20, Duration::from_secs(2)); // просим, а он молчит
    let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\x10\0\0"[..], &f.0.hash.0, b"-XX0000-", &data(12, 5)].concat();
    for _ in 0..8 {
        let mut second = TcpStream::connect((Ipv4Addr::LOCALHOST, set.port)).unwrap();
        second.write_all(&hello).unwrap();
        assert!(left(second, Instant::now()) < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(130));
    }
    first.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    while let Ok(n) = first.read(&mut [0; 4096]) {
        assert!(n > 0, "первое соединение закрыли");
    }
    assert_eq!(e.peers(f.0.hash).unwrap().len(), 1);
    let came = e.get(f.0.hash).unwrap().stats.origins[ts_contract::Origin::Incoming as usize];
    assert_eq!((came.met, came.active), (1, 1), "девять звонков одного пира");
}

/// Пир помолчал и сам положил трубку: дорога цела, и перезваниваем как обычно, а не тут же.
#[test]
fn a_peer_that_left_is_not_called_at_once() {
    let b = Dir::new("left");
    let f = film(87);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls2 = calls.clone();
    let addr = callee(&f, move |n, mut c, film| {
        calls2.store(n, std::sync::atomic::Ordering::Relaxed);
        give(&mut c, film, 8);
        std::thread::sleep(Duration::from_secs(3));
        c.shutdown(std::net::Shutdown::Both).unwrap();
    });
    let e = launch(&Settings { utp: false, ..settings(&b.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    let mut left = None;
    while left.is_none_or(|t: Instant| t.elapsed() < Duration::from_secs(2)) {
        let _ = r.next(1 << 20, 1 << 20, Duration::from_millis(100));
        if left.is_none() && calls.load(std::sync::atomic::Ordering::Relaxed) == 1 && e.peers(f.0.hash).unwrap().is_empty() {
            left = Some(Instant::now());
        }
    }
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// Единственный пир долго занят и молчит, но жив: соединения с ним не рвём (№10, №58). Наши блоки он тоже не читает.
#[test]
fn a_silent_but_living_peer_is_not_dropped() {
    let b = Dir::new("lazy");
    let f = film(84);
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls2 = calls.clone();
    let addr = callee(&f, move |n, mut c, film| {
        calls2.store(n, std::sync::atomic::Ordering::Relaxed);
        give(&mut c, film, 8);
        // Просит у нас то, что сам прислал, и не читает: его окно заполняется, и отправленное нами не уходит.
        say(&mut c, 2, &[]);
        std::thread::sleep(Duration::from_millis(1500));
        for i in 0..13u32 {
            say(&mut c, 6, &[0, i % 4 * 16384, 16384].map(u32::to_be_bytes).concat());
        }
        std::thread::sleep(Duration::from_secs(9));
        give(&mut c, film, usize::MAX);
    });
    let e = launch(&Settings { utp: false, ..settings(&b.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let began = Instant::now();
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    assert!(began.elapsed() > Duration::from_secs(8));
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
}

/// Обе стороны умеют и с шифром, и без: выбирает та, которой позвонили, и по умолчанию выбирает без шифра.
#[test]
fn called_side_chooses_the_cipher() {
    assert!(!Settings::default().encrypt_incoming);
    for (tcp, cipher) in [(true, false), (true, true), (false, false), (false, true)] {
        let (a, b) = (Dir::new("choice-a"), Dir::new("choice-b"));
        let f = film(82);
        let (_s, addr) = seed(&a.0, &[&f], |s| s.encrypt_incoming = cipher);
        // Звонящему его собственная настройка ничего не меняет. Шифр он предлагает, только если велели звонить с ним.
        let e = launch(&Settings { tcp, utp: !tcp, encrypt_incoming: !cipher, plain_first: false, ..settings(&b.0) }, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        assert!(read(&*e, f.0.hash, 2, 0, true) == f.1[f.2[0]..]);
        let peers = e.peers(f.0.hash).unwrap();
        assert!(peers.len() == 1 && peers[0].encrypted == cipher && peers[0].utp != tcp, "TCP {tcp}, шифр {cipher}: {peers:?}");
    }
}

/// С шифром: один из раздающих уходит посреди закачки, сеть останавливают тоже на ходу. Байты верны, ничего не виснет.
#[test]
fn an_encrypted_peer_leaves_in_the_middle() {
    for tcp in [true, false] {
        let (a, b, c) = (Dir::new("leaves-a"), Dir::new("leaves-b"), Dir::new("leaves-c"));
        let f = film(87);
        let tune = |s: &mut Settings| (s.encrypt, s.up_limit) = (true, 512 << 10);
        let ((first, one), (second, two)) = (seed(&a.0, &[&f], tune), seed(&b.0, &[&f], tune));
        let e = launch(&Settings { tcp, utp: !tcp, encrypt: true, ..settings(&c.0) }, |_| {}).unwrap();
        e.add(Source { peers: vec![one, two], ..f.0.clone() }).unwrap();
        std::thread::scope(|t| {
            let player = t.spawn(|| read(&*e, f.0.hash, 1, 0, true));
            wait("оба отдают", || e.peers(f.0.hash).unwrap().iter().filter(|p| p.encrypted && p.useful > 150_000).count() == 2);
            assert!(!player.is_finished());
            first.stop();
            assert!(player.join().unwrap() == f.1[..f.2[0]], "TCP {tcp}");
        });
        let mut r = e.open(f.0.hash, 2, ReadOptions { unverified: true }).unwrap();
        wait("второй файл пошёл", || r.next(0, 1 << 20, Duration::from_millis(300)).unwrap().is_some());
        e.stop();
        second.stop();
    }
}

/// Собеседник, который кладёт трубку, а если `rude` нет — молчит в неё. Записываем, какие звонки были без шифра.
fn hears(rude: bool) -> (SocketAddr, Arc<std::sync::Mutex<Vec<bool>>>) {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let (addr, calls) = (l.local_addr().unwrap(), Arc::new(std::sync::Mutex::new(vec![])));
    let calls2 = calls.clone();
    std::thread::spawn(move || {
        let mut held = vec![];
        for c in l.incoming() {
            let (mut c, mut b) = (c.unwrap(), [0; 20]);
            let plain = c.read_exact(&mut b).is_ok() && b == *b"\x13BitTorrent protocol";
            calls2.lock().unwrap().push(plain);
            if !rude {
                held.push(c);
            }
        }
    });
    (addr, calls)
}

/// Сами звоним сначала без шифра, а не приняли или промолчали в ответ — сразу с шифром. Настройка меняет порядок на ходу.
#[test]
fn calls_go_without_the_cipher_first() {
    assert!(Settings::default().plain_first);
    for (rude, first) in [(true, true), (true, false), (false, true)] {
        let (addr, calls) = hears(rude);
        let b = Dir::new("plain-first");
        let f = film(85);
        let mut set = Settings { utp: false, plain_first: first, ..settings(&b.0) };
        set.tuning.handshake_timeout = Duration::from_secs(1);
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        wait("второй звонок", || calls.lock().unwrap().len() >= 2);
        assert_eq!(calls.lock().unwrap()[..2], [first, !first], "кладёт трубку: {rude}");
        if rude {
            let n = calls.lock().unwrap().len();
            set.plain_first = !first;
            assert!(e.configure(&set).unwrap());
            wait("звонок по-новому", || calls.lock().unwrap().len() > n);
            assert_eq!(calls.lock().unwrap()[n], !first);
        }
    }
}

/// Пир признаёт только шифр: до него доходим вторым звонком.
#[test]
fn a_peer_that_wants_the_cipher_is_reached() {
    for tcp in [true, false] {
        let (a, b) = (Dir::new("strict-a"), Dir::new("strict-b"));
        let f = film(86);
        let (_s, addr) = seed(&a.0, &[&f], |s| s.encrypt = true);
        let e = launch(&Settings { tcp, utp: !tcp, ..settings(&b.0) }, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        let began = Instant::now();
        assert!(read(&*e, f.0.hash, 2, 0, true) == f.1[f.2[0]..]);
        assert!(began.elapsed() < Duration::from_secs(5), "TCP {tcp}: {:?}", began.elapsed());
        assert!(e.peers(f.0.hash).unwrap()[0].encrypted);
    }
}

/// «Только шифрованные»: ни одного открытого слова ни от нас, ни к нам, и это меняется на ходу.
#[test]
fn only_encrypted_connections() {
    use std::sync::Mutex;
    for tcp in [true, false] {
        whole("crypt", |s| (s.encrypt, s.tcp, s.utp) = (true, tcp, !tcp), true);
    }
    // Собеседник, который кладёт трубку: записываем, с чего начинается каждый звонок к нему.
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let calls = Arc::new(Mutex::new((0, 0))); // всего и открытых
    let calls2 = calls.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut b = [0; 20];
            let plain = c.unwrap().read_exact(&mut b).is_ok() && b == *b"\x13BitTorrent protocol";
            let mut n = calls2.lock().unwrap();
            *n = (n.0 + 1, n.1 + plain as usize);
        }
    });
    let b = Dir::new("crypt-only");
    let f = film(81);
    let mut set = Settings { encrypt: true, utp: false, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    wait("звонок с шифром", || calls.lock().unwrap().0 > 0);
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(calls.lock().unwrap().1, 0, "позвонили открыто");
    let hello = [&b"\x13BitTorrent protocol\0\0\0\0\0\x10\0\0"[..], &f.0.hash.0, &[7; 20]].concat();
    let mut c = TcpStream::connect((Ipv4Addr::LOCALHOST, set.port)).unwrap();
    c.write_all(&hello).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert!(
        c.read_exact(&mut [0; 1]).is_err_and(|e| !matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)),
        "открытого гостя приняли"
    );
    // Выключили: открытые снова годятся, и прежний отказ никого не держит.
    set.encrypt = false;
    assert!(e.configure(&set).unwrap());
    wait("открытый звонок", || calls.lock().unwrap().1 > 0);
    let _c = liar(&set, f.0.hash, "de");
    wait("открытый пир", || e.peers(f.0.hash).unwrap().len() == 1);
    // Включили: открытое соединение закрывается.
    set.encrypt = true;
    e.configure(&set).unwrap();
    wait("открытого пира нет", || e.peers(f.0.hash).unwrap().is_empty());
}

/// «Удалять кэш при закрытии»: свои папки — да, чужие файлы и кэш соседнего TorrServer — нет.
#[test]
fn cache_leaves_with_the_torrent() {
    let (a, b) = (Dir::new("clear-a"), Dir::new("clear-b"));
    let (f, g) = (film(91), film(92));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let mut set = Settings { clear_on_stop: true, ..settings(&b.0) };
    let dir = |x: &(Source, Vec<u8>, [usize; 2])| b.0.join(x.0.hash.to_string());
    let get = |e: &dyn Engine, x: &(Source, Vec<u8>, [usize; 2])| {
        e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
        assert!(read(e, x.0.hash, 2, 0, false) == x.1[x.2[0]..]);
        assert!(dir(x).exists());
    };
    let near = b.0.join("cd".repeat(20)); // кэш TorrServer, который работает рядом
    std::fs::create_dir_all(&near).unwrap();
    std::fs::write(near.join("0"), "кусок").unwrap();
    let e = launch(&set, |_| {}).unwrap();
    get(&*e, &f);
    // Плеер держит файл: Windows не даст переименовать папку, а раздачу тут же открывают снова.
    let held = std::fs::read_dir(dir(&f)).unwrap().flatten().map(|x| std::fs::File::open(x.path()).unwrap()).next();
    e.close(f.0.hash, false).unwrap();
    get(&*e, &f);
    drop(held);
    e.close(f.0.hash, false).unwrap();
    wait("закрыта — стёрта", || !dir(&f).exists());
    // Ту же раздачу качает соседний TorrServer: открыли по ссылке и закрыли, не дождавшись описания.
    let same = Hash([0xcd; 20]);
    e.add(Source { hash: same, info: vec![], peers: vec![], ..f.0.clone() }).unwrap();
    e.close(same, false).unwrap();
    get(&*e, &f);
    assert!(near.join("0").exists());
    get(&*e, &g);
    std::fs::write(dir(&g).join("note.txt"), "чужое").unwrap();
    e.stop();
    assert!(!dir(&f).exists(), "остановка дожидается уборки");
    let left: Vec<_> = std::fs::read_dir(dir(&g)).unwrap().flatten().map(|x| x.file_name()).collect();
    assert_eq!(left, ["note.txt"]);
    std::fs::remove_dir_all(dir(&g)).unwrap();
    // Сервер упал: стирает следующий запуск. Без настройки не стирает никто.
    set.clear_on_stop = false;
    let e = launch(&set, |_| {}).unwrap();
    get(&*e, &g);
    e.stop();
    assert!(dir(&g).exists());
    set.clear_on_stop = true;
    let e = launch(&set, |_| {}).unwrap();
    wait("остаток стёрт", || !dir(&g).exists());
    e.stop();
    assert!(near.join("0").exists());
    // Папку сначала переименовывают, а стирают следом, в своём потоке.
    wait("лишних папок нет", || std::fs::read_dir(&b.0).unwrap().flatten().filter(|x| x.path().is_dir()).count() == 1);
}

/// Скольким звонить сразу, решает настройка, и действует она на ходу. Пока смотрят, молчащие пускают ещё столько же.
#[test]
fn calls_at_once_follow_the_setting() {
    let a = Dir::new("half-open");
    let f = film(73);
    // Порты заняты, но никто не отвечает.
    let quiet: Vec<_> = (0..24).map(|_| std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()).collect();
    let peers = quiet.iter().map(|s| s.local_addr().unwrap()).collect();
    let mut set = Settings { tcp: false, ..settings(&a.0) };
    set.tuning.half_open = 3;
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers, ..f.0.clone() }).unwrap();
    let dialing = || e.get(f.0.hash).unwrap().stats.peers_dialing;
    wait("три звонка", || dialing() == 3);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(dialing(), 3, "никто не смотрит — спешить некуда");
    let mut player = e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap();
    assert!(player.next(0, 1, Duration::from_millis(10)).unwrap().is_none());
    wait("ещё три", || dialing() == 6);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(dialing(), 6, "больше двух очередей не ждём");
    set.tuning.half_open = 8;
    e.configure(&set).unwrap();
    wait("шестнадцать звонков", || dialing() == 16);
}

/// Сколько беречь по краям файла, решает `keep_ends`, но не больше восьмой части кэша.
#[test]
fn ends_of_the_film_stay_in_a_small_cache() {
    let a = Dir::new("ends-a");
    let f = film(74);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let left = |keep_ends| {
        let b = Dir::new("ends-b");
        let mut set = Settings { cache_size: 1 << 20, ..settings(&b.0) };
        set.tuning.keep_ends = keep_ends;
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        // Читатель остаётся на месте: края берегут, пока файл смотрят.
        let (mut r, mut at) = (e.open(f.0.hash, 1, ReadOptions { unverified: false }).unwrap(), 0);
        let till = Instant::now() + Duration::from_secs(30);
        while at < r.size() {
            assert!(Instant::now() < till, "не дочитали: {at}");
            at += match r.next(at, 1 << 20, Duration::from_millis(300)).unwrap() {
                Some(Chunk::File { len, .. } | Chunk::Memory { len, .. }) => len as u64,
                None => 0,
            };
        }
        let list = || e.cache(f.0.hash).unwrap().list;
        wait("лишнее вытеснено", || list().len() <= 16);
        let list = list();
        (0..4).filter(|i| list.iter().any(|p| p.id == *i && p.verified)).collect::<Vec<u32>>()
    };
    assert_eq!(left(Settings::default().tuning.keep_ends), [0, 1], "восьмая часть кэша — два куска");
    assert_eq!(left(PIECE as u64), [0]);
}

/// Числа с настроек доходят до открытой раздачи без перезапуска.
#[test]
fn spare_addresses_follow_the_setting() {
    let a = Dir::new("reserve");
    let f = film(75);
    let mut set = Settings { tcp: false, utp: false, ..settings(&a.0) };
    set.tuning.reserve = 50;
    let e = launch(&set, |_| {}).unwrap();
    let peers = |from: u16| (from..from + 200).map(|p| SocketAddr::from((Ipv4Addr::LOCALHOST, p))).collect::<Vec<_>>();
    let known = || e.get(f.0.hash).unwrap().stats.peers_known;
    e.add(Source { peers: peers(20000), ..f.0.clone() }).unwrap();
    wait("пятьдесят адресов", || known() == 50);
    set.tuning.reserve = 120;
    e.configure(&set).unwrap();
    e.add(Source { peers: peers(30000), ..f.0.clone() }).unwrap();
    wait("сто двадцать адресов", || known() == 120);
}

/// Соединился и молчит: сколько ждать, решает `handshake_timeout`. Уходим мы сами, поэтому это не отказ и сразу не
/// перезваниваем. Второй звонок с шифром после молчания в ответ на открытый проверяет `calls_go_without_the_cipher_first`.
#[test]
fn a_silent_peer_is_left_after_the_time_in_the_settings() {
    let a = Dir::new("handshake");
    let f = film(76);
    let quiet = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    quiet.set_nonblocking(true).unwrap();
    let addr = quiet.local_addr().unwrap();
    let mut set = Settings { utp: false, plain_first: false, ..settings(&a.0) };
    set.tuning.handshake_timeout = Duration::from_secs(1);
    let e = launch(&set, |_| {}).unwrap();
    let began = Instant::now();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    let mut held = None;
    wait("позвонили", || {
        held = quiet.accept().ok();
        held.is_some()
    });
    let took = left(held.unwrap().0, began);
    assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(6), "ждали {took:?}, обычно 8 с");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(quiet.accept().is_err(), "позвонили снова");
}

/// Сколько прошло с `began`, когда молчаливого собеседника бросили.
fn left(mut c: TcpStream, began: Instant) -> Duration {
    c.set_nonblocking(false).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    while c.read(&mut [0; 4096]).is_ok_and(|n| n > 0) {}
    began.elapsed()
}

/// Сроки меняются на ходу: и для того, кто пришёл сам, и для звонка без ответа.
#[test]
fn terms_of_a_call_change_on_the_go() {
    let a = Dir::new("terms");
    let f = film(77);
    let quiet = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut set = settings(&a.0);
    let e = launch(&set, |_| {}).unwrap();
    set.tuning.handshake_timeout = Duration::from_secs(1);
    set.tuning.connect_timeout = Duration::from_secs(3);
    e.add(Source { peers: vec![quiet.local_addr().unwrap()], ..f.0.clone() }).unwrap();
    e.configure(&set).unwrap();
    let began = Instant::now();
    let guest = TcpStream::connect((Ipv4Addr::LOCALHOST, e.port())).unwrap();
    let took = left(guest, began);
    assert!(took < Duration::from_secs(6), "гостя ждали {took:?}, обычно 8 с");
    let dialing = || e.get(f.0.hash).unwrap().stats.peers_dialing;
    wait("звонок сняли", || began.elapsed() > Duration::from_secs(1) && dialing() == 0);
    assert!(began.elapsed() < Duration::from_secs(10), "по uTP без настройки ждали бы 15 с");
}

/// Единственный пир сначала не отвечал, а потом появился: плеер не стоит минуту до следующего звонка.
#[test]
fn the_only_peer_is_called_again_soon_while_the_player_waits() {
    late_peer(false);
}

/// Пир только с TCP: отказал сразу, а по uTP молчит. Конца молчания не ждём.
#[test]
fn silence_over_utp_does_not_hold_the_next_call() {
    late_peer(true);
}

fn late_peer(utp: bool) {
    let (a, b) = (Dir::new("again-a"), Dir::new("again-b"));
    let f = film(81);
    let port = settings(&a.0).port;
    let mute = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    let e = launch(&Settings { utp, ..settings(&b.0) }, |_| {}).unwrap();
    e.add(Source { peers: vec![(Ipv4Addr::LOCALHOST, port).into()], ..f.0.clone() }).unwrap();
    std::thread::sleep(Duration::from_secs(1)); // звонок уже сорвался
    drop(mute); // раздающий займёт порт сам и по uTP тоже не ответит
    let (_s, _) = seed(&a.0, &[&f], |s| (s.port, s.utp) = (port, false));
    let began = Instant::now();
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    assert!(began.elapsed() < Duration::from_secs(12), "ждали {:?}", began.elapsed());
}

/// Часто перезваниваем, только пока человек ждёт и никто не подключён. Просьба описания — тоже ожидание.
#[test]
fn calls_are_not_repeated_soon_without_need() {
    let b = Dir::new("again-need");
    let f = film(82);
    let rude = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    rude.set_nonblocking(true).unwrap();
    // Сколько раз позвонили за это время; каждому тут же кладём трубку.
    let calls = |secs: u64| {
        let till = Instant::now() + Duration::from_secs(secs);
        let mut n = 0;
        while Instant::now() < till {
            n += rude.accept().is_ok() as u32;
            std::thread::sleep(Duration::from_millis(5));
        }
        n
    };
    let set = Settings { utp: false, ..settings(&b.0) };
    let e = launch(&set, |_| {}).unwrap();
    let h = f.0.hash;
    e.add(magnet(&f.0, rude.local_addr().unwrap())).unwrap();
    wait("первый звонок", || calls(1) > 0);
    calls(2);
    assert_eq!(calls(6), 0, "никто не ждёт");
    std::thread::scope(|s| {
        s.spawn(|| e.wait_info(h, Duration::from_secs(6)));
        assert!(calls(6) > 0, "ждут описание");
    });
    assert!(calls(1) < 5);
    assert_eq!(calls(5), 0, "ждать перестали");
    e.add(f.0.clone()).unwrap();
    wait("описание", || e.info(h).is_some());
    let mut player = e.open(h, 1, ReadOptions { unverified: false }).unwrap();
    std::thread::scope(|s| {
        s.spawn(|| assert!(player.next(0, 1, Duration::from_secs(13)).unwrap().is_none()));
        assert!(calls(6) > 0, "плеер ждёт");
        let _guest = liar(&set, h, "de");
        wait("гость сел", || e.get(h).unwrap().stats.peers_active == 1);
        calls(1);
        assert_eq!(calls(5), 0, "один уже подключён");
    });
}

/// Сообщения нашей качалки пиру: номер и тело. Нужного ждём до 10 с, остальные пропускаем.
fn hear(c: &mut TcpStream, id: u8) -> Vec<u8> {
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    loop {
        let mut n = [0; 4];
        c.read_exact(&mut n).unwrap();
        let mut m = vec![0; u32::from_be_bytes(n) as usize];
        c.read_exact(&mut m).unwrap();
        if m.first() == Some(&id) {
            return m.split_off(1);
        }
    }
}

/// BEP 6: «есть всё» одним сообщением, отказ сразу возвращает блок остальным, а отказавшего про этот кусок не спрашивают.
#[test]
fn refusals_and_have_all() {
    let (a, b) = (Dir::new("fast-a"), Dir::new("fast-b"));
    let f = film(31);
    let set = settings(&b.0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    let mut r = e.open(f.0.hash, 1, ReadOptions { unverified: true }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::ZERO), Ok(None)));
    let mut c = caller(&set, f.0.hash, 4, "d1:mde4:reqqi2ee"); // у него можно просить только два блока
    hear(&mut c, 15); // у нас пока ничего нет
    say(&mut c, 14, &[]);
    say(&mut c, 1, &[]);
    // Меньше двух блоков не просим ни у кого.
    let first = [hear(&mut c, 6), hear(&mut c, 6)];
    assert!(first.iter().all(|a| a[..4] == [0; 4]));
    first.iter().for_each(|a| say(&mut c, 16, a));
    assert_ne!(hear(&mut c, 6)[..4], [0; 4], "кусок, в котором отказали, снова не просим");
    // Отказали — и блок без ожидания достаётся другому.
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(matches!(r.next(0, 1000, Duration::from_secs(10)), Ok(Some(_))));
}

/// Просьбы, на которые мы не ответим блоком, получают отказ; кто отказов не понимает, того не путаем.
#[test]
fn we_refuse_instead_of_silence() {
    let a = Dir::new("refuse");
    let f = film(32);
    let mut set = None;
    let (_e, _) = {
        let s = std::cell::RefCell::new(&mut set);
        seed(&a.0, &[&f], |x| **s.borrow_mut() = Some(x.clone()))
    };
    let set = set.unwrap();
    let ask = |piece: u32| [piece.to_be_bytes(), 0u32.to_be_bytes(), 16384u32.to_be_bytes()].concat();
    let mut c = caller(&set, f.0.hash, 4, "d1:mdee");
    hear(&mut c, 14); // у нас всё
    say(&mut c, 6, &ask(0));
    assert_eq!(hear(&mut c, 16), ask(0), "качать ещё не разрешили");
    say(&mut c, 2, &[]);
    hear(&mut c, 1);
    say(&mut c, 6, &ask(1));
    assert_eq!(hear(&mut c, 7)[..8], ask(1)[..8]);
    say(&mut c, 6, &ask(9999));
    assert_eq!(hear(&mut c, 16), ask(9999), "такого куска нет");
    drop(c); // номер у обоих один: второе соединение того же пира не нужно
    let mut old = caller(&set, f.0.hash, 0, "d1:mdee");
    assert!(!hear(&mut old, 5).is_empty(), "список кусков по-старому");
    say(&mut old, 6, &ask(0));
    say(&mut old, 2, &[]);
    loop {
        let mut n = [0; 4];
        old.read_exact(&mut n).unwrap();
        let mut m = vec![0; u32::from_be_bytes(n) as usize];
        old.read_exact(&mut m).unwrap();
        assert!(m.first() != Some(&16), "отказ тому, кто его не понимает");
        if m.first() == Some(&1) {
            break;
        }
    }
}

/// Качалка с двумя раздачами, первую из них смотрят; `fall` случается у второй.
fn fallen(name: &str, at: &'static str, memory: bool) {
    let (a, b) = (Dir::new(&format!("{name}-a")), Dir::new(&format!("{name}-b")));
    // Свои номера: сбой заказывают по хешу, а тесты идут рядом.
    let n = 100 + 10 * at.len() as u32 + memory as u32;
    let (f, g) = (film(n), film(n + 1000));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let mut set = settings(&b.0);
    if memory {
        set.cache_dir = None;
    }
    let e = launch(&set, |_| {}).unwrap();
    let with = |s: &Source| Source { peers: vec![addr], ..s.clone() };
    // Описания у третьей нет и взять его пока не у кого.
    let lone = film(n + 2000);
    e.add(magnet(&lone.0, (Ipv4Addr::LOCALHOST, 9).into())).unwrap();
    [&f, &g].iter().for_each(|x| e.add(with(&x.0)).unwrap());
    let player = |h| e.open(h, 1, ReadOptions { unverified: true }).unwrap();
    let (mut one, mut two) = (player(f.0.hash), player(g.0.hash));
    let step = |r: &mut Box<dyn Reader>, at: u64| {
        let till = Instant::now() + Duration::from_secs(20);
        loop {
            match r.next(at, 1000, Duration::from_millis(300)) {
                Ok(None) => assert!(Instant::now() < till, "плеер не дождался"),
                r => return r.map(drop),
            }
        }
    };
    assert!(step(&mut one, 0).is_ok() && step(&mut two, 0).is_ok());
    crate::disk::lock(&FALLS).push((set.port, g.0.hash.0, at));
    wait("раздача со сбоем закрылась", || e.get(g.0.hash).is_none());
    assert!(matches!(step(&mut two, 0), Err(Error::Closed)));
    if at == "сеть" {
        // Виноватого нет: закрыты все, кроме тех, у кого терять нечего.
        wait("закрылась и соседняя", || e.get(f.0.hash).is_none());
        e.add(with(&f.0)).unwrap();
    } else {
        assert!(step(&mut one, 1_000_000).is_ok(), "сосед смотрит дальше тем же читателем");
    }
    e.add(with(&g.0)).unwrap();
    for x in [&f, &g] {
        assert!(read(&*e, x.0.hash, 1, 0, false) == x.1[..x.2[0]]);
    }
    assert_eq!(e.get(lone.0.hash).map(|t| t.phase), Some(Phase::GettingInfo));
    e.add(lone.0.clone()).unwrap();
    assert!(e.wait_info(lone.0.hash, Duration::from_secs(20)).is_some(), "описание дошло и после сбоя");
    // Порт тот же и снова слушает.
    let port = SocketAddr::from((Ipv4Addr::LOCALHOST, set.port));
    let mut c = TcpStream::connect(port).unwrap();
    c.write_all(b"\x13BitTorrent protocol\0\0\0\0\0\0\0\0").unwrap();
    c.write_all(&f.0.hash.0).unwrap();
    c.write_all(&[7; 20]).unwrap();
    c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut hello = [0; 68];
    c.read_exact(&mut hello).unwrap();
    assert_eq!(hello[28..48], f.0.hash.0);
}

#[test]
fn a_fall_in_one_torrent_leaves_the_rest() {
    fallen("fall-swarm", "раздача", false);
}

#[test]
fn a_fall_of_the_disk_leaves_the_rest() {
    fallen("fall-disk", "диск", false);
    fallen("fall-disk-mem", "диск", true);
}

#[test]
fn a_fall_of_the_network_heals() {
    fallen("fall-net", "сеть", false);
}

/// Раздача упала, уже заняв место: второй раз она открывается одна, а не рядом с собой прежней.
#[test]
fn a_fall_while_opening_leaves_no_ghost() {
    let (a, b) = (Dir::new("fall-open-a"), Dir::new("fall-open-b"));
    let f = film(178);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    crate::disk::lock(&FALLS).push((e.port(), f.0.hash.0, "открытие"));
    for closed in [true, false] {
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        if closed {
            wait("закрылась", || e.get(f.0.hash).is_none());
        }
    }
    assert!(read(&*e, f.0.hash, 1, 0, false) == f.1[..f.2[0]]);
    e.close(f.0.hash, true).unwrap();
    wait("ничего не осталось", || std::fs::read_dir(&b.0).unwrap().flatten().all(|d| !d.file_type().unwrap().is_dir()));
}

/// Причина не ушла: сеть падает раз за разом, но качалка всё равно возвращается.
#[test]
fn repeated_falls_heal_too() {
    let (a, b) = (Dir::new("falls-a"), Dir::new("falls-b"));
    let f = film(177);
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let e = launch(&settings(&b.0), |_| {}).unwrap();
    for _ in 0..3 {
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        crate::disk::lock(&FALLS).push((e.port(), f.0.hash.0, "сеть"));
        wait("закрылась", || e.get(f.0.hash).is_none());
    }
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(read(&*e, f.0.hash, 2, 0, false) == f.1[f.2[0]..]);
    e.stop();
}

/// Кто звонил: стоит на этом адресе, отвечать не умеет.
fn doorbell(on: std::net::IpAddr) -> (SocketAddr, Arc<std::sync::Mutex<Vec<std::net::IpAddr>>>) {
    let l = std::net::TcpListener::bind((on, 0)).unwrap();
    let (at, seen) = (l.local_addr().unwrap(), Arc::new(std::sync::Mutex::new(vec![])));
    let list = seen.clone();
    std::thread::spawn(move || {
        while let Ok((_, from)) = l.accept() {
            crate::disk::lock(&list).push(from.ip());
        }
    });
    (at, seen)
}

/// Адреса, с которых за `secs` секунд позвонили пиру и трекеру; оба стоят на `on`.
fn callers(on: Ipv4Addr, secs: u64, set: impl Fn(&mut Settings), tune: fn(&mut crate::net::Net)) -> [Vec<std::net::IpAddr>; 2] {
    let dir = Dir::new("callers");
    let ((peer, a), (tracker, b)) = (doorbell(on.into()), doorbell(on.into()));
    let mut s = Settings { utp: false, ..settings(&dir.0) };
    set(&mut s);
    let e = launch(&s, tune).unwrap();
    e.add(Source { peers: vec![peer], trackers: vec![format!("http://{tracker}/announce")], ..film(97).0 }).unwrap();
    let till = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < till && [&a, &b].iter().any(|l| crate::disk::lock(l).is_empty()) {
        std::thread::sleep(Duration::from_millis(20));
    }
    e.stop();
    [a, b].map(|l| crate::disk::lock(&l).clone())
}

/// На машине несколько сетей, пирам отдали одну: и звоним с её адреса.
#[test]
fn calls_leave_from_the_address_for_peers() {
    let us = Ipv4Addr::new(127, 0, 0, 2);
    let [peer, tracker] = callers(Ipv4Addr::LOCALHOST, 20, |s| s.listen = Some((us, s.port).into()), |_| {});
    let right = |l: &[std::net::IpAddr]| !l.is_empty() && l.iter().all(|a| *a == us);
    assert!(right(&peer) && right(&tracker), "пиру позвонили с {peer:?}, трекер спросили с {tracker:?}");
}

/// Назначенного адреса на машине уже нет (VPN отключился) или он другого вида: не звоним никому, а не с другого адреса.
#[test]
fn no_calls_past_the_address_for_peers() {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").and_then(|s| s.connect("192.0.2.1:9").and_then(|()| s.local_addr()));
    let Some(std::net::IpAddr::V4(card)) = probe.ok().map(|a| a.ip()) else {
        return eprintln!("пропущено: у машины нет сети");
    };
    assert!(callers(card, 20, |_| {}, |_| {}).iter().all(|l| !l.is_empty()), "без назначенного адреса до {card} дозвонились");
    let gone: fn(&mut crate::net::Net) = |n| n.w.set.listen = Some("192.0.2.7:1".parse().unwrap());
    let other: fn(&mut crate::net::Net) = |n| n.w.set.listen = Some("[2001:db8::7]:1".parse().unwrap());
    for tune in [gone, other] {
        let got = callers(card, 3, |_| {}, tune);
        assert!(got.iter().all(Vec::is_empty), "{got:?}");
    }
    // Самой машине позвонить можно: наружу это не выходит, а с адреса карты Windows туда не пускает.
    assert!(callers(Ipv4Addr::LOCALHOST, 20, |_| {}, gone).iter().all(|l| !l.is_empty()));
}

/// Прокси бывает и на этой машине: к нему идём, как раньше, наружу выходит он.
#[test]
fn the_proxy_is_reached_from_any_address() {
    let (port, _) = crate::proxy::tests::socks5();
    let proxy = ts_contract::Proxy { url: format!("socks5://127.0.0.1:{port}"), mode: ProxyMode::All };
    let got =
        callers(Ipv4Addr::LOCALHOST, 20, |s| s.proxy = Some(proxy.clone()), |n| n.w.set.listen = Some("192.0.2.7:1".parse().unwrap()));
    assert!(got.iter().all(|l| !l.is_empty()), "{got:?}");
}

/// Адрес не задан или «любой» — его выбирает система.
#[test]
fn without_an_address_the_system_chooses() {
    for ip in [None, Some(Ipv4Addr::UNSPECIFIED)] {
        let got = callers(Ipv4Addr::LOCALHOST, 20, |s| s.listen = ip.map(|ip| (ip, s.port).into()), |_| {});
        assert!(got.iter().all(|l| !l.is_empty() && l.iter().all(|a| *a == Ipv4Addr::LOCALHOST)), "{ip:?}: {got:?}");
    }
}

fn keep(dir: &Path, files: &[usize]) -> Keep {
    let name = |n: usize| dir.join("film").join(["a.mkv", "b.mkv"][n - 1]);
    let files = files.iter().map(|n| KeepFile { file: *n, path: name(*n) }).collect();
    Keep { files, gone: vec![], part: true, root: dir.into(), edges: dir.join(".edges"), map: dir.join("map") }
}

fn downloaded(e: &dyn Engine, h: Hash, files: usize) -> bool {
    e.kept(h).is_some_and(|k| k.ready && k.files.len() == files && k.files.iter().all(|f| f.1))
}

/// Один файл из двух: качается без плеера, места в кэше не занимает, после перезапуска играет и раздаётся без сети.
#[test]
fn files_are_downloaded_played_and_given() {
    for memory in [false, true] {
        let (a, b, c) = (Dir::new("keep-a"), Dir::new("keep-b"), Dir::new("keep-c"));
        let f = film(70);
        let h = f.0.hash;
        let (s, addr) = seed(&a.0, &[&f], |_| {});
        let mut set = settings(&b.0.join("cache"));
        std::fs::create_dir_all(b.0.join("cache")).unwrap();
        if memory {
            set.cache_dir = None;
        }
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &keep(&b.0, &[2])).unwrap();
        e.load(h, Load::Download).unwrap();
        wait("файл скачан", || downloaded(&*e, h, 1));
        assert!(std::fs::read(b.0.join("film/b.mkv")).unwrap() == f.1[f.2[0]..]);
        assert!(!b.0.join("film/a.mkv.part").exists() && !b.0.join("film/b.mkv.part").exists());
        assert_eq!(e.get(h).unwrap().stats.loaded, 0, "в кэше его нет");
        // Второй файл выбрали позже: прежний цел, общий кусок на месте.
        e.keep(h, &keep(&b.0, &[2, 1])).unwrap();
        wait("скачаны оба", || downloaded(&*e, h, 2));
        assert!(std::fs::read(b.0.join("film/a.mkv")).unwrap() == f.1[..f.2[0]]);
        assert!(std::fs::read(b.0.join("film/b.mkv")).unwrap() == f.1[f.2[0]..]);
        assert!(e.keep(h, &keep(&b.0, &[1])).is_err(), "о лишнем файле не сказано");
        e.stop();
        s.stop();

        let e = launch(&set, |_| {}).unwrap();
        e.add(f.0.clone()).unwrap();
        e.keep(h, &keep(&b.0, &[1, 2])).unwrap();
        e.load(h, Load::Seed).unwrap();
        wait("всё нашлось", || downloaded(&*e, h, 2));
        assert!(read(&*e, h, 1, 0, false) == f.1[..f.2[0]] && read(&*e, h, 2, 5, true) == f.1[f.2[0] + 5..]);
        let to = launch(&settings(&c.0), |_| {}).unwrap();
        to.add(Source { peers: vec![(Ipv4Addr::LOCALHOST, set.port).into()], ..f.0.clone() }).unwrap();
        assert!(read(&*to, h, 1, 0, false) == f.1[..f.2[0]], "отдаём из файлов");
        wait("отданное посчитано", || e.get(h).unwrap().stats.written_data >= f.2[0] as u64);
    }
}

/// Скачанное испортили, унесли, вернули: порча качается заново, пропажа — остановка, а не закачка с начала.
#[test]
fn spoiled_and_missing_files_are_noticed() {
    let (a, b) = (Dir::new("keep-bad-a"), Dir::new("keep-bad-b"));
    let f = film(71);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    let open = |e: &dyn Engine| {
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &keep(&b.0, &[1])).unwrap();
        e.load(h, Load::Download).unwrap();
    };
    // Начало уже в кэше: из сети второй раз не качается, а переносится.
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    assert!(read(&*e, h, 1, 0, false) == f.1[..f.2[0]]);
    std::thread::sleep(Duration::from_millis(400)); // счётчики обновляются четыре раза в секунду
    let was = e.get(h).unwrap().stats.read_useful;
    open(&*e);
    wait("перенесён", || downloaded(&*e, h, 1));
    assert!(e.get(h).unwrap().stats.read_useful <= was + PIECE as u64);
    let path = b.0.join("film/a.mkv");
    assert!(std::fs::read(&path).unwrap() == f.1[..f.2[0]]);
    let mut spoiled = f.1[..f.2[0]].to_vec();
    spoiled[700_000] ^= 1;
    std::fs::write(&path, &spoiled).unwrap();
    e.recheck(h).unwrap();
    wait("порча исправлена", || std::fs::read(&path).unwrap() == f.1[..f.2[0]]);
    e.close(h, false).unwrap();
    let away = b.0.join("away.mkv");
    std::fs::rename(&path, &away).unwrap();
    open(&*e);
    wait("пропажа замечена", || matches!(e.kept(h).and_then(|k| k.trouble), Some(KeepTrouble::Missing(_))));
    assert!(!path.with_extension("mkv.part").exists());
    assert!(read(&*e, h, 1, 0, false) == f.1[..f.2[0]], "смотреть можно и так");
    std::fs::rename(&away, &path).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    wait("вернулся", || downloaded(&*e, h, 1) && e.kept(h).unwrap().trouble.is_none());
}

/// Диск отключён, а папка на его месте есть: файлов там не заводим, даже если ничего ещё не скачано или выбрали другой файл.
#[test]
fn an_empty_folder_is_not_the_disk() {
    let (a, b) = (Dir::new("keep-empty-a"), Dir::new("keep-empty-b"));
    let f = film(73);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    let missing = |k: &Keep| {
        e.close(h, false).unwrap();
        std::fs::rename(b.0.join("film"), b.0.join("away")).unwrap();
        e.add(f.0.clone()).unwrap();
        e.keep(h, k).unwrap();
        wait("диска нет", || matches!(e.kept(h).and_then(|k| k.trouble), Some(KeepTrouble::Missing(_))));
        assert!(!b.0.join("film").exists(), "новых файлов нет");
        std::fs::rename(b.0.join("away"), b.0.join("film")).unwrap();
        e.close(h, false).unwrap();
    };
    // Файл заведён, а раздающих ещё не было.
    e.add(f.0.clone()).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    wait("файл заведён", || e.kept(h).is_some_and(|k| k.ready) && b.0.join("film/a.mkv.part").exists());
    missing(&keep(&b.0, &[1]));
    // Вместо него выбрали другой.
    let other = Keep { gone: keep(&b.0, &[1]).files, ..keep(&b.0, &[2]) };
    e.add(f.0.clone()).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    wait("нашёлся", || e.kept(h).is_some_and(|k| k.ready));
    missing(&other);
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &other).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("диск вернулся", || downloaded(&*e, h, 1));
    // Готовый унесли и выбрали вместо него соседний, с общим куском: это не пропажа диска.
    e.close(h, false).unwrap();
    std::fs::remove_file(b.0.join("film/b.mkv")).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &Keep { gone: keep(&b.0, &[2]).files, ..keep(&b.0, &[1]) }).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("скачан соседний", || downloaded(&*e, h, 1));
    assert!(std::fs::read(b.0.join("film/a.mkv")).unwrap() == f.1[..f.2[0]]);
}

/// Перезапуск посреди закачки: скачанное до него второй раз не качается.
#[test]
fn a_download_goes_on_after_a_restart() {
    let (a, b) = (Dir::new("keep-again-a"), Dir::new("keep-again-b"));
    let f = film(72);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let mut set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    set.down_limit = 400_000;
    let start = |set: &Settings| {
        let e = launch(set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &keep(&b.0, &[1, 2])).unwrap();
        e.load(h, Load::Download).unwrap();
        e
    };
    let have = |e: &dyn Engine| e.kept(h).map_or(0, |k| k.files.iter().map(|f| f.0).sum::<u64>());
    let e = start(&set);
    wait("половина", || have(&*e) > f.1.len() as u64 / 3);
    e.stop();
    let was = e.kept(h).map_or(0, |k| k.files.iter().map(|f| f.0).sum());
    set.down_limit = 0;
    let e = start(&set);
    wait("скачано", || downloaded(&*e, h, 2));
    let again = e.get(h).unwrap().stats.read_useful;
    assert!(again < f.1.len() as u64 * 4 / 5, "{was} {again}");
    let all = [std::fs::read(b.0.join("film/a.mkv")).unwrap(), std::fs::read(b.0.join("film/b.mkv")).unwrap()].concat();
    assert!(all == f.1);
}

/// Файлов стало больше, пока смотрят готовый: он не «пропадает» ни на миг, хотя сети нет.
#[test]
fn a_ready_file_stays_while_another_is_added() {
    let (a, b) = (Dir::new("keep-more-a"), Dir::new("keep-more-b"));
    let f = film(73);
    let h = f.0.hash;
    let (s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[2])).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("файл скачан", || downloaded(&*e, h, 1));
    s.stop();
    let from = 2 * PIECE;
    e.keep(h, &keep(&b.0, &[2, 1])).unwrap();
    for _ in 0..100 {
        assert!(read(&*e, h, 2, from as u64, false) == f.1[f.2[0] + from..]);
        assert_eq!(e.kept(h).unwrap().trouble, None);
    }
}

/// Чужое не трогаем: ни начатый файл с нашим именем, ни готовый, который заменили другим.
#[test]
fn files_of_others_are_left_alone() {
    let (a, b) = (Dir::new("keep-alien-a"), Dir::new("keep-alien-b"));
    let f = film(74);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    std::fs::create_dir_all(b.0.join("film")).unwrap();
    let (part, path) = (b.0.join("film/a.mkv.part"), b.0.join("film/a.mkv"));
    std::fs::write(&part, "чужое").unwrap();
    let e = launch(&set, |_| {}).unwrap();
    let open = || {
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &keep(&b.0, &[1])).unwrap();
        e.load(h, Load::Download).unwrap();
    };
    let refused = || matches!(e.kept(h).and_then(|k| k.trouble), Some(KeepTrouble::Io(_)));
    open();
    wait("чужой .part замечен", refused);
    assert_eq!(std::fs::read_to_string(&part).unwrap(), "чужое");
    std::fs::remove_file(&part).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    wait("скачан", || downloaded(&*e, h, 1));
    e.close(h, false).unwrap();
    let other = vec![7; f.2[0] + 1];
    std::fs::write(&path, &other).unwrap();
    open();
    wait("замена замечена", refused);
    assert!(read(&*e, h, 1, 0, false) == f.1[..f.2[0]], "смотреть можно и так");
    assert!(std::fs::read(&path).unwrap() == other);
}

/// От файла отказались: второй цел без докачки, хотя общий с соседом кусок лежал наполовину в нём. Передумали — качается
/// заново. С пометкой `.part` и без неё.
#[test]
fn a_file_is_dropped_on_the_way() {
    for part in [true, false] {
        let (a, b) = (Dir::new("keep-less-a"), Dir::new("keep-less-b"));
        let f = film(78);
        let h = f.0.hash;
        let (s, addr) = seed(&a.0, &[&f], |_| {});
        let set = settings(&b.0.join("cache"));
        std::fs::create_dir_all(b.0.join("cache")).unwrap();
        let ask = |files: &[usize], gone: &[usize]| Keep { gone: keep(&b.0, gone).files, part, ..keep(&b.0, files) };
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &ask(&[1, 2], &[])).unwrap();
        e.load(h, Load::Download).unwrap();
        wait("скачаны оба", || downloaded(&*e, h, 2));
        s.stop();
        e.keep(h, &ask(&[2], &[1])).unwrap();
        wait("набор сменился, второй цел", || e.kept(h).is_some_and(|k| k.ids == [2]) && downloaded(&*e, h, 1));
        assert_eq!(e.kept(h).unwrap().files, [(f.2[1] as u64, true)]);
        std::fs::remove_file(b.0.join("film/a.mkv")).unwrap();
        assert!(read(&*e, h, 2, 0, false) == f.1[f.2[0]..]);
        assert_eq!(e.kept(h).unwrap().trouble, None);
        e.stop();
        drop(e);

        let (_s, addr) = seed(&a.0, &[&f], |_| {});
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        e.keep(h, &ask(&[2], &[])).unwrap();
        wait("и после перезапуска", || downloaded(&*e, h, 1));
        assert_eq!(e.kept(h).unwrap().files[0].0, f.2[1] as u64);
        e.keep(h, &ask(&[2, 1], &[])).unwrap();
        e.load(h, Load::Download).unwrap();
        wait("передумали", || downloaded(&*e, h, 2));
        assert!(std::fs::read(b.0.join("film/a.mkv")).unwrap() == f.1[..f.2[0]]);
        assert!(std::fs::read(b.0.join("film/b.mkv")).unwrap() == f.1[f.2[0]..]);
    }
}

/// Файл сняли посреди загрузки и стёрли: начатые для него куски уже никуда не пишем, беды нет, второй докачивается.
#[test]
fn a_half_done_file_is_dropped() {
    let (a, b) = (Dir::new("keep-half-a"), Dir::new("keep-half-b"));
    let f = film(84);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let mut set = settings(&b.0.join("cache"));
    set.load_limit = 300_000;
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[1, 2])).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("часть первого скачана", || e.kept(h).is_some_and(|k| k.files[0].0 > 200_000));
    e.keep(h, &Keep { gone: keep(&b.0, &[1]).files, ..keep(&b.0, &[2]) }).unwrap();
    wait("набор сменился", || e.kept(h).is_some_and(|k| k.ids == [2] && k.ready));
    std::fs::remove_file(b.0.join("film/a.mkv.part")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    e.load(h, Load::Off).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.kept(h).unwrap().trouble, None);
    e.load(h, Load::Download).unwrap();
    wait("второй докачан", || downloaded(&*e, h, 1));
    assert!(std::fs::read(b.0.join("film/b.mkv")).unwrap() == f.1[f.2[0]..]);
}

/// Кусок снова стал граничным: то, что осталось от него в `edges` с прошлого раза, целым не считаем.
#[test]
fn an_old_edge_is_not_trusted() {
    let (a, b) = (Dir::new("keep-edge-a"), Dir::new("keep-edge-b"));
    let f = film(85);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[1, 2])).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("скачаны оба", || downloaded(&*e, h, 2));
    let p = f.2[0] / PIECE;
    let edge = b.0.join(".edges").join(p.to_string());
    std::fs::create_dir_all(b.0.join(".edges")).unwrap();
    std::fs::write(&edge, b"old").unwrap();
    e.keep(h, &Keep { gone: keep(&b.0, &[1]).files, ..keep(&b.0, &[2]) }).unwrap();
    wait("набор сменился", || e.kept(h).is_some_and(|k| k.ids == [2]) && downloaded(&*e, h, 1));
    assert!(std::fs::read(&edge).unwrap() == f.1[p * PIECE..(p + 1) * PIECE]);
}

/// Без пометки начатый файл сразу носит своё имя, а готовым считается, только когда проверен целиком.
#[test]
fn an_unmarked_file_is_not_ready_too_early() {
    let (a, b) = (Dir::new("keep-plain-a"), Dir::new("keep-plain-b"));
    let f = film(79);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let mut set = settings(&b.0.join("cache"));
    set.load_limit = 400_000;
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let ask = Keep { part: false, ..keep(&b.0, &[1]) };
    let have = |e: &dyn Engine| e.kept(h).map_or(0, |k| k.files[0].0);
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &ask).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("часть скачана", || have(&*e) > 300_000);
    assert!(b.0.join("film/a.mkv").exists() && !b.0.join("film/a.mkv.part").exists());
    assert!(!downloaded(&*e, h, 1), "ещё не готов");
    e.stop();
    drop(e);
    set.load_limit = 0;
    let e = launch(&set, |_| {}).unwrap();
    e.add(f.0.clone()).unwrap();
    e.keep(h, &ask).unwrap();
    wait("начатое нашлось", || have(&*e) >= 300_000);
    assert!(!downloaded(&*e, h, 1), "и после перезапуска не готов");
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("скачан", || downloaded(&*e, h, 1));
    assert!(std::fs::read(b.0.join("film/a.mkv")).unwrap() == f.1[..f.2[0]]);
}

/// Предел скачивания держит закачку, а просмотра не касается.
#[test]
fn the_download_limit_spares_the_player() {
    let (a, b) = (Dir::new("keep-slow-a"), Dir::new("keep-slow-b"));
    let (f, g) = (film(80), film(81));
    let (_s, addr) = seed(&a.0, &[&f, &g], |_| {});
    let set = Settings { load_limit: 200_000, ..settings(&b.0.join("cache")) };
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    for x in [&f, &g] {
        e.add(Source { peers: vec![addr], ..x.0.clone() }).unwrap();
    }
    let h = f.0.hash;
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    e.load(h, Load::Download).unwrap();
    let useful = |h| e.get(h).unwrap().stats.read_useful;
    wait("пошло", || useful(h) > 0);
    let (from, t) = (useful(h), Instant::now());
    std::thread::sleep(Duration::from_secs(3));
    let speed = (useful(h) - from) as f64 / t.elapsed().as_secs_f64();
    assert!((60_000.0..300_000.0).contains(&speed), "{speed}");
    let t = Instant::now();
    assert!(read(&*e, g.0.hash, 1, 0, false) == g.1[..g.2[0]]);
    assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
}

/// Пауза посреди загрузки при полном кэше: начатые куски лежат в файлах, вытеснять их из кэша незачем.
#[test]
fn a_pause_with_a_full_cache_loses_nothing() {
    let (a, b) = (Dir::new("keep-full-a"), Dir::new("keep-full-b"));
    let f = film(82);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let mut set = settings(&b.0.join("cache"));
    (set.cache_size, set.load_limit) = (2 * PIECE as u64, 500_000);
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    e.load(h, Load::Download).unwrap();
    for part in 1..4 {
        wait("качается", || e.get(h).unwrap().stats.read_useful > part * 300_000);
        e.load(h, Load::Off).unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        e.load(h, Load::Download).unwrap();
    }
    wait("скачан", || downloaded(&*e, h, 1));
    let (got, need) = (e.get(h).unwrap().stats.read_useful, f.2[0].next_multiple_of(PIECE) as u64);
    assert!(got <= need + PIECE as u64, "качали заново: {got} вместо {need}");
}

/// Файл добавили, пока идёт проверка, а она ждёт зрителя: новый набор её не дожидается.
#[test]
fn a_file_is_added_during_a_check() {
    let (a, b) = (Dir::new("keep-check-a"), Dir::new("keep-check-b"));
    let f = film(83);
    let h = f.0.hash;
    let (s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    e.load(h, Load::Download).unwrap();
    wait("скачан", || downloaded(&*e, h, 1));
    s.stop();
    let mut r = e.open(h, 2, ReadOptions { unverified: false }).unwrap();
    assert!(r.next(PIECE as u64, 1000, Duration::from_millis(500)).is_ok_and(|c| c.is_none()), "данных нет");
    wait("зритель ждёт", || !e.kept(h).unwrap().calm);
    e.recheck(h).unwrap();
    wait("проверка стоит", || e.kept(h).unwrap().checking > 0);
    e.keep(h, &keep(&b.0, &[1, 2])).unwrap();
    wait("новый набор готов", || e.kept(h).is_some_and(|k| k.ids == [1, 2] && k.ready));
    assert!(e.kept(h).unwrap().files[0].1);
}

/// На паузе в файлы не пишем, даже если раздачу смотрят.
#[test]
fn a_paused_download_writes_nothing() {
    let (a, b) = (Dir::new("keep-pause-a"), Dir::new("keep-pause-b"));
    let f = film(75);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let e = launch(&set, |_| {}).unwrap();
    e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
    e.keep(h, &keep(&b.0, &[1])).unwrap();
    wait("файл заведён", || e.kept(h).is_some_and(|k| k.ready));
    assert!(read(&*e, h, 1, 0, false) == f.1[..f.2[0]]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(e.kept(h).unwrap().files, [(0, false)]);
    assert_eq!(std::fs::metadata(b.0.join("film/a.mkv.part")).unwrap().len(), 0);
    e.load(h, Load::Download).unwrap();
    wait("продолжили — всё из кэша", || downloaded(&*e, h, 1));
}

/// Текущая серия набрана — начало следующей уже ждёт. С маленьким кэшем — сколько влезет в его восьмую часть, с самым
/// маленьким и с выключенной строкой её не трогаем.
#[test]
fn the_next_episode_waits_ready() {
    let a = Dir::new("next-a");
    let f = film(76);
    let h = f.0.hash;
    let (_s, addr) = seed(&a.0, &[&f], |_| {});
    for (memory, cache, next, waits) in [
        (false, 64 << 20, 32 << 20, usize::MAX),
        (true, 64 << 20, 32 << 20, usize::MAX),
        (false, 64 << 20, 0, 0),
        (false, 5 << 19, 32 << 20, 4), // место на пять кусков, первый общий с прежней серией
        (false, 7 << 16, 32 << 20, 0),
    ] {
        let b = Dir::new("next-b");
        let mut set = settings(&b.0);
        (set.cache_size, set.next_episode) = (cache, next);
        if memory {
            set.cache_dir = None;
        }
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers: vec![addr], ..f.0.clone() }).unwrap();
        let mut r = e.open(h, 1, ReadOptions { unverified: false }).unwrap();
        let mut at = 0;
        while at < r.size() {
            if let Some(Chunk::File { len, .. } | Chunk::Memory { len, .. }) = r.next(at, 1 << 20, Duration::from_millis(300)).unwrap() {
                at += len as u64;
            }
        }
        let first = f.2[0].div_ceil(PIECE) as u32;
        let ready = || e.cache(h).unwrap().list.iter().filter(|p| p.id >= first && p.verified).count();
        let want = waits.min(f.1.len().div_ceil(PIECE) - first as usize);
        wait("следующая серия готова", || ready() == want);
        if want == waits {
            std::thread::sleep(Duration::from_millis(1500));
            assert_eq!(ready(), want, "кэш {cache}, заранее {next}");
        }
    }
}

#[test]
fn which_episode_is_next() {
    let files = |l: &[(&str, u64)]| {
        let mut off = 0;
        let all = l.iter().map(|(p, len)| {
            off += len;
            crate::torrent::FileInfo { path: p.to_string(), off: off - len, len: *len }
        });
        all.collect::<Vec<_>>()
    };
    let l = files(&[("1.mkv", 1000), ("1.srt", 5), ("пробник.mkv", 50), ("2.MKV", 900), ("обложка.jpg", 3)]);
    let next = |i: usize| crate::torrent::next_episode(&l, (l[i].off, l[i].off + l[i].len));
    assert_eq!((next(0), next(3), next(1)), (Some((1055, 900)), None, None));
}

/// Проверка нашла порчу, а докачать не у кого: и после перезапуска этот кусок не считается целым.
#[test]
fn spoiled_pieces_stay_spoiled_after_a_restart() {
    let (a, b) = (Dir::new("keep-rot-a"), Dir::new("keep-rot-b"));
    let f = film(77);
    let h = f.0.hash;
    let (s, addr) = seed(&a.0, &[&f], |_| {});
    let set = settings(&b.0.join("cache"));
    std::fs::create_dir_all(b.0.join("cache")).unwrap();
    let start = |peers: Vec<SocketAddr>| {
        let e = launch(&set, |_| {}).unwrap();
        e.add(Source { peers, ..f.0.clone() }).unwrap();
        e.keep(h, &keep(&b.0, &[1])).unwrap();
        e.load(h, Load::Download).unwrap();
        e
    };
    let e = start(vec![addr]);
    wait("скачан", || downloaded(&*e, h, 1));
    s.stop();
    let path = b.0.join("film/a.mkv");
    let mut spoiled = std::fs::read(&path).unwrap();
    spoiled[700_000] ^= 1;
    std::fs::write(&path, &spoiled).unwrap();
    e.recheck(h).unwrap();
    let left = (f.2[0] - PIECE) as u64;
    wait("порча найдена", || e.kept(h).unwrap().files[0].0 == left);
    e.stop();
    drop(e);
    let e = start(vec![]);
    wait("диск разобран", || e.kept(h).is_some_and(|k| k.ready));
    assert_eq!(e.kept(h).unwrap().files[0].0, left);
}
