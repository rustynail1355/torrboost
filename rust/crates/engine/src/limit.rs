//! Сколько пиров держать: обычно столько, сколько в настройке, а на слабой раздаче, где все места заняты и скорости
//! не хватает, до двух раз больше.

use crate::rules::SEC;

/// Не хватает столько подряд — добавляем мест.
const LACK: u64 = SEC;
/// Плеер ждал недавно: он двигается по блоку, и между блоками кажется, что всё хорошо.
const WAITED: u64 = SEC;
/// Быстрее стольких битрейтов — скорости хватает: запас растёт.
const ENOUGH: f64 = 1.5;
/// Запас, с которым лишние места больше не нужны, с.
const PLENTY: f64 = 600.0;

/// Что делает плеер.
#[derive(Clone, Copy, PartialEq)]
pub enum Player {
    /// Фильм закрыли.
    Gone,
    /// Соединения нет: плеер переоткрывает его, например при перемотке.
    Away,
    /// Давно не читает: пауза или полный запас у самого плеера.
    Paused,
    Reads,
}

/// Что сейчас с просмотром.
pub struct Sight {
    pub player: Player,
    /// Плеер ждёт данных.
    pub waits: bool,
    /// Качаем, байт/с, и сколько разрешено.
    pub speed: f64,
    pub limit: f64,
    /// Байт в секунде фильма, если уже известно.
    pub bitrate: Option<f64>,
    /// Байт впереди плеера.
    pub ahead: u64,
    /// В кэше есть что докачивать. Иначе качаем не быстрее, чем плеер читает, и это не нехватка.
    pub room: bool,
    /// Все места заняты, и есть кому звонить.
    pub full: bool,
    /// Устройство не успевает: мест не прибавляем.
    pub tired: bool,
}

#[derive(Default)]
pub struct Limit {
    usual: usize,
    extra: usize,
    waited: u64,
    /// С какого времени не хватает; 0 — хватает.
    lack: u64,
    last: u64,
}

impl Limit {
    pub fn new(usual: usize) -> Limit {
        Limit { usual, ..Limit::default() }
    }

    pub fn usual(&self) -> usize {
        self.usual
    }

    pub fn now(&self) -> usize {
        self.usual + self.extra
    }

