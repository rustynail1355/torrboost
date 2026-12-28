//! Устройство не успевает: качаем медленнее. Пиров не убираем: по замерам нагрузку
//! определяет скорость, а не их число, и с 20 пирами вместо 50 процессор занят так же, а фильм начинается позже.
//! Считаем и чужую работу: на телевизоре рядом лаунчер и плеер, и процессор нужнее им.

use crate::rules::SEC;

/// Процессор занят больше — перегрузка; меньше `COOL` — отпустило.
const HOT: f64 = 0.9;
const COOL: f64 = 0.75;
/// Поток сети отстал от срока настолько — процессора не хватает нам самим.
const LATE: u64 = 50_000;
/// Перегрузка столько подряд — следующий шаг, спокойно столько подряд — шаг назад.
const HOLD: u64 = 10 * SEC;
const REST: u64 = 30 * SEC;
/// Скорость по шагам, в битрейтах фильма.
const SPEEDS: [f64; 3] = [3.0, 2.0, 1.5];
/// Медленнее качаем только с таким запасом, с: пока его нет, скорость нужнее всего.
pub const STOCK: f64 = 30.0;

#[derive(Default)]
pub struct Strain {
    step: usize,
    /// С какого времени перегрузка и с какого спокойно; 0 — сейчас не так.
    hot: u64,
    cool: u64,
}

impl Strain {
    /// Раз в секунду. `load` — занятая доля процессора, если система её говорит; `late` — худшее опоздание;
    /// `stocked` — запас есть у всех, кто смотрит: иначе нынешний шаг ещё не действует и следующий делать рано.
    /// `true` — шаг сменился.
    pub fn check(&mut self, load: Option<f64>, late: u64, stocked: bool, now: u64) -> bool {
        let was = self.step;
        if load.is_some_and(|v| v >= HOT) || late >= LATE {
            self.cool = 0;
            if self.hot == 0 || !stocked {
                self.hot = now;
            } else if now - self.hot >= HOLD {
                (self.step, self.hot) = ((self.step + 1).min(SPEEDS.len()), now);
            }
        } else {
            self.hot = 0;
            if self.step == 0 || load.is_some_and(|v| v > COOL) {
                self.cool = 0;
            } else if self.cool == 0 {
                self.cool = now;
            } else if now - self.cool >= REST {
                (self.step, self.cool) = (self.step - 1, now);
            }
        }
        self.step != was
    }

    pub fn on(&self) -> bool {
        self.step > 0
    }

    /// Не быстрее стольких битрейтов.
    pub fn speed(&self) -> Option<f64> {
        self.step.checked_sub(1).map(|i| SPEEDS[i])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Что меняется за `secs` секунд: (секунда, скорость).
    fn run(s: &mut Strain, from: u64, secs: u64, load: f64, stocked: bool) -> Vec<(u64, Option<f64>)> {
        let mut out = vec![];
        for t in 0..secs {
            if s.check(Some(load), 0, stocked, (1000 + from + t) * SEC) {
                out.push((t, s.speed()));
            }
        }
        out
    }

    #[test]
    fn slows_down_in_steps_and_returns_when_it_is_calm() {
        let mut s = Strain::default();
        assert_eq!(run(&mut s, 0, 300, 0.95, true), [(10, Some(3.0)), (20, Some(2.0)), (30, Some(1.5))]);
        assert_eq!(run(&mut s, 300, 100, 0.8, true), [], "между порогами остаёмся как есть");
        assert_eq!(run(&mut s, 400, 130, 0.3, true), [(30, Some(2.0)), (60, Some(3.0)), (90, None)]);
        assert!(!s.on());
    }

    #[test]
    fn without_a_stock_speed_is_not_touched() {
        let mut s = Strain::default();
        assert_eq!(run(&mut s, 0, 100, 1.0, false), []);
        assert_eq!(run(&mut s, 100, 15, 1.0, true), [(9, Some(3.0))]);
        assert_eq!(run(&mut s, 115, 100, 1.0, false), [], "запас растаял: следующего шага нет");
    }

    /// Система загрузку не говорит (Android) — судим по опозданию; короткий всплеск не считается.
    #[test]
    fn being_late_is_enough_but_not_a_short_burst() {
        let mut s = Strain::default();
        assert!((0..100).all(|t| !s.check(None, if t % 9 == 8 { 0 } else { LATE }, true, (1000 + t) * SEC)));
        assert!((100..111).any(|t| s.check(None, LATE, true, (1000 + t) * SEC)));
    }
}
