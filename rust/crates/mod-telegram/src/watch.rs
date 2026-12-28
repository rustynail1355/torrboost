//! Сообщения, которые бот обновляет сам: состояние раздачи и «змейка» кэша.

use crate::api::{Keys, User, key};
use crate::bot::{Bot, Done, Talk};
use crate::config::Right;
use crate::show;
use crate::text::{Lang, cut, escape, size};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::{Hash, Phase, Torrent};
use ts_module::Card;

/// Сколько сообщение обновляется само.
const LIFE: Duration = Duration::from_secs(120);
const STATUS: Duration = Duration::from_secs(5);
const SNAKE: Duration = Duration::from_secs(2);
/// Обновляемых сообщений сразу; самое старое уступает место и просто замирает.
const TOGETHER: usize = 16;
/// Правки одного чата идут не чаще: Telegram считает их вместе, в группе — до двадцати в минуту.
const GAP: Duration = Duration::from_secs(1);
const GROUP_GAP: Duration = Duration::from_secs(3);
/// Столько ждём, пока закончится правка сообщения, под которым нажали кнопку.
const BUSY: Duration = Duration::from_secs(3);
const TICK: Duration = Duration::from_millis(100);
const TITLE: usize = 55;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Status,
    Snake { cols: usize, rows: usize },
}

/// Сообщение, которое обновляется.
pub struct Item {
    chat: i64,
    id: i64,
    user: User,
    lang: Lang,
    kind: Kind,
    hash: Hash,
    /// С какого куска нарисована змейка: окно едет за плеером, а не прыгает.
    from: usize,
    shown: String,
    next: Instant,
    until: Instant,
}

#[derive(Default)]
struct State {
    all: Vec<Item>,
    /// Что обновляется прямо сейчас: из `all` оно на это время вынуто.
    now: Option<(i64, i64)>,
    running: bool,
}

#[derive(Default)]
pub struct Watch(Mutex<State>);

impl Watch {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn running(&self) -> bool {
        self.lock().running
    }

    /// `true` — обновлять некому, и этим займётся тот, кто спросил.
    pub fn claim(&self) -> bool {
        let mut s = self.lock();
        let free = !s.running && !s.all.is_empty();
        s.running |= free;
        free
    }

    fn add(&self, item: Item) {
        let mut s = self.lock();
        if s.all.len() >= TOGETHER
            && let Some(i) = (0..s.all.len()).min_by_key(|i| s.all[*i].until)
        {
            s.all.remove(i);
        }
        s.all.push(item);
    }

    /// Перестаёт обновлять сообщение. Если оно обновляется сейчас, ждёт конца: иначе новый вид лёг бы
    /// поверх «остановлено».
    fn stop(&self, bot: &Bot, chat: i64, id: i64) -> Option<Item> {
        let until = Instant::now() + BUSY;
        loop {
            let mut s = self.lock();
            if let Some(i) = s.all.iter().position(|x| (x.chat, x.id) == (chat, id)) {
                return Some(s.all.remove(i));
            }
            if s.now != Some((chat, id)) {
                return None;
            }
            if Instant::now() > until {
                s.now = None; // не дождались: `keep` его уже не вернёт
                return None;
            }
            drop(s);
            if !bot.api.sleep(TICK) {
                return None;
            }
        }
    }
}

/// Освобождает место и тогда, когда обновление упало.
struct Running<'a>(&'a Watch);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        (s.running, s.now) = (false, None);
    }
}

