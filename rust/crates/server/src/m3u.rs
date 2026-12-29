//! Плейлисты: одной раздачи (`/playlist`, `/stream?m3u`) и общий (`/playlistall/all.m3u`).

use crate::app::App;
use crate::links;
use std::io;
use std::sync::Arc;
use ts_contract::{FileInfo, Hash, Torrent};
use ts_http::{Chunk, Meta, Request, Response, Source, content};

/// Дорожек у одного видео.
const TRACKS: usize = 100;
/// Поиск дорожек сравнивает каждый файл с каждым. Чужая раздача из тысяч файлов заняла бы
/// процессор на часы, поэтому после стольких пройденных байт список идёт без дорожек.
const WORK: usize = if cfg!(test) { 12 << 20 } else { 200 << 20 };
/// Длиннее список не растёт: это больше 50 тысяч файлов. В тестах оба предела в 16 раз меньше: тесты без оптимизации
/// и под QEMU иначе идут минуту.
const LIST_MAX: usize = if cfg!(test) { 1 << 20 } else { 16 << 20 };
/// Файл с путём длиннее в список не попадает: таких систем нет, а одно имя бывает в десятки мегабайт.
const PATH_MAX: usize = 4096;

/// Из них в списке только видео и звук. `mka`, `dts` и подобные сюда не добавлять: каждая дорожка стала бы
/// отдельной строкой списка.
const VIDEO: &[&str] = &[
    "3g2", "3gp", "aaf", "asf", "avchd", "avi", "drc", "dv", "flv", "iso", "m2ts", "m2v", "m4p", "m4v", "mkv", "mng", "mov", "mp2", "mp4",
    "mpe", "mpeg", "mpg", "mpv", "mts", "mxf", "nsv", "ogv", "qt", "rm", "rmvb", "roq", "svi", "ts", "vob", "webm", "wmv", "yuv",
];
const AUDIO: &[&str] = &[
    "aac", "ac3", "aiff", "ape", "au", "dff", "dsf", "flac", "gsm", "it", "m3u", "m4a", "mid", "mod", "mp3", "mpa", "mpga", "oga", "ogg",
    "opus", "pls", "ra", "s3m", "sid", "spx", "wav", "weba", "wma", "wv", "wvc", "xm",
];
/// Списки, а не звук: дорожкой к фильму не бывают.
const LISTS: &[&str] = &["m3u", "pls"];
/// Дорожки и субтитры, которые кладут рядом с фильмом, кроме `AUDIO`. Как у TorrServer 153.
const TRACK: &[&str] = &[
    "dts", "dtshd", "ec3", "eac3", "mka", "mlp", "mp2", "thd", "truehd", "ass", "idx", "mks", "smi", "srt", "ssa", "sub", "sup", "ttml",
    "vtt",
];

/// `/playlist?hash=` и `/playlist/{имя}?hash=`.
pub fn one(app: &App, r: &Request) -> Response {
    let asked = r.param("hash").unwrap_or_default();
    if asked.is_empty() {
        return Response::new(400);
    }
    let Some(hash) = links::hash(&asked) else { return Response::new(404) };
    let Some(mut t) = app.lib.find(hash) else { return Response::new(404) };
    if app.lib.stored(hash) {
        match app.lib.wait_info(hash, crate::stream::INFO_WAIT) {
            Some(known) => t = known,
            None => return Response::new(500),
        }
    }
    torrent(app, r, &t, r.path.strip_prefix("/playlist").unwrap_or(""))
}

/// Плейлист раздачи; `path` — имя, под которым его просят.
pub fn torrent(app: &App, r: &Request, t: &Torrent, path: &str) -> Response {
    let mut name = path.replace('/', "");
    if name.is_empty() {
        name = format!("{}.m3u", t.name);
    } else if ![".m3u", ".m3u8"].iter().any(|e| name.to_lowercase().ends_with(e)) {
        name += ".m3u";
    }
    // `fromlast` — с последнего просмотренного: у TorrServer это отметка с самым большим номером. Озвучка отдельным файлом тоже
    // получает отметку, поэтому сначала ищем среди видео: иначе после первой серии список начинался бы за последней.
    let last = r.param("fromlast").filter(|_| ts_modules::HAS_VIEWED && app.conf.now().module("viewed"));
    let last = last.and_then(|_| {
        let seen: Vec<usize> = app.viewed.get(&t.hash.to_string()).keys().filter_map(|n| usize::try_from(*n).ok()).collect();
        last_film(&t.files, &seen)
    });
    let from = r.param("index").and_then(|i| i.parse().ok()).or(last).unwrap_or(0);
    let mut list = List::new();
    list.files(&t.files, t.hash, &host(app, r), from);
    send(r, &name, &t.hash.to_string(), list.text)
}

