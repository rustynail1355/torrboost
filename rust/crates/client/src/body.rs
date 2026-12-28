//! Начало ответа и его тело: известной длины, частями или до конца соединения.

use crate::wire::Conn;
use crate::{bad, field};
use std::io::{self, BufRead, BufReader, ErrorKind, Read};

type Head = (u16, String, Vec<(String, String)>);

fn line(from: &mut impl BufRead, left: &mut u64) -> io::Result<String> {
    let mut b = vec![];
    from.take(*left).read_until(b'\n', &mut b)?;
    *left -= b.len() as u64;
    if b.pop() != Some(b'\n') {
        return Err(bad("the answer is cut off or its head is too long"));
    }
    Ok(String::from_utf8_lossy(&b).trim_end_matches('\r').to_string())
}

pub fn head(from: &mut impl BufRead, max: u64) -> io::Result<Head> {
    let mut left = max;
    loop {
        let first = line(from, &mut left)?;
        let mut words = first.splitn(3, ' ');
        let known = words.next().is_some_and(|v| v.starts_with("HTTP/1."));
        let code =
            words.next().filter(|c| known && c.len() == 3).and_then(|c| c.parse().ok()).ok_or_else(|| bad("this is not an HTTP answer"))?;
        let reason = words.next().unwrap_or("").to_string();
        let mut headers = vec![];
        loop {
            let l = line(from, &mut left)?;
            if l.is_empty() {
                break;
            }
            if let Some((k, v)) = l.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            }
        }
        // «Продолжайте» и прочие вести до самого ответа.
        if !(100..200).contains(&code) {
            return Ok((code, reason, headers));
        }
    }
}

enum Rest {
    /// Осталось байт.
    Known(u64),
    /// Осталось в этой части; `true` — первая ещё не начата, перед ней нет перевода строки.
    Parts(u64, bool),
    TillEnd,
    Done,
}

pub struct Body<'a> {
    from: BufReader<Conn<'a>>,
    rest: Rest,
}

impl<'a> Body<'a> {
    pub(crate) fn new(from: BufReader<Conn<'a>>, headers: &[(String, String)], empty: bool) -> io::Result<Body<'a>> {
        let rest = if empty {
            Rest::Done
        } else if field(headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().ends_with("chunked")) {
            Rest::Parts(0, true)
        } else if let Some(n) = field(headers, "content-length") {
            Rest::Known(n.parse().map_err(|_| bad("wrong length of the answer"))?)
        } else {
            Rest::TillEnd
        };
        Ok(Body { from, rest })
    }

    /// Сколько байт осталось, если сервер это сказал.
    pub fn len(&self) -> Option<u64> {
        match self.rest {
            Rest::Known(n) => Some(n),
            Rest::Done => Some(0),
            _ => None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// Длина следующей части; 0 — частей больше нет.
    fn part(&mut self, first: bool) -> io::Result<u64> {
        let mut left = 1 << 10;
        if !first && !line(&mut self.from, &mut left)?.is_empty() {
            return Err(bad("wrong answer in parts"));
        }
        let l = line(&mut self.from, &mut left)?;
        u64::from_str_radix(l.split(';').next().unwrap_or("").trim(), 16).map_err(|_| bad("wrong answer in parts"))
    }
}

impl Read for Body<'_> {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        if b.is_empty() {
            return Ok(0);
        }
        if let Rest::Parts(0, first) = self.rest {
            self.rest = match self.part(first)? {
                0 => Rest::Done,
                n => Rest::Parts(n, false),
            };
        }
        let left = match &mut self.rest {
            Rest::Done | Rest::Known(0) => return Ok(0),
            // Многие закрывают TLS без прощания; что ответ оборван, в этом виде не узнать никак.
            Rest::TillEnd => return self.from.read(b).or_else(|e| if e.kind() == ErrorKind::UnexpectedEof { Ok(0) } else { Err(e) }),
            Rest::Known(n) | Rest::Parts(n, _) => n,
        };
        let max = b.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
        let n = self.from.read(&mut b[..max])?;
        if n == 0 {
            return Err(bad("the answer is cut off"));
        }
        *left -= n as u64;
        Ok(n)
    }
}
