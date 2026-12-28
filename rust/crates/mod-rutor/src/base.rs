//! База на диске, один файл:
//!
//! ```text
//! записи     длина ключа u32, длина JSON u32, время i64, ключ, JSON
//! места      по каждому слову — где лежат его записи, u32 по возрастанию
//! слова      хеш u64, номер первого места u32, сколько мест u32; по возрастанию хеша
//! хвост      начало мест u64, начало слов u64, слов u64, записей u64, знак формата
//! ```
//!
//! Числа — от младшего байта. В памяти остаётся хеш каждого 256-го слова. Поиск читает с диска
//! места нужных слов и найденные записи. Слова различаются только хешем: на сто тысяч слов
//! вероятность совпадения — одна на миллиарды, и цена ему — лишняя строка в ответе.

use crate::record::{self, Record};
use crate::text;
use flate2::bufread::DeflateDecoder;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::Arc;
use ts_http::{Chunk, Source};

const MAGIC: &[u8; 8] = b"TSRUTOR1";
const TAIL: usize = 40;
const HEAD: usize = 16; // перед ключом записи
const WORD: usize = 16;
const PAGE: usize = 256; // слов на один хеш в памяти

// Подменённая база не должна занять диск и память: разбор идёт внутри сервера. Сейчас в ней
// 244 МБ, 365 тысяч записей, 3 млн мест и сто тысяч слов; на диске — 280 МБ.
const MAX_UNPACKED: u64 = 1 << 30;
const MAX_DOCS: usize = if cfg!(test) { 2000 } else { 1_500_000 };
const MAX_PLACES: usize = 8_000_000;
const MAX_WORDS: usize = 500_000;
const MAX_BASE: u32 = 800 << 20;
/// Длиннее ни ключ, ни JSON одной записи не бывают, даже когда каждый знак записан шестью.
const MAX_PART: usize = 8 * record::TOO_LONG;
/// Сколько читать с начала записи: хватает почти любой.
const READ: usize = 4096;
/// Ответ уходит кусками примерно такого размера.
const PART: usize = 16 << 10;
/// Через сколько записей спрашивать, нужен ли ещё ответ.
const ASK: usize = 256;
/// Сколько знаков запроса сравнивать с названиями; на состав ответа это не влияет.
const MAX_KEY: usize = 200;

fn bad(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |a, b| (a ^ b as u64).wrapping_mul(0x100000001b3))
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}

/// Раскладывает rutor.ls (массив JSON, сжатый deflate) в файл out. Возвращает, сколько в нём
/// записей, слов и пропущенных записей. `go_on` спрашивают по ходу дела, его ошибка прерывает работу.
pub fn build(src: impl BufRead, out: &Path, go_on: &dyn Fn() -> io::Result<()>) -> io::Result<(usize, usize, usize)> {
    let mut w = BufWriter::with_capacity(1 << 16, File::create(out)?);
    let mut ids: HashMap<u64, u32> = HashMap::new();
    let mut pairs: Vec<(u32, u32)> = Vec::new(); // номер слова, место записи
    let (mut pos, mut docs, mut skipped) = (0u32, 0usize, 0usize);
    let (mut json, mut key) = (Vec::new(), String::new());

    record::each(BufReader::with_capacity(1 << 16, Asking(DeflateDecoder::new(src).take(MAX_UNPACKED), go_on)), |raw| {
        if docs > MAX_DOCS || pairs.len() > MAX_PLACES || ids.len() > MAX_WORDS || pos > MAX_BASE {
            return Err(bad("база неправдоподобно велика"));
        }
        let Some((r, secs)) = Record::parse(raw) else {
            skipped += 1;
            return Ok(());
        };
        text::words(&r.title, |t| {
            let next = ids.len() as u32;
            pairs.push((*ids.entry(hash(t)).or_insert(next), pos));
        });
        key.clear();
        key.extend(text::clear(&r.name));
        for n in r.names.iter().flatten().flatten() {
            key.extend(text::clear(n));
        }
        key += &r.year.to_string();
        r.json(&mut json);
        w.write_all(&(key.len() as u32).to_le_bytes())?;
        w.write_all(&(json.len() as u32).to_le_bytes())?;
        w.write_all(&secs.to_le_bytes())?;
        w.write_all(key.as_bytes())?;
        w.write_all(&json)?;
        pos = pos.checked_add((HEAD + key.len() + json.len()) as u32).ok_or_else(|| bad("база неправдоподобно велика"))?;
        docs += 1;
        Ok(())
    })?;
    if docs == 0 || skipped > docs {
        return Err(bad("в базе нет годных записей или их меньше половины"));
    }

    go_on()?;
    pairs.sort_unstable();
    pairs.dedup();
    let mut spans = vec![(0u32, 0u32); ids.len()];
    for (i, (id, place)) in pairs.iter().enumerate() {
        let s = &mut spans[*id as usize];
        if s.1 == 0 {
            s.0 = i as u32;
        }
        s.1 += 1;
        w.write_all(&place.to_le_bytes())?;
    }
    let words_at = pos as u64 + pairs.len() as u64 * 4;
    drop(pairs);
    let mut words: Vec<(u64, u32)> = ids.into_iter().collect();
    words.sort_unstable();
    for (h, id) in &words {
        let (first, n) = spans[*id as usize];
        w.write_all(&h.to_le_bytes())?;
        w.write_all(&first.to_le_bytes())?;
        w.write_all(&n.to_le_bytes())?;
    }
    for n in [pos as u64, words_at, words.len() as u64, docs as u64] {
        w.write_all(&n.to_le_bytes())?;
    }
    w.write_all(MAGIC)?;
    let f = w.into_inner()?;
    go_on()?;
    f.sync_all()?;
    go_on()?;
    Ok((docs, words.len(), skipped))
}

