//! Описание раздачи: bencode, .torrent, magnet, файлы. Данные приходят из сети, поэтому разбор ничего
//! не предполагает и на мусоре отвечает None.
use crate::mse::sha1;
use crate::pick::BLOCK;
use std::net::SocketAddr;

/// Конец значения bencode, которое начинается в `i`.
fn end(b: &[u8], i: usize, deep: u32) -> Option<usize> {
    match *b.get(i)? {
        b'i' => Some(i + b[i..].iter().take(24).position(|&c| c == b'e')? + 1),
        b'l' | b'd' if deep < 32 => {
            let mut j = i + 1;
            while *b.get(j)? != b'e' {
                j = end(b, j, deep + 1)?;
            }
            Some(j + 1)
        }
        b'0'..=b'9' => {
            let (n, j) = num(b, i)?;
            j.checked_add(n).filter(|&e| e <= b.len())
        }
        _ => None,
    }
}

/// Длина строки и где она начинается.
fn num(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let c = i + b.get(i..)?.iter().take(12).position(|&c| c == b':')?;
    Some((std::str::from_utf8(&b[i..c]).ok()?.parse().ok()?, c + 1))
}

pub fn get<'a>(d: &'a [u8], key: &str) -> Option<&'a [u8]> {
    if *d.first()? != b'd' {
        return None;
    }
    let mut i = 1;
    while *d.get(i)? != b'e' {
        let (n, j) = num(d, i)?;
        let k = d.get(j..j.checked_add(n)?)?;
        let e = end(d, j + n, 0)?;
        if k == key.as_bytes() {
            return Some(&d[j + n..e]);
        }
        i = e;
    }
    None
}

/// По одному, а не списком: в файле из сети их могут быть миллионы.
pub fn list(v: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut i = if v.first() == Some(&b'l') { 1 } else { v.len() };
    std::iter::from_fn(move || {
        let from = i;
        i = v.get(from).filter(|c| **c != b'e').and_then(|_| end(v, from, 0))?;
        Some(&v[from..i])
    })
}

pub fn int(v: &[u8]) -> Option<u64> {
    std::str::from_utf8(v.strip_prefix(b"i")?.strip_suffix(b"e")?).ok()?.parse().ok()
}

pub fn text(v: &[u8]) -> Option<&[u8]> {
    let (n, i) = num(v, 0)?;
    v.get(i..i.checked_add(n)?)
}

/// Длина первого значения: у ut_metadata за словарём идут сырые байты.
pub fn first_len(b: &[u8]) -> Option<usize> {
    end(b, 0, 0)
}

/// Имя раздачи: читаемое (`name.utf-8`), если автор его положил. Обычное бывает в кодировке его системы.
fn title(info: &[u8]) -> Option<String> {
    let plain = get(info, "name").and_then(text)?;
    let good = get(info, "name.utf-8").and_then(text).and_then(|b| std::str::from_utf8(b).ok()).filter(|s| !s.is_empty());
    Some(good.map_or_else(|| String::from_utf8_lossy(plain).into(), String::from))
}

/// То же для пути файла. `None` — читаемого нет или оно испорчено.
fn good_path(p: &[u8]) -> Option<String> {
    let parts = list(p).map(|v| std::str::from_utf8(text(v)?).ok().filter(|s| !s.is_empty())).collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Больше трекеров из одной раздачи не берём.
const TRACKERS: usize = 100;
/// Пределы раздачи: имя повторяется в пути каждого файла, а карта блоков растёт с размером.
const NAMES: usize = 32 << 20;
const MAX_PIECE: u64 = 64 << 20;
const MAX_TOTAL: u64 = 16 << 40;

pub struct FileInfo {
    pub path: String,
    pub off: u64,
    pub len: u64,
}

pub struct Source {
    pub ih: [u8; 20],
    pub name: String,
    pub trackers: Vec<String>,
    pub peers: Vec<SocketAddr>,
    pub info: Vec<u8>,
}

pub fn unescape(s: &str) -> String {
    let (b, mut o, mut i) = (s.as_bytes(), vec![], 0);
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(x)) => {
                o.push(x);
                i += 2;
            }
            (b'+', _) => o.push(b' '),
            (c, _) => o.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&o).into()
}

