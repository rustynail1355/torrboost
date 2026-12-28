//! Субтитры в WebVTT: реплики одной дорожки и выдача их кусками, ровно по кускам видео.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::io::{BufRead, BufReader, Read};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Дорожка длиннее — не субтитры.
const SIZE_MAX: usize = 4 << 20;
const LINE_MAX: u64 = 64 << 10;
/// Насколько реплики могут отстать от видео: они идут от ffmpeg отдельным соединением.
const LAG: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Cues {
    /// Начало, конец, текст. Множество: после перемотки назад те же реплики приходят снова.
    all: BTreeSet<(u64, u64, String)>,
    size: usize,
    /// С какого места и до какого читает нынешний ffmpeg.
    from: u64,
    ready: u64,
    /// Где видео было при последней отметке, и что отмечено раньше: до `settled` реплики точно пришли.
    mark: Option<(u64, Instant)>,
    settled: u64,
    /// Начало самой дальней реплики этого ffmpeg: всё, что раньше неё, уже здесь.
    top: u64,
}

impl Cues {
    fn settle(&mut self) {
        match self.mark {
            Some((time, at)) if at.elapsed() >= LAG => {
                self.settled = time;
                self.mark = (self.ready > time).then(|| (self.ready, Instant::now()));
            }
            None if self.ready > self.settled => self.mark = Some((self.ready, Instant::now())),
            _ => {}
        }
    }
}

#[derive(Default)]
pub struct Store {
    cues: Mutex<Cues>,
    more: Condvar,
}

impl Store {
    fn lock(&self) -> MutexGuard<'_, Cues> {
        self.cues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Файл субтитров целиком.
    pub fn whole(vtt: &[u8]) -> Store {
        let s = Store::default();
        s.read(vtt);
        (s.lock().ready, s.lock().settled) = (u64::MAX, u64::MAX);
        s
    }

    pub fn is_empty(&self) -> bool {
        self.lock().all.is_empty()
    }

    /// ffmpeg начинает с этого места: чего он пропустил, того ждать незачем.
    pub fn begin(&self, time: u64) {
        let mut c = self.lock();
        (c.from, c.ready, c.settled, c.top, c.mark) = (time, time, time, 0, None);
        drop(c);
        self.more.notify_all();
    }

    pub fn reach(&self, time: u64) {
        let mut c = self.lock();
        c.ready = time;
        c.settle();
        drop(c);
        self.more.notify_all();
    }

    /// Читает WebVTT, пока он не кончится. Реплика видна сразу, как пришла.
    pub fn read(&self, from: impl Read) {
        let mut r = BufReader::new(from);
        let (mut now, mut text) = (None, String::new());
        loop {
            let mut line = vec![];
            let n = (&mut r).take(LINE_MAX).read_until(b'\n', &mut line).unwrap_or(0);
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\n', '\r']);
            if let (Some((from, to)), true) = (now, n == 0 || line.trim().is_empty()) {
                self.add(from, to, text.trim());
                (now, text) = (None, String::new());
            } else if now.is_some() {
                if text.len() < LINE_MAX as usize {
                    text = text + line + "\n";
                }
            } else {
                now = times(line);
            }
            if n == 0 {
                return;
            }
        }
    }

    fn add(&self, from: u64, to: u64, text: &str) {
        let mut c = self.lock();
        c.top = c.top.max(from);
        if to > from && !text.is_empty() && c.size + text.len() < SIZE_MAX && c.all.insert((from, to, text.into())) {
            c.size += text.len() + 64;
        }
    }

    /// Реплики куска. Ещё не прочитаны — ждём, но не дольше `wait`. `None` — так и не прочитаны: пустой
    /// ответ плеер запомнил бы, и реплики пропали бы.
    pub fn piece(&self, from: u64, to: u64, wait: Duration, go: &mut dyn FnMut() -> bool) -> Option<String> {
        let until = Instant::now() + wait;
        let mut c = self.lock();
        // Видео уже прочитано — реплики вот-вот будут, их ждём и сверх срока: не дольше двух отметок.
        let late = Instant::now() + LAG * 3;
        loop {
            c.settle();
            if c.settled >= to || c.top >= to || to <= from || from < c.from {
                break;
            }
            let until = if c.ready >= to { until.max(late) } else { until };
            if Instant::now() >= until || !go() {
                return None;
            }
            c = self.more.wait_timeout(c, Duration::from_millis(100)).unwrap_or_else(PoisonError::into_inner).0;
        }
        let mut out = empty(from);
        for (a, b, text) in c.all.iter().take_while(|(a, ..)| *a < to).filter(|(_, b, _)| *b > from) {
            let _ = write!(out, "{} --> {}\n{text}\n\n", clock(a.saturating_sub(from)), clock((*b).min(to).saturating_sub(from)));
        }
        Some(out)
    }
}

