//! Слова, ключ сортировки и разбор запроса — точно как в TorrServer (server/rutor).

use unicode_properties::{GeneralCategoryGroup, UnicodeGeneralCategory};

const STOP: &[&str] = &[
    "a",
    "am",
    "an",
    "and",
    "are",
    "as",
    "at",
    "be",
    "by",
    "did",
    "do",
    "is",
    "of",
    "or",
    "s",
    "so",
    "t",
    "и",
    "в",
    "с",
    "со",
    "а",
    "но",
    "к",
    "у",
    "же",
    "бы",
    "по",
    "от",
    "о",
    "из",
    "ну",
    "ли",
    "ни",
    "нибудь",
    "уж",
    "ведь",
    "ж",
    "об",
];

fn lower(c: char) -> char {
    // Go меняет букву на одну букву, Rust может дать несколько: İ → i и точка.
    match c {
        '\0'..='\x7f' => c.to_ascii_lowercase(),
        'а'..='я' | 'ё' => c,
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

fn in_word(c: char) -> bool {
    match c {
        '\0'..='\x7f' => c.is_ascii_alphanumeric(),
        'А'..='я' | 'ё' | 'Ё' => true,
        _ => matches!(c.general_category_group(), GeneralCategoryGroup::Letter | GeneralCategoryGroup::Number),
    }
}

/// Слова строки: без знаков, строчными, ё как е, без предлогов и союзов. Окончания не
/// отбрасываются: в TorrServer эта часть закомментирована.
pub fn words(s: &str, mut each: impl FnMut(&str)) {
    let mut w = String::new();
    for part in s.split(|c| !in_word(c)).filter(|p| !p.is_empty()) {
        w.clear();
        w.extend(part.chars().map(lower).map(|c| if c == 'ё' { 'е' } else { c }));
        if !STOP.contains(&w.as_str()) {
            each(&w);
        }
    }
}

/// Только цифры, латинские и русские буквы, строчными.
pub fn clear(s: &str) -> impl Iterator<Item = char> + '_ {
    s.chars().map(lower).filter(|c| matches!(c, '0'..='9' | 'a'..='z' | 'а'..='я' | 'ё'))
}

/// Расстояние Левенштейна; row — рабочая память, чтобы не выделять её на каждую запись.
pub fn distance(a: &[char], b: &[char], row: &mut Vec<u32>) -> u32 {
    row.clear();
    row.extend(0..=b.len() as u32);
    for (i, x) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i as u32 + 1;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (diag + (x != y) as u32).min(up + 1).min(row[j] + 1);
            diag = up;
        }
    }
    row[b.len()]
}

/// Значение query из адреса. TorrServer раскодирует его дважды, приложения на это рассчитывают.
pub fn query(raw: &str) -> String {
    let value = raw.split('&').filter(|p| !p.contains(';')).find_map(|p| {
        let (k, v) = p.split_once('=').unwrap_or((p, ""));
        (unescape(k.as_bytes())? == b"query").then(|| unescape(v.as_bytes())).flatten()
    });
    let once = value.unwrap_or_default();
    let twice = unescape(&once).unwrap_or(once);
    String::from_utf8_lossy(&twice).into_owned()
}

/// None — в строке испорченный %.
fn unescape(s: &[u8]) -> Option<Vec<u8>> {
    let hex = |i: usize| s.get(i).and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' => {
                out.push((hex(i + 1)? * 16 + hex(i + 2)?) as u8);
                i += 2;
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(s: &str) -> Vec<String> {
        let mut out = vec![];
        words(s, |w| out.push(w.into()));
        out
    }

    #[test]
    fn words_as_in_torrserver() {
        assert_eq!(
            list("Звёздные войны: Эпизод IV / Star Wars (1977) BDRip-AVC"),
            ["звездные", "войны", "эпизод", "iv", "star", "wars", "1977", "bdrip", "avc"]
        );
        assert_eq!(list("И в S.W.A.T. ½ İstanbul"), ["w", "½", "istanbul"]);
        assert_eq!(list(" -- "), Vec::<String>::new());
    }

    #[test]
    fn key_drops_everything_else() {
        assert_eq!(clear("Ёлки-2: Größe, Їжак!").collect::<String>(), "ёлки2greжак");
    }

    #[test]
    fn distances() {
        let d = |a: &str, b: &str| distance(&a.chars().collect::<Vec<_>>(), &b.chars().collect::<Vec<_>>(), &mut vec![]);
        assert_eq!((d("", ""), d("", "abc"), d("abc", ""), d("kitten", "sitting"), d("ёлка", "елки")), (0, 3, 3, 3, 2));
    }

    #[test]
    fn queries() {
        assert_eq!(query("query=%D0%B4%D1%8E%D0%BD%D0%B0+2021"), "дюна 2021");
        assert_eq!(query("a=1&query=100%2525&query=x"), "100%");
        assert_eq!(query("query=%zz&query=ok"), "ok");
        assert_eq!(query("query=100%25"), "100%");
        assert_eq!(query("query=a;b"), "");
        assert_eq!(query("query=%ff"), "\u{fffd}");
        assert_eq!(query(""), "");
    }
}