pub fn hash(s: &str) -> Option<[u8; 20]> {
    let mut v = vec![];
    if s.len() == 40 && s.is_ascii() {
        for i in 0..20 {
            v.push(u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?);
        }
    } else if s.len() == 32 {
        let (mut acc, mut n) = (0u32, 0);
        for c in s.to_ascii_uppercase().bytes() {
            acc = acc << 5 | b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".iter().position(|&x| x == c)? as u32;
            n += 5;
            if n >= 8 {
                n -= 8;
                v.push((acc >> n) as u8);
                acc &= (1 << n) - 1;
            }
        }
    }
    v.try_into().ok()
}

pub fn magnet(link: &str) -> Option<Source> {
    let (mut ih, mut name, mut trackers, mut peers) = (None, String::new(), vec![], vec![]);
    for (k, v) in link.strip_prefix("magnet:?")?.split('&').filter_map(|p| p.split_once('=')) {
        let v = unescape(v);
        match k {
            "xt" => ih = ih.or(v.strip_prefix("urn:btih:").and_then(hash)),
            "dn" => name = v,
            "tr" if trackers.len() < TRACKERS => trackers.push(v),
            "x.pe" if peers.len() < 1000 => peers.extend(v.parse::<SocketAddr>()),
            _ => {}
        }
    }
    Some(Source { ih: ih?, name, trackers, peers, info: vec![] })
}

pub fn file(t: &[u8]) -> Option<Source> {
    let info = get(t, "info")?;
    let one = get(t, "announce").into_iter();
    let many = get(t, "announce-list").into_iter().flat_map(list);
    let mut trackers: Vec<String> = vec![];
    for u in one.chain(many.flat_map(list)).filter_map(text) {
        if trackers.len() == TRACKERS {
            break;
        }
        let u = String::from_utf8_lossy(u).to_string();
        if !trackers.contains(&u) {
            trackers.push(u);
        }
    }
    let name = title(info)?;
    Some(Source { ih: sha1(&[info]), name, trackers, peers: vec![], info: info.to_vec() })
}

/// Как раздача разложена по кускам и файлам.
pub struct Layout {
    pub name: String,
    pub files: Vec<FileInfo>,
    pub hashes: Vec<u8>,
    pub piece_len: u64,
    pub total: u64,
}

/// По этим концам имён узнаём серии.
const VIDEO: [&str; 15] = ["mkv", "mp4", "avi", "m4v", "ts", "m2ts", "mts", "mov", "webm", "wmv", "mpg", "mpeg", "vob", "flv", "ogm"];

/// Следующая серия после видео, которое лежит в `film`: начало и длина. Пробники и отрывки не в счёт.
pub fn next_episode(files: &[FileInfo], film: (u64, u64)) -> Option<(u64, u64)> {
    let video = |f: &FileInfo| f.path.rsplit_once('.').is_some_and(|(_, e)| VIDEO.iter().any(|v| e.eq_ignore_ascii_case(v)));
    let i = files.iter().position(|f| (f.off, f.off + f.len) == film && video(f))?;
    files[i + 1..].iter().find(|f| video(f) && f.len >= files[i].len / 10).map(|f| (f.off, f.len))
}

impl Layout {
    /// Раздача без описания (magnet, пока его не прислали) — один пустой кусок: сеть работает, качать нечего.
    pub fn empty(name: String) -> Layout {
        Layout { name, files: vec![], hashes: vec![0; 20], piece_len: BLOCK as u64, total: BLOCK as u64 }
    }

