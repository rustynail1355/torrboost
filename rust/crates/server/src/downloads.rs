//! Скачивание раздач в обычные файлы: очередь, проверка места, раздача после загрузки и `/downloads`.
//!
//! Качает и пишет на диск качалка ([`ts_contract::Engine::keep`]), здесь — что, куда и когда. Очередь переживает
//! перезапуск. Сразу качаем столько раздач, сколько задано; та, что долго стоит без данных, отдаёт место следующей, и потом
//! её пробуем снова. Скачанное качалка узнаёт при каждом открытии раздачи, поэтому и плеер
//! читает его прямо с диска, без сети.

use crate::app::{App, Fields, error, json};
use crate::guard::danger;
use crate::library::Library;
use crate::links;
use crate::settings::json_only;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json as js};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ts_conf::Config;
use ts_contract::{Engine, FileInfo, Hash, Keep, KeepFile, Load, Source, Stats};
use ts_http::{Request, Response};
use ts_module::Event;

/// Сколько ждать список файлов у раздачи, которую только что открыли.
const INFO_WAIT: Duration = Duration::from_secs(30);
/// Скачивание встало: через столько пробуем снова сами.
const RETRY: Duration = Duration::from_secs(30);
/// Что скачано, узнать не вышло: через столько смотрим снова.
const LOOK: Duration = Duration::from_secs(5);
/// Как часто записываем, сколько уже отдали.
const SAVE: Duration = Duration::from_secs(60);
/// Столько самых быстрых пиров показываем.
const PEERS: usize = 30;
/// Место кончилось — продолжаем, когда сверх запаса освободилось хотя бы столько: иначе вставали бы раз в секунду.
const SLACK: u64 = 256 << 20;
/// Медленнее, байт в секунду, — закачка почти стоит.
const CRAWL: f64 = 500e3;
/// Фильм забирает канал, и закачке не досталось ничего: столько ждём, прежде чем решить, что данных нет и у пиров.
const PATIENCE: Duration = Duration::from_secs(1800);
/// Служебная папка рядом со скачанным: куски на границе с невыбранными файлами.
const EDGES: &str = ".torrserver";
/// Начало отказа, дальше — путь: странице его отдаём отдельным полем `exists`.
const EXISTS: &str = "такой файл уже есть: ";
/// Так же, поле `lost`: стереть нельзя, можно только забыть.
const LOST: &str = "файлов нет на месте";
/// Так же, поле `stays`: из списка раздача уже убрана.
const STAYS: &str = "убрано из списка";

/// Имя файла без «.part», байты; глубина папок.
const NAME_MAX: usize = 250;
const DEPTH: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    /// Качается или ждёт очереди.
    Queue,
    Paused,
    /// Скачано, отдаём другим.
    Seed,
    Done,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct File {
    id: usize,
    /// Внутри папки скачивания, через `/`.
    path: String,
    len: u64,
    /// `.part` завели мы.
    #[serde(default)]
    begun: bool,
    /// Готовый файл — наш, а не чужой с тем же именем.
    #[serde(default)]
    ours: bool,
}

/// Файл, от которого отказались: стираем, когда качалка перейдёт на новый набор.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Gone {
    file: File,
    /// Стереть и готовый.
    erase: bool,
}

/// Досталось ли раздаче место.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Turn {
    #[default]
    Wait,
    Run,
    /// Долго стояла без данных: проверяем, не появились ли. Место при этом не занимает.
    Probe,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Check {
    #[default]
    No,
    Asked,
    /// Идёт; чей это счёт и сколько проверок закончилось до неё.
    Runs(u64, u32),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    hash: String,
    title: String,
    trackers: Vec<String>,
    /// Папка из настроек в то время, когда скачивание начали.
    folder: PathBuf,
    /// Пусто — описание раздачи ещё не пришло; потом качаем все файлы.
    files: Vec<File>,
    #[serde(default)]
    gone: Vec<Gone>,
    /// Начатые файлы помечены окончанием `.part`: так было в настройках, когда скачивание начали.
    #[serde(default = "marked")]
    part: bool,
    state: State,
    /// Когда добавили, миллисекунды: имена служебных файлов. Порядок очереди — порядок в списке.
    added: u64,
    /// Когда докачали, секунды.
    #[serde(default)]
    done: u64,
    /// Когда начали раздавать, секунды; 0 — ждёт места среди раздающих.
    #[serde(default)]
    since: u64,
    /// Сколько отдали после загрузки.
    #[serde(default)]
    up: u64,
    #[serde(skip)]
    live: Live,
}

fn marked() -> bool {
    true
}

/// То, что после перезапуска узнаём заново.
#[derive(Clone, Debug, Default)]
struct Live {
    /// Сколько байт каждого файла есть; пусто — ещё не знаем.
    have: Vec<(u64, bool)>,
    /// Когда в последний раз читали карту закрытой раздачи.
    looked: Option<Instant>,
    mode: Option<Load>,
    /// Почему стоит и когда попробовать снова.
    why: Option<(&'static str, String)>,
    again: Option<Instant>,
    check: Check,
    left: u64,
    /// Отдано раздачей с её открытия, по прошлому взгляду.
    given: u64,
    turn: Turn,
    /// Нет данных: место отдано следующей, а пробовать снова — в этот срок.
    stuck: Option<Instant>,
    /// Когда в последний раз приходили данные или качать было нельзя.
    moved: Option<Instant>,
    /// Сколько полезного принято с открытия раздачи, по прошлому взгляду.
    useful: u64,
    /// Качать нельзя, пока у просмотра нет запаса.
    yields: bool,
    /// Ещё не начата, а папка на вид без диска: см. [`blind`].
    blind: bool,
    /// Чем мешает просмотр, словом для [`Record::now`], и когда это видели в последний раз.
    film: Option<(&'static str, Instant)>,
    /// С какого времени фильм забирает заметную часть канала.
    taken: Option<Instant>,
    /// Счётчики открытой раздачи.
    stats: Stats,
    /// Сглаженная скорость, для оставшегося времени.
    pace: f64,
}

impl Record {
    fn id(&self) -> Option<Hash> {
        self.hash.parse().ok()
    }

    fn size(&self) -> u64 {
        self.files.iter().map(|f| f.len).sum()
    }

    fn have(&self) -> u64 {
        self.live.have.iter().map(|h| h.0).sum()
    }

    /// Файл цел: носит своё имя, и все его куски на месте. После проверки в готовом файле могут найтись испорченные.
    fn ready(&self, i: usize) -> bool {
        self.live.have.get(i).is_some_and(|h| h.1 && h.0 >= self.files[i].len)
    }

    fn whole(&self) -> bool {
        (0..self.files.len()).all(|i| self.ready(i))
    }

    fn stop(&mut self, code: &'static str, why: String, again: Duration) {
        if self.live.why.as_ref().is_none_or(|w| w.0 != code) {
            crate::log!("скачивание «{}»: {why}", self.title);
        }
        (self.live.why, self.live.again) = (Some((code, why)), Some(Instant::now() + again));
        self.live.moved = None; // пока стояла, данных и не могло быть
    }

    /// Стоит из-за беды, и пробовать снова рано.
    fn rests(&self) -> bool {
        self.live.again.is_some_and(|t| Instant::now() < t)
    }

    fn keep(&self, dir: &Path) -> Keep {
        let file = |f: &File| KeepFile { file: f.id, path: self.folder.join(&f.path) };
        let (files, gone) = (self.files.iter().map(file).collect(), self.gone.iter().map(|g| file(&g.file)).collect());
        Keep { files, gone, part: self.part, root: self.folder.clone(), edges: self.edges(), map: dir.join(format!("{}.map", self.name())) }
    }

    /// Под этим именем лежит начатый файл.
    fn begun(&self, f: &File) -> PathBuf {
        let path = self.folder.join(&f.path);
        if self.part { format!("{}.part", path.display()).into() } else { path }
    }

    /// Мы что-то завели на диске.
    fn made(&self) -> bool {
        self.files.iter().chain(self.gone.iter().map(|g| &g.file)).any(|f| f.begun || f.ours)
    }

    /// Есть начатый и не докачанный файл. Его, в отличие от готового, человек вряд ли унёс.
    fn unfinished(&self) -> bool {
        self.queued() && self.files.iter().chain(self.gone.iter().map(|g| &g.file)).any(|f| f.begun && !f.ours)
    }

    /// Ещё ничего не завела на диске.
    fn fresh(&self) -> bool {
        self.queued() && !self.made()
    }

    /// Наши файлы были, а сейчас нет ни одного: диск не подключён, даже если папка на его месте есть.
    fn lost(&self) -> bool {
        // Сначала начатый: докачанный файл в это время может получать готовое имя.
        let there = |f: &File| self.begun(f).exists() || self.folder.join(&f.path).exists();
        self.made() && !self.files.iter().chain(self.gone.iter().map(|g| &g.file)).any(there)
    }

    /// Стирает файл, только если он наш: файл с таким же именем человек мог положить сам. `known` — известно, готов ли он.
    /// Возвращает тот, что стереть не вышло.
    fn wipe(&self, f: &File, erase: bool, known: bool) -> Option<PathBuf> {
        let mut stays = None;
        let mut rm = |p: &Path| {
            if let Err(e) = std::fs::remove_file(p)
                && e.kind() != ErrorKind::NotFound
                && p.exists()
            {
                crate::log!("ОШИБКА: файл {} не стёрт: {e}", p.display());
                stays = Some(p.to_path_buf());
            }
        };
        let len = |p: &Path| std::fs::metadata(p).ok().map(|m| m.len());
        let (path, begun) = (self.folder.join(&f.path), self.begun(f));
        // Без пометки готовый файл от начатого по имени не отличить: не знаем — оставляем.
        let ours = if self.part { f.begun } else { f.begun && !f.ours && (known || len(&begun) != Some(f.len)) };
        if ours || len(&begun) == Some(0) {
            rm(&begun);
        }
        if erase && f.ours && len(&path) == Some(f.len) {
            rm(&path);
        }
        // Просили стереть, а чей он, не узнать: молчать нельзя.
        if erase && !ours && f.begun && !f.ours && begun.exists() {
            stays = Some(begun);
        }
        // Пустые папки раздачи; саму папку скачивания не трогаем.
        for up in path.ancestors().skip(1).take_while(|p| *p != self.folder) {
            if std::fs::remove_dir(up).is_err() {
                break;
            }
        }
        stays
    }

    /// Докачанную сразу раздаём. Не знаем, цела ли она, — в очередь: окажется целой, `tick` её оттуда уберёт. Наоборот нельзя:
    /// без диска срок раздачи вышел бы, и испорченная стала бы скачанной.
    fn resume(&mut self) {
        if self.state == State::Paused {
            self.state = if self.done > 0 && self.whole() { State::Seed } else { State::Queue }
        }
    }

    /// Ещё не скачана: стоит в очереди или на паузе.
    fn queued(&self) -> bool {
        matches!(self.state, State::Queue | State::Paused)
    }

    /// Идут ли данные. Нет их дольше `wait` — место отдаём следующей и пробуем снова через `retry`. Пока качать мешает
    /// просмотр, срок не идёт.
    fn watch(&mut self, useful: u64, calm: bool, wait: Option<Duration>, retry: Duration, now: Instant) {
        let l = &mut self.live;
        let came = useful > std::mem::replace(&mut l.useful, useful);
        if came || !calm || l.moved.is_none() || wait.is_none() {
            l.moved = Some(now);
            if (came || wait.is_none()) && l.stuck.take().is_some() {
                crate::log!("скачивание «{}»: данные снова идут", self.title);
            }
        } else if let (Some(wait), Some(at)) = (wait, l.moved)
            && now.saturating_duration_since(at) >= wait
        {
            if l.stuck.is_none() {
                crate::log!("скачивание «{}»: нет данных, качаем следующую; попробуем снова через {} с", self.title, retry.as_secs());
            }
            (l.stuck, l.moved, l.turn) = (Some(now + retry), Some(now), Turn::Wait);
        }
    }

    /// Мешает ли закачке просмотр. `film` — сколько забирают фильмы из других раздач, `rest` — все закачки, `seen` —
    /// смотрят эту самую: её скорость и есть просмотр. Пиров нет — фильм ни при чём.
    fn held(&mut self, seen: bool, film: f64, rest: f64, now: Instant) -> Option<&'static str> {
        let l = &mut self.live;
        let down = l.stats.down_speed;
        if seen && down >= CRAWL {
            return None;
        }
        // Фильму досталась хотя бы треть всего. Не сразу: закачка могла только начаться и ещё не разогнаться.
        let takes = l.stats.peers_active > 0 && film >= CRAWL && film * 2.0 >= rest;
        // Из «почти стоит» выходим на скорости вдвое большей, чем входим: у границы подпись скакала бы.
        let crawl = if l.film.is_some_and(|f| f.0 == "yields") { 2.0 * CRAWL } else { CRAWL };
        l.taken = takes.then(|| l.taken.unwrap_or(now));
        let takes = l.taken.is_some_and(|t| now.saturating_duration_since(t) >= Duration::from_secs(5));
        if l.yields || takes && down < crawl && down * 10.0 < film { Some("yields") } else { takes.then_some("slowed") }
    }

    /// Хуже стало — говорим сразу, лучше — когда это продержалось: иначе подпись мигала бы.
    fn feel(&mut self, film: Option<&'static str>, now: Instant) {
        let rank = |w: &str| if w == "yields" { 2 } else { 1 };
        if let Some((was, at)) = self.live.film
            && film.map_or(0, rank) < rank(was)
            && now.saturating_duration_since(at) < Duration::from_secs(if was == "yields" { 5 } else { 10 })
        {
            return;
        }
        // Фильм больше не мешает: срок «нет данных» — с этого времени.
        if self.live.film.is_some() && film.is_none() {
            self.live.moved = Some(now);
        }
        self.live.film = film.map(|w| (w, now));
    }

    /// Что происходит прямо сейчас, одним словом для страницы.
    fn now(&self) -> &'static str {
        let l = &self.live;
        match self.state {
            _ if l.check != Check::No && l.why.is_none() => "checking",
            _ if l.check != Check::No => "blocked",
            State::Paused => "paused",
            State::Done => "done",
            _ if l.why.is_some() => "blocked",
            State::Seed if l.turn == Turn::Wait => "seed_waiting",
            State::Seed => "seeding",
            State::Queue if l.stuck.is_some() => "stalled",
            State::Queue if l.turn == Turn::Wait => "waiting",
            State::Queue if self.files.is_empty() => "info",
            State::Queue => l.film.map_or("loading", |f| f.0),
        }
    }

