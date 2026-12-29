//! Скорость закачки по запасу впереди плеера: мало — качаем быстро, много — спокойно, чтобы не
//! занимать весь интернет. Правила — раздел `[speed]`; без них этот файл не работает. Меняется только
//! общий предел скорости: пиров не отключаем, при большом запасе лишь не берём новых.

use crate::rules::SEC;
use ts_contract::{Pace, Until};

/// Что скачано подряд от места самого отстающего плеера.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ahead {
    pub bytes: u64,
    /// До конца файла.
    pub to_end: bool,
}

/// Просмотр одного файла.
#[derive(Default)]
pub struct Film {
    /// Границы файла в раздаче: сменились — это другой фильм.
    pub file: (u64, u64),
    /// Байт в секунду, что разрешаем сейчас.
    pub speed: f64,
    /// Когда посчитали; 0 — ещё ни разу.
    pub at: u64,
    pub ahead: u64,
    /// Плеер ждёт данных: пока он ждёт, правила не ограничивают, остаётся только `speed.max`.
    pub waiting: bool,
    /// Пройден последний порог: новых пиров не берём.
    pub calm: bool,
    /// Байт в секунду.
    pub bitrate: Option<f64>,
    /// Где в раздаче искать длительность: сначала в начале файла.
    pub look: u64,
    /// Это место уже просили у диска.
    pub asked: bool,
    /// Сколько раз искали дальше.
    hops: u8,
    meter: Meter,
    logged: f64,
}

/// Запас разом упал на столько секунд — это перемотка.
const SEEK: f64 = 20.0;

/// Скорость, когда о просмотре ещё ничего не известно.
pub fn first(c: &Pace) -> f64 {
    c.rules.first().and_then(|r| r.speed.at(None)).filter(|v| *v > 0.0).unwrap_or(f64::INFINITY)
}

/// Правил нет: скорость не ограничена, но запас и битрейт считаем, по ним решается число пиров.
pub fn free() -> Pace {
    let zero = std::time::Duration::ZERO;
    Pace { rules: vec![], smooth: zero, slow_down: zero, speed_up: zero, player_gap: std::time::Duration::from_secs(10) }
}

impl Film {
    pub fn new(file: (u64, u64)) -> Film {
        Film { file, look: file.0, ..Film::default() }
    }

    /// Скорость для такого запаса. До порога действует своя строка, после него скорость на отрезке `smooth`
    /// плавно переходит к следующей: скачков нет, и у порога нечему дёргаться.
    fn target(&self, c: &Pace, a: Ahead) -> (f64, bool) {
        let have = a.bytes as f64;
        let smooth = c.smooth.as_secs_f64();
        let mut speed = first(c);
        for (i, w) in c.rules.windows(2).enumerate() {
            let last = i + 2 == c.rules.len();
            // Нужен битрейт, а он неизвестен.
            let Some(next) = w[1].speed.at(self.bitrate).filter(|v| *v > 0.0) else { return (speed, false) };
            // Насколько ушли за порог и на какой длине переходим.
            let (past, width) = match (w[0].until, self.bitrate) {
                (Until::Time(t), Some(b)) => {
                    let t = t.as_secs_f64();
                    let room = if let Until::Time(n) = w[1].until { n.as_secs_f64() - t } else { f64::INFINITY };
                    (have / b - t, smooth.min(room))
                }
                (Until::Time(_), None) => (0.0, 0.0),
                (Until::Size(s), b) => {
                    let room = if let Until::Size(n) = w[1].until { (n - s) as f64 } else { f64::INFINITY };
                    (have - s as f64, b.map_or(s as f64 / 4.0, |b| smooth * b).min(room))
                }
                (Until::Always, _) => return (speed, false),
            };
            let past = if a.to_end { f64::INFINITY } else { past };
            if past <= 0.0 {
                return (speed, false);
            }
            if past < width {
                // От «без предела» плавно не спуститься: сразу следующая.
                return (if speed.is_finite() { speed + (next - speed) * past / width } else { next }, last);
            }
            speed = next;
        }
        (speed, c.rules.len() > 1)
    }

    /// Плеер ждёт: предела нет.
    pub fn wait(&mut self, a: Ahead, now: u64) {
        (self.at, self.ahead, self.calm, self.waiting) = (now, a.bytes, false, true);
        self.speed = f64::INFINITY;
    }

