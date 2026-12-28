//! Из каких кусков состоит фильм. Когда видео не перекодируется, кусок обязан начинаться с ключевого
//! кадра: их места записаны в оглавлении mkv (Cues). Нет оглавления — куски одной длины.

use std::time::Duration;
use ts_contract::Reader;

/// Кадр и его место в оглавлении расходятся на доли миллисекунды.
pub const NEAR: u64 = 5_000_000;
const SEC: u64 = 1_000_000_000;
/// Ключевые кадры чаще: собираем по несколько, иначе запросов было бы больше, чем пользы.
const SHORT: u64 = 2 * SEC;

const FAR: u64 = 60 * SEC;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Начала кусков и сколько до следующего места в оглавлении.
    cues: Vec<(u64, u64)>,
    step: u64,
    /// 0 — неизвестна.
    duration: u64,
}

impl Line {
    pub fn even(seconds: i64, duration: u64) -> Line {
        Line { cues: vec![], step: seconds.max(1) as u64 * SEC, duration }
    }

    /// `times` — места ключевых кадров. `None` — по ним фильм не разрезать.
    pub fn by_cues(mut times: Vec<u64>, duration: u64) -> Option<Line> {
        times.retain(|t| *t < duration);
        times.sort_unstable();
        times.dedup();
        let gap = |i: usize| times.get(i + 1).copied().unwrap_or(duration) - times[i];
        let mut cues: Vec<(u64, u64)> = vec![];
        for (i, t) in times.iter().enumerate() {
            if cues.last().is_none_or(|(was, _)| t - was + NEAR >= SHORT) {
                cues.push((*t, gap(i)));
            }
        }
        let line = Line { cues, step: 0, duration };
        // Оглавление с дырами: кусок на полфильма не показать.
        (line.cues.len() > 1 && line.longest() <= FAR).then_some(line)
    }

    pub fn has_cues(&self) -> bool {
        !self.cues.is_empty()
    }

    pub fn duration(&self) -> u64 {
        self.duration
    }

    /// Длину неизвестного фильма TorrServer считает за 200 минут.
    pub fn count(&self) -> usize {
        let whole = if self.duration == 0 { 200 * 60 * SEC } else { self.duration };
        if self.has_cues() { self.cues.len() } else { whole.div_ceil(self.step) as usize }
    }

    pub fn start(&self, i: usize) -> u64 {
        match self.cues.get(i) {
            Some((t, _)) => *t,
            None if self.has_cues() => self.duration,
            None => (i as u64).saturating_mul(self.step),
        }
    }

    pub fn end(&self, i: usize) -> u64 {
        let next = self.start(i.saturating_add(1));
        if self.duration > 0 { next.min(self.duration) } else { next }
    }

    /// В какой кусок попадает кадр с этим временем.
    pub fn at(&self, time: u64) -> usize {
        let t = time.saturating_add(NEAR);
        match self.has_cues() {
            true => self.cues.partition_point(|(s, _)| *s <= t).saturating_sub(1),
            false => (t / self.step) as usize,
        }
        .min(self.count().saturating_sub(1))
    }

    /// Кусок, с которого начать показ; за концом — `count()`.
    pub fn index_of_second(&self, s: i64) -> usize {
        let t = u64::try_from(s).unwrap_or(0).saturating_mul(SEC);
        if t > 0 && self.duration > 0 && t >= self.duration { self.count() } else { self.at(t) }
    }

    /// Куда просить ffmpeg перемотать. Для кадра из оглавления — чуть дальше него: ffmpeg сам отступает
    /// назад на 0,13 с и попал бы на предыдущий ключевой кадр.
    pub fn seek(&self, i: usize) -> u64 {
        match self.cues.get(i) {
            Some((0, _)) => 0,
            Some((t, gap)) => t + (gap / 2).min(SEC * 14 / 100),
            None => self.start(i),
        }
    }

