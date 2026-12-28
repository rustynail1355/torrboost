//! Отправка файлов раздачи в чат: очередь и один поток, который шлёт их по одному.

use crate::api::{Keys, User, key};
use crate::bot::{Bot, Done, Talk, mark};
use crate::config::Right;
use crate::show;
use crate::text::{Lang, cut, escape, fill, size};
use std::collections::VecDeque;
use std::fmt::Write;
use std::io::{self, ErrorKind, Read};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::{Chunk, Hash, Reader, Torrent};

const QUEUE: usize = 50;
/// Скольким ждущим говорим их новый номер: на каждого уходит запрос.
const TOLD: usize = 10;
const TRIES: u32 = 5;
/// Как часто показывать, сколько отправлено.
const SHOW: Duration = Duration::from_secs(3);
/// В группу Telegram пускает до двадцати сообщений в минуту, и правки тоже считает.
const GROUP_SHOW: Duration = Duration::from_secs(6);
/// Столько ждём пиров, которые ничего не дают: дальше очередь идёт без этого файла.
const PEERS: Duration = Duration::from_secs(600);
/// То же для файла, перед которым раздача уже не дала предыдущий. Не дала и этот — остальные не пробуем.
const NEXT: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(500);
const TITLE: usize = 200;
/// Сколько имён негодных файлов назвать в одном сообщении.
const NAMES: usize = 10;

struct Job {
    id: String,
    user: User,
    chat: i64,
    topic: i64,
    lang: Lang,
    hash: Hash,
    /// Номера файлов, оба входят.
    from: usize,
    to: usize,
    message: i64,
    off: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    wait: VecDeque<Job>,
    now: Option<(String, Hash, Arc<AtomicBool>)>,
    running: bool,
}

#[derive(Default)]
pub struct Uploads(Mutex<State>);

impl Uploads {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn running(&self) -> bool {
        self.lock().running
    }

    /// `true` — отправлять некому, и этим займётся тот, кто спросил.
    pub fn claim(&self) -> bool {
        let mut s = self.lock();
        let free = !s.running && !s.wait.is_empty();
        s.running |= free;
        free
    }
}

/// Освобождает место и тогда, когда отправка упала.
struct Running<'a>(&'a Uploads);

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut s = self.0.lock();
        (s.running, s.now) = (false, None);
    }
}

/// Отправляет, пока очередь не кончится. Вызывать после `claim`.
pub fn keep(bot: &Bot) {
    let running = Running(&bot.uploads);
    while !bot.api.stopped() {
        let (job, told) = {
            let mut s = bot.uploads.lock();
            s.now = None;
            let Some(job) = s.wait.pop_front() else {
                // Под тем же замком: добавленное следом увидит, что отправлять некому.
                s.running = false;
                std::mem::forget(running);
                return;
            };
            s.now = Some((job.id.clone(), job.hash, job.off.clone()));
            let told: Vec<_> = s.wait.iter().take(TOLD).map(|j| (j.user.clone(), j.chat, j.lang, j.message, j.id.clone())).collect();
            (job, told)
        };
        for (i, (user, chat, lang, message, id)) in told.iter().enumerate() {
            if job.off.load(Acquire) || bot.api.stopped() {
                break;
            }
            let t = bot.talk(user, *chat, *lang);
            let _ = t.edit_once(*message, &fill(t.tr("upload_queue_pos"), &[&(i + 1).to_string()]), cancel_key(&t, id));
        }
        work(bot, &job);
    }
}

fn cancel_key(t: &Talk, id: &str) -> Keys {
    vec![vec![key(t.tr("upload_cancel"), "cancel", id)]]
}

/// Ставит в очередь файлы с `from` по `to`.
pub fn add(t: &Talk, hash: Hash, from: usize, to: usize) -> Done {
    if t.known(hash).is_none() {
        t.pop(t.tr("torrent_not_found"));
        return Ok(());
    }
    t.pop("");
    let full = fill(t.tr("upload_queue_full"), &[&QUEUE.to_string()]);
    if t.bot.uploads.lock().wait.len() >= QUEUE {
        return t.send(&full);
    }
    let id = mark();
    let message = t.send_keys(&fill(t.tr("upload_connecting"), &[&hash.to_string()]), cancel_key(t, &id))?;
    let (from, to) = (from.min(to).max(1), from.max(to));
    let job = Job { id, user: t.user.clone(), chat: t.chat(), topic: t.topic, lang: t.lang, hash, from, to, message, off: Arc::default() };
    {
        let mut s = t.bot.uploads.lock();
        // Пока отправляли сообщение, последнее место могли занять.
        if s.wait.len() < QUEUE {
            s.wait.push_back(job);
            return Ok(());
        }
    }
    t.edit(message, &full, vec![])
}