    /// Разбор словаря `info`. Он приходит от чужих людей: что не сходится — то не раздача.
    pub fn new(i: &[u8]) -> Option<Layout> {
        let hashes = get(i, "pieces").and_then(text)?.to_vec();
        let piece_len = get(i, "piece length").and_then(int)?;
        let name = title(i)?;
        let (mut files, mut total, mut names) = (vec![], 0u64, 0);
        match get(i, "files") {
            Some(l) => {
                for f in list(l) {
                    let len = get(f, "length").and_then(int)?;
                    let path = get(f, "path")?;
                    let good = get(f, "path.utf-8").unwrap_or_default();
                    names += size_of::<(Option<String>, FileInfo)>() + name.len() + path.len() + good.len();
                    if names > NAMES {
                        return None;
                    }
                    let path = list(path).filter_map(text).map(String::from_utf8_lossy).collect::<Vec<_>>().join("/");
                    // Показываем читаемый путь, а место в списке — по обычному: номера файлов у приложений
                    // и отметки «просмотрено» не должны съехать.
                    let (path, plain) = match good_path(good) {
                        Some(good) => (good, Some(path)),
                        None => (path, None),
                    };
                    files.push((plain, FileInfo { path: format!("{name}/{path}"), off: total, len }));
                    total = total.checked_add(len)?;
                }
            }
            None => {
                total = get(i, "length").and_then(int)?;
                files.push((None, FileInfo { path: name.clone(), off: 0, len: total }));
            }
        }
        let sane = piece_len % BLOCK as u64 == 0 && (BLOCK as u64..=MAX_PIECE).contains(&piece_len) && (1..=MAX_TOTAL).contains(&total);
        if !sane || hashes.len() % 20 != 0 || total.div_ceil(piece_len) != hashes.len() as u64 / 20 {
            return None;
        }
        // Имя раздачи у всех одно: сравнивать его каждый раз — секунды на раздаче из ста тысяч файлов.
        let common = if files.len() > 1 { name.len() + 1 } else { 0 };
        fn key((plain, f): &(Option<String>, FileInfo), common: usize) -> &str {
            plain.as_deref().unwrap_or(&f.path[common..])
        }
        files.sort_by(|a, b| natural(key(a, common)).cmp(natural(key(b, common))));
        let files = files.into_iter().map(|(_, f)| f).collect();
        Some(Layout { name, files, hashes, piece_len, total })
    }
}

