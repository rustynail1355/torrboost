//! Достаёт одну программу из архива выпуска. Архив к этому времени уже сверен с подписанной суммой, поэтому разбираем
//! только то, что кладёт в него `release.sh`; всё непонятное — `None`.

use miniz_oxide::inflate::decompress_to_vec_with_limit as inflate;

fn le(b: &[u8], at: usize, len: usize) -> Option<usize> {
    let end = at.checked_add(len)?;
    Some(b.get(at..end)?.iter().rev().fold(0, |n, b| n << 8 | *b as usize))
}

/// Файл `name` из `.tar.gz`.
pub fn tar_gz(b: &[u8], name: &str, max: usize) -> Option<Vec<u8>> {
    if b.get(..3)? != [0x1f, 0x8b, 8] {
        return None;
    }
    let (flags, mut at) = (b.get(3)?, 10);
    if flags & 4 != 0 {
        at += 2 + le(b, at, 2)?;
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            at += b.get(at..)?.iter().position(|c| *c == 0)? + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    let tar = inflate(b.get(at..)?, max).ok()?;
    let mut at = 0;
    loop {
        let head = tar.get(at..at + 512)?;
        let word = |from: usize, len: usize| head[from..from + len].split(|c| *c == 0).next().and_then(|s| std::str::from_utf8(s).ok());
        let len = usize::from_str_radix(word(124, 12)?.trim(), 8).ok()?;
        let start = at + 512;
        if word(0, 100)? == name && matches!(head[156], b'0' | 0) {
            return tar.get(start..start.checked_add(len)?).map(<[u8]>::to_vec);
        }
        at = start.checked_add(len)?.checked_next_multiple_of(512)?;
    }
}

/// Файл `name` из `.zip`. Ищем по оглавлению в конце: в заголовке перед самим файлом размера может и не быть.
pub fn zip(b: &[u8], name: &str, max: usize) -> Option<Vec<u8>> {
    let end = b.windows(4).rposition(|w| w == b"PK\x05\x06")?;
    let (count, mut at) = (le(b, end + 10, 2)?, le(b, end + 16, 4)?);
    for _ in 0..count {
        if b.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let [method, packed, size] = [(10, 2), (20, 4), (24, 4)].map(|(o, l)| le(b, at + o, l));
        let [n, extra, note] = [28, 30, 32].map(|o| le(b, at + o, 2));
        let (n, head) = (n?, le(b, at + 42, 4)?);
        if b.get(at + 46..at + 46 + n)? == name.as_bytes() {
            let from = head + 30 + le(b, head + 26, 2)? + le(b, head + 28, 2)?;
            let data = b.get(from..from.checked_add(packed?)?)?;
            let out = match method? {
                0 => data.to_vec(),
                8 => inflate(data, max).ok()?,
                _ => return None,
            };
            return (Some(out.len()) == size).then_some(out);
        }
        at += 46 + n + extra? + note?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use miniz_oxide::deflate::compress_to_vec;

    fn put(b: &mut [u8], at: usize, len: usize, v: usize) {
        (0..len).for_each(|i| b[at + i] = (v >> (8 * i)) as u8);
    }

    #[test]
    fn from_tar_gz() {
        let mut tar = vec![];
        for (name, data) in [("a/README.md", &b"text"[..]), ("a/torrserver", &[7; 1000]), ("a/z", b"")] {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
            h[156] = b'0';
            tar.extend(h);
            tar.extend(data);
            tar.resize(tar.len().next_multiple_of(512), 0);
        }
        tar.extend([0; 1024]);
        let body = compress_to_vec(&tar, 6);
        for head in [&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3][..], b"\x1f\x8b\x08\x08\0\0\0\0\0\x03name.tar\0"] {
            let gz = [head, &body, &[0; 8]].concat();
            assert_eq!(tar_gz(&gz, "a/torrserver", 1 << 20).unwrap(), [7; 1000]);
            assert!(tar_gz(&gz, "a/нет", 1 << 20).is_none() && tar_gz(&gz, "a/torrserver", 1000).is_none());
            assert!(tar_gz(&gz[..gz.len() / 2], "a/torrserver", 1 << 20).is_none() && tar_gz(b"", "a", 9).is_none());
        }
    }

    #[test]
    fn from_zip() {
        let (mut z, mut list) = (vec![], vec![]);
        for (name, data, method) in [("a/README.md", &b"text"[..], 0), ("a/torrserver.exe", &[7; 1000], 8)] {
            let packed = if method == 8 { compress_to_vec(data, 6) } else { data.to_vec() };
            let (mut h, mut c) = ([0u8; 30], [0u8; 46]);
            h[..4].copy_from_slice(b"PK\x03\x04");
            put(&mut h, 26, 2, name.len());
            c[..4].copy_from_slice(b"PK\x01\x02");
            for (at, len, v) in [(10, 2, method), (20, 4, packed.len()), (24, 4, data.len()), (28, 2, name.len()), (42, 4, z.len())] {
                put(&mut c, at, len, v);
            }
            z.extend([&h[..], name.as_bytes(), &packed].concat());
            list.extend([&c[..], name.as_bytes()].concat());
        }
        let mut e = [0u8; 22];
        e[..4].copy_from_slice(b"PK\x05\x06");
        put(&mut e, 10, 2, 2);
        put(&mut e, 16, 4, z.len());
        z.extend([&list[..], &e].concat());
        assert_eq!(zip(&z, "a/torrserver.exe", 1 << 20).unwrap(), [7; 1000]);
        assert_eq!(zip(&z, "a/README.md", 1 << 20).unwrap(), b"text");
        assert!(zip(&z, "a/нет", 1 << 20).is_none() && zip(&z, "a/torrserver.exe", 999).is_none());
        assert!(zip(&z[..z.len() - 30], "a/README.md", 1 << 20).is_none() && zip(b"", "a", 9).is_none());
    }
}
