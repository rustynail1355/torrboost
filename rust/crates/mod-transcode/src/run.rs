//! Работающий ffmpeg: ключи запуска и чтение того, что он отдаёт.
//!
//! Временных файлов нет: mp4 идёт по каналу, субтитры — по соединениям внутри этого компьютера. Прочитано
//! на кусок вперёд — перестаём читать, и ffmpeg стоит сам. Убит сервер — канал закрыт, и ffmpeg выходит
//! на первой же записи.

use crate::conf::{AUDIO, Conf};
use crate::line::Line;
use crate::mp4::{Init, Piece, Stream};
use crate::probe::{FORMATS, Probe, Track, VOICES};
use crate::subs::Store;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use ts_feed::{Alive, Key, Part, Web};
use ts_http::{Chunk, Source};
use ts_module::Core;

/// Сколько готовить сверх куска, который смотрят. Целиком следующий кусок готов почти всегда, а у фильма
/// с огромным битрейтом — только начало.
const AHEAD: usize = 32 << 20;
/// Отданный кусок держим на случай повторного запроса, если он не больше этого.
const KEEP: usize = 32 << 20;
/// Кусок больше не показываем: десять секунд при 128 Мбит/с. У TorrServer предел 256 МБ.
const SEG_MAX: usize = 160 << 20;
/// На сколько вперёд лучше дочитать, чем запускать ffmpeg заново: запуск — доли секунды, а пропущенное пришлось
/// бы скачать.
const CATCH_UP: u64 = 15_000_000_000;
/// Столько до конца фильма может не дойти и у целого файла.
const SHORT: u64 = 30_000_000_000;
const STACK: usize = 256 << 10;
/// Больше памяти перевод видео не получит, а где её мало — не больше половины. Фильму 4K с HDR на 12 ядрах
/// нужно 2,3 ГБ, а файл в несколько мегабайт с кадрами 15360×8640 без предела берёт 17.
const CONVERT_MEMORY: u64 = 4 << 30;

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Чем кодировать H.264: имя у ffmpeg и ключи. Порядок — как у TorrServer.
pub struct Gpu {
    pub name: &'static str,
    before: &'static [&'static str],
    filter: &'static str,
    args: &'static [&'static str],
}

pub static GPUS: &[Gpu] = &[
    Gpu { name: "h264_mf", before: &[], filter: "format=nv12", args: &["-rate_control", "cbr", "-hw_encoding", "1"] },
    Gpu { name: "h264_nvenc", before: &[], filter: "format=nv12", args: &["-preset", "p3", "-rc", "vbr", "-forced-idr", "1"] },
    Gpu { name: "h264_qsv", before: &[], filter: "format=nv12", args: &["-preset", "veryfast", "-forced_idr", "1"] },
    Gpu { name: "h264_amf", before: &[], filter: "format=nv12", args: &["-quality", "speed", "-forced_idr", "1"] },
    Gpu { name: "h264_vaapi", before: &["-vaapi_device", "/dev/dri/renderD128"], filter: "format=nv12,hwupload", args: &[] },
];

/// Чем переводить HDR в обычную картинку.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    /// zscale и tonemap: библиотека zimg есть в обычных сборках.
    Zimg,
    /// Сам ffmpeg, с восьмой версии.
    Scale,
}

impl Tone {
    fn filter(self) -> &'static str {
        match self {
            Tone::Zimg => {
                "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv"
            }
            Tone::Scale => "scale=out_transfer=bt709:out_primaries=bt709:out_color_matrix=bt709:out_range=tv:intent=perceptual",
        }
    }
}

/// Нужно ли перекодировать видео; правила — как у TorrServer.
pub fn converts(c: &Conf, p: &Probe) -> bool {
    let Some(v) = p.video() else { return false };
    let codec = match v.caps_name {
        "video/x-h264" => c.h264,
        "video/x-h265" => c.h265,
        "video/x-av1" => c.av1,
        "video/x-vp9" => c.vp9,
        "video/x-vp8" => c.vp8,
        _ => false,
    };
    codec || c.hdr && v.is_hdr() || c.avi && p.is_avi()
}

pub fn channels(c: &Conf, t: &Track) -> i64 {
    let n = if c.aac_channels > 0 { c.aac_channels } else { t.channels.into() };
    if n > 0 { n.clamp(1, 8) } else { 2 }
}

fn rate(c: &Conf, t: &Track) -> i64 {
    const ALL: [i64; 13] = [7350, 8000, 11025, 12000, 16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000];
    let want = if c.aac_rate > 0 { c.aac_rate } else { t.rate.into() };
    let want = if want > 0 { want } else { 48000 };
    ALL.into_iter().min_by_key(|r| (r - want).abs()).unwrap_or(48000)
}

/// Идёт ли звук как есть.
pub fn keeps(c: &Conf, t: &Track) -> bool {
    t.is_browser_aac() || c.keep_audio.contains(&t.name.as_str()) && AUDIO.iter().any(|(n, _)| *n == t.name)
}

/// Озвучка отдельным файлом той же раздачи.
#[derive(Clone)]
pub struct Voice {
    pub key: Key,
    pub len: u64,
    pub probe: Probe,
}

