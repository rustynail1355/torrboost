//! Тексты на двух языках и запись чисел, как у TorrServer.

use crate::{en, ru};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Lang {
    #[default]
    Ru,
    En,
}

pub fn tr(lang: Lang, key: &'static str) -> &'static str {
    let find = |all: &[(&str, &'static str)]| all.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let own = if lang == Lang::En { find(en::TEXTS) } else { None };
    own.or_else(|| find(ru::TEXTS)).unwrap_or(key)
}

/// Ставит значения на место `%s`, `%d`, `%v` по порядку.
pub fn fill(text: &str, with: &[&str]) -> String {
    let (mut out, mut rest, mut with) = (String::new(), text, with.iter());
    while let Some(i) = rest.find('%') {
        out += &rest[..i];
        let known = matches!(rest.as_bytes().get(i + 1), Some(b's' | b'd' | b'v'));
        match with.next().filter(|_| known) {
            Some(v) => {
                out += v;
                rest = &rest[i + 2..];
            }
            None => {
                out.push('%');
                rest = &rest[i + 1..];
            }
        }
    }
    out + rest
}

/// Чужой текст внутри сообщения с разметкой.
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Длина, как её считает Telegram: смайлик — две буквы.
pub fn length(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Не длиннее `max` букв по счёту Telegram.
pub fn cut(s: &str, max: usize) -> String {
    if length(s) <= max {
        return s.into();
    }
    let mut left = max - 1;
    let fits = |c: &char| left.checked_sub(c.len_utf16()).map(|n| left = n).is_some();
    s.chars().take_while(fits).chain(['…']).collect()
}

pub fn size(n: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if n < 10 {
        return format!("{n} B");
    }
    let e = n.ilog2() as usize / 10;
    let v = (n as f64 / (1u64 << (10 * e)) as f64 * 10. + 0.5).floor() / 10.;
    if v < 10. { format!("{v:.1} {}", UNITS[e]) } else { format!("{v:.0} {}", UNITS[e]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Оба языка знают одно и то же, и мест для значений в них поровну.
    #[test]
    fn every_text_is_there() {
        let keys = |t: &[(&'static str, &str)]| t.iter().map(|(k, _)| *k).collect::<Vec<_>>();
        assert_eq!(keys(ru::TEXTS), keys(en::TEXTS));
        for ((k, a), (_, b)) in ru::TEXTS.iter().zip(en::TEXTS) {
            let places = |s: &str| s.matches('%').count();
            assert_eq!(places(a), places(b), "{k}");
        }
    }

    #[test]
    fn numbers_and_places() {
        for (n, s) in [
            (0, "0 B"),
            (9, "9 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (10 << 10, "10 KiB"),
            (52 << 20, "52 MiB"),
            ((3 << 30) / 2, "1.5 GiB"),
            (u64::MAX, "16 EiB"),
        ] {
            assert_eq!(size(n), s);
        }
        assert_eq!(fill("a %s b %d %s", &["%d", "2"]), "a %d b 2 %s");
        assert_eq!(fill("100%", &["x"]), "100%");
        assert_eq!((cut("абв", 3), cut("абвг", 3)), ("абв".into(), "аб…".into()));
        assert_eq!((cut("😀😀", 4), cut("😀😀😀", 5), cut("😀😀😀", 4)), ("😀😀".into(), "😀😀…".into(), "😀…".into()));
        assert_eq!(escape("<a href=\"x\">&"), "&lt;a href=&quot;x&quot;&gt;&amp;");
    }
}
