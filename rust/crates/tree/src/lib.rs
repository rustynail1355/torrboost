//! Раздачи как папки: категория → раздача → папки и файлы внутри неё. Общее для модулей `webdav` и
//! `fuse`; имена и время — как у TorrServer.
//!
//! Имена пишут чужие люди, поэтому каждое проходит через [`clean`]: в одном имени не бывает ни `/`,
//! ни `..`, а двух одинаковых имён в одной папке — никогда.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use ts_contract::{FileInfo, Hash, Torrent};
use ts_module::{Card, Core};

/// Строка в настройках модуля: есть она — раздачи без списка файлов не показываем.
pub const ONLY_KNOWN: &str = "ShowFSActiveTorr";
/// Больше байт в имени файла Linux не разрешает. Кириллицей это 127 букв, названия бывают длиннее.
const NAME_MAX: usize = 255;
/// Глубже этого папок не делаем, и всего их в раздаче не больше стольких: файл окажется на уровень
/// выше. Иначе путь из миллиона папок в чужой раздаче занял бы всю память.
const DEPTH: usize = 32;
const DIRS: usize = 20_000;
/// Столько последних разложенных раздач помним: программы спрашивают о каждом файле отдельно.
const LAID: usize = 8;
/// Время корня и категорий, как у TorrServer: своего у них нет.
const ROOT_TIME: u64 = 477_033_600;
const CATEGORY_TIME: u64 = 477_033_666;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Dir,
    /// Номер файла в раздаче, с единицы, и его длина.
    File(usize, u64),
}

/// Папка или файл.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// У корня пусто.
    pub name: String,
    pub kind: Kind,
    /// Секунды Unix.
    pub time: u64,
    /// Чья это папка или файл; у корня и категорий — `None`.
    pub hash: Option<Hash>,
}

/// Почему ответа нет.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Miss {
    /// Такого места в дереве нет.
    Absent,
    /// Список файлов этой раздачи ещё не известен: его надо дождаться и спросить заново.
    Unknown(Hash),
}

/// Откуда берутся деревья.
pub struct Tree {
    pub core: Arc<dyn Core>,
    known: bool,
    windows: bool,
    laid: Arc<Laid>,
}

/// Список файлов раздачи и папки, по которым его разложили.
type Pair = (Arc<[FileInfo]>, Arc<Vec<Dir>>);
type Laid = Mutex<Vec<Pair>>;

fn lock(l: &Laid) -> MutexGuard<'_, Vec<Pair>> {
    l.lock().unwrap_or_else(|e| e.into_inner())
}

impl Tree {
    /// `known` — без раздач, чей список файлов ещё не известен, как просит `ShowFSActiveTorr`. У
    /// TorrServer он не известен и у закрытых, и по умолчанию их не видно; у нас он лежит в базе.
    /// `windows` — имена без знаков, которых не понимает Windows.
    pub fn new(core: Arc<dyn Core>, known: bool, windows: bool) -> Tree {
        Tree { core, known, windows, laid: Arc::default() }
    }

    /// Дерево, как оно есть сейчас.
    pub fn view(&self) -> View {
        let mut list: BTreeMap<String, Vec<(String, Share)>> = BTreeMap::new();
        for (t, c) in self.core.shelf() {
            if !self.known || !t.files.is_empty() {
                list.entry(category(&c.category, self.windows)).or_default().push(Share::new(t, c, self.windows, self.laid.clone()));
            }
        }
        // Раскладки удалённых раздач больше не нужны.
        let shares = || list.values().flatten().map(|(_, s)| s);
        lock(&self.laid).retain(|(f, _)| shares().any(|s| Arc::ptr_eq(f, &s.files)));
        View { categories: list.into_iter().map(|(c, l)| (c, apart(l))).collect() }
    }

