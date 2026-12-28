//! Сезон и серия из имени файла и выбор следующей непросмотренной. Правила — как в TorrServer
//! (`server/mcp/episode.go`): что он узнаёт, то узнаём и мы. Вместо регулярных выражений — поиск руками.

use crate::names::{base, mime};
use std::cmp::Ordering;

type Chars<'a> = &'a [char];

/// Больше четырёх цифр не бывает нигде, поэтому и считать дальше незачем: имя файла может быть длинным.
fn digits(s: Chars) -> usize {
    s.iter().take(5).take_while(|c| c.is_ascii_digit()).count()
}

fn skip(s: Chars, any: &str) -> usize {
    s.iter().take_while(|c| any.contains(**c)).count()
}

fn number(s: Chars) -> i64 {
    s.iter().filter_map(|c| c.to_digit(10)).fold(0, |n, d| n * 10 + i64::from(d))
}

fn starts(s: Chars, word: &str) -> Option<usize> {
    let mut n = 0;
    word.chars()
        .all(|c| {
            s.get(n).is_some_and(|x| *x == c) && {
                n += 1;
                true
            }
        })
        .then_some(n)
}

/// Буква или цифра рядом значит, что это часть другого слова.
fn edge(c: Option<&char>) -> bool {
    c.is_none_or(|c| !c.is_ascii_alphanumeric())
}

/// Число до `max` цифр, за которым слово кончается.
fn last_number(s: Chars, max: usize) -> Option<i64> {
    let n = digits(s);
    ((1..=max).contains(&n) && edge(s.get(n))).then(|| number(&s[..n]))
}

/// `S01E05`, `s1.e5`.
fn sxx_exx(s: Chars, i: usize) -> Option<(i64, i64)> {
    let s = s[i..].strip_prefix(&['s'])?;
    let n = digits(s);
    let rest = &s[n..];
    let rest = rest[skip(rest, ".-_ ")..].strip_prefix(&['e'])?;
    (1..=3).contains(&n).then_some(())?;
    Some((number(&s[..n]), last_number(rest, 4)?))
}

/// `1x05`.
fn n_x_nn(s: Chars, i: usize) -> Option<(i64, i64)> {
    let n = digits(&s[i..]);
    let rest = s[i + n..].strip_prefix(&['x'])?;
    (1..=2).contains(&n).then_some(())?;
    Some((number(&s[i..i + n]), last_number(rest, 3)?))
}

/// `Season 2`, `2 сезон`.
fn season(s: Chars) -> Option<i64> {
    const WORDS: [&str; 3] = ["season", "sezon", "сезон"];
    let word = |s: Chars| WORDS.iter().find_map(|w| starts(s, w));
    (0..s.len()).find_map(|i| {
        let s = &s[i..];
        if let Some(n) = word(s) {
            let s = &s[n..];
            let s = &s[skip(s, "- .")..];
            let n = digits(s).min(3);
            return (n > 0).then(|| number(&s[..n]));
        }
        let n = digits(s);
        let rest = &s[n..];
        ((1..=3).contains(&n) && word(&rest[skip(rest, "- .")..]).is_some()).then(|| number(&s[..n]))
    })
}

/// `Episode 05`, `ep5`, `серия 8`.
fn episode_word(s: Chars) -> Option<i64> {
    (0..s.len()).find_map(|i| {
        ["episode", "ep", "серия", "серии"].iter().find_map(|w| {
            let s = &s[i + starts(&s[i..], w)?..];
            let s = &s[skip(s, "- .")..];
            let n = digits(s).min(4);
            (n > 0).then(|| number(&s[..n]))
        })
    })
}