/// Перед каждой порцией распакованного спрашивает, продолжать ли.
struct Asking<'a, R>(R, &'a dyn Fn() -> io::Result<()>);

impl<R: Read> Read for Asking<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.1()?;
        self.0.read(b)
    }
}

pub struct Base {
    file: File,
    places_at: u64,
    words_at: u64,
    words: usize,
    pages: Vec<u64>,
}

struct Hit {
    distance: u32,
    secs: i64,
    json_at: u32,
    json_len: u32,
}

impl Base {
    /// Открывает базу и проверяет, что она дописана до конца.
    pub fn open(path: &Path) -> io::Result<Base> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut tail = [0u8; TAIL];
        read_at(&file, &mut tail, size.checked_sub(TAIL as u64).ok_or_else(|| bad("файл слишком короткий"))?)?;
        let (places_at, words_at, words) = (u64_at(&tail, 0), u64_at(&tail, 8), u64_at(&tail, 16));
        let whole = words.checked_mul(WORD as u64).and_then(|n| n.checked_add(words_at)).and_then(|n| n.checked_add(TAIL as u64));
        if &tail[32..] != MAGIC || whole != Some(size) || places_at > words_at {
            return Err(bad("файл повреждён или другого формата"));
        }
        let mut pages = Vec::with_capacity((words as usize).div_ceil(PAGE));
        for i in (0..words).step_by(PAGE) {
            let mut h = [0u8; 8];
            read_at(&file, &mut h, words_at + i * WORD as u64)?;
            pages.push(u64::from_le_bytes(h));
        }
        Ok(Base { file, places_at, words_at, words: words as usize, pages })
    }

    /// Места записей, где встречается слово, по возрастанию.
    fn places(&self, h: u64) -> io::Result<Vec<u32>> {
        let Some(page) = self.pages.partition_point(|x| *x <= h).checked_sub(1) else { return Ok(vec![]) };
        let first = page * PAGE;
        let mut buf = vec![0u8; PAGE.min(self.words - first) * WORD];
        read_at(&self.file, &mut buf, self.words_at + (first * WORD) as u64)?;
        let Some(w) = buf.as_chunks::<WORD>().0.iter().find(|w| u64_at(*w, 0) == h) else { return Ok(vec![]) };
        let (at, n) = (self.places_at + u32_at(w, 8) as u64 * 4, u32_at(w, 12) as u64 * 4);
        if at + n > self.words_at {
            return Err(bad("повреждён указатель слов"));
        }
        let mut buf = vec![0u8; n as usize];
        read_at(&self.file, &mut buf, at)?;
        Ok(buf.as_chunks().0.iter().map(|c| u32::from_le_bytes(*c)).collect())
    }

    /// Записи, где есть все слова запроса: сначала похожие по названию, из равных — новые. `needless` —
    /// ответ уже никому не нужен: поиск бросаем, найденного нет.
    pub fn search(self: &Arc<Self>, query: &str, needless: &mut dyn FnMut() -> bool) -> io::Result<Found> {
        let mut hashes = vec![];
        text::words(query, |w| hashes.push(hash(w)));
        hashes.sort_unstable();
        hashes.dedup();
        let mut places: Option<Vec<u32>> = None;
        for h in hashes {
            let next = self.places(h)?;
            places = Some(match places {
                None => next,
                Some(mut p) => {
                    p.retain(|x| next.binary_search(x).is_ok());
                    p
                }
            });
            if places.as_ref().is_some_and(Vec::is_empty) {
                break;
            }
        }
        let want: Vec<char> = text::clear(query).take(MAX_KEY).collect();
        let (mut row, mut key, mut buf) = (vec![], vec![], vec![0u8; READ]);
        let places = places.unwrap_or_default();
        let mut hits = Vec::with_capacity(places.len());
        for (i, at) in places.into_iter().enumerate() {
            if i.is_multiple_of(ASK) && needless() {
                return Ok(Found::default());
            }
            // Одним чтением — и ключ, и почти всегда весь JSON: он останется в кэше системы и
            // при ответе второй раз с диска не пойдёт.
            let n = READ.min((self.places_at - (at as u64).min(self.places_at)) as usize);
            if n < HEAD {
                return Err(bad("повреждено место записи"));
            }
            read_at(&self.file, &mut buf[..n], at as u64)?;
            let (key_len, json_len) = (u32_at(&buf, 0) as usize, u32_at(&buf, 4));
            let secs = u64_at(&buf, 8) as i64;
            let whole = key_len <= MAX_PART && json_len as usize <= MAX_PART;
            if !whole || at as u64 + (HEAD + key_len) as u64 + json_len as u64 > self.places_at {
                return Err(bad("повреждена запись"));
            }
            if HEAD + key_len > n {
                buf.resize(buf.len().max(HEAD + key_len), 0);
                read_at(&self.file, &mut buf[..HEAD + key_len], at as u64)?;
            }
            key.clear();
            key.extend(std::str::from_utf8(&buf[HEAD..HEAD + key_len]).map_err(|_| bad("повреждён ключ записи"))?.chars());
            hits.push(Hit { distance: text::distance(&want, &key, &mut row), secs, json_at: at + (HEAD + key_len) as u32, json_len });
        }
        // При полном равенстве остаётся порядок базы. У TorrServer он в этом случае случайный.
        hits.sort_by(|a, b| a.distance.cmp(&b.distance).then(b.secs.cmp(&a.secs)));
        // Дальше нужны только места: пока клиент читает ответ, лишнего не держим.
        Ok(Found::new(self.clone(), hits.iter().map(|h| (h.json_at, h.json_len)).collect()))
    }
}