impl Voice {
    pub fn track(&self) -> Option<&Track> {
        self.probe.audio(0)
    }

    /// Поток без оглавления: до нужного места ffmpeg читал бы его с начала, а за час фильма это сотни мегабайт. Поэтому
    /// место считаем сами и даём файл с него; здесь — формат, который тогда надо назвать.
    fn raw(&self) -> Option<&'static str> {
        ["ac3", "eac3", "dts", "truehd"].into_iter().find(|f| self.probe.container == *f)
    }

    /// Можно ли начать не с начала. Звук без потерь (TrueHD, DTS-HD MA) отдельным потоком — нельзя: куски в нём разные, и
    /// где нужная минута, не узнать.
    pub fn seeks(&self) -> bool {
        let lossless = |t: &Track| t.name == "truehd" || t.profile.contains("HD MA");
        self.raw().is_none() || self.probe.pace.is_some() && !self.track().is_some_and(lossless)
    }

    /// Сколько байт пропустить, чтобы начать с этого времени, и время первого оставшегося куска. Озвучка короче фильма —
    /// оставляем два последних куска: с пустым файлом ffmpeg не показал бы и видео.
    fn skip(&self, time: u64) -> (u64, u64) {
        match self.probe.pace.filter(|_| self.raw().is_some()) {
            Some((bytes, each)) => ((time / each).min((self.len / bytes).saturating_sub(2)) * bytes, time / each * each),
            None => (0, 0),
        }
    }

    /// Ключи перед адресом файла.
    fn input(&self, from: u64) -> Vec<String> {
        let mut a: Vec<String> = vec![];
        let (skip, time) = self.skip(from);
        match self.raw().filter(|_| skip > 0) {
            Some(format) => a.extend(["-f".into(), format.into(), "-itsoffset".into(), secs(time)]),
            // Без `fastseek`: с ним ffmpeg быстрее, но в mp3 с переменной скоростью промахивается на секунды.
            None if from > 0 => {
                if self.probe.is_matroska() {
                    a.extend(["-seek_timestamp", "1"].map(String::from));
                }
                a.extend(["-ss".into(), secs(from)]);
            }
            None => {}
        }
        a
    }
}

/// Что и как показывать; одно на всё время просмотра.
pub struct Plan {
    pub key: Key,
    pub len: u64,
    pub conf: Conf,
    pub probe: Probe,
    pub line: Line,
    pub audio: Option<Track>,
    /// Файл, из которого `audio`; `None` — из самого фильма.
    pub voice: Option<Voice>,
    /// Дорожки субтитров, которые можно показать, и место для их реплик.
    pub texts: Vec<(Track, Arc<Store>)>,
}

impl Plan {
    /// Идёт ли звук как есть. Озвучку из другого файла переводим всегда: так она ложится на видео по времени.
    fn keeps(&self, t: &Track) -> bool {
        self.voice.is_none() && keeps(&self.conf, t)
    }
}

/// Выбранное для этого запуска.
#[derive(Clone, Copy, Default)]
pub struct How {
    pub gpu: Option<&'static Gpu>,
    pub tone: Option<Tone>,
}

fn secs(ns: u64) -> String {
    format!("{}.{:06}", ns / 1_000_000_000, ns / 1000 % 1_000_000)
}

/// Ключи кодировщика и фильтры перед ним.
fn encoder(gpu: Option<&Gpu>, fast: bool, kbps: i64, every: i64, before: &str) -> Vec<String> {
    let tail = gpu.map_or("format=yuv420p", |g| g.filter);
    let mut a = vec!["-vf".to_string(), format!("{before}{tail}")];
    a.extend(["-c:v".into(), gpu.map_or("libx264", |g| g.name).into()]);
    match gpu {
        Some(g) => a.extend(g.args.iter().map(|s| s.to_string())),
        None => a.extend(["-preset", if fast { "ultrafast" } else { "veryfast" }].map(String::from)),
    }
    a.extend([
        "-b:v".into(),
        format!("{kbps}k"),
        "-maxrate".into(),
        format!("{}k", kbps * 3 / 2),
        "-bufsize".into(),
        format!("{}k", kbps * 2),
    ]);
    a.extend(["-g".into(), every.to_string(), "-bf".into(), "0".into()]);
    a
}

/// Проверка, работает ли видеокарта: два кадра в никуда.
pub fn trial(g: &Gpu, size: &str) -> Vec<String> {
    let mut a: Vec<String> = ["-v", "error", "-nostdin"].iter().chain(g.before).map(|s| s.to_string()).collect();
    a.extend(["-f".into(), "lavfi".into(), "-i".into(), format!("color=s={size}:r=30:d=1"), "-frames:v".into(), "2".into()]);
    a.extend(encoder(Some(g), false, 14_000, 270, ""));
    a.extend(["-f", "null", "-"].map(String::from));
    a
}

