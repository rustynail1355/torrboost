//! Поток fMP4, который ffmpeg пишет в канал: заголовок (`ftyp` и `moov`), потом части по полсекунды
//! (`moof` и `mdat`). Время в частях уже настоящее, поэтому их не переписываем: только узнаём, в какой
//! кусок плейлиста попадает каждая.

use std::io::{self, Read};

/// Полсекунды фильма в эти размеры укладываются с большим запасом; больше — вывод испорчен.
const HEAD_MAX: u64 = 4 << 20;
const DATA_MAX: u64 = 64 << 20;

#[derive(Debug, Default, PartialEq)]
pub struct Init {
    pub bytes: Vec<u8>,
    pub codecs: String,
    pub width: u32,
    pub height: u32,
    /// SDR, PQ, HLG или пусто.
    pub range: &'static str,
    pub tracks: Vec<Head>,
}

#[derive(Debug, PartialEq)]
pub struct Head {
    id: u32,
    scale: u32,
    video: bool,
}

pub enum Piece {
    Init(Init),
    /// Время первого кадра, наносекунды. `None` — видео в этой части нет.
    Part {
        time: Option<u64>,
        bytes: Vec<u8>,
    },
}

pub struct Stream<R> {
    r: R,
    head: Vec<u8>,
    pub tracks: Vec<(u32, u32, bool)>,
}

fn broken(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

impl<R: Read> Stream<R> {
    pub fn new(r: R) -> Stream<R> {
        Stream { r, head: vec![], tracks: vec![] }
    }

    /// Дописывает к `to` следующую коробку. `None` — поток кончился.
    fn load(&mut self, to: &mut Vec<u8>) -> io::Result<Option<[u8; 4]>> {
        let mut h = [0; 16];
        let mut n = 0;
        while n < 8 {
            match self.r.read(&mut h[n..8])? {
                0 if n == 0 => return Ok(None),
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                k => n += k,
            }
        }
        let kind: [u8; 4] = h[4..8].try_into().unwrap();
        let mut size = u64::from(be32(&h, 0).unwrap_or(0));
        if size == 1 {
            self.r.read_exact(&mut h[8..16])?;
            (size, n) = (u64::from_be_bytes(h[8..16].try_into().unwrap()), 16);
        }
        let max = if &kind == b"mdat" { DATA_MAX } else { HEAD_MAX };
        let left = size.checked_sub(n as u64).filter(|s| *s <= max).ok_or_else(|| broken("mp4: bad box size"))?;
        to.reserve(n + left as usize);
        to.extend_from_slice(&h[..n]);
        if (&mut self.r).take(left).read_to_end(to)? as u64 != left {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(Some(kind))
    }

    pub fn next(&mut self) -> io::Result<Option<Piece>> {
        loop {
            let mut b = vec![];
            let Some(kind) = self.load(&mut b)? else { return Ok(None) };
            match &kind {
                b"ftyp" => self.head = b,
                b"moov" => {
                    let mut i = read_init(&b);
                    i.bytes = std::mem::take(&mut self.head);
                    i.bytes.extend_from_slice(&b);
                    self.tracks = i.tracks.iter().map(|t| (t.id, t.scale, t.video)).collect();
                    return Ok(Some(Piece::Init(i)));
                }
                b"moof" => {
                    let time = self.time(&b);
                    if self.load(&mut b)? != Some(*b"mdat") {
                        return Err(broken("mp4: no data after moof"));
                    }
                    return Ok(Some(Piece::Part { time, bytes: b }));
                }
                _ => {}
            }
        }
    }

    fn time(&self, moof: &[u8]) -> Option<u64> {
        let trafs = boxes(body(moof)?).filter(|(k, _)| k == b"traf").map(|(_, b)| b);
        trafs
            .filter_map(|t| {
                let id = be32(find(t, b"tfhd")?, 4)?;
                let (_, scale, _) = self.tracks.iter().find(|(i, _, video)| *i == id && *video)?;
                let d = find(t, b"tfdt")?;
                let decode = if d.first()? == &1 { u64::from_be_bytes(d.get(4..12)?.try_into().ok()?) } else { be32(d, 4)?.into() };
                let shift = find(t, b"trun").and_then(first_shift).unwrap_or(0);
                let units = (i128::from(decode) + i128::from(shift)).max(0);
                u64::try_from(units * 1_000_000_000 / i128::from((*scale).max(1))).ok()
            })
            .next()
    }
}

/// Насколько первый кадр показывают позже, чем раскодируют.
fn first_shift(trun: &[u8]) -> Option<i64> {
    let flags = be32(trun, 0)?;
    if flags & 0x800 == 0 {
        return Some(0);
    }
    let skip = [0x1, 0x4, 0x100, 0x200, 0x400].iter().filter(|f| flags & **f != 0).count();
    let v = be32(trun, 8 + 4 * skip)?;
    Some(if flags >> 24 == 0 { v.into() } else { (v as i32).into() })
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be16(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 2).map_or(0, |b| u32::from(b[0]) << 8 | u32::from(b[1]))
}

/// Содержимое коробки с обычным заголовком.
fn body(b: &[u8]) -> Option<&[u8]> {
    b.get(if be32(b, 0)? == 1 { 16 } else { 8 }..)
}

fn boxes(mut b: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = be32(b, 0)? as usize;
        let one = b.get(8..size)?;
        let kind = b[4..8].try_into().ok()?;
        b = &b[size..];
        Some((kind, one))
    })
}