/// Найденное: в памяти только места записей, сами они читаются с диска по мере отправки.
#[derive(Default)]
pub struct Found {
    base: Option<Arc<Base>>,
    hits: Vec<(u32, u32)>, // место JSON и его длина
    /// Сколько записей уже отдано.
    next: usize,
}

impl Found {
    fn new(base: Arc<Base>, hits: Vec<(u32, u32)>) -> Found {
        Found { base: Some(base), hits, next: 0 }
    }

    /// Только первые `n`, самые похожие.
    pub fn first(mut self, n: usize) -> Found {
        self.hits.truncate(n);
        self
    }

    /// Длина ответа: скобки, запятые, записи.
    pub fn len(&self) -> u64 {
        self.hits.iter().map(|h| h.1 as u64 + 1).sum::<u64>().max(1) + 1
    }
}

impl Source for Found {
    fn next(&mut self, _: u64) -> io::Result<Chunk> {
        let mut out = Vec::with_capacity(PART + PART / 4);
        if self.next == 0 {
            out.push(b'[');
        }
        while out.len() < PART {
            let (Some(&(at, len)), Some(base)) = (self.hits.get(self.next), &self.base) else {
                out.push(b']');
                break;
            };
            if self.next > 0 {
                out.push(b',');
            }
            let from = out.len();
            out.resize(from + len as usize, 0);
            // Длина уже обещана, поэтому при ошибке соединение обрывается.
            read_at(&base.file, &mut out[from..], at as u64).inspect_err(|e| ts_sys::log!("search_rutor: база не читается: {e}"))?;
            self.next += 1;
        }
        Ok(Chunk::Memory { at: 0, len: out.len(), data: out.into() })
    }
}