/// Сезон и серия; чего в имени нет, то ноль. `None` — нет ни того, ни другого.
pub fn parse(path: &str) -> Option<(i64, i64)> {
    let s: Vec<char> = path.chars().map(|c| if c == '\\' { '/' } else { c.to_lowercase().next().unwrap_or(c) }).collect();
    let begin = |i: &usize| *i == 0 || edge(s.get(i - 1));
    let found = |f: fn(Chars, usize) -> Option<(i64, i64)>| (0..s.len()).filter(begin).find_map(|i| f(&s, i));
    if let Some(x) = found(sxx_exx).or_else(|| found(n_x_nn)) {
        return Some(x);
    }
    let season = season(&s).unwrap_or(0);
    let mut episode = episode_word(&s).unwrap_or(0);
    if episode == 0 && season > 0 {
        let alone = |i| last_number(s[i..].strip_prefix(&['e'])?, 4);
        episode = (0..s.len()).filter(begin).find_map(alone).unwrap_or(0);
    }
    (season > 0 || episode > 0).then_some((season, episode))
}

/// `S01E05`, `E05`, `S01`; пусто — не серия.
pub fn code(season: i64, episode: i64) -> String {
    match (season > 0, episode > 0) {
        (true, true) => format!("S{season:02}E{episode:02}"),
        (true, false) => format!("S{season:02}"),
        (false, true) => format!("E{episode:02}"),
        _ => String::new(),
    }
}

/// Пробный отрывок или трейлер.
fn sample(path: &str) -> bool {
    let name = base(path).to_lowercase();
    let near = |c: Option<char>, more: &str| c.is_none_or(|c| "._- \t\n\r\x0c".contains(c) || more.contains(c));
    ["sample", "trailer", "preview"].iter().any(|w| {
        name.match_indices(w).any(|(i, w)| near(name[..i].chars().next_back(), "[(") && near(name[i + w.len()..].chars().next(), "])"))
    })
}

pub struct Show<'a> {
    pub title: &'a str,
    pub category: &'a str,
    pub hash: String,
    pub files: Vec<&'a str>,
    /// Номера просмотренных файлов.
    pub viewed: Vec<i64>,
}

impl Show<'_> {
    /// Подходит ли под просьбу. Просьба — уже маленькими буквами.
    fn fits(&self, query: &str, category: &str, hash: &str) -> bool {
        let own = self.category.trim().to_lowercase();
        let kind = match category {
            _ if !hash.is_empty() => hash == self.hash,
            "" | "all" => true,
            "uncategorized" => own.is_empty(),
            // Раздачу без вида берём, если её назвали.
            c => own == c || own.is_empty() && !query.is_empty(),
        };
        let has = |s: &str| s.to_lowercase().contains(query);
        kind && (query.is_empty() || has(self.title) || has(&self.hash) || self.files.iter().any(|f| has(f)))
    }
}

pub struct Video<'a> {
    pub show: &'a Show<'a>,
    /// Номер с единицы.
    pub file: i64,
    pub path: &'a str,
    pub at: Option<(i64, i64)>,
    viewed: bool,
}

impl Video<'_> {
    fn order(&self, o: &Video) -> Ordering {
        // Файлы без номера серии — после всех, по порядку в раздаче.
        let place = |v: &Video| v.at.unwrap_or((1 << 30, v.file));
        (place(self), self.file).cmp(&(place(o), o.file)).then_with(|| self.show.title.to_lowercase().cmp(&o.show.title.to_lowercase()))
    }
}

#[derive(Default)]
pub struct Next<'a> {
    /// Сколько раздач подошло.
    pub shows: usize,
    pub left: usize,
    pub next: Option<Video<'a>>,
    pub last: Option<Video<'a>>,
}

