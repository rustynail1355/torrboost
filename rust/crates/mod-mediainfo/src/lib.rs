//! Сведения о дорожках файла: `GET /ffp/<хеш>/<номер файла>`, есть ли ffprobe — `GET /ffp/status`.
//! Ответы — как у TorrServer. Программа ffprobe в Docker-образе есть (`docker/ffprobe`), на других
//! системах её ставят отдельно: без неё модуль работает и отвечает, что её нет. Чем она отгорожена от
//! чужих адресов, — в крейте `feed`.

mod answer;

use std::collections::VecDeque;
use std::process::Command;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::Hash;
use ts_feed::{Go, Key, Place, Web};
use ts_http::{Request, Response};
use ts_module::{Context, Core, Def, Home, Module, On};

pub const DEF: Def = Def { id: "mediainfo", default: true, paths: &["/ffp"], events: false, start };

/// Срок всего запроса, как у TorrServer.
const TIME: Duration = Duration::from_secs(60);
/// Сколько ffprobe работает сразу: каждый читает файл мимо плеера и занимает кэш раздачи.
const RUNS: usize = 2;
/// Обычный ответ — единицы килобайт; у фильма с сотнями глав и шрифтов бывают сотни.
const ANSWER_MAX: u64 = 4 << 20;
/// Готовые ответы помним: приложения спрашивают об одном файле подряд, а он не меняется.
const KEEP: usize = 64;
const KEEP_SIZE: usize = 64 << 10;

struct Info {
    core: Arc<dyn Core>,
    home: Arc<dyn Home>,
    on: On,
    runs: AtomicUsize,
    ready: Mutex<VecDeque<(Key, Vec<u8>)>>,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    Ok(Box::new(Info { core: c.core, home: c.home, on: c.on, runs: AtomicUsize::new(0), ready: Mutex::default() }))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn error(code: u16, why: &str) -> Response {
    Response::json(code, serde_json::json!({ "error": why }).to_string())
}

impl Module for Info {
    fn handle(&self, r: &mut Request) -> Response {
        let parts = r.path.strip_prefix("/ffp/").and_then(|p| p.split_once('/'));
        let parts = parts.filter(|(h, i)| !h.is_empty() && !i.is_empty() && !i.contains('/')).map(|(h, i)| (h.to_string(), i.to_string()));
        match parts {
            _ if r.method != "GET" => {}
            None if r.path == "/ffp/status" => {
                let there = ts_sys::find_program("ffprobe").is_some();
                return Response::json(200, serde_json::json!({ "available": there }).to_string());
            }
            None => {}
            Some((hash, id)) => {
                let Some(program) = ts_sys::find_program("ffprobe") else { return error(404, "ffprobe binary not found") };
                let until = Instant::now() + TIME;
                // Ответ ещё нужен: клиент не ушёл, модуль включён, срок не вышел.
                let mut go = || match () {
                    _ if r.gone() => Err("client is gone"),
                    _ if !self.on.is_on(DEF.id) => Err("module is off"),
                    _ if Instant::now() > until => Err("too slow"),
                    _ => Ok(()),
                };
                return match self.probe(ts_sys::command(&program), &hash, &id, &mut go) {
                    Ok(b) => Response::json(200, b),
                    Err(e) => error(400, &format!("error getting data: {e}")),
                };
            }
        }
        Response::text(404, "404 page not found").with("Content-Type", "text/plain")
    }
}

impl Info {
    fn probe(&self, ffprobe: Command, hash: &str, id: &str, go: &mut Go) -> Result<Vec<u8>, String> {
        let hash: Hash = hash.parse().map_err(|_| "wrong hash")?;
        let t = ts_feed::torrent(&*self.core, hash, go)?;
        let file = ts_feed::file(&t, id)?;
        let ready = || lock(&self.ready).iter().find(|(k, _)| *k == (hash, file)).map(|(_, b)| b.clone());
        if let Some(b) = ready() {
            return Ok(b);
        }
        let _place = Place::wait(&self.runs, RUNS, go)?;
        // Пока ждали места, о том же файле мог спросить другой.
        if let Some(b) = ready() {
            return Ok(b);
        }
        // Имя, которое увидит приложение, — как у TorrServer: адрес временного порта ему ни к чему.
        // Номер — свой, а не из запроса: ответ запомнится и для тех, кто спросит о файле иначе.
        let shown = format!("http://127.0.0.1:{}/play/{hash}/{file}", self.home.port());
        let out = answer::shape(&self.ask(ffprobe, (hash, file), t.files[file - 1].len, go)?, &shown)?;
        if out.len() <= KEEP_SIZE {
            let mut ready = lock(&self.ready);
            ready.truncate(KEEP - 1);
            ready.push_front(((hash, file), out.clone()));
        }
        Ok(out)
    }

    /// Открывает временный порт и запускает ffprobe.
    fn ask(&self, mut ffprobe: Command, key: Key, len: u64, go: &mut Go) -> Result<Vec<u8>, String> {
        let web = Web::start(self.core.clone(), key, len).map_err(|e| format!("no local port: {e}"))?;
        // Адрес — последним и целиком наш: ни ключом, ни файлом ffprobe его не сочтёт.
        ffprobe.args(["-loglevel", "fatal", "-print_format", "json", "-show_format", "-show_streams", "-show_chapters"]);
        ffprobe.args(["-protocol_whitelist", "http,tcp", "-format_whitelist", FORMATS, &web.url()]);
        ts_feed::limit(&mut ffprobe);
        web.fence(&mut ffprobe);
        ts_feed::run(ffprobe, ANSWER_MAX, go)
    }
}

/// Что ffprobe можно разбирать: видео, звук, субтитры, картинки. Списков, которые ведут к другим адресам (HLS, DASH,
/// concat), и редких форматов здесь нет: файл раздачи пишет кто угодно.
const FORMATS: &str = "matroska,avi,mov,mpegts,mpeg,mpegvideo,m4v,h264,hevc,vvc,av1,obu,ivf,vc1,flv,asf,rm,ogg,nut,nuv,mxf,gxf,wtv,dv,swf,\
mp3,aac,ac3,ac4,eac3,dts,dtshd,truehd,mlp,flac,wav,w64,aiff,au,caf,ape,wv,tta,tak,dsf,iff,mpc,mpc8,amr,oma,voc,\
srt,ass,webvtt,sup,microdvd,subviewer,subviewer1,sami,mpl2,stl,lrc,\
jpeg_pipe,png_pipe,webp_pipe,bmp_pipe,tiff_pipe,gif,apng";

#[cfg(test)]
mod tests;
