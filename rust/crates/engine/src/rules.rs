//! Счётчики, по которым принимаются решения о пире: скорость за 2 с, очередь запросов, оценка за 20 с.

use std::sync::OnceLock;
use std::time::{Duration, Instant};
use ts_contract::Tuning;

pub const SEC: u64 = 1_000_000;

/// Микросекунды от запуска; начинаются с минуты, чтобы ноль значил «никогда».
pub fn now() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64 + 60 * SEC
}

/// Секунды UNIX.
pub fn unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Числа из `[urgent]`, `[expert]` и `[known_peers]`, по которым выбирают пиров. Времена — в микросекундах.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Сколько плеер ждёт блок, прежде чем просим его у второго, и у скольких просим сразу.
    pub hedge: u64,
    pub copies: usize,
    /// За какое время считать, кто отдаст блок раньше.
    pub window: u64,
    /// Столько блоков сразу просим у пира, который раньше отдавал быстро.
    pub good_queue: usize,
    /// Доля самых быстрых, которых не меняем, и не меньше скольких.
    pub top_share: f64,
    pub top_min: usize,
    /// Просили, а он столько молчит; столько не разрешает качать.
    pub silent: u64,
    pub choked: u64,
    /// Столько новичка не меняем за медленность.
    pub prove: u64,
    pub replace: u64,
    /// Скольких новых сразу проверяем вместо работающих.
    pub trials: usize,
    /// С такой скорости, байт/с, пир хороший.
    pub good_speed: f64,
    /// Сколько ждать рукопожатия после соединения.
    pub handshake: u64,
}

impl Limits {
    pub fn new(t: &Tuning) -> Limits {
        let us = |d: Duration| d.as_micros() as u64;
        Limits {
            hedge: us(t.urgent_delay),
            copies: t.urgent_copies as usize,
            window: us(t.urgent_window),
            good_queue: t.good_queue as usize,
            top_share: t.top_share,
            top_min: t.top_min,
            silent: us(t.silent_after),
            choked: us(t.choked_after),
            prove: us(t.prove_time),
            replace: us(t.replace_every),
            trials: t.trials,
            good_speed: t.good_speed as f64,
            handshake: us(t.handshake_timeout),
        }
    }

    /// Скольких самых быстрых из `n` не трогаем: долю, но не меньше `top_min` и не больше половины.
    pub fn top(&self, n: usize) -> usize {
        // Вычитаем погрешность: 7 % от ста — это 7, а не 8.
        let share = (n as f64 * self.top_share - 1e-9).ceil() as usize;
        share.max(self.top_min).min((n / 2).max(1))
    }

    /// Свой счётчик скорости, если её меряют не за обычные 2 с.
    pub fn quick(&self) -> Option<Recent> {
        (self.window != WINDOW).then(|| Recent::over(self.window))
    }
}

impl Default for Limits {
    fn default() -> Limits {
        Limits::new(&Tuning::default())
    }
}

const WINDOW: u64 = 2 * SEC;

/// Блоки за последние 2 с или за другое время, десятью частями.
pub struct Recent {
    b: [u32; 10],
    epoch: u64,
    /// Длина одной части.
    part: u64,
    /// Когда пришёл первый блок.
    since: u64,
    pub last: u64,
}

impl Default for Recent {
    fn default() -> Recent {
        Recent::over(WINDOW)
    }
}

impl Recent {
    fn over(window: u64) -> Recent {
        Recent { b: [0; 10], epoch: 0, part: window / 10, since: 0, last: 0 }
    }

    fn advance(&mut self, now: u64) {
        let e = now / self.part;
        if e - self.epoch >= 10 {
            self.b = [0; 10];
        } else {
            for x in self.epoch + 1..=e {
                self.b[(x % 10) as usize] = 0;
            }
        }
        self.epoch = e;
    }

    pub fn add(&mut self, now: u64) {
        self.add_many(1, now);
    }

    pub fn add_many(&mut self, n: u32, now: u64) {
        if now / self.part != self.epoch {
            self.advance(now);
        }
        self.b[(self.epoch % 10) as usize] += n;
        if self.since == 0 {
            self.since = now;
        }
        self.last = now;
    }

    pub fn per_sec(&mut self, now: u64) -> f64 {
        self.advance(now);
        // Окно длиннее обычного ещё не набралось: делим на прошедшее, иначе новичок целую минуту казался бы медленным.
        let span = (now - self.since).max(WINDOW).min(self.part * 10);
        self.b.iter().sum::<u32>() as f64 / (span as f64 / 1e6)
    }
}

/// Сколько блоков держать у пира.
#[derive(Default)]
pub struct Queue {
    pub start: usize,
    chunks: usize,
    probe: (u32, u32),
    probe_at: u64,
    pub rtt: u64,
    saved: f64,
    resumed: u64,
    /// Когда пришёл первый блок.
    first: u64,
}

pub const MAX_QUEUE: usize = 250;
/// Столько смотрим на новичка, прежде чем снять лишнее; терпим очередь на `TOO_LONG` с, оставляем на `KEEP` с.
const LOOK: u64 = SEC;
const TOO_LONG: f64 = 3.0;
const KEEP: f64 = 2.0;