/// Ответ `2-12` на сообщение со списком файлов.
pub fn range(text: &str) -> Option<(usize, usize)> {
    let (a, b) = text.split_once('-')?;
    let n = |s: &str| s.trim().parse().ok().filter(|n| (1..1_000_000).contains(n));
    Some((n(a)?, n(b)?))
}

pub fn cancel(t: &Talk, id: &str) -> Done {
    let (waited, sent) = {
        let mut s = t.bot.uploads.lock();
        let i = s.wait.iter().position(|j| j.id == id);
        (i.and_then(|i| s.wait.remove(i)), s.now.as_ref().filter(|n| n.0 == id).map(|n| n.2.clone()))
    };
    if waited.is_some() {
        t.pop(t.tr("canceled"));
        t.delete_pressed();
    } else if let Some(off) = sent {
        off.store(true, Release);
        t.pop(t.tr("upload_stopping"));
    } else {
        t.pop(t.tr("old_question"));
    }
    Ok(())
}

pub fn queue(t: &Talk) -> Done {
    let (now, wait) = {
        let s = t.bot.uploads.lock();
        (s.now.as_ref().map(|n| n.1), s.wait.iter().map(|j| j.hash).collect::<Vec<_>>())
    };
    let list = |name, all: &[Hash]| {
        let rows: Vec<_> = all.iter().enumerate().map(|(i, h)| format!("#{}: <code>{h}</code>", i + 1)).collect();
        format!("{}:\n{}", t.tr(name), rows.join("\n"))
    };
    let mut parts = vec![];
    if let Some(h) = now {
        parts.push(list("upload_working", &[h]));
    }
    if !wait.is_empty() {
        parts.push(list("upload_in_queue", &wait));
    }
    t.send(&if parts.is_empty() { t.tr("queue_empty").into() } else { parts.join("\n\n") })
}

/// Ждёт раздачу с её файлами. `Err` — почему не вышло, название текста.
fn opened(t: &Talk, job: &Job, wait: Duration) -> Result<Torrent, &'static str> {
    let until = Instant::now() + wait;
    loop {
        if t.known(job.hash).is_none() {
            return Err("torrent_not_found");
        }
        if let Some(x) = t.bot.core.open(job.hash, TICK).filter(|x| !x.files.is_empty()) {
            return Ok(x);
        }
        // Пауза — потому что без качалки `open` отвечает сразу.
        if job.off.load(Acquire) || Instant::now() > until || !t.bot.api.sleep(TICK / 5) {
            return Err("no_files");
        }
    }
}

