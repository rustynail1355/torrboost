use crate::conn::Conn;
use crate::message::{Request, Response};
use crate::secret::Cipher;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

pub trait Handler: Send + Sync {
    fn handle(&self, r: &mut Request) -> Response;

    /// Пускать ли этот адрес. Спрашивается до чтения запроса: непрошеным достаётся несколько
    /// мест с коротким сроком, чтобы занять остальные они не могли. Отказ пишет сам `handle`.
    fn admit(&self, ip: IpAddr) -> bool {
        let _ = ip;
        true
    }
}

impl<F: Fn(&mut Request) -> Response + Send + Sync> Handler for F {
    fn handle(&self, r: &mut Request) -> Response {
        self(r)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Соединений одновременно; каждое — поток.
    pub conns: usize,
    /// Из них с одного адреса.
    pub per_ip: usize,
    /// Байт на первую строку и заголовки.
    pub head: usize,
    /// Сколько ждать заголовки целиком.
    pub head_time: Duration,
    /// Сколько ждать тело целиком.
    pub body_time: Duration,
    /// Сколько держать молчащее соединение между запросами.
    pub idle: Duration,
    /// Сколько ждать клиента, который перестал принимать ответ. На фильм (`Response::patient`) не действует.
    pub write: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        let s = Duration::from_secs;
        Limits { conns: 256, per_ip: 96, head: 32 << 10, head_time: s(10), body_time: s(60), idle: s(60), write: s(30) }
    }
}

pub struct Server {
    all: Arc<All>,
    addr: SocketAddr,
    accept: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct All {
    stop: AtomicBool,
    conns: Mutex<HashMap<u64, (TcpStream, IpAddr, bool)>>,
    fewer: Condvar,
    /// Кто просил остановить сервер; 0 — никто.
    last: AtomicU64,
}

impl All {
    fn conns(&self) -> MutexGuard<'_, HashMap<u64, (TcpStream, IpAddr, bool)>> {
        self.conns.lock().unwrap_or_else(|e| e.into_inner())
    }
}

thread_local! {
    /// Чьё соединение обслуживает этот поток и его номер в списке.
    static SERVES: RefCell<Option<(Arc<All>, u64)>> = const { RefCell::new(None) };
    /// Порт закрыт этим же запросом: ответ на него последний.
    pub(crate) static LAST: Cell<bool> = const { Cell::new(false) };
}

/// Сколько дать начатым ответам, когда порт закрывают запросом через него же.
const GRACE: Duration = Duration::from_secs(1);
/// Сколько при этом ждать ответа на сам запрос: новый порт открывается не сразу.
const OWN: Duration = Duration::from_secs(15);

/// Обработчик просит остановить сервер: ответ на этот запрос последний, и остановка его дождётся.
/// Звать до самой просьбы. Вне соединения ничего не делает.
pub fn last_answer() {
    SERVES.with_borrow(|s| {
        if let Some((all, id)) = s {
            LAST.set(true);
            all.last.store(*id, Release);
        }
    });
}

/// Убирает соединение из списка, даже если обработчик упал.
struct Seat(Arc<All>, u64);

impl Drop for Seat {
    fn drop(&mut self) {
        self.0.conns().remove(&self.1);
        self.0.fewer.notify_all();
    }
}

impl Server {
    pub fn start(l: TcpListener, h: Arc<dyn Handler>, lim: Limits) -> io::Result<Server> {
        Server::open(l, h, lim, None)
    }

    /// То же с шифрованием. Обычный HTTP на этот порт доходит до обработчика с `secure: false`.
    pub fn start_secret(l: TcpListener, h: Arc<dyn Handler>, lim: Limits, c: Arc<dyn Cipher>) -> io::Result<Server> {
        Server::open(l, h, lim, Some(c))
    }