    fn edges(&self) -> PathBuf {
        self.folder.join(EDGES).join(self.name())
    }

    /// У новой загрузки той же раздачи имя другое: прежняя могла ещё дописывать своё.
    fn name(&self) -> String {
        format!("{}-{}", self.hash, self.added)
    }
}

/// Кому сейчас качать, не больше `active` сразу, по порядку. Место занимают те, у кого идут данные. Мест больше, чем таких, —
/// остальные достаются застрявшим; мест не хватает — застрявших пробуем по одной, сверх предела.
/// Раздачи с бедой места тоже не занимают, и скачанные тоже: в свой срок только проверяют, не прошла ли она.
fn share(l: &[Record], active: usize, now: Instant) -> Vec<Turn> {
    let mut out: Vec<Turn> = l
        .iter()
        .map(|r| if matches!(r.state, State::Queue | State::Seed) && r.live.why.is_some() { Turn::Run } else { Turn::Wait })
        .collect();
    let ready = |i: &usize| l[*i].state == State::Queue && l[*i].live.why.is_none();
    let stuck = |i: &usize| l[*i].live.stuck.is_some();
    let all: Vec<usize> = (0..l.len()).filter(ready).collect();
    let first = all.iter().filter(|i| !stuck(i)).chain(all.iter().filter(|i| stuck(i)));
    first.take(active).for_each(|i| out[*i] = Turn::Run);
    let waits = || all.iter().filter(|i| stuck(i) && out[**i] == Turn::Wait);
    let due = |i: &&usize| l[**i].live.stuck.is_some_and(|t| t <= now);
    let probe =
        waits().find(|i| l[**i].live.turn == Turn::Probe).or_else(|| waits().filter(due).min_by_key(|i| l[**i].live.stuck)).copied();
    if let Some(i) = probe {
        out[i] = Turn::Probe;
    }
    out
}

/// Какие раздачи начинать нельзя: в их папке качали другую и не докачали, а сейчас там нет ни одного нашего файла. На это
/// место ещё не подключили диск, и новые файлы легли бы на системный.
fn blind(l: &[Record]) -> Vec<bool> {
    let near = |r: &Record| l.iter().filter(|o| o.folder == r.folder && o.made()).collect::<Vec<_>>();
    let gone = |v: Vec<&Record>| v.iter().any(|o| o.unfinished()) && v.iter().all(|o| o.lost());
    l.iter().map(|r| r.fresh() && gone(near(r))).collect()
}

/// Заново отмечает такие раздачи. Ту, что на паузе, не трогаем, пока её не продолжат: файлы ей не нужны. `true` — что-то
/// изменилось.
fn mark(l: &mut [Record]) -> bool {
    let mut none = blind(l);
    none.iter_mut().zip(&*l).for_each(|(b, r)| *b |= r.live.blind && r.state == State::Paused && r.fresh());
    l.iter_mut().zip(none).fold(false, |was, (r, b)| std::mem::replace(&mut r.live.blind, b) != b || was)
}

/// Кому раздавать, не больше `seeds` сразу: сначала тем, кто уже начал.
fn givers(l: &[Record], seeds: usize) -> Vec<usize> {
    let mut v: Vec<usize> = (0..l.len()).filter(|i| l[*i].state == State::Seed && l[*i].live.why.is_none()).collect();
    v.sort_by_key(|i| (l[*i].since == 0, *i));
    v.truncate(seeds);
    v
}

/// Число из настроек, где `no` значит «сколько угодно».
fn many(n: f64) -> usize {
    if n == 0.0 { usize::MAX } else { n as usize }
}

/// Меняет место `i` среди нескачанных; `None` — такого слова нет.
fn shift(l: &mut [Record], i: usize, to: &str) -> Option<()> {
    let j = match to {
        "top" => l[..i].iter().position(|r| r.queued()),
        "up" => l[..i].iter().rposition(|r| r.queued()),
        "down" => l[i + 1..].iter().position(|r| r.queued()).map(|n| i + 1 + n),
        _ => return None,
    };
    match j {
        Some(j) if to == "top" => l[j..=i].rotate_right(1),
        Some(j) => l.swap(i, j),
        None => {}
    }
    Some(())
}

/// Пора ли перестать раздавать: отдали в `ratio` раз больше, чем скачали, или прошло `time` секунд; ноль — этого предела
/// нет, а нулевое `ratio` значит «не раздавать».
fn given_enough(up: u64, size: u64, age: u64, ratio: f64, time: f64) -> bool {
    ratio == 0.0 || up as f64 >= ratio * size as f64 || time > 0.0 && age as f64 >= time
}

/// Добавляет `tail` перед расширением и укорачивает имя: к нему ещё допишется «.part», а длиннее 255 байт его не создать.
fn fit(name: &str, tail: &str) -> String {
    let (stem, ext) = name.rsplit_once('.').filter(|(_, e)| e.len() < 16).unwrap_or((name, ""));
    let end = &name[if ext.is_empty() { name.len() } else { stem.len() }..];
    let stem = if ext.is_empty() { name } else { stem };
    format!("{}{tail}{end}", &stem[..stem.floor_char_boundary(NAME_MAX - tail.len() - end.len())])
}

/// Имя файла внутри папки скачивания. Имена приходят от чужих людей: из пути раздачи остаются только простые имена,
/// которые откроет любая система. `taken` — уже занятые, маленькими буквами.
fn place(path: &str, id: usize, taken: &HashSet<String>) -> String {
    let mut parts: Vec<String> = path.split('/').map(|p| ts_tree::clean(&fit(p, ""), true)).filter(|p| !p.is_empty()).collect();
    if parts.len() > DEPTH {
        parts.drain(..parts.len() - DEPTH);
    }
    if parts.first().is_some_and(|p| p.eq_ignore_ascii_case(EDGES)) {
        parts[0] = "_".into();
    }
    if parts.is_empty() {
        parts.push(format!("file {id}"));
    }
    let last = parts.pop().unwrap_or_default();
    let mut name = |tail: &str| {
        parts.push(fit(&last, tail));
        let whole = parts.join("/");
        parts.pop();
        whole
    };
    let free = |p: &str| {
        let p = p.to_lowercase();
        !taken.contains(&p) && !taken.contains(&format!("{p}.part")) && p.strip_suffix(".part").is_none_or(|p| !taken.contains(p))
    };
    let tails = [String::new(), format!(" ({id})")].into_iter().chain((2..).map(|n| format!(" ({id}-{n})")));
    tails.map(|t| name(&t)).find(|p| free(p)).unwrap_or_default()
}

/// Отложенное описание раздачи. Испорченное не берём: его пришлют пиры.
fn description(path: &Path, hash: Hash) -> Option<Vec<u8>> {
    let file = [b"d4:info", &std::fs::read(path).ok()?[..], b"e"].concat();
    ts_engine::torrent_file(&file).ok().filter(|s| s.hash == hash).map(|s| s.info)
}

pub struct Downloads {
    lib: Arc<Library>,
    conf: Arc<Config>,
    dir: PathBuf,
    /// Под этим замком зовут `lib`, а она зовёт нас под своим: оттуда виден только `known`.
    list: Mutex<Vec<Record>>,
    known: Arc<Mutex<HashMap<Hash, Keep>>>,
    /// Прежний список не прочитался из-за диска: своим его не затираем.
    unread: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

fn unix() -> u64 {
    now().as_secs()
}

type Fail = (u16, String);

/// Чем кончилось «Удалить все раздачи».
#[derive(Default)]
struct Cleared {
    closed: Vec<Hash>,
    /// Не удалённые: хеш, название и причина; `lost` — нет диска, их можно только забыть.
    kept: Vec<Value>,
    /// Файлы, которые не стёрлись.
    stays: Vec<String>,
}

impl Downloads {
    pub fn new(lib: Arc<Library>, conf: Arc<Config>, dir: &Path) -> Arc<Downloads> {
        let path = dir.join("list.json");
        let mut unread = false;
        let list: Vec<Record> = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                crate::log!("ОШИБКА: список скачивания не прочитан, прежний файл сохранён как list.json.bad: {e}");
                let _ = std::fs::rename(&path, dir.join("list.json.bad"));
                vec![]
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => vec![],
            Err(e) => {
                crate::log!("ОШИБКА: список скачивания не прочитан, до перезапуска скачивание не работает: {e}");
                unread = true;
                vec![]
            }
        };
        // Сам диск здесь не трогаем: сетевая папка могла бы задержать запуск. Подключён ли он, скажет первый `tick`.
        let mut list = list;
        list.iter_mut().for_each(|r| r.live.blind = r.fresh());
        let known: Arc<Mutex<HashMap<_, _>>> = Arc::default();
        let d = Downloads { lib: lib.clone(), conf, dir: dir.into(), list: Mutex::new(list), known: known.clone(), unread };
        d.learn(&lock(&d.list));
        // Раздачу открыл плеер: то, что скачано, он должен найти на диске сразу.
        let me = Arc::downgrade(&lib);
        let tell = move |h: Hash| {
            let Some(k) = lock(&known).get(&h).cloned() else { return };
            if let Some(Ok(e)) = me.upgrade().as_ref().map(|l| l.engine()) {
                let _ = e.keep(h, &k); // описания ещё нет — повторит `tick`
            }
        };
        let _ = lib.opened.set(Box::new(tell));
        let known = d.known.clone();
        let info = move |h: Hash| description(&lock(&known).get(&h)?.map.with_extension("info"), h);
        let _ = lib.kept.set(Box::new(info));
        Arc::new(d)
    }