/// Все ключи запуска. От запроса сюда доходят только числа, остальное — наши слова: имена, языки и заголовки
/// из файла и из запроса в ключи не попадают.
fn args(p: &Plan, how: How, start: usize, urls: [&str; 2], texts: Option<SocketAddr>) -> Vec<String> {
    let mut a: Vec<String> = vec![];
    let mut put = |l: &[&str]| a.extend(l.iter().map(|s| s.to_string()));
    let (video, convert) = (p.probe.video(), converts(&p.conf, &p.probe));
    put(&["-hide_banner", "-nostdin", "-v", "error", "-copyts"]);
    if !p.probe.is_matroska() {
        put(&["-start_at_zero"]); // в ts время идёт не с нуля
    }
    if let Some(g) = how.gpu.filter(|_| convert) {
        put(g.before);
        put(&["-hwaccel", "auto"]);
    }
    let seek = p.line.seek(start);
    if seek > 0 {
        if p.probe.is_matroska() {
            put(&["-seek_timestamp", "1"]);
        }
        if !convert {
            put(&["-noaccurate_seek"]);
        }
        put(&["-ss", &secs(seek)]);
    }
    let again = ["-reconnect", "1", "-reconnect_on_network_error", "1", "-reconnect_delay_max", "5", "-i"];
    put(&["-protocol_whitelist", "http,tcp", "-format_whitelist", FORMATS]);
    put(&again);
    put(&urls[..1]);
    if let Some(v) = &p.voice {
        put(&v.input(p.line.start(start)).iter().map(String::as_str).collect::<Vec<_>>());
        put(&["-protocol_whitelist", "http,tcp", "-format_whitelist", VOICES]);
        put(&again);
        put(&urls[1..]);
    }
    if let Some(v) = video {
        put(&["-map", &format!("0:{}", v.stream)]);
        if convert {
            let c = &p.conf;
            let every = match (v.frame_rate_num as i64, v.frame_rate_den as i64) {
                (n @ 1.., d @ 1..) => (n * c.segment_seconds + d / 2) / d,
                _ => 25 * c.segment_seconds,
            };
            let mut before = String::new();
            if let Some(t) = how.tone.filter(|_| v.is_hdr() && c.hdr) {
                before += t.filter();
                before += ",";
            }
            if v.width % 2 + v.height % 2 > 0 {
                before += "crop=trunc(iw/2)*2:trunc(ih/2)*2,";
            }
            let e = encoder(how.gpu, c.fast, c.video_bitrate, every.max(1), &before);
            put(&e.iter().map(String::as_str).collect::<Vec<_>>());
            // Ключевой кадр — в начале каждого куска, где бы ни начали.
            let from = secs(p.line.start(start));
            put(&["-force_key_frames", &format!("expr:gte(t,{from}+n_forced*{}-0.002)", c.segment_seconds)]);
        } else {
            put(&["-c:v", "copy"]);
            if v.name == "hevc" {
                put(&["-tag:v", "hvc1"]); // иначе Safari не играет
            }
        }
    }
    if let Some(t) = &p.audio {
        put(&["-map", &format!("{}:{}", usize::from(p.voice.is_some()), t.stream)]);
        if p.keeps(t) {
            put(&["-c:a", "copy"]);
        } else {
            let n = channels(&p.conf, t);
            let kbps = p.conf.aac_bitrate * if n > 2 { 2 } else { 1 };
            put(&["-c:a", "aac", "-b:a", &format!("{kbps}k"), "-ac", &n.to_string(), "-ar", &rate(&p.conf, t).to_string()]);
            // Обычный способ в разы медленнее, а лучше только на малых скоростях (документация ffmpeg, aac_coder).
            if kbps / n >= 64 {
                put(&["-aac_coder", "fast"]);
            }
        }
    }
    put(&["-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1", "-max_muxing_queue_size", "4096", "-strict", "-2"]);
    let flags = "+frag_keyframe+empty_moov+default_base_moof+frag_discont+negative_cts_offsets+skip_trailer";
    // Заголовок для такого звука ffmpeg составляет по первым его данным.
    let late = p.audio.as_ref().is_some_and(|t| p.keeps(t) && (t.name != "aac" || p.probe.container_caps_name == "video/mpegts"));
    put(&["-movflags", &format!("{flags}{}", if late { "+delay_moov" } else { "" })]);
    put(&["-frag_duration", "500000", "-flush_packets", "1", "-f", "mp4", "pipe:1"]);
    if let Some(to) = texts {
        for (t, _) in &p.texts {
            put(&["-map", &format!("0:{}", t.stream), "-c:s", "webvtt", "-map_metadata", "-1", "-flush_packets", "1"]);
            put(&["-f", "webvtt", &format!("tcp://{to}")]);
        }
    }
    a
}

/// Кусок фильма: растёт, пока его готовят, и отдаётся по мере роста.
pub struct Seg {
    pub index: usize,
    b: Mutex<Body>,
    more: Condvar,
}

#[derive(Default)]
struct Body {
    parts: Vec<Arc<[u8]>>,
    len: usize,
    state: Ready,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub enum Ready {
    #[default]
    Growing,
    Done,
    Torn,
}

impl Seg {
    fn new(index: usize) -> Arc<Seg> {
        Arc::new(Seg { index, b: Mutex::default(), more: Condvar::new() })
    }

    fn push(&self, part: Vec<u8>) {
        let mut b = lock(&self.b);
        b.len += part.len();
        b.parts.push(part.into());
        self.more.notify_all();
    }