    fn open(l: TcpListener, h: Arc<dyn Handler>, lim: Limits, c: Option<Arc<dyn Cipher>>) -> io::Result<Server> {
        let addr = l.local_addr()?;
        let all = Arc::new(All::default());
        let a = all.clone();
        let accept = std::thread::Builder::new().name("http".into()).stack_size(128 << 10).spawn(move || accept(l, h, lim, a, c))?;
        Ok(Server { all, addr, accept: Some(accept) })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Закрывает порт и соединения, ждёт обработчики не дольше `wait`. `false` — кто-то не успел.
    /// Порт закрывают запросом через него же — ждать нельзя: порт закроется сразу, а ответы дойдут в фоне.
    pub fn stop(self, wait: Duration) -> bool {
        self.close(Duration::ZERO, wait)
    }

    /// Закрывает порт насовсем, пока сервер работает: начатым ответам даёт дойти.
    pub fn finish(self) -> bool {
        self.close(GRACE, GRACE)
    }

    fn close(mut self, grace: Duration, wait: Duration) -> bool {
        self.all.stop.store(true, Release);
        // `[::]` открывается и там, где IPv6 выключен (Docker), но адреса ::1 тогда нет.
        let (v4, v6) = (Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into());
        let ways = match self.addr.ip() {
            ip if !ip.is_unspecified() => vec![ip],
            IpAddr::V4(_) => vec![v4],
            IpAddr::V6(_) => vec![v6, v4],
        };
        let wake = |ip: IpAddr| TcpStream::connect_timeout(&SocketAddr::new(ip, self.addr.port()), Duration::from_secs(1)).is_ok();
        let woken = ways.into_iter().any(wake);
        if let Some(t) = self.accept.take().filter(|_| woken) {
            let _ = t.join();
        }
        let all = self.all.clone();
        let mine = SERVES.with_borrow(|s| s.as_ref().filter(|(a, _)| Arc::ptr_eq(a, &all)).map(|(_, id)| *id));
        if let Some(id) = mine {
            LAST.set(true);
            let end = move || {
                all.end(GRACE, Some(id));
                all.end(OWN, None);
            };
            return std::thread::Builder::new().name("http-end".into()).stack_size(64 << 10).spawn(end).is_ok();
        }
        let last = all.last.load(Acquire);
        if last != 0 {
            all.end(grace, Some(last));
            all.end(GRACE, None);
        } else {
            all.end(grace, None);
        }
        let r = all.fewer.wait_timeout_while(all.conns(), wait, |c| !c.is_empty());
        r.is_ok_and(|(_, t)| !t.timed_out())
    }
}

impl All {
    /// Обрывает соединения, кроме `but`; `grace` — сколько подождать, пока закончат сами.
    fn end(&self, grace: Duration, but: Option<u64>) {
        let conns = match self.fewer.wait_timeout_while(self.conns(), grace, |c| c.keys().any(|id| Some(*id) != but)) {
            Ok((c, _)) => c,
            Err(e) => e.into_inner().0,
        };
        for (_, (c, ..)) in conns.iter().filter(|(id, _)| Some(**id) != but) {
            ts_sys::cut(c);
        }
    }
}

/// Мест для адресов, которым вход закрыт.
const STRANGERS: usize = 8;

fn accept(l: TcpListener, h: Arc<dyn Handler>, lim: Limits, all: Arc<All>, cipher: Option<Arc<dyn Cipher>>) {
    let mut id = 0;
    loop {
        let c = l.accept();
        if all.stop.load(Acquire) {
            return;
        }
        let Ok((s, from)) = c else {
            // Кончились открытые файлы: подождать, а не крутиться вхолостую.
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        id += 1;
        let Ok(copy) = s.try_clone() else { continue };
        let ip = from.ip().to_canonical();
        let known = h.admit(ip);
        {
            let mut conns = all.conns();
            let same = conns.values().filter(|(_, i, k)| if known { *i == ip } else { !k }).count();
            if conns.len() >= lim.conns || same >= if known { lim.per_ip } else { STRANGERS } {
                continue; // соединение закрывается
            }
            conns.insert(id, (copy, ip, known));
        }
        let short = Duration::from_secs(2);
        let lim = if known { lim } else { Limits { head_time: short, body_time: short, idle: short, write: short, ..lim } };
        let (h, seat, cipher) = (h.clone(), Seat(all.clone(), id), cipher.clone());
        // Рукопожатию TLS нужен стек побольше.
        let stack = if cipher.is_some() { 512 << 10 } else { 256 << 10 };
        // Не создался поток — `seat` уронен вместе с замыканием, соединение закрыто.
        let _ = std::thread::Builder::new().name("conn".into()).stack_size(stack).spawn(move || {
            SERVES.set(Some((seat.0.clone(), seat.1)));
            let _seat = seat;
            let _ = Conn::new(s, lim, cipher).run(&*h);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{Body, Chunk, Source};
    use std::io::{Read, Write};
    use std::time::Instant;

    struct Slow(u32);
    impl Source for Slow {
        fn next(&mut self, _: u64) -> io::Result<Chunk> {
            std::thread::sleep(Duration::from_millis(20));
            self.0 += 1;
            Ok(if self.0 == 3 { Chunk::Memory { data: b"_abcdef_"[..].into(), at: 1, len: 6 } } else { Chunk::Wait })
        }
    }

    /// Две части неизвестной заранее длины; `true` — потом обрыв вместо конца.
    struct Parts(u32, bool);
    impl Source for Parts {
        fn next(&mut self, _: u64) -> io::Result<Chunk> {
            self.0 += 1;
            match self.0 {
                1 => Ok(Chunk::Memory { data: b"abc"[..].into(), at: 0, len: 3 }),
                2 => Ok(Chunk::Wait),
                3 => Ok(Chunk::Memory { data: b""[..].into(), at: 0, len: 0 }),
                4 => Ok(Chunk::Memory { data: [b'x'; 17][..].into(), at: 0, len: 17 }),
                _ if self.1 => Err(io::ErrorKind::ConnectionAborted.into()),
                _ => Ok(Chunk::End),
            }
        }
    }

    fn server(lim: Limits) -> Server {
        let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let h = |r: &mut Request| match r.path.as_str() {
            "/body" => match r.body(10) {
                Ok(b) => Response::text(200, format!("{}:{}", b.len(), String::from_utf8_lossy(&b))),
                Err(e) => e.into(),
            },
            "/slow" => Response { code: 200, headers: vec![], body: Body::Stream { len: 6, source: Box::new(Slow(0)) }, patient: false },
            "/hang" => Response { code: 200, headers: vec![], body: Body::Stream { len: 6, source: Box::new(Slow(9)) }, patient: false },
            "/flow" | "/torn" => Response { body: Body::Flow(Box::new(Parts(0, r.path == "/torn"))), ..Response::new(200) },
            "/panic" => panic!("так и задумано"),
            p => Response::text(200, format!("{p}|{:?}", r.param("a"))).with("X", "1\r\nY: 2"),
        };
        Server::start(l, Arc::new(h), lim).unwrap()
    }

    /// Отправляет байты и читает всё до закрытия.
    fn talk(s: &Server, b: &str) -> String {
        let mut c = TcpStream::connect(s.addr()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b.as_bytes()).unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn requests() {
        let s = server(Limits { head_time: Duration::from_millis(300), ..Limits::default() });
        let end = "Host: x\r\nConnection: close\r\n\r\n";
        let r = talk(&s, &format!("GET /%D1%8F+?b&a=1%2B2+3 HTTP/1.1\r\n{end}"));
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n") && r.ends_with("я+|Some(\"1+2 3\")"), "{r}");
        assert!(r.contains("X: 1Y: 2\r\n"), "чужой заголовок: {r}");
        // два запроса в одном соединении, тело первого обработчик не читал
        let r = talk(&s, &format!("POST /a HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabcGET /b HTTP/1.1\r\n{end}"));
        assert_eq!(r.matches("200 OK").count(), 2, "{r}");
        let post = |h: &str, b: &str| talk(&s, &format!("POST /body HTTP/1.1\r\n{h}\r\n{end}{b}"));
        assert!(post("Content-Length: 4", "abcd").ends_with("4:abcd"));
        assert!(post("Transfer-Encoding: chunked", "2\r\nab\r\n3;x=y\r\ncde\r\n0\r\n\r\n").ends_with("5:abcde"));
        assert!(post("Content-Length: 4\r\nExpect: 100-continue", "abcd").starts_with("HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200"));
        assert!(post("Content-Length: 11", "").starts_with("HTTP/1.1 413"));
        assert!(post("Transfer-Encoding: chunked", "ffffffffffffffff\r\n").starts_with("HTTP/1.1 413"));
        for bad in [
            "Content-Length: 4\r\nTransfer-Encoding: chunked",
            "Content-Length: 4\r\nContent-Length: 5",
            "Content-Length: +4",
            "Transfer-Encoding: gzip",
        ] {
            assert!(post(bad, "abcd").starts_with("HTTP/1.1 400"), "{bad}");
        }
        assert!(talk(&s, "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(talk(&s, "GET / HTTP/1.0\r\n\r\n").starts_with("HTTP/1.1 200"));
        assert!(talk(&s, "мусор\r\n\r\n").starts_with("HTTP/1.1 400"));
        assert!(talk(&s, "GET / HTTP/1.1\r\nHost").starts_with("HTTP/1.1 408"));
        assert!(talk(&s, &format!("GET / HTTP/1.1\r\nX: {}", "a".repeat(33 << 10))).starts_with("HTTP/1.1 431"));
        assert!(talk(&s, &format!("GET /slow HTTP/1.1\r\n{end}")).ends_with("\r\n\r\nabcdef"));
        let r = talk(&s, &format!("HEAD /slow HTTP/1.1\r\n{end}"));
        assert!(r.contains("Content-Length: 6\r\n") && r.ends_with("\r\n\r\n"), "{r}");
        // длина неизвестна: частями, а старому клиенту — до конца соединения
        let x = "x".repeat(17);
        let r = talk(&s, &format!("GET /flow HTTP/1.1\r\nHost: x\r\n\r\nGET /b HTTP/1.1\r\n{end}"));
        assert!(r.contains("Transfer-Encoding: chunked\r\n") && !r.contains("Content-Length: 0"), "{r}");
        assert!(r.contains(&format!("\r\n\r\n3\r\nabc\r\n11\r\n{x}\r\n0\r\n\r\nHTTP/1.1 200")), "{r}");
        let r = talk(&s, "GET /flow HTTP/1.0\r\n\r\n");
        assert!(r.ends_with(&format!("\r\n\r\nabc{x}")) && !r.contains("chunked") && !r.contains("Content-Length"), "{r}");
        assert!(talk(&s, &format!("HEAD /flow HTTP/1.1\r\n{end}")).ends_with("\r\n\r\n"));
        assert!(talk(&s, &format!("GET /torn HTTP/1.1\r\n{end}")).ends_with("x\r\n"), "оборванный ответ не выглядит целым");
        assert_eq!(talk(&s, &format!("GET /panic HTTP/1.1\r\n{end}")), "");
        assert!(talk(&s, &format!("GET /жив HTTP/1.1\r\n{end}")).contains("200 OK"));
        assert!(s.stop(Duration::from_secs(5)));
    }

    struct Closed;
    impl Handler for Closed {
        fn handle(&self, _: &mut Request) -> Response {
            Response::text(403, "")
        }
        fn admit(&self, _: IpAddr) -> bool {
            false
        }
    }

    #[test]
    fn strangers_take_few_places() {
        let s = Server::start(ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap(), Arc::new(Closed), Limits::default()).unwrap();
        assert!(talk(&s, "GET / HTTP/1.0\r\n\r\n").starts_with("HTTP/1.1 403"));
        // Ответ приходит раньше, чем поток сервера освобождает место.
        let t = Instant::now();
        while !s.all.conns().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5), "место после ответа освобождается");
            std::thread::sleep(Duration::from_millis(5));
        }
        let all: Vec<_> = (0..20).map(|_| TcpStream::connect(s.addr()).unwrap()).collect();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(s.all.conns().len(), STRANGERS);
        let t = Instant::now();
        while !s.all.conns().is_empty() {
            assert!(t.elapsed() < Duration::from_secs(5), "молчащие чужие уходят быстро");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(all);
    }

    #[test]
    fn limits_and_stop() {
        let s = server(Limits { conns: 2, ..Limits::default() });
        let hang = || {
            let mut c = TcpStream::connect(s.addr()).unwrap();
            c.write_all(b"GET /hang HTTP/1.1\r\nHost: x\r\n\r\nextra").unwrap();
            let mut b = [0; 15];
            c.read_exact(&mut b).unwrap();
            c
        };
        let (a, _b) = (hang(), hang());
        let mut c = TcpStream::connect(s.addr()).unwrap();
        assert!(matches!(c.read(&mut [0; 1]), Ok(0) | Err(_)), "лишнее соединение закрывают");
        // ушедший клиент освобождает место, хотя данных для него нет
        drop(a);
        let t = Instant::now();
        while s.all.conns().len() > 1 {
            assert!(t.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(10));
        }
        let t = Instant::now();
        assert!(s.stop(Duration::from_secs(5)) && t.elapsed() < Duration::from_secs(2));
    }

    /// Большой ответ: в буферы системы не помещается.
    struct Big;
    impl Source for Big {
        fn next(&mut self, max: u64) -> io::Result<Chunk> {
            let len = max.min(1 << 20) as usize;
            Ok(Chunk::Memory { data: vec![7; len].into(), at: 0, len })
        }
    }

    #[test]
    fn pause_ends_all_but_film() {
        const LEN: u64 = 64 << 20;
        let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let h = |r: &mut Request| {
            let mut resp = Response::new(200);
            resp.body = Body::Stream { len: LEN, source: Box::new(Big) };
            if r.path == "/film" { resp.patient() } else { resp }
        };
        let s = Server::start(l, Arc::new(h), Limits { write: Duration::from_millis(300), ..Limits::default() }).unwrap();
        // Клиент просит ответ, долго не читает, потом дочитывает.
        let paused = |path: &str| {
            let mut c = TcpStream::connect(s.addr()).unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").as_bytes()).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let (mut n, mut b) = (0, vec![0; 1 << 20]);
            while let Ok(got @ 1..) = c.read(&mut b) {
                n += got as u64;
            }
            n
        };
        assert!(paused("/film") > LEN, "пауза оборвала фильм");
        assert!(paused("/list") < LEN, "молчащий клиент держит соединение");
        s.stop(Duration::from_secs(5));
    }

    /// Сервер останавливают раньше, чем ушёл ответ на саму просьбу: он всё равно доходит, а остальных не ждём.
    #[test]
    fn asked_to_stop_gets_answer() {
        let l = ts_sys::listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let h = move |r: &mut Request| {
            let mut resp = Response::text(200, "готово");
            if r.path == "/film" {
                resp.body = Body::Stream { len: 1 << 40, source: Box::new(Big) };
                return resp.patient();
            }
            last_answer();
            tx.lock().unwrap().send(()).unwrap();
            std::thread::sleep(Duration::from_millis(200));
            resp
        };
        let s = Server::start(l, Arc::new(h), Limits::default()).unwrap();
        let ask = |path: &str| {
            let mut c = TcpStream::connect(s.addr()).unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            c
        };
        let _film = ask("/film");
        let mut c = ask("/restart");
        let answer = std::thread::spawn(move || {
            let mut got = String::new();
            c.read_to_string(&mut got).map(|_| got)
        });
        rx.recv().unwrap();
        let t = Instant::now();
        assert!(s.stop(Duration::from_secs(5)) && t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());
        let got = answer.join().unwrap().unwrap();
        assert!(got.starts_with("HTTP/1.1 200") && got.ends_with("готово"), "{got:?}");
    }

    #[test]
    fn stop_frees_port() {
        for addr in ["0.0.0.0:0", "[::]:0"] {
            let Ok(l) = ts_sys::listen(addr.parse().unwrap()) else { continue }; // систем без IPv6 хватает
            let at = l.local_addr().unwrap();
            let s = Server::start(l, Arc::new(|_: &mut Request| Response::new(200)), Limits::default()).unwrap();
            s.stop(Duration::from_secs(5));
            let t = Instant::now();
            while ts_sys::listen(at).is_err() {
                assert!(t.elapsed() < Duration::from_secs(3), "порт {at} остался занят");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}