    pub fn start(self: &Arc<Downloads>) -> std::io::Result<()> {
        let me = Arc::downgrade(self);
        let work = move || {
            let mut saved = (Instant::now(), false);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let Some(d) = me.upgrade() else { return };
                d.tick(&mut saved);
            }
        };
        std::thread::Builder::new().name("downloads".into()).stack_size(256 << 10).spawn(work).map(drop)
    }

    /// Только для чтения — новых файлов не заводим, а начатые и готовые играют.
    fn may(&self, r: &Record) -> bool {
        !self.conf.now().yes("server.read_only") || r.files.iter().all(|f| f.begun)
    }

    fn learn(&self, l: &[Record]) {
        *lock(&self.known) = l
            .iter()
            .filter(|r| !r.files.is_empty() && !r.live.blind)
            .filter_map(|r| Some((r.id().filter(|_| self.may(r))?, r.keep(&self.dir))))
            .collect();
    }

    fn save(&self, l: &[Record]) -> std::io::Result<()> {
        if self.unread {
            return Err(std::io::Error::other("прежний список не прочитан, перезапустите сервер"));
        }
        ts_sys::create_dir(&self.dir)?;
        ts_sys::save(&self.dir.join("list.json"), &serde_json::to_vec_pretty(l)?)
    }

    /// Папка из настроек; без неё скачивание выключено.
    fn folder(&self) -> Option<PathBuf> {
        let now = self.conf.now();
        Some(now.text("download.path")).filter(|p| !p.is_empty()).map(PathBuf::from)
    }

    /// Почему скачивание выключено: папку не вписали или вписали с ошибкой.
    fn no_folder(&self) -> String {
        let wrong = self.conf.problems().into_iter().find(|p| p.contains("[download] path"));
        wrong.unwrap_or_else(|| "папка для скачивания не задана: строка path в разделе [download] настроек".into())
    }

    /// Раз в секунду: что качать и что раздавать. `saved` — когда список записан и не сорвалась ли та запись.
    fn tick(&self, saved: &mut (Instant, bool)) {
        let mut l = lock(&self.list);
        if l.is_empty() {
            return;
        }
        let Ok(engine) = self.lib.engine().cloned() else { return };
        let conf = self.conf.now();
        let on = self.folder().is_some() && !conf.yes("server.read_only");
        let files = |r: &Record| (r.files.iter().map(|f| f.begun as usize + f.ours as usize).sum::<usize>(), r.gone.len(), r.since);
        let was: Vec<_> = l.iter().map(|r| ((r.state, files(r)), r.up)).collect();
        if on {
            self.describe(&mut l, &*engine);
        }
        if on && mark(&mut l) {
            self.learn(&l);
        }
        let now = Instant::now();
        let turns = share(&l, many(conf.num("download.active")), now);
        let seeds = givers(&l, many(conf.num("download.seeds")));
        let speed = |h: Hash| engine.get(h).map_or(0.0, |t| t.stats.down_speed);
        let films: Vec<_> = self.lib.watched().into_iter().map(|h| (h, speed(h))).collect();
        let seen = |r: &Record| films.iter().any(|f| Some(f.0) == r.id());
        let max = conf.num("download.max");
        let rest: f64 = l.iter().filter(|r| r.live.mode == Some(Load::Download) && !seen(r)).map(|r| r.live.stats.down_speed).sum();
        // Закачки упёрлись в свой предел, а не в фильм.
        let full = max > 0.0 && rest >= max * 0.8;
        for (i, r) in l.iter_mut().enumerate() {
            let turn = match turns[i] {
                _ if !on => Turn::Wait,
                Turn::Wait if seeds.contains(&i) => Turn::Run,
                t => t,
            };
            if turn != std::mem::replace(&mut r.live.turn, turn) {
                r.live.moved = Some(now);
            }
            if seeds.contains(&i) && turn != Turn::Wait && r.since == 0 {
                r.since = unix();
            }
            r.live.yields = false;
            self.step(r, &*engine, on, &conf);
            let l = &mut r.live;
            // Не качали — срок «нет данных» начнётся заново.
            if l.mode != Some(Load::Download) && !r.files.is_empty() {
                l.moved = None;
            }
            l.stats = r.hash.parse().ok().and_then(|h| engine.get(h)).map(|t| t.stats).unwrap_or_default();
            let loads = l.mode == Some(Load::Download);
            let film = films.iter().filter(|f| Some(f.0) != r.id() && !full).map(|f| f.1).sum();
            let film = r.held(seen(r), film, rest, now).filter(|_| loads);
            r.feel(film, now);
            let l = &mut r.live;
            l.pace = match l.film {
                _ if !loads => 0.0,
                // Просмотр кончится — срок считаем с нынешней скорости, а не с той, что была при нём.
                Some(_) => l.stats.down_speed,
                None => l.pace * 0.9 + l.stats.down_speed * 0.1,
            };
        }
        let states = was.iter().map(|w| w.0).ne(l.iter().map(|r| (r.state, files(r))));
        if conf.yes("server.read_only") {
            return;
        }
        if states || saved.0.elapsed() >= SAVE && (saved.1 || was.iter().map(|w| w.1).ne(l.iter().map(|r| r.up))) {
            let done = self.save(&l);
            *saved = (Instant::now(), done.is_err());
            if let Err(e) = done {
                crate::log!("ОШИБКА: список скачивания не записан: {e}");
            }
        }
    }

    /// Описание пришло: теперь известно, какие файлы качать и хватит ли места.
    fn describe(&self, l: &mut Vec<Record>, engine: &dyn Engine) {
        for i in 0..l.len() {
            if !l[i].files.is_empty() || l[i].rests() {
                continue;
            }
            let Some(info) = l[i].id().and_then(|h| engine.info(h)) else { continue };
            let mut r = l[i].clone();
            if r.title == r.hash
                && let Some(t) = r.id().and_then(|h| engine.get(h)).filter(|t| !t.name.is_empty())
            {
                r.title = t.name;
            }
            let done = ts_engine::files(&info).ok_or((500, "описание раздачи не разобрать".to_string())).and_then(|files| {
                self.choose(l, &mut r, &files, &[])?;
                self.note(&r, &info)?;
                // Сначала список, потом файлы: иначе после сбоя питания свои же файлы сочли бы чужими.
                self.put(l, Some(i), r, false)
            });
            match done {
                Ok(()) => {}
                Err((code, why)) => l[i].stop(if code == 507 { "no_space" } else { "error" }, why, RETRY),
            }
        }
    }

    fn step(&self, r: &mut Record, engine: &dyn Engine, on: bool, conf: &ts_conf::Values) {
        let Some(h) = r.id() else { return };
        let enough = |r: &Record| {
            let age = if r.since == 0 { 0 } else { unix().saturating_sub(r.since) };
            let (ratio, time) = (conf.num("download.seed_ratio"), conf.num("download.seed_time"));
            !conf.yes("peers.upload") || given_enough(r.up, r.size(), age, ratio, time)
        };
        // Файлы унесли в другое место: срок раздачи всё равно идёт.
        if r.state == State::Seed && r.live.why.is_some() && enough(r) {
            (r.state, r.live.why, r.live.again) = (State::Done, None, None);
            return self.set(r, engine, h, Load::Off);
        }
        // Беда только что прошла — место раздача получит на следующем взгляде.
        let runs = r.live.turn != Turn::Wait && r.live.why.is_none();
        let active = r.live.turn != Turn::Wait || on && !r.files.is_empty() && (r.live.check != Check::No || !r.gone.is_empty());
        if active {
            if r.rests() {
                return;
            }
            if !r.folder.is_dir() {
                return r.stop("no_folder", format!("папки {} нет, диск не подключён?", r.folder.display()), RETRY);
            }
            if r.live.blind {
                return r.stop("no_folder", format!("в папке {} нет начатых файлов, диск не подключён?", r.folder.display()), RETRY);
            }
            let free = ts_sys::free(&r.folder);
            let need = conf.num("download.free") as u64;
            // Стояли из-за места — ждём, пока его станет чуть больше, чем нужно.
            let need = if r.live.why.as_ref().is_some_and(|w| w.0 == "no_space") { need + SLACK } else { need };
            let tight = r.state == State::Queue && r.gone.is_empty() && free.is_some_and(|f| f < need);
            if tight && r.live.have.is_empty() && !r.files.is_empty() {
                self.look(r, None);
            }
            if tight && !r.whole() {
                self.set(r, engine, h, Load::Off);
                return r.stop("no_space", "на диске кончается место".into(), Duration::from_secs(5));
            }
            let source = || {
                let known = || description(&self.dir.join(format!("{}.info", r.name())), h);
                let info = if r.files.is_empty() { vec![] } else { known()? };
                Some(Source { hash: h, name: r.title.clone(), trackers: r.trackers.clone(), peers: vec![], info })
            };
            if let Err(e) = self.lib.hold(h, &r.title, source) {
                return r.stop("error", format!("раздача не открылась: {e}"), RETRY);
            }
        } else if engine.get(h).is_none() {
            r.live.mode = None;
            if !r.files.is_empty() && r.live.have.is_empty() && r.live.looked.is_none_or(|t| t.elapsed() >= LOOK) {
                r.live.looked = Some(Instant::now());
                self.look(r, None);
                let l = &r.live;
                // Файл той же длины и на месте, а в карте кусков не хватает: проверка нашла порчу, но докачать не успели.
                let whole = |f: &File| std::fs::metadata(r.folder.join(&f.path)).is_ok_and(|m| m.len() == f.len);
                let spoiled = r.files.iter().zip(&l.have).any(|(f, h)| f.ours && h.0 < f.len && whole(f));
                match r.state {
                    State::Queue if r.done > 0 && r.whole() => r.state = State::Seed,
                    State::Seed | State::Done if spoiled => r.state = State::Queue,
                    _ => {}
                }
            }
            return;
        }
        let limit = |key: &str| Some(conf.num(key)).filter(|n| *n > 0.0).map(Duration::from_secs_f64);
        let (wait, retry) = (limit("download.stalled"), limit("download.retry").unwrap_or(RETRY));
        if r.files.is_empty() {
            r.live.mode = None;
            if r.live.why.is_some() && engine.info(h).is_none() {
                (r.live.why, r.live.again) = (None, None);
            }
            if runs {
                r.watch(0, true, wait, retry, Instant::now());
            }
            return;
        }
        let kept = engine.kept(h);
        // Лишний файл мог докачаться, пока набор ещё прежний: тогда он готовый.
        for g in &mut r.gone {
            let k = kept.as_ref().filter(|k| k.ready);
            g.file.ours |= k.is_some_and(|k| k.ids.iter().zip(&k.files).any(|(i, f)| *i == g.file.id && f.1));
        }
        let Some(k) = kept.filter(|k| k.ids.iter().eq(r.files.iter().map(|f| &f.id))) else {
            r.live.mode = None;
            if r.folder.is_dir()
                && !r.live.blind
                && self.may(r)
                && let Err(e) = engine.keep(h, &r.keep(&self.dir))
                && active
            {
                r.stop("error", e.to_string(), RETRY);
            }
            return;
        };
        r.live.left = k.checking;
        if let Some(t) = &k.trouble {
            if !active {
                return;
            }
            // Проверка оборвалась: беда пройдёт — начнём её снова.
            if r.live.check != Check::No {
                r.live.check = Check::Asked;
            }
            if r.live.why.is_none() || r.live.again.is_none() {
                let code = match t {
                    ts_contract::KeepTrouble::Full => "no_space",
                    ts_contract::KeepTrouble::Missing(_) => "missing",
                    ts_contract::KeepTrouble::Io(_) => "error",
                };
                return r.stop(code, t.to_string(), RETRY);
            }
            // Срок вышел: пробуем ещё раз. Не помогло — скажет следующий взгляд, а до тех пор беда не прошла.
            r.live.again = None;
            let _ = engine.keep(h, &r.keep(&self.dir));
            return;
        }
        if !k.ready {
            return;
        }
        for (f, (_, named)) in r.files.iter_mut().zip(&k.files) {
            (f.begun, f.ours) = (true, *named || f.ours && !r.part);
        }
        r.live.have = k.files;
        // Качалка перешла на новый набор и то, что ей нужно, из лишних файлов забрала.
        for g in if on { std::mem::take(&mut r.gone) } else { vec![] } {
            r.wipe(&g.file, g.erase, true);
        }
        if active {
            (r.live.why, r.live.again) = (None, None);
        }
        match r.live.check {
            Check::Asked => {
                r.live.check = Check::Runs(k.turn, k.checked);
                let _ = engine.recheck(h);
            }
            // Файлы добавили или раздачу открыли заново: та проверка оборвалась.
            Check::Runs(turn, _) if k.turn != turn => r.live.check = Check::Asked,
            Check::Runs(_, n) if k.checked > n => r.live.check = Check::No,
            _ => {}
        }
        match r.state {
            State::Queue if r.whole() => {
                if r.done == 0 {
                    (r.done, r.since, r.up) = (unix(), 0, 0);
                    crate::log!("скачано «{}»", r.title);
                }
                (r.state, r.live.turn) = (State::Seed, Turn::Wait);
                r.live.given = engine.get(h).map_or(0, |t| t.stats.written_data);
            }
            State::Seed | State::Done if !r.whole() && r.live.check == Check::No => r.state = State::Queue,
            _ => {}
        }
        if r.state == State::Seed {
            let given = engine.get(h).map_or(0, |t| t.stats.written_data);
            r.up += if given >= r.live.given { given - r.live.given } else { given };
            r.live.given = given;
            if enough(r) {
                r.state = State::Done;
            }
        }
        let how = match r.state {
            State::Queue if runs => Load::Download,
            State::Seed if runs => Load::Seed,
            _ => Load::Off,
        };
        r.live.yields = how == Load::Download && !k.calm;
        if how == Load::Download {
            let useful = engine.get(h).map_or(0, |t| t.stats.read_useful);
            let wait = if r.live.film.is_some() && r.live.stuck.is_none() { wait.map(|w| w.max(PATIENCE)) } else { wait };
            r.watch(useful, k.calm && r.live.check == Check::No, wait, retry, Instant::now());
        }
        self.set(r, engine, h, how);
    }

    /// Узнаёт, что скачано на самом деле: у открытой раздачи спрашивает качалку, у закрытой читает карту. Диск не подключён —
    /// оставляет «не знаем»: на ноль понадеялась бы страница и стёрла бы начатое без вопроса.
    fn look(&self, r: &mut Record, engine: Option<&dyn Engine>) {
        let Some(h) = r.id() else { return };
        let open = engine.and_then(|e| e.kept(h)).filter(|k| k.ready && k.ids.iter().eq(r.files.iter().map(|f| &f.id)));
        let have = match open {
            Some(k) => k.files,
            None => {
                if !r.folder.is_dir() {
                    return;
                }
                let at = |ext| self.dir.join(format!("{}.{ext}", r.name()));
                // Ещё не начинали: ноль известен и так, описание незачем разбирать раз за разом.
                if r.files.iter().all(|f| !f.begun) && !at("map").exists() {
                    r.live.have = vec![(0, false); r.files.len()];
                    return;
                }
                let Some(disk) = description(&at("info"), h).and_then(|i| ts_engine::on_disk(&at("map"), &i)) else { return };
                for f in &mut r.files {
                    f.begun |= disk.iter().any(|d| d.0 == f.id); // в карте только наши файлы
                }
                if r.queued() && r.lost() {
                    return;
                }
                let len = |p: PathBuf| std::fs::metadata(p).map(|m| m.len()).ok();
                let one = |f: &File| {
                    let Some((_, n)) = disk.iter().find(|d| d.0 == f.id) else { return (0, false) };
                    let ready = *n == f.len && len(r.folder.join(&f.path)) == Some(f.len);
                    (if ready || len(r.begun(f)).is_some() { *n } else { 0 }, ready)
                };
                r.files.iter().map(one).collect()
            }
        };
        for (f, (_, ready)) in r.files.iter_mut().zip(&have) {
            f.ours |= *ready;
        }
        r.live.have = have;
    }

    fn set(&self, r: &mut Record, engine: &dyn Engine, h: Hash, how: Load) {
        // Каждый раз: раздачу могли закрыть и открыть между двумя взглядами.
        r.live.mode = engine.load(h, how).is_ok().then_some(how);
    }

    /// Папка, если туда можно писать. Сами не создаём: если диск не подключён, скачали бы на системный.
    fn open_folder(&self) -> Result<PathBuf, Fail> {
        let folder = self.folder().ok_or_else(|| (409, self.no_folder()))?;
        if folder.is_dir() { Ok(folder) } else { Err((409, format!("папки {} нет", folder.display()))) }
    }

    fn record(&self, h: Hash, name: &str, folder: PathBuf) -> Record {
        Record {
            hash: h.to_string(),
            title: [self.lib.title(h), name.into(), h.to_string()].into_iter().find(|t| !t.is_empty()).unwrap_or_default(),
            trackers: self.lib.trackers(h),
            folder,
            files: vec![],
            gone: vec![],
            part: self.conf.now().yes("download.part"),
            state: State::Queue,
            added: now().as_millis() as u64,
            done: 0,
            since: 0,
            up: 0,
            live: Live::default(),
        }
    }

    /// Добавляет к `r` файлы раздачи; пустой `ids` — все. Отвечает, сколько это байт.
    fn choose(&self, l: &[Record], r: &mut Record, files: &[FileInfo], ids: &[usize]) -> Result<u64, Fail> {
        let all: Vec<usize> = (1..=files.len()).collect();
        let ids = if ids.is_empty() { &all } else { ids };
        if ids.iter().any(|i| *i == 0 || *i > files.len()) {
            return Err((400, "такого файла в раздаче нет".into()));
        }
        let mut new = 0;
        let mut mine: HashSet<usize> = r.files.iter().map(|f| f.id).collect();
        let kept = r.files.iter().chain(r.gone.iter().map(|g| &g.file));
        let mut taken: HashSet<String> = kept.map(|f| f.path.to_lowercase()).collect();
        let low = |r: &Record, p: &str| r.folder.join(p).to_string_lossy().to_lowercase();
        let others = l.iter().filter(|o| o.hash != r.hash);
        let of = |r: &Record| r.files.iter().chain(r.gone.iter().map(|g| &g.file)).map(|f| low(r, &f.path)).collect::<Vec<_>>();
        let others: HashMap<String, &str> = others.flat_map(|o| of(o).into_iter().map(|p| (p, &o.title[..]))).collect();
        for id in ids.iter().copied() {
            if !mine.insert(id) {
                continue;
            }
            if r.gone.iter().any(|g| g.file.id == id) {
                return Err((409, "этот файл ещё убирается, повторите чуть позже".into()));
            }
            let f = &files[id - 1];
            let path = place(&f.path, id, &taken);
            taken.insert(path.to_lowercase());
            let full = r.folder.join(&path);
            // Две раздачи с одинаковыми именами писали бы в один файл.
            if let Some(title) = others.get(&low(r, &path)) {
                return Err((409, format!("такой файл уже скачивается с раздачей «{title}»: {}", full.display())));
            }
            // Чужое не перезаписываем: такой же фильм мог лежать там и раньше.
            let part = PathBuf::from(format!("{}.part", full.display()));
            let begun = std::fs::metadata(&part).is_ok_and(|m| m.len() > 0);
            // Без пометки пустой файл — наш: питание пропало раньше, чем о нём записано.
            let ready = std::fs::metadata(&full).is_ok_and(|m| r.part || !m.is_file() || m.len() > 0);
            if ready || begun {
                return Err((409, format!("{EXISTS}{}", if ready { full } else { part }.display())));
            }
            new += f.len;
            r.files.push(File { id, path, len: f.len, begun: false, ours: false });
        }
        // Место считаем вместе с тем, что уже стоит в очереди.
        let queued: u64 =
            l.iter().filter(|x| x.state == State::Queue && x.folder == r.folder).map(|x| x.size() - x.have().min(x.size())).sum();
        let keep = self.conf.now().num("download.free") as u64;
        if let Some(free) = ts_sys::free(&r.folder).filter(|f| new > 0 && *f < new + queued + keep) {
            let mb = |b: u64| b >> 20;
            let need = mb(new + queued + keep);
            return Err((507, format!("мало места: нужно {need} МБ вместе с очередью и запасом, свободно {} МБ", mb(free))));
        }
        Ok(new)
    }

    /// Откладывает описание: с ним раздача откроется без пиров.
    fn note(&self, r: &Record, info: &[u8]) -> Result<(), Fail> {
        let io = |e: std::io::Error| (500, format!("не записано: {e}"));
        ts_sys::create_dir(&self.dir).map_err(io)?;
        ts_sys::save(&self.dir.join(format!("{}.info", r.name())), info).map_err(io)
    }

    /// Ставит изменённую запись на место `at`, а новую или ту, что снова надо качать, — в конец.
    fn put(&self, l: &mut Vec<Record>, at: Option<usize>, mut r: Record, last: bool) -> Result<(), Fail> {
        (r.live.why, r.live.again, r.live.stuck, r.live.moved) = (None, None, None, None);
        let mut now = l.clone();
        match at {
            Some(i) if !last => now[i] = r,
            Some(i) => {
                now.remove(i);
                now.push(r);
            }
            None => now.push(r),
        }
        self.save(&now).map_err(|e| (500, format!("не записано: {e}")))?;
        *l = now;
        mark(l);
        self.learn(l);
        Ok(())
    }

    /// Ставит раздачу в очередь; пустой `ids` — все файлы. Уже скачиваемой добавляет файлы. Описания ещё нет — раздача ждёт
    /// его в списке.
    fn add(&self, h: Hash, name: &str, ids: &[usize]) -> Result<(), Fail> {
        let folder = self.open_folder()?;
        let info = self.lib.engine().ok().and_then(|e| e.info(h));
        let mut l = lock(&self.list);
        let at = l.iter().position(|r| r.id() == Some(h));
        let mut r = at.map(|i| l[i].clone()).unwrap_or_else(|| self.record(h, name, folder));
        let old = r.state;
        let mut new = 0;
        if let Some(info) = &info {
            let files = ts_engine::files(info).ok_or((500, "описание раздачи не разобрать".to_string()))?;
            new = self.choose(&l, &mut r, &files, ids)?;
            self.note(&r, info)?;
        }
        let ready = matches!(old, State::Seed | State::Done);
        if new > 0 || !ready {
            r.state = State::Queue;
        }
        if new > 0 {
            r.done = 0;
        }
        self.put(&mut l, at, r, ready && new > 0)
    }

    /// Новый выбор файлов на ходу. Недокачанное из лишних стирается, готовое — только по `erase`. `seen` — набор, который видел
    /// человек: его успели поменять в другом окне — отказ, иначе стёрли бы то, о чём не спросили.
    fn pick(&self, h: Hash, ids: &[usize], seen: Option<&[usize]>, erase: bool) -> Result<(), Fail> {
        let mut l = lock(&self.list);
        let i = l.iter().position(|r| r.id() == Some(h)).ok_or((404, "такого скачивания нет".to_string()))?;
        let mut r = l[i].clone();
        if r.files.is_empty() {
            return Err((409, "описание раздачи ещё не получено".into()));
        }
        if ids.is_empty() {
            return Err((400, "не выбрано ни одного файла".into()));
        }
        let set = |v: &[usize]| v.iter().copied().collect::<HashSet<_>>();
        if seen.is_some_and(|s| set(s) != r.files.iter().map(|f| f.id).collect()) {
            return Err((409, "список файлов изменился, повторите".into()));
        }
        let info = description(&self.dir.join(format!("{}.info", r.name())), h).ok_or((500, "описание раздачи потерялось".to_string()))?;
        let files = ts_engine::files(&info).ok_or((500, "описание раздачи не разобрать".to_string()))?;
        self.look(&mut r, self.lib.engine().ok().map(|e| &**e));
        // Без диска снятое не стереть, а новое легло бы на системный.
        if (erase || r.unfinished()) && r.lost() {
            return Err((409, format!("в папке {} нет начатых файлов, диск не подключён?", r.folder.display())));
        }
        let have = std::mem::take(&mut r.live.have);
        let was = std::mem::take(&mut r.files).into_iter().enumerate();
        for (n, mut f) in was {
            let had = have.get(n).copied();
            f.ours |= had.is_some_and(|h| h.1);
            if ids.contains(&f.id) {
                r.files.push(f);
                r.live.have.extend(had);
            } else if !r.live.blind || f.begun || f.ours {
                // Не знаем, готов ли он, а по имени не видно — не сотрём.
                f.begun &= r.part || had.is_some();
                r.gone.push(Gone { file: f, erase });
            }
        }
        let new = self.choose(&l, &mut r, &files, ids)?;
        let last = new > 0 && !r.queued();
        if new > 0 {
            r.done = 0;
        }
        if last {
            r.state = State::Queue;
        }
        self.put(&mut l, Some(i), r, last)
    }

    fn shift(&self, h: Hash, to: &str) -> Result<(), Fail> {
        let mut l = lock(&self.list);
        let i = l.iter().position(|r| r.id() == Some(h)).ok_or((404, "такого скачивания нет".to_string()))?;
        if !l[i].queued() {
            return Err((409, "раздача уже скачана, в очереди её нет".into()));
        }
        let mut now = l.clone();
        if to == "top" {
            (now[i].live.stuck, now[i].live.moved) = (None, None);
        }
        shift(&mut now, i, to).ok_or((400, format!("unknown place: {to:?}")))?;
        self.save(&now).map_err(|e| (500, format!("не записано: {e}")))?;
        *l = now;
        Ok(())
    }

    /// Раздачу открывали, чтобы выбрать файлы, и передумали.
    fn cancel(&self, h: Hash) -> Result<bool, Fail> {
        let l = lock(&self.list);
        if l.iter().any(|r| r.id() == Some(h)) {
            return Ok(false);
        }
        self.lib.close_unused(h).map_err(|e| (500, e.to_string()))
    }

    fn change(&self, h: Hash, f: impl FnOnce(&mut Record)) -> Result<(), Fail> {
        let mut l = lock(&self.list);
        let r = l.iter_mut().find(|r| r.id() == Some(h)).ok_or((404, "такого скачивания нет".to_string()))?;
        f(r);
        (r.live.why, r.live.again, r.live.stuck, r.live.moved) = (None, None, None, None);
        self.save(&l).map_err(|e| (500, format!("не записано: {e}")))
    }

    /// Убирает из списка. Недокачанное стирается всегда: без записи о нём оно бесполезно; готовые файлы — только по `erase`.
    /// Диск не подключён, а стирать есть что — отказ; с `forget` забываем о раздаче, а файлов не трогаем. Возвращает файлы,
    /// которые стереть не вышло.
    fn remove(&self, h: Hash, erase: bool, forget: bool) -> Result<Vec<PathBuf>, Fail> {
        // Список не прочитан: «такого скачивания нет» было бы неправдой.
        if self.unread {
            self.save(&[]).map_err(|e| (500, format!("не записано: {e}")))?;
        }
        let mut l = lock(&self.list);
        let i = l.iter().position(|r| r.id() == Some(h)).ok_or((404, "такого скачивания нет".to_string()))?;
        self.look(&mut l[i], self.lib.engine().ok().map(|e| &**e));
        let wipes = erase || !l[i].gone.is_empty() || l[i].files.iter().any(|f| f.begun && !f.ours);
        if !forget && wipes && l[i].lost() {
            return Err((409, format!("файлов нет на месте, диск не подключён? Стереть их нельзя: {}", l[i].folder.display())));
        }
        // Без этой записи не узнать, что диска нет: остальные, ещё не начатые, продолжит человек.
        let none = if forget && l[i].lost() { blind(&l) } else { vec![] };
        l.iter_mut().zip(none).filter(|(r, b)| *b && r.state == State::Queue).for_each(|(r, _)| {
            r.state = State::Paused;
            (r.live.why, r.live.again) = (None, None);
        });
        let r = l.remove(i);
        if let Err(e) = self.save(&l) {
            l.insert(i, r);
            return Err((500, format!("не записано: {e}")));
        }
        self.learn(&l);
        let _ = self.lib.close(h, false);
        let mut stays = vec![];
        if !forget {
            for (i, f) in r.files.iter().enumerate() {
                let f = File { ours: f.ours || r.live.have.get(i).is_some_and(|h| h.1), ..f.clone() };
                stays.extend(r.wipe(&f, erase, !r.live.have.is_empty()));
            }
            for g in &r.gone {
                stays.extend(r.wipe(&g.file, erase || g.erase, false));
            }
            for f in std::fs::read_dir(r.edges()).into_iter().flatten().flatten() {
                let _ = std::fs::remove_file(f.path());
            }
            let _ = std::fs::remove_dir(r.edges());
            let _ = std::fs::remove_dir(r.folder.join(EDGES));
        }
        for ext in ["map", "info"] {
            let _ = std::fs::remove_file(self.dir.join(format!("{}.{ext}", r.name())));
        }
        Ok(stays)
    }

    /// Удаляет раздачи из списка вместе с их скачиваниями, `only` — только эти. Сперва скачивание: не вышло (диск отключён) —
    /// раздача остаётся, но остальным не мешает. Скачивания, которых в списке раздач нет, не трогает. `known` — скачивания, о
    /// которых человек знал, когда отвечал: появившиеся позже остаются.
    fn remove_all(&self, only: Option<&[Hash]>, known: Option<&[Hash]>, erase: bool, forget: bool) -> Cleared {
        let mut out = Cleared::default();
        for (t, card) in self.lib.all() {
            let h = t.hash;
            if only.is_some_and(|l| !l.contains(&h)) {
                continue;
            }
            let new = known.is_some_and(|k| !k.contains(&h)) && lock(&self.list).iter().any(|r| r.id() == Some(h));
            let gone = if new {
                Err((409, "скачивание появилось после вопроса".into()))
            } else {
                self.remove(h, erase, forget)
            };
            let gone = match gone {
                Err((404, _)) => Ok(vec![]), // её и не скачивали
                r => r,
            };
            let gone = gone.and_then(|stays| {
                out.stays.extend(stays.iter().map(|p| p.display().to_string()));
                self.lib.close(h, true).map_err(|e| (500, e.to_string()))
            });
            match gone {
                Ok(()) => out.closed.push(h),
                Err((_, why)) => {
                    let title = if card.title.is_empty() { t.name } else { card.title };
                    out.kept.push(js!({ "hash": h.to_string(), "title": title, "lost": why.starts_with(LOST), "error": why }));
                }
            }
        }
        if only.is_none()
            && let Err(e) = self.lib.clear_recent()
        {
            crate::log!("описания раздач не из списка не стёрлись: {e}");
        }
        out
    }

    fn show(&self) -> Value {
        let folder = self.folder();
        let free = folder.as_ref().and_then(|f| ts_sys::free(f));
        let l = lock(&self.list);
        let sum = |f: fn(&Stats) -> f64| l.iter().map(|r| f(&r.live.stats)).sum::<f64>() as u64;
        js!({
            "path": folder, "free": free, "down_speed": sum(|s| s.down_speed), "up_speed": sum(|s| s.up_speed),
            "yields": l.iter().any(|r| r.live.yields), "list": (0..l.len()).map(|i| row(&l, i)).collect::<Vec<_>>(),
        })
    }

    /// Одно скачивание со всем, чего в списке нет: невыбранные файлы, пиры, трекеры.
    fn details(&self, h: Hash) -> Option<Value> {
        let (mut out, r) = {
            let l = lock(&self.list);
            let i = l.iter().position(|r| r.id() == Some(h))?;
            (row(&l, i), l[i].clone())
        };
        let info = description(&self.dir.join(format!("{}.info", r.name())), h).filter(|_| !r.files.is_empty());
        let files = info.and_then(|i| ts_engine::files(&i)).unwrap_or_default();
        let others = files.iter().enumerate().filter(|(i, _)| r.files.iter().all(|f| f.id != i + 1));
        out["others"] = others.map(|(i, f)| js!({ "id": i + 1, "path": f.path, "size": f.len })).collect();
        let engine = self.lib.engine().ok();
        let mut peers = engine.and_then(|e| e.peers(h)).unwrap_or_default();
        peers.sort_by(|a, b| (b.down_speed + b.up_speed).total_cmp(&(a.down_speed + a.up_speed)));
        let peer = |p: &ts_contract::Peer| js!({ "addr": p.addr.to_string(), "client": p.client, "has": p.has, "down_speed": p.down_speed as u64, "up_speed": p.up_speed as u64 });
        out["peer_list"] = peers.iter().take(PEERS).map(peer).collect();
        let state = |ok| match ok {
            Some(true) => "ok",
            Some(false) => "failed",
            None => "asking",
        };
        let trackers = engine.and_then(|e| e.trackers(h)).unwrap_or_default();
        out["tracker_list"] =
            trackers.iter().map(|t| js!({ "host": t.host, "state": state(t.ok), "next": t.next.map(|d| d.as_secs()) })).collect();
        Some(out)
    }
}