/// Порядок файлов: числа в именах сравниваются как числа. Слово, число, слово, число…
fn natural(mut s: &str) -> impl Iterator<Item = (&str, Option<u64>)> {
    let digit = |c: &char| c.is_ascii_digit();
    std::iter::from_fn(move || {
        if s.is_empty() {
            return None;
        }
        let (word, rest) = s.split_at(s.find(|c| digit(&c)).unwrap_or(s.len()));
        let (number, rest) = rest.split_at(rest.find(|c| !digit(&c)).unwrap_or(rest.len()));
        s = rest;
        let n = number.bytes().fold(0u64, |n, b| n.saturating_mul(10).saturating_add((b - b'0') as u64));
        Some((word, (!number.is_empty()).then_some(n)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_in_names_are_numbers() {
        let mut v = ["s1e10", "s1e2", "S2", "a", "s1e2b", "s01e3", "10", "9", ""];
        v.sort_by(|a, b| natural(a).cmp(natural(b)));
        assert_eq!(v, ["", "9", "10", "S2", "a", "s1e2", "s1e2b", "s01e3", "s1e10"]);
    }

    fn info(files: &str, name: usize, piece: u64, pieces: usize) -> Vec<u8> {
        let name = "a".repeat(name);
        let mut b = format!("d{files}4:name{}:{name}12:piece lengthi{piece}e6:pieces{}:", name.len(), pieces * 20).into_bytes();
        b.resize(b.len() + pieces * 20, 0);
        b.push(b'e');
        b
    }

    #[test]
    fn memory_does_not_grow_with_names_times_files() {
        let files = |n: usize| format!("5:filesld6:lengthi1e4:pathlee{}e", "d6:lengthi0e4:pathlee".repeat(n));
        assert!(Layout::new(&info(&files(100), 100, 16384, 1)).is_some());
        assert!(Layout::new(&info(&files(20_000), 1 << 20, 16384, 1)).is_none());
        // карта блоков: 800 тысяч кусков по 256 МиБ
        assert!(Layout::new(&info(&format!("6:lengthi{}e", 800_000u64 << 28), 1, 1 << 28, 800_000)).is_none());
        assert!(Layout::new(&info(&format!("6:lengthi{}e", 1000u64 << 24), 1, 1 << 24, 1000)).is_some());
    }

    /// Старые раздачи хранят имена в своей кодировке, а рядом кладут их же в UTF-8. Показываем вторые,
    /// но порядок файлов прежний: по номерам хранятся отметки «просмотрено» и ссылки приложений.
    #[test]
    fn readable_names_keep_the_order() {
        let s = |t: &[u8]| [format!("{}:", t.len()).as_bytes(), t].concat();
        let one = |raw: &[u8], utf: Option<&[u8]>| {
            let utf = utf.map_or(vec![], |u| [&s(b"path.utf-8")[..], b"l", &s(u), b"e"].concat());
            [&b"d6:lengthi1e4:pathl"[..], &s(raw), b"e", &utf, b"e"].concat()
        };
        let torrent = |files: &[u8], utf: &[u8]| {
            let utf = if utf.is_empty() { vec![] } else { [s(b"name.utf-8"), s(utf)].concat() };
            [&b"d5:filesl"[..], files, b"e4:name", &s(b"\xd4"), &utf, b"12:piece lengthi16384e6:pieces20:", &[0; 20], b"e"].concat()
        };
        let show = |i: &[u8]| {
            let l = Layout::new(i).unwrap();
            (l.name, l.files.into_iter().map(|f| (f.path, f.off)).collect::<Vec<_>>())
        };
        // по обычным именам порядок «1, 2, 3», по читаемым был бы обратный
        let files = [one(b"1\xff", Some("в".as_bytes())), one(b"3", Some("а".as_bytes())), one(b"2", Some("б".as_bytes()))].concat();
        let all = |n: &str, f: [&str; 3]| {
            (n.to_string(), vec![(format!("{n}/{}", f[0]), 0), (format!("{n}/{}", f[1]), 2), (format!("{n}/{}", f[2]), 1)])
        };
        assert_eq!(show(&torrent(&files, "Фильм".as_bytes())), all("Фильм", ["в", "б", "а"]));
        // пустые и испорченные поля не лучше обычных
        let bad = [one(b"1", Some(b"\xff")), one(b"3", Some(b"")), one(b"2", None)].concat();
        assert_eq!(show(&torrent(&bad, b"\xff")), all("\u{fffd}", ["1", "2", "3"]));
        assert_eq!(show(&torrent(&bad, b"")), all("\u{fffd}", ["1", "2", "3"]));
        // единственный файл, и то же имя — у ещё не открытой раздачи
        let single = [
            &b"d6:lengthi1e4:name1:\xd4"[..],
            &s(b"name.utf-8"),
            &s("Кино.mkv".as_bytes()),
            b"12:piece lengthi16384e6:pieces20:",
            &[0; 20],
            b"e",
        ];
        let single = single.concat();
        assert_eq!(show(&single), ("Кино.mkv".into(), vec![("Кино.mkv".into(), 0)]));
        assert_eq!(file(&[b"d4:info", &single[..], b"e"].concat()).unwrap().name, "Кино.mkv");
    }

    #[test]
    fn many_trackers_take_no_time() {
        let all: String = (0..200_000).map(|i| format!("l7:{i:07}e")).collect();
        let b = [&b"d13:announce-listl"[..], all.as_bytes(), b"e4:infod4:name1:aee"].concat();
        let t = std::time::Instant::now();
        assert_eq!(file(&b).unwrap().trackers.len(), TRACKERS);
        assert!(t.elapsed().as_secs() < 30); // сверка каждого с каждым шла бы минутами, а обычно тут полсекунды
    }
}
