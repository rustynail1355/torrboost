use super::*;
use std::fs;

/// Своя папка на тест; убирается сама.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("ts-store-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        Dir(d)
    }

    fn open(&self) -> (Store, Vec<String>) {
        Store::open(&self.0, false)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn item(title: &str) -> Item {
    let files = [("Фильм/a.mkv", 5), ("Фильм/a.srt", 0)].map(|(p, len)| FileInfo { path: p.into(), len });
    Item {
        title: title.into(),
        size: 5,
        timestamp: 7,
        trackers: vec!["udp://a:1".into(), "http://b/я".into()],
        files: files.into(),
        ..Item::default()
    }
}

const A: Hash = Hash([0xaa; 20]);
const B: Hash = Hash([0xbb; 20]);

#[test]
fn survives_restart() {
    let d = Dir::new("restart");
    let (s, notes) = d.open();
    assert!(notes.is_empty() && !d.0.exists());
    s.put(A, item("раз"), b"d1:xi1ee").unwrap();
    s.put(B, item("два"), b"d1:xi2ee").unwrap();
    assert!(s.edit(A, |i| i.title = "три".into()).unwrap());
    assert!(!s.edit(Hash([1; 20]), |_| panic!()).unwrap());
    let (s, notes) = d.open();
    assert!(notes.is_empty());
    assert_eq!((*s.get(A).unwrap()).clone(), item("три"));
    let t = s.torrent(A).unwrap();
    assert_eq!(String::from_utf8(t).unwrap(), "d8:announce9:udp://a:113:announce-listll9:udp://a:1el11:http://b/яee4:infod1:xi1eee");
    s.remove(A).unwrap();
    s.remove(A).unwrap();
    let (s, _) = d.open();
    assert_eq!(s.all().iter().map(|(h, _)| *h).collect::<Vec<_>>(), [B]);
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2);
}

/// Питание могло пропасть в любом месте записи: обрываем её на каждом шаге.
#[test]
fn broken_write() {
    let d = Dir::new("broken");
    d.open().0.put(A, item("раз"), b"de").unwrap();
    let card = fs::read(d.0.join(format!("{A}.json"))).unwrap();
    // недописанный временный файл и описание без карточки: второй раздачи просто нет
    for n in 0..card.len() {
        fs::write(d.0.join(format!("{A}.json.tmp")), &card[..n]).unwrap();
        fs::write(d.0.join(format!("{B}.torrent.tmp")), &card[..n]).unwrap();
        let (s, notes) = d.open();
        assert_eq!((s.all().len(), notes.len(), s.get(A).unwrap().title.as_str()), (1, 0, "раз"));
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2);
    }
    // Диск испортил саму карточку: пропадает она одна, файл остаётся, раздачу можно добавить заново.
    let (s, _) = d.open();
    s.put(B, item("два"), b"de").unwrap();
    for n in 0..card.len() {
        fs::write(d.0.join(format!("{A}.json")), &card[..n]).unwrap();
        let (s, notes) = d.open();
        assert!(s.get(A).is_none() && s.get(B).is_some() && notes.len() == 1, "{n}");
    }
    let (s, _) = d.open();
    s.put(A, item("снова"), b"de").unwrap();
    assert_eq!(d.open().0.all().len(), 2);
}

#[test]
fn foreign_files() {
    let d = Dir::new("foreign");
    d.open().0.put(A, item("раз"), b"de").unwrap();
    let names = ["a.json", "viewed.json", &format!("{A}.json.bak"), &format!("{}.json", B.to_string().to_uppercase()), "b b.json", ".json"];
    names.iter().for_each(|n| fs::write(d.0.join(n), "{}").unwrap());
    fs::create_dir(d.0.join(format!("{}.json", Hash([0xcc; 20])))).unwrap();
    let (s, notes) = d.open();
    assert_eq!((s.all().len(), notes.len()), (1, 1));
    assert!(names.iter().all(|n| d.0.join(n).exists()));
}

