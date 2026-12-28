//! Папки, которые видит телевизор: Torrents → категории → раздачи → файлы. Номера папок (ID) и
//! порядок — как у TorrServer.

use crate::xml::escape;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash as _, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ts_contract::{FileInfo, Hash, Phase, Torrent};
use ts_http::{mime, unescape};
use ts_module::{Card, Core};

/// Сколько ждать список файлов раздачи.
const WAIT: Duration = Duration::from_secs(60);
/// Больше строк за раз не отдаём, остальное телевизор спросит сам: вернуть меньше, чем просили, можно.
const ROWS: usize = 10_000;
const KNOWN: [(&str, &str); 5] =
    [("movie", "Movies"), ("tv", "TV Shows"), ("music", "Music"), ("other", "Other"), ("uncategorized", "Uncategorized")];

pub struct Tree {
    pub core: Arc<dyn Core>,
}

/// Одна папка в ответе.
#[derive(Default)]
struct Folder<'a> {
    id: String,
    parent: String,
    title: &'a str,
    children: usize,
    /// Пусто — сегодня.
    time: Option<u64>,
    poster: &'a str,
    /// Спросили о самой папке, а не о том, что в ней.
    alone: bool,
    /// Класс не называем, как и TorrServer.
    no_class: bool,
}

impl Folder<'_> {
    fn xml(&self) -> String {
        let class = if self.no_class { "" } else { "object.container.storageFolder" };
        let (icon, art) = match self.poster {
            "" => (String::new(), String::new()),
            p => (format!("<upnp:icon>{0}</upnp:icon>", escape(p)), format!("<upnp:albumArtURI>{0}</upnp:albumArtURI>", escape(p))),
        };
        format!(
            "<container id=\"{}\" parentID=\"{}\" restricted=\"1\" searchable=\"{}\" childCount=\"{}\"><dc:title>{}</dc:title>\
             <upnp:class>{class}</upnp:class>{icon}<dc:date>{}</dc:date>{art}</container>",
            escape(&self.id),
            escape(&self.parent),
            self.alone as u8,
            self.children,
            escape(self.title),
            date(self.time.unwrap_or_else(now)),
        )
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// `ГГГГ-ММ-ДД` по Гринвичу.
fn date(secs: u64) -> String {
    // Счёт дней от 1 марта 0000 года: високосный день оказывается последним в году.
    let days = secs.min(253_402_300_799) / 86400 + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let m = (5 * day + 2) / 153;
    let (d, m) = (day - (153 * m + 2) / 5 + 1, if m < 10 { m + 3 } else { m - 9 });
    format!("{:04}-{m:02}-{d:02}", era * 400 + year + (m < 3) as u64)
}

/// Номер папки из её места в дереве. Плюс экранируется тоже: телевизор вернёт его пробелом.
fn id(path: &str) -> String {
    let mut out = String::new();
    for b in path.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'$' | b'&' | b'=' | b':' | b'@' => out.push(b as char),
            b => out += &format!("%{b:02X}"),
        }
    }
    out
}