pub fn next<'a>(all: &'a [Show<'a>], query: &str, category: &str, hash: &str) -> Next<'a> {
    let small = |s: &str| s.trim().to_lowercase();
    let (query, category, hash) = (small(query), small(category), small(hash));
    let mut out = Next::default();
    for show in all.iter().filter(|s| s.fits(&query, &category, &hash)) {
        out.shows += 1;
        for (path, file) in show.files.iter().zip(1..).filter(|(p, _)| mime(p) == "video/*" && !sample(p)) {
            let v = Video { show, file, path, at: parse(path), viewed: show.viewed.contains(&file) };
            // Из равных остаётся первый.
            if v.viewed {
                if out.last.as_ref().is_none_or(|l| v.order(l).is_gt()) {
                    out.last = Some(v);
                }
            } else {
                out.left += 1;
                if out.next.as_ref().is_none_or(|n| v.order(n).is_lt()) {
                    out.next = Some(v);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Первые строки — из тестов TorrServer.
    #[test]
    fn episodes() {
        for (path, want) in [
            ("Show.Name.S01E05.1080p.mkv", Some((1, 5))),
            ("show.s1e5.mkv", Some((1, 5))),
            ("Show Name - 1x05.mkv", Some((1, 5))),
            ("Show/Season 1/Episode 05.mkv", Some((1, 5))),
            ("Show/Season 02/Show - Episode 03.mp4", Some((2, 3))),
            ("Show/сезон 1/серия 08.mkv", Some((1, 8))),
            ("Show.S01.E05.mkv", Some((1, 5))),
            ("Movie.Name.2020.1080p.BluRay.mkv", None),
            ("Concert.Live.2160p.webm", None),
            ("Show.Name.s02e10.mkv", Some((2, 10))),
            ("Show\\Season 3\\E12.mkv", Some((3, 12))),
            ("", None),
            ("Movie.1920x1080.mkv", None),
            ("Сериал/2 СЕЗОН/Серия.3.mkv", Some((2, 3))),
            ("2024 season/a.mkv", Some((24, 0))),
            ("a.S01E05E06.mkv", None),
            ("aS01E05.mkv", None),
            ("S1234E1.mkv", None),
            ("Season/1x2x3 1x04.mkv", Some((1, 4))),
            ("ep12345.mkv", Some((0, 1234))),
            ("Season 0/x.mkv", None),
            ("ÀS01E02", Some((1, 2))),
            ("s", None),
            ("1x", None),
        ] {
            assert_eq!(parse(path), want, "{path}");
        }
        assert_eq!([code(1, 5), code(0, 5), code(12, 0), code(0, 0)], ["S01E05", "E05", "S12", ""]);
    }

    #[test]
    fn samples() {
        assert!(sample("a/Show.sample.mkv") && sample("Sample.mkv") && sample("x [TRAILER].mkv") && sample("preview"));
        assert!(!sample("sample/a.mkv") && !sample("Samples.mkv") && !sample("resample.mkv"));
    }

    fn show<'a>(title: &'a str, hash: &str, files: &[&'a str], viewed: &[i64]) -> Show<'a> {
        Show { title, category: "tv", hash: hash.into(), files: files.to_vec(), viewed: viewed.to_vec() }
    }

    #[test]
    fn what_is_next() {
        let all = [
            show("Show Season 2", "b", &["Show.S02E02.mkv", "Show.S02E01.mkv", "Show.S02E01.srt", "Show.S01E09.sample.mkv"], &[]),
            show("Show Season 1", "a", &["Show.S01E01.mkv", "Show.S01E02.mkv", "Show.S01E03.mkv"], &[1, 2]),
        ];
        let at = |v: &Option<Video>| v.as_ref().map(|v| (v.show.hash.clone(), v.file, v.at.unwrap()));
        let n = next(&all, " SHOW ", "tv", "");
        assert_eq!((n.shows, n.left, at(&n.next), at(&n.last)), (2, 3, Some(("a".into(), 3, (1, 3))), Some(("a".into(), 2, (1, 2)))));
        assert_eq!(at(&next(&all, "", "movie", "B").next), Some(("b".into(), 2, (2, 1))), "хеш важнее вида");
        assert_eq!(
            (next(&all, "", "movie", "").shows, next(&all, "s01e03", "all", "").shows, next(&all, "нет", "tv", "").shows),
            (0, 1, 0)
        );
        let all = [Show { category: "", ..show("Show", "c", &["b.mkv", "a.mkv", "E01.S01E01.avi"], &[3]) }];
        assert_eq!((next(&all, "", "tv", "").shows, next(&all, "", "uncategorized", "").shows), (0, 1));
        let n = next(&all, "show", "tv", "");
        assert_eq!((n.next.unwrap().file, n.last.unwrap().file, n.left), (1, 3, 2));
    }
}