/// Обновляет, пока есть что. Вызывать после `claim`.
pub fn keep(bot: &Bot) {
    let running = Running(&bot.watch);
    loop {
        let wait = {
            let mut s = bot.watch.lock();
            let Some(i) = (0..s.all.len()).min_by_key(|i| s.all[*i].next) else {
                // Под тем же замком: добавленное следом увидит, что обновлять некому.
                s.running = false;
                std::mem::forget(running);
                return;
            };
            let wait = s.all[i].next.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                let item = s.all.remove(i);
                s.now = Some((item.chat, item.id));
                drop(s);
                let chat = item.chat;
                let (left, pause) = refresh(bot, item);
                let mut s = bot.watch.lock();
                // Пусто — пока обновляли, нажали «Стоп».
                if s.now.take().is_some() {
                    s.all.extend(left);
                }
                let free = Instant::now() + pause;
                s.all.iter_mut().filter(|x| x.chat == chat).for_each(|x| x.next = x.next.max(free));
            }
            wait
        };
        // Недолго: за это время могли добавить то, что обновлять раньше.
        if !bot.api.sleep(wait.min(TICK * 5)) {
            return;
        }
    }
}

/// Что обновлять дальше и сколько этот чат не трогать.
fn refresh(bot: &Bot, mut x: Item) -> (Option<Item>, Duration) {
    // Человека вычеркнули из `WhiteIds`.
    if bot.right(x.user.id) != Right::All {
        return (None, Duration::ZERO);
    }
    let gap = if x.chat < 0 { GROUP_GAP } else { GAP };
    x.next = Instant::now() + pause(x.kind, x.chat);
    let user = x.user.clone();
    let t = bot.talk(&user, x.chat, x.lang);
    let last = Instant::now() >= x.until;
    let text = view(&t, x.kind, x.hash, &mut x.from);
    let gone = text.is_none();
    let mut text = text.unwrap_or_else(|| format!("<code>{}</code>\n\n{}", x.hash, t.tr("status_torrent_gone")));
    if last && !gone {
        let _ = write!(text, "\n\n{}", t.tr("status_auto_ended"));
    }
    let end = last || gone;
    if text != x.shown || end {
        match t.edit_once(x.id, &text, keys(&t, x.kind, x.hash, !end)) {
            Err(e) if e.code == 429 => return (Some(x), Duration::from_secs(e.wait())),
            // Сообщение удалили или бота выгнали. Обрыв связи — не повод бросать.
            Err(e) if (400..429).contains(&e.code) => return (None, gap),
            Err(_) => {}
            Ok(()) => x.shown = text,
        }
    }
    ((!end).then_some(x), gap)
}

/// В группу Telegram пускает до двадцати сообщений в минуту.
fn pause(kind: Kind, chat: i64) -> Duration {
    if kind == Kind::Status || chat < 0 { STATUS } else { SNAKE }
}

fn keys(t: &Talk, kind: Kind, hash: Hash, active: bool) -> Keys {
    let (again, stop, data) = match kind {
        Kind::Status => ("fstatusrefresh", "fstatusstop", hash.to_string()),
        Kind::Snake { cols, rows } => ("fsnakerefresh", "fsnakestop", format!("{hash}|{cols}|{rows}")),
    };
    match active {
        true => vec![vec![key("🔄", again, &data), key(t.tr("status_stop_btn"), stop, &data)]],
        false => vec![vec![key(t.tr("status_refresh_btn"), again, &data)]],
    }
}

/// `None` — раздачи нет или, для змейки, она закрыта.
fn view(t: &Talk, kind: Kind, hash: Hash, from: &mut usize) -> Option<String> {
    let (x, c) = t.known(hash)?;
    match kind {
        Kind::Status => Some(status(t, &x, &c)),
        Kind::Snake { cols, rows } => Some(snake(t, &show::title(&x, &c), &cache(t, hash)?, hash, (cols, rows), from)),
    }
}

/// Показывает и дальше обновляет.
fn start(t: &Talk, kind: Kind, hash: Hash, mut from: usize) -> Done {
    let Some(text) = view(t, kind, hash, &mut from) else {
        return t.send(&crate::text::fill(t.tr("cache_unavailable"), &[&hash.to_string()]));
    };
    let id = t.send_keys(&text, keys(t, kind, hash, true))?;
    let (chat, now) = (t.chat(), Instant::now());
    let next = now + pause(kind, chat);
    t.bot.watch.add(Item { chat, id, user: t.user.clone(), lang: t.lang, kind, hash, from, shown: text, next, until: now + LIFE });
    Ok(())
}

