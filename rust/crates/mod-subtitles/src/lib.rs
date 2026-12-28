//! Субтитры, лежащие в раздаче рядом с фильмом: `GET /subs/<хеш>/<номер файла>` — список,
//! с `?track=N` — сами субтитры, по умолчанию в WebVTT. Ответы — как у TorrServer.

mod convert;
mod find;

use convert::Charset;
use find::Track;
use std::io;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::{Chunk, Hash, Phase, Torrent};
use ts_http::{Request, Response};
use ts_module::{Context, Core, Def, Module, On};

pub const DEF: Def = Def { id: "subtitles", default: true, paths: &["/subs"], events: false, start };

/// Субтитры — это килобайты; что больше, субтитрами не считаем.
const MAX_SIZE: u64 = 2 << 20;
/// Сколько ждать раздачу и сколько — сам файл.
const WAIT: Duration = Duration::from_secs(60);
/// Сколько файлов читать сразу, остальные ждут: чтение делит кэш раздачи с фильмом.
const READS: usize = 2;
/// Как часто смотреть, нужен ли ещё ответ.
const STEP: Duration = Duration::from_millis(500);

struct Subtitles {
    core: Arc<dyn Core>,
    on: On,
    reads: Mutex<usize>,
    fewer: Condvar,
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
    Ok(Box::new(Subtitles { core: c.core, on: c.on, reads: Mutex::new(0), fewer: Condvar::new() }))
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
        let parts = path.strip_prefix("/subs/").and_then(|p| p.split_once('/'));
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
        let tracks = find::tracks(video, &files, MAX_SIZE);

        let id = r.param("track").unwrap_or_default();
        if id.is_empty() {
            let url = |t: &Track| format!("/subs/{hash}/{video}?track={}", t.index);
            let list: Vec<Item> = tracks.iter().map(|t| Item { track: t, url: url(t) }).collect();
            return serde_json::to_vec(&list).map(|b| Response::json(200, b)).map_err(|_| 500);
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
        let raw = self.read(r, hash, t.index).map_err(|e| {
            ts_sys::log!("субтитры не прочитаны: {:?}: {e}", t.name);
            if e.kind() == io::ErrorKind::TimedOut { 504u16 } else { 500 }
        })?;
        let (text, kind) = if vtt {
            let v = convert::to_vtt(&raw, t.format).ok_or_else(|| {
                ts_sys::log!("субтитры не разобраны: {:?}", t.name);
                422u16
            })?;
            (v, "text/vtt")
        } else {
            (convert::decode(&raw), "text/plain") // меняется только кодировка
        };
        Ok(Response::new(200).with("Content-Type", format!("{kind}; charset={}", charset.name())).bytes(charset.encode(text)))
    }

    fn read(&self, r: &mut Request, hash: Hash, file: usize) -> io::Result<Vec<u8>> {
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
        let _turn = Turn(self);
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
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