    /// Ведёт скорость к цели. После перемотки в нескачанное полная скорость — сразу. `real` — с какой скоростью
    /// качаем на деле: от неё и возвращаемся к правилам, когда плеер дождался.
    pub fn step(&mut self, c: &Pace, a: Ahead, real: f64, now: u64) {
        let (want, calm) = self.target(c, a);
        if std::mem::take(&mut self.waiting) {
            self.speed = real.max(want);
        }
        let dt = now.saturating_sub(self.at) as f64 / 1e6;
        let jumped = self.ahead.saturating_sub(a.bytes) as f64 > SEEK * self.bitrate.unwrap_or(0.0);
        let up = want > self.speed;
        if self.at == 0 || up && (jumped || want >= first(c)) || !self.speed.is_finite() || !want.is_finite() {
            self.speed = want;
        } else {
            let t = if up { c.speed_up } else { c.slow_down }.as_secs_f64().max(0.001);
            self.speed += (want - self.speed) * (1.0 - (-dt / t).exp());
        }
        // Дочитывают уже скачанный конец файла, часто в начале просмотра: это не большой запас.
        (self.at, self.ahead, self.calm) = (now, a.bytes, calm && !a.to_end);
    }

    /// Битрейт по заголовку фильма. Измеренному по чтению верить нельзя, когда плееру не хватает данных: он равен
    /// скорости закачки.
    pub fn exact(&self) -> Option<f64> {
        self.bitrate.filter(|_| self.meter.off)
    }

    /// Длительность из заголовка фильма.
    pub fn lasts(&mut self, secs: f64) {
        if secs >= 60.0 {
            self.bitrate = Some((self.file.1 - self.file.0) as f64 / secs);
            self.meter.off = true;
        }
    }

    /// Что нашлось там, где искали.
    pub fn found(&mut self, h: Head) {
        match h {
            Head::Lasts(secs) => self.lasts(secs),
            Head::Further(n) => {
                let to = self.look.saturating_add(n);
                if to < self.file.1 && self.hops < HOPS {
                    (self.look, self.asked, self.hops) = (to, false, self.hops + 1);
                }
            }
        }
    }

    /// `total` — сколько байт плееры прочитали за всё время.
    pub fn read(&mut self, total: u64, now: u64) {
        if !self.meter.off
            && let Some(b) = self.meter.add(total, now)
        {
            self.bitrate = Some(b);
        }
    }

    /// Строка для журнала, если скорость изменилась хотя бы вдвое.
    pub fn news(&mut self) -> Option<String> {
        if self.waiting
            || !self.speed.is_finite() && self.logged == 0.0
            || self.logged != 0.0 && (self.speed == self.logged || self.speed < self.logged * 2.0 && self.speed > self.logged / 2.0)
        {
            return None;
        }
        self.logged = self.speed;
        let mbit =
            |v: f64| if v.is_finite() { format!("{:.0} Мбит/с", v * 8.0 / 1e6) } else { "полной скорости".into() };
        let stock = match self.bitrate {
            Some(b) => format!("{:.1} мин, битрейт {}", self.ahead as f64 / b / 60.0, mbit(b)),
            None => format!("{} МБ, битрейт неизвестен", self.ahead >> 20),
        };
        Some(format!("запас {stock}, качаем до {}", mbit(self.speed)))
    }
}

/// Битрейт по тому, как быстро плеер забирает данные: когда его нет в заголовке.
#[derive(Default)]
struct Meter {
    off: bool,
    last: u64,
    bytes: u64,
    skipped: usize,
    /// Байт за каждую секунду, когда плеер не стоял на паузе.
    secs: std::collections::VecDeque<f64>,
    /// Секунд без чтения подряд: пауза это или перерыв, станет ясно позже.
    empty: usize,
}

const LEARN: usize = 30; // начало пропускаем: плеер наполняет свой буфер и читает быстрее, чем показывает
const ENOUGH: usize = 60;
const MOST: usize = 180;
const PAUSE: usize = 10; // столько секунд без чтения — уже пауза, её в среднее не берём