    /// Говорит, сколько теперь мест, если их число сменилось.
    pub fn step(&mut self, s: &Sight, now: u64) -> Option<usize> {
        let past = now - std::mem::replace(&mut self.last, now);
        match s.player {
            Player::Gone => {
                (self.lack, self.waited) = (0, 0);
                return (std::mem::take(&mut self.extra) != 0).then(|| self.now());
            }
            // Счёт не теряем, но и время без плеера не считаем.
            Player::Away => {
                for t in [&mut self.lack, &mut self.waited].into_iter().filter(|t| **t != 0) {
                    *t += past;
                }
                return None;
            }
            Player::Paused | Player::Reads => {}
        }
        if s.waits {
            self.waited = now;
        }
        let waited = self.waited != 0 && now - self.waited < WAITED;
        if !waited && s.bitrate.is_some_and(|b| s.ahead as f64 > PLENTY * b && (s.speed >= b || !s.room)) {
            self.lack = 0;
            return (std::mem::take(&mut self.extra) != 0).then(|| self.now());
        }
        let slow = match s.bitrate {
            // Быстрый, но ждёт — застрял один кусок: новые пиры не помогут.
            Some(b) => s.speed < ENOUGH * b && (waited || s.room && s.ahead as f64 <= PLENTY * b),
            None => waited,
        };
        // Упёрлись в разрешённую скорость — новые пиры её не прибавят.
        let slow = slow && s.player == Player::Reads && s.speed < 0.9 * s.limit;
        if !slow || !s.full || s.tired || self.extra >= self.usual {
            self.lack = 0;
            return None;
        }
        if self.lack == 0 {
            self.lack = now;
        }
        if now - self.lack < LACK {
            return None;
        }
        self.lack = now;
        self.extra = (self.extra + self.usual.div_ceil(5)).min(self.usual);
        Some(self.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 1000 * SEC;
    const B: f64 = 5e6;

    fn weak() -> Sight {
        Sight {
            player: Player::Reads,
            waits: false,
            speed: B,
            limit: f64::INFINITY,
            bitrate: Some(B),
            ahead: 0,
            room: true,
            full: true,
            tired: false,
        }
    }

    /// Проходит `secs` секунд по 0,1 с; что получилось на каждом изменении.
    fn run(l: &mut Limit, s: &Sight, from: u64, secs: u64) -> Vec<usize> {
        (0..secs * 10).filter_map(|i| l.step(s, T + from * SEC + i * SEC / 10)).collect()
    }

    #[test]
    fn grows_by_ten_up_to_twice_and_returns() {
        let mut l = Limit::new(50);
        assert_eq!(run(&mut l, &weak(), 0, 60), [60, 70, 80, 90, 100]);
        // Скорости стало хватать, но запас ещё мал: места остаются.
        assert_eq!(run(&mut l, &Sight { speed: 3.0 * B, ..weak() }, 60, 60), []);
        assert_eq!(l.now(), 100);
        assert_eq!(run(&mut l, &Sight { speed: 3.0 * B, ahead: (601.0 * B) as u64, ..weak() }, 120, 1), [50]);
        // Фильм скачан до конца, качать нечего.
        assert_eq!(run(&mut l, &weak(), 121, 6).last(), Some(&100));
        assert_eq!(run(&mut l, &Sight { speed: 0.0, room: false, ahead: (601.0 * B) as u64, ..weak() }, 130, 5), [50]);
        // Запас большой, но тает: назад не спешим и вверх тоже.
        assert_eq!(run(&mut l, &Sight { speed: 0.5 * B, ahead: (601.0 * B) as u64, ..weak() }, 180, 60), []);
    }

    #[test]
    fn stays_when_more_peers_would_not_help() {
        for s in [
            Sight { full: false, ..weak() },
            Sight { limit: 1.05 * B, ..weak() },
            Sight { speed: 1.6 * B, ..weak() },
            Sight { bitrate: None, ..weak() },
            Sight { room: false, ..weak() },
            Sight { player: Player::Paused, speed: 0.0, ..weak() },
            Sight { waits: true, speed: 1.6 * B, ..weak() },
            Sight { tired: true, waits: true, ..weak() },
        ] {
            assert_eq!(run(&mut Limit::new(50), &s, 0, 60), []);
        }
    }

    #[test]
    fn a_closed_film_gives_the_places_back() {
        let mut l = Limit::new(50);
        let s = Sight { waits: true, bitrate: None, ..weak() };
        assert_eq!(run(&mut l, &s, 0, 10), [60, 70, 80, 90, 100]);
        assert_eq!(run(&mut l, &Sight { player: Player::Paused, waits: false, ..weak() }, 10, 60), [], "пауза");
        assert_eq!(run(&mut l, &Sight { player: Player::Gone, waits: false, ..weak() }, 70, 10), [50]);
    }

    /// Соединение рвётся каждые полсекунды: нехватка всё равно видна, но время без плеера в неё не входит.
    #[test]
    fn a_reconnect_does_not_reset_the_count() {
        let mut l = Limit::new(50);
        let away = |i: u64| i % 10 >= 5;
        let s = |i: u64| Sight { player: if away(i) { Player::Away } else { Player::Reads }, waits: !away(i), bitrate: None, ..weak() };
        let v: Vec<u64> = (0..100).filter(|&i| l.step(&s(i), T + i * SEC / 10).is_some()).collect();
        assert_eq!((v.len(), l.now()), (4, 90), "{v:?}");
    }

    /// Битрейт неизвестен, плеер получает по блоку раз в полсекунды: это всё равно нехватка.
    #[test]
    fn a_waiting_player_is_enough() {
        let mut l = Limit::new(25);
        let s = |i: u64| Sight { waits: i.is_multiple_of(5), bitrate: None, ..weak() };
        let v: Vec<usize> = (0..300).filter_map(|i| l.step(&s(i), T + i * SEC / 10)).collect();
        assert_eq!(v, [30, 35, 40, 45, 50]);
    }
}