fn work(bot: &Bot, job: &Job) {
    let mut t = bot.talk(&job.user, job.chat, job.lang);
    t.topic = job.topic;
    let off = || job.off.load(Acquire) || bot.api.stopped();
    let torrent = match opened(&t, job, PEERS) {
        Ok(x) => x,
        Err(_) if off() => {
            t.delete(job.message);
            return;
        }
        Err(why) => {
            let _ = t.edit(job.message, t.tr(why), vec![]);
            return;
        }
    };
    let files = &torrent.files;
    if job.from > files.len() {
        let _ = t.edit(job.message, &fill(t.tr("upload_no_file"), &[&files.len().to_string()]), vec![]);
        return;
    }
    let (max, big) =
        if bot.api.own_server() { (2000 << 20, "upload_file_too_large_2gb") } else { (50 << 20, "upload_file_too_large_50mb") };
    let name = |n: usize| escape(&cut(show::base(&files[n - 1].path), TITLE));
    let (good, large): (Vec<_>, Vec<_>) = (job.from..=job.to.min(files.len())).partition(|n| files[n - 1].len <= max);
    if !large.is_empty() {
        let names: Vec<_> = large.iter().take(NAMES).map(|n| name(*n)).collect();
        let mut s = format!("{}\n<i>{}</i>", t.tr(big), names.join("\n"));
        if large.len() > NAMES {
            let _ = write!(s, "\n{}", fill(t.tr("upload_more"), &[&(large.len() - NAMES).to_string()]));
        }
        let _ = t.send(&s);
    }
    // Сколько файлов подряд не вышло так, что и следующий, скорее всего, не выйдет.
    let (mut row, mut wait) = (0, PEERS);
    for (i, n) in good.iter().enumerate() {
        // За время очереди человека могли вычеркнуть из `WhiteIds`.
        if off() || bot.right(job.user.id) != Right::All || t.known(job.hash).is_none() {
            break;
        }
        let Err(e) = file(&t, job, &torrent, *n, wait) else {
            (row, wait) = (0, PEERS);
            continue;
        };
        if off() {
            break;
        }
        // Один негодный файл не держит остальные.
        row = if e.dry || e.refused { row + 1 } else { 0 };
        wait = if e.dry { NEXT } else { PEERS };
        let enough = e.closed || row == 2;
        let mut s = format!("{}\n<i>{}</i>", e.why, name(*n));
        if enough && i + 1 < good.len() {
            let _ = write!(s, "\n{}", t.tr("upload_rest"));
        }
        let _ = t.send(&s);
        if enough {
            break;
        }
    }
    t.delete(job.message);
}

struct Fail {
    /// Готовый текст для человека.
    why: String,
    /// Раздача ничего не дала.
    dry: bool,
    /// Telegram отказал именно в этом, а не «попробуйте позже».
    refused: bool,
    /// В этот чат бота больше не пускают.
    closed: bool,
}

/// `wait` — сколько ждать раздачу, которая ничего не даёт.
fn file(t: &Talk, job: &Job, torrent: &Torrent, n: usize, wait: Duration) -> Result<(), Fail> {
    let f = &torrent.files[n - 1];
    let fail = |why: String| Fail { why, dry: false, refused: false, closed: false };
    let wrong = |why: &str| fail(fill(t.tr("upload_error"), &[&escape(&t.bot.api.plain(why))]));
    let (name, mut last, mut hungry) = (show::base(&f.path), String::new(), Duration::ZERO);
    for i in 0..TRIES {
        // За паузу раздача могла закрыться.
        let asked = Instant::now();
        opened(t, job, wait.saturating_sub(hungry)).map_err(|why| Fail { dry: true, ..fail(t.tr(why).into()) })?;
        hungry += asked.elapsed();
        let reader = t.bot.core.reader(job.hash, n).map_err(|e| wrong(&e.to_string()))?;
        let mut body = Body { t, job, reader, torrent, n, at: 0, size: f.len, shown: None, wait, hungry: &mut hungry, waited: false };
        let Err(e) = t.stream(name, &mut body, f.len, &job.off) else { return Ok(()) };
        drop(body);
        if e.unsure {
            return Err(fail(t.tr("upload_unsure").into()));
        }
        if hungry > wait {
            return Err(Fail { dry: true, ..fail(t.tr("upload_dry").into()) });
        }
        if job.off.load(Acquire) || (400..500).contains(&e.code) && e.code != 429 {
            return Err(Fail { refused: true, closed: e.code == 403, ..wrong(&e.text) });
        }
        let until = Instant::now() + Duration::from_secs(if e.code == 429 { e.wait() } else { 1 << i });
        while Instant::now() < until {
            if job.off.load(Acquire) || !t.bot.api.sleep(TICK) {
                return Err(wrong(&e.text));
            }
        }
        last = e.text;
    }
    Err(wrong(&last))
}