impl Queue {
    pub fn on_request(&mut self, r: (u32, u32), empty: bool, last: u64, now: u64) {
        if empty && self.chunks != 0 && now - last > 2 * SEC {
            self.resumed = now;
        }
        if self.probe_at == 0 || now - self.probe_at > 2 * SEC {
            (self.probe, self.probe_at) = (r, now);
        }
    }

    pub fn on_chunk(&mut self, r: (u32, u32), now: u64) {
        self.chunks += 1;
        if self.first == 0 {
            self.first = now;
        }
        if self.probe_at != 0 && r == self.probe {
            let d = now - self.probe_at;
            self.rtt = if self.rtt == 0 { d } else { self.rtt.min(d) };
            self.probe_at = 0;
        }
    }

    /// Аванс оказался велик: сколько из `len` блоков оставить, остальное пир отдаст слишком поздно.
    /// Дальше очередь считаем только по скорости.
    pub fn surplus(&mut self, len: usize, speed: &Speed, now: u64) -> Option<usize> {
        let rate = speed.mean(now);
        if self.chunks == 0 || !self.starting() || speed.waits(now) < LOOK || len as f64 <= rate * TOO_LONG {
            return None;
        }
        self.start = 0;
        Some(((rate * KEEP) as usize).max(2))
    }

    /// Пир ещё не показал себя: очередь ему дана авансом.
    fn starting(&self) -> bool {
        self.chunks < self.start
    }

    pub fn size(&mut self, recent: &mut Recent, now: u64) -> usize {
        let mut rate = recent.per_sec(now);
        if now - self.resumed <= 2 * SEC && self.resumed != 0 {
            rate = rate.max(self.saved);
        } else if self.chunks > 0 && rate > 0.0 {
            self.saved = rate;
        }
        // Среднее за 2 с у новичка занижено, и быстрый пир простаивал бы: считаем от первого блока. Первые блоки
        // приходят пачкой, поэтому очередь растёт не больше чем на два блока за каждый присланный.
        let (span, age) = ((500_000 + self.rtt.min(400_000)) as f64 / 1e6, now.saturating_sub(self.first));
        if self.first != 0 && age < 2 * SEC {
            let young = self.chunks as f64 * 1e6 / age.max(100_000) as f64;
            rate = rate.max(young.min((self.start + 2 * self.chunks) as f64 / span));
        }
        let n = ((rate * span) as usize + 1).min(MAX_QUEUE);
        if self.starting() { n.max(self.start.min(MAX_QUEUE)) } else { n }
    }
}

const STEP: u64 = 2 * SEC;
/// Столько ждём, пока новый пир расскажет, что у него есть.
pub const SILENT: u64 = 15 * SEC;

/// Блоки за 20 с и сколько времени мы их ждали. Время без наших запросов не в счёт: пир не
/// виноват, что его не просили.
#[derive(Default)]
pub struct Speed {
    chunks: [u32; 10],
    busy: [u64; 10],
    epoch: u64,
    since: u64,
    last: u64,
    /// То же за всё время: сколько блоков прислал и сколько мы их ждали.
    all: u32,
    spent: u64,
    /// Когда начали ждать в этот раз.
    from: u64,
    /// С какого времени он не отвечал на просьбы, если их из-за этого сняли: молчит, пока не пришлёт блок.
    pub mute: Option<u64>,
}

impl Speed {
    fn settle(&mut self, now: u64) {
        let e = now / STEP;
        if e - self.epoch >= 10 {
            (self.chunks, self.busy) = ([0; 10], [0; 10]);
        } else {
            for x in self.epoch + 1..=e {
                self.chunks[(x % 10) as usize] = 0;
                self.busy[(x % 10) as usize] = 0;
            }
        }
        self.epoch = e;
        if self.since == 0 {
            return;
        }
        self.spent += now - self.since;
        let mut from = self.since.max(e.saturating_sub(9) * STEP);
        while from < now {
            let x = from / STEP;
            let to = ((x + 1) * STEP).min(now);
            self.busy[(x % 10) as usize] += to - from;
            from = to;
        }
        self.since = now;
    }

    pub fn add(&mut self, now: u64) {
        if now / STEP != self.epoch {
            self.settle(now);
        }
        self.chunks[(self.epoch % 10) as usize] += 1;
        self.all += 1;
        (self.last, self.mute) = (now, None);
    }

    /// Есть ли у пира наши запросы.
    pub fn waiting(&mut self, on: bool, now: u64) {
        if on && self.since == 0 {
            self.settle(now);
            (self.since, self.last, self.from) = (now, now, now);
        } else if !on && self.since != 0 {
            self.settle(now);
            self.since = 0;
        }
    }

    /// Сколько всего ждали от него блоков; простой без просьб не в счёт.
    fn spent(&self, now: u64) -> u64 {
        self.spent + if self.since == 0 { 0 } else { now - self.since }
    }

    /// Сколько ждём без перерыва: после перемотки судить о пире снова рано.
    fn waits(&self, now: u64) -> u64 {
        if self.since == 0 { 0 } else { now - self.from }
    }

