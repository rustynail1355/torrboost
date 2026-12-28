//! Ссылка `torrs://`: хеш, название, постер, раздел и трекеры одной строкой (base62 поверх zlib).

use ts_contract::Hash;

/// Длиннее не бывает у приложений, а разбор base62 растёт как квадрат длины.
const TOKEN_MAX: usize = 16 << 10;
/// Предел распаковки: сжатая строка может развернуться в сколько угодно.
const DATA_MAX: usize = 256 << 10;
const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

#[derive(Debug, PartialEq)]
pub struct Torrs {
    pub hash: Hash,
    pub title: String,
    pub poster: String,
    pub category: String,
    pub trackers: Vec<String>,
}

pub fn is_base62(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric())
}

/// Число в системе с основанием 62 — в байты, старший первым.
fn decode62(s: &str) -> Option<Vec<u8>> {
    let mut words: Vec<u32> = vec![]; // младшее слово первым
    for c in s.bytes() {
        let mut carry = DIGITS.iter().position(|&d| d == c)? as u64;
        for w in &mut words {
            carry += u64::from(*w) * 62;
            *w = carry as u32;
            carry >>= 32;
        }
        if carry > 0 {
            words.push(carry as u32);
        }
    }
    let bytes: Vec<u8> = words.iter().rev().flat_map(|w| w.to_be_bytes()).collect();
    let zeros = bytes.iter().take_while(|b| **b == 0).count();
    Some(bytes[zeros..].to_vec())
}

pub fn unpack(token: &str) -> Result<Torrs, &'static str> {
    let token = token.strip_prefix("torrs://").unwrap_or(token).trim();
    if token.len() > TOKEN_MAX {
        return Err("too long");
    }
    let packed = decode62(token).ok_or("wrong symbol")?;
    let data = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&packed, DATA_MAX).map_err(|_| "wrong data")?;
    let (hash, mut rest) = data.split_first_chunk::<20>().ok_or("no hash")?;
    let mut t = Torrs { hash: Hash(*hash), title: String::new(), poster: String::new(), category: String::new(), trackers: vec![] };
    while let Some((&tag, tail)) = rest.split_first() {
        if tag == 4 {
            rest = tail.get(8..).ok_or("cut")?; // размер: приложениям он не нужен
            continue;
        }
        let (len, tail) = tail.split_first_chunk::<2>().ok_or("cut")?;
        let (value, tail) = tail.split_at_checked(u16::from_le_bytes(*len).into()).ok_or("cut")?;
        rest = tail;
        let value = String::from_utf8_lossy(value).into_owned();
        match tag {
            0 if t.title.is_empty() => t.title = value,
            1 if t.poster.is_empty() => t.poster = value,
            2 => t.trackers.push(value),
            3 if t.category.is_empty() => t.category = value,
            _ => {}
        }
    }
    Ok(t)
}

/// Длиннее поле в ссылку не берём: постером бывает целая картинка, а сборка base62 растёт как квадрат длины.
const FIELD_MAX: usize = 2 << 10;

/// Байты, старший первым, — в число с основанием 62.
fn encode62(b: &[u8]) -> String {
    const STEP: u64 = 62u64.pow(5);
    let mut n: Vec<u32> = b.rchunks(4).rev().map(|c| c.iter().fold(0, |n, b| n << 8 | u32::from(*b))).collect();
    let (mut out, mut from) = (vec![], 0);
    while from < n.len() {
        let mut rem = 0u64;
        for x in &mut n[from..] {
            let v = rem << 32 | u64::from(*x);
            (*x, rem) = ((v / STEP) as u32, v % STEP);
        }
        for _ in 0..5 {
            out.push(DIGITS[(rem % 62) as usize]);
            rem /= 62;
        }
        while n.get(from) == Some(&0) {
            from += 1;
        }
    }
    while out.last() == Some(&DIGITS[0]) {
        out.pop();
    }
    out.reverse();
    out.into_iter().map(char::from).collect()
}