fn read_at(f: &File, mut buf: &mut [u8], mut at: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = ts_sys::read_at(f, buf, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(json: &str) -> Vec<u8> {
        let mut z = flate2::write::DeflateEncoder::new(vec![], Default::default());
        z.write_all(json.as_bytes()).unwrap();
        z.finish().unwrap()
    }

    fn file(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("tsrutor-{}-{name}", std::process::id()))
    }

    fn ask(b: &Arc<Base>, q: &str) -> Vec<String> {
        read(b.search(q, &mut || false).unwrap(), q)
    }

    fn read(mut f: Found, q: &str) -> Vec<String> {
        let (len, mut s) = (f.len() as usize, vec![]);
        while s.len() < len {
            let Chunk::Memory { data: b, .. } = f.next(0).unwrap() else { panic!() };
            s.extend_from_slice(&b);
        }
        assert_eq!(s.len(), len, "{q}");
        let v: Vec<serde_json::Value> = serde_json::from_slice(&s).unwrap();
        v.iter().map(|x| x["Hash"].as_str().unwrap().into()).collect()
    }

    #[test]
    fn builds_and_finds() {
        let p = file("find");
        let rec = |h: &str, t: &str, n: &str, y: i64, d: &str| {
            format!(r#"{{"Title":"{t}","Name":"{n}","Names":null,"Hash":"{h}","Year":{y},"CreateDate":"{d}T00:00:00+03:00"}}"#)
        };
        let mut all = vec![
            rec("a", "Матрица: Перезагрузка (2003)", "Матрица: Перезагрузка", 2003, "2020-01-01"),
            rec("b", "Матрица (1999) BDRip", "Матрица", 1999, "2020-01-01"),
            rec("c", "Матрица (1999) UHD", "Матрица", 1999, "2021-01-01"),
            r#"{"Year":"негодная"}"#.into(),
            rec("d", "Матрица (1999) WEB", "Матрица", 1999, "2021-01-01"),
            rec("e", &format!("Длинная {}", "ы".repeat(4000)), &"ы".repeat(4000), 2000, "2021-01-01"),
        ];
        all.extend((0..600).map(|i| rec(&format!("n{i}"), &format!("Фильм номер{i} Фильм"), "Фильм", 2000, "2020-01-01")));
        let (docs, words, skipped) = build(&pack(&format!("[{}]", all.join(",")))[..], &p, &|| Ok(())).unwrap();
        assert_eq!((docs, skipped), (605, 1));
        let b = Arc::new(Base::open(&p).unwrap());
        assert_eq!(b.words, words);
        assert_eq!(ask(&b, "матрица"), ["c", "d", "b", "a"]);
        assert_eq!(ask(&b, "МАТРИЦА bdrip 1999"), ["b"]);
        assert_eq!(ask(&b, "матриц"), Vec::<String>::new());
        assert_eq!(ask(&b, "длинная"), ["e"]);
        assert_eq!(ask(&b, "фильм").len(), 600);
        // просили только первые; ответ стал не нужен — сразу или посреди поиска
        let first = |n| read(b.search("матрица", &mut || false).unwrap().first(n), "первые");
        assert_eq!((first(2), first(0), first(9).len()), (vec!["c".to_string(), "d".into()], vec![], 4));
        let mut asked = 0;
        let mut gone = || {
            asked += 1;
            asked > 1
        };
        assert!(read(b.search("фильм", &mut gone).unwrap(), "ушёл").is_empty());
        assert_eq!(asked, 2);
        for i in 0..600 {
            assert_eq!(ask(&b, &format!("номер{i}")), [format!("n{i}")]);
        }
        for q in ["", "и", "матрица нет", "нет матрица", "!!!"] {
            assert!(ask(&b, q).is_empty(), "{q}");
        }
        std::fs::remove_file(p).unwrap();
    }

    #[test]
    fn refuses_broken() {
        let p = file("broken");
        let good = pack(r#"[{"Title":"x","Hash":"1"}]"#);
        let go: &dyn Fn() -> io::Result<()> = &|| Ok(());
        assert!(build(&good[..good.len() / 2], &p, go).is_err());
        assert!(build(&pack("[]")[..], &p, go).is_err());
        assert!(build(&b"<html>"[..], &p, go).is_err());
        assert!(build(&good[..], &p, &|| Err(bad("хватит"))).is_err());
        // Пустых записей влезает много, поэтому считаются и они.
        assert!(build(&pack(&format!("[{}]", "{},".repeat(MAX_DOCS + 2)))[..], &p, go).is_err());
        build(&good[..], &p, go).unwrap();
        let whole = std::fs::read(&p).unwrap();
        for cut in 0..whole.len() {
            std::fs::write(&p, &whole[..cut]).unwrap();
            assert!(Base::open(&p).is_err(), "{cut}");
        }
        std::fs::remove_file(p).unwrap();
    }
}