    pub fn longest(&self) -> u64 {
        if self.has_cues() { (0..self.cues.len()).map(|i| self.end(i) - self.start(i)).max().unwrap_or(0) } else { self.step }
    }
}

const SEGMENT: u64 = 0x1853_8067;
const SEEK_HEAD: u64 = 0x114D_9B74;
const INFO: u64 = 0x1549_A966;
const TRACKS: u64 = 0x1654_AE6B;
const CUES: u64 = 0x1C53_BB6B;
const CLUSTER: u64 = 0x1F43_B675;
const CUES_MAX: u64 = 8 << 20;
const PART_MAX: u64 = 8 << 20;

/// Файл как набор байтов по месту. `go` — нужен ли ещё ответ.
struct Bytes<'a> {
    r: Box<dyn Reader>,
    go: &'a mut dyn FnMut() -> bool,
    buf: Vec<u8>,
    at: u64,
}

impl Bytes<'_> {
    fn get(&mut self, at: u64, len: usize) -> Option<&[u8]> {
        let size = self.r.size();
        if at.checked_add(len as u64)? > size {
            return None;
        }
        let inside = at >= self.at && at + len as u64 <= self.at + self.buf.len() as u64;
        if !inside {
            // Мелкое читаем с запасом: заголовки лежат рядом.
            let want = (len as u64).max(64 << 10).min(size - at) as usize;
            (self.at, self.buf) = (at, Vec::with_capacity(want));
            while self.buf.len() < want {
                if !(self.go)() {
                    return None;
                }
                let next = self.r.next(at + self.buf.len() as u64, want - self.buf.len(), Duration::from_millis(500)).ok()?;
                match next {
                    None => {}
                    Some(ts_contract::Chunk::Memory { data, at, len }) => self.buf.extend_from_slice(data.get(at..at + len)?),
                    Some(ts_contract::Chunk::File { file, at, len }) => {
                        let (from, mut done) = (self.buf.len(), 0);
                        self.buf.resize(from + len, 0);
                        while done < len {
                            match ts_sys::read_at(&file, &mut self.buf[from + done..], at + done as u64).ok()? {
                                0 => return None,
                                n => done += n,
                            }
                        }
                    }
                }
            }
        }
        let from = (at - self.at) as usize;
        self.buf.get(from..from + len)
    }

    /// Заголовок элемента: имя, где начинается содержимое и его длина.
    fn head(&mut self, at: u64) -> Option<(u64, u64, Option<u64>)> {
        let have = self.r.size().checked_sub(at)?.min(12) as usize;
        let (id, n, size, m) = head(self.get(at, have)?)?;
        Some((id, at + (n + m) as u64, size))
    }

    fn body(&mut self, at: u64, id: u64, max: u64) -> Option<Vec<u8>> {
        let (got, from, size) = self.head(at)?;
        let size = size.filter(|s| got == id && *s <= max)?;
        self.get(from, size as usize).map(<[u8]>::to_vec)
    }
}

/// Имя, его длина, размер содержимого (`None` — не указан) и длина записи о размере.
fn head(b: &[u8]) -> Option<(u64, usize, Option<u64>, usize)> {
    let n = b.first()?.leading_zeros() as usize + 1;
    if n > 4 {
        return None;
    }
    let id = number(b.get(..n)?);
    let m = b.get(n)?.leading_zeros() as usize + 1;
    if m > 8 {
        return None;
    }
    let raw = number(b.get(n..n + m)?);
    let mask = (1u64 << (7 * m)) - 1;
    Some((id, n, Some(raw & mask).filter(|s| *s != mask), m))
}

fn number(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, x| n << 8 | u64::from(*x))
}

/// Вложенные элементы. Испорченный хвост просто не читается.
fn children(mut b: &[u8]) -> impl Iterator<Item = (u64, &[u8])> {
    std::iter::from_fn(move || {
        let (id, n, size, m) = head(b)?;
        let rest = b.get(n + m..)?;
        let size = usize::try_from(size?).ok()?;
        let inner = rest.get(..size)?;
        b = &rest[size..];
        Some((id, inner))
    })
}