    /// Блоков в секунду за всё это время: после паузы и полного кэша быстрый остаётся быстрым.
    pub fn mean(&self, now: u64) -> f64 {
        self.all as f64 * 1e6 / self.spent(now).max(300_000) as f64
    }

    /// `None` — ждали меньше 3 с, судить рано.
    pub fn per_sec(&mut self, now: u64) -> Option<f64> {
        self.settle(now);
        let busy: u64 = self.busy.iter().sum();
        (busy >= 3 * SEC).then(|| self.chunks.iter().sum::<u32>() as f64 / (busy as f64 / 1e6))
    }

    /// Просили, а он молчит дольше `after`.
    pub fn silent(&self, after: u64, now: u64) -> bool {
        self.mute.is_some_and(|t| now - t > after) || self.since != 0 && now - self.last > after
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Пир забыл просьбы, их сняли и дали новые: молчащим он остаётся, пока не пришлёт блок.
    #[test]
    fn new_requests_do_not_clear_a_mute_peer() {
        let mut s = Speed::default();
        s.waiting(true, SEC);
        assert!(!s.silent(SILENT, 2 * SEC));
        s.mute = Some(SEC);
        s.waiting(false, 21 * SEC);
        s.waiting(true, 21 * SEC);
        assert!(s.silent(SILENT, 22 * SEC));
        assert!(!s.silent(60 * SEC, 22 * SEC) && s.silent(60 * SEC, 62 * SEC), "в настройке — минута");
        s.add(63 * SEC);
        assert!(!s.silent(SILENT, 64 * SEC));
    }

    /// Час паузы скорость не портит, а ожидание без ответа — портит.
    #[test]
    fn a_pause_does_not_make_a_peer_slow() {
        let mut s = Speed::default();
        s.waiting(true, 60 * SEC);
        (1..=100).for_each(|i| s.add(60 * SEC + i * 20_000));
        s.waiting(false, 62 * SEC);
        assert_eq!((s.mean(62 * SEC), s.mean(3662 * SEC), s.spent(3662 * SEC)), (50.0, 50.0, 2 * SEC));
        s.waiting(true, 3662 * SEC);
        assert_eq!(s.mean(3670 * SEC), 10.0);
        s.per_sec(3670 * SEC);
        assert_eq!(s.mean(3670 * SEC), 10.0, "время не посчитано дважды");
    }

    /// Окно короче — остановку видно раньше; обычное считает ровно 2 с.
    #[test]
    fn speed_is_measured_over_the_window() {
        let usual = Limits::default();
        assert!(usual.quick().is_none());
        let (mut r, mut q) = (Recent::default(), Limits { window: SEC / 2, ..usual }.quick().unwrap());
        for i in 0..100 {
            [&mut r, &mut q].into_iter().for_each(|x| x.add(60 * SEC + i * 10_000));
        }
        assert_eq!(r.per_sec(61 * SEC), 50.0);
        assert!((90.0..=110.0).contains(&q.per_sec(61 * SEC - 1)), "{}", q.per_sec(61 * SEC - 1));
        assert_eq!((q.per_sec(61 * SEC + SEC / 2), r.per_sec(61 * SEC + SEC / 2)), (0.0, 50.0));
        // минута ещё не прошла, а скорость уже видна
        let mut long = Limits { window: 60 * SEC, ..usual }.quick().unwrap();
        (0..400).for_each(|i| long.add(60 * SEC + i * 10_000));
        assert_eq!(long.per_sec(64 * SEC), 100.0);
    }

    #[test]
    fn how_many_of_the_fastest_are_kept() {
        let usual = Limits::default();
        let old = |n: usize| n.div_ceil(4).max(10).min((n / 2).max(1));
        assert!((0..=1000).all(|n| usual.top(n) == old(n)), "обычные значения — прежнее правило");
        let top = |share, min, n| Limits { top_share: share, top_min: min, ..usual }.top(n);
        assert_eq!((top(0.07, 1, 100), top(0.5, 1, 100), top(0.01, 30, 100), top(0.01, 90, 100)), (7, 50, 30, 50));
    }

    /// Скорость новичка видна сразу, а не через 2 с: быстрому просим много, медленному — нет.
    #[test]
    fn queue_of_a_new_peer_follows_its_speed() {
        let run = |gap: u64, till: u64| {
            let (mut q, mut r, t) = (Queue { start: 4, ..Queue::default() }, Recent::default(), 60 * SEC);
            q.on_request((0, 0), true, 0, t);
            for i in 0..=till / gap {
                r.add(t + 30_000 + i * gap);
                q.on_chunk((0, i as u32), t + 30_000 + i * gap);
            }
            q.size(&mut r, t + 30_000 + till)
        };
        assert!((100..=250).contains(&run(3_000, 300_000)), "{}", run(3_000, 300_000));
        assert!((2..=8).contains(&run(110_000, 1_000_000)), "{}", run(110_000, 1_000_000));
        // Первая пачка пришла разом: это ещё не скорость.
        assert!(run(100, 700) <= 21, "{}", run(100, 700));
    }
}