fn find<'a>(b: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(b).find(|(k, _)| k == kind).map(|(_, b)| b)
}

fn read_init(moov: &[u8]) -> Init {
    let mut i = Init::default();
    let (mut video, mut audio) = (String::new(), String::new());
    for (_, t) in boxes(body(moov).unwrap_or(&[])).filter(|(k, _)| k == b"trak") {
        let mut one = || {
            let tkhd = find(t, b"tkhd")?;
            let mdia = find(t, b"mdia")?;
            let mdhd = find(mdia, b"mdhd")?;
            let at = |b: &[u8]| if b.first() == Some(&1) { 20 } else { 12 };
            let is_video = find(mdia, b"hdlr")?.get(8..12)? == b"vide";
            i.tracks.push(Head { id: be32(tkhd, at(tkhd))?, scale: be32(mdhd, at(mdhd))?, video: is_video });
            let stsd = find(find(find(mdia, b"minf")?, b"stbl")?, b"stsd")?;
            let (kind, entry) = boxes(stsd.get(8..)?).next()?;
            if is_video {
                (i.width, i.height) = (be16(entry, 24), be16(entry, 26));
                let more = entry.get(78..)?;
                i.range = find(more, b"colr").map_or("", range);
                video = video_codec(&kind, more).unwrap_or_default();
            } else {
                audio = match &kind {
                    b"mp4a" => find(entry.get(28..)?, b"esds").and_then(aac).unwrap_or("mp4a.40.2".into()),
                    b"Opus" => "opus".into(),
                    k => String::from_utf8_lossy(k).into_owned(), // ac-3, ec-3, fLaC
                };
            }
            Some(())
        };
        one();
    }
    i.codecs = [video, audio].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(",");
    i
}

fn range(colr: &[u8]) -> &'static str {
    match be16(colr, 6) {
        16 => "PQ",
        18 => "HLG",
        1 | 4..=8 | 13..=15 => "SDR",
        _ => "",
    }
}

fn video_codec(kind: &[u8; 4], more: &[u8]) -> Option<String> {
    let name = String::from_utf8_lossy(kind).into_owned();
    Some(match kind {
        b"avc1" | b"avc3" => {
            let c = find(more, b"avcC")?.get(1..4)?;
            format!("{name}.{:02X}{:02X}{:02X}", c[0], c[1], c[2])
        }
        b"hvc1" | b"hev1" => {
            let c = find(more, b"hvcC")?.get(..13)?;
            let space = ["", "A", "B", "C"][usize::from(c[1] >> 6)];
            let tier = if c[1] & 0x20 != 0 { 'H' } else { 'L' };
            let limits = &c[6..12];
            let used = limits.iter().rposition(|b| *b != 0).map_or(0, |n| n + 1);
            let tail: String = limits[..used].iter().map(|b| format!(".{b:02X}")).collect();
            format!("{name}.{space}{}.{:X}.{tier}{}{tail}", c[1] & 31, be32(c, 2)?.reverse_bits(), c[12])
        }
        b"av01" => {
            let c = find(more, b"av1C")?.get(..3)?;
            let depth = match (c[2] & 0x40 != 0, c[1] >> 5 == 2 && c[2] & 0x20 != 0) {
                (true, true) => 12,
                (true, false) => 10,
                _ => 8,
            };
            format!("av01.{}.{:02}{}.{depth:02}", c[1] >> 5, c[1] & 31, if c[2] & 0x80 != 0 { 'H' } else { 'M' })
        }
        b"vp09" => {
            let c = find(more, b"vpcC")?.get(4..7)?;
            format!("vp09.{:02}.{:02}.{:02}", c[0], c[1], c[2] >> 4)
        }
        _ => return None,
    })
}

