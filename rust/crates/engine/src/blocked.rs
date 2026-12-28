//! Список запрещённых адресов: файл `blocklist` рядом с настройками, как у TorrServer. Строка — `название:первый-последний`,
//! так же записаны готовые списки (формат P2P). Читается при запуске.
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

/// Самые большие готовые списки — около 20 МБ.
const SIZE: u64 = 64 << 20;

/// Диапазоны по порядку и без пересечений.
#[derive(Clone, Default)]
pub struct Blocked(Arc<[(u32, u32)]>);

impl Blocked {
    /// Файла нет — никто не запрещён.
    pub fn load(file: &Path) -> Blocked {
        let Ok(m) = std::fs::metadata(file) else { return Blocked::default() };
        if m.len() > SIZE {
            crate::log!("ОШИБКА: {} больше {} МБ, список запрещённых адресов не действует", file.display(), SIZE >> 20);
            return Blocked::default();
        }
        let text = match std::fs::read(file) {
            Ok(b) => b,
            Err(e) => {
                crate::log!("ОШИБКА: {} не читается, список запрещённых адресов не действует: {e}", file.display());
                return Blocked::default();
            }
        };
        let (list, bad) = parse(&text);
        crate::log!("запрещённых адресов: диапазонов {}, из {}", list.0.len(), file.display());
        if let Some(first) = bad.first() {
            crate::log!("ОШИБКА: {}, непонятных строк: {}, первая — {first}; нужно «название:1.2.3.4-1.2.3.9»", file.display(), bad.len());
        }
        list
    }

    pub fn has(&self, ip: IpAddr) -> bool {
        let IpAddr::V4(ip) = ip.to_canonical() else { return false };
        let i = self.0.partition_point(|r| r.0 <= ip.into());
        i > 0 && self.0[i - 1].1 >= ip.into()
    }
}

/// Диапазоны и номера строк, которые не поняли: из-за одной ошибки весь список не пропадает.
fn parse(text: &[u8]) -> (Blocked, Vec<usize>) {
    let (mut all, mut bad) = (vec![], vec![]);
    for (i, l) in text.split(|b| *b == b'\n').enumerate() {
        let l = String::from_utf8_lossy(l);
        let l = l.trim_start_matches('\u{feff}').trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        // В названии двоеточия бывают, в диапазоне — нет.
        let ends = l.rsplit_once(':').and_then(|(_, r)| r.split_once('-'));
        let ip = |s: &str| s.trim().parse::<Ipv4Addr>().ok().map(u32::from);
        match ends.and_then(|(a, b)| Some((ip(a)?, ip(b)?))) {
            Some((a, b)) if a <= b => all.push((a, b)),
            _ => bad.push(i + 1),
        }
    }
    all.sort_unstable();
    let mut out: Vec<(u32, u32)> = vec![];
    for (a, b) in all {
        match out.last_mut() {
            Some(l) if a <= l.1.saturating_add(1) => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    (Blocked(out.into()), bad)
}

#[cfg(test)]
impl Blocked {
    pub fn of(text: &str) -> Blocked {
        parse(text.as_bytes()).0
    }
}

#[test]
fn ranges() {
    let (b, bad) = parse("\u{feff}# свои\r\n\r\nа: б:1.2.3.0-1.2.3.9\r\nв:1.2.3.5-1.2.4.0\nг:1.2.4.1-1.2.4.1\nд:9.9.9.9-9.9.9.9\nмусор\nе:5.0.0.2-5.0.0.1\nж:1-2".as_bytes());
    assert_eq!((b.0.len(), bad), (2, vec![7, 8, 9]), "соседние диапазоны слиты, плохие строки названы");
    let has = |s: &str| b.has(s.parse().unwrap());
    assert!(["1.2.3.0", "1.2.3.255", "1.2.4.1", "9.9.9.9", "::ffff:9.9.9.9"].into_iter().all(has));
    assert!(!["1.2.2.255", "1.2.4.2", "9.9.9.8", "0.0.0.0", "255.255.255.255", "::1"].into_iter().any(has));
    let all = Blocked::of("все:0.0.0.0-255.255.255.255\nещё:255.255.255.255-255.255.255.255");
    assert!(all.0.len() == 1 && all.has([0, 0, 0, 0].into()) && all.has([255; 4].into()) && !Blocked::default().has([1; 4].into()));
}
