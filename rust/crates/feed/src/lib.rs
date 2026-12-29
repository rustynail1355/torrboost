//! Чужая программа (ffprobe, ffmpeg) и файл раздачи для неё.
//!
//! Файл приходит от чужих людей, а эти программы умеют открывать адреса, которые в нём записаны (списки
//! HLS и DASH). Поэтому читают они не с порта сервера, а с временного: тот открыт только этому
//! компьютеру, на случайном адресе, знает только названные файлы и закрывается вместе с работой. Прочие адреса http
//! программа просит через «прокси», а это тот же порт, и он их не отдаёт; остальное, кроме самого tcp,
//! запрещает `-protocol_whitelist`.

use std::io::{self, Read};
use std::net::Ipv4Addr;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::*};
use std::sync::mpsc::{TryRecvError, sync_channel};
use std::time::Duration;
use ts_contract::{Hash, Phase, Reader, Torrent};
use ts_http::{Chunk, Limits, Meta, Request, Response, Server, Source, content};
use ts_module::Core;

/// Как часто проверять, нужен ли ещё ответ.
pub const STEP: Duration = Duration::from_millis(50);

/// Раздача и номер файла в ней, с единицы.
pub type Key = (Hash, usize);

/// Пока возвращает `Ok`, ответ ждут.
pub type Go<'a> = dyn FnMut() -> Result<(), &'static str> + 'a;

/// Файл для программы.
pub struct Part {
    pub key: Key,
    pub len: u64,
    /// Сколько байт с начала не отдавать: для программы файл начинается с этого места.
    pub skip: u64,
}

/// Временный порт, который отдаёт только названные файлы раздачи, обычно один.
pub struct Web {
    server: Option<Server>,
    ip: Ipv4Addr,
    path: String,
}

impl Web {
    pub fn start(core: Arc<dyn Core>, key: Key, len: u64) -> io::Result<Web> {
        Web::with(core, vec![Part { key, len, skip: 0 }])
    }

    pub fn with(core: Arc<dyn Core>, files: Vec<Part>) -> io::Result<Web> {
        let mut b = [0; 19];
        ts_sys::random(&mut b);
        // Вся сеть 127.* — этот же компьютер. На 127.0.0.1 живёт сам сервер, поэтому адрес другой.
        let ip = Ipv4Addr::new(127, 1 + b[16] % 254, b[17], 1 + b[18] % 254);
        let path = b[..16].iter().fold("/".to_string(), |s, x| s + &format!("{x:02x}"));
        let want = path.clone();
        let answer = move |r: &mut Request| {
            let Some(p) = files.iter().enumerate().find(|(i, _)| r.path == name(&want, *i)).map(|(_, p)| p) else {
                return Response::new(404);
            };
            let open = |at| core.reader(p.key.0, p.key.1).map(|r| Box::new(Film { r, at: at + p.skip }) as Box<dyn Source>);
            let len = p.len.saturating_sub(p.skip);
            // Программа, которую не читают, стоит и сама не читает: рвать её соединение нельзя.
            let resp = Response::new(200).with("Content-Type", "application/octet-stream").patient();
            content(r, resp, &Meta { len, etag: String::new(), modified: 0 }, open).unwrap_or_else(|_| Response::new(503))
        };
        let lim = Limits { conns: 8, per_ip: 8, ..Limits::default() };
        let server = Server::start(ts_sys::listen((ip, 0).into())?, Arc::new(answer), lim)?;
        Ok(Web { server: Some(server), ip, path })
    }

    pub fn ip(&self) -> Ipv4Addr {
        self.ip
    }

    fn site(&self) -> String {
        self.server.as_ref().map_or(String::new(), |s| format!("http://{}", s.addr()))
    }

    /// Адрес файла. Он целиком наш: ни ключом, ни именем файла программа его не сочтёт.
    pub fn url(&self) -> String {
        self.url_of(0)
    }

    /// Адрес файла с этим местом в списке.
    pub fn url_of(&self, i: usize) -> String {
        self.site() + &name(&self.path, i)
    }

    /// Закрывает программе остальные адреса http.
    pub fn fence(&self, c: &mut Command) {
        c.env("http_proxy", self.site()).env("no_proxy", self.ip.to_string());
    }
}

/// Первый файл — под самим случайным именем, остальные — под ним.
fn name(path: &str, i: usize) -> String {
    if i == 0 { path.into() } else { format!("{path}/{i}") }
}

impl Drop for Web {
    fn drop(&mut self) {
        if let Some(s) = self.server.take() {
            let _ = s.stop(Duration::from_secs(2));
        }
    }
}

