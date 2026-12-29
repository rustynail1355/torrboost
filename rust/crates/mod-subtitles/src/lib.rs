//! Субтитры, лежащие в раздаче рядом с фильмом: `GET /subs/<хеш>/<номер файла>` — список,
//! с `?track=N` — сами субтитры, по умолчанию в WebVTT. Ответы — как у TorrServer.
//! Озвучки отдельными файлами: `GET /audio/<хеш>/<номер файла>` — список, сам файл отдаёт `/stream`. Так их ищет Lampa;
//! ответ — как в запросе №926 к TorrServer.

mod convert;
mod find;

use convert::Charset;
use find::Track;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::{Chunk, Hash, Phase, Torrent};
use ts_http::{Request, Response};
use ts_module::{Context, Core, Def, Module, On};

pub const DEF: Def = Def { id: "subtitles", default: true, paths: &["/subs", "/audio"], events: false, start };

/// Обычные субтитры — килобайты, но с оформлением бывает и 8 МБ. Файл читаем в память целиком.
const MAX_SIZE: u64 = 16 << 20;
/// Сколько ждать раздачу и сколько — сам файл.
const WAIT: Duration = Duration::from_secs(60);
/// Сколько файлов читать и переводить сразу, остальные ждут: чтение делит кэш раздачи с фильмом, а большой файл занимает память.
const READS: usize = 2;
/// Как часто смотреть, нужен ли ещё ответ.
const STEP: Duration = Duration::from_millis(500);

/// Сколько слишком больших файлов помним, чтобы не писать о них в журнал снова.
const TOLD: usize = 64;

struct Subtitles {
    core: Arc<dyn Core>,
    on: On,
    reads: Mutex<usize>,
    fewer: Condvar,
    /// О каких слишком больших файлах журнал уже знает.
    told: Mutex<VecDeque<(Hash, usize)>>,
}

/// Освобождает место и тогда, когда чтение упало.
struct Turn<'a>(&'a Subtitles);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.reads.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.fewer.notify_one();
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    Ok(Box::new(Subtitles { core: c.core, on: c.on, reads: Mutex::new(0), fewer: Condvar::new(), told: Mutex::default() }))
}

impl Module for Subtitles {
    fn handle(&self, r: &mut Request) -> Response {
        self.answer(r).unwrap_or_else(Response::new).with("X-Content-Type-Options", "nosniff")
    }
}

fn needless() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "ответ больше не нужен")
}

#[derive(serde::Serialize)]
struct Item<'a> {
    #[serde(flatten)]
    track: &'a Track,
    /// Без имени сервера.
    url: String,
}

impl Subtitles {
    /// Клиент ушёл или модуль выключают: ждать раздачу дальше незачем.
    fn needless(&self, r: &mut Request) -> bool {
        r.gone() || !self.on.is_on(DEF.id)
    }

    /// Открывает раздачу и ждёт список файлов.
    fn open(&self, r: &mut Request, hash: Hash) -> Result<Torrent, u16> {
        let until = Instant::now() + WAIT;
        let mut seen = false;
        loop {
            if let Some(t) = self.core.open(hash, STEP) {
                return Ok(t);
            }
            // Отказать качалка может и сразу: без паузы вопросы шли бы без остановки.
            std::thread::sleep(Duration::from_millis(50));
            let open = self.core.list().iter().find(|t| t.hash == hash).map(|t| t.phase != Phase::Closed).ok_or(404u16)?;
            // Раздача есть, но её описания не дождались. Была открыта и закрылась — её закрыл человек: снова не открываем.
            if Instant::now() > until || self.needless(r) || seen && !open {
                return Err(500);
            }
            seen |= open;
        }
    }