/// Последний просмотренный файл: видео, а если отметок у видео нет — любой. `seen` — по возрастанию, номера с единицы.
fn last_film(all: &[FileInfo], seen: &[usize]) -> Option<usize> {
    let film = |n: &&usize| n.checked_sub(1).and_then(|i| all.get(i)).is_some_and(|f| kind(&f.path, &[VIDEO]));
    seen.iter().rev().find(film).or(seen.last()).copied()
}

/// `/playlistall/all.m3u`.
pub fn all(app: &App, r: &Request) -> Response {
    let (category, search) = (r.param("category").unwrap_or_default(), r.param("search").unwrap_or_default().to_lowercase());
    let host = host(app, r);
    let (mut list, mut hashes) = (List::new(), String::new());
    let merge = app.conf.now().old_yes("MergeAllM3U");
    for (t, card) in app.lib.all() {
        let title = if card.title.is_empty() { &t.name } else { &card.title };
        let fits = match category.as_str() {
            "" => true,
            "uncategorized" => card.category.is_empty(),
            c => card.category == c,
        };
        if !fits || !title.to_lowercase().contains(&search) {
            continue;
        }
        if merge {
            list.files(&t.files, t.hash, &host, 0);
        } else if list.text.len() < LIST_MAX {
            list.text += "#EXTINF:0";
            if !card.poster.is_empty() {
                list.text += &format!(" tvg-logo=\"{}\"", line(&card.poster).replace('"', "%22"));
            }
            // `fn=file.m3u`: иначе ForkPlayer не понимает, что это список
            list.text +=
                &format!(" type=\"playlist\",{}\n{host}/stream/{}.m3u?link={}&m3u&fn=file.m3u\n", line(title), escape(title), t.hash);
        }
        hashes += &t.hash.to_string();
    }
    send(r, "all.m3u", &hashes, list.text)
}

/// Чужое название не должно дописать в список свои строки.
fn line(s: &str) -> String {
    s.replace(|c: char| c.is_control(), " ")
}

fn base(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

fn kind(path: &str, lists: &[&[&str]]) -> bool {
    base(path).rsplit_once('.').is_some_and(|(_, e)| lists.iter().any(|l| l.iter().any(|x| x.eq_ignore_ascii_case(e))))
}

fn is_media(path: &str) -> bool {
    kind(path, &[VIDEO, AUDIO])
}

/// Может ли файл быть звуком или субтитрами к фильму.
fn is_track(path: &str) -> bool {
    kind(path, &[AUDIO, TRACK]) && !kind(path, &[LISTS])
}

/// Список и то, сколько ещё на него можно потратить.
struct List {
    text: String,
    work: usize,
}

impl List {
    fn new() -> List {
        List { text: "#EXTM3U\n".into(), work: WORK }
    }

    fn files(&mut self, all: &[FileInfo], hash: Hash, host: &str, from: usize) {
        let link = |i: usize| format!("{host}/stream/{}?link={hash}&index={}&play", escape(base(&all[i].path)), i + 1);
        // Один раз на раздачу: `work` считает только сравнение имён, а не проверку вида.
        let tracks: Vec<usize> = (0..all.len()).filter(|&k| all[k].path.len() <= PATH_MAX && is_track(&all[k].path)).collect();
        let from = if (1..=all.len()).contains(&from) { from - 1 } else { 0 };
        for (i, f) in all.iter().enumerate().skip(from).filter(|(_, f)| f.path.len() <= PATH_MAX && is_media(&f.path)) {
            if self.text.len() > LIST_MAX {
                return;
            }
            self.text += &format!("#EXTINF:0,{}\n", line(base(&f.path)));
            let name = base(&f.path).rsplit_once('.').map_or("", |(n, _)| n);
            let near = if self.work > 0 && !name.is_empty() { &tracks[..] } else { &[] };
            let near = near.iter().copied().filter(|&k| k != i && names(&all[k].path, name, &mut self.work));
            let mut links = String::new();
            for k in near.take(TRACKS) {
                if self.text.len() + links.len() > LIST_MAX {
                    break;
                }
                links += &(link(k) + "#");
            }
            if !links.is_empty() {
                self.text += &format!("#EXTVLCOPT:input-slave={links}\n"); // дорожки и субтитры рядом с видео
            }
            self.text += &link(i);
            self.text.push('\n');
        }
    }
}

/// Есть ли в `path` имя `name` целым словом: «Show S01E1» подходит к «Show S01E1.rus.mka», но не
/// к «Show S01E10.mkv». Каждая проверка тратит `work`; когда он кончился, ответ всегда «нет».
fn names(path: &str, name: &str, work: &mut usize) -> bool {
    let mut rest = path;
    while *work > 0 {
        *work = work.saturating_sub(rest.len() + name.len());
        let Some(i) = rest.find(name) else { return false };
        if !rest[i + name.len()..].starts_with(char::is_alphanumeric) {
            return true;
        }
        rest = &rest[i + rest[i..].chars().next().map_or(1, char::len_utf8)..];
    }
    false
}

/// Кусок адреса, как `url.PathEscape` в Go.
fn escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'+' | b'=' | b':' | b'@' => {
                out.push(b.into())
            }
            _ => out += &format!("%{b:02X}"),
        }
    }
    out
}