/// Строка списка. Поля и их смысл — `docs/2026-12-29-downloads-api.md` в документах проекта.
fn row(l: &[Record], i: usize) -> Value {
    let r = &l[i];
    let have = |i: usize| r.live.have.get(i).copied().unwrap_or_default().0;
    let file =
        |(i, f): (usize, &File)| js!({ "id": f.id, "path": r.folder.join(&f.path), "size": f.len, "have": have(i), "done": r.ready(i) });
    let files: Vec<_> = r.files.iter().enumerate().map(file).collect();
    let (live, now) = (&r.live, r.now());
    let pos = r.queued().then(|| l[..=i].iter().filter(|r| r.queued()).count());
    let left = r.size().saturating_sub(r.have()) as f64;
    let eta = (now == "loading" && live.pace >= 1.0).then(|| (left / live.pace) as u64);
    let stalled = now == "stalled";
    let again = if stalled { live.stuck.filter(|_| live.turn == Turn::Wait) } else { live.again.filter(|_| live.why.is_some()) };
    let why = live.why.as_ref().map(|w| (w.0, &w.1[..])).or(stalled.then_some(("stalled", "нет данных: раздающих не нашлось")));
    js!({
        "hash": r.hash, "title": r.title, "state": r.state, "now": now, "pos": pos, "size": r.size(), "have": r.have(), "up": r.up,
        "info": !r.files.is_empty(), "made": r.made(), "known": r.files.is_empty() || !live.have.is_empty(), "down_speed": live.stats.down_speed as u64, "up_speed": live.stats.up_speed as u64, "eta": eta,
        "peers": live.stats.peers_active, "seeders": live.stats.seeders, "added": r.added / 1000, "finished": Some(r.done).filter(|t| *t > 0),
        "loading": live.mode == Some(Load::Download), "why": why.map(|w| w.0), "error": why.map(|w| w.1),
        "retry": again.map(|t| t.saturating_duration_since(Instant::now()).as_secs()),
        "checking": (live.check != Check::No).then_some(live.left), "files": files,
    })
}