fn child(b: &[u8], id: u64) -> Option<&[u8]> {
    children(b).find(|(i, _)| *i == id).map(|(_, b)| b)
}

/// Места ключевых кадров видео в mkv, в наносекундах. `None` — оглавления нет или оно испорчено.
pub fn cues(r: Box<dyn Reader>, go: &mut dyn FnMut() -> bool) -> Option<Vec<u64>> {
    let mut f = Bytes { r, go, buf: vec![], at: 0 };
    let (_, from, size) = f.head(0)?;
    let (id, base, _) = f.head(from.checked_add(size?)?)?;
    if id != SEGMENT {
        return None;
    }
    let (mut scale, mut video, mut cues_at) = (1_000_000u64, None, None);
    let mut places = [None; 2]; // INFO и TRACKS по списку SeekHead
    let mut at = base;
    // До первого кластера обычно лежит всё, кроме самого оглавления.
    for _ in 0..64 {
        let Some((id, from, size)) = f.head(at) else { break };
        match id {
            SEEK_HEAD => {
                for (_, seek) in children(&f.body(at, id, PART_MAX)?).filter(|(i, _)| *i == 0x4DBB) {
                    let place = child(seek, 0x53AC).filter(|p| p.len() <= 8).and_then(|p| base.checked_add(number(p)));
                    match child(seek, 0x53AB).filter(|i| i.len() <= 4).map(number) {
                        Some(CUES) => cues_at = cues_at.or(place),
                        Some(INFO) => places[0] = place,
                        Some(TRACKS) => places[1] = place,
                        _ => {}
                    }
                }
            }
            INFO => scale = time_scale(&f.body(at, id, PART_MAX)?),
            TRACKS => video = video_track(&f.body(at, id, PART_MAX)?),
            CUES => cues_at = Some(at),
            CLUSTER => break,
            _ => {}
        }
        let Some(next) = size.and_then(|s| from.checked_add(s)) else { break };
        at = next;
    }
    if let (None, Some(p)) = (video, places[1]) {
        video = video_track(&f.body(p, TRACKS, PART_MAX)?);
        scale = places[0].and_then(|p| f.body(p, INFO, PART_MAX)).map_or(scale, |b| time_scale(&b));
    }
    let video = video?;
    let all = f.body(cues_at?, CUES, CUES_MAX)?;
    let point = |p: &[u8]| {
        let mine = children(p).any(|(id, b)| id == 0xB7 && child(b, 0xF7).map(number) == Some(video));
        child(p, 0xB3).filter(|t| mine && t.len() <= 8).and_then(|t| number(t).checked_mul(scale))
    };
    Some(children(&all).filter(|(id, _)| *id == 0xBB).filter_map(|(_, p)| point(p)).collect())
}

fn time_scale(info: &[u8]) -> u64 {
    child(info, 0x2A_D7B1).filter(|b| b.len() <= 8).map(number).filter(|n| *n > 0).unwrap_or(1_000_000)
}