/// С чего начинать ссылки для плеера: тот адрес, по которому пришёл запрос. Кроме одного случая: свой
/// сертификат плеер не примет, и если обычный порт отдаёт видео, ссылка ведёт на него.
pub fn host(app: &App, r: &Request) -> String {
    let host = r.header("Host").filter(|h| !h.is_empty());
    if let Some(plain) = ts_module::for_players(&*app.home, r) {
        return plain;
    }
    let scheme = r.scheme();
    match host {
        Some(h) => format!("{scheme}://{h}"),
        None => format!("{scheme}://127.0.0.1:{}", app.own_port),
    }
}

struct Text(Arc<[u8]>, usize);

impl Source for Text {
    fn next(&mut self, _: u64) -> io::Result<Chunk> {
        Ok(Chunk::Memory { data: self.0.clone(), at: self.1, len: self.0.len() - self.1 })
    }
}

fn send(r: &Request, name: &str, hash: &str, list: String) -> Response {
    let resp = Response::new(200)
        .with("Content-Type", "audio/x-mpegurl")
        .with("Connection", "close")
        .with("Content-Disposition", format!("attachment; filename=\"{}\"", name.replace(['"', '\\'], "_")));
    // Список меняется вместе с названиями и файлами, поэтому метка считается и от него.
    let etag = match hash {
        "" => String::new(),
        h => format!("\"{:016x}{:016x}\"", sum(&[h, name]), sum(&[&list, name])),
    };
    let meta = Meta { len: list.len() as u64, etag, modified: crate::zeros::now() };
    let open = |at: u64| Ok::<_, std::convert::Infallible>(Box::new(Text(list.as_bytes().into(), at as usize)) as Box<dyn Source>);
    content(r, resp, &meta, open).unwrap_or_else(|e| match e {})
}