/// `GET /downloads` — список, с `?hash=…` — одно скачивание подробно. `POST` — `{"action": …, "hash": …}`: `add` (вместо хеша
/// может быть `link`; `files` — номера файлов, без них все), `files` (новый набор `files`), `move` (`to`: `top`, `up`, `down`),
/// `pause`, `resume`, `check`, `remove`, `cancel`. У `files` бывает `was` — прежний набор, каким его видит страница. У `remove` и `files`
/// `erase` стирает и готовое; у `remove` `forget` убирает только из списка, файлов не трогая. `remove_all` с теми же `erase` и
/// `forget` удаляет все раздачи вместе со скачиваниями, с `hashes` — только эти, с `known` —
/// кроме скачиваний, которых в `known` нет; что вышло — в поле `removed`.
pub fn handle(app: &App, r: &mut Request) -> Result<Response, Response> {
    let show = || json(&app.downloads.show()).with("Cache-Control", "no-store");
    // И список: в нём полные пути.
    danger(r)?;
    if r.method == "GET" {
        let Some(h) = r.param("hash") else { return Ok(show()) };
        let h = links::hash(&h).ok_or_else(|| error(400, "wrong hash"))?;
        let one = app.downloads.details(h).ok_or_else(|| error(404, "такого скачивания нет"))?;
        return Ok(json(&one).with("Cache-Control", "no-store"));
    }
    json_only(r)?;
    if app.conf.now().yes("server.read_only") {
        return Err(error(403, "сервер запущен только для чтения"));
    }
    let q = Fields::read(r)?;
    let d = &app.downloads;
    let failed = |(code, m): Fail| match m.strip_prefix(EXISTS) {
        Some(file) => Response::json(code, js!({ "error": m, "exists": file }).to_string()),
        None if m.starts_with(STAYS) => Response::json(code, js!({ "error": m, "stays": m.split_once(": ").map(|m| m.1) }).to_string()),
        None if m.starts_with(LOST) => Response::json(code, js!({ "error": m, "lost": true }).to_string()),
        None => error(code, &m),
    };
    let action = q.text("action")?;
    let list = |key: &str| match q.0.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            serde_json::from_value::<Vec<usize>>(v.clone()).map(Some).map_err(|_| error(400, &format!("{key} must be a list of numbers")))
        }
    };
    let ids = list("files")?.unwrap_or_default();
    if action == "add" {
        d.open_folder().map_err(failed)?;
        let link = q.text("link")?.replace("&amp;", "&");
        let mut name = String::new();
        let hash = if link.is_empty() {
            links::hash(&q.text("hash")?).ok_or_else(|| error(400, "wrong hash"))?
        } else {
            app.ready().map_err(|e| error(500, &e.to_string()))?;
            let (src, card) = links::read(&link, app.own_port, false, Some(&app.engine_set()))?;
            let hash = src.hash;
            name = links::title(&src.name);
            app.lib.add(src, card, false).map_err(|e| error(500, &e.to_string()))?;
            hash
        };
        // Названы номера файлов — без описания их не проверить.
        if ids.is_empty() {
            let t = app.lib.find(hash).ok_or_else(|| error(404, "раздача не открыта"))?;
            name = Some(t.name).filter(|n| !n.is_empty() && !t.files.is_empty()).unwrap_or(name);
        } else {
            let wait = app.lib.wait_info(hash, INFO_WAIT);
            name = wait.ok_or_else(|| error(404, "раздача не открыта или её описание ещё не получено"))?.name;
        }
        d.add(hash, &name, &ids).map_err(failed)?;
        return Ok(show());
    }
    if action == "remove_all" {
        let list = |key: &str| match q.0.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => {
                let l = serde_json::from_value::<Vec<String>>(v.clone()).ok();
                let l = l.and_then(|l| l.iter().map(|h| links::hash(h)).collect::<Option<Vec<_>>>());
                l.map(Some).ok_or_else(|| error(400, &format!("{key} must be a list of hashes")))
            }
        };
        // Ошибка в запросе не должна превращаться в «стереть всё».
        if q.0.contains_key("hash") || q.0.get("hashes").is_some_and(Value::is_null) {
            return Err(error(400, "remove_all deletes every torrent; to delete some, list them in hashes"));
        }
        let (only, known) = (list("hashes")?, list("known")?);
        let done = d.remove_all(only.as_deref(), known.as_deref(), q.flag("erase")?, q.flag("forget")?);
        done.closed.iter().for_each(|h| app.mods.emit(Event::TorrentClosed(*h)));
        let mut all = d.show();
        all["removed"] = js!({ "count": done.closed.len(), "kept": done.kept, "stays": done.stays });
        return Ok(json(&all).with("Cache-Control", "no-store"));
    }
    let hash = links::hash(&q.text("hash")?).ok_or_else(|| error(400, "wrong hash"))?;
    match action.as_str() {
        "pause" => d.change(hash, |r| {
            if matches!(r.state, State::Queue | State::Seed) {
                r.state = State::Paused
            }
        }),
        "resume" => d.change(hash, Record::resume),
        "check" => d.change(hash, |r| {
            if !r.files.is_empty() {
                r.live.check = Check::Asked
            }
        }),
        "files" => d.pick(hash, &ids, list("was")?.as_deref(), q.flag("erase")?),
        "move" => d.shift(hash, &q.text("to")?),
        "cancel" => d.cancel(hash).map(|closed| {
            if closed {
                app.mods.emit(Event::TorrentClosed(hash))
            }
        }),
        "remove" => {
            d.remove(hash, q.flag("erase")?, q.flag("forget")?).inspect(|_| app.mods.emit(Event::TorrentClosed(hash))).and_then(|stays| {
                let l: Vec<_> = stays.iter().map(|p| p.display().to_string()).collect();
                if l.is_empty() {
                    Ok(())
                } else {
                    Err((500, format!("убрано из списка, но файл не стёрт: {}", l.join("; "))))
                }
            })
        }
        a => return Err(error(400, &format!("unknown action: {a:?}"))),
    }
    .map_err(failed)?;
    Ok(show())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_to_stop_giving() {
        let day = 86400.0;
        assert!(given_enough(0, 100, 0, 0.0, day), "не раздавать");
        assert!(!given_enough(99, 100, 86399, 1.0, day));
        assert!(given_enough(100, 100, 0, 1.0, day) && given_enough(0, 100, 86400, 1.0, day), "что раньше");
        assert!(!given_enough(99, 100, u64::MAX, 1.0, 0.0), "без срока");
        assert!(!given_enough(250, 100, 0, 3.0, day));
    }

    /// Записи по буквам: `q` — в очереди, `s` — застряла, пробовать рано, `d` — застряла, уже пора, `p` — на паузе,
    /// `b` — беда, `g` — раздаётся, `x` — скачана, но беда, `w` — ждёт раздачи, `f` — готова.
    fn records(what: &str, now: Instant) -> Vec<Record> {
        let one = |(i, c): (usize, char)| {
            let (state, since) = match c {
                'p' => (State::Paused, 0),
                'g' | 'x' => (State::Seed, 1),
                'w' => (State::Seed, 0),
                'f' => (State::Done, 1),
                _ => (State::Queue, 0),
            };
            let stuck = match c {
                's' => Some(now + RETRY),
                'd' => Some(now),
                _ => None,
            };
            let why = matches!(c, 'b' | 'x').then(|| ("error", String::new()));
            let live = Live { stuck, why, ..Live::default() };
            Record {
                hash: format!("{i}{c}"),
                title: String::new(),
                trackers: vec![],
                folder: PathBuf::new(),
                files: vec![],
                gone: vec![],
                part: false,
                state,
                added: 0,
                done: 0,
                since,
                up: 0,
                live,
            }
        };
        what.chars().enumerate().map(one).collect()
    }

    #[test]
    fn who_downloads_now() {
        let now = Instant::now();
        let who = |what: &str, active| {
            let show = |t: &Turn| match t {
                Turn::Wait => '-',
                Turn::Run => '+',
                Turn::Probe => '?',
            };
            share(&records(what, now), active, now).iter().map(show).collect::<String>()
        };
        for (what, active, want) in [
            ("qqqq", 1, "+---"),
            ("qqqq", 3, "+++-"),
            ("qpfgq", usize::MAX, "+---+"),
            ("sqq", 1, "-+-"),   // первая без данных: качаем вторую
            ("dqq", 1, "?+-"),   // пора проверить первую, вторую не останавливаем
            ("ddqq", 1, "?-+-"), // проверяем по одной
            ("sqs", 3, "+++"),   // мест хватает всем
            ("sqqs", 3, "+++-"),
            ("sds", 1, "+?-"), // данных нет ни у кого: первая работает без перерыва
            ("bqq", 1, "++-"), // беда места не занимает
            ("", 3, ""),
        ] {
            assert_eq!(who(what, active), want, "{what} {active}");
        }
        let mut l = records("ddq", now);
        l[1].live.turn = Turn::Probe;
        assert_eq!(share(&l, 1, now)[..2], [Turn::Wait, Turn::Probe], "начатую проверку доводим");
        let mut l = records("qddd", now);
        l[2].live.stuck = now.checked_sub(RETRY);
        assert_eq!(share(&l, 1, now), [Turn::Run, Turn::Wait, Turn::Probe, Turn::Wait], "чей срок вышел раньше");
        assert_eq!(givers(&records("xxw", now), 1), [2], "беда места среди раздающих не занимает");
        assert_eq!(share(&records("xq", now), 1, now), [Turn::Run; 2], "но проверяем и её");
        assert_eq!(givers(&records("wgfwg", now), 3), [1, 4, 0]);
        assert_eq!(givers(&records("wgfwg", now), usize::MAX), [1, 4, 0, 3]);
    }

    #[test]
    fn a_torrent_without_data_gives_way() {
        let (t, s) = (Instant::now(), Duration::from_secs);
        let r = &mut records("q", t)[0];
        let (wait, retry) = (Some(s(300)), s(1800));
        r.watch(100, true, wait, retry, t);
        r.watch(100, false, wait, retry, t + s(1000)); // фильм: срок не идёт
        r.watch(100, true, wait, retry, t + s(1299));
        assert_eq!(r.live.stuck, None);
        r.watch(100, true, wait, retry, t + s(1300));
        assert_eq!(r.live.stuck, Some(t + s(3100)));
        r.watch(0, true, wait, retry, t + s(1400)); // открыли заново: счётчик начался с нуля
        assert!(r.live.stuck.is_some());
        r.watch(16384, true, wait, retry, t + s(1401));
        assert_eq!(r.live.stuck, None, "данные пошли");
        r.watch(16384, true, None, retry, t + s(99999));
        assert_eq!(r.live.stuck, None, "ждать сколько угодно");
    }

    #[test]
    fn the_order_changes() {
        let order = |i: usize, to: &str| {
            let mut l = records("qfpqgq", Instant::now());
            shift(&mut l, i, to).map(|_| l.iter().filter(|r| r.queued()).map(|r| r.hash.clone()).collect::<Vec<_>>().join(" "))
        };
        assert_eq!(order(5, "top").unwrap(), "5q 0q 2p 3q");
        assert_eq!(order(3, "up").unwrap(), "0q 3q 2p 5q");
        assert_eq!(order(0, "down").unwrap(), "2p 0q 3q 5q");
        assert_eq!(order(0, "up").unwrap(), order(5, "down").unwrap(), "дальше некуда");
        assert_eq!(order(0, "sideways"), None);
    }

    #[test]
    fn names_stay_in_the_folder() {
        for (from, to) in [
            ("Film/a.mkv", "Film/a.mkv"),
            ("../../etc/passwd", "etc/passwd"),
            ("/abs//x", "abs/x"),
            ("Кино: часть 1?/con.mkv", "Кино_ часть 1_/_con.mkv"),
            (".torrserver/a", "_/a"),
            ("..", "file 7"),
            ("a\\..\\b.mkv", "a_.._b.mkv"),
        ] {
            assert_eq!(place(from, 7, &HashSet::new()), to);
        }
        let taken = |s: &str| HashSet::from([s.to_string()]);
        assert_eq!(place("Film/A.mkv", 3, &taken("film/a.mkv")), "Film/A (3).mkv");
        assert_eq!(place("a", 3, &taken("a.part")), "a (3)");
        let both = HashSet::from(["a.mkv".to_string(), "a (3).mkv".into()]);
        assert_eq!(place("a.mkv", 3, &both), "a (3-2).mkv");
        assert_eq!(place("a.part", 3, &taken("a")), "a (3).part");
        let long = place(&format!("{}.mkv", "ы".repeat(200)), 3, &HashSet::new());
        assert!(long.len() <= NAME_MAX && long.ends_with("ы.mkv"), "{}", long.len());
        assert_eq!(place(&"d/".repeat(100), 3, &HashSet::new()).split('/').count(), DEPTH);
    }

    /// Качалка без сети: набор файлов готов сразу, остальное задаёт проверка.
    #[derive(Default)]
    struct World {
        open: HashMap<Hash, Source>,
        kept: HashMap<Hash, ts_contract::Kept>,
        load: HashMap<Hash, Load>,
        stats: HashMap<Hash, Stats>,
        /// Просьба повторить беду не лечит.
        sick: bool,
        /// Список на диске в то время, когда просили завести файлы.
        list: PathBuf,
        seen: String,
    }

    #[derive(Default)]
    struct Fake(Mutex<World>);

    struct Silent;

    impl ts_contract::Reader for Silent {
        fn size(&self) -> u64 {
            LEN
        }
        fn next(&mut self, _: u64, _: usize, _: Duration) -> ts_contract::Result<Option<ts_contract::Chunk>> {
            Ok(None)
        }
    }

    impl Engine for Fake {
        fn add(&self, s: Source) -> ts_contract::Result<()> {
            lock(&self.0).open.insert(s.hash, s);
            Ok(())
        }
        fn get(&self, h: Hash) -> Option<ts_contract::Torrent> {
            let w = lock(&self.0);
            let s = w.open.get(&h)?;
            Some(ts_contract::Torrent {
                hash: h,
                name: s.name.clone(),
                phase: ts_contract::Phase::Working,
                size: 2 * LEN,
                piece_len: LEN,
                files: ts_engine::files(&s.info).unwrap_or_default().into(),
                trackers: [].into(),
                stats: w.stats.get(&h).copied().unwrap_or_default(),
            })
        }
        fn list(&self) -> Vec<ts_contract::Torrent> {
            let all: Vec<_> = lock(&self.0).open.keys().copied().collect();
            all.into_iter().filter_map(|h| self.get(h)).collect()
        }
        fn wait_info(&self, h: Hash, _: Duration) -> Option<ts_contract::Torrent> {
            self.get(h)
        }
        fn info(&self, h: Hash) -> Option<Arc<[u8]>> {
            lock(&self.0).open.get(&h).filter(|s| !s.info.is_empty()).map(|s| s.info[..].into())
        }
        fn close(&self, h: Hash, _: bool) -> ts_contract::Result<()> {
            let mut w = lock(&self.0);
            w.kept.remove(&h);
            w.load.remove(&h);
            w.open.remove(&h).map(drop).ok_or(ts_contract::Error::NoTorrent)
        }
        fn open(&self, _: Hash, _: usize, _: ts_contract::ReadOptions) -> ts_contract::Result<Box<dyn ts_contract::Reader>> {
            Ok(Box::new(Silent))
        }
        fn preload(&self, _: Hash, _: usize, _: u64) -> ts_contract::Result<()> {
            Ok(())
        }
        fn keep(&self, h: Hash, k: &Keep) -> ts_contract::Result<()> {
            let w = &mut *lock(&self.0);
            w.seen = std::fs::read_to_string(&w.list).unwrap_or_default();
            for f in &k.files {
                let _ = std::fs::create_dir_all(f.path.parent().unwrap());
                let _ = std::fs::File::options().append(true).create(true).open(&f.path);
            }
            let was = w.kept.remove(&h);
            let trouble = was.as_ref().and_then(|k| k.trouble.clone()).filter(|_| w.sick);
            let had = |id: usize| was.as_ref().and_then(|k| k.ids.iter().position(|i| *i == id).map(|n| k.files[n]));
            let files = k.files.iter().map(|f| had(f.file).unwrap_or_default()).collect();
            let ids = k.files.iter().map(|f| f.file).collect();
            w.kept.insert(h, ts_contract::Kept { ids, files, calm: true, ready: true, trouble, checking: 0, checked: 0, turn: 1 });
            Ok(())
        }
        fn load(&self, h: Hash, how: Load) -> ts_contract::Result<()> {
            lock(&self.0).load.insert(h, how);
            Ok(())
        }
        fn kept(&self, h: Hash) -> Option<ts_contract::Kept> {
            lock(&self.0).kept.get(&h).cloned()
        }
        fn recheck(&self, _: Hash) -> ts_contract::Result<()> {
            Ok(())
        }
        fn speed_test(&self, _: Hash, _: Duration, _: u64) -> ts_contract::Result<()> {
            Ok(())
        }
        fn port(&self) -> u16 {
            1
        }
        fn peers(&self, _: Hash) -> Option<Vec<ts_contract::Peer>> {
            None
        }
        fn cache(&self, _: Hash) -> Option<ts_contract::Cache> {
            None
        }
        fn configure(&self, _: &ts_contract::Settings) -> ts_contract::Result<bool> {
            Ok(true)
        }
        fn stop(&self) {}
    }

    const LEN: u64 = 16384;

    /// Раздача из файлов `a.mkv` и `b.mkv`, каждый в один кусок.
    fn film() -> Source {
        let file = |n: &str| format!("d6:lengthi{LEN}e4:pathl5:{n}ee");
        let info = format!("d5:filesl{}{}e4:name4:film12:piece lengthi{LEN}e6:pieces40:{}e", file("a.mkv"), file("b.mkv"), "x".repeat(40));
        ts_engine::torrent_file(format!("d4:info{info}e").as_bytes()).unwrap()
    }

    struct Stand {
        root: PathBuf,
        d: Arc<Downloads>,
        e: Arc<Fake>,
        h: Hash,
        saved: (Instant, bool),
    }

    impl Drop for Stand {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    impl Stand {
        fn new(name: &str) -> Stand {
            let root = std::env::temp_dir().join(format!("ts-queue-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("films")).unwrap();
            let text = format!("[download]\npath = {}\nfree = 0\n", root.join("films").display());
            std::fs::write(root.join("torrserver.conf"), text).unwrap();
            let e = Arc::new(Fake::default());
            lock(&e.0).list = root.join("downloads/list.json");
            Stand { d: Stand::run(&root, &e), root, e, h: film().hash, saved: (Instant::now(), false) }
        }

        fn run(root: &Path, e: &Arc<Fake>) -> Arc<Downloads> {
            let conf = Arc::new(Config::open(root, &[]).unwrap().0);
            let lib = Library::new(Some(e.clone()), conf.clone(), root, 8090);
            Downloads::new(Arc::new(lib), conf, &root.join("downloads"))
        }

        /// Обе серии качаются.
        fn loading(name: &str) -> Stand {
            let mut s = Stand::new(name);
            s.e.add(film()).unwrap();
            s.d.add(s.h, "film", &[]).unwrap();
            s.ticks(3);
            assert_eq!(s.now(), "loading");
            s
        }

        fn ticks(&mut self, n: usize) {
            (0..n).for_each(|_| self.d.tick(&mut self.saved));
        }

        fn first<T>(&self, f: impl FnOnce(&mut Record) -> T) -> T {
            f(&mut lock(&self.d.list)[0])
        }

        fn h_of(&self, i: usize) -> Hash {
            lock(&self.d.list)[i].id().unwrap()
        }

        fn now(&self) -> &'static str {
            self.first(|r| r.now())
        }

        fn kept(&self, f: impl FnOnce(&mut ts_contract::Kept)) {
            f(lock(&self.e.0).kept.get_mut(&self.h).unwrap())
        }

        /// Прошло больше, чем ждём данных, и срок повтора вышел.
        fn later(&self) {
            let ago = |t: Instant| t.checked_sub(Duration::from_secs(400)).unwrap();
            self.first(|r| (r.live.moved, r.live.again) = (r.live.moved.map(ago), r.live.again.map(ago)));
        }

        /// Прошло 20 секунд: всё, что ждало подтверждения, подтвердилось.
        fn settle(&mut self) {
            let ago = |t: Instant| t.checked_sub(Duration::from_secs(20)).unwrap();
            self.first(|r| (r.live.film, r.live.taken) = (r.live.film.map(|f| (f.0, ago(f.1))), r.live.taken.map(ago)));
            self.ticks(1);
        }

        fn speed(&self, h: Hash, down_speed: f64, peers_active: u32) {
            lock(&self.e.0).stats.insert(h, Stats { down_speed, peers_active, ..Stats::default() });
        }

        fn eta(&self) -> Value {
            self.d.show()["list"][0]["eta"].clone()
        }

        /// Срок повтора вышел.
        fn retry(&self) {
            self.first(|r| r.live.again = r.live.again.map(|_| Instant::now()));
        }

        fn file(&self, i: usize) -> PathBuf {
            self.first(|r| r.folder.join(&r.files[i].path))
        }

        /// Сервер перезапустили; `map` — какие файлы скачаны по карте.
        fn restart(&mut self, map: [bool; 2]) {
            let mut b = b"TSKEEP1\n".to_vec();
            [2u32, 0, 1].iter().for_each(|n| b.extend(n.to_be_bytes()));
            b.push(map[0] as u8 | (map[1] as u8) << 1);
            std::fs::write(self.root.join("downloads").join(format!("{}.map", self.first(|r| r.name()))), b).unwrap();
            self.e = Arc::new(Fake::default());
            self.d = Stand::run(&self.root, &self.e);
        }
    }

    fn fill(p: &Path) {
        std::fs::write(p, vec![1; LEN as usize]).unwrap();
    }

    /// Стояли не из-за пиров — после этого раздача не «без данных», а снова качается.
    #[test]
    fn a_stop_is_not_a_lack_of_data() {
        use ts_contract::KeepTrouble::*;
        for (n, (t, code)) in [(Full, "no_space"), (Missing("x".into()), "missing"), (Io("x".into()), "error")].into_iter().enumerate() {
            let mut s = Stand::loading(&format!("stop{n}"));
            s.later();
            lock(&s.e.0).sick = true;
            s.kept(|k| k.trouble = Some(t));
            for _ in 0..3 {
                s.ticks(2);
                assert_eq!((s.now(), s.first(|r| r.live.why.as_ref().unwrap().0)), ("blocked", code));
                s.retry(); // не помогло
            }
            lock(&s.e.0).sick = false;
            s.ticks(4);
            assert_eq!(s.now(), "loading", "{code}");
        }
        let mut s = Stand::loading("stop-folder");
        let (films, away) = (s.root.join("films"), s.root.join("away"));
        s.later();
        std::fs::rename(&films, &away).unwrap();
        s.ticks(2);
        assert_eq!(s.first(|r| r.live.why.as_ref().unwrap().0), "no_folder");
        std::fs::rename(&away, &films).unwrap();
        s.retry();
        s.ticks(4);
        assert_eq!(s.now(), "loading");
    }

    #[test]
    fn a_pause_and_a_film_are_not_a_lack_of_data() {
        let mut s = Stand::loading("calm");
        s.later();
        s.kept(|k| k.calm = false);
        s.ticks(2);
        assert_eq!(s.now(), "yields");
        s.kept(|k| k.calm = true);
        s.ticks(2);
        assert_eq!(s.now(), "yields", "подпись не мигает");
        s.settle();
        assert_eq!(s.now(), "loading");
        s.later();
        s.first(|r| r.state = State::Paused);
        s.ticks(2);
        s.first(|r| r.state = State::Queue);
        s.ticks(2);
        assert_eq!(s.now(), "loading");
        s.later();
        s.ticks(1);
        assert_eq!(s.now(), "stalled", "а вот теперь данных и правда нет");
    }

    /// Запас у фильма есть, но он и дальше забирает почти весь канал.
    #[test]
    fn a_film_takes_the_channel() {
        let mut s = Stand::loading("channel");
        let text = format!("d4:infod6:lengthi{LEN}e4:name5:other12:piece lengthi{LEN}e6:pieces20:{}ee", "x".repeat(20));
        let film = || ts_engine::torrent_file(text.as_bytes()).unwrap();
        let (h, other) = (s.h, film().hash);
        s.d.lib.hold(other, "other", || Some(film())).unwrap();
        s.speed(h, 20e6, 5);
        s.speed(other, 5e6, 5);
        let player = s.d.lib.reader(other, 1).unwrap();
        s.ticks(2);
        assert_eq!(s.now(), "loading", "фильму хватает малой части");
        assert_ne!(s.eta(), Value::Null);
        s.speed(other, 20e6, 5);
        s.ticks(2);
        assert_eq!(s.now(), "loading", "один миг ничего не значит");
        s.settle();
        assert_eq!((s.now(), s.eta()), ("slowed", Value::Null));
        s.speed(h, 0.0, 5);
        s.ticks(2);
        assert_eq!((s.now(), s.eta()), ("yields", Value::Null));
        s.speed(h, 20e6, 5);
        s.ticks(1);
        assert_eq!(s.now(), "yields", "подпись не мигает");
        s.settle();
        assert_eq!(s.now(), "slowed");
        s.speed(h, 0.0, 5);
        s.ticks(2);
        for _ in 0..4 {
            s.later();
            s.ticks(1);
            assert_eq!(s.now(), "yields", "данных нет из-за фильма, а не из-за пиров");
        }
        s.later();
        s.ticks(1);
        assert_eq!(s.now(), "stalled", "но не бесконечно: пир есть, а нужного у него нет");
        s.first(|r| r.live.stuck = None);
        s.speed(h, 0.8e6, 5);
        s.settle();
        assert_eq!(s.now(), "yields", "у порога подпись не скачет");
        s.speed(h, 0.0, 0);
        s.settle();
        assert_eq!(s.now(), "loading", "пиров нет — фильм ни при чём");
        s.ticks(1);
        s.later();
        s.ticks(1);
        assert_eq!(s.now(), "stalled");
        s.first(|r| r.live.stuck = None);
        s.speed(h, 20e6, 5);
        let conf = format!("[download]\npath = {}\nfree = 0\nmax = 180 Mbit\n", s.root.join("films").display());
        std::fs::write(s.root.join("torrserver.conf"), conf).unwrap();
        [h, other].iter().for_each(|h| s.e.close(*h, false).unwrap());
        s.d = Stand::run(&s.root, &s.e);
        s.d.lib.hold(other, "other", || Some(film())).unwrap();
        let again = s.d.lib.reader(other, 1).unwrap();
        s.ticks(2);
        s.settle();
        s.settle();
        assert_eq!(s.now(), "loading", "мешает свой предел, а не фильм");
        let mut s = Stand::loading("channel-own");
        s.speed(s.h, 20e6, 5);
        s.e.close(s.h, false).unwrap(); // пусть откроет сам сервер
        s.ticks(2);
        s.kept(|k| k.calm = false);
        let own = s.d.lib.reader(s.h, 1).unwrap();
        s.ticks(2);
        assert_eq!(s.now(), "loading", "смотрят её саму, и она качается");
        drop((player, again, own));
        s.ticks(1);
        assert_eq!(s.now(), "yields");
    }

    #[test]
    fn a_lost_film_stops_being_given() {
        let mut s = Stand::loading("lost");
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(3);
        assert_eq!(s.now(), "seeding");
        s.kept(|k| k.trouble = Some(ts_contract::KeepTrouble::Missing("x".into())));
        s.ticks(1);
        assert_eq!(s.now(), "blocked");
        s.first(|r| r.since = 1);
        s.ticks(1);
        assert_eq!(s.now(), "done");
    }

    #[test]
    fn a_broken_check_is_told() {
        let mut s = Stand::loading("check");
        s.first(|r| r.live.check = Check::Asked);
        s.ticks(1);
        assert_eq!(s.now(), "checking");
        s.kept(|k| k.trouble = Some(ts_contract::KeepTrouble::Missing("x".into())));
        s.ticks(1);
        assert_eq!(s.now(), "blocked");
        s.retry();
        s.ticks(3);
        assert_eq!(s.now(), "checking", "беда прошла — проверяем снова");
    }

    /// Готовое без `erase` остаётся, даже если докачалось только что; недокачанное стирается, даже если длина уже полная.
    #[test]
    fn only_finished_files_stay() {
        for how in ["remove", "remove, no space", "files", "restart", "restart, files"] {
            let mut s = Stand::loading("stay");
            let (a, b) = (s.file(0), s.file(1));
            fill(&a);
            fill(&b);
            s.kept(|k| k.files = vec![(LEN, true), (5, false)]);
            if how == "remove, no space" {
                s.kept(|k| k.trouble = Some(ts_contract::KeepTrouble::Full));
                s.ticks(1);
            }
            if how.starts_with("restart") {
                s.restart([true, false]);
                s.first(|r| r.state = State::Paused);
                s.ticks(1);
                assert_eq!(s.first(|r| r.live.have.clone()), [(LEN, true), (0, false)], "видно и без качалки");
            }
            if how.ends_with("files") {
                s.d.pick(s.h, &[2], None, false).unwrap();
                s.ticks(3);
                assert!(a.exists() && b.exists(), "{how}");
                s.d.remove(s.h, false, false).unwrap();
            } else {
                s.d.remove(s.h, false, false).unwrap();
            }
            assert!(a.exists() && !b.exists(), "{how}");
        }
    }

    /// Стираются только файлы раздачи: чужой рядом с ними остаётся, и папка вместе с ним.
    #[test]
    fn strangers_in_the_folder_stay() {
        let mut s = Stand::loading("strangers");
        let (a, b) = (s.file(0), s.file(1));
        let (near, top) = (a.with_file_name("notes.txt"), s.root.join("films/mine.mkv"));
        [&a, &b, &near, &top].into_iter().for_each(|p| fill(p));
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        assert_eq!(s.d.remove(s.h, true, false).unwrap(), [] as [PathBuf; 0]);
        assert!(!a.exists() && !b.exists() && near.exists() && top.exists());
    }

    /// «Удалить все раздачи»: стираются файлы раздач из списка и ничьи больше.
    #[test]
    fn everything_in_the_list_goes() {
        for erase in [false, true] {
            let mut s = Stand::loading(&format!("all{erase}"));
            assert_eq!(second(&mut s), "loading");
            let (a, b, mine) = (s.file(0), s.file(1), s.root.join("films/mine.mkv"));
            [&a, &b, &mine].into_iter().for_each(|p| fill(p));
            s.kept(|k| k.files = vec![(LEN, true), (5, false)]);
            s.ticks(1);
            // Скачивание, раздачу которого из списка уже удалили.
            let mut old = s.first(|r| r.clone());
            (old.hash, old.state) = ("b".repeat(40), State::Done);
            old.files.truncate(1);
            old.files[0].path = "mine.mkv".into();
            lock(&s.d.list).push(old);
            let out = s.d.remove_all(None, Some(&[s.h, other().hash]), erase, false);
            assert_eq!((out.closed.len(), out.kept.len(), out.stays.len()), (2, 0, 0));
            assert_eq!((a.exists(), b.exists(), mine.exists()), (!erase, false, true));
            assert!(s.d.lib.all().is_empty() && lock(&s.d.list).iter().map(|r| &r.hash[..]).eq(["b".repeat(40)]));
        }
    }

    /// Скачивание, начатое после вопроса, остаётся: о его файлах не спрашивали.
    #[test]
    fn a_later_download_is_not_erased() {
        let mut s = Stand::loading("all-later");
        assert_eq!(second(&mut s), "loading");
        let b = s.root.join("films").join("other");
        fill(&b);
        let out = s.d.remove_all(None, Some(&[s.h]), true, false);
        assert_eq!((out.closed, out.kept.len()), (vec![s.h], 1));
        assert!(b.exists() && lock(&s.d.list).len() == 1 && out.kept[0]["lost"] == false);
    }

    /// Просили стереть, а чей файл, не узнать: он остаётся и назван. Их может быть несколько.
    #[test]
    fn unknown_files_are_named() {
        let mut s = Stand::loading("unknown");
        let (a, b) = (s.file(0), s.file(1));
        [&a, &b].into_iter().for_each(|p| fill(p));
        s.restart([true, true]);
        s.first(|r| r.state = State::Paused);
        let _ = std::fs::remove_file(s.root.join("downloads").join(format!("{}.info", s.first(|r| r.name()))));
        let _ = std::fs::remove_file(s.root.join("downloads").join(format!("{}.map", s.first(|r| r.name()))));
        s.first(|r| (r.live.have.clear(), r.files.iter_mut().for_each(|f| f.ours = false)));
        let left = s.d.remove(s.h, true, false).unwrap();
        assert!(a.exists() && b.exists());
        assert_eq!(left, [a, b]);
    }

    /// Список скачиваний не прочитался: удалять нечего и отвечать «удалено» нельзя.
    #[test]
    fn an_unread_list_deletes_nothing() {
        let mut s = Stand::loading("all-unread");
        s.d = Arc::new(Downloads {
            lib: s.d.lib.clone(),
            conf: s.d.conf.clone(),
            dir: s.d.dir.clone(),
            list: Mutex::default(),
            known: s.d.known.clone(),
            unread: true,
        });
        let out = s.d.remove_all(None, None, true, false);
        assert_eq!((out.closed.len(), out.kept.len()), (0, 1));
    }

    /// Диск одной отключён: она остаётся, остальные удаляются. Потом её можно убрать только из списка.
    #[test]
    fn a_missing_disk_does_not_stop_the_others() {
        let mut s = Stand::loading("all-lost");
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        unplug(&s, true);
        s.e.add(other()).unwrap();
        for erase in [true, false] {
            let out = s.d.remove_all(None, None, true, false);
            assert_eq!((out.closed, out.kept.len()), (if erase { vec![other().hash] } else { vec![] }, 1));
            assert!(out.kept[0]["lost"] == true && out.kept[0]["hash"] == s.h.to_string());
            assert!(s.d.lib.all().len() == 1 && lock(&s.d.list).len() == 1);
        }
        s.e.add(other()).unwrap();
        let out = s.d.remove_all(Some(&[s.h]), None, false, true);
        assert_eq!((out.closed, out.kept.len()), (vec![s.h], 0));
        assert!(lock(&s.d.list).is_empty() && s.d.lib.all().iter().map(|(t, _)| t.hash).eq([other().hash]));
        plug(&s);
        assert!(s.root.join("films").read_dir().unwrap().next().is_some(), "файлы целы");
    }

    /// Приложения удаляют раздачу старым запросом и спросить не могут: ни файлов, ни скачивания он не касается.
    #[test]
    fn deleting_a_torrent_keeps_its_files() {
        let mut s = Stand::loading("old-rem");
        let (a, b) = (s.file(0), s.file(1));
        [&a, &b].into_iter().for_each(|p| fill(p));
        s.kept(|k| k.files = vec![(LEN, true), (5, false)]);
        s.ticks(1);
        s.d.lib.close(s.h, true).unwrap();
        s.ticks(2);
        assert!(a.exists() && b.exists() && lock(&s.d.list).len() == 1);
    }

    /// Описание пришло позже: сначала пишем список, потом заводим файлы.
    #[test]
    fn a_late_description_is_saved_first() {
        let mut s = Stand::new("late");
        s.e.add(Source { info: vec![], ..film() }).unwrap();
        s.d.add(s.h, "", &[]).unwrap();
        s.ticks(2);
        assert_eq!(s.now(), "info");
        s.e.add(film()).unwrap();
        s.ticks(3);
        assert!(lock(&s.e.0).seen.contains("a.mkv"));
        assert_eq!((s.now(), s.first(|r| r.title.clone())), ("loading", "film".into()));
    }

    /// Диск отключили; `empty` — на его месте осталась пустая папка.
    fn unplug(s: &Stand, empty: bool) {
        std::fs::rename(s.root.join("films"), s.root.join("away")).unwrap();
        if empty {
            std::fs::create_dir(s.root.join("films")).unwrap();
        }
    }

    fn plug(s: &Stand) {
        let _ = std::fs::remove_dir_all(s.root.join("films"));
        std::fs::rename(s.root.join("away"), s.root.join("films")).unwrap();
    }

    /// Другая раздача, из одного файла `other`.
    fn other() -> Source {
        let text = format!("d4:infod6:lengthi{LEN}e4:name5:other12:piece lengthi{LEN}e6:pieces20:{}ee", "y".repeat(20));
        ts_engine::torrent_file(text.as_bytes()).unwrap()
    }

    /// Диск отключён, стереть нечего и негде: «готово» было бы неправдой.
    #[test]
    fn nothing_is_removed_without_its_disk() {
        for (n, (empty, erase)) in [(false, false), (true, false), (false, true), (true, true)].into_iter().enumerate() {
            let mut s = Stand::loading(&format!("unplugged{n}"));
            let (a, b) = (s.file(0), s.file(1));
            fill(&a);
            // При `erase` файлы готовые, без него — один начат.
            s.kept(|k| k.files = vec![(LEN, true), if erase { (LEN, true) } else { (5, false) }]);
            fill(&b);
            s.ticks(1);
            s.d.change(s.h, |r| r.state = State::Paused).unwrap();
            s.restart([true, erase]);
            unplug(&s, empty);
            s.ticks(1);
            let r = s.d.remove(s.h, erase, false);
            assert_eq!(r.as_ref().err().map(|e| e.0), Some(409), "{empty} {erase} {r:?}");
            assert_eq!(lock(&s.d.list).len(), 1, "запись на месте");
            plug(&s);
            s.d.remove(s.h, erase, false).unwrap();
            assert!(a.exists() != erase && !b.exists(), "{empty} {erase}");
        }
        // Диск не вернётся: из списка убрать можно, файлов не трогаем.
        let mut s = Stand::loading("unplugged-forever");
        let a = s.file(0);
        fill(&a);
        s.ticks(1);
        unplug(&s, false);
        s.d.remove(s.h, true, true).unwrap();
        assert!(lock(&s.d.list).is_empty());
        plug(&s);
        assert!(a.exists());
        // Скачанное и так остаётся: диск для этого не нужен.
        let mut s = Stand::loading("unplugged-done");
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        unplug(&s, true);
        s.d.remove(s.h, false, false).unwrap();
    }

    /// Файл не стёрся — об этом сказано.
    #[test]
    fn a_file_that_stays_is_named() {
        let s = Stand::loading("stays");
        let a = s.file(0);
        std::fs::remove_file(&a).unwrap();
        std::fs::create_dir_all(a.join("x")).unwrap(); // папку как файл не стереть нигде
        assert_eq!(s.d.remove(s.h, false, false).unwrap(), [a]);
        assert!(lock(&s.d.list).is_empty());
    }

    /// Папка есть, а диска на её месте нет: ни новый набор, ни следующая раздача туда писать не начинают.
    #[test]
    fn nothing_starts_in_place_of_the_disk() {
        let mut s = Stand::loading("mount");
        s.ticks(1);
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        unplug(&s, true);
        let r = s.d.pick(s.h, &[2], None, false);
        assert_eq!(r.as_ref().err().map(|e| e.0), Some(409), "{r:?}");
        assert_eq!(s.first(|r| r.files.len()), 2);
        s.e.add(other()).unwrap();
        s.d.add(other().hash, "other", &[]).unwrap();
        let second = |s: &Stand| lock(&s.d.list)[1].now();
        s.ticks(3);
        assert_eq!(second(&s), "blocked");
        assert_eq!(std::fs::read_dir(s.root.join("films")).unwrap().count(), 0, "на системный диск не пишем");
        // Её открыл плеер.
        assert!(!lock(&s.d.known).contains_key(&other().hash));
        plug(&s);
        lock(&s.d.list)[1].live.again = Some(Instant::now());
        s.ticks(3);
        assert_eq!(second(&s), "loading");
        assert!(lock(&s.d.known).contains_key(&other().hash));
    }

    /// Докачанное унесли из папки, рядом ничего не начато: это не отключённый диск.
    #[test]
    fn moved_films_do_not_stop_the_next_one() {
        let mut s = Stand::loading("moved");
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        std::fs::remove_dir_all(s.file(0).parent().unwrap()).unwrap();
        s.e.add(other()).unwrap();
        s.d.add(other().hash, "other", &[]).unwrap();
        s.ticks(3);
        assert_eq!(lock(&s.d.list)[1].now(), "loading");
    }

    #[test]
    fn a_busy_name_is_told_as_it_is_on_the_disk() {
        let s = Stand::new("busy");
        s.e.add(film()).unwrap();
        let dir = s.root.join("films/film");
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.mkv.part", "a.mkv"] {
            fill(&dir.join(name));
            let (_, why) = s.d.add(s.h, "film", &[]).unwrap_err();
            let told = PathBuf::from(why.strip_prefix(EXISTS).unwrap());
            assert!(told.ends_with(name) && told.exists(), "{why}");
        }
    }

    /// Проверка нашла порчу, потом перезапуск без диска: «Продолжить» не делает раздачу скачанной.
    #[test]
    fn a_spoiled_film_is_loaded_after_all() {
        let mut s = Stand::loading("spoiled");
        [s.file(0), s.file(1)].iter().for_each(|f| fill(f));
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        assert_eq!(s.first(|r| r.state), State::Seed);
        s.first(|r| r.since = 1); // раздавать уже хватит
        s.kept(|k| k.files = vec![(0, true), (LEN, true)]);
        s.first(|r| r.state = State::Paused);
        s.d.change(s.h, |_| ()).unwrap();
        s.restart([false, true]);
        unplug(&s, false);
        s.ticks(1);
        s.d.change(s.h, Record::resume).unwrap();
        s.ticks(3);
        assert_eq!(s.now(), "blocked");
        plug(&s);
        s.retry();
        s.ticks(3);
        assert_eq!(s.now(), "loading");
    }

    /// Целая раздача после «Продолжить» места на диске не просит, даже если что скачано, ещё не посмотрели.
    #[test]
    fn a_whole_film_needs_no_space() {
        let mut s = Stand::loading("whole");
        [s.file(0), s.file(1)].iter().for_each(|f| fill(f));
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        let conf = format!("[download]\npath = {}\nfree = 100000 GB\n", s.root.join("films").display());
        std::fs::write(s.root.join("torrserver.conf"), conf).unwrap();
        s.restart([true, true]);
        s.d.change(s.h, Record::resume).unwrap();
        s.ticks(1);
        assert_ne!(s.now(), "blocked");
    }

    /// Вторая раздача в той же папке, ещё не начатая.
    fn second(s: &mut Stand) -> &'static str {
        s.e.add(other()).unwrap();
        s.d.add(other().hash, "other", &[]).unwrap();
        s.ticks(3);
        lock(&s.d.list)[1].now()
    }

    /// Диск на месте, хотя чего-то в папке нет: человек унёс готовое или стёр начатое. Новые раздачи не ждут.
    #[test]
    fn a_missing_file_is_not_always_a_missing_disk() {
        let mut s = Stand::loading("moved-paused");
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        std::fs::remove_dir_all(s.file(0).parent().unwrap()).unwrap();
        assert_eq!(second(&mut s), "loading", "унесли скачанное, оно на паузе");
        let mut s = Stand::loading("erased-by-hand");
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        std::fs::remove_dir_all(s.file(0).parent().unwrap()).unwrap();
        // Рядом лежит скачанный фильм третьей раздачи.
        let mut near = s.first(|r| r.clone());
        (near.hash, near.state) = ("a".repeat(40), State::Done);
        near.files.truncate(1);
        (near.files[0].path, near.files[0].ours) = ("near.mkv".into(), true);
        fill(&s.root.join("films/near.mkv"));
        assert_eq!(second(&mut s), "blocked");
        lock(&s.d.list).push(near);
        lock(&s.d.list)[1].live.again = Some(Instant::now());
        s.ticks(3);
        assert_eq!(lock(&s.d.list)[1].now(), "loading", "готовый рядом — значит, диск на месте");
        // Готовые унесли, вместо них выбрали другой файл.
        let mut s = Stand::new("moved-swap");
        s.e.add(film()).unwrap();
        s.d.add(s.h, "film", &[1]).unwrap();
        s.ticks(3);
        s.kept(|k| k.files = vec![(LEN, true)]);
        s.ticks(2);
        std::fs::remove_dir_all(s.file(0).parent().unwrap()).unwrap();
        s.d.pick(s.h, &[2], None, false).unwrap();
    }

    /// О раздаче забыли, а диска всё нет: остальные из той же папки сами на системный диск не пойдут.
    #[test]
    fn forgetting_one_does_not_start_the_next() {
        let mut s = Stand::loading("forget");
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        unplug(&s, true);
        assert_eq!(second(&mut s), "blocked");
        s.d.remove(s.h, false, true).unwrap();
        s.first(|r| r.live.again = None);
        s.ticks(3);
        assert_eq!(s.now(), "paused");
        assert_eq!(std::fs::read_dir(s.root.join("films")).unwrap().count(), 0);
    }

    /// Раздачу никто не открывает, а по карте видно, что она цела или, наоборот, испорчена.
    #[test]
    fn a_closed_torrent_is_judged_by_its_map() {
        for (n, (map, state, want)) in
            [([true, true], State::Queue, State::Seed), ([false, true], State::Done, State::Queue)].into_iter().enumerate()
        {
            let mut s = Stand::loading(&format!("judged{n}"));
            [s.file(0), s.file(1)].iter().for_each(|f| fill(f));
            s.kept(|k| k.files = vec![(LEN, true); 2]);
            s.ticks(2);
            s.d.change(s.h, |r| r.state = state).unwrap();
            let conf = format!("[download]\npath = {}\nfree = 0\nseeds = 1\nactive = 1\n", s.root.join("films").display());
            std::fs::write(s.root.join("torrserver.conf"), conf).unwrap();
            s.restart(map);
            // Место занято другой.
            let mut busy = records("q", Instant::now()).remove(0);
            busy.hash = "b".repeat(40);
            busy.folder = s.root.join("films");
            lock(&s.d.list).insert(0, busy);
            s.ticks(1);
            assert_eq!(lock(&s.d.list)[1].state, want);
        }
        // Готовый файл унесли — это не порча, заново не качаем.
        let mut s = Stand::loading("judged-moved");
        [s.file(0), s.file(1)].iter().for_each(|f| fill(f));
        s.kept(|k| k.files = vec![(LEN, true); 2]);
        s.ticks(2);
        s.d.change(s.h, |r| r.state = State::Done).unwrap();
        std::fs::remove_file(s.file(0)).unwrap();
        s.restart([true, true]);
        s.ticks(2);
        assert_eq!(s.now(), "done");
    }

    /// То же с раздачей, у которой ещё нет описания: придёт — на системный диск она не пойдёт.
    #[test]
    fn a_link_does_not_start_in_place_of_the_disk() {
        let mut s = Stand::loading("forget-link");
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        unplug(&s, true);
        s.e.add(Source { info: vec![], ..other() }).unwrap();
        s.d.add(other().hash, "other", &[]).unwrap();
        s.ticks(2);
        s.d.remove(s.h, false, true).unwrap();
        s.e.add(other()).unwrap();
        s.ticks(3);
        assert_eq!((s.now(), s.first(|r| r.files.len())), ("paused", 1));
        assert_eq!(std::fs::read_dir(s.root.join("films")).unwrap().count(), 0);
        s.d.change(s.h_of(0), Record::resume).unwrap();
        s.ticks(3);
        assert_eq!(s.now(), "loading", "человек продолжил сам");
    }

    /// Снять готовый файл и стереть его без диска нельзя: ответ «готово» был бы неправдой.
    #[test]
    fn a_ready_file_is_not_erased_without_its_disk() {
        let mut s = Stand::new("erase-pick");
        s.e.add(film()).unwrap();
        s.d.add(s.h, "film", &[1]).unwrap();
        s.ticks(3);
        s.kept(|k| k.files = vec![(LEN, true)]);
        s.ticks(2);
        unplug(&s, true);
        assert_eq!(s.d.pick(s.h, &[2], None, true).unwrap_err().0, 409);
    }

    /// Раздача на паузе ещё ничего не завела: снятый файл можно вернуть сразу.
    #[test]
    fn a_file_that_never_began_is_dropped_at_once() {
        let mut s = Stand::new("never");
        s.e.add(film()).unwrap();
        s.d.add(s.h, "film", &[]).unwrap();
        s.d.change(s.h, |r| r.state = State::Paused).unwrap();
        s.restart([false, false]);
        std::fs::remove_file(s.root.join("downloads").join(format!("{}.map", s.first(|r| r.name())))).unwrap();
        s.ticks(2);
        s.d.pick(s.h, &[1], None, false).unwrap();
        s.ticks(2);
        assert_eq!(s.now(), "paused");
        s.d.pick(s.h, &[1, 2], None, false).unwrap();
    }
}