pub fn status_command(t: &Talk, args: &[&str]) -> Done {
    if t.shelf().is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    match t.resolve(args.first().copied().unwrap_or_default()) {
        Some(h) if t.known(h).is_none() => t.lost(h),
        Some(h) => status_button(t, h),
        None => all(t, 0),
    }
}

/// Состояние видно сразу, даже если у раздачи ещё нет описания: тогда и важно, есть ли у неё пиры.
pub fn status_button(t: &Talk, hash: Hash) -> Done {
    if t.known(hash).is_none() {
        t.pop(t.tr("torrent_not_found"));
        return Ok(());
    }
    t.pop("");
    t.bot.core.open(hash, Duration::ZERO);
    start(t, Kind::Status, hash, 0)
}

const PAGE: usize = 5;

/// Состояние всех раздач, постранично. Само не обновляется.
pub fn all(t: &Talk, page: usize) -> Done {
    let all = t.shelf();
    if all.is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    let (page, pages, here) = show::part(all.len(), PAGE, page);
    let text: Vec<_> = all[here].iter().map(|(x, c)| status(t, x, c)).collect();
    t.send_keys(&text.join("\n\n"), vec![show::arrows(page, pages, "fstatusall", "fstatusallrefresh", "")]).map(drop)
}

pub fn snake_command(t: &Talk, args: &[&str]) -> Done {
    let Some(hash) = args.first().and_then(|a| t.resolve(a)) else { return t.send(t.tr("snake_usage")) };
    if t.with_files(hash)?.is_none() {
        return Ok(());
    }
    // Раздача из базы закрыта, и кэша у неё ещё нет.
    t.open(hash, Instant::now() + LIFE / 4);
    start(t, shape(&args[1..]), hash, 0)
}

/// Колонки и строки, 20×3, если не сказано или сказано неверно.
fn shape(args: &[&str]) -> Kind {
    let n = |i: usize, max, usual| args.get(i).and_then(|a| a.parse().ok()).filter(|n| (1..=max).contains(n)).unwrap_or(usual);
    Kind::Snake { cols: n(0, 50, 20), rows: n(1, 15, 3) }
}

fn kind(size: Option<&[&str]>) -> Kind {
    size.map_or(Kind::Status, shape)
}

/// «Обновить»: новое сообщение вместо старого. `size` — у змейки.
pub fn again_button(t: &Talk, hash: Hash, size: Option<&[&str]>) -> Done {
    if t.known(hash).is_none() {
        t.pop(t.tr("torrent_not_found"));
        return Ok(());
    }
    t.pop("");
    let old = t.pressed_message().and_then(|id| t.bot.watch.stop(t.bot, t.chat(), id));
    t.delete_pressed();
    match size {
        None => t.bot.core.open(hash, Duration::ZERO),
        Some(_) => t.open(hash, Instant::now() + STATUS), // без описания змейки нет
    };
    start(t, kind(size), hash, old.map_or(0, |o| o.from))
}

pub fn stop_button(t: &Talk, hash: Hash, size: Option<&[&str]>) -> Done {
    let Some(id) = t.pressed_message() else { return Ok(()) };
    let mut from = t.bot.watch.stop(t.bot, t.chat(), id).map_or(0, |o| o.from);
    let kind = kind(size);
    let text = view(t, kind, hash, &mut from).unwrap_or_else(|| format!("<code>{hash}</code>"));
    let r = t.edit(id, &format!("{text}\n\n{}", t.tr("status_stopped")), keys(t, kind, hash, false));
    t.pop("🛑");
    r
}