/// Место в дереве из номера папки: всегда начинается с `/`, без `..` и лишних черт.
pub fn place(id: &str) -> Option<String> {
    let p = unescape(id, true);
    let p = if p == "0" { "/" } else { &p };
    let mut parts = vec![];
    for x in p.strip_prefix('/')?.split('/') {
        match x {
            "" | "." => {}
            ".." => drop(parts.pop()),
            x => parts.push(x),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

fn category(c: &str) -> String {
    let c = c.trim().to_lowercase();
    if c.is_empty() { "uncategorized".into() } else { c }
}

fn category_title(c: &str) -> &str {
    KNOWN.iter().find(|(k, _)| *k == c).map_or(c, |(_, t)| t)
}

fn title(t: &Torrent, c: &Card) -> String {
    if c.title.is_empty() { t.name.clone() } else { c.title.clone() }
}

fn last(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or_default()
}

/// Часть списка и сколько в нём всего.
type Page = (Vec<String>, usize);

fn page(list: Vec<String>, from: usize, count: usize) -> Page {
    let all = list.len();
    (list.into_iter().skip(from).take(count).collect(), all)
}

/// Тип файла и его класс в DLNA; `None` — телевизору он не нужен.
fn class(path: &str) -> Option<(&'static str, &'static str)> {
    let kind = mime::of(path);
    let class = kind.split('/').next().filter(|c| ["video", "audio", "image"].contains(c));
    // RealMedia — тоже видео, хотя тип у него другой.
    let class = class.or((kind == "application/vnd.rn-realmedia-vbr").then_some("application"))?;
    Some((kind, class))
}

/// Файл в ответе; `None` — телевизору он не нужен.
fn item(t: &Torrent, i: usize, base: &str) -> Option<String> {
    let f = &t.files[i];
    let (kind, class) = class(&f.path)?;
    let path = f.path.replace('\\', "/");
    // Имя самой раздачи не повторяем, показываем только вложенные папки.
    let name = path.strip_prefix(last(&t.name)).and_then(|p| p.strip_prefix('/')).unwrap_or(&path);
    let size = if f.len > 0 { format!(" size=\"{}\"", f.len) } else { String::new() };
    Some(format!(
        "<item id=\"{0}%2F{1}\" parentID=\"{0}\" restricted=\"1\" searchable=\"0\"><dc:title>{2}</dc:title>\
         <upnp:class>object.item.{class}Item</upnp:class><dc:date>{3}</dc:date>\
         <res protocolInfo=\"http-get:*:{kind}:DLNA.ORG_OP=11;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\"{size}>{4}</res></item>",
        id(&format!("/{}", t.hash)),
        escape(&id(&f.path)),
        escape(name),
        date(now()),
        escape(&format!("{base}play/{}/{}", t.hash, i + 1)),
    ))
}

impl Tree {
    /// Число, которое меняется вместе с папками: по нему телевизор узнаёт, что пора спросить заново.
    pub fn update(&self) -> u32 {
        let mut h = DefaultHasher::new();
        for (t, c) in self.core.shelf() {
            (t.hash.0, title(&t, &c), &c.category, &c.poster, t.phase == Phase::Working).hash(&mut h);
        }
        h.finish() as u32 | 1
    }

    /// Что лежит в папке. `base` — начало адреса на порту сервера, `more` — ждать ли ещё список
    /// файлов. Отдаёт `count` строк с места `from`, 0 — сколько можно, и сколько их всего. Незнакомая папка пуста.
    pub fn children(&self, p: &str, base: &str, from: usize, count: usize, more: &mut dyn FnMut() -> bool) -> Page {
        let count = if count == 0 { ROWS } else { count.min(ROWS) };
        if p == "/" {
            let children = self.core.shelf().len();
            let all = Folder { id: id("/TR"), parent: "0".into(), title: "Torrents", children, ..Folder::default() };
            return page(vec![all.xml()], from, count);
        }
        if p == "/TR" {
            return page(self.categories(), from, count);
        }
        if let Some(c) = p.strip_prefix("/TR/") {
            return page(self.category(&category(c)), from, count);
        }
        match last(p) {
            "LD" => {
                p.strip_suffix("/LD").and_then(|p| last(p).parse().ok()).map_or((vec![], 0), |h| self.files(h, base, from, count, more))
            }
            h => h.parse().map_or((vec![], 0), |h| self.torrent(h, base, from, count, more)),
        }
    }

    fn categories(&self) -> Vec<String> {
        let mut count = BTreeMap::<String, usize>::new();
        self.core.shelf().iter().for_each(|(_, c)| *count.entry(category(&c.category)).or_default() += 1);
        if count.is_empty() {
            return vec![Folder { id: id("/NT"), parent: id("/TR"), title: "No Torrents", ..Folder::default() }.xml()];
        }
        let rank = |c: &str| KNOWN.iter().position(|(k, _)| *k == c).unwrap_or(KNOWN.len());
        let mut list: Vec<_> = count.iter().collect();
        list.sort_by_key(|(c, _)| rank(c)); // остальные остаются по алфавиту
        let show = |(c, n): (&String, &usize)| {
            let (id, parent) = (id(&format!("/TR/{c}")), id("/TR"));
            Folder { id, parent, title: category_title(c), children: *n, ..Folder::default() }.xml()
        };
        list.into_iter().map(show).collect()
    }

    fn category(&self, cat: &str) -> Vec<String> {
        let parent = id(&format!("/TR/{cat}"));
        let mut list: Vec<_> = self.core.shelf().into_iter().filter(|(_, c)| category(&c.category) == cat).collect();
        if list.is_empty() {
            return vec![Folder { id: id("/NT"), parent, title: "Empty", ..Folder::default() }.xml()];
        }
        list.sort_by_cached_key(|(t, c)| title(t, c));
        let show = |(t, c): &(Torrent, Card)| {
            let title = title(t, c).replace('/', "|");
            let (id, parent) = (id(&format!("/{}", t.hash)), parent.clone());
            Folder { id, parent, title: &title, children: 1, time: Some(c.timestamp), poster: &c.poster, ..Folder::default() }.xml()
        };
        list.iter().map(show).collect()
    }

    fn find(&self, hash: Hash) -> Option<(Torrent, Card)> {
        self.core.shelf().into_iter().find(|(t, _)| t.hash == hash)
    }

    /// Файлы раздачи. Закрытую сразу не открываем: телевизор обходит все папки подряд.
    fn torrent(&self, hash: Hash, base: &str, from: usize, count: usize, more: &mut dyn FnMut() -> bool) -> Page {
        match self.find(hash) {
            None => (vec![], 0),
            Some((t, _)) if t.phase == Phase::Working => self.files(hash, base, from, count, more),
            Some(_) => {
                let parent = id(&format!("/{hash}"));
                let load = Folder { id: id(&format!("/{hash}/LD")), parent, title: "Load Torrent", children: 1, ..Folder::default() };
                page(vec![load.xml()], from, count)
            }
        }
    }

    fn files(&self, hash: Hash, base: &str, from: usize, count: usize, more: &mut dyn FnMut() -> bool) -> Page {
        // Чужой хеш не открываем: иначе телевизор добавлял бы раздачи.
        if self.find(hash).is_none() {
            return (vec![], 0);
        }
        let till = Instant::now() + WAIT;
        // По секунде: телевизор мог уйти, а модуль — выключиться.
        while Instant::now() < till && more() {
            if let Some(t) = self.core.open(hash, Duration::from_secs(1)) {
                // Строка намного длиннее имени файла, поэтому готовим только те, что просят.
                let fit: Vec<usize> = (0..t.files.len()).filter(|&i| class(&t.files[i].path).is_some()).collect();
                let list = fit.iter().skip(from).take(count).filter_map(|&i| item(&t, i, base)).collect();
                return (list, fit.len());
            }
            // Отказать качалка может и сразу: без паузы вопросы шли бы без остановки.
            std::thread::sleep(Duration::from_millis(50));
        }
        (vec![], 0)
    }

    /// О самой папке. `None` — такой нет.
    pub fn about(&self, p: &str, base: &str) -> Option<String> {
        fn one(id: String, parent: String, title: &str, children: usize) -> Folder<'_> {
            Folder { id, parent, title, children, alone: true, ..Folder::default() }
        }
        if p == "/" {
            return Some(one("0".into(), "-1".into(), "TorrServer", 1).xml());
        }
        if let Some(c) = p.strip_prefix("/TR/") {
            let c = category(c);
            let n = self.core.shelf().iter().filter(|(_, x)| category(&x.category) == c).count();
            return Some(one(id(p), id("/TR"), category_title(&c), n).xml());
        }
        if last(p) == "TR" {
            return Some(one(id("/TR"), "0".into(), "Torrents", self.core.shelf().len()).xml());
        }
        if let Ok(hash) = last(p).parse::<Hash>() {
            let (t, c) = self.find(hash)?;
            let (title, time) = (title(&t, &c), Some(c.timestamp));
            let f = Folder {
                id: id(&format!("/{hash}")),
                parent: id("/TR"),
                title: &title,
                children: 1,
                time,
                no_class: true,
                ..Folder::default()
            };
            return Some(f.xml());
        }
        // Файл открытой раздачи: перед показом телевизор уточняет, где его взять.
        let first = p[1..].split('/').next().and_then(|h| h.parse().ok()).and_then(|h| self.find(h));
        if let Some((t, _)) = first.filter(|(t, _)| t.phase == Phase::Working) {
            let me = |f: &FileInfo| place(&id(&format!("/{}/{}", t.hash, f.path))).as_deref() == Some(p);
            if let Some(x) = t.files.iter().position(me).and_then(|i| item(&t, i, base)) {
                return Some(x);
            }
        }
        let up = p.rsplit_once('/').map_or("/", |(a, _)| if a.is_empty() { "/" } else { a });
        let title = if last(p) == "LD" { "Load Torrents" } else { last(p) };
        Some(Folder { no_class: true, ..one(id(p), id(up), title, 1) }.xml())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use ts_contract::{Reader, Stats};

    pub struct Fake(pub Vec<(Torrent, Card)>);

    impl Core for Fake {
        fn list(&self) -> Vec<Torrent> {
            self.0.iter().map(|x| x.0.clone()).collect()
        }
        fn shelf(&self) -> Vec<(Torrent, Card)> {
            self.0.clone()
        }
        fn open(&self, hash: Hash, _: Duration) -> Option<Torrent> {
            self.list().into_iter().find(|t| t.hash == hash)
        }
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
            Err(ts_contract::Error::NoTorrent)
        }
    }

    /// Список файлов не приходит никогда, а отказ — сразу. Считает, сколько раз спросили.
    struct Deaf(Fake, AtomicUsize);

    impl Core for Deaf {
        fn list(&self) -> Vec<Torrent> {
            self.0.list()
        }
        fn shelf(&self) -> Vec<(Torrent, Card)> {
            self.0.shelf()
        }
        fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
            self.1.fetch_add(1, Relaxed);
            None
        }
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn reader(&self, h: Hash, i: usize) -> ts_contract::Result<Box<dyn Reader>> {
            self.0.reader(h, i)
        }
    }

    pub fn fake() -> Fake {
        let one = |b: u8, phase, title: &str, category: &str| {
            let file = |p: &str, len| FileInfo { path: p.into(), len };
            let files = vec![file("Имя/01 a.mkv", 5), file("Имя/a.srt", 1), file("Имя/доп/b&.mp3", 7), file("Имя/стр.html", 1)];
            let t = Torrent {
                hash: Hash([b; 20]),
                name: "Имя".into(),
                phase,
                size: 14,
                piece_len: 1,
                files: files.into(),
                trackers: vec![].into(),
                stats: Stats::default(),
            };
            (t, Card { title: title.into(), poster: "http://p/?a&b".into(), category: category.into(), timestamp: 951_782_400 })
        };
        Fake(vec![one(0xaa, Phase::Working, "Я/я", "TV"), one(0xbb, Phase::Closed, "Б <1>", "ani+me"), one(0xcc, Phase::Closed, "", "")])
    }

    fn cut<'a>(s: &'a str, a: &str, b: &str) -> &'a str {
        s.split_once(a).and_then(|(_, r)| r.split_once(b)).map_or("", |(x, _)| x)
    }

    /// Те же случаи, что в проверке форка на Go.
    #[test]
    fn folders() {
        let t = Tree { core: Arc::new(fake()) };
        let (a, b) = ("aa".repeat(20), "bb".repeat(20));
        let show = |id: &str| {
            let list = t.children(&place(id).unwrap(), "http://h/", 0, 0, &mut || true).0;
            let one = |x: &String| format!("{} {} {}", cut(x, "id=\"", "\""), cut(x, "<dc:title>", "<"), cut(x, "\">h", "<"));
            list.iter().map(|x| one(x).trim_end().to_string()).collect::<Vec<_>>().join("; ")
        };
        assert_eq!(show("0"), "%2FTR Torrents");
        assert_eq!(show("%2FTR"), "%2FTR%2Ftv TV Shows; %2FTR%2Funcategorized Uncategorized; %2FTR%2Fani%2Bme ani+me");
        assert_eq!(show("%2FTR%2Ftv"), format!("%2F{a} Я|я"));
        assert_eq!(show("%2FTR%2Fani%2Bme"), format!("%2F{b} Б &lt;1&gt;"));
        assert_eq!(show("%2FTR%2Fmusic"), "%2FNT Empty");
        assert_eq!(show(&format!("%2F{b}")), format!("%2F{b}%2FLD Load Torrent"));
        let files = format!(
            "%2F{a}%2F%D0%98%D0%BC%D1%8F%2F01%20a.mkv 01 a.mkv ttp://h/play/{a}/1; \
             %2F{a}%2F%D0%98%D0%BC%D1%8F%2F%D0%B4%D0%BE%D0%BF%2Fb&amp;.mp3 доп/b&amp;.mp3 ttp://h/play/{a}/3"
        );
        assert_eq!((show(&format!("%2F{a}")), show(&format!("%2F{a}%2FLD"))), (files.clone(), files));
        for no in ["%2Fнет", "%2F..%2Fetc%2Fpasswd", "%2FLD", &format!("%2F{}%2FLD", "dd".repeat(20))] {
            assert_eq!(show(no), "", "{no}");
        }
        assert!(place("нет").is_none() && place("").is_none());
        assert_eq!(place("%2Fa%2F..%2F..%2F.%2F%2Fb").as_deref(), Some("/b"));
        // о самой папке
        let about = |id: &str| t.about(&place(id).unwrap(), "");
        assert!(about(&format!("%2F{}", "dd".repeat(20))).is_none(), "описание несуществующей раздачи");
        assert!(
            about(&format!("%2F{a}")).unwrap().contains("<dc:title>Я/я</dc:title><upnp:class></upnp:class><dc:date>2000-02-29</dc:date>")
        );
        assert!(about("0").unwrap().starts_with("<container id=\"0\" parentID=\"-1\" restricted=\"1\" searchable=\"1\" childCount=\"1\">"));
        // номер обновления меняется вместе с папками
        assert_eq!(t.update(), Tree { core: Arc::new(fake()) }.update());
        let mut less = fake();
        less.0.pop();
        assert_ne!(t.update(), Tree { core: Arc::new(less) }.update());
        // раздача не отвечает, а ждать перестали
        let mut asked = 0;
        let mut twice = || {
            asked += 1;
            asked < 3
        };
        let gone = Tree { core: Arc::new(Deaf(fake(), AtomicUsize::new(0))) };
        assert!(gone.children(&format!("/{b}/LD"), "", 0, 0, &mut twice).0.is_empty() && asked == 3);
        let empty = Tree { core: Arc::new(Fake(vec![])) };
        assert!(empty.children("/TR", "", 0, 0, &mut || true).0[0].contains("No Torrents"));
    }

    /// Раздача на десятки тысяч файлов уходит частями, а номер файла в ссылке — его номер в раздаче.
    #[test]
    fn many_files() {
        let mut big = fake();
        let file = |i: usize| FileInfo { path: format!("{i}.{}", if i.is_multiple_of(2) { "mkv" } else { "srt" }), len: 1 };
        big.0[0].0.files = (0..40_000).map(file).collect();
        let t = Tree { core: Arc::new(big) };
        let dir = format!("/{}", "aa".repeat(20));
        for count in [0, 30_000] {
            let (list, all) = t.children(&dir, "", 0, count, &mut || true);
            assert_eq!((list.len(), all), (ROWS, 20_000), "{count}");
        }
        let (list, all) = t.children(&dir, "", 15_000, 10, &mut || true);
        assert_eq!((list.len(), all), (10, 20_000));
        assert!(list[0].contains("/30001</res>") && list[9].contains("/30019</res>"), "{}", list[0]);
        assert_eq!(t.children(&dir, "", 20_000, 10, &mut || true), (vec![], 20_000));
        assert_eq!(t.children("/TR", "", 1, 1, &mut || true).1, 3);
    }

    /// Качалка отказывает сразу: спрашиваем её с паузой, а не без остановки.
    #[test]
    fn refusal_is_not_hammered() {
        let deaf = Arc::new(Deaf(fake(), AtomicUsize::new(0)));
        let t = Tree { core: deaf.clone() };
        let till = Instant::now() + Duration::from_millis(300);
        t.children(&format!("/{}/LD", "bb".repeat(20)), "", 0, 0, &mut || Instant::now() < till);
        let asked = deaf.1.load(Relaxed);
        assert!((1..=10).contains(&asked), "{asked}");
    }

    #[test]
    fn dates() {
        for (s, want) in [
            (0, "1970-01-01"),
            (951_782_399, "2000-02-28"),
            (951_868_800, "2000-03-01"),
            (1_798_243_200, "2026-12-26"),
            (u64::MAX, "9999-12-31"),
        ] {
            assert_eq!(date(s), want);
        }
    }
}