/// Ссылка без приставки `torrs://`, поля и порядок — как у TorrServer.
pub fn pack(hash: Hash, title: &str, poster: &str, category: &str, size: u64, trackers: &[String]) -> String {
    fn field(b: &mut Vec<u8>, tag: u8, v: &str) {
        let v = v.trim();
        if !v.is_empty() && v.len() <= FIELD_MAX {
            b.push(tag);
            b.extend((v.len() as u16).to_le_bytes());
            b.extend(v.as_bytes());
        }
    }
    let mut b = hash.0.to_vec();
    [(0, title), (1, poster), (3, category)].into_iter().for_each(|(tag, v)| field(&mut b, tag, v));
    if size > 0 {
        b.push(4);
        b.extend(size.to_le_bytes());
    }
    trackers.iter().for_each(|t| field(&mut b, 2, t));
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&b, 9);
    // Знак несёт меньше шести бит: такая ссылка заведомо длинна, а перевод в base62 растёт как квадрат длины.
    if z.len() * 8 > TOKEN_MAX * 6 {
        return String::new();
    }
    let s = encode62(&z);
    if s.len() <= TOKEN_MAX { s } else { String::new() }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn pack(b: &[u8]) -> String {
        encode62(&miniz_oxide::deflate::compress_to_vec_zlib(b, 9))
    }

    /// У потока соединения 256 КБ стека на весь запрос, а ссылка собирается в самой глубине добавления раздачи.
    #[test]
    fn packs_in_half_of_a_connection_stack() {
        let link = || super::pack(Hash([7; 20]), "Фильм", "http://p.jpg", "movie", 1 << 30, &["udp://b".into()]);
        let t = std::thread::Builder::new().stack_size(128 << 10).spawn(link).unwrap();
        assert!(unpack(&t.join().unwrap()).is_ok());
    }

    #[test]
    fn round() {
        let mut b = vec![7; 20];
        for (tag, v) in [(0u8, "Фильм 100%"), (2, "http://a/1"), (3, "movie"), (2, "udp://b"), (9, "новое"), (1, "http://p.jpg")]
        {
            b.push(tag);
            b.extend((v.len() as u16).to_le_bytes());
            b.extend(v.as_bytes());
        }
        b.push(4);
        b.extend(5u64.to_le_bytes());
        let t = unpack(&format!("torrs://{}", pack(&b))).unwrap();
        assert_eq!(
            (t.hash, t.title.as_str(), t.poster.as_str(), t.category.as_str()),
            (Hash([7; 20]), "Фильм 100%", "http://p.jpg", "movie")
        );
        assert_eq!(t.trackers, ["http://a/1", "udp://b"]);
        for cut in [21, 22, 30, b.len() - 1] {
            assert!(unpack(&pack(&b[..cut])).is_err(), "{cut}");
        }
    }

    #[test]
    fn packs_back() {
        let l = ["udp://a:1/b".to_string(), "http://c/ann?x=1".into()];
        let s = super::pack(Hash([9; 20]), " Фильм 100% ", "", "movie", 5 << 30, &l);
        assert!(is_base62(&s) && s.len() > 45);
        let t = unpack(&s).unwrap();
        assert_eq!((t.hash, &*t.title, &*t.poster, &*t.category, &t.trackers[..]), (Hash([9; 20]), "Фильм 100%", "", "movie", &l[..]));
        // Целая картинка вместо адреса постера в ссылку не идёт, остальное на месте.
        let t = unpack(&super::pack(Hash([0; 20]), "a", &"x".repeat(5000), "", 0, &[])).unwrap();
        assert_eq!((&*t.title, &*t.poster), ("a", ""));
        for n in 1..40usize {
            let b: Vec<u8> = (0..n).map(|i| (i * 37 + 1) as u8).collect();
            assert_eq!(decode62(&encode62(&b)).unwrap(), b, "{n}");
            assert_eq!(decode62(&encode62(&[&[1][..], &vec![0; n]].concat())).unwrap().len(), n + 1);
        }
    }

    #[test]
    fn garbage() {
        for s in ["", "torrs://", "0", "zzz", "торрент", "a b", &"z".repeat(TOKEN_MAX), &"z".repeat(TOKEN_MAX + 1), &pack(&[1; 19])]
        {
            assert!(unpack(s).is_err());
        }
        assert!(unpack(&pack(&vec![0; DATA_MAX + 1])).is_err(), "бомба сжатия");
        assert!(is_base62("aZ9") && !is_base62("") && !is_base62("a-b"));
    }
}