impl Meter {
    fn add(&mut self, total: u64, now: u64) -> Option<f64> {
        if self.last == 0 {
            (self.last, self.bytes) = (now, total);
            return None;
        }
        let dt = now - self.last;
        if dt < SEC {
            return None;
        }
        let got = total.saturating_sub(self.bytes) as f64 / (dt as f64 / 1e6);
        (self.last, self.bytes) = (now, total);
        if got == 0.0 {
            self.empty += 1;
            return None;
        }
        let zeros = if self.empty < PAUSE { self.empty } else { 0 };
        self.empty = 0;
        for s in std::iter::repeat_n(0.0, zeros).chain([got]) {
            if self.skipped < LEARN {
                self.skipped += 1;
            } else {
                self.secs.push_back(s);
            }
        }
        while self.secs.len() > MOST {
            self.secs.pop_front();
        }
        (self.secs.len() >= ENOUGH).then(|| self.secs.iter().sum::<f64>() / self.secs.len() as f64)
    }
}

/// Сколько байт начала файла нужно, чтобы найти длительность.
pub const HEAD: u64 = 256 << 10;

/// Столько раз переходим к следующему месту: у настоящих файлов хватает одного.
const HOPS: u8 = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Head {
    /// Длительность, секунды.
    Lasts(f64),
    /// У MP4 оглавление бывает в конце файла: искать на столько байт дальше. Плеер и сам читает его раньше фильма.
    Further(u64),
}

/// Что известно о длительности по началу файла Matroska или MP4. Данные чужие: любые байты — либо ответ, либо `None`.
pub fn head(b: &[u8]) -> Option<Head> {
    duration(b).map(Head::Lasts).or_else(|| mp4(b))
}

/// MP4 и MOV: коробки подряд, у каждой размер и имя; длительность — в `mvhd` внутри `moov`.
fn mp4(b: &[u8]) -> Option<Head> {
    const KNOWN: [&[u8; 4]; 10] = [b"ftyp", b"moov", b"mdat", b"free", b"skip", b"wide", b"pnot", b"uuid", b"meta", b"sidx"];
    let mut at = 0u64;
    loop {
        // `at` не дальше конца `b`, пока не вышли из цикла.
        let rest = b.get(at as usize..)?;
        let (size, kind, body) = boxed(rest)?;
        if !KNOWN.contains(&&kind) {
            return None;
        }
        if &kind == b"moov" {
            return mvhd(body).map(Head::Lasts);
        }
        at = at.checked_add(size)?;
        if at.saturating_add(16) > b.len() as u64 {
            return Some(Head::Further(at));
        }
    }
}

/// Размер вместе с заголовком, имя и тело, обрезанное по концу данных. Размер 0 — до конца файла.
fn boxed(b: &[u8]) -> Option<(u64, [u8; 4], &[u8])> {
    let kind = b.get(4..8)?.try_into().ok()?;
    let (size, head) = match u32::from_be_bytes(b.get(..4)?.try_into().ok()?) {
        0 => (u64::MAX, 8),
        1 => (u64::from_be_bytes(b.get(8..16)?.try_into().ok()?), 16),
        n => (n as u64, 8),
    };
    let body = b.get(head..size.min(b.len() as u64) as usize)?;
    Some((size, kind, body))
}

fn mvhd(mut moov: &[u8]) -> Option<f64> {
    loop {
        let (size, kind, b) = boxed(moov)?;
        if &kind == b"mvhd" {
            let four = |i: usize| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
            let (scale, long) = match b.first()? {
                0 => (four(12)?, four(16).filter(|n| *n != u32::MAX)? as f64),
                1 => (four(20)?, u64::from_be_bytes(b.get(24..32)?.try_into().ok()?) as f64),
                _ => return None,
            };
            return Some(long / scale as f64).filter(|s| *s > 0.0 && *s < LONGEST);
        }
        moov = moov.get(usize::try_from(size).ok()?..)?;
    }
}

const LONGEST: f64 = 48.0 * 3600.0;

