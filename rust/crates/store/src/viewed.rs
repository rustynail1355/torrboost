//! Отметки «просмотрено»: какие файлы раздач открывали, где остановились и когда. Один файл
//! `viewed.json`: `{"clock": {"at": свои часы, "system": время системы}, "marks": {"хеш": {"номер файла": [секунды, когда]}}}`.
//! Прежний вид, `{"хеш": {"номер файла": секунды}}`, тоже читается: возраст таких отметок идёт с этого запуска.

use crate::{lock, read, save, too_large};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Номер файла с единицы → секунда, на которой остановились; 0 — просто открывали.
pub type Marks = BTreeMap<i64, f64>;

/// Хеш приходит от приложения, и TorrServer его не проверяет; длиннее не бывает.
const NAME_MAX: usize = 100;
/// Отметок у одной раздачи: столько файлов в раздаче не открывают.
const MARKS_MAX: usize = 10_000;
/// Раздач с отметками. Ставить отметки может и чужой сайт (это нужно Lampa), а файл пишется целиком.
const HASHES_MAX: usize = 10_000;

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// 1 декабря 2026: если у системы меньше, часы ещё не выставлены.
const SANE: u64 = 1_796_083_200;
/// Больше этого за один скачок времени не засчитываем: простой сервера не отличить от сбоя часов.
const JUMP: u64 = DAY;

/// Отметка: место остановки и когда её трогали, по своим часам.
type Own = BTreeMap<i64, (f64, u64)>;

/// Свои часы, в секундах. На приставках время системы сбивается, и возраст отметок по нему считать
/// нельзя: один скачок вперёд стёр бы всё. Эти часы назад не идут, а чужой скачок ограничен.
#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct Clock {
    at: u64,
    system: u64,
}