/// Файл раздачи, который читают по мере отправки.
struct Body<'a> {
    t: &'a Talk<'a>,
    job: &'a Job,
    reader: Box<dyn Reader>,
    torrent: &'a Torrent,
    n: usize,
    at: u64,
    size: u64,
    /// Когда показывали и сколько тогда было отправлено.
    shown: Option<(Instant, u64)>,
    wait: Duration,
    /// Сколько уже ждём раздачу. Счёт общий на все попытки: повтор сначала шлёт то, что есть в кэше, и это
    /// не значит, что пиры ожили.
    hungry: &'a mut Duration,
    /// Прошлый раз данных не было.
    waited: bool,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.job.off.load(Acquire) || self.t.bot.api.stopped() {
                return Err(io::Error::new(ErrorKind::ConnectionAborted, "the request is cancelled"));
            }
            self.show();
            if self.at >= self.size {
                return Ok(0);
            }
            let max = buf.len().min((self.size - self.at).min(1 << 30) as usize);
            let asked = Instant::now();
            let n = match self.reader.next(self.at, max, TICK).map_err(|e| io::Error::other(e.to_string()))? {
                None => {
                    self.waited = true;
                    *self.hungry += asked.elapsed();
                    if *self.hungry > self.wait {
                        return Err(io::Error::new(ErrorKind::TimedOut, "no data from peers"));
                    }
                    continue;
                }
                Some(Chunk::File { file, at, len }) => ts_sys::read_at(&file, &mut buf[..len.min(max)], at)?,
                Some(Chunk::Memory { data, at, len }) => {
                    let len = len.min(max);
                    buf[..len].copy_from_slice(&data[at..at + len]);
                    len
                }
            };
            if n == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
            self.at += n as u64;
            if std::mem::take(&mut self.waited) {
                *self.hungry = Duration::ZERO;
            }
            return Ok(n);
        }
    }
}

impl Body<'_> {
    fn show(&mut self) {
        let (now, done) = (Instant::now(), self.at >= self.size);
        let every = if self.t.in_group() { GROUP_SHOW } else { SHOW };
        if self.shown.is_some_and(|(at, was)| now - at < every && !(done && was < self.size)) {
            return;
        }
        // Скорость отправки, а не раздачи: файл бывает уже в кэше.
        let speed = self.shown.map_or(0., |(at, was)| (self.at - was) as f64 / (now - at).as_secs_f64().max(0.001));
        self.shown = Some((now, self.at));
        let (t, x) = (self.t, self.torrent);
        let Some((live, card)) = t.known(x.hash) else { return };
        let row = |s: &mut String, name, value: &str| {
            let _ = write!(s, "\n<b>{}:</b> {value}", t.tr(name));
        };
        let (title, name) = (show::title(&live, &card), show::base(&x.files[self.n - 1].path));
        let mut s = format!("{}:\n<b>{}</b>", t.tr("upload_title"), escape(&title));
        if name != title {
            let _ = write!(s, "\n<i>{}</i>", escape(&cut(name, TITLE)));
        }
        row(&mut s, "upload_hash", &format!("<code>{}</code>", x.hash));
        if !done {
            row(&mut s, "upload_speed", &format!("{}/s", size(speed as u64)));
            if speed >= 1. {
                row(&mut s, "upload_remaining", &clock(((self.size - self.at) as f64 / speed) as u64));
            }
            let n = &live.stats;
            row(&mut s, "upload_peers", &format!("{} · {}/{}", n.seeders, n.peers_active, n.peers_known));
            let share = self.at as f64 * 100. / self.size.max(1) as f64;
            row(&mut s, "upload_progress", &format!("{share:.0}% {} / {}", size(self.at), size(self.size)));
        }
        let (first, last) = (self.job.from, self.job.to.min(x.files.len()));
        if last > first {
            row(&mut s, "upload_files", &format!("{}/{}", self.n - first + 1, last - first + 1));
        }
        if done {
            let _ = write!(s, "\n<b>{}</b>", t.tr("upload_finishing"));
        }
        // Не вышло — покажем в следующий раз.
        let _ = t.edit_once(self.job.message, &s, cancel_key(t, &self.job.id));
    }
}

fn clock(s: u64) -> String {
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!((range("2-12"), range(" 7 - 3 ")), (Some((2, 12)), Some((7, 3))));
        for no in ["", "2", "-", "2-", "-2", "0-3", "a-b", "1-2-3", "1-99999999999999999999", "2-12 и ещё"] {
            assert_eq!(range(no), None, "{no}");
        }
        assert_eq!((clock(59), clock(3661)), ("0:00:59".into(), "1:01:01".into()));
    }
}