/// FNV-1a: метке нужно только меняться вместе со списком, и от запуска к запуску быть той же.
fn sum(parts: &[&str]) -> u64 {
    parts.iter().flat_map(|p| p.bytes().chain([0])).fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(all: &[FileInfo], h: Hash, host: &str, from: usize) -> String {
        let mut l = List::new();
        l.files(all, h, host, from);
        l.text.strip_prefix("#EXTM3U\n").unwrap().into()
    }

    #[test]
    fn evil() {
        let start = std::time::Instant::now();
        let f = |p: String| FileInfo { path: p, len: 1 };
        let same: Vec<_> = (0..3000).map(|i| f(format!("{i}/a.mkv"))).collect();
        let long: Vec<_> = (0..3000).map(|i| f("a".repeat(2000 + i % 7) + ".mkv")).collect();
        let many: Vec<_> = (0..10_000).map(|i| f(format!("{i}/a.mkv"))).collect();
        // каждый файл — и строка списка, и дорожка: предел держит только `WORK`
        let songs: Vec<_> = (0..6_000).map(|i| f(format!("{i}/{i}.mp3"))).collect();
        let mut l = List::new();
        l.files(&songs, Hash([0; 20]), "http://h", 0);
        assert_eq!(l.work, 0);
        let bare: Vec<_> = (0..40_000).map(|i| f(format!("{i}/.mkv"))).collect();
        assert!(files(&bare, Hash([0; 20]), "http://h", 0).len() > LIST_MAX, "список упирается в предел");
        for all in [same, long, many, bare] {
            assert!(files(&all, Hash([0; 20]), "http://h", 0).len() < 2 * LIST_MAX);
        }
        assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
    }

    #[test]
    fn list() {
        let f = |p: &str| FileInfo { path: p.into(), len: 1 };
        let all = [f("S/E1.mkv"), f("S/E1.rus.srt"), f("S/E10.mkv"), f("S/Я 100%.mp4"), f("S/a\n#EXTINF:0,b.mkv"), f("S/readme.txt")];
        let h = Hash([0xab; 20]);
        let s = files(&all, h, "http://h:1", 0);
        let link = |n: &str, i| format!("http://h:1/stream/{n}?link={h}&index={i}&play");
        let first =
            format!("#EXTINF:0,E1.mkv\n#EXTVLCOPT:input-slave={}#\n{}\n#EXTINF:0,E10.mkv\n", link("E1.rus.srt", 2), link("E1.mkv", 1));
        assert!(s.starts_with(&first), "{s}");
        assert!(s.contains(&format!("#EXTINF:0,Я 100%.mp4\n{}\n", link("%D0%AF%20100%25.mp4", 4))), "{s}");
        assert!(s.contains("#EXTINF:0,a #EXTINF:0,b.mkv\n") && !s.contains("readme"), "{s}");
        assert!(files(&all, h, "", 3).starts_with("#EXTINF:0,E10.mkv\n"));
        assert_eq!(files(&all, h, "", 99), files(&all, h, "", 0));
        assert_eq!(files(&[], h, "", 1), "");
        assert_eq!(files(&[f(&("a".repeat(PATH_MAX) + ".mkv"))], h, "", 1), "");
    }

    #[test]
    fn voices_are_not_the_last_film() {
        let f = |p: &str| FileInfo { path: p.into(), len: 1 };
        let all = [f("S/E1.mkv"), f("S/E2.mkv"), f("Rus/E1.mka"), f("Rus/E2.mka")];
        assert_eq!(last_film(&all, &[1, 3]), Some(1), "первая серия с озвучкой");
        assert_eq!(last_film(&all, &[1, 2, 3, 99]), Some(2));
        assert_eq!((last_film(&all, &[0, 3]), last_film(&all, &[])), (Some(3), None));
        assert_eq!(last_film(&[f("1.mp3"), f("2.mp3")], &[1, 2]), Some(2), "альбом");
    }

    /// Папку часто называют как фильм, и тогда его имя есть в пути каждого файла.
    #[test]
    fn only_tracks_go_next_to_the_film() {
        let names = ["mkv", "nfo", "rus.MKA", "dts", "eng.srt", "sup", "m3u", "sample.mkv"].map(|e| format!("Movie/Movie.{e}"));
        let more = ["Movie/Sample/sample.mkv", "Movie/Subs/English.ass", "Movie/cover.jpg", "Movie/readme"].map(String::from);
        let all: Vec<_> = names.into_iter().chain(more).map(|path| FileInfo { path, len: 1 }).collect();
        let s = files(&all, Hash([0; 20]), "", 0);
        let near: Vec<_> = s.lines().nth(1).unwrap().split('#').filter_map(|l| l.split(['/', '?']).nth(2)).collect();
        assert_eq!(near, ["Movie.rus.MKA", "Movie.dts", "Movie.eng.srt", "Movie.sup", "English.ass"], "{s}");
        // дорожки сами строками списка не становятся
        assert!(!s.contains("EXTINF:0,Movie.dts") && !s.contains("EXTINF:0,Movie.rus.MKA"), "{s}");
    }

    #[test]
    fn whole_word() {
        for (p, n, ok) in
            [("a/E1.mka", "E1", true), ("E10.mkv", "E1", false), ("E10 E1", "E1", true), ("ээ.srt", "э", true), ("x", "y", false)]
        {
            assert_eq!(names(p, n, &mut 1000), ok, "{p} {n}");
        }
    }
}
