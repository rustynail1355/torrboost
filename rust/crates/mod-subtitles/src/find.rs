//! Какие субтитры и озвучки из раздачи относятся к этому видео. Правила — как у TorrServer.

use std::collections::{HashMap, HashSet};
use unicode_properties::{GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory};

#[derive(Debug, PartialEq, serde::Serialize)]
pub struct Track {
    /// Номер файла в раздаче, с единицы.
    pub index: usize,
    pub name: String,
    pub title: String,
    /// `ru`, `en`, `ja` или `und` — неизвестен.
    pub lang: &'static str,
    /// Он же расширение: `srt`, `ass`, `mka`.
    pub format: &'static str,
    /// Только у озвучек: про субтитры TorrServer размера не говорит.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

const VIDEO: &[&str] = &[".mkv", ".mp4", ".avi", ".m4v", ".ts", ".mov", ".webm"];
const AUDIO: &[&str] = &[".mka", ".aac", ".ac3", ".eac3", ".dts", ".flac", ".mp3", ".ogg", ".opus", ".wav", ".m4a", ".thd"];
const SUBS: &[&str] = &[".srt", ".ass", ".ssa", ".vtt"];
/// Из `AUDIO` то, в чём музыку не раздают: это дорожки к видео.
const TRACK: &[&str] = &[".mka", ".ac3", ".eac3", ".dts", ".thd"];
/// Слова в имени папки, которые ничего не говорят: «Subs [Group]» → «Group».
const EMPTY: &[&str] = &["subs", "sub", "subtitles", "subtitle", "субтитры", "субтитр"];
/// То же для озвучек; по ним же видно, что в папке голос, а не музыка из фильма.
const VOICE: &[&str] = &[
    "sound",
    "audio",
    "dub",
    "dubs",
    "dubbing",
    "voice",
    "voices",
    "voiceover",
    "озвучка",
    "озвучки",
    "звук",
    "аудио",
    "дубляж",
    "дорожка",
    "дорожки",
];

pub fn is_video(path: &str) -> bool {
    VIDEO.contains(&lower(ext(path)).as_str())
}

/// Видео и то, по чему видно, какие файлы раздачи — его.
struct Film {
    dir: String,
    /// Строчными.
    name: String,
    /// Номер серии, если он отличает это видео от остальных.
    number: Option<Episode>,
    several: bool,
    audio_dirs: HashSet<String>,
    video_dirs: HashSet<String>,
}

impl Film {
    fn new(video: usize, files: &[(String, u64)]) -> Film {
        let path = &files[video - 1].0;
        let mut videos = vec![];
        let (mut audio_dirs, mut video_dirs) = (HashSet::new(), HashSet::new());
        for (p, _) in files {
            let e = lower(ext(p));
            if VIDEO.contains(&e.as_str()) {
                videos.push(stem(p));
                video_dirs.insert(dir(p));
            } else if AUDIO.contains(&e.as_str()) {
                audio_dirs.insert(dir(p));
            }
        }
        let several = videos.len() > 1;
        let one = |n: &Episode| videos.iter().filter(|v| episode(v).is_some_and(|x| same(*n, x))).count() == 1;
        let number = episode(stem(path)).filter(|n| several && one(n));
        Film { dir: dir(path), name: lower(stem(path)), number, several, audio_dirs, video_dirs }
    }

    /// Файл из соседней папки. Видео одно — все они его, иначе — по имени или номеру серии.
    fn owns(&self, p: &str) -> bool {
        let mine = || self.named(p) || self.number.is_some_and(|n| episode(stem(p)).is_some_and(|x| same(n, x)));
        related(&self.dir, &dir(p)) && (!self.several || mine())
    }

