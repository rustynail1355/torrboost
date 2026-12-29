//! Перекодирование для браузеров: `/gst/…`, те же адреса и ответы, что у TorrServer. Звук, а если
//! попросить, и видео переводит ffmpeg; своя программа нужна отдельно, без неё модуль так и отвечает.
//!
//! Работа одного зрителя — [`Task`]: что за файл и на каком он месте. ffmpeg при ней запущен, только пока
//! куски просят: минута тишины — остановлен, попросят снова — запустится с нужного места. Сразу их
//! не больше `max`, и ни один не переживает модуль.

mod conf;
mod hls;
mod line;
mod mp4;
mod probe;
mod run;
mod subs;

use conf::Conf;
use line::Line;
use probe::{FORMATS, Probe, VOICES};
use run::{Found, GPUS, Give, Gpu, How, Job, Plan, Ready, Seg, Shared, Tone, Voice, converts, lock};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use subs::Store;
use ts_contract::Hash;
use ts_feed::{Go, Key, Place};
use ts_http::{Body, Meta, Request, Response, Source, content};
use ts_module::{Context, Core, Def, Event, Module, On};

pub const DEF: Def = Def { id: "transcode", default: false, paths: &["/gst"], events: true, start };

/// Сколько файлов разбираем сразу и как долго: ffprobe читает файл мимо плеера.
const PROBES: usize = 2;
const PROBE_TIME: Duration = Duration::from_secs(60);
const PROBE_MAX: u64 = 4 << 20;
const PROBE_KEEP: (usize, Duration) = (64, Duration::from_secs(3600));
/// Сколько ждать один ответ: дольше не ждут и плееры.
const WAIT: Duration = Duration::from_secs(45);
/// Молчащий столько ffmpeg не ждём, а запускаем заново.
const SILENT: Duration = Duration::from_secs(180);
/// Без запросов ffmpeg останавливается.
const REST: Duration = Duration::from_secs(60);
/// Место нужно другому зрителю: столько тишины хватит, чтобы его отдать.
const YIELD: Duration = Duration::from_secs(20);
/// Столько закончивших сверх `max` не трогаем, пока их смотрят.
const SPARE: usize = 2;
const TASKS: usize = 32;
const TEXTS: usize = 32;
/// Столько раз за один запрос запускаем ffmpeg.
const TRIES: usize = 3;
/// С этого номера идут субтитры и озвучки из соседних файлов.
const OUTSIDE: usize = 1000;
const OUTSIDE_MAX: usize = 16;
/// Сколько ждать одну такую дорожку и все вместе: без них плейлист не отдаём.
const TRACK_TIME: Duration = Duration::from_secs(3);
const FIRST_TIME: Duration = Duration::from_secs(1);
const OUTSIDE_TIME: Duration = Duration::from_secs(5);
const SUBS_WAIT: Duration = Duration::from_secs(5);

/// Отказ: код и причина. Чужих имён и адресов в причине нет.
type Fail = (u16, String);

struct Transcode {
    all: Arc<All>,
    clock: Option<(Sender<()>, JoinHandle<()>)>,
}

struct All {
    core: Arc<dyn Core>,
    on: On,
    dir: PathBuf,
    /// Строки раздела `[transcode]`.
    lines: HashMap<String, String>,
    conf: Mutex<Conf>,
    tasks: Mutex<HashMap<String, Arc<Task>>>,
    probes: Mutex<VecDeque<(Key, Instant, Probe)>>,
    probing: AtomicUsize,
    tools: Mutex<Option<Arc<Tools>>>,
    /// Видеокарта не справилась: до новых настроек обходимся процессором.
    no_gpu: AtomicBool,
    /// Запускает ffmpeg кто-то один: иначе их стало бы больше предела.
    start: Mutex<()>,
}

/// Что умеет ffmpeg на этом компьютере.
#[derive(Default)]
struct Tools {
    version: String,
    tone: Option<Tone>,
    /// Что из видеокарт работает: для видео до 1080p и для большего.
    gpus: [Mutex<Option<Option<&'static Gpu>>>; 2],
    encoders: String,
}

struct Task {
    id: String,
    key: Key,
    audio: Mutex<i64>,
    plan: Mutex<Arc<Plan>>,
    job: Mutex<Option<Job>>,
    /// Заголовок и к чему он: у другой звуковой дорожки он другой.
    init: Mutex<Option<(Arc<Plan>, Arc<mp4::Init>)>>,
    outside: Mutex<Outside>,
    used: Mutex<Instant>,
    /// Раздачу закрыли. Попросят кусок — откроется снова.
    closed: AtomicBool,
}

#[derive(Default)]
struct Outside {
    subs: Vec<Extra>,
    /// Ещё не загруженные: место в списке и запись о дорожке. `None` — списка пока нет.
    left: Option<VecDeque<(usize, Value)>>,
    /// Сколько раз ещё пробовать; 0 — загружено или бесполезно.
    tries: usize,
}

#[derive(Clone)]
struct Extra {
    index: usize,
    name: String,
    language: String,
    store: Arc<Store>,
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let conf = Conf::load(&c.dir).with_lines(&c.set)?.tidy();
    let all = Arc::new(All {
        core: c.core,
        on: c.on,
        dir: c.dir,
        lines: c.set,
        conf: Mutex::new(conf),
        tasks: Mutex::default(),
        probes: Mutex::default(),
        probing: AtomicUsize::new(0),
        tools: Mutex::default(),
        no_gpu: AtomicBool::new(false),
        start: Mutex::default(),
    });
    let (stop, rx) = channel();
    let a = all.clone();
    let clock = move || {
        while rx.recv_timeout(Duration::from_secs(5)) == Err(RecvTimeoutError::Timeout) {
            a.tidy();
        }
    };
    let clock = std::thread::Builder::new().name("transcode".into()).stack_size(128 << 10).spawn(clock).map_err(|e| e.to_string())?;
    Ok(Box::new(Transcode { all, clock: Some((stop, clock)) }))
}

impl Drop for Transcode {
    fn drop(&mut self) {
        if let Some((stop, t)) = self.clock.take() {
            drop(stop);
            let _ = t.join();
        }
        let tasks: Vec<_> = lock(&self.all.tasks).drain().map(|(_, t)| t).collect();
        end(tasks.iter().map(|t| &**t));
    }
}

/// Останавливает ffmpeg этих зрителей: сначала все программы, потом их порты.
fn end<'a>(tasks: impl Iterator<Item = &'a Task>) {
    let mut jobs: Vec<Job> = tasks.filter_map(|t| lock(&t.job).take()).collect();
    jobs.iter_mut().for_each(Job::halt);
    std::thread::scope(|all| jobs.into_iter().for_each(|j| drop(all.spawn(|| drop(j)))));
}