    fn end(&self, how: Ready) {
        let mut b = lock(&self.b);
        if b.state == Ready::Growing {
            b.state = how;
        }
        self.more.notify_all();
    }

    pub fn state(&self) -> (Ready, usize) {
        let b = lock(&self.b);
        (b.state, b.len)
    }
}

/// Ответ с куском: с места `skip`.
pub struct Give {
    pub seg: Arc<Seg>,
    pub skip: usize,
    pub part: usize,
    /// Чей это ffmpeg: пока кусок отдают, он нужен.
    pub shared: Option<Arc<Shared>>,
}

impl Source for Give {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        self.shared.iter().for_each(|s| s.touch());
        let mut b = lock(&self.seg.b);
        loop {
            if let Some(p) = b.parts.get(self.part) {
                if self.skip >= p.len() {
                    (self.part, self.skip) = (self.part + 1, self.skip - p.len());
                    continue;
                }
                let (at, len) = (self.skip, (p.len() - self.skip).min(max as usize));
                self.skip += len;
                return Ok(Chunk::Memory { data: p.clone(), at, len });
            }
            match b.state {
                Ready::Done => return Ok(Chunk::End),
                Ready::Torn => return Err(io::ErrorKind::ConnectionAborted.into()),
                Ready::Growing => {}
            }
            let (g, late) = self.seg.more.wait_timeout(b, Duration::from_millis(500)).unwrap_or_else(PoisonError::into_inner);
            if late.timed_out() {
                return Ok(Chunk::Wait);
            }
            b = g;
        }
    }
}

struct State {
    init: Option<Arc<Init>>,
    segs: VecDeque<Arc<Seg>>,
    /// Номер куска, который начнётся следующим.
    next: usize,
    /// Кусок, который смотрят.
    want: usize,
    /// До какого времени прочитано.
    at: u64,
    end: bool,
    error: Option<String>,
    stop: bool,
    used: Instant,
    /// Когда ffmpeg в последний раз что-то отдал.
    moved: Instant,
    /// Каких кусков ждут и когда их просили: плеер берёт по нескольку сразу.
    asked: Vec<(usize, Instant)>,
    /// Соединения, по которым идут субтитры.
    conns: Vec<TcpStream>,
}

/// Общее у читающего потока и запросов.
pub struct Shared {
    s: Mutex<State>,
    c: Condvar,
}

/// Что известно о куске, который просят.
pub enum Found {
    Ready(Arc<Seg>),
    /// Скоро будет; сколько времени от ffmpeg ничего нет.
    Soon(Duration),
    /// Дешевле запустить заново.
    Far,
    Failed(String),
}

impl Shared {
    fn new(start: usize, time: u64) -> Shared {
        let now = Instant::now();
        let s = State {
            init: None,
            segs: VecDeque::new(),
            next: start,
            want: start,
            at: time,
            end: false,
            error: None,
            stop: false,
            used: now,
            moved: now,
            asked: vec![],
            conns: vec![],
        };
        Shared { s: Mutex::new(s), c: Condvar::new() }
    }

    pub fn touch(&self) {
        lock(&self.s).used = Instant::now();
    }

    pub fn idle(&self) -> Duration {
        lock(&self.s).used.elapsed()
    }

    pub fn error(&self) -> Option<String> {
        lock(&self.s).error.clone()
    }

    pub fn wait(&self, time: Duration) {
        let s = lock(&self.s);
        if s.error.is_none() && !s.stop {
            drop(self.c.wait_timeout(s, time));
        }
    }

    /// Готовый заголовок или сколько ffmpeg молчит.
    pub fn init(&self) -> Result<Arc<Init>, Duration> {
        let s = lock(&self.s);
        s.init.clone().ok_or(s.moved.elapsed())
    }

    pub fn find(&self, i: usize, line: &Line) -> Found {
        let mut s = lock(&self.s);
        s.used = Instant::now();
        s.asked.retain(|(n, at)| *n != i && at.elapsed() < Duration::from_secs(2));
        if let Some(seg) = s.segs.iter().find(|x| x.index == i).cloned() {
            if s.want != i {
                s.want = i;
                s.trim();
                self.c.notify_all();
            }
            let (state, len) = seg.state();
            match state {
                Ready::Torn => {}
                Ready::Growing if len == 0 => return s.soon(i),
                _ => return Found::Ready(seg),
            }
        }
        if let Some(e) = &s.error {
            return Found::Failed(e.clone());
        }
        if i < s.next || s.stop {
            return Found::Far;
        }
        if s.end {
            let seg = Seg::new(i); // видео кончилось раньше, чем обещало оглавление
            seg.end(Ready::Done);
            return Found::Ready(seg);
        }
        if line.start(i).saturating_sub(s.at) > CATCH_UP {
            return Found::Far;
        }
        s.want = i;
        let soon = s.soon(i);
        s.trim();
        self.c.notify_all();
        soon
    }