/// Начало ответа: время в куске считается от его начала, а место в фильме названо в часах MPEG.
pub fn empty(from: u64) -> String {
    format!("WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:{}\n\n", u128::from(from) * 90_000 / 1_000_000_000)
}

fn times(line: &str) -> Option<(u64, u64)> {
    let (a, b) = line.split_once("-->")?;
    Some((moment(a.trim())?, moment(b.split_whitespace().next()?)?))
}

/// `01:02:03.456` или, как пишет ffmpeg, `02:03.456`.
fn moment(s: &str) -> Option<u64> {
    let (clock, ms) = s.split_once(['.', ','])?;
    let ms: u64 = ms.parse().ok().filter(|_| ms.len() == 3)?;
    let secs = clock.split(':').try_fold(0u64, |n, p| n.checked_mul(60)?.checked_add(p.parse().ok()?))?;
    secs.checked_mul(1000)?.checked_add(ms)?.checked_mul(1_000_000)
}

fn clock(ns: u64) -> String {
    let ms = ns / 1_000_000;
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: u64 = 1_000_000_000;

    #[test]
    fn cut_by_pieces() {
        let s = Store::whole("WEBVTT\n\n1\n00:01.000 --> 00:03.000 align:start\nПривет\nмир\n\n01:00:00.500 --> 01:00:01.000\r\nПока\r\n\r\n00:00:05.000 --> 00:00:04.000\nназад\n\n00:07,000 --> 00:08,000\nкрай".as_bytes());
        let get = |a: u64, b: u64| s.piece(a * S, b * S, Duration::ZERO, &mut || true).unwrap();
        let head = "WEBVTT\nX-TIMESTAMP-MAP=LOCAL:00:00:00.000,MPEGTS:";
        assert_eq!(get(0, 2), format!("{head}0\n\n00:00:01.000 --> 00:00:02.000\nПривет\nмир\n\n"));
        assert_eq!(get(2, 4), format!("{head}180000\n\n00:00:00.000 --> 00:00:01.000\nПривет\nмир\n\n"));
        assert_eq!(get(4, 6), format!("{head}360000\n\n"));
        assert!(get(3600, 3606).contains("00:00:00.500 --> 00:00:01.000\nПока") && get(6, 9).contains("край"));
        assert_eq!(get(9, 9), empty(9 * S));
        // то же ещё раз не удваивается
        s.read("\n00:01.000 --> 00:03.000\nПривет\nмир\n\n".as_bytes());
        assert_eq!(get(0, 2).matches("Привет").count(), 1);
    }

    /// Реплики идут от ffmpeg отдельно от видео и под нагрузкой отстают от него.
    #[test]
    fn waits_for_late_cues() {
        let s = Store::default();
        s.begin(0);
        std::thread::scope(|x| {
            s.reach(S);
            let w = x.spawn(|| s.piece(0, S, Duration::ZERO, &mut || true));
            std::thread::sleep(Duration::from_millis(300));
            s.read("\n00:00.100 --> 00:00.200\nа\n\n".as_bytes());
            assert!(w.join().unwrap().unwrap().contains("а\n"), "пустой ответ плеер запомнил бы");
        });
        let t = Instant::now();
        s.read("\n00:05.000 --> 00:06.000\nб\n\n".as_bytes());
        s.reach(9 * S);
        assert!(s.piece(S, 5 * S, Duration::ZERO, &mut || true).is_some() && t.elapsed() < LAG, "следующая реплика уже здесь");
    }

    #[test]
    fn waits_for_film() {
        let s = Store::default();
        let t = Instant::now();
        assert_eq!(s.piece(0, S, Duration::from_millis(300), &mut || true), None);
        assert!(t.elapsed() >= Duration::from_millis(300));
        assert_eq!(s.piece(0, S, Duration::from_secs(60), &mut || false), None, "зритель ушёл");
        s.begin(5 * S);
        assert_eq!(s.piece(0, S, Duration::from_secs(60), &mut || true).unwrap(), empty(0), "пропущенное не придёт");
        s.begin(0);
        std::thread::scope(|x| {
            let w = x.spawn(|| s.piece(0, S, Duration::from_secs(20), &mut || true));
            s.read("\n00:00.100 --> 00:00.200\nа\n\n".as_bytes());
            s.reach(S);
            assert!(w.join().unwrap().unwrap().contains("00:00:00.100 --> 00:00:00.200\nа"));
        });
        for bad in ["-->", "1 --> 2", "99999999999999999999:00.000 --> 1", "aa:bb.ccc --> 00:01.000"] {
            assert!(times(bad).is_none(), "{bad}");
        }
    }
}