    /// Повторяет вопрос, пока не станет известен список файлов раздачи: закрытую для этого открывает.
    /// `more` спрашивают раз в секунду, ждать ли ещё.
    pub fn patiently<T>(&self, more: &mut dyn FnMut() -> bool, ask: &dyn Fn(&View) -> Result<T, Miss>) -> Option<T> {
        loop {
            match ask(&self.view()) {
                Ok(v) => return Some(v),
                Err(Miss::Absent) => return None,
                Err(Miss::Unknown(h)) => {
                    if !more() {
                        return None;
                    }
                    self.core.open(h, Duration::from_secs(1));
                    // Отказать качалка может и сразу: без паузы вопросы шли бы без остановки.
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

/// Дерево в один момент. Файлы раздачи раскладываются по папкам, только когда в неё зашли.
pub struct View {
    categories: BTreeMap<String, BTreeMap<String, Share>>,
}

struct Share {
    hash: Hash,
    time: u64,
    /// Имя самой раздачи: с него начинается путь каждого файла.
    name: String,
    /// Пусто — список ещё не известен.
    files: Arc<[FileInfo]>,
    dirs: OnceLock<Arc<Vec<Dir>>>,
    windows: bool,
    laid: Arc<Laid>,
}

type Dir = BTreeMap<String, Child>;

#[derive(Clone, Copy)]
enum Child {
    Dir(usize),
    File(usize),
}

enum Spot<'a> {
    Root,
    Category(&'a str, &'a BTreeMap<String, Share>),
    /// Папка раздачи: имя и номер в `Share::dirs`; ноль — сама раздача.
    Dir(&'a Share, &'a str, usize),
    File(&'a Share, &'a str, usize),
}

/// Имя, которое годится для файла или папки. Пустая строка — не осталось ничего.
/// `windows` — ещё и такое, с которым файл откроет Windows.
pub fn clean(name: &str, windows: bool) -> String {
    let bad = |c| matches!(c, '/' | '\\') || windows && matches!(c, ':' | '?' | '*' | '"' | '<' | '>' | '|');
    let s: String = name.chars().filter(|c| !c.is_control()).map(|c| if bad(c) { '_' } else { c }).collect();
    let own = if windows && reserved(s.trim()) { "_" } else { "" };
    // Обрезка могла оставить от длинного имени одни точки, поэтому смотрим на то, что вышло.
    match cut(&format!("{own}{}", s.trim()), NAME_MAX) {
        "." | ".." => String::new(),
        // Точку в конце имени Windows отбрасывает и ищет другой файл.
        s if windows && s.ends_with('.') => format!("{}_", &s[..s.len() - 1]),
        s => s.into(),
    }
}

/// Имена устройств в Windows: файл с таким именем не открыть, даже если у него есть расширение.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let port =
        |p| stem.strip_prefix(p).is_some_and(|n| n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c)));
    matches!(&*stem, "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || port("COM") || port("LPT")
}

fn cut(s: &str, max: usize) -> &str {
    s[..s.floor_char_boundary(max)].trim_end()
}

/// Добавляет к имени пометку, а длинное ради неё укорачивает. `ext` — перед расширением.
fn mark(name: &str, mark: &str, ext: bool) -> String {
    let dot = name.rfind('.').filter(|&i| ext && i > 0 && name.len() - i <= 10).unwrap_or(name.len());
    let (stem, ext) = name.split_at(dot);
    format!("{}{mark}{ext}", cut(stem, NAME_MAX - mark.len() - ext.len()))
}

fn category(c: &str, windows: bool) -> String {
    Some(clean(c, windows)).filter(|c| !c.is_empty()).unwrap_or("other".into())
}

impl View {
    fn spot(&self, path: &str) -> Result<Spot<'_>, Miss> {
        let mut parts = path.split('/').filter(|p| !p.is_empty() && *p != ".");
        let Some(c) = parts.next() else { return Ok(Spot::Root) };
        let (c, shares) = self.categories.get_key_value(c).ok_or(Miss::Absent)?;
        let Some(t) = parts.next() else { return Ok(Spot::Category(c, shares)) };
        let (name, share) = shares.get_key_value(t).ok_or(Miss::Absent)?;
        let mut at = Spot::Dir(share, name, 0);
        for p in parts {
            let Spot::Dir(_, _, i) = at else { return Err(Miss::Absent) };
            let (name, child) = share.dirs()?[i].get_key_value(p).ok_or(Miss::Absent)?;
            at = match *child {
                Child::Dir(i) => Spot::Dir(share, name, i),
                Child::File(i) => Spot::File(share, name, i),
            };
        }
        Ok(at)
    }

    /// Что лежит по этому пути. Чужие и выходящие наружу пути (`..`) — `Absent`.
    pub fn find(&self, path: &str) -> Result<Node, Miss> {
        Ok(match self.spot(path)? {
            Spot::Root => Node { name: String::new(), kind: Kind::Dir, time: ROOT_TIME, hash: None },
            Spot::Category(name, _) => category_node(name),
            Spot::Dir(s, name, _) => s.node(name, Child::Dir(0)),
            Spot::File(s, name, i) => s.node(name, Child::File(i)),
        })
    }

    /// Содержимое папки по алфавиту. У файла его нет — `Absent`.
    pub fn list(&self, path: &str) -> Result<Vec<Node>, Miss> {
        Ok(match self.spot(path)? {
            Spot::Root => self.categories.keys().map(|c| category_node(c)).collect(),
            Spot::Category(_, l) => l.iter().map(|(n, s)| s.node(n, Child::Dir(0))).collect(),
            Spot::Dir(s, _, i) => s.dirs()?[i].iter().map(|(n, c)| s.node(n, *c)).collect(),
            Spot::File(..) => return Err(Miss::Absent),
        })
    }
}

fn category_node(name: &str) -> Node {
    Node { name: name.into(), kind: Kind::Dir, time: CATEGORY_TIME, hash: None }
}

/// Раздачи с одинаковыми названиями получают в конец начало своего хеша: иначе открывалась бы
/// только первая из них.
fn apart(list: Vec<(String, Share)>) -> BTreeMap<String, Share> {
    let mut count = HashMap::<String, usize>::new();
    list.iter().for_each(|(n, _)| *count.entry(n.clone()).or_default() += 1);
    let mut out = BTreeMap::new();
    for (mut name, s) in list {
        let hash = s.hash.to_string();
        if count[&name] > 1 {
            name = mark(&name, &format!(" [{}]", &hash[..8]), false);
        }
        // Такое имя уже занято другой раздачей: тогда хеш целиком.
        if out.contains_key(&name) {
            name = mark(&name, &format!(" [{hash}]"), false);
        }
        out.insert(name, s);
    }
    out
}

impl Share {
    fn new(t: Torrent, c: Card, windows: bool, laid: Arc<Laid>) -> (String, Share) {
        let named = [&c.title, &t.name].into_iter().map(|s| clean(s, windows)).find(|s| !s.is_empty());
        let name = named.unwrap_or_else(|| t.hash.to_string());
        (name, Share { hash: t.hash, time: c.timestamp, name: t.name, files: t.files, dirs: OnceLock::new(), windows, laid })
    }