/// Вид AAC из esds: `mp4a.40.2`. MP3 тоже лежит в mp4a, но с другим числом.
fn aac(esds: &[u8]) -> Option<String> {
    let mut b = esds.get(4..)?;
    loop {
        let (tag, mut n, mut size) = (*b.first()?, 1, 0usize);
        for _ in 0..4 {
            let x = *b.get(n)?;
            (n, size) = (n + 1, size << 7 | usize::from(x & 127));
            if x & 128 == 0 {
                break;
            }
        }
        b = b.get(n..)?;
        match tag {
            3 => b = b.get(3..)?,
            4 if matches!(b.first()?, 0x69 | 0x6B) => return Some("mp4a.40.34".into()),
            4 => b = b.get(13..)?,
            5 => {
                let (x, y) = (u32::from(*b.first()?), u32::from(*b.get(1)?));
                let kind = if x >> 3 == 31 { 32 + ((x & 7) << 3 | y >> 5) } else { x >> 3 };
                return Some(format!("mp4a.40.{kind}"));
            }
            _ => b = b.get(size..)?,
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&(8 + body.len() as u32).to_be_bytes()[..], kind, body].concat()
    }

    /// Заголовок с одной дорожкой видео H.264, 1000 единиц в секунде.
    pub fn init() -> Vec<u8> {
        let full = |b: &[u8]| [&[0; 12][..], b, &[0; 8]].concat();
        let entry =
            [&[0; 24][..], &[2, 0x80, 1, 0x68], &[0; 50], &bx(b"avcC", &[1, 0x64, 0, 0x1E]), &bx(b"colr", b"nclx\0\x09\0\x10\0\x09")]
                .concat();
        let stsd = [&[0, 0, 0, 0, 0, 0, 0, 1][..], &bx(b"avc1", &entry)].concat();
        let minf = bx(b"minf", &bx(b"stbl", &bx(b"stsd", &stsd)));
        let hdlr = bx(b"hdlr", b"\0\0\0\0\0\0\0\0vide\0\0\0\0");
        let mdia = bx(b"mdia", &[bx(b"mdhd", &full(&1000u32.to_be_bytes())), hdlr, minf].concat());
        let trak = bx(b"trak", &[bx(b"tkhd", &full(&1u32.to_be_bytes())), mdia].concat());
        [bx(b"ftyp", b"iso6"), bx(b"moov", &trak)].concat()
    }

    /// Часть с одним кадром в `ms` миллисекунд; `data` — содержимое.
    pub fn part(ms: u64, data: &[u8]) -> Vec<u8> {
        let tfhd = bx(b"tfhd", &[0, 2, 0, 0, 0, 0, 0, 1]);
        let tfdt = bx(b"tfdt", &[&[1, 0, 0, 0][..], &(ms + 40).to_be_bytes()].concat());
        // сдвиг показа −40 мс, перед ним место данных
        let trun = bx(b"trun", &[&[1, 0, 8, 1, 0, 0, 0, 1, 0, 0, 0, 0][..], &(-40i32).to_be_bytes()].concat());
        [bx(b"moof", &bx(b"traf", &[tfhd, tfdt, trun].concat())), bx(b"mdat", data)].concat()
    }

    #[test]
    fn reads_stream() {
        let all = [init(), part(0, b"a"), bx(b"free", b""), part(8000, b"bc")].concat();
        let mut s = Stream::new(&all[..]);
        let Some(Piece::Init(i)) = s.next().unwrap() else { panic!() };
        assert_eq!((i.codecs.as_str(), i.width, i.height, i.range), ("avc1.64001E", 640, 360, "PQ"));
        assert_eq!(i.bytes, init());
        for (ms, data) in [(0, &b"a"[..]), (8000, b"bc")] {
            let Some(Piece::Part { time, bytes }) = s.next().unwrap() else { panic!() };
            assert_eq!((time, bytes), (Some(ms * 1_000_000), part(ms, data)));
        }
        assert!(s.next().unwrap().is_none());
        // обрыв и мусор — ошибка, а не паника и не гигабайты памяти
        for n in 0..all.len() {
            let mut s = Stream::new(&all[..n]);
            while let Ok(Some(_)) = s.next() {}
            let mut b = all.clone();
            b[n] ^= 0xFF;
            let mut s = Stream::new(&b[..]);
            while let Ok(Some(_)) = s.next() {}
        }
        assert!(Stream::new(&b"\xFF\xFF\xFF\xFFmdat"[..]).next().is_err());
    }

    #[test]
    fn codec_names() {
        let hvcc = [1, 0x22, 0x20, 0, 0, 0, 0xB0, 0, 0, 0, 0, 0, 153];
        assert_eq!(video_codec(b"hvc1", &bx(b"hvcC", &hvcc)).unwrap(), "hvc1.2.4.H153.B0");
        assert_eq!(video_codec(b"av01", &bx(b"av1C", &[0x81, 0x0D, 0x4C])).unwrap(), "av01.0.13M.10");
        assert_eq!(video_codec(b"vp09", &bx(b"vpcC", &[1, 0, 0, 0, 0, 31, 0x82])).unwrap(), "vp09.00.31.08");
        let esds =
            |kind: u8, cfg: &[u8]| [&[0, 0, 0, 0, 3, 0x80, 0x80, 0x80, 0x22, 0, 1, 0, 4, 0x14, kind][..], &[0; 12], &[5, 2], cfg].concat();
        assert_eq!(aac(&esds(0x40, &[0x12, 0x10])).unwrap(), "mp4a.40.2");
        assert_eq!(aac(&esds(0x6B, &[0, 0])).unwrap(), "mp4a.40.34");
        assert!(aac(&[0; 5]).is_none());
    }
}