fn status(t: &Talk, x: &Torrent, c: &Card) -> String {
    let n = &x.stats;
    let what = match x.phase {
        Phase::GettingInfo => "Torrent getting info",
        Phase::Working if n.preload_size > 0 => "Torrent preload",
        Phase::Working => "Torrent working",
        Phase::Closed if t.bot.core.stored(x.hash) => "Torrent in db",
        Phase::Closed => "Torrent closed",
    };
    let mut s =
        format!("<b>{}</b>\n{}: {what}\n{}: {}", escape(&show::title(x, c)), t.tr("status_label"), t.tr("status_size"), size(x.size));
    if let Some(c) = (x.phase == Phase::Working).then(|| cache(t, x.hash)).flatten() {
        let _ = write!(s, " | {}: {} / {}", t.tr("status_cache"), size(c.filled), size(c.capacity));
        let _ = write!(s, " · {} {}", c.readers.len(), t.tr("status_streams"));
    }
    let (down, up) = (speed(t, n.down_speed), speed(t, n.up_speed));
    let _ = writeln!(s, "\n{}: {down} | {}: {up}", t.tr("status_download"), t.tr("status_upload"));
    let _ = writeln!(s, "{}: {} {}, {} {}", t.tr("stats_peers"), n.peers_active, t.tr("stats_active"), n.seeders, t.tr("stats_seeds"));
    let _ = write!(s, "<code>{}</code>", x.hash);
    s
}

/// Скорость в битах, как на странице.
fn speed(t: &Talk, bytes: f64) -> String {
    let (n, unit) = bits(bytes);
    format!("{n:.0} {}", t.tr(unit))
}

