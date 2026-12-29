//! Тексты на двух языках и запись чисел, как у TorrServer.

pub use ts_lang::fill;

/// Код языка: `ru`, `en` и любой, для которого есть файл в `lang`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lang(pub &'static str);

pub const RU: Lang = Lang("ru");

impl Lang {
    /// Как его пишут в команде `/lang`.
    pub fn find(name: &str) -> Option<Lang> {
        let name = if name.to_lowercase() == "ру" { "ru" } else { name };
        ts_lang::NAMES.iter().find(|(c, _)| c.eq_ignore_ascii_case(name)).map(|(c, _)| Lang(c))
    }
}

pub fn tr(lang: Lang, key: &'static str) -> &'static str {
    ts_lang::text(ts_lang::BOT, lang.0, key)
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
        assert_eq!((cut("абв", 3), cut("абвг", 3)), ("абв".into(), "аб…".into()));
        assert_eq!((cut("😀😀", 4), cut("😀😀😀", 5), cut("😀😀😀", 4)), ("😀😀".into(), "😀😀…".into(), "😀…".into()));
        assert_eq!(escape("<a href=\"x\">&"), "&lt;a href=&quot;x&quot;&gt;&amp;");
    }
}