    fn named(&self, p: &str) -> bool {
        begins(&lower(stem(p)), &self.name)
    }
}

/// Что нашлось.
#[derive(Debug, Default, PartialEq)]
pub struct Found {
    pub tracks: Vec<Track>,
    /// Номера файлов этого видео, которые больше предела.
    pub big: Vec<usize>,
}

/// Субтитры для видео с номером `video`. `files` — путь через `/` и размер, номера с единицы.
pub fn subtitles(video: usize, files: &[(String, u64)], max: u64) -> Found {
    let film = Film::new(video, files);
    let (mut out, mut big) = (vec![], vec![]);
    for (i, (p, size)) in files.iter().enumerate() {
        let e = lower(ext(p));
        let Some(format) = SUBS.iter().find(|s| **s == e) else { continue };
        let d = dir(p);
        // Субтитры среди звуковых дорожек, где видео нет, — надписи к той озвучке, а не к фильму.
        if film.audio_dirs.contains(&d) && !film.video_dirs.contains(&d) || !film.owns(p) {
            continue;
        }
        if *size > max {
            big.push(i + 1);
            continue;
        }
        out.push((track(i, p, format, None), label(&d, EMPTY)));
    }
    Found { tracks: sorted(out), big }
}

/// Озвучки отдельными файлами. Правила — как в запросе №926 к TorrServer, написал sirin-media, GPL-3.0.
pub fn voices(video: usize, files: &[(String, u64)]) -> Vec<Track> {
    let film = Film::new(video, files);
    let mut out = vec![];
    for (i, (p, size)) in files.iter().enumerate() {
        let e = lower(ext(p));
        let Some(format) = AUDIO.iter().find(|s| **s == e).filter(|_| film.owns(p)) else { continue };
        let d = dir(p);
        // Имя не от видео: музыку за озвучку не выдаём, «OST/01 Theme.flac» — не звук первой серии. Озвучка лежит рядом
        // с видео или в папке вроде «Sound»; у сериала хватит номера серии, если музыки в таком виде не бывает.
        let below = if film.dir == "." { Some(&*d) } else { d.strip_prefix(&film.dir).filter(|r| r.starts_with('/')) };
        let voice = |d: &str| lower(d).split(|c| !letter(c)).any(|w| VOICE.contains(&w));
        if !film.named(p) && d != film.dir && !below.is_some_and(voice) && !(film.several && TRACK.contains(&&*e)) {
            continue;
        }
        out.push((track(i, p, format, Some(*size)), label(&d, VOICE)));
    }
    sorted(out)
}

fn track(i: usize, p: &str, format: &'static str, size: Option<u64>) -> Track {
    let name = base(p).to_string();
    Track { index: i + 1, title: name.clone(), name, lang: lang(p), format: &format[1..], size }
}

/// По языку, потом по имени. У одинаковых имён впереди пишем папку, иначе дорожки не различить.
fn sorted(mut out: Vec<(Track, String)>) -> Vec<Track> {
    let mut names: HashMap<String, usize> = HashMap::new();
    out.iter().for_each(|(t, _)| *names.entry(t.name.clone()).or_default() += 1);
    for (t, label) in &mut out {
        if names[&t.name] > 1 && !label.is_empty() {
            t.title = format!("{label} - {}", t.name);
        }
    }
    let mut out: Vec<Track> = out.into_iter().map(|(t, _)| t).collect();
    out.sort_by(|a, b| (a.lang, &a.title).cmp(&(b.lang, &b.title)));
    out
}

/// Имя папки без скобок, подчёркиваний и пустых слов вроде «Subs».
fn label(dir: &str, empty: &[&str]) -> String {
    let name = base(dir);
    if name == "." || name == "/" {
        return String::new();
    }
    let name = name.replace(['[', ']', '{', '}', '_'], " ");
    let edge = |c| matches!(c, '.' | ',' | ':' | ';' | '-');
    let kept: Vec<&str> = name.split_whitespace().filter(|w| !empty.contains(&lower(w.trim_matches(edge)).as_str())).collect();
    kept.join(" ").trim_matches(|c| c == ' ' || edge(c)).to_string()
}

/// Одна папка лежит в другой.
fn related(a: &str, b: &str) -> bool {
    let within = |a: &str, b: &str| b.strip_prefix(a).is_some_and(|r| r.starts_with('/'));
    a == "." || b == "." || a == b || within(a, b) || within(b, a)
}

/// Имя начинается с `prefix`, и на его конце кончается слово: «ep01.rus» — с «ep01», но
/// «Show - 10» не с «Show - 1». Обе строки — строчными.
fn begins(name: &str, prefix: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(|c| letter(c) || c.general_category() == GeneralCategory::DecimalNumber);
    name.strip_prefix(prefix).is_some_and(|rest| !word(prefix.chars().next_back()) || !word(rest.chars().next()))
}

/// Сезон, если назван, и серия.
type Episode = (Option<u32>, u32);

fn same(a: Episode, b: Episode) -> bool {
    a.1 == b.1 && (a.0.is_none() || b.0.is_none() || a.0 == b.0)
}

fn episode(name: &str) -> Option<Episode> {
    let b = name.as_bytes();
    let at = |i: usize| b.get(i).copied();
    // Конец цифр, начиная с i, но не больше max штук.
    let digits = |i: usize, max: usize| i + b[i.min(b.len())..].iter().take(max).take_while(|c| c.is_ascii_digit()).count();
    let num = |a: usize, z: usize| b[a..z].iter().fold(0, |n, c| n * 10 + (c - b'0') as u32);

    // S01E02, s1.e2
    for (i, c) in b.iter().enumerate() {
        if !c.eq_ignore_ascii_case(&b's') {
            continue;
        }
        let z = digits(i + 1, 2);
        let e = z + matches!(at(z), Some(b' ' | b'.' | b'_' | b'-')) as usize;
        let end = digits(e + 1, 3);
        if z > i + 1 && at(e).is_some_and(|c| c.eq_ignore_ascii_case(&b'e')) && end > e + 1 {
            return Some((Some(num(i + 1, z)), num(e + 1, end)));
        }
    }
    // 1x02 отдельным словом
    let apart = |c: Option<u8>| c.is_none_or(|c| !c.is_ascii_alphanumeric());
    for (i, c) in b.iter().enumerate() {
        if !c.is_ascii_digit() || i > 0 && !apart(at(i - 1)) {
            continue;
        }
        let x = digits(i, 2);
        let end = digits(x + 1, 3);
        if at(x).is_some_and(|c| c.eq_ignore_ascii_case(&b'x')) && end > x + 1 && apart(at(end)) {
            return Some((Some(num(i, x)), num(x + 1, end)));
        }
    }
    // Последнее отдельное число: «Mob Psycho 100 - 02» → 2. Не считаем кодеки (x.265, H.264) и
    // дроби (5.1). Знак между двумя числами достаётся первому из них.
    let space = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\x0c' | b'\r' | b'.' | b'_' | b'-');
    let (mut found, mut i) = (None, 0);
    while i < b.len() {
        let a = match b[i] {
            c if space(c) || matches!(c, b'[' | b'(') => i + 1,
            c if i == 0 && c.is_ascii_digit() => 0,
            _ => {
                i += 1;
                continue;
            }
        };
        let z = digits(a, 3);
        let ends = at(z).is_none_or(|c| space(c) || matches!(c, b']' | b')'));
        if z == a || !ends {
            i += 1;
            continue;
        }
        let before = |n: usize| a.checked_sub(n).and_then(at);
        let codec = before(1) == Some(b'.') && before(2).is_some_and(|c| c.is_ascii_digit() || matches!(c, b'x' | b'X' | b'h' | b'H'));
        let decimal = at(z) == Some(b'.') && at(z + 1).is_some_and(|c| c.is_ascii_digit());
        if !codec && !decimal {
            found = Some((None, num(a, z)));
        }
        i = z + 1;
    }
    found
}

/// Ближайшая к имени файла пометка языка; нет её, но есть кириллица — русский.
fn lang(path: &str) -> &'static str {
    for part in path.rsplit('/') {
        for w in lower(part).split(|c| !letter(c)) {
            return match w {
                "ru" | "rus" | "russian" | "рус" | "русский" | "русские" => "ru",
                "en" | "eng" | "english" | "англ" | "английский" | "английские" => "en",
                "ja" | "jpn" | "jap" | "japanese" | "японский" | "японские" => "ja",
                _ => continue,
            };
        }
    }
    let cyrillic = |c| matches!(c, '\u{400}'..='\u{484}' | '\u{487}'..='\u{52f}' | '\u{1c80}'..='\u{1c8a}' | '\u{1d2b}' | '\u{1d78}' | '\u{2de0}'..='\u{2dff}' | '\u{a640}'..='\u{a69f}');
    if path.contains(cyrillic) { "ru" } else { "und" }
}