    /// Ждёт, пока можно готовить кусок `i`. `false` — пора заканчивать.
    fn may_make(&self, i: usize) -> bool {
        let far = |s: &mut State| {
            // Кусок, который сейчас отдают, надо доделать, даже если попросили более ранний.
            let given = s.segs.iter().filter(|x| Arc::strong_count(x) > 1).map(|x| x.index).max().unwrap_or(0);
            let want = s.want.max(given);
            let ahead: usize = s.segs.iter().filter(|x| x.index > want).map(|x| x.state().1).sum();
            !s.stop && (i > want + 1 || i == want + 1 && ahead >= AHEAD)
        };
        let mut s = self.c.wait_while(lock(&self.s), far).unwrap_or_else(PoisonError::into_inner);
        s.moved = Instant::now();
        !s.stop
    }

    fn put(&self, i: usize, time: Option<u64>, part: Vec<u8>) -> Result<(), String> {
        let mut s = lock(&self.s);
        while s.next <= i {
            if let Some(last) = s.segs.back() {
                last.end(Ready::Done);
            }
            let seg = Seg::new(s.next);
            s.segs.push_back(seg);
            s.next += 1;
            s.trim();
        }
        s.at = time.unwrap_or(s.at).max(s.at);
        s.moved = Instant::now();
        let skip = i + 1 < s.want && !s.is_asked(i) && s.segs.back().is_none_or(|x| Arc::strong_count(x) == 1);
        if let Some(seg) = s.segs.back() {
            match skip {
                true => seg.end(Ready::Torn), // просят уже дальше: дочитываем, не храня
                false if seg.state().1 + part.len() > SEG_MAX => return Err("segment is too large".into()),
                false => seg.push(part),
            }
        }
        drop(s);
        self.c.notify_all();
        Ok(())
    }

    fn finish(&self, r: Result<(), String>) {
        let mut s = lock(&self.s);
        if let Some(last) = s.segs.back() {
            last.end(if r.is_ok() { Ready::Done } else { Ready::Torn });
        }
        match r {
            Ok(()) => s.end = true,
            Err(e) => s.error = Some(e),
        }
        drop(s);
        self.c.notify_all();
    }

    fn stop(&self) {
        let mut s = lock(&self.s);
        s.stop = true;
        for c in s.conns.drain(..) {
            ts_sys::cut(&c);
        }
        drop(s);
        self.c.notify_all();
    }

    /// Работает ли ещё ffmpeg.
    pub fn works(&self) -> bool {
        let s = lock(&self.s);
        !s.stop && !s.end && s.error.is_none()
    }
}

impl State {
    fn soon(&mut self, i: usize) -> Found {
        self.asked.push((i, Instant::now()));
        Found::Soon(self.moved.elapsed())
    }

    fn is_asked(&self, i: usize) -> bool {
        self.asked.iter().any(|(n, at)| *n == i && at.elapsed() < Duration::from_secs(2))
    }

    /// Отпускает то, что уже посмотрели. Кто ещё отдаёт кусок, держит его сам.
    fn trim(&mut self) {
        while let Some(x) = self.segs.front() {
            let old = !self.is_asked(x.index) && (x.index + 1 < self.want || x.index < self.want && x.state().1 > KEEP);
            if !old || self.segs.len() == 1 && x.index + 1 >= self.next && x.state().0 == Ready::Growing {
                return;
            }
            self.segs.pop_front();
        }
    }
}

/// Запущенный ffmpeg со всем, что ему нужно. Уничтожен — остановлен.
pub struct Job {
    pub shared: Arc<Shared>,
    child: Arc<Mutex<Option<Alive>>>,
    threads: Vec<JoinHandle<()>>,
    _web: Web,
}

impl Job {
    /// Останавливает ffmpeg и потоки. Закрыть порт дольше: там может ещё ждать данных читатель раздачи.
    pub fn halt(&mut self) {
        self.shared.stop();
        drop(lock(&self.child).take()); // вывод закрылся, потоки заканчивают
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        self.shared.finish(Err("stopped".into()));
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.halt();
    }
}

fn thread(name: &str, f: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new().name(name.into()).stack_size(STACK).spawn(f).map_err(|e| e.to_string())
}