    /// Ошибка — код ответа.
    fn answer(&self, r: &mut Request) -> Result<Response, u16> {
        let path = r.path.clone();
        let audio = path.strip_prefix("/audio/");
        let parts = audio.or(path.strip_prefix("/subs/")).and_then(|p| p.split_once('/'));
        let Some((hash, index)) = parts.filter(|(h, i)| r.method == "GET" && !h.is_empty() && !i.is_empty() && !i.contains('/')) else {
            return Ok(Response::text(404, "404 page not found").with("Content-Type", "text/plain"));
        };
        let hash: Hash = hash.parse().map_err(|_| 500u16)?;
        let t = self.open(r, hash)?;
        // Единственный файл отдаём под любым номером, как /play.
        let video = if t.files.len() == 1 { 1 } else { index.parse::<i64>().map_err(|_| 400u16)? };
        let video = usize::try_from(video).ok().filter(|v| (1..=t.files.len()).contains(v)).ok_or(404u16)?;
        let files: Vec<(String, u64)> = t.files.iter().map(|f| (f.path.replace('\\', "/"), f.len)).collect();
        if !find::is_video(&files[video - 1].0) {
            return Err(400);
        }
        let list = |tracks: &[Track], url: &dyn Fn(usize) -> String| {
            let list: Vec<Item> = tracks.iter().map(|t| Item { track: t, url: url(t.index) }).collect();
            serde_json::to_vec(&list).map(|b| Response::json(200, b)).map_err(|_| 500)
        };
        if audio.is_some() {
            return list(&find::voices(video, &files), &|i| format!("/stream?link={hash}&index={i}&play"));
        }
        let find::Found { tracks, big } = find::subtitles(video, &files, MAX_SIZE);

        let id = r.param("track").unwrap_or_default();
        if id.is_empty() {
            for i in big {
                let mut told = self.told.lock().unwrap_or_else(PoisonError::into_inner);
                if told.contains(&(hash, i)) {
                    continue;
                }
                told.truncate(TOLD - 1);
                told.push_front((hash, i));
                let ((name, size), mb) = (&files[i - 1], |n: u64| n.div_ceil(1 << 20));
                ts_sys::log!("субтитры {name:?} не показаны: {} МБ, а предел {} МБ", mb(*size), mb(MAX_SIZE));
            }
            return list(&tracks, &|i| format!("/subs/{hash}/{video}?track={i}"));
        }
        let id: i64 = id.parse().map_err(|_| 400u16)?;
        // Только найденные дорожки: иначе так можно было бы прочитать любой файл раздачи.
        let track = tracks.iter().find(|t| i64::try_from(t.index) == Ok(id)).ok_or(404u16)?;
        self.track(r, hash, track)
    }

    fn track(&self, r: &mut Request, hash: Hash, t: &Track) -> Result<Response, u16> {
        // Проверяем до чтения: ждать раздачу ради ошибки в запросе незачем.
        let charset = Charset::named(&r.param("encoding").unwrap_or_default()).ok_or(400u16)?;
        let vtt = match r.param("format").map(|f| f.to_lowercase()).as_deref() {
            None | Some("vtt") => true,
            Some("original") => false,
            Some(_) => return Err(400),
        };
        let (raw, _turn) = self.read(r, hash, t.index).map_err(|e| {
            ts_sys::log!("субтитры не прочитаны: {:?}: {e}", t.name);
            if e.kind() == io::ErrorKind::TimedOut { 504u16 } else { 500 }
        })?;
        let (text, kind) = if vtt {
            let v = convert::to_vtt(raw, t.format).ok_or_else(|| {
                ts_sys::log!("субтитры не разобраны: {:?}", t.name);
                422u16
            })?;
            (v, "text/vtt")
        } else {
            (convert::decode(raw), "text/plain") // меняется только кодировка
        };
        // Из файла, где одни знаки `&`, перевод делает впятеро больше.
        if text.len() as u64 > 2 * MAX_SIZE {
            ts_sys::log!("субтитры не показаны: {:?} после перевода больше {} МБ", t.name, (2 * MAX_SIZE) >> 20);
            return Err(422);
        }
        Ok(Response::new(200).with("Content-Type", format!("{kind}; charset={}", charset.name())).bytes(charset.encode(text)))
    }

    /// Файл целиком и место среди читающих: пока его держат, перевод тоже не займёт лишней памяти.
    fn read(&self, r: &mut Request, hash: Hash, file: usize) -> io::Result<(Vec<u8>, Turn<'_>)> {
        let until = Instant::now() + WAIT;
        loop {
            if Instant::now() > until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self.needless(r) {
                return Err(needless());
            }
            let n = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
            let (mut n, _) = self.fewer.wait_timeout_while(n, STEP, |n| *n >= READS).unwrap_or_else(PoisonError::into_inner);
            if *n < READS {
                *n += 1;
                break;
            }
        }
        let turn = Turn(self);
        let mut film = self.core.reader(hash, file).map_err(io::Error::other)?;
        let size = film.size();
        if size > MAX_SIZE {
            return Err(io::Error::other("файл слишком велик"));
        }
        let mut out = vec![0; size as usize];
        let mut at = 0;
        while at < out.len() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let to = &mut out[at..];
            at += match film.next(at as u64, to.len(), left.min(STEP)).map_err(io::Error::other)? {
                None if self.needless(r) => return Err(needless()),
                None => continue,
                Some(Chunk::Memory { data, at, len }) => {
                    let n = len.min(to.len());
                    to[..n].copy_from_slice(&data[at..at + n]);
                    n
                }
                Some(Chunk::File { file, at, len }) => {
                    let n = len.min(to.len());
                    match ts_sys::read_at(&file, &mut to[..n], at)? {
                        0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                        n => n,
                    }
                }
            };
        }
        Ok((out, turn))
    }
}

#[cfg(test)]
mod tests;