/// Длительность из заголовка Matroska, секунды.
fn duration(b: &[u8]) -> Option<f64> {
    let (id, _, rest) = element(b)?;
    let (seg, mut rest, _) = element(rest)?;
    if id != 0x1A45_DFA3 || seg != 0x1853_8067 {
        return None;
    }
    let info = loop {
        let (id, body, next) = element(rest)?;
        if id == 0x1549_A966 {
            break body;
        }
        rest = next;
    };
    let (mut scale, mut long, mut rest) = (1e6, 0.0, info);
    while let Some((id, body, next)) = element(rest) {
        rest = next;
        match (id, body.len()) {
            (0x2A_D7B1, 1..=8) => scale = body.iter().fold(0u64, |v, x| v << 8 | *x as u64) as f64,
            (0x4489, 4) => long = f32::from_be_bytes(body.try_into().ok()?) as f64,
            (0x4489, 8) => long = f64::from_be_bytes(body.try_into().ok()?),
            _ => {}
        }
    }
    Some(long * scale / 1e9).filter(|s| *s > 0.0 && *s < LONGEST)
}

/// Снимает с начала один элемент: номер, тело, остаток. Тело режется по концу данных: у Segment размер
/// часто неизвестен или больше прочитанного.
fn element(b: &[u8]) -> Option<(u64, &[u8], &[u8])> {
    let (id, n) = number(b, 4, false)?;
    let (size, m) = number(&b[n..], 8, true)?;
    let b = &b[n + m..];
    let (body, rest) = b.split_at(size.min(b.len() as u64) as usize);
    Some((id, body, rest))
}