impl Job {
    pub fn start(ffmpeg: &Path, core: Arc<dyn Core>, p: &Arc<Plan>, how: How, start: usize) -> Result<Job, String> {
        let mut files = vec![Part { key: p.key, len: p.len, skip: 0 }];
        files.extend(p.voice.iter().map(|v| Part { key: v.key, len: v.len, skip: v.skip(p.line.start(start)).0 }));
        let web = Web::with(core, files).map_err(|e| format!("no local port: {e}"))?;
        let texts = match p.texts.is_empty() {
            true => None,
            false => Some(ts_sys::listen((web.ip(), 0).into()).map_err(|e| format!("no local port: {e}"))?),
        };
        let to = texts.as_ref().and_then(|l| l.local_addr().ok());
        let mut c = ts_sys::command(ffmpeg);
        c.args(args(p, how, start, [&web.url(), &web.url_of(1)], to));
        web.fence(&mut c);
        match (converts(&p.conf, &p.probe), how.gpu) {
            (false, _) => ts_feed::limit(&mut c),
            (true, None) => ts_sys::limit_memory(&mut c, ts_sys::memory().map_or(CONVERT_MEMORY, |all| CONVERT_MEMORY.min(all / 2))),
            // Драйвер видеокарты занимает адреса с большим запасом, под пределом он может не запуститься.
            (true, Some(_)) => {}
        }
        c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = Alive(c.spawn().map_err(|e| format!("ffmpeg: {e}"))?);
        ts_sys::calm(&child.0);
        let (out, err) = child.0.stdout.take().zip(child.0.stderr.take()).ok_or("ffmpeg: no output")?;
        let shared = Arc::new(Shared::new(start, p.line.start(start)));
        // С этого места любая ошибка уничтожает `job`, а с ним и процесс.
        let mut job = Job { shared: shared.clone(), child: Arc::new(Mutex::new(Some(child))), threads: vec![], _web: web };
        for (_, s) in &p.texts {
            s.begin(p.line.start(start));
        }
        let said = Arc::new(Mutex::new(Vec::new()));
        let hear = said.clone();
        let listen = thread("ffmpeg-log", move || listen(err, &hear))?;
        if let Some(l) = texts {
            let (p, shared) = (p.clone(), shared.clone());
            job.threads.push(thread("ffmpeg-subs", move || take_texts(&l, &p, &shared))?);
        }
        let (p, child) = (p.clone(), job.child.clone());
        job.threads.push(thread("ffmpeg-out", move || {
            let r = pump(Stream::new(io::BufReader::with_capacity(64 << 10, out)), &shared, &p, start);
            // Сообщение об ошибке может ещё идти.
            let until = Instant::now() + Duration::from_millis(300);
            while !listen.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            let r = r.and_then(|left| judge(left, code(&child), &String::from_utf8_lossy(&lock(&said))));
            if r.is_ok() {
                p.texts.iter().for_each(|(_, s)| s.reach(u64::MAX));
            }
            shared.finish(r.map_err(|e| {
                let said = lock(&said);
                let said = String::from_utf8_lossy(&said);
                // Видеокарту называем первой: по её имени видно, что дело в ней.
                let card = how.gpu.and_then(|g| said.lines().find(|l| l.contains(g.name)));
                let line = card.or_else(|| said.lines().rev().find(|l| !l.trim().is_empty()));
                line.map_or(e.clone(), |l| format!("{e}: {}", l.chars().filter(|c| !c.is_control()).take(300).collect::<String>()))
            }));
        })?);
        Ok(job)
    }
}

/// Последние слова ffmpeg: по ним видно, что ему не понравилось.
fn listen(mut from: impl Read, to: &Mutex<Vec<u8>>) {
    let mut b = [0; 1024];
    while let Ok(n @ 1..) = from.read(&mut b) {
        let mut to = lock(to);
        to.extend_from_slice(&b[..n]);
        let extra = to.len().saturating_sub(4096);
        to.drain(..extra);
    }
}