    fn node(&self, name: &str, c: Child) -> Node {
        let kind = match c {
            Child::Dir(_) => Kind::Dir,
            Child::File(i) => Kind::File(i + 1, self.files[i].len),
        };
        Node { name: name.into(), kind, time: self.time, hash: Some(self.hash) }
    }

    fn dirs(&self) -> Result<&Vec<Dir>, Miss> {
        if self.files.is_empty() {
            return Err(Miss::Unknown(self.hash));
        }
        Ok(self.dirs.get_or_init(|| {
            let mut laid = lock(&self.laid);
            if let Some((_, d)) = laid.iter().find(|(f, _)| Arc::ptr_eq(f, &self.files)) {
                return d.clone();
            }
            let d = Arc::new(lay(&self.name, &self.files, self.windows));
            laid.insert(0, (self.files.clone(), d.clone()));
            laid.truncate(LAID);
            d
        }))
    }
}

/// Раскладывает файлы по папкам. Имя раздачи из путей убираем: папка с ним уже есть.
fn lay(name: &str, files: &[FileInfo], windows: bool) -> Vec<Dir> {
    let clean = |p: &str| clean(p, windows);
    let mut dirs = vec![Dir::new()];
    for (i, f) in files.iter().enumerate() {
        let rest = f.path.strip_prefix(name).and_then(|p| p.strip_prefix('/'));
        let path = rest.or_else(|| f.path.split_once('/').map(|(_, p)| p)).unwrap_or(&f.path);
        let last = path.rsplit('/').map(&clean).find(|p| !p.is_empty()).unwrap_or_else(|| format!("{}", i + 1));
        // Путь в чужой раздаче бывает из миллионов папок: по одной, не собирая все.
        let mut parts = path.split('/').map(&clean).filter(|p| !p.is_empty()).peekable();
        let mut at = 0;
        for _ in 0..DEPTH {
            let Some(p) = parts.next().filter(|_| parts.peek().is_some()) else { break };
            let new = dirs.len();
            at = match dirs[at].get(&p).copied() {
                Some(Child::Dir(d)) => d,
                was => {
                    // Имя занял файл: папка получает пометку, одну на все свои файлы.
                    let name = if was.is_some() { mark(&p, " [dir]", false) } else { p };
                    match dirs[at].get(&name).copied() {
                        Some(Child::Dir(d)) => d,
                        Some(Child::File(_)) => at, // занято и оно: файлы останутся на уровень выше
                        None if new > DIRS => at,
                        None => {
                            dirs[at].insert(name, Child::Dir(new));
                            dirs.push(Dir::new());
                            new
                        }
                    }
                }
            };
        }
        // Номер файла в пометке неповторим, но такое имя мог носить и другой файл.
        let mut name = last.clone();
        let mut n = 0;
        while dirs[at].contains_key(&name) {
            name = mark(&last, &if n == 0 { format!(" [{}]", i + 1) } else { format!(" [{}-{n}]", i + 1) }, true);
            n += 1;
        }
        dirs[at].insert(name, Child::File(i));
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_contract::{Phase, Reader, Stats};

    struct Fake(Vec<(Torrent, Card)>);
    impl Core for Fake {
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn list(&self) -> Vec<Torrent> {
            self.0.iter().map(|(t, _)| t.clone()).collect()
        }
        fn shelf(&self) -> Vec<(Torrent, Card)> {
            self.0.clone()
        }
        fn open(&self, _: Hash, _: Duration) -> Option<Torrent> {
            None
        }
        fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn Reader>> {
            Err(ts_contract::Error::NoTorrent)
        }
    }

    fn share(b: u8, title: &str, category: &str, name: &str, files: &[&str]) -> (Torrent, Card) {
        let files: Vec<_> = files.iter().enumerate().map(|(i, p)| FileInfo { path: p.to_string(), len: i as u64 + 10 }).collect();
        let mut hash = [0; 20];
        hash[0] = b;
        let t = Torrent {
            hash: Hash(hash),
            name: name.into(),
            phase: Phase::Closed,
            size: 0,
            piece_len: 0,
            files: files.into(),
            trackers: Arc::new([]),
            stats: Stats::default(),
        };
        (t, Card { title: title.into(), category: category.into(), timestamp: 7, ..Card::default() })
    }

    fn view(l: Vec<(Torrent, Card)>, known: bool) -> View {
        Tree::new(Arc::new(Fake(l)), known, false).view()
    }

    fn names(v: &View, p: &str) -> Vec<String> {
        v.list(p).unwrap().into_iter().map(|n| n.name).collect()
    }

    #[test]
    fn names_are_safe_and_differ() {
        for (was, want) in [("a/b\\c", "a_b_c"), (" .. ", ""), (".", ""), ("a\n\u{7f}b", "ab"), ("…", "…")] {
            assert_eq!(clean(was, false), want);
        }
        assert_eq!(clean(&"ж".repeat(200), false).len(), 254);
        assert_eq!(clean(&format!("..{}x", " ".repeat(300)), false), "");
        let all = vec![
            share(0x11, "Same", "", "x", &[]),
            share(0x22, "Other", "movie", "x", &["x"]),
            share(0x33, "Same", "", "x", &[]),
            share(0x44, "a/b", "..", "x", &[]),
            share(0x55, "a_b", "", "x", &[]),
            share(0x66, "", "", "", &[]),
            share(0x77, &"ж".repeat(200), "", "", &[]),
            share(0x79, &"ж".repeat(200), "", "", &[]),
        ];
        let v = view(all.clone(), false);
        assert_eq!(names(&v, "/"), ["movie", "other"]);
        let l = names(&v, "/other");
        for n in ["Same [11000000]", "Same [33000000]", "a_b [44000000]", "a_b [55000000]", "6600000000000000000000000000000000000000"] {
            assert!(l.iter().any(|x| x == n), "{n}: {l:?}");
        }
        assert!(l.len() == 7 && l.iter().all(|n| n.len() <= NAME_MAX), "{l:?}");
        assert_eq!(names(&view(all, true), "/"), ["movie"]);
    }

    #[test]
    fn folders_inside() {
        let files = ["T/b/2.mkv", "T/b/c/3.srt", "T/a.mkv", "T/../../etc/passwd", "T/b/2.mkv", "T/x", "T/x/y", "T//", "T/b\\d.txt"];
        let v = view(vec![share(1, "Фильм", "movie", "T", &files), share(3, "Один", "movie", "a.mkv", &["a.mkv"])], false);
        assert_eq!(names(&v, "movie/Фильм/"), ["8", "a.mkv", "b", "b_d.txt", "etc", "x", "x [dir]"]);
        assert_eq!(names(&v, "/movie/Фильм/b"), ["2 [5].mkv", "2.mkv", "c"]);
        assert_eq!((names(&v, "movie/Фильм/etc"), names(&v, "movie/Фильм/x [dir]")), (vec!["passwd".into()], vec!["y".into()]));
        let f = v.find("movie/Фильм/b/c/3.srt").unwrap();
        assert_eq!((f.kind, f.time, f.name.as_str()), (Kind::File(2, 11), 7, "3.srt"));
        assert_eq!(names(&v, "movie/Один"), ["a.mkv"]);
        for p in ["нет", "movie/..", "../movie", "movie/Фильм/../Один", "movie/Фильм/a.mkv/b", "movie/Фильм/b/нет"]
        {
            assert_eq!(v.find(p), Err(Miss::Absent), "{p}");
        }
        assert!(v.list("movie/Фильм/a.mkv").is_err());
        assert_eq!(v.find("").unwrap().kind, Kind::Dir);
    }

    /// После замены знаков имена совпадают, но каждый файл остаётся и открывается свой.
    #[test]
    fn names_for_windows() {
        let files = ["T/a:b/1?.mkv", "T/a_b/1_.mkv", "T/a*b/1*.mkv", "T/a|b", "T/x\"<>|.srt"];
        let l = vec![share(1, "Чужой: Завет", "a:b", "T", &files), share(3, "Чужой_ Завет", "a_b", "T", &["T/f"])];
        let v = Tree::new(Arc::new(Fake(l)), false, true).view();
        assert_eq!(names(&v, ""), ["a_b"]);
        let dirs = names(&v, "a_b");
        assert!(dirs.len() == 2 && dirs.iter().all(|n| n.starts_with("Чужой_ Завет [")), "{dirs:?}");
        let film = dirs.iter().map(|d| format!("a_b/{d}")).find(|d| names(&v, d).len() > 1).unwrap();
        assert_eq!(names(&v, &film), ["a_b", "a_b [4]", "x____.srt"]);
        assert_eq!(names(&v, &format!("{film}/a_b")), ["1_ [2].mkv", "1_ [3].mkv", "1_.mkv"]);
        for (n, file) in [("a_b/1_.mkv", 1), ("a_b/1_ [2].mkv", 2), ("a_b/1_ [3].mkv", 3), ("a_b [4]", 4), ("x____.srt", 5)] {
            assert!(matches!(v.find(&format!("{film}/{n}")).unwrap().kind, Kind::File(i, _) if i == file), "{n}");
        }
        assert_eq!(v.find("a:b"), Err(Miss::Absent));

        for (was, want) in [
            ("Сериал...", "Сериал.._"),
            ("Сериал. . ", "Сериал. _"),
            ("..", ""),
            ("con", "_con"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("Com1 .srt", "_Com1 .srt"),
            ("LPT².txt", "_LPT².txt"),
            ("COM10.txt", "COM10.txt"),
            ("Contact.mkv", "Contact.mkv"),
            ("auxx", "auxx"),
        ] {
            assert_eq!(clean(was, true), want);
        }
        assert_eq!((clean("CON", false), clean("a...", false)), ("CON".into(), "a...".into()));
        assert_eq!(clean(&format!("nul.{}", "x".repeat(300)), true).len(), NAME_MAX);
        assert_eq!(clean(&format!("{}...", "x".repeat(253)), true), format!("{}._", "x".repeat(253)));
        // такое имя мог носить и сам файл
        let l = vec![share(1, "NUL", "AUX", "T", &["T/s.../CON.mkv", "T/s.._/_CON.mkv", "T/x"])];
        let v = Tree::new(Arc::new(Fake(l)), false, true).view();
        assert_eq!(
            (names(&v, "_AUX/_NUL"), names(&v, "_AUX/_NUL/s.._")),
            (vec!["s.._".into(), "x".into()], vec!["_CON [2].mkv".into(), "_CON.mkv".into()])
        );
    }

    #[test]
    fn unknown_files() {
        let tree = Tree::new(Arc::new(Fake(vec![share(1, "Ждёт", "", "", &[])])), false, false);
        let v = tree.view();
        // сама папка видна сразу, ждать надо, только когда в неё заходят
        assert_eq!(names(&v, "other"), ["Ждёт"]);
        assert!(v.find("other/Ждёт").is_ok());
        assert!(matches!(v.list("other/Ждёт"), Err(Miss::Unknown(_))) && matches!(v.find("other/Ждёт/a"), Err(Miss::Unknown(_))));
        let mut left = 3;
        let mut more = || {
            left -= 1;
            left > 0
        };
        assert!(tree.patiently(&mut more, &|v| v.list("other/Ждёт")).is_none());
        assert_eq!(left, 0);
    }

    /// Чужая раздача не займёт память тысячами вложенных папок, а разложенная помнится.
    #[test]
    fn bottomless_folders() {
        let deep = format!("T/{}x.mkv", "a/".repeat(100_000));
        let wide: Vec<String> = (0..DIRS + 50).map(|i| format!("T/{i}/f")).collect();
        let l = vec![share(1, "Глубокая", "", "T", &[&deep]), share(3, "Широкая", "", "T", &wide.iter().map(|s| &**s).collect::<Vec<_>>())];
        let tree = Tree::new(Arc::new(Fake(l)), false, false);
        let v = tree.view();
        assert_eq!(names(&v, &format!("other/Глубокая/{}", "a/".repeat(DEPTH))), ["x.mkv"]);
        assert_eq!(v.list("other/Широкая").unwrap().len(), DIRS + 50); // 50 последних файлов лежат без папок
        let again = tree.view();
        again.list("other/Широкая").unwrap();
        let laid = |v: &View| v.categories["other"]["Широкая"].dirs.get().unwrap().clone();
        assert!(Arc::ptr_eq(&laid(&v), &laid(&again)));
    }
}