fn letter(c: char) -> bool {
    c.is_ascii_alphabetic() || !c.is_ascii() && c.general_category_group() == GeneralCategoryGroup::Letter
}

/// Буква на букву, как в Go: у «İ» Rust дал бы две.
fn lower(s: &str) -> String {
    s.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

fn base(p: &str) -> &str {
    let t = p.trim_end_matches('/');
    match t.rsplit('/').next() {
        _ if p.is_empty() => ".",
        Some(n) if !n.is_empty() => n,
        _ => "/",
    }
}

/// Расширение вместе с точкой.
fn ext(p: &str) -> &str {
    let name = p.rsplit('/').next().unwrap_or("");
    name.rfind('.').map_or("", |i| &name[i..])
}

fn stem(p: &str) -> &str {
    let n = base(p);
    &n[..n.len() - ext(n).len()]
}

/// Папка файла без лишних `/`, `.` и `..`.
fn dir(p: &str) -> String {
    let d = p.rfind('/').map_or("", |i| &p[..=i]);
    let root = d.starts_with('/');
    let mut out: Vec<&str> = vec![];
    for x in d.split('/') {
        match x {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| *l != "..") => {
                out.pop();
            }
            ".." if root => {}
            x => out.push(x),
        }
    }
    match (root, out.is_empty()) {
        (true, _) => format!("/{}", out.join("/")),
        (false, true) => ".".into(),
        (false, false) => out.join("/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Номера дорожек для видео `v`.
    fn ids(v: usize, files: &[&str]) -> Vec<usize> {
        let files: Vec<_> = files.iter().map(|p| (p.to_string(), 50_000)).collect();
        subtitles(v, &files, 100_000).tracks.iter().map(|t| t.index).collect()
    }

    /// Номера озвучек для видео `v`.
    fn dubs(v: usize, files: &[&str]) -> Vec<usize> {
        let files: Vec<_> = files.iter().map(|p| (p.to_string(), 50_000)).collect();
        voices(v, &files).iter().map(|t| t.index).collect()
    }

    /// Раздача с озвучками в папках по студиям, образец — тест TorrServer-NG.
    #[test]
    fn voices_by_studio() {
        let name = |n: usize| format!("[Beatrice-Raws] Yamada-kun to 7-nin no Majo {n:02} [BDRip 1920x1080 x264 FLAC]");
        let mut files: Vec<String> = (1..=12).map(|n| name(n) + ".mkv").collect();
        files.push("Bonus/[Beatrice-Raws] Yamada-kun to 7-nin no Majo (Creditless ED) [BDRip 1920x1080 x264 FLAC].mkv".into());
        files.push("Bonus/[Beatrice-Raws] Yamada-kun to 7-nin no Majo (Creditless OP) [BDRip 1920x1080 x264 FLAC].mkv".into());
        for d in ["Sound [Shuuma & Gomer]", "Sound [JAM & Nika Lenina]"] {
            files.extend((1..=12).flat_map(|n| [format!("{d}/{}.ass", name(n)), format!("{d}/{}.mka", name(n))]));
        }
        let files: Vec<_> = files.into_iter().map(|p| (p, 7)).collect();
        for v in 1..=12 {
            let got = voices(v, &files);
            let titles = ["JAM & Nika Lenina", "Shuuma & Gomer"].map(|d| format!("{d} - {}.mka", name(v)));
            assert_eq!(got.iter().map(|t| t.title.clone()).collect::<Vec<_>>(), titles);
            assert_eq!(
                got.iter().map(|t| (t.index, t.size, t.format)).collect::<Vec<_>>(),
                [(38 + 2 * v, Some(7), "mka"), (14 + 2 * v, Some(7), "mka")]
            );
        }
        assert!(voices(13, &files).is_empty(), "у ролика без титров озвучки нет");
    }

    #[test]
    fn voices_not_music() {
        let movie = ["M/M.mkv", "M/OST/01 Theme.flac", "M/Audio/Rus/dub.ac3", "M/M.Eng.ac3", "M/Commentary.mka", "M/Music/cover.mp3"];
        assert_eq!(dubs(1, &movie), [4, 3, 5]);
        assert_eq!(dubs(1, &["M.mkv", "Озвучка/х.ac3", "Музыка/х.ac3", "Soundtrack/х.mp3"]), [2]);
        assert_eq!(
            dubs(2, &["S/S01E01.mkv", "S/S01E02.mkv", "S/Audio/S.S01E01.rus.mka", "S/Audio/S.S01E02.rus.mka", "S/Audio/c.mka"]),
            [4]
        );
        assert_eq!(dubs(1, &["A/M.mkv", "Audio/M.ac3"]), Vec::<usize>::new());
        // Номер песни — не номер серии.
        let show = ["S - 01.mkv", "S - 02.mkv", "OST/01 Theme.flac", "AniDUB/01.mka", "Sound/01.flac", "01.mp3"];
        assert_eq!(dubs(1, &show), [5, 4, 6]);
    }

    #[test]
    fn picks_own_subtitles() {
        assert_eq!(ids(1, &["Show/ep01.mkv", "Show/ep01.rus.srt", "Show/ep01.eng.ass", "Show/x.nfo"]), [3, 2]);
        assert_eq!(ids(2, &["S/S - 01.mkv", "S/S - 02.mkv", "S/Subs/S - 01.rus.ass", "S/Subs/S - 02.rus.ass"]), [4]);
        let six = ["S/S - 1.mkv", "S/S - 1.srt", "S/S - 10.mkv", "S/S - 10.srt", "S/S - 11.mkv", "S/S - 11.rus.srt"];
        assert_eq!([1, 3, 5].map(|v| ids(v, &six)), [[2], [4], [6]]);
        assert_eq!(ids(1, &["Alien.mkv", "Aliens.mkv", "Alien.eng.srt", "Aliens.eng.srt"]), [3]);
        // Номер один на всех серий не различает.
        assert_eq!(ids(1, &["Alpha - 10.mkv", "Beta - 10.mkv", "Alpha - 10.rus.srt", "Beta - 10.rus.srt"]), [3]);
        // Надписи к озвучке — не субтитры фильма, но в общей папке субтитры остаются.
        assert_eq!(ids(1, &["S - 01.mkv", "Sound [Dub]/S - 01.mka", "Sound [Dub]/S - 01.ass", "Subs [G]/S - 01.ass"]), [4]);
        assert_eq!(ids(1, &["M/M.mkv", "M/M.rus.ac3", "M/M.rus.srt"]), [3]);
        assert_eq!(ids(1, &["A/M.mkv", "B/M.srt"]), Vec::<usize>::new());
        let files = [("m.mkv", 1), ("m.srt", 11), ("m.ass", 10)].map(|(p, n)| (p.to_string(), n));
        let got = subtitles(1, &files, 10);
        assert_eq!((got.tracks.len(), got.tracks[0].index, got.big), (1, 3, vec![2]));
    }

    #[test]
    fn batch_with_codec_in_name() {
        let name = |n: usize, end: &str| format!("[Moozzi2] Jet Girls - {n:02}{end} (BD 1920x1080 x.265-10Bit Flac)");
        let mut files: Vec<String> = (1..=12).map(|n| name(n, if n == 12 { " END" } else { "" }) + ".mkv").collect();
        files.extend((1..=12).map(|n| format!("Ru Subs/T & E/{}.[T & E].ass", name(n, ""))));
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        for v in 1..=12 {
            assert_eq!(ids(v, &files), [12 + v]);
        }
    }

    #[test]
    fn episodes() {
        for (name, want) in [
            ("[M] Girls - 03 (BD 1920x1080 x.265-10Bit Flac)", Some((None, 3))),
            ("Show - 04 [BDRip 1920x1080 x264 FLAC 2.0]", Some((None, 4))),
            ("Show - 05 (H.264 5.1)", Some((None, 5))),
            ("Mob Psycho 100 - 02", Some((None, 2))),
            ("Show.S01E02.720p", Some((Some(1), 2))),
            ("show s1_e1234", Some((Some(1), 123))),
            ("Show 2x05", Some((Some(2), 5))),
            ("s123e4", None),
            ("12", Some((None, 12))),
            ("1 2", Some((None, 1))),
            ("2024", None),
            ("", None),
            ("s", None),
            ("ы1", None),
        ] {
            assert_eq!(episode(name), want, "{name}");
        }
    }

    #[test]
    fn languages() {
        for (p, want) in [
            ("Show/Russian subs/ep01.srt", "ru"),
            ("Show/ep01.eng.srt", "en"),
            ("Show/ep01.srt", "und"),
            ("Субтитры/ep01.srt", "ru"),
            ("Show/ep01.субтитры.srt", "ru"),
            ("Субтитры/en/ep01.srt", "en"),
            ("Субтитры/Английские/ep01.srt", "en"),
            ("English/Субтитры/ep01.rus.srt", "ru"),
        ] {
            assert_eq!(lang(p), want, "{p}");
        }
    }

    #[test]
    fn titles() {
        let files = ["S 01.mkv", "Subs [D & J]/S 01.ass", "Subs [E & R]/S 01.ass", "Subs [E & R]/S 01.rus.srt"].map(|p| (p.to_string(), 1));
        let got: Vec<_> = subtitles(1, &files, 9).tracks.into_iter().map(|t| (t.index, t.name, t.title)).collect();
        let t = |i, n: &str, t: &str| (i, n.to_string(), t.to_string());
        assert_eq!(got, [t(4, "S 01.rus.srt", "S 01.rus.srt"), t(2, "S 01.ass", "D & J - S 01.ass"), t(3, "S 01.ass", "E & R - S 01.ass")]);
        for (d, want) in
            [("S/Ru Subs", "Ru"), ("S/Subs", ""), ("S/[Fansub] Rus", "Fansub Rus"), ("S/Sub_Rus", "Rus"), ("S/Subs - E", "E"), (".", "")]
        {
            assert_eq!(label(d, EMPTY), want, "{d}");
        }
    }

    #[test]
    fn paths() {
        assert_eq!(["a", "a/b", "/a", "a//b/../c/./d", "../../x/y", "/../x/y"].map(dir), [".", "a", "/", "a/c", "../../x", "/x"]);
        assert_eq!(["", "/", "a/", "a/b.c"].map(base), [".", "/", "a", "b.c"]);
        assert_eq!(["a.b/c", "x.tar.gz", ".mkv"].map(ext), ["", ".gz", ".mkv"]);
    }
}