impl Clock {
    /// `passed` — сколько точно прошло с прошлого раза, пока сервер работал.
    fn step(&mut self, system: u64, passed: u64) {
        // `system` — самое позднее из виденного: приставка без батарейки при каждом включении уходит
        // назад и возвращается, и каждый возврат иначе считался бы прошедшим временем.
        let known = system >= SANE && self.system >= SANE;
        let by_system = if known { system.saturating_sub(self.system) } else { 0 };
        self.at = self.at.saturating_add(by_system.clamp(passed, passed + JUMP));
        // Время работы уже засчитано: без `passed` оно прибавилось бы ещё раз, когда часы поправят.
        self.system = self.system.saturating_add(passed).max(if system >= SANE { system } else { 0 });
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct File<M> {
    clock: Clock,
    marks: M,
}

struct State {
    clock: Clock,
    /// Когда часы двигали.
    seen: Instant,
    /// Что на своих часах было при записи файла; `None` — файл пора переписать.
    saved: Option<u64>,
    all: BTreeMap<String, Own>,
}

impl State {
    fn tick(&mut self) -> u64 {
        let system = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let passed = self.seen.elapsed().as_secs();
        if passed > 0 || self.clock.system == 0 {
            self.seen = Instant::now();
            self.clock.step(system, passed);
        }
        self.clock.at
    }

    fn save(&mut self, path: &Path) -> io::Result<()> {
        let b = serde_json::to_vec(&File { clock: self.clock, marks: &self.all })?;
        save(path, &b)?;
        self.saved = Some(self.clock.at);
        Ok(())
    }
}

fn load(b: &[u8]) -> serde_json::Result<State> {
    let new = |clock, saved, all| State { clock, seen: Instant::now(), saved, all };
    if let Ok(f) = serde_json::from_slice::<File<BTreeMap<String, Own>>>(b) {
        return Ok(new(f.clock, Some(f.clock.at), f.marks));
    }
    let old: BTreeMap<String, Marks> = serde_json::from_slice(b)?;
    let dated = |m: Marks| m.into_iter().map(|(f, t)| (f, (t, 0))).collect();
    Ok(new(Clock::default(), None, old.into_iter().map(|(h, m)| (h, dated(m))).collect()))
}

/// Срок без нового места продлеваем не чаще раза в час: плеер открывает файл заново на каждой
/// перемотке, приложение повторяет место на паузе, а файл отметок пишется целиком.
fn touch(m: &mut Own, file: i64, place: f64, now: u64) {
    if m.get(&file).is_none_or(|(t, at)| *t != place || now.saturating_sub(*at) >= HOUR) {
        m.insert(file, (place, now));
    }
}

fn plain(m: &Own) -> Marks {
    m.iter().map(|(f, (t, _))| (*f, *t)).collect()
}

pub struct Viewed {
    path: PathBuf,
    read_only: bool,
    state: Mutex<State>,
}

impl Viewed {
    /// Испорченный файл откладывается рядом как `viewed.json.bad`, нечитаемый не трогается.
    pub fn open(path: &Path, mut read_only: bool) -> (Viewed, Vec<String>) {
        let mut notes = vec![];
        let empty = || State { clock: Clock::default(), seen: Instant::now(), saved: Some(0), all: BTreeMap::new() };
        let mut state = match read(path) {
            Ok(b) => load(&b).unwrap_or_else(|e| {
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                notes.push(format!("ОШИБКА: отметки «просмотрено» не прочитались: {e}; прежний файл — {}", Path::new(&bad).display()));
                read_only = read_only || std::fs::rename(path, &bad).is_err();
                empty()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => empty(),
            Err(e) => {
                notes.push(format!("ОШИБКА: {} не читается: {e}; новые отметки «просмотрено» не сохраняются", path.display()));
                read_only = true;
                empty()
            }
        };
        // Сколько сервер простоял, видно только по часам системы.
        let system = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        state.clock.step(system, 0);
        (Viewed { path: path.into(), read_only, state: Mutex::new(state) }, notes)
    }

    pub fn get(&self, hash: &str) -> Marks {
        lock(&self.state).all.get(hash).map(plain).unwrap_or_default()
    }

    /// С раздачи сняли последнюю отметку, но не всю запись сразу: TorrServer отвечает на такую иначе.
    pub fn emptied(&self, hash: &str) -> bool {
        lock(&self.state).all.get(hash).is_some_and(Own::is_empty)
    }

    pub fn all(&self) -> BTreeMap<String, Marks> {
        lock(&self.state).all.iter().map(|(h, m)| (h.clone(), plain(m))).collect()
    }

    /// Плеер открыл файл. Место остановки в прежней отметке не трогает.
    pub fn opened(&self, hash: &str, file: i64) -> io::Result<()> {
        self.change(hash, |m, now| {
            let place = m.get(&file).map_or(0., |(t, _)| *t);
            touch(m, file, place, now);
        })
    }

    /// Стирает отметки, которых не касались столько дней; 0 — хранить бессрочно. Звать раз в час.
    /// Запись, с которой отметки сняли руками, остаётся.
    pub fn sweep(&self, days: u64) -> io::Result<usize> {
        let mut s = lock(&self.state);
        let now = s.tick();
        self.sweep_at(&mut s, now, days)
    }

    fn sweep_at(&self, s: &mut State, now: u64, days: u64) -> io::Result<usize> {
        if self.read_only {
            return Ok(0);
        }
        let mut gone = 0;
        if days > 0 {
            s.all.retain(|_, m| {
                let was = m.len();
                m.retain(|_, (_, at)| now.saturating_sub(*at) < days * DAY);
                gone += was - m.len();
                was == 0 || !m.is_empty()
            });
        }
        if gone > 0 {
            s.saved = None;
        }
        // Раз в день — ради часов: после внезапного выключения они продолжат с записанного.
        if s.saved.is_none_or(|t| now.saturating_sub(t) >= DAY && !s.all.is_empty()) {
            s.save(&self.path)?;
        }
        Ok(gone)
    }

    pub fn set(&self, hash: &str, file: i64, time: f64) -> io::Result<()> {
        // Бесконечность в JSON не записать, и файл потом не прочитался бы.
        self.change(hash, |m, now| {
            touch(m, file, if time.is_finite() { time } else { 0. }, now);
        })
    }

    /// Снимает отметку с файла: запись раздачи остаётся, даже пустая. Без номера — убирает её целиком.
    pub fn remove(&self, hash: &str, file: Option<i64>) -> io::Result<()> {
        match file {
            Some(f) => self.change(hash, |m, _| {
                m.remove(&f);
            }),
            None => self.put(hash, |_, _| None),
        }
    }

    fn change(&self, hash: &str, how: impl FnOnce(&mut Own, u64)) -> io::Result<()> {
        self.put(hash, |old, now| {
            let mut m = old.unwrap_or_default();
            how(&mut m, now);
            Some(m)
        })
    }

    /// `how` получает прежнюю запись раздачи и возвращает новую; `None` — записи нет.
    fn put(&self, hash: &str, how: impl FnOnce(Option<Own>, u64) -> Option<Own>) -> io::Result<()> {
        if self.read_only {
            return Ok(());
        }
        let mut s = lock(&self.state);
        let now = s.tick();
        let old = s.all.get(hash).cloned();
        let new = how(old.clone(), now);
        if new == old {
            return Ok(());
        }
        let many = new.as_ref().is_some_and(|m| m.len() > MARKS_MAX || hash.len() > NAME_MAX);
        if many || (old.is_none() && s.all.len() >= HASHES_MAX) {
            return Err(too_large());
        }
        let put = |all: &mut BTreeMap<String, Own>, m: Option<Own>| match m {
            Some(m) => drop(all.insert(hash.into(), m)),
            None => drop(all.remove(hash)),
        };
        put(&mut s.all, new);
        let saved = s.save(&self.path);
        if saved.is_err() {
            put(&mut s.all, old); // в памяти — то же, что в файле
        }
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_survives_bad_time() {
        let mut c = Clock::default();
        c.step(100, 0); // приставка включилась в 1970 году
        c.step(SANE + 90 * DAY, 10); // и узнала настоящее время
        assert_eq!((c.at, c.system), (10, SANE + 90 * DAY));
        c.step(SANE + 90 * DAY + HOUR, HOUR);
        assert_eq!(c.at, 10 + HOUR);
        for _ in 0..50 {
            c.step(100, 0); // каждое включение начинается с 1970 года
            c.step(SANE + DAY, 0); // или с даты прошивки
            c.step(SANE + 90 * DAY + HOUR, 0);
        }
        assert_eq!(c.at, 10 + HOUR);
        c.step(SANE + 91 * DAY, 0); // сервер простоял ночь
        assert_eq!(c.at, 10 + DAY);
        c.step(SANE + 4000 * DAY, 0); // вперёд на годы
        assert_eq!(c.at, 10 + DAY + JUMP);
        c.step(SANE + 92 * DAY, 20); // и обратно: дальше считаем только время работы
        assert_eq!(c.at, 30 + DAY + JUMP);
        // десять часов без настоящего времени не считаются второй раз, когда оно вернётся
        let mut c = Clock { at: 0, system: SANE + DAY };
        c.step(100, 0);
        for _ in 0..10 {
            c.step(100, HOUR);
        }
        c.step(SANE + DAY + 11 * HOUR, HOUR);
        assert_eq!(c.at, 11 * HOUR);
        // испорченный файл не роняет сервер
        let mut c = Clock { at: u64::MAX - 5, system: u64::MAX };
        c.step(SANE + DAY, 60);
        assert_eq!(c.at, u64::MAX);
    }

    #[test]
    fn same_place_is_not_written_again() {
        let mut m = Own::new();
        touch(&mut m, 1, 7.5, 100);
        touch(&mut m, 1, 7.5, 100 + HOUR - 1);
        assert_eq!(m[&1], (7.5, 100));
        touch(&mut m, 1, 7.5, 100 + HOUR);
        assert_eq!(m[&1], (7.5, 100 + HOUR));
        touch(&mut m, 1, 9., 101 + HOUR);
        assert_eq!(m[&1], (9., 101 + HOUR));
    }

    #[test]
    fn old_marks_go() {
        let dir = std::env::temp_dir().join(format!("ts-viewed-days-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("viewed.json");
        let go = |v: &Viewed, day: u64, days: u64| {
            let mut s = lock(&v.state);
            s.clock.at = day * DAY;
            let now = s.clock.at;
            v.sweep_at(&mut s, now, days).unwrap()
        };
        // прежний файл: отметки без даты живут полный срок с этого запуска, и это помнит новый файл
        std::fs::write(&p, r#"{"ab":{"1":0.0,"2":61.5},"пусто":{}}"#).unwrap();
        let v = Viewed::open(&p, false).0;
        assert_eq!(v.sweep(30).unwrap(), 0);
        assert_eq!(v.get("ab"), Marks::from([(1, 0.), (2, 61.5)]));
        assert!(std::fs::read_to_string(&p).unwrap().contains(r#""marks""#));
        assert_eq!(go(&v, 20, 30), 0);
        // просмотр продлевает срок и не трогает место, новое место — тоже продлевает
        v.opened("ab", 2).unwrap();
        v.set("cd", 1, 5.).unwrap();
        let v = Viewed::open(&p, false).0;
        assert_eq!(go(&v, 29, 30), 0);
        assert_eq!(go(&v, 30, 0), 0); // 0 — бессрочно
        assert_eq!(go(&v, 30, 30), 1);
        assert_eq!(v.get("ab"), Marks::from([(2, 61.5)]));
        assert_eq!(go(&v, 50, 30), 2);
        assert!(v.get("ab").is_empty() && !v.emptied("ab") && v.emptied("пусто"));
        let v = Viewed::open(&p, false).0;
        assert_eq!(v.all().len(), 1);
        // только чтение: ничего не стираем
        v.set("cd", 1, 5.).unwrap();
        let v = Viewed::open(&p, true).0;
        assert_eq!((go(&v, 500, 30), v.get("cd").len()), (0, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