fn bits(bytes: f64) -> (f64, &'static str) {
    const UNITS: [&str; 5] = ["speed_bps", "speed_kbps", "speed_Mbps", "speed_Gbps", "speed_Tbps"];
    let (mut n, mut i) = (bytes.max(0.) * 8., 0);
    while n >= 1000. && i + 1 < UNITS.len() {
        (n, i) = (n / 1000., i + 1);
    }
    (n, UNITS[i])
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Cache {
    capacity: u64,
    filled: u64,
    pieces_length: u64,
    pieces_count: usize,
    pieces: BTreeMap<usize, Piece>,
    readers: Vec<Reader>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Piece {
    size: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reader {
    start: usize,
    end: usize,
    reader: usize,
}

/// `None` — раздача закрыта или ещё не знает своих файлов.
fn cache(t: &Talk, hash: Hash) -> Option<Cache> {
    let v = t.bot.post("/cache", json!({ "action": "get", "hash": hash.to_string() })).ok()?;
    if v["Hash"].is_string() { serde_json::from_value(v).ok() } else { None }
}

/// Какие куски показать: `всего` клеток хватает не на всю раздачу, поэтому окно размером с кэш стоит у
/// плеера и сдвигается, когда он прошёл три четверти.
fn window(c: &Cache, cells: usize, from: &mut usize) -> (usize, usize) {
    let all = c.pieces_count;
    let len = c.capacity.checked_div(c.pieces_length).map_or(cells * 2, |n| n as usize).max(cells);
    if let Some(first) = c.readers.iter().map(|r| r.reader).min() {
        if *from == 0 || first < *from {
            *from = first;
        } else if first >= *from + len * 3 / 4 {
            *from = first.saturating_sub(len / 5);
        }
        let start = (*from).min(all.saturating_sub(len));
        return (start, all.min(start + len));
    }
    let have = || c.pieces.iter().filter(|(i, p)| **i < all && p.size > 0).map(|(i, _)| *i);
    match (have().next(), have().next_back()) {
        (Some(a), Some(b)) => (a, (b + 1).min(a + len)),
        _ => (0, all),
    }
}

/// Клетки змейкой: чётные строки слева направо, нечётные обратно.
fn cells(c: &Cache, (from, to): (usize, usize), cols: usize, rows: usize) -> String {
    let have: HashSet<usize> = c.pieces.iter().filter(|(_, p)| p.size > 0).map(|(i, _)| *i).collect();
    let per = (to - from).div_ceil(cols * rows).max(1);
    let cell = |i: usize| {
        let a = from + i * per;
        let b = to.min(a + per);
        if c.readers.iter().any(|r| (a..b).contains(&r.reader)) {
            "🔵"
        } else if (a..b).any(|p| have.contains(&p)) {
            "🟩"
        } else if a < b && c.readers.iter().any(|r| r.start < b && r.end > a) {
            "🟦"
        } else {
            "⬜"
        }
    };
    let mut s = String::new();
    for r in 0..rows {
        for i in 0..cols {
            s += cell(r * cols + if r % 2 == 0 { i } else { cols - 1 - i });
        }
        s.push('\n');
    }
    s
}

fn snake(t: &Talk, title: &str, c: &Cache, hash: Hash, (cols, rows): (usize, usize), from: &mut usize) -> String {
    let mut s = format!("📊 <b>{}</b>\n", escape(&cut(title, TITLE)));
    let _ = write!(s, "{}: {} / {}", t.tr("snake_cache"), size(c.filled), size(c.capacity));
    let hash = &hash.to_string()[..8];
    if c.pieces_count == 0 {
        return format!("{s}\n{} <code>{hash}</code>", t.tr("snake_no_data"));
    }
    if c.readers.len() > 1 {
        let _ = write!(s, " · {} {}", c.readers.len(), t.tr("status_streams"));
    }
    let (a, b) = window(c, cols * rows, from);
    if b - a < c.pieces_count {
        let _ = write!(s, " · {} {}-{b}", t.tr("snake_pieces"), a + 1);
    }
    format!("{s}\n{}{} <code>{hash}</code>", cells(c, (a, b), cols, rows), t.tr("snake_legend"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(count: usize, capacity: u64, have: &[usize], readers: &[(usize, usize, usize)]) -> Cache {
        let pieces = have.iter().map(|i| (*i, Piece { size: 1 })).collect();
        let readers = readers.iter().map(|&(start, end, reader)| Reader { start, end, reader }).collect();
        Cache { capacity, filled: 0, pieces_length: 1, pieces_count: count, pieces, readers }
    }

    #[test]
    fn window_follows_the_player() {
        let at = |reader, from: &mut usize| window(&cache(1000, 100, &[], &[(0, 0, reader)]), 60, from);
        let mut from = 0;
        assert_eq!(at(50, &mut from), (50, 150));
        assert_eq!(at(124, &mut from), (50, 150));
        assert_eq!(at(125, &mut from), (105, 205));
        assert_eq!(at(10, &mut from), (10, 110));
        assert_eq!(at(999, &mut from), (900, 1000));
        // плеера нет: то, что лежит в кэше, а пусто — вся раздача
        assert_eq!(window(&cache(1000, 100, &[7, 20], &[]), 60, &mut 0), (7, 21));
        assert_eq!(window(&cache(1000, 100, &[7, 900], &[]), 60, &mut 0), (7, 107));
        assert_eq!(window(&cache(1000, 100, &[], &[]), 60, &mut 0), (0, 1000));
        // раздача меньше кэша, кэш выключен, кусок без длины
        assert_eq!(window(&cache(5, 100, &[], &[(0, 5, 4)]), 60, &mut 0), (0, 5));
        assert_eq!(window(&Cache { pieces_length: 0, ..cache(500, 0, &[], &[(0, 5, 4)]) }, 60, &mut 0), (4, 124));
    }

    #[test]
    fn snake_turns() {
        let c = cache(6, 6, &[0, 1, 3], &[(1, 5, 1)]);
        assert_eq!(cells(&c, (0, 6), 3, 2), "🟩🔵🟦\n⬜🟦🟩\n");
        assert_eq!(cells(&c, (0, 6), 2, 1), "🔵🟩\n");
        assert_eq!(cells(&c, (0, 6), 4, 2), "🟩🔵🟦🟩\n⬜⬜⬜🟦\n");
    }

    #[test]
    fn sizes_and_speeds() {
        assert_eq!(shape(&["50", "15"]), Kind::Snake { cols: 50, rows: 15 });
        assert_eq!(shape(&["51", "0"]), Kind::Snake { cols: 20, rows: 3 });
        assert_eq!((bits(0.), bits(-1.)), ((0., "speed_bps"), (0., "speed_bps")));
        assert_eq!((bits(125.), bits(125e4), bits(125e15).1), ((1., "speed_kbps"), (10., "speed_Mbps"), "speed_Tbps"));
    }
}