impl Task {
    fn plan(&self) -> Arc<Plan> {
        lock(&self.plan).clone()
    }

    /// Другая звуковая дорожка: заголовок и куски уже не те.
    fn listen(&self, audio: i64, voice: Option<Voice>) {
        let mut now = lock(&self.audio);
        if *now == audio {
            return;
        }
        *now = audio;
        let mut plan = lock(&self.plan);
        let track = track(&plan.probe, audio, voice.as_ref());
        let which = |t: &Option<probe::Track>, v: &Option<Voice>| (t.as_ref().map(|t| t.stream), v.as_ref().map(|v| v.key));
        if which(&track, &voice) == which(&plan.audio, &plan.voice) {
            return;
        }
        let p = &**plan;
        let (conf, probe, line, texts) = (p.conf.clone(), p.probe.clone(), p.line.clone(), p.texts.clone());
        *plan = Arc::new(Plan { key: p.key, len: p.len, conf, probe, line, audio: track, voice, texts });
        drop(plan);
        let old = lock(&self.job).take();
        drop(now);
        drop(old);
    }

    fn touch(&self) {
        *lock(&self.used) = Instant::now();
    }
}

/// Дорожка, которую слушают: из озвучки, если она есть, иначе из самого фильма.
fn track(film: &Probe, audio: i64, voice: Option<&Voice>) -> Option<probe::Track> {
    voice.map_or_else(|| film.audio(audio), Voice::track).cloned()
}

/// Имя зрителя из запроса: попадает в адреса плейлиста, поэтому только простые знаки.
fn session(s: &str) -> Option<&str> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    Some(s).filter(|s| (1..=64).contains(&s.len()) && s.bytes().all(plain))
}

/// Имя работы: `<хеш>` или `<хеш>.<зритель>`.
fn id(s: &str) -> Option<(Hash, String)> {
    let (hash, viewer) = s.split_once('.').map_or((s, None), |(h, v)| (h, Some(v)));
    let hash: Hash = hash.parse().ok()?;
    match viewer {
        None => Some((hash, hash.to_string())),
        Some(v) => session(v).map(|v| (hash, format!("{hash}.{v}"))),
    }
}

fn first(r: &Request, names: &[&str]) -> String {
    names.iter().filter_map(|n| r.param(n)).find(|v| !v.is_empty()).unwrap_or_default()
}

fn number(r: &Request, name: &str, or: i64) -> i64 {
    r.param(name).and_then(|v| v.parse::<i32>().ok()).map_or(or, i64::from)
}

fn not_found() -> Response {
    Response::text(404, "404 page not found").with("Content-Type", "text/plain")
}

fn fail((code, why): Fail) -> Response {
    Response::text(code, why)
}

fn list(text: String) -> Response {
    Response::new(200).with("Content-Type", "application/vnd.apple.mpegurl; charset=utf-8").bytes(text.into_bytes())
}

impl Module for Transcode {
    fn handle(&self, r: &mut Request) -> Response {
        let path = r.path.clone();
        let path = path.strip_prefix("/gst/").unwrap_or_default();
        match (r.method.as_str(), path) {
            ("GET" | "POST", "settings") => return self.all.settings(r),
            ("GET", "echo") => return self.all.echo(r),
            ("GET", "remove") => return self.all.remove(r),
            ("GET", _) => {}
            _ => return not_found(),
        }
        let Some((who, what)) = path.split_once('/') else { return not_found() };
        if what == "heartbeat" {
            return self.all.heartbeat(who, r);
        }
        let resp = match what {
            "probe" => self.all.probe_answer(who, r).unwrap_or_else(fail),
            "master.m3u8" => self.all.master(who, r).unwrap_or_else(fail),
            _ => {
                let task = id(who).and_then(|(_, id)| lock(&self.all.tasks).get(&id).cloned());
                let known = ["video.m3u8", "init.mp4"].contains(&what) || what.starts_with("seg/") || what.starts_with("subs/");
                match task {
                    _ if !known => return not_found(),
                    None => Response::new(404),
                    Some(t) => {
                        t.touch();
                        self.all.piece(&t, what, r).unwrap_or_else(fail)
                    }
                }
            }
        };
        let resp = resp.with("Cache-Control", "no-store, no-cache, must-revalidate, max-age=0");
        resp.with("Pragma", "no-cache").with("Expires", "0")
    }

    fn event(&self, e: &Event) {
        if let Event::TorrentClosed(hash) = e {
            let tasks: Vec<_> = lock(&self.all.tasks).values().filter(|t| t.key.0 == *hash).cloned().collect();
            tasks.iter().for_each(|t| t.closed.store(true, Release));
            end(tasks.iter().map(|t| &**t));
        }
    }

    fn trouble(&self) -> String {
        match ["ffmpeg", "ffprobe"].iter().find(|p| ts_sys::find_program(p).is_none()) {
            Some(p) => format!("нет программы {p}: установите ffmpeg"),
            None => String::new(),
        }
    }
}

impl All {
    /// Раз в несколько секунд: кто ушёл, того ffmpeg останавливаем, а потом и забываем.
    fn tidy(&self) {
        let keep = Duration::from_secs((lock(&self.conf).inactive_minutes as u64 + 20) * 60);
        let tasks: Vec<_> = lock(&self.tasks).values().cloned().collect();
        let quiet = |t: &&Arc<Task>| lock(&t.job).as_ref().is_some_and(|j| j.shared.idle() > REST);
        end(tasks.iter().filter(quiet).map(|t| &**t));
        let mut gone = vec![];
        lock(&self.tasks).retain(|_, t| {
            let old = lock(&t.used).elapsed() > keep;
            if old {
                gone.push(t.clone());
            }
            !old
        });
        end(gone.iter().map(|t| &**t));
        lock(&self.probes).retain(|(_, at, _)| at.elapsed() < PROBE_KEEP.1);
    }