#[test]
fn limits() {
    let d = Dir::new("limits");
    let (s, _) = d.open();
    assert!(s.put(A, item("раз"), &vec![0; FILE_MAX]).is_err());
    assert!(s.put(A, Item { data: "x".repeat(FILE_MAX), ..item("раз") }, b"de").is_err());
    assert!(s.get(A).is_none() && !d.0.exists());
    // Полная база новых раздач не берёт, а прежние правит.
    let big = |t: &str| Item { data: "x".repeat(CARD_MAX - 1000), ..item(t) };
    let full = (0..100).find(|n| s.put(Hash([*n; 20]), big("a"), b"de").is_err());
    assert_eq!((full, fs::read_dir(&d.0).unwrap().count()), (Some(8), 16));
    s.put(Hash([1; 20]), big("b"), b"de").unwrap();
    assert!(s.edit(Hash([2; 20]), |i| i.title = "c".into()).unwrap());
    s.remove(Hash([3; 20])).unwrap();
    s.put(Hash([9; 20]), big("a"), b"de").unwrap();
    assert!(d.open().0.put(Hash([10; 20]), big("a"), b"de").is_err());
    fs::File::create(d.0.join(format!("{A}.json"))).unwrap().set_len(1 << 40).unwrap();
    assert_eq!(d.open().1.len(), 1);
}

#[test]
fn read_only() {
    let d = Dir::new("ro");
    let s = Store::open(&d.0, true).0;
    s.put(A, item("раз"), b"de").unwrap();
    assert!(s.get(A).is_none() && !d.0.exists());
    d.open().0.put(A, item("раз"), b"de").unwrap();
    fs::write(d.0.join(format!("{A}.json.tmp")), "").unwrap();
    let s = Store::open(&d.0, true).0;
    s.remove(A).unwrap();
    assert!(s.edit(A, |i| i.title.clear()).unwrap());
    assert_eq!((s.get(A).unwrap().title.as_str(), fs::read_dir(&d.0).unwrap().count()), ("раз", 3));
}

#[test]
fn viewed() {
    let d = Dir::new("viewed");
    // папку на месте файла не прочитать: отметки не пишутся, но сервер работает
    fs::create_dir_all(d.0.join("dir")).unwrap();
    let (v, notes) = Viewed::open(&d.0.join("dir"), false);
    v.opened("ab", 1).unwrap();
    assert!(notes.len() == 1 && v.all().is_empty());
    let p = d.0.join("viewed.json");
    let v = Viewed::open(&p, false).0;
    v.opened("ab", 2).unwrap();
    v.set("ab", 3, 61.5).unwrap();
    v.opened("ab", 3).unwrap();
    v.set("ab", 4, f64::NAN).unwrap();
    v.set("не хеш", -1, 0.).unwrap();
    v.remove("нет", None).unwrap();
    assert!(v.opened(&"a".repeat(101), 1).is_err());
    // чужой сайт не раздует файл выдуманными раздачами, а у прежних отметки ставятся
    let full = d.0.join("full.json");
    let many: Vec<_> = (0..10_000).map(|i| format!("\"{i}\":{{\"1\":0}}")).collect();
    fs::write(&full, format!("{{{}}}", many.join(","))).unwrap();
    let f = Viewed::open(&full, false).0;
    assert!(f.all().len() == 10_000 && f.set("новая", 1, 5.).is_err() && f.get("новая").is_empty());
    f.set("77", 2, 5.).unwrap();
    f.remove("78", None).unwrap();
    f.set("новая", 1, 5.).unwrap();
    let v = Viewed::open(&p, false).0;
    assert_eq!(v.get("ab"), Marks::from([(2, 0.), (3, 61.5), (4, 0.)]));
    v.remove("ab", Some(2)).unwrap();
    v.remove("не хеш", None).unwrap();
    assert_eq!(Viewed::open(&p, true).0.all().into_iter().collect::<Vec<_>>(), [("ab".into(), Marks::from([(3, 61.5), (4, 0.)]))]);
    Viewed::open(&p, true).0.remove("ab", None).unwrap();
    // последняя отметка снята — запись раздачи остаётся пустой и после перезапуска, как у TorrServer
    v.set("cd", 1, 0.).unwrap();
    v.remove("cd", Some(1)).unwrap();
    v.remove("ef", Some(7)).unwrap();
    let again = Viewed::open(&p, false).0;
    assert!(again.emptied("cd") && again.emptied("ef") && !again.emptied("ab") && !again.emptied("нет"));
    v.remove("cd", None).unwrap();
    v.remove("ef", None).unwrap();
    assert!(!v.emptied("cd") && v.all().len() == 1);
    // испорченный файл не затирается
    fs::write(&p, "{\"ab\":").unwrap();
    let (v, notes) = Viewed::open(&p, false);
    v.opened("cd", 1).unwrap();
    assert_eq!((notes.len(), fs::read_to_string(d.0.join("viewed.json.bad")).unwrap().as_str()), (1, "{\"ab\":"));
    assert!(fs::read_to_string(&p).unwrap().contains(r#""marks":{"cd":{"1":[0.0,"#));
}