/// С чем закончил ffmpeg, закрывший вывод. `None` — не закончил или его остановили.
fn code(child: &Mutex<Option<Alive>>) -> Option<ExitStatus> {
    let until = Instant::now() + Duration::from_secs(3);
    loop {
        match lock(child).as_mut()?.0.try_wait() {
            Ok(None) if Instant::now() < until => {}
            r => return r.ok()?,
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Конец это фильма или обрыв. Видео бывает короче файла, поэтому `left` — сколько наносекунд не хватает —
/// само по себе не ошибка; но оборванную раздачу ffmpeg тоже считает концом и только пишет об этом.
fn judge(left: u64, code: Option<ExitStatus>, said: &str) -> Result<(), String> {
    let cut = ["prematurely", "Input/output error", "Connection"].iter().any(|w| said.contains(w));
    match code {
        Some(c) if c.success() && !(left > SHORT && cut) => Ok(()),
        _ => Err("ffmpeg stopped before the end".into()),
    }
}

/// Раскладывает вывод по кускам. Возвращает, сколько не дошло до конца фильма.
fn pump(mut from: Stream<impl Read>, to: &Shared, p: &Plan, start: usize) -> Result<u64, String> {
    // Видео, которое не перекодируем и для которого нет оглавления, начинается с ключевого кадра раньше места.
    let loose = !p.line.has_cues() && !converts(&p.conf, &p.probe);
    let (mut now, mut last) = (start, p.line.start(start));
    while let Some(piece) = from.next().map_err(|e| format!("ffmpeg: {e}"))? {
        match piece {
            Piece::Init(i) => {
                lock(&to.s).init = Some(Arc::new(i));
                to.c.notify_all();
            }
            Piece::Part { time, bytes } => {
                if let Some(t) = time {
                    let i = p.line.at(t);
                    if i < start && !loose {
                        continue; // хвост предыдущего куска: перемотка попала раньше
                    }
                    (now, last) = (i.max(now), t.max(last));
                }
                if !to.may_make(now) {
                    return Err("stopped".into());
                }
                to.put(now, time, bytes)?;
                p.texts.iter().for_each(|(_, s)| s.reach(last));
            }
        }
    }
    Ok(p.line.duration().saturating_sub(last))
}

/// ffmpeg открывает выводы по очереди, поэтому порядок соединений — порядок дорожек. Соединения закрывает
/// конец ffmpeg.
fn take_texts(l: &TcpListener, p: &Plan, shared: &Shared) {
    let _ = l.set_nonblocking(true);
    std::thread::scope(|all| {
        let mut left = p.texts.iter();
        while left.len() > 0 && shared.works() {
            let Ok((c, _)) = l.accept() else {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            };
            let Some((_, store)) = left.next() else { return };
            let _ = c.set_nonblocking(false);
            {
                let mut s = lock(&shared.s);
                if s.stop {
                    return;
                }
                s.conns.extend(c.try_clone());
            }
            let name = std::thread::Builder::new().name("ffmpeg-sub".into()).stack_size(STACK);
            let _ = name.spawn_scoped(all, move || store.read(c));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mp4::tests as mp4;
    use std::net::Ipv4Addr;
    use ts_contract::Hash;

    fn plan(conf: Conf, probe: &str, line: Line) -> Plan {
        let probe = Probe::read(probe.as_bytes(), 1).unwrap();
        let texts = probe.tracks.iter().filter(|t| t.is_text()).map(|t| (t.clone(), Arc::default())).collect();
        Plan { key: (Hash([1; 20]), 1), len: 1, conf, audio: probe.audio(0).cloned(), voice: None, probe, line, texts }
    }

    const S: u64 = 1_000_000_000;
    const FILM: &str = crate::probe::tests::FILM;

    #[test]
    fn keys() {
        let to = SocketAddr::from((Ipv4Addr::new(127, 9, 9, 9), 7));
        let all = |p: &Plan, how, i| args(p, how, i, ["http://127.9.9.9:5/x", "http://127.9.9.9:5/x/1"], Some(to)).join(" ");
        let cues = || Line::by_cues((0..500).map(|i| i * 10 * S).collect(), 5000 * S).unwrap();
        let p = plan(Conf::default(), FILM, cues());
        let a = all(&p, How::default(), 2);
        assert!(
            a.contains(
                "-seek_timestamp 1 -noaccurate_seek -ss 20.140000 -protocol_whitelist http,tcp -format_whitelist matroska,avi,mov,mpegts"
            ),
            "{a}"
        );
        assert!(a.contains("-i http://127.9.9.9:5/x -map 0:1 -c:v copy -tag:v hvc1 -map 0:2 -c:a aac -b:a 512k -ac 6 -ar 48000"), "{a}");
        assert!(
            a.ends_with("-map 0:6 -c:s webvtt -map_metadata -1 -flush_packets 1 -f webvtt tcp://127.9.9.9:7") && !a.contains("0:5"),
            "{a}"
        );
        // имена из файла в ключи не идут
        assert!(!a.contains("Дубляж") && !a.contains('"') && !a.contains(";"), "{a}");
        assert!(!all(&p, How::default(), 0).contains("-ss"));

        let conf = Conf { h265: true, hdr: true, fast: true, video_bitrate: 900, aac_channels: 2, ..Conf::default() };
        let p = plan(conf, FILM, Line::even(6, 5400 * S));
        assert!(converts(&p.conf, &p.probe));
        let a = all(&p, How { gpu: None, tone: Some(Tone::Zimg) }, 3);
        assert!(
            a.contains("-ss 18.000000")
                && !a.contains("noaccurate")
                && a.contains("-vf zscale=t=linear")
                && a.contains("format=yuv420p -c:v libx264 -preset ultrafast"),
            "{a}"
        );
        assert!(
            a.contains("-g 144 -bf 0 -force_key_frames expr:gte(t,18.000000+n_forced*6-0.002)") && a.contains("-b:a 256k -ac 2"),
            "{a}"
        );
        let a = all(&p, How { gpu: Some(&GPUS[4]), tone: None }, 0);
        assert!(a.contains("-vaapi_device /dev/dri/renderD128 -hwaccel auto") && a.contains("format=nv12,hwupload -c:v h264_vaapi"), "{a}");
        let keep = Conf { keep_audio: vec!["dts", "ac3"], ..Conf::default() };
        assert!(!keeps(&keep, &p.audio.clone().unwrap()), "DTS в браузере не играет");
    }

    /// Озвучка из соседнего файла: второй файл с того же места, звук — из него.
    #[test]
    fn voice_from_file() {
        let to = SocketAddr::from((Ipv4Addr::new(127, 9, 9, 9), 7));
        let voice = |format: &str, codec: &str, profile: &str| {
            let s = format!(
                r#"{{"streams":[{{"index":0,"codec_name":"{codec}","profile":"{profile}","codec_type":"audio","channels":2,"sample_rate":"48000"}}],"format":{{"format_name":"{format}","duration":"5000"}},"packets":[{}]}}"#,
                [r#"{"size":"2012","duration_time":"0.010667"}"#; 8].join(",")
            );
            Voice { key: (Hash([1; 20]), 2), len: 1_000_000_000, probe: Probe::read(s.as_bytes(), 1).unwrap() }
        };
        let all = |v: Voice, i| {
            let p = plan(Conf::default(), FILM, Line::by_cues((0..500).map(|i| i * 10 * S).collect(), 5000 * S).unwrap());
            let p = Plan { audio: v.track().cloned(), voice: Some(v), ..p };
            args(&p, How::default(), i, ["http://a/x", "http://a/x/1"], Some(to)).join(" ")
        };
        let a = all(voice("matroska,webm", "aac", "LC"), 2);
        assert!(a.contains("-i http://a/x -seek_timestamp 1 -ss 20.000000 -protocol_whitelist http,tcp"), "{a}");
        assert!(a.contains("-i http://a/x/1 -map 0:1 -c:v copy -tag:v hvc1 -map 1:0 -c:a aac -b:a 256k -ac 2"), "AAC тоже переводим: {a}");
        assert!(!a.contains("-map 0:2") && a.contains("-map 0:6 -c:s webvtt"), "{a}");
        assert!(!all(voice("matroska,webm", "aac", "LC"), 0).contains("-ss"));
        // Без оглавления и с постоянной скоростью — не ищем, а начинаем с нужного байта.
        let v = voice("ac3", "ac3", "");
        assert_eq!((v.skip(16 * S), v.skip(0)), ((1500 * 2012, 15_999_999_000), (0, 0)));
        assert_eq!(v.skip(48 * 3600 * S).0, (1_000_000_000 / 2012 - 2) * 2012, "озвучка короче фильма");
        let a = all(v, 2);
        assert!(a.contains(" -f ac3 -itsoffset 19.999998 -protocol_whitelist"), "{a}");
        // Час DTS: по скорости из заголовка вышло бы на минуту дальше.
        assert_eq!(voice("dts", "dts", "DTS").skip(3600 * S).0, 3600 * 48000 / 512 * 2012);
        let seeks = |f, c, p| voice(f, c, p).seeks();
        assert!(seeks("dts", "dts", "DTS") && seeks("flac", "flac", "") && seeks("matroska,webm", "truehd", ""));
        assert!(!seeks("dts", "dts", "DTS-HD MA") && !seeks("truehd", "truehd", ""));
        let mut v = voice("eac3", "eac3", "");
        v.probe.pace = None;
        assert!(!v.seeks(), "куски разные");
        assert_eq!(voice("flac", "flac", "").skip(20 * S).0, 0);
    }

    fn film() -> Plan {
        let one = r#"{"streams":[{"index":0,"codec_name":"h264","codec_type":"video"}],"format":{"format_name":"matroska"}}"#;
        plan(Conf::default(), one, Line::by_cues(vec![0, 2 * S, 4 * S, 6 * S], 8 * S).unwrap())
    }

    fn whole(seg: Arc<Seg>, shared: &Arc<Shared>) -> Vec<u8> {
        let mut g = Give { seg, skip: 0, part: 0, shared: Some(shared.clone()) };
        let mut out = vec![];
        loop {
            match g.next(1000).unwrap() {
                Chunk::Memory { data, at, len } => out.extend_from_slice(&data[at..at + len]),
                Chunk::End => return out,
                _ => {}
            }
        }
    }

    #[test]
    fn cut_and_kept() {
        let p = film();
        let part = |i: u64| mp4::part(i * 500, &[i as u8]);
        let all: Vec<u8> = [mp4::init(), (2..16).flat_map(part).collect()].concat();
        let shared = Arc::new(Shared::new(1, 2 * S));
        std::thread::scope(|x| {
            let s = shared.clone();
            let t = x.spawn(move || {
                let r = pump(Stream::new(&all[..]), &s, &film(), 1);
                s.finish(r.clone().map(|_| ()));
                r
            });
            let get = |i: usize| loop {
                match shared.find(i, &p.line) {
                    Found::Ready(s) => return whole(s, &shared),
                    Found::Soon(_) => shared.wait(Duration::from_millis(20)),
                    Found::Far => return b"far".to_vec(),
                    Found::Failed(e) => panic!("{e}"),
                }
            };
            // первые полсекунды раньше места перемотки отброшены
            assert_eq!(get(1), (4..8).flat_map(part).collect::<Vec<_>>());
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(lock(&shared.s).next, 3, "дальше следующего куска не готовим");
            assert_eq!(get(2), (8..12).flat_map(part).collect::<Vec<_>>());
            assert_eq!(get(2).len(), 4 * part(0).len(), "повторный запрос");
            assert_eq!(get(1).len(), 4 * part(0).len(), "и предыдущего");
            assert_eq!(get(0), b"far");
            assert_eq!(get(3), (12..16).flat_map(part).collect::<Vec<_>>());
            assert_eq!(get(1), b"far", "посмотренное забыто");
            t.join().unwrap().unwrap();
        });
        assert_eq!(shared.init().unwrap().codecs, "avc1.64001E");
    }

    #[test]
    fn broken_is_not_the_end() {
        let long = Plan { line: Line::by_cues(vec![0, 2 * S], 50 * S).unwrap(), ..film() };
        let all = [mp4::init(), mp4::part(0, b"a")].concat();
        let shared = Arc::new(Shared::new(0, 0));
        let left = pump(Stream::new(&all[..]), &shared, &long, 0).unwrap();
        assert!(judge(left, None, "").is_err() && judge(0, None, "").is_err());
        shared.finish(judge(left, None, ""));
        assert!(matches!(shared.find(0, &long.line), Found::Failed(_)), "обрезанный кусок за целый не выдаём");
        // остановленный читатель не ждёт
        let shared = Shared::new(0, 0);
        shared.stop();
        assert!(!shared.may_make(5));
    }
}