    /// Ответ ещё нужен: клиент не ушёл, модуль включён, срок не вышел.
    fn go<'a, 'r>(&'a self, r: &'a mut Request<'r>, time: Duration) -> impl FnMut() -> Result<(), &'static str> + use<'a, 'r> {
        let until = Instant::now() + time;
        move || match () {
            _ if r.gone() => Err("client is gone"),
            _ if !self.on.is_on(DEF.id) => Err("module is off"),
            _ if Instant::now() > until => Err("too slow"),
            _ => Ok(()),
        }
    }

    fn settings(&self, r: &mut Request) -> Response {
        let bad = |why: &str| Response::json(400, json!({ "error": why }).to_string());
        if r.method == "GET" {
            let conf = lock(&self.conf).clone();
            return Response::json(200, json!({ "built_in": true, "config": conf, "defaults": Conf::default() }).to_string());
        }
        let body = match r.body(64 << 10) {
            Ok(b) => b,
            Err(e) => return e.into(),
        };
        let v: Value = match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => return bad(&e.to_string()),
        };
        let new = match (v["action"].as_str().filter(|a| !a.is_empty()).or(Some("set")), v.get("config").filter(|c| !c.is_null())) {
            (Some("def"), _) => None,
            (Some("set"), None) => return bad("config is required"),
            (Some("set"), Some(c)) => match serde_json::from_value::<Conf>(c.clone()) {
                Ok(c) => Some(c.tidy()),
                Err(e) => return bad(&e.to_string()),
            },
            _ => return bad("unknown action"),
        };
        if let Err(e) = Conf::save(&self.dir, new.as_ref()) {
            ts_sys::log!("модуль transcode: настройки не записаны: {e}");
            return Response::json(500, json!({ "error": "settings are not saved" }).to_string());
        }
        // Строки файла настроек главнее присланного; они проверены при запуске.
        if let Ok(c) = new.unwrap_or_default().with_lines(&self.lines) {
            *lock(&self.conf) = c.tidy();
        }
        self.no_gpu.store(false, Release);
        Response::json(200, r#"{"status":"ok"}"#)
    }

    fn echo(&self, r: &mut Request) -> Response {
        let one = |there: bool, works: bool| json!({ "found": there, "available": there, "works": works });
        let probe = ts_sys::find_program("ffprobe").is_some();
        let there = ts_sys::find_program("ffmpeg").is_some();
        let tools = self.tools(&mut self.go(r, Duration::from_secs(10)));
        let mut main = one(there, tools.is_ok());
        let mut tone = one(false, false);
        match &tools {
            Ok(t) => {
                main["version"] = t.version.clone().into();
                tone = one(t.tone.is_some(), t.tone.is_some());
            }
            Err(e) => main["error"] = e.clone().into(),
        }
        let all = json!({ "gst_discoverer": one(probe, probe), "gstreamer": main, "hdr_tone_mapping": tone, "embedded_runtime": one(false, false) });
        // Lampa по коду 200 решает, что перекодирование есть, и пускает видео сюда.
        Response::json(if tools.is_ok() && probe { 200 } else { 503 }, all.to_string())
    }

    fn remove(&self, r: &mut Request) -> Response {
        let who = first(r, &["hash", "id"]);
        if who.is_empty() {
            return Response::new(400);
        }
        let Some((hash, id)) = id(&who) else { return Response::new(404) };
        let mut tasks = lock(&self.tasks);
        let Some(t) = tasks.remove(&id) else { return Response::new(404) };
        let others = tasks.values().any(|t| t.key.0 == hash);
        drop(tasks);
        end([&*t].into_iter());
        if !others {
            let body = json!({ "action": "drop", "hash": hash.to_string() }).to_string();
            self.core.ask("POST", "/torrents", body.as_bytes(), &mut || !self.on.is_on(DEF.id) || r.gone());
        }
        Response::json(200, r#"{"success":true}"#)
    }

    /// Состояние раздачи; кто спрашивает по голому хешу, тому годится любой её зритель.
    fn heartbeat(&self, who: &str, r: &mut Request) -> Response {
        let Some((hash, id)) = id(who) else { return Response::new(404) };
        let tasks = lock(&self.tasks);
        let any = || tasks.values().find(|t| t.key.0 == hash && !who.contains('.'));
        let Some(t) = tasks.get(&id).or_else(any).filter(|t| !t.closed.load(Acquire)).cloned() else { return Response::new(404) };
        drop(tasks);
        t.touch();
        let mut ask = |path: &str| {
            let body = json!({ "action": "get", "hash": hash.to_string() }).to_string();
            self.core.ask("POST", path, body.as_bytes(), &mut || !self.on.is_on(DEF.id) || r.gone())
        };
        let cache = ask("/cache");
        if cache.code == 200 && cache.body != b"{}" {
            let Ok(mut v) = serde_json::from_slice::<Value>(&cache.body) else { return Response::new(500) };
            if let Some(t) = v.get_mut("Torrent") {
                *t = no_keys(t.take());
            }
            return Response::json(200, v.to_string());
        }
        let torrent: Value = serde_json::from_slice(&ask("/torrents").body).unwrap_or_default();
        Response::json(200, json!({ "Hash": hash.to_string(), "Torrent": no_keys(torrent) }).to_string())
    }

    fn probe_answer(&self, who: &str, r: &mut Request) -> Result<Response, Fail> {
        let file = first(r, &["index", "id", "fileID"]);
        if file.is_empty() {
            return Ok(Response::new(400));
        }
        let conf = lock(&self.conf).clone();
        let (_, _, p) = self.probe(who, &file, &conf, &mut self.go(r, PROBE_TIME))?;
        serde_json::to_vec(&p).map(|b| Response::json(200, b)).map_err(|e| (500, e.to_string()))
    }

    /// Разбирает файл и проверяет, можно ли его показать.
    fn probe(&self, hash: &str, file: &str, conf: &Conf, go: &mut Go) -> Result<(Key, u64, Probe), Fail> {
        let (key, len, p) = self.look(hash, file, FORMATS, go)?;
        fits(conf, &p).map_err(|e| (502, e))?;
        Ok((key, len, p))
    }

    /// Озвучка с этим номером: место в списке `/audio`, считая с `OUTSIDE`. Номер меньше — дорожка самого фильма, `None`.
    fn voice(&self, film: Key, audio: i64, go: &mut Go) -> Result<Option<Voice>, Fail> {
        let Some(n) = usize::try_from(audio).ok().and_then(|n| n.checked_sub(OUTSIDE)) else { return Ok(None) };
        let a = self.core.ask("GET", &format!("/audio/{}/{}", film.0, film.1), b"", &mut || go().is_err());
        if a.code >= 500 {
            return Err((502, "the list of audio files is not ready".into()));
        }
        let list: Vec<Value> = serde_json::from_slice(&a.body).unwrap_or_default();
        let file = list.get(n).and_then(|x| x["index"].as_u64()).ok_or((404, "no such audio track".to_string()))?;
        let (key, len, probe) = self.look(&film.0.to_string(), &file.to_string(), VOICES, go)?;
        let voice = Voice { key, len, probe };
        voice.track().ok_or((502, "no audio in this file".to_string()))?;
        if !voice.seeks() {
            return Err((502, "this audio file has no index, and its frames differ in size: the right minute cannot be found".into()));
        }
        Ok(Some(voice))
    }

    fn listen(&self, t: &Task, audio: i64, go: &mut Go) -> Result<(), Fail> {
        let was = *lock(&t.audio);
        if was != audio {
            let voice = self.voice(t.key, audio, go)?;
            // Пока озвучку разбирали, зритель мог выбрать другую.
            if *lock(&t.audio) == was {
                t.listen(audio, voice);
            }
        }
        Ok(())
    }

    /// Разбирает файл; `formats` — какие можно открывать.
    fn look(&self, hash: &str, file: &str, formats: &str, go: &mut Go) -> Result<(Key, u64, Probe), Fail> {
        let slow = |e: String| (if e == "too slow" { 504 } else { 502 }, e);
        let hash: Hash = hash.parse().map_err(|_| slow("wrong hash".into()))?;
        let t = ts_feed::torrent(&*self.core, hash, go).map_err(slow)?;
        let file = ts_feed::file(&t, file).map_err(slow)?;
        let (key, len) = ((hash, file), t.files[file - 1].len);
        let ready = || lock(&self.probes).iter().find(|(k, ..)| *k == key).map(|(.., p)| p.clone());
        let p = match ready() {
            Some(p) => p,
            None => {
                let _place = Place::wait(&self.probing, PROBES, go).map_err(slow)?;
                match ready() {
                    Some(p) => p, // пока ждали места, о том же файле спросил другой
                    None => {
                        let p = self.ask(key, len, formats, go).map_err(slow)?;
                        let mut all = lock(&self.probes);
                        all.truncate(PROBE_KEEP.0 - 1);
                        all.push_front((key, Instant::now(), p.clone()));
                        p
                    }
                }
            }
        };
        Ok((key, len, p))
    }

    fn ask(&self, key: Key, len: u64, formats: &str, go: &mut Go) -> Result<Probe, String> {
        let program = ts_sys::find_program("ffprobe").ok_or("ffprobe is not installed")?;
        let web = ts_feed::Web::start(self.core.clone(), key, len).map_err(|e| format!("no local port: {e}"))?;
        let mut c = ts_sys::command(&program);
        c.args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"]);
        if formats == VOICES {
            c.args(["-show_packets", "-read_intervals", "%+#32"]); // для `Probe::pace`
        }
        c.args(["-protocol_whitelist", "http,tcp", "-format_whitelist", formats, &web.url()]);
        web.fence(&mut c);
        ts_feed::limit(&mut c);
        Probe::read(&ts_feed::run(c, PROBE_MAX, go)?, len)
    }

    /// Что умеет ffmpeg. Спрашиваем один раз, если он есть.
    fn tools(&self, go: &mut Go) -> Result<Arc<Tools>, String> {
        let mut tools = lock(&self.tools);
        if let Some(t) = &*tools {
            return Ok(t.clone());
        }
        let program = ts_sys::find_program("ffmpeg").ok_or("ffmpeg is not installed")?;
        let mut ask = |args: &[&str]| {
            let mut c = ts_sys::command(&program);
            c.arg("-hide_banner").args(args);
            ts_feed::run(c, 1 << 20, go).map(|b| String::from_utf8_lossy(&b).into_owned())
        };
        let about = ask(&["-version"])?;
        let version = about.split_whitespace().nth(2).unwrap_or_default().to_string();
        let filters = ask(&["-filters"])?;
        let has = |f: &str| filters.lines().any(|l| l.split_whitespace().nth(1) == Some(f));
        let tone = match () {
            _ if has("zscale") && has("tonemap") => Some(Tone::Zimg),
            _ if ask(&["-h", "filter=scale"])?.contains("out_transfer") => Some(Tone::Scale),
            _ => None,
        };
        let encoders = ask(&["-encoders"])?;
        let t = Arc::new(Tools { version, tone, encoders, ..Tools::default() });
        *tools = Some(t.clone());
        Ok(t)
    }

    /// Чем перекодировать этот фильм.
    fn how(&self, p: &Plan, go: &mut Go) -> Result<How, String> {
        let Some(v) = p.probe.video().filter(|_| converts(&p.conf, &p.probe)) else { return Ok(How::default()) };
        let tools = self.tools(go)?;
        let tone = tools.tone;
        if p.conf.hdr && v.is_hdr() && tone.is_none() {
            return Err("this ffmpeg cannot convert HDR: it needs zscale and tonemap, or version 8".into());
        }
        if !p.conf.gpu || !p.conf.hardware_acceleration || self.no_gpu.load(Acquire) {
            return Ok(How { gpu: None, tone });
        }
        let big = v.width > 1920 || v.height > 1088;
        let mut found = lock(&tools.gpus[usize::from(big)]);
        if found.is_none() {
            let program = ts_sys::find_program("ffmpeg").ok_or("ffmpeg is not installed")?;
            let mut works = |g: &&Gpu| {
                let mut c = ts_sys::command(&program);
                c.args(run::trial(g, if big { "3840x2160" } else { "1920x1080" }));
                let until = Instant::now() + Duration::from_secs(10);
                let mut go = || if Instant::now() > until { Err("too slow") } else { go() };
                ts_feed::run(c, 1 << 10, &mut go).is_ok()
            };
            let known = |g: &&Gpu| tools.encoders.lines().any(|l| l.split_whitespace().nth(1) == Some(g.name));
            let card = GPUS.iter().filter(known).find(&mut works);
            go()?; // зритель ушёл посреди пробы: она ничего не значит
            *found = Some(card);
        }
        Ok(How { gpu: found.flatten(), tone })
    }

    fn master(&self, who: &str, r: &mut Request) -> Result<Response, Fail> {
        let file = first(r, &["index", "id", "fileID"]);
        if file.is_empty() || who.contains('.') {
            return Err((502, "bad gstreamer source".into()));
        }
        let viewer = r.param("sid").unwrap_or_default();
        let (audio, seconds) = (number(r, "audio", 0), number(r, "seconds", 0));
        let t = self.task(who, session(&viewer), &file, audio, &mut self.go(r, PROBE_TIME))?;
        t.touch();
        let p = t.plan();
        let init = self.init(&t, p.line.index_of_second(seconds), r)?;
        let outside = self.load_outside(&t, r);
        let mut names: Vec<Extra> = vec![];
        if p.conf.subtitles {
            let own = |(t, s): &(probe::Track, Arc<Store>)| Extra {
                index: t.index,
                name: hls::sub_name(t),
                language: t.language.clone(),
                store: s.clone(),
            };
            names.extend(p.texts.iter().map(own));
            names.extend(outside);
        }
        let subs: Vec<_> = names.iter().map(|x| hls::Sub { index: x.index, name: &x.name, language: &x.language }).collect();
        Ok(list(hls::master(&t.id, &p, &init, &subs, audio, seconds)))
    }

    /// Работа этого зрителя: прежняя, если он смотрит тот же файл, или новая.
    fn task(&self, hash: &str, viewer: Option<&str>, file: &str, audio: i64, go: &mut Go) -> Result<Arc<Task>, Fail> {
        let conf = lock(&self.conf).clone();
        let (key, len, probe) = self.probe(hash, file, &conf, go)?;
        let id = viewer.map_or(key.0.to_string(), |v| format!("{}.{v}", key.0));
        let same = |t: &Arc<Task>| t.key == key && t.plan().conf == conf;
        // Отдельной строкой: внутри `if let` замок держался бы, пока разбирают озвучку, и ждали бы все зрители.
        let old = lock(&self.tasks).get(&id).filter(|t| same(t)).cloned();
        if let Some(t) = old {
            self.listen(&t, audio, go)?;
            return Ok(t);
        }
        let voice = self.voice(key, audio, go)?;
        let mut cues = None;
        if probe.is_matroska() && !converts(&conf, &probe) {
            let _place = Place::wait(&self.probing, PROBES, go).map_err(|e| (504, e))?;
            let r = self.core.reader(key.0, key.1).map_err(|e| (502, e.to_string()))?;
            cues = line::cues(r, &mut || go().is_ok()).and_then(|c| Line::by_cues(c, probe.duration));
            go().map_err(|e| (504, e.to_string()))?;
        }
        let line = cues.unwrap_or_else(|| Line::even(conf.segment_seconds, probe.duration));
        let texts = probe.tracks.iter().filter(|t| conf.subtitles && t.is_text()).take(TEXTS);
        let texts = texts.map(|t| (t.clone(), Arc::default())).collect();
        let tries = if conf.subtitles { TRIES } else { 0 };
        let plan = Plan { key, len, audio: track(&probe, audio, voice.as_ref()), voice, conf: conf.clone(), probe, line, texts };
        let t = Arc::new(Task {
            id: id.clone(),
            key,
            audio: Mutex::new(audio),
            plan: Mutex::new(Arc::new(plan)),
            job: Mutex::default(),
            init: Mutex::default(),
            outside: Mutex::new(Outside { tries, ..Outside::default() }),
            used: Mutex::new(Instant::now()),
            closed: AtomicBool::new(false),
        });
        let mut old = vec![];
        let mut tasks = lock(&self.tasks);
        if let Some(t) = tasks.get(&id).filter(|t| same(t)).cloned() {
            drop(tasks);
            self.listen(&t, audio, go)?; // тот же плеер спросил дважды сразу
            return Ok(t);
        }
        old.extend(tasks.insert(id.clone(), t.clone()));
        while tasks.len() > TASKS {
            let last = tasks.iter().filter(|(k, _)| **k != id).min_by_key(|(_, t)| *lock(&t.used)).map(|(k, _)| k.clone());
            old.extend(last.and_then(|k| tasks.remove(&k)));
        }
        drop(tasks);
        end(old.iter().map(|t| &**t));
        Ok(t)
    }

    /// Запускает ffmpeg с этого куска, если `need` ещё верно.
    fn launch(&self, t: &Task, i: usize, need: &dyn Fn(&Task) -> bool, go: &mut Go) -> Result<(), Fail> {
        let lost = |e: String| (502, e);
        let p = t.plan();
        // Раздачу могли закрыть по тишине: открываем снова.
        let torrent = ts_feed::torrent(&*self.core, t.key.0, go).map_err(lost)?;
        if torrent.files.get(t.key.1 - 1).map(|f| f.len) != Some(p.len) {
            return Err((502, "the torrent has changed".into()));
        }
        let program = ts_sys::find_program("ffmpeg").ok_or((502, "ffmpeg is not installed".to_string()))?;
        let how = self.how(&p, go).map_err(lost)?;
        let _one = lock(&self.start);
        if !need(t) || !Arc::ptr_eq(&p, &t.plan()) {
            return Ok(());
        }
        // Удалённому зрителю ffmpeg уже никто не остановил бы.
        let tasks: Vec<_> = lock(&self.tasks).values().cloned().collect();
        if !tasks.iter().any(|x| std::ptr::eq(&**x, t)) {
            return Err((404, "the viewer is removed".into()));
        }
        let mut old: Vec<Job> = lock(&t.job).take().into_iter().collect();
        old.iter_mut().for_each(Job::halt);
        let runs = lock(&self.conf).runs();
        let works = |x: &Task| lock(&x.job).as_ref().filter(|j| j.shared.works()).map(|j| j.shared.idle());
        loop {
            let busy: Vec<_> = tasks.iter().filter_map(|x| works(x).map(|idle| (idle, x))).collect();
            if busy.len() < runs {
                break;
            }
            let Some((_, x)) = busy.iter().filter(|(idle, _)| *idle > YIELD).max_by_key(|(idle, _)| *idle) else {
                return Err((503, format!("too many viewers: {runs} at once")));
            };
            let job = lock(&x.job).take();
            old.extend(job);
            old.iter_mut().for_each(Job::halt);
        }
        let done = |x: &Task| lock(&x.job).as_ref().filter(|j| !j.shared.works()).map(|j| j.shared.idle());
        for x in spare(tasks.iter().filter_map(|x| done(x).map(|idle| (idle, x))).collect(), runs) {
            old.extend(lock(&x.job).take());
        }
        let job = Job::start(&program, self.core.clone(), &p, how, i).map_err(lost)?;
        t.closed.store(false, Release);
        *lock(&t.job) = Some(job);
        // Пока запускали, модуль могли выключить, а зрителя удалить.
        if !lock(&self.tasks).values().any(|x| std::ptr::eq(&**x, t)) {
            old.extend(lock(&t.job).take());
        }
        drop(_one);
        Ok(())
    }

    /// Ждёт, пока `find` не найдёт готовое; когда ждать нечего, запускает ffmpeg.
    fn wait<T>(&self, t: &Task, i: usize, r: &mut Request, find: &dyn Fn(&Shared, &Plan) -> Look<T>) -> Result<T, Fail> {
        let mut go = self.go(r, WAIT);
        let mut tries = 0;
        loop {
            go().map_err(|e| (if e == "too slow" { 504 } else { 502 }, e.to_string()))?;
            let p = t.plan();
            let now = lock(&t.job).as_ref().map(|j| j.shared.clone());
            if let Some(s) = &now {
                match find(s, &p) {
                    Look::Ready(x) => return Ok(x),
                    Look::Soon(quiet) if quiet < SILENT => {
                        s.wait(Duration::from_millis(100));
                        continue;
                    }
                    Look::Failed(e) => {
                        if GPUS.iter().any(|g| e.contains(g.name)) && !self.no_gpu.swap(true, AcqRel) {
                            ts_sys::log!("модуль transcode: видеокарта не справилась, перекодирует процессор: {e}");
                        } else if tries > 0 {
                            ts_sys::log!("модуль transcode: {e}");
                            return Err((502, e));
                        }
                    }
                    _ => {}
                }
            }
            if tries == TRIES {
                return Err((503, "the player asks for different places at once".into()));
            }
            tries += 1;
            // Пока ждали очереди, ffmpeg мог запустить другой запрос.
            let was = now.map(|s| Arc::as_ptr(&s));
            let same = move |t: &Task| lock(&t.job).as_ref().map(|j| Arc::as_ptr(&j.shared)) == was;
            self.launch(t, i, &same, &mut go)?;
        }
    }

    fn init(&self, t: &Task, i: usize, r: &mut Request) -> Result<Arc<mp4::Init>, Fail> {
        let plan = t.plan();
        if let Some((_, i)) = lock(&t.init).as_ref().filter(|(p, _)| Arc::ptr_eq(p, &plan)) {
            return Ok(i.clone());
        }
        let last = plan.line.count().saturating_sub(1);
        let find = |s: &Shared, _: &Plan| match (s.init(), s.error()) {
            (Ok(i), _) => Look::Ready(i),
            (_, Some(e)) => Look::Failed(e),
            (Err(quiet), _) => Look::Soon(quiet),
        };
        let init = self.wait(t, i.min(last), r, &find)?;
        if Arc::ptr_eq(&plan, &t.plan()) {
            *lock(&t.init) = Some((plan, init.clone()));
        }
        Ok(init)
    }

    fn piece(&self, t: &Arc<Task>, what: &str, r: &mut Request) -> Result<Response, Fail> {
        let audio = number(r, "audio", *lock(&t.audio));
        let seconds = number(r, "seconds", 0);
        let line = &t.plan().line;
        if what == "video.m3u8" {
            return Ok(list(hls::video(line, line.index_of_second(seconds), audio)));
        }
        if what == "init.mp4" {
            self.listen(t, audio, &mut self.go(r, WAIT))?;
            let init = self.init(t, line.index_of_second(seconds), r)?;
            return Ok(Response::new(200).with("Content-Type", "video/mp4").bytes(init.bytes.clone()));
        }
        if let Some(n) = what.strip_prefix("seg/") {
            let index = n.strip_suffix(".m4s").unwrap_or(n).parse::<u32>().ok().map(|n| n as usize);
            let Some(i) = index else { return Ok(Response::new(400)) };
            if i >= line.count() {
                return Err((404, "no such segment".into()));
            }
            self.listen(t, audio, &mut self.go(r, WAIT))?;
            return self.segment(t, i, r);
        }
        let what = what.strip_prefix("subs/").unwrap_or_default();
        let number = |s: &str| s.parse::<u32>().ok().map(|n| n as usize);
        if let Some(n) = what.strip_suffix(".m3u8").filter(|n| !n.contains('/')) {
            return Ok(number(n).map_or(Response::new(400), |n| list(hls::subtitles(line, n))));
        }
        let parts = what.strip_suffix(".vtt").and_then(|s| s.split_once('/'));
        let Some((n, i)) = parts.and_then(|(n, i)| number(n).zip(number(i))) else { return Ok(Response::new(400)) };
        if i >= line.count() {
            return Err((404, "no such segment".into()));
        }
        let (from, to) = (line.start(i), line.end(i));
        let text = match self.store(t, n) {
            None => subs::empty(from),
            Some(s) => {
                // Без ffmpeg новых реплик не будет: ждать нечего.
                let works = lock(&t.job).as_ref().is_some_and(|j| j.shared.works());
                let mut go = self.go(r, SUBS_WAIT);
                s.piece(from, to, if works { SUBS_WAIT } else { Duration::ZERO }, &mut || go().is_ok())
                    .ok_or((503, "not read yet".to_string()))?
            }
        };
        Ok(Response::new(200).with("Content-Type", "text/vtt; charset=utf-8").bytes(text.into_bytes()))
    }

    fn store(&self, t: &Task, n: usize) -> Option<Arc<Store>> {
        let own = t.plan().texts.iter().find(|(x, _)| x.index == n).map(|(_, s)| s.clone());
        own.or_else(|| lock(&t.outside).subs.iter().find(|x| x.index == n).map(|x| x.store.clone()))
    }

    fn segment(&self, t: &Arc<Task>, i: usize, r: &mut Request) -> Result<Response, Fail> {
        let part = r.header("Range").is_some();
        let find = |s: &Shared, p: &Plan| match s.find(i, &p.line) {
            // Часть куска отдаём, когда известна его длина.
            Found::Ready(seg) if part && seg.state().0 == Ready::Growing => Look::Soon(Duration::ZERO),
            Found::Ready(seg) => Look::Ready(seg),
            Found::Soon(quiet) => Look::Soon(quiet),
            Found::Failed(e) => Look::Failed(e),
            Found::Far => Look::Nothing,
        };
        let seg: Arc<Seg> = self.wait(t, i, r, &find)?;
        let shared = lock(&t.job).as_ref().map(|j| j.shared.clone());
        let give = |skip: u64| Box::new(Give { seg: seg.clone(), skip: skip as usize, part: 0, shared: shared.clone() }) as Box<dyn Source>;
        let mut resp = Response::new(200).with("Content-Type", "video/mp4");
        match seg.state() {
            // Кусок без единого кадра: пустая коробка, иначе плеер счёл бы ответ ошибкой.
            (Ready::Done, 0) => Ok(resp.bytes(b"\0\0\0\x08free".to_vec())),
            (Ready::Done, len) => {
                let meta = Meta { len: len as u64, etag: String::new(), modified: 0 };
                content(r, resp, &meta, |at| Ok::<_, Fail>(give(at)))
            }
            _ => {
                resp.body = Body::Flow(give(0));
                Ok(resp)
            }
        }
    }

    /// Субтитры из файлов рядом с фильмом: их находит модуль `subtitles`. Нет его — нет и их. Что не успели,
    /// спросим в следующий раз; ответ — всё, что уже загружено.
    fn load_outside(&self, t: &Task, r: &mut Request) -> Vec<Extra> {
        let until = Instant::now() + OUTSIDE_TIME;
        let mut go = self.go(r, OUTSIDE_TIME);
        let mut stop = || go().is_err();
        let mut o = lock(&t.outside);
        // Срок мог выйти, пока их загружал другой запрос.
        if o.tries == 0 || Instant::now() >= until {
            return o.subs.clone();
        }
        let base = format!("/subs/{}/{}", t.key.0, t.key.1);
        let first = o.left.is_none();
        let mut left = match o.left.take() {
            Some(left) => left,
            None => {
                let a = self.core.ask("GET", &base, b"", &mut stop);
                let Ok(Value::Array(found)) = serde_json::from_slice(&a.body) else {
                    o.tries = if a.code >= 500 { o.tries - 1 } else { 0 };
                    return vec![];
                };
                found.into_iter().take(OUTSIDE_MAX).enumerate().collect()
            }
        };
        let mut used: Vec<String> = t.plan().texts.iter().map(|(t, _)| hls::sub_name(t)).collect();
        used.extend(o.subs.iter().map(|x| x.name.clone()));
        for _ in 0..left.len() {
            // Каждый вопрос занимает место у сервера, даже если ответа уже не ждут.
            if stop() {
                break;
            }
            let Some((i, x)) = left.pop_front() else { break };
            let Some(n) = x["index"].as_u64() else { continue };
            // Первый раз — по секунде: иначе две молчащие дорожки заняли бы всё время остальных.
            let late = Instant::now() + if first { FIRST_TIME } else { TRACK_TIME };
            let mut stop = || stop() || Instant::now() > late;
            let a = self.core.ask("GET", &format!("{base}?track={n}&format=vtt"), b"", &mut stop);
            if a.code != 200 {
                // В конец очереди: дорожка без раздающих не должна отнимать время у остальных.
                if a.code >= 500 || a.code == 429 || a.code == 408 {
                    left.push_back((i, x));
                }
                continue;
            }
            let store = Store::whole(&a.body);
            if store.is_empty() {
                continue;
            }
            let word = |k: &str| x[k].as_str().unwrap_or_default().to_string();
            let name = [word("title"), word("name"), format!("Subtitle {}", i + 1)].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
            // Одинаковые имена в списке плеер показал бы один раз.
            let free = |n: &String| !used.contains(n);
            let name = std::iter::once(name.clone()).chain((2..).map(|n| format!("{name} ({n})"))).find(free).unwrap_or_default();
            used.push(name.clone());
            o.subs.push(Extra { index: OUTSIDE + i, name, language: word("lang"), store: Arc::new(store) });
        }
        o.subs.sort_by_key(|x| x.index);
        o.tries = if left.is_empty() { 0 } else { o.tries - 1 };
        o.left = Some(left);
        o.subs.clone()
    }
}

/// Закончивший ffmpeg процессор не занимает, но его куски лежат в памяти. Оставляем `keep` тех, у кого просили
/// недавно, и ещё `SPARE`, если их смотрят прямо сейчас; здесь — остальные. Попросят у них кусок — ffmpeg
/// запустится снова.
fn spare<T>(mut done: Vec<(Duration, T)>, keep: usize) -> impl Iterator<Item = T> {
    done.sort_by_key(|(idle, _)| *idle);
    let extra = move |(i, (idle, _)): &(usize, (Duration, T))| *i >= keep + SPARE || *i >= keep && *idle > YIELD;
    done.into_iter().enumerate().filter(extra).map(|(_, (_, x))| x)
}

/// Ответ без `torrs_hash`: в нём трекеры с личными ключами, а `heartbeat` открыт без пароля.
fn no_keys(mut torrent: Value) -> Value {
    if let Some(t) = torrent.as_object_mut() {
        t.remove("torrs_hash");
    }
    torrent
}

enum Look<T> {
    Ready(T),
    Soon(Duration),
    Failed(String),
    Nothing,
}

/// Можно ли показать такой файл; причины отказа — словами TorrServer, приложения их показывают.
fn fits(c: &Conf, p: &Probe) -> Result<(), String> {
    let v = p.video().ok_or("gst-discoverer returned no stream info")?;
    if c.hdr && v.is_hdr() && v.video_transfer.is_empty() {
        return Err("HDR tone mapping requires a PQ or HLG base layer".into());
    }
    if p.is_avi() {
        return if c.avi { Ok(()) } else { Err(format!("unsupported container; turn on TranscodeAVI: {}", p.container)) };
    }
    match v.caps_name {
        "video/x-h264" | "video/x-h265" | "video/x-av1" | "video/x-vp9" => Ok(()),
        "video/x-vp8" if c.vp8 => Ok(()),
        _ => Err("unsupported video codec".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let h = "AB".repeat(20);
        let low = h.to_lowercase();
        assert_eq!(id(&h).unwrap().1, low);
        assert_eq!(id(&format!("{h}.tv-1_a")).unwrap().1, format!("{low}.tv-1_a"));
        for bad in ["", ".", "x", "..", &format!("{h}."), &format!("{h}.a.b"), &format!("{h}.a\"b"), &format!("{h}.{}", "a".repeat(65))] {
            assert!(id(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn what_fits() {
        let film = |codec: &str, format: &str| {
            let s = format!(
                r#"{{"streams":[{{"index":0,"codec_name":"{codec}","codec_type":"video"}}],"format":{{"format_name":"{format}"}}}}"#
            );
            Probe::read(s.as_bytes(), 1).unwrap()
        };
        let c = Conf::default();
        assert!(fits(&c, &film("h264", "matroska,webm")).is_ok() && fits(&c, &film("hevc", "mov,mp4,m4a")).is_ok());
        assert!(fits(&c, &film("mpeg4", "avi")).is_err() && fits(&Conf { avi: true, ..Conf::default() }, &film("mpeg4", "avi")).is_ok());
        assert!(
            fits(&c, &film("vp8", "matroska,webm")).is_err()
                && fits(&Conf { vp8: true, ..Conf::default() }, &film("vp8", "matroska")).is_ok()
        );
        assert!(fits(&c, &film("mpeg2video", "mpegts")).is_err());
        let p = Probe::read(probe::tests::FILM.as_bytes(), 1).unwrap();
        assert!(fits(&Conf { hdr: true, ..Conf::default() }, &p).is_ok());
    }

    #[test]
    fn spare_jobs() {
        let done = [(5, "b"), (1, "a"), (90, "d"), (20, "c")].map(|(s, x)| (Duration::from_secs(s), x));
        assert_eq!(spare(done.to_vec(), 1).collect::<Vec<_>>(), ["d"], "остальных смотрят");
        assert_eq!(spare(done.to_vec(), 4).count(), 0);
        let quiet = [30, 60, 25].map(|s| (Duration::from_secs(s), s));
        assert_eq!(spare(quiet.to_vec(), 1).collect::<Vec<_>>(), [30, 60]);
        let watched = (0..9).map(|s| (Duration::from_secs(s), s)).collect();
        assert_eq!(spare(watched, 1).collect::<Vec<_>>(), [3, 4, 5, 6, 7, 8], "память не бесконечна");
    }

    /// Сервер, у которого спрашивают: на `/subs` — 16 дорожек, вторая и третья могут молчать, на `/cache` и
    /// `/torrents` — раздача с ключом.
    #[derive(Default)]
    struct Server {
        asked: AtomicUsize,
        no_cache: AtomicBool,
        mute: AtomicBool,
    }

    impl Core for Server {
        fn list(&self) -> Vec<ts_contract::Torrent> {
            vec![]
        }
        fn shelf(&self) -> Vec<(ts_contract::Torrent, ts_module::Card)> {
            vec![]
        }
        fn open(&self, _: Hash, _: Duration) -> Option<ts_contract::Torrent> {
            None
        }
        fn stored(&self, _: Hash) -> bool {
            false
        }
        fn reader(&self, _: Hash, _: usize) -> ts_contract::Result<Box<dyn ts_contract::Reader>> {
            Err(ts_contract::Error::NoTorrent)
        }
        fn ask(&self, _: &str, target: &str, _: &[u8], stop: &mut dyn FnMut() -> bool) -> ts_module::Answer {
            self.asked.fetch_add(1, SeqCst);
            if target.contains("?track=") {
                if self.mute.load(SeqCst) && ["=2&", "=3&"].iter().any(|n| target.contains(n)) {
                    while !stop() {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    return ts_module::Answer { code: 503, body: vec![] };
                }
                return ts_module::Answer { code: 200, body: b"00:01.000 --> 00:02.000\na\n\n".to_vec() };
            }
            let torrent = json!({ "title": "a", "torrs_hash": "KEY" });
            let v = match target {
                "/cache" if self.no_cache.load(SeqCst) => json!({}),
                "/cache" => json!({ "Capacity": 1, "Torrent": torrent }),
                "/torrents" => torrent,
                _ => (1..=16).map(|i| json!({ "index": i })).collect(),
            };
            ts_module::Answer { code: 200, body: v.to_string().into_bytes() }
        }
    }

    fn watched() -> (All, Arc<Server>, Arc<Task>) {
        let core = Arc::new(Server::default());
        let all = All {
            core: core.clone(),
            on: On::default(),
            dir: PathBuf::new(),
            lines: HashMap::new(),
            conf: Mutex::default(),
            tasks: Mutex::default(),
            probes: Mutex::default(),
            probing: AtomicUsize::new(0),
            tools: Mutex::default(),
            no_gpu: AtomicBool::new(false),
            start: Mutex::default(),
        };
        let key = (Hash([1; 20]), 1);
        let probe = Probe::read(probe::tests::FILM.as_bytes(), 1).unwrap();
        let plan = Plan { key, len: 1, conf: Conf::default(), audio: None, voice: None, probe, line: Line::even(6, 1), texts: vec![] };
        let t = Arc::new(Task {
            id: key.0.to_string(),
            key,
            audio: Mutex::new(0),
            plan: Mutex::new(Arc::new(plan)),
            job: Mutex::default(),
            init: Mutex::default(),
            outside: Mutex::new(Outside { tries: TRIES, ..Outside::default() }),
            used: Mutex::new(Instant::now()),
            closed: AtomicBool::new(false),
        });
        lock(&all.tasks).insert(t.id.clone(), t.clone());
        (all, core, t)
    }

    /// Зритель ушёл: сами дорожки у сервера уже не просим.
    #[test]
    fn outside_stops() {
        let (all, core, t) = watched();
        Request::inside("GET", "/", vec![], &AtomicBool::new(true), |r| all.load_outside(&t, r));
        assert_eq!((core.asked.load(SeqCst), lock(&t.outside).tries), (1, TRIES - 1));
    }

    /// Модуль с нашим именем, который ничего не делает: с ним `All::go` считает нас включёнными.
    struct Idle;
    static IDLE: [Def; 1] = [Def { start: idle, ..DEF }];
    static GIVEN: Mutex<Option<On>> = Mutex::new(None);

    fn idle(c: Context) -> Result<Box<dyn Module>, String> {
        *lock(&GIVEN) = Some(c.on);
        Ok(Box::new(Idle))
    }

    impl Module for Idle {}

    impl ts_module::Home for Idle {
        fn port(&self) -> u16 {
            0
        }
        fn listen(&self) -> &[std::net::IpAddr] {
            &[]
        }
        fn version(&self) -> &'static str {
            ""
        }
        fn admit(&self, _: std::net::IpAddr) -> bool {
            false
        }
        fn check(&self, _: &Request) -> Option<Response> {
            None
        }
    }

    /// Молчащие дорожки не держат плейлист и не мешают остальным, а загруженное второй раз не просим.
    #[test]
    fn outside_skips_mute() {
        let (mut all, core, t) = watched();
        let mods = ts_module::Manager::new(&IDLE);
        let (dir, home) = (PathBuf::new(), Arc::new(Idle));
        let c = Context { dir, core: core.clone(), home, set: HashMap::new(), direct: true, on: On::default() };
        mods.enable(DEF.id, c).unwrap();
        all.on = lock(&GIVEN).take().unwrap();
        let load = || Request::inside("GET", "/", vec![], &AtomicBool::new(false), |r| all.load_outside(&t, r));
        let numbers = |subs: Vec<Extra>| subs.iter().map(|x| x.index - OUTSIDE).collect::<Vec<_>>();
        core.mute.store(true, SeqCst);
        let at = Instant::now();
        assert_eq!(numbers(load()), [0].into_iter().chain(3..16).collect::<Vec<_>>());
        assert!(at.elapsed() < OUTSIDE_TIME + Duration::from_secs(2), "{:?}", at.elapsed());
        // Список и все дорожки: две молчащие заняли по секунде и остались на следующий раз.
        assert_eq!((core.asked.load(SeqCst), lock(&t.outside).tries), (1 + 16, TRIES - 1));
        core.mute.store(false, SeqCst);
        assert_eq!(numbers(load()), (0..16).collect::<Vec<_>>());
        assert_eq!((core.asked.load(SeqCst), lock(&t.outside).tries), (1 + 16 + 2, 0));
        assert_eq!(load().len(), 16);
        assert_eq!(core.asked.load(SeqCst), 1 + 16 + 2);
    }

    /// Ключи трекеров без пароля не отдаём, есть у раздачи кэш или нет.
    #[test]
    fn heartbeat_has_no_keys() {
        let (all, core, t) = watched();
        for no_cache in [false, true] {
            core.no_cache.store(no_cache, SeqCst);
            let resp = Request::inside("GET", "/", vec![], &AtomicBool::new(false), |r| all.heartbeat(&t.id, r));
            let Body::Bytes(b) = resp.body else { panic!("ответа нет") };
            let v: Value = serde_json::from_slice(&b).unwrap();
            assert_eq!(v["Torrent"], json!({ "title": "a" }), "{v}");
        }
    }
}
