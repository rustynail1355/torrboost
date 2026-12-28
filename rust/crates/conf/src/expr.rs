//! Значения в файле настроек: числа с единицами, переменные, + - * / и скобки. У значения есть
//! вид (скорость, объём, время, просто число), чтобы «5 min + 3 GB» было ошибкой.

use std::collections::HashMap;
use std::iter::Peekable;
use std::str::Chars;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Number,
    /// Байты.
    Size,
    /// Секунды.
    Time,
    /// Байты в секунду.
    Rate,
}

impl Unit {
    pub fn example(self) -> &'static str {
        match self {
            Unit::Number => "50 или 70%",
            Unit::Size => "45 GB",
            Unit::Time => "5 min",
            Unit::Rate => "350 Mbit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub v: f64,
    pub unit: Unit,
}

pub type Vars = HashMap<String, Value>;

const DEPTH: usize = 50;

fn unit(name: &str) -> Option<(f64, Unit)> {
    use Unit::*;
    Some(match name.to_lowercase().as_str() {
        "kbit" | "кбит" => (1e3 / 8., Rate),
        "mbit" | "мбит" => (1e6 / 8., Rate),
        "gbit" | "гбит" => (1e9 / 8., Rate),
        "kb" | "кб" => (1024., Size),
        "mb" | "мб" => (1048576., Size),
        "gb" | "гб" => (1073741824., Size),
        "tb" | "тб" => (1099511627776., Size),
        "s" | "sec" | "с" | "сек" => (1., Time),
        "min" | "мин" => (60., Time),
        "h" | "ч" => (3600., Time),
        "day" | "days" | "дней" | "сут" => (86400., Time),
        _ => return None,
    })
}

fn is_word(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

pub fn is_name(s: &str) -> bool {
    s.chars().all(is_word) && s.chars().next().is_some_and(|c| !c.is_numeric())
}

pub fn eval(src: &str, vars: &Vars) -> Result<Value, String> {
    let mut p = Parser { s: src.chars().peekable(), vars, depth: 0 };
    let v = p.sum()?;
    p.skip();
    if p.s.peek().is_some() {
        return Err(format!("непонятно «{}»; между числом и переменной нужен знак *", p.rest()));
    }
    if v.v.is_finite() { Ok(v) } else { Err("деление на ноль или слишком большое число".into()) }
}

struct Parser<'a> {
    s: Peekable<Chars<'a>>,
    vars: &'a Vars,
    depth: usize,
}

impl Parser<'_> {
    fn rest(&self) -> String {
        self.s.clone().collect()
    }

    fn skip(&mut self) {
        while self.s.next_if(|c| c.is_whitespace()).is_some() {}
    }

    fn take(&mut self, chars: &str) -> Option<char> {
        self.skip();
        self.s.next_if(|&c| chars.contains(c))
    }

    fn word(&mut self, ok: fn(char) -> bool) -> String {
        std::iter::from_fn(|| self.s.next_if(|&c| ok(c))).collect()
    }

    fn sum(&mut self) -> Result<Value, String> {
        let mut a = self.product()?;
        while let Some(op) = self.take("+-") {
            let b = self.product()?;
            if a.unit != b.unit {
                return Err(format!("нельзя сложить или вычесть «{}» и «{}»", a.unit.example(), b.unit.example()));
            }
            a.v += if op == '-' { -b.v } else { b.v };
        }
        Ok(a)
    }

    fn product(&mut self) -> Result<Value, String> {
        use Unit::*;
        let mut a = self.atom()?;
        while let Some(op) = self.take("*/") {
            let b = self.atom()?;
            let unit = match (op, a.unit, b.unit) {
                ('*', u, Number) | ('*', Number, u) | ('/', u, Number) => u,
                ('*', Rate, Time) | ('*', Time, Rate) => Size,
                ('/', x, y) if x == y => Number,
                ('/', Size, Time) => Rate,
                ('/', Size, Rate) => Time,
                (_, x, y) => return Err(format!("«{}» и «{}» нельзя перемножить или разделить", x.example(), y.example())),
            };
            a = Value { v: if op == '*' { a.v * b.v } else { a.v / b.v }, unit };
        }
        Ok(a)
    }

    fn atom(&mut self) -> Result<Value, String> {
        if self.take("(").is_some() {
            self.depth += 1;
            if self.depth > DEPTH {
                return Err("слишком много скобок".into());
            }
            let v = self.sum()?;
            self.depth -= 1;
            return self.take(")").map(|_| v).ok_or("не хватает закрывающей скобки".into());
        }
        let Some(&c) = self.s.peek() else { return Err("не хватает числа или переменной".into()) };
        if !c.is_numeric() {
            let name = self.word(is_word);
            return match self.vars.get(&name) {
                Some(v) => Ok(*v),
                None if name.is_empty() => Err(format!("непонятно «{}»", self.rest())),
                None if name == "bitrate" => Err("bitrate можно использовать только в правилах скорости until и then".into()),
                None => Err(format!("нет переменной «{name}»: задайте её выше в [vars]")),
            };
        }
        let num = self.word(|c| c == '.' || c.is_ascii_digit());
        let num: f64 = num.parse().map_err(|_| "число записано неверно")?;
        if self.take("%").is_some() {
            return Ok(Value { v: num / 100., unit: Unit::Number });
        }
        self.skip();
        let name = self.word(is_word);
        if name.is_empty() {
            return Ok(Value { v: num, unit: Unit::Number });
        }
        let (k, mut u) = unit(&name).ok_or_else(|| format!("неизвестная единица «{name}»; переменную умножают знаком *"))?;
        // «Mbit/s» — то же, что «Mbit»; «MB/s» — скорость, а не объём.
        let mut ahead = self.s.clone();
        let per_second = ahead.next() == Some('/') && matches!(ahead.next(), Some('s' | 'с')) && !ahead.next().is_some_and(is_word);
        if per_second && matches!(u, Unit::Rate | Unit::Size) {
            self.s.nth(1);
            u = Unit::Rate;
        }
        Ok(Value { v: num * k, unit: u })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Unit::*;

    #[test]
    fn values() {
        let vars: Vars = [("internet", 500e6 / 8.), ("сеть", 100.)].map(|(k, v)| (k.into(), Value { v, unit: Rate })).into();
        for (src, v, unit) in [
            ("350 Mbit", 350e6 / 8., Rate),
            ("350 Мбит/с", 350e6 / 8., Rate),
            ("2 MB/s", 2097152., Rate),
            ("2 MB / 2 s", 1048576., Rate),
            ("70% * internet", 350e6 / 8., Rate),
            ("internet - 100 Mbit", 400e6 / 8., Rate),
            ("(1 + 2) * 2 GB", 6442450944., Size),
            ("internet * 8 s", 500e6, Size),
            ("сеть/2", 50., Rate),
            ("10 min / 2", 300., Time),
            ("internet / 100 Mbit + 1", 6., Number),
        ] {
            let got = eval(src, &vars).unwrap();
            assert!(got.unit == unit && (got.v - v).abs() < 1e-6 * v, "{src}: {got:?}");
        }
        let deep = "(".repeat(1000);
        for src in [
            "",
            "5 min + 3 GB",
            "0.7 internet",
            "internet internet",
            "нет_такой",
            "1 / 0",
            "(1",
            "5 parsec",
            "1.2.3",
            "5 GB * 5 GB",
            "bitrate",
            "* 2",
            &deep,
        ] {
            assert!(eval(src, &vars).is_err(), "{src}");
        }
    }
}