/// Номер первой дорожки видео.
fn video_track(tracks: &[u8]) -> Option<u64> {
    let entries = children(tracks).filter(|(id, _)| *id == 0xAE).map(|(_, b)| b);
    entries.filter(|e| child(e, 0x83).map(number) == Some(1)).find_map(|e| child(e, 0xD7).map(number))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn even_line() {
        let l = Line::even(6, 24_023_000_000);
        assert_eq!((l.count(), l.start(4), l.end(4), l.end(0)), (5, 24 * SEC, 24_023_000_000, 6 * SEC));
        assert_eq!((l.at(5_996_000_000), l.at(5_900_000_000), l.at(900 * SEC)), (1, 0, 4));
        assert_eq!((l.index_of_second(12), l.index_of_second(-5), l.index_of_second(100), l.seek(2)), (2, 0, 5, 12 * SEC));
        assert_eq!(Line::even(6, 0).count(), 2000);
        assert_eq!(Line::even(6, 0).start(usize::MAX), u64::MAX);
    }

    #[test]
    fn cue_line() {
        let ms = |v: &[u64]| v.iter().map(|m| m * 1_000_000).collect::<Vec<_>>();
        let l = Line::by_cues(ms(&[4000, 0, 2000, 2000, 90_000]), 6 * SEC).unwrap();
        assert_eq!((l.count(), l.start(2), l.end(2), l.longest()), (3, 4 * SEC, 6 * SEC, 2 * SEC));
        assert_eq!((l.at(1_999_000_000), l.at(3 * SEC), l.at(100 * SEC)), (1, 1, 2));
        assert_eq!((l.index_of_second(3), l.index_of_second(50), l.seek(0), l.seek(1)), (1, 3, 0, 2_140_000_000));
        // частые ключевые кадры собраны, а отступ не перескакивает следующий
        let l = Line::by_cues(ms(&[0, 100, 2100, 2200, 4200]), 6 * SEC).unwrap();
        assert_eq!((l.count(), l.start(1), l.seek(1)), (3, 2_100_000_000, 2_150_000_000));
        assert!(Line::by_cues(vec![0], SEC).is_none() && Line::by_cues(vec![], SEC).is_none() && Line::by_cues(ms(&[5, 6]), 0).is_none());
    }

    struct Mem(Vec<u8>);
    impl Reader for Mem {
        fn size(&self) -> u64 {
            self.0.len() as u64
        }
        fn next(&mut self, at: u64, max: usize, _: Duration) -> ts_contract::Result<Option<ts_contract::Chunk>> {
            let data: Arc<[u8]> = self.0[at as usize..].into();
            let len = max.min(data.len()).min(1000);
            Ok(Some(ts_contract::Chunk::Memory { data, at: 0, len }))
        }
    }

    fn el(id: u64, body: &[u8]) -> Vec<u8> {
        let id: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|b| *b == 0).collect();
        [&id[..], &(1u64 << 56 | body.len() as u64).to_be_bytes(), body].concat()
    }

    fn mkv(cue_track: u8) -> Vec<u8> {
        let tracks = el(
            TRACKS,
            &[el(0xAE, &[el(0xD7, &[1]), el(0x83, &[2])].concat()), el(0xAE, &[el(0xD7, &[2]), el(0x83, &[1])].concat())].concat(),
        );
        let info = el(INFO, &el(0x2A_D7B1, &500_000u32.to_be_bytes()));
        let point = |t: u16| el(0xBB, &[el(0xB3, &t.to_be_bytes()), el(0xB7, &[el(0xF7, &[cue_track]), el(0xF1, &[1])].concat())].concat());
        let cues = el(CUES, &[point(0), point(4000), point(9000)].concat());
        let cluster = el(CLUSTER, &vec![7; 100_000]);
        let seek =
            |at: u32| el(SEEK_HEAD, &el(0x4DBB, &[el(0x53AB, &(CUES as u32).to_be_bytes()), el(0x53AC, &at.to_be_bytes())].concat()));
        let at = seek(0).len() + info.len() + tracks.len() + cluster.len();
        let inside = [seek(at as u32), info, tracks, cluster, cues].concat();
        [el(0x1A45_DFA3, b"x"), el(SEGMENT, &inside)].concat()
    }

    #[test]
    fn reads_cues() {
        let get = |b: Vec<u8>| cues(Box::new(Mem(b)), &mut || true);
        let good = mkv(2);
        assert_eq!(get(good.clone()), Some(vec![0, 2 * SEC, 4_500_000_000]));
        assert_eq!(get(mkv(1)), Some(vec![]), "места не для видео");
        assert_eq!(cues(Box::new(Mem(good.clone())), &mut || false), None);
        // испорченный файл: ни паники, ни вечного чтения
        for i in 0..good.len().min(300) {
            let mut b = good.clone();
            b[i] ^= 0xFF;
            get(b);
            get(good[..i].to_vec());
        }
    }
}