fn number(b: &[u8], most: usize, strip: bool) -> Option<(u64, usize)> {
    let first = *b.first().filter(|x| **x != 0)?;
    let n = first.leading_zeros() as usize + 1;
    let rest = b.get(1..n).filter(|_| n <= most)?;
    let head = if strip { first as u64 & ((1 << (8 - n)) - 1) } else { first as u64 };
    Some((rest.iter().fold(head, |v, x| v << 8 | *x as u64), n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use ts_contract::{PaceRule, PaceSpeed};

    const MB: f64 = 1e6 / 8.0;
    const RATE: f64 = 103.0 * MB;

    /// Правила владельца при интернете 500 Мбит/с.
    fn rules() -> Pace {
        let s = Duration::from_secs;
        let r = |until, fixed: f64, bitrates| PaceRule { until, speed: PaceSpeed { fixed: fixed * MB, bitrates } };
        Pace {
            rules: vec![r(Until::Time(s(300)), 350.0, 0.0), r(Until::Time(s(600)), 250.0, 0.0), r(Until::Always, 0.0, 1.5)],
            smooth: s(120),
            slow_down: s(10),
            speed_up: s(2),
            player_gap: s(10),
        }
    }

    fn film() -> Film {
        Film { bitrate: Some(RATE), ..Film::default() }
    }

    fn minutes(m: f64) -> Ahead {
        Ahead { bytes: (m * 60.0 * RATE) as u64, to_end: false }
    }

    #[test]
    fn speed_by_stock() {
        let (mut c, f) = (rules(), film());
        for (m, want, calm) in [
            (0.0, 350.0, false),
            (5.0, 350.0, false),
            (6.0, 300.0, false),
            (7.0, 250.0, false),
            (10.0, 250.0, false),
            (11.0, 202.25, true),
            (12.0, 154.5, true),
            (40.0, 154.5, true),
        ] {
            let got = f.target(&c, minutes(m));
            assert!((got.0 / MB - want).abs() < 0.01 && got.1 == calm, "запас {m} мин: {:?}", got);
        }
        let mut before = 350.0 * MB;
        for i in 0..1500 {
            let got = f.target(&c, minutes(i as f64 / 100.0)).0;
            assert!(got <= before && before - got < MB, "скачок у {i}");
            before = got;
        }
        c.smooth = Duration::ZERO;
        assert!((f.target(&c, minutes(5.01)).0 / MB - 250.0).abs() < 0.01, "без smooth — обычные ступени");
    }

    #[test]
    fn speed_moves_smoothly_and_jumps_after_a_seek() {
        let (c, mut f, mut now) = (rules(), film(), 60 * SEC);
        let mut run = |f: &mut Film, m: f64, secs: f64| {
            for _ in 0..(secs * 4.0) as usize {
                now += 250_000;
                f.step(&c, minutes(m), 0.0, now);
            }
            f.speed / MB
        };
        assert_eq!(run(&mut f, 0.0, 1.0), 350.0);
        assert!(run(&mut f, 20.0, 1.0) > 320.0, "запас вырос рывком, скорость — нет");
        assert!((run(&mut f, 20.0, 60.0) - 154.5).abs() < 1.0);
        assert_eq!(run(&mut f, 0.0, 0.25), 350.0, "после перемотки сразу полная");
        run(&mut f, 8.0, 60.0);
        assert!(run(&mut f, 5.5, 6.0) > 315.0, "запас тает — скорость растёт");
    }

    /// Интернет 100, фильм 80: по правилу 0,7 плеер вставал бы на каждой восьмой секунде.
    #[test]
    fn slow_line_and_a_heavy_film() {
        let r = |until, fixed: f64, bitrates| PaceRule { until, speed: PaceSpeed { fixed: fixed * MB, bitrates } };
        let s = Duration::from_secs;
        let c = Pace {
            rules: vec![r(Until::Time(s(300)), 70.0, 0.0), r(Until::Time(s(600)), 50.0, 0.0), r(Until::Always, 0.0, 1.5)],
            ..rules()
        };
        let play = |lift: bool| {
            let (mut f, rate) = (Film { bitrate: Some(80.0 * MB), ..Film::default() }, 80.0 * MB);
            let (mut stock, mut lost, mut real) = (0.0f64, 0.0, 0.0);
            for i in 1..2400u64 {
                let a = Ahead { bytes: stock as u64, to_end: false };
                let was = f.speed;
                let waits = stock < rate / 4.0;
                if waits && lift {
                    f.wait(a, i * 250_000);
                } else {
                    f.step(&c, a, real, i * 250_000);
                    assert!(!was.is_finite() || i == 1 || (f.speed - was).abs() < 5.0 * MB, "скачок {} → {}", was / MB, f.speed / MB);
                }
                real = f.speed.min(100.0 * MB);
                stock += real / 4.0;
                let eaten = stock.min(rate / 4.0);
                lost += 0.25 - eaten / rate;
                stock -= eaten;
            }
            lost
        };
        let (before, after) = (play(false), play(true));
        assert!(before > 60.0 && after < 1.0, "ждал из 600 с: по правилам {before:.1}, со снятым пределом {after:.1}");
    }

    #[test]
    fn unknown_bitrate_keeps_the_first_speed() {
        let c = rules();
        let f = Film::default();
        assert_eq!(f.target(&c, Ahead { bytes: 20 << 30, to_end: false }), (350.0 * MB, false));
        // Скачано до конца — битрейт для второго правила не нужен, для третьего нужен.
        assert_eq!(f.target(&c, Ahead { bytes: 5, to_end: true }), (250.0 * MB, false));
    }

    #[test]
    fn rules_by_size_and_without_a_first_limit() {
        let r = |until, fixed: f64, bitrates| PaceRule { until, speed: PaceSpeed { fixed: fixed * MB, bitrates } };
        let mut c = Pace { rules: vec![r(Until::Size(4 << 30), 300.0, 0.0), r(Until::Always, 100.0, 0.0)], ..rules() };
        let at = |c: &Pace, gb: u64| Film::default().target(c, Ahead { bytes: gb << 30, to_end: false }).0 / MB;
        assert_eq!((at(&c, 3), at(&c, 5), at(&c, 6)), (300.0, 100.0, 100.0));
        c.rules[0].speed = PaceSpeed { fixed: 0.0, bitrates: 2.0 }; // битрейт неизвестен — предела нет
        assert_eq!((at(&c, 3), at(&c, 5)), (f64::INFINITY, 100.0));
        let mut f = Film::default();
        for (i, gb) in [3, 5, 3, 5].into_iter().enumerate() {
            f.step(&c, Ahead { bytes: gb << 30, to_end: false }, 0.0, (i as u64 + 1) * SEC);
            assert!(!f.speed.is_nan());
        }
    }

    #[test]
    fn bitrate_from_reading() {
        let (mut m, mut total, mut got) = (Meter::default(), 0, None);
        for s in 1..200u64 {
            // сначала буфер, потом по 10 МБ раз в две секунды, посреди — пауза на полминуты
            total += if s < 20 {
                50_000_000
            } else if (100..130).contains(&s) || s % 2 == 0 {
                0
            } else {
                10_000_000
            };
            got = m.add(total, 60 * SEC + s * SEC).or(got);
        }
        let got = got.unwrap();
        assert!((got - 5e6).abs() < 3e5, "{got}");
    }

    #[test]
    fn duration_from_the_header() {
        let el = |id: &[u8], body: &[u8]| [id, &(body.len() as u32 | 0x1000_0000).to_be_bytes(), body].concat();
        let ebml = el(b"\x1A\x45\xDF\xA3", &[0x42, 0x86, 0x81, 1]);
        let void = el(b"\xEC", &[0; 300]);
        let scale = el(b"\x2A\xD7\xB1", &[0x0F, 0x42, 0x40]);
        let segment = b"\x18\x53\x80\x67\x01\xFF\xFF\xFF\xFF\xFF\xFF\xFF".to_vec(); // размер неизвестен
        let info = |b: &[u8]| el(b"\x15\x49\xA9\x66", b);
        let long =
            [ebml.clone(), segment.clone(), void.clone(), info(&[scale, el(b"\x44\x89", &7_200_000f64.to_be_bytes())].concat())].concat();
        let short = [ebml.clone(), segment.clone(), info(&el(b"\x44\x89", &7_200_000f32.to_be_bytes())), vec![0; 100]].concat();
        assert_eq!((duration(&long), duration(&short)), (Some(7200.0), Some(7200.0)));
        for i in 0..long.len() {
            duration(&long[..i]);
            let mut bad = long.clone();
            bad[i] ^= 0xFF;
            duration(&bad);
        }
        for b in [&b""[..], &[0; 1000], b"\0\0\0\x20ftypisom", &[ebml, segment, void].concat()] {
            assert_eq!(duration(b), None);
        }
    }

    #[test]
    fn duration_from_an_mp4() {
        let el = |kind: &[u8; 4], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes(), &kind[..], body].concat();
        let short = el(b"mvhd", &[&[0; 12][..], &600u32.to_be_bytes(), &(600 * 7200u32).to_be_bytes(), &[0; 80]].concat());
        let film = [el(b"ftyp", b"isom\0\0\x02\0"), el(b"free", &[0; 9]), el(b"moov", &[short, el(b"trak", &[0; 500])].concat())].concat();
        assert_eq!(head(&film), Some(Head::Lasts(7200.0)));
        // Большие числа, другой порядок в moov, размер mdat восемью байтами.
        let long = el(b"mvhd", &[&[1][..], &[0; 19], &90_000u32.to_be_bytes(), &(90_000 * 5400u64).to_be_bytes(), &[0; 80]].concat());
        let moov = el(b"moov", &[el(b"udta", &[0; 40]), long].concat());
        let start = [el(b"ftyp", b"isom"), [&[0, 0, 0, 1][..], b"mdat", &(40u64 << 30).to_be_bytes(), &[7; 5000]].concat()].concat();
        assert_eq!((head(&start), head(&moov)), (Some(Head::Further(12 + (40 << 30))), Some(Head::Lasts(5400.0))));
        // Сам фильм: сначала начало, потом конец; битрейт известен без единой секунды просмотра.
        let mut f = Film::new((100, 100 + (41 << 30)));
        f.asked = true;
        f.found(head(&start).unwrap());
        assert_eq!((f.look, f.asked, f.exact()), (112 + (40 << 30), false, None));
        f.found(head(&moov).unwrap());
        assert_eq!(f.exact(), Some((41u64 << 30) as f64 / 5400.0));
        // Чужие размеры не уводят за файл и не водят по кругу.
        let mut f = Film::new((0, 1000));
        (0..100).for_each(|_| f.found(Head::Further(10)));
        f.found(Head::Further(u64::MAX));
        assert_eq!(f.look, 10 * HOPS as u64);
        for all in [&film, &moov, &start[..200].to_vec()] {
            for i in 0..all.len() {
                head(&all[..i]);
                for x in [0, 1, 0x7F, 0xFF] {
                    let mut bad = all.clone();
                    bad[i] = x;
                    head(&bad);
                }
            }
        }
        let mut seed = 1u64;
        for _ in 0..20_000 {
            let mut b = film[..64].to_vec();
            for _ in 0..4 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                b[(seed >> 33) as usize % 64] = (seed >> 48) as u8;
            }
            head(&b);
        }
        for none in [&b""[..], &[0; 1000], b"\0\0\0\x04ftyp\0\0\0\0", b"\0\0\0\x10moov\0\0\0\x08mvhd", &[b'a'; 1000]] {
            assert_eq!(head(none), None);
        }
    }
}