/// Читатель раздачи как источник ответа.
struct Film {
    r: Box<dyn Reader>,
    at: u64,
}

impl Source for Film {
    fn next(&mut self, max: u64) -> io::Result<Chunk> {
        let c = self.r.next(self.at, max.min(1 << 20) as usize, Duration::from_millis(500)).map_err(io::Error::other)?;
        let (c, len) = match c {
            None => return Ok(Chunk::Wait),
            Some(ts_contract::Chunk::File { file, at, len }) => (Chunk::File { file, at, len }, len),
            Some(ts_contract::Chunk::Memory { data, at, len }) => (Chunk::Memory { data, at, len }, len),
        };
        self.at += len as u64;
        Ok(c)
    }
}

/// Запущенная программа не переживает того, ради чего запущена.
pub struct Alive(pub Child);

impl Drop for Alive {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Больше памяти один ffprobe не получит, а где её мало — не больше четверти. Фильму хватает 60 МБ, файлу mp4
/// на 12 часов — 205, mkv с 200 МБ шрифтов — 810. Испорченная картинка в сотни килобайт без предела берёт 2 ГБ.
const MEMORY: u64 = 1 << 30;

/// Предел памяти программе, которая только читает файл: разбирает его или берёт как есть.
pub fn limit(c: &mut Command) {
    ts_sys::limit_memory(c, ts_sys::memory().map_or(MEMORY, |all| MEMORY.min(all / 4)));
}

/// Запускает программу и возвращает то, что она напечатала, не больше `max` байт.
pub fn run(mut c: Command, max: u64, go: &mut Go) -> Result<Vec<u8>, String> {
    let name = std::path::Path::new(c.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = Alive(c.spawn().map_err(|e| format!("{name}: {e}"))?);
    let out = child.0.stdout.take().ok_or("no output")?;
    let (tx, rx) = sync_channel(1);
    // Потока не ждём: если программа оставит после себя другую, та держала бы вывод открытым.
    let read = move || {
        let mut b = vec![];
        let r = out.take(max + 1).read_to_end(&mut b).map(|_| b);
        let _ = tx.send(r);
    };
    std::thread::Builder::new().name("program".into()).stack_size(128 << 10).spawn(read).map_err(|e| e.to_string())?;
    let mut out = None;
    loop {
        if out.is_none() {
            out = match rx.try_recv() {
                Ok(r) => Some(r.map_err(|e| format!("{name}: {e}"))?),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return Err(format!("{name}: no output")),
            };
            if out.as_ref().is_some_and(|b| b.len() as u64 > max) {
                return Err(format!("{name}: answer is too long"));
            }
        }
        // Без вывода не заканчиваем, даже если программа уже вышла: он ещё в пути.
        if let Some(b) = &mut out
            && let Some(code) = child.0.try_wait().map_err(|e| format!("{name}: {e}"))?
        {
            return if code.success() { Ok(std::mem::take(b)) } else { Err(format!("{name}: {code}")) };
        }
        go()?;
        std::thread::sleep(STEP);
    }
}

/// Открывает раздачу и ждёт список файлов. Закрытую человеком во время ожидания снова не открывает.
pub fn torrent(core: &dyn Core, hash: Hash, go: &mut Go) -> Result<Torrent, String> {
    let mut seen = false;
    loop {
        if let Some(t) = core.open(hash, Duration::from_secs(1)) {
            return Ok(t);
        }
        go()?;
        std::thread::sleep(STEP);
        match core.list().iter().find(|t| t.hash == hash).map(|t| t.phase != Phase::Closed) {
            None => return Err("torrent not found".into()),
            Some(false) if seen => return Err("torrent was closed".into()),
            Some(open) => seen |= open,
        }
    }
}

/// Номер файла по записи из запроса. Единственный файл отдаём под любым номером, как /play.
pub fn file(t: &Torrent, id: &str) -> Result<usize, String> {
    let n = if t.files.len() == 1 { Some(1) } else { id.parse().ok().filter(|n| (1..=t.files.len()).contains(n)) };
    n.ok_or_else(|| "file not found".into())
}

/// Место среди тех, кому можно работать сразу; освобождается и тогда, когда работа упала.
pub struct Place<'a>(&'a AtomicUsize);

impl Place<'_> {
    pub fn wait<'a>(busy: &'a AtomicUsize, max: usize, go: &mut Go) -> Result<Place<'a>, String> {
        while busy.try_update(AcqRel, Acquire, |n| (n < max).then_some(n + 1)).is_err() {
            go()?;
            std::thread::sleep(STEP);
        }
        Ok(Place(busy))
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, AcqRel);
    }
}

#[cfg(test)]
mod tests;
