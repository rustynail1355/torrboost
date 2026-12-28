//! TorrServer Boost: запуск, остановка и ключи командной строки.

pub(crate) use ts_sys::log;

mod absent;
mod app;
mod ask;
mod cache;
mod gate;
mod guard;
mod home;
mod library;
mod links;
mod m3u;
mod modules;
mod own;
mod pages;
mod requests;
mod settings;
mod sites;
mod state;
mod status;
mod stranger;
mod stream;
mod torrs;
mod upload;
mod version;
mod viewed;
mod zeros;

use std::net::{IpAddr, TcpListener};
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
use ts_http::{Limits, Server};

/// Ключи, которые каркас уже понимает. Имена — как у TorrServer.
struct Args {
    path: String,
    reset: bool,
    /// Сигналы системы не останавливают сервер, только `/shutdown`.
    stay: bool,
    /// Открыть страницу в браузере этого компьютера.
    ui: bool,
    /// Строки файла настроек, заданные ключами: они главнее файла.
    flags: Vec<(&'static str, String)>,
}

fn args() -> Result<Args, String> {
    let mut a = Args { path: ".".into(), reset: false, stay: false, ui: false, flags: vec![] };
    // Переменной, как у TorrServer: ключ бота в командной строке виден всем в списке процессов.
    if let Ok(t) = std::env::var("TS_TELEGRAM_TOKEN")
        && !t.is_empty()
    {
        a.flags.extend([("telegram.token", t), ("modules.telegram", "yes".into())]);
    }
    // И прокси: в его адресе бывает пароль.
    if let Ok(p) = std::env::var("TS_PROXYURL")
        && !p.is_empty()
    {
        a.flags.push(("network.proxy", p));
    }
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let (k, mut v) = match k.split_once('=') {
            Some((k, v)) => (k.to_string(), Some(v.to_string())),
            None => (k, None),
        };
        // Ключ без значения включает, `--webdav=no` выключает.
        let plain = v.clone().map_or(Ok(true), |v| ts_conf::yes_no(&v)).map(|on| if on { "yes" } else { "no" }.to_string());
        let plain = plain.map_err(|e| format!("{k}: {e}"));
        let mut value = || v.take().or_else(|| it.next()).ok_or(format!("{k}: нужно значение"));
        let mut flag = |name: &'static str, v: String| match a.flags.iter_mut().find(|(n, _)| *n == name) {
            Some((_, was)) if matches!(name, "server.listen" | "server.allow") => *was = format!("{was},{v}"),
            Some((_, was)) => *was = v,
            None => a.flags.push((name, v)),
        };
        match k.as_str() {
            "--path" | "-d" => a.path = value()?,
            "--port" | "-p" => flag("server.port", value()?),
            "--ip" | "-i" => flag("server.listen", value()?),
            "--allow" => flag("server.allow", value()?),
            "--rdb" | "-r" => flag("server.read_only", plain?),
            "--httpauth" | "-a" => flag("modules.password", plain?),
            "--webdav" => flag("modules.webdav", plain?),
            "--fusepath" | "-f" => {
                flag("fuse.path", value()?);
                flag("modules.fuse", "yes".into());
            }
            "--ssl" => flag("modules.https", plain?),
            "--sslport" => flag("https.port", value()?),
            "--sslcert" => flag("https.cert", value()?),
            "--sslkey" => flag("https.key", value()?),
            "--force-https" => flag("https.redirect", plain?),
            "--http-media" => flag("https.http_media", plain?),
            "--https-only" => flag("https.only", plain?),
            "--tgtoken" | "-T" => {
                flag("telegram.token", value()?);
                flag("modules.telegram", "yes".into());
            }
            "--logpath" | "-l" => flag("log.file", full(value()?)?),
            "--weblogpath" | "-w" => flag("log.requests", full(value()?)?),
            // Как в TorrServer, путь бывает и от текущей папки.
            "--torrentsdir" | "-t" => {
                flag("watch_folder.path", full(value()?)?);
                flag("modules.watch_folder", "yes".into());
            }
            "--maxsize" | "-m" => flag("server.max_file", max_size(&value()?).map_err(|e| format!("{k}: {e}"))?),
            "--torrentaddr" => {
                let v = value()?;
                match v.strip_prefix(':').unwrap_or(&v) {
                    port if port.bytes().all(|b| b.is_ascii_digit()) => {
                        flag("peers.port", port.into());
                        flag("network.listen", "all".into()); // строка файла с адресом была бы важнее порта
                    }
                    _ => flag("network.listen", v),
                }
            }
            "--pubipv4" | "-4" => flag("network.public_ipv4", value()?),
            "--pubipv6" | "-6" => flag("network.public_ipv6", value()?),
            "--proxyurl" => flag("network.proxy", value()?),
            "--proxymode" => flag("network.proxy_mode", value()?),
            "--searchwa" | "-s" => flag("password.open_search", plain?),
            "--dontkill" | "-k" => a.stay = plain? == "yes",
            "--ui" | "-u" => a.ui = plain? == "yes",
            "--help" | "-h" => {
                println!("{}", version::NAME);
                absent::help(HELP).for_each(|l| println!("{l}"));
                std::process::exit(0);
            }
            "--as-torrserver" => flag("server.as_torrserver", plain?),
            "--reset-settings" => a.reset = true,
            "--version" => {
                println!("{} {}", version::NAME, version::VERSION);
                std::process::exit(0);
            }
            _ => return Err(format!("незнакомый ключ {k}")),
        }
    }
    Ok(a)
}

/// `--maxsize` называет байты, а в файле настроек у объёма есть единица. 0 — без предела.
fn max_size(v: &str) -> Result<String, String> {
    match v.trim().parse::<u64>() {
        Ok(0) => Ok("no".into()),
        Ok(n) => Ok(format!("{} KB", n as f64 / 1024.)),
        Err(_) => Err("нужно число байт".into()),
    }
}

const HELP: &str = "\
Ключи — как у TorrServer, они главнее файла настроек torrserver.conf.

  -d, --path ПАПКА         папка настроек, обычно текущая
  -p, --port ПОРТ          порт сервера, обычно 8090
  -i, --ip АДРЕС           на каком адресе принимать подключения; можно повторить
      --allow СЕТЬ         кого пускать, обычно домашние сети; можно повторить
  -a, --httpauth           спрашивать имя и пароль
  -s, --searchwa           поиск открыт и без пароля
  -r, --rdb                только чтение: ни раздачи, ни настройки не записывать
  -k, --dontkill           не останавливаться по сигналу системы, только по адресу /shutdown
  -u, --ui                 открыть страницу в браузере
  -l, --logpath ФАЙЛ       файл журнала
  -w, --weblogpath ФАЙЛ    файл запросов
  -t, --torrentsdir ПАПКА  добавлять раздачи из файлов .torrent в этой папке
  -m, --maxsize БАЙТ       не отдавать файлы больше этого размера
      --torrentaddr АДРЕС  адрес и порт для пиров: 192.168.1.10:50000 или :50000
  -4, --pubipv4 АДРЕС      внешний адрес IPv4
  -6, --pubipv6 АДРЕС      внешний адрес IPv6
      --proxyurl АДРЕС     прокси, например socks5://127.0.0.1:1080; с паролем — лучше переменной TS_PROXYURL
      --proxymode ЧТО      что пускать через прокси: tracker, peers или full
  -T, --tgtoken КЛЮЧ       включить бота Telegram; лучше переменной TS_TELEGRAM_TOKEN
  -f, --fusepath ПАПКА     показать раздачи папкой на диске (Linux)
      --webdav             раздачи как сетевая папка /dav
      --ssl                второй порт с HTTPS
      --sslport ПОРТ       порт HTTPS, обычно 8091
      --sslcert, --sslkey  файлы сертификата и ключа
      --force-https        переводить с обычного порта на HTTPS
      --http-media         но видео оставить и на обычном порту
      --https-only         обычный порт закрыть
      --as-torrserver      представляться обычным TorrServer
      --reset-settings     сбросить настройки и выйти
      --version, --help    версия; эта подсказка
";

/// Путь из ключа может быть и от текущей папки, в файле настроек он всегда полный.
fn full(p: String) -> Result<String, String> {
    if p.is_empty() {
        return Ok(p);
    }
    let whole = std::path::absolute(&p).map_err(|e| format!("{p}: {e}"))?;
    whole.into_os_string().into_string().map_err(|_| format!("{p}: в пути знаки не из UTF-8"))
}

fn main() -> ExitCode {
    // Паника — и на экран, и в файл журнала.
    let screen = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        screen(p);
        if ts_sys::log::in_file() {
            log!("ПАНИКА: {p}");
            // После неё в главном потоке программа выйдет сразу.
            if std::thread::current().name() == Some("main") {
                ts_sys::log::flush(Duration::from_secs(1));
            }
        }
    }));
    let r = run();
    if let Err(e) = &r {
        log!("{e}");
        if ts_sys::log::in_file() {
            // Почему сервер не запустился, ищут на экране или в docker logs.
            let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{e}\n").as_bytes());
        }
    }
    ts_sys::log::flush(Duration::from_secs(2));
    if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Чем закончилась работа сервера.
#[derive(Clone, Copy, PartialEq)]
pub enum Exit {
    Stop,
    Restart,
    /// Ещё не конец: проверить, открыт ли обычный порт как надо.
    Ports,
}

/// Образец настроек этой программы: полный или для Mini, готовит `build.rs`.
const SAMPLE: &str = include_str!(concat!(env!("OUT_DIR"), "/sample.conf"));
/// Как часто смотреть, не поправили ли файл настроек.
const CONF_EVERY: Duration = Duration::from_secs(5);
/// Меньше этого предела открытых файлов хватает на сотню-другую раздач: предупреждаем.
const FILES_FEW: u64 = 4096;
/// Как часто повторять в журнале, что обычный порт не открылся.
const PORT_TELL: Duration = Duration::from_secs(600);
const PORT_WAIT: Duration = Duration::from_secs(5);
const STOP_MAX: Duration = Duration::from_secs(20);

fn run() -> Result<(), String> {
    let a = args()?;
    let dir = Path::new(&a.path);
    if a.reset {
        ts_conf::reset_files(dir, SAMPLE).map_err(|e| format!("настройки не сброшены: {e}"))?;
        println!(
            "Настройки в {} сброшены до обычных, пароли тоже. Прежние файлы лежат рядом с окончанием .bak. Работающий сервер перезапустите; логины в accs.db не тронуты.",
            dir.display()
        );
        return Ok(());
    }
    let (tx, exit) = channel();
    if let Some(n) = ts_sys::raise_file_limit().filter(|n| *n < FILES_FEW) {
        ts_sys::log!(
            "Система разрешает серверу только {n} открытых файлов и соединений: если открыть много раздач сразу, их не хватит (ulimit -n)"
        );
    }
    let signal = ts_sys::stop_signal().map_err(|e| format!("сигналы: {e}"))?;
    let from_system = tx.clone();
    let stay = a.stay;
    std::thread::spawn(move || {
        for last in signal.iter() {
            if stay && !last {
                log!("Система просит остановиться, но задан ключ --dontkill: сервер останавливает только адрес /shutdown");
            } else if from_system.send(Exit::Stop).is_err() {
                return;
            }
        }
    });
    let (mut restarted, mut first) = (false, true);
    loop {
        match serve(&a, &tx, &exit, first) {
            Ok(Exit::Stop) => return Ok(()),
            Ok(_) => restarted = true,
            Err(e) if restarted && ts_conf::restore_good(dir).unwrap_or(false) => {
                ts_sys::log!("{e}");
                ts_sys::log!("С новым {0} сервер не запустился, возвращаем прежний; новый — в {0}.bak", ts_conf::NAME);
                restarted = false;
            }
            Err(e) => return Err(e),
        }
        first = false;
    }
}

/// Остановка, которая зависла, иначе держала бы процесс вечно: в Docker его поднимут заново.
fn watchdog() -> Arc<AtomicBool> {
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    std::thread::spawn(move || {
        std::thread::sleep(STOP_MAX);
        if !d.load(Relaxed) {
            log!("остановка зависла, выхожу так");
            ts_sys::log::flush(Duration::from_secs(1));
            std::process::exit(1);
        }
    });
    done
}

fn start(app: &Arc<app::App>, ports: Vec<TcpListener>, servers: &mut Vec<Server>) -> Result<(), String> {
    for l in ports {
        let s = Server::start(l, app.clone(), Limits::default()).map_err(|e| e.to_string())?;
        ts_sys::log!("{} {} слушает {}", version::NAME, version::VERSION, s.addr());
        servers.push(s);
    }
    Ok(())
}

/// Закрывает и открывает обычный порт, когда на странице меняют `[https] only`. Начатые ответы, в том числе
/// на саму правку, успевают дойти.
fn plain_port(app: &Arc<app::App>, ips: &[IpAddr], port: u16, servers: &mut Vec<Server>, told: &mut Option<Instant>) {
    match (app.plain_open(), servers.is_empty()) {
        (true, true) => match ts_sys::listen_all(ips, port).and_then(|l| start(app, l, servers)) {
            Ok(()) => *told = None,
            Err(_) if told.is_some_and(|t| t.elapsed() < PORT_TELL) => {}
            Err(e) => {
                *told = Some(Instant::now());
                ts_sys::log!("ОШИБКА: обычный порт не открылся, пробуем дальше: {e}");
            }
        },
        (false, false) => {
            ts_sys::log!("Обычный порт {port} закрыт, остался только HTTPS");
            for s in servers.drain(..) {
                s.finish();
            }
        }
        _ => {}
    }
}

/// Раздел `[log]`. Файл не открылся — журнал остаётся на экране, сервер работает.
fn open_log(v: &ts_conf::Values) {
    let path = |k: &str| Some(Path::new(v.text(k))).filter(|p| !p.as_os_str().is_empty());
    let (file, requests) = (path("log.file"), path("log.requests"));
    if let Some(p) = file.filter(|_| !ts_sys::log::in_file()) {
        log!("Журнал — в файле {}", p.display());
    }
    ts_sys::log::set_debug(v.yes("log.debug"));
    ts_sys::log::open(file, requests, v.num("log.max_size") as u64).iter().for_each(|e| log!("{e}"));
}

/// Одна жизнь сервера: от чтения настроек до остановки.
fn serve(a: &Args, tx: &Sender<Exit>, exit: &Receiver<Exit>, first: bool) -> Result<Exit, String> {
    let dir = Path::new(&a.path);
    let (conf, notes) = ts_conf::Config::open(dir, &a.flags)?;
    let v = conf.now();
    open_log(&v);
    notes.iter().for_each(|n| log!("{n}"));
    // Раньше рабочих потоков: предел действует на тех, кто запущен после.
    let cores = v.num("cpu.cores") as usize;
    match ts_sys::limit_cores(cores) {
        Ok((n, all)) if n < all => log!("Занимаем ядер процессора: {n} из {all}"),
        Err(e) if cores > 0 => log!("cpu.cores не действует, заняты могут быть все ядра: {e}"),
        _ => {}
    }
    absent::check(&conf, dir)?;
    let port = v.num("server.port") as u16;
    let guard = guard::Guard::new(v.list("server.allow"))?;
    let ips = home::listen(&v);
    let asked = [("https.redirect", "--force-https"), ("https.only", "--https-only"), ("https.http_media", "--http-media")];
    if let Some((_, key)) = asked.iter().find(|(name, _)| !v.module("https") && a.flags.iter().any(|(n, v)| n == name && v == "yes")) {
        return Err(format!("{key}: нужен ещё ключ --ssl, без него HTTPS выключен"));
    }
    // С `only` обычный порт не открываем ни на миг: в очередь на нём уже мог бы встать чей-то пароль.
    let closed = v.module("https")
        && v.module_set("https").get("only").is_some_and(|o| !o.trim().is_empty() && ts_conf::yes_no(o.trim()) != Ok(false));
    // Порты раньше качалки: занятый порт — самая частая причина не запуститься.
    // После перезапуска система отпускает прежний порт не сразу.
    let until = Instant::now() + if first { Duration::ZERO } else { PORT_WAIT };
    let ports = loop {
        if closed {
            break vec![];
        }
        match ts_sys::listen_all(&ips, port) {
            Err(_) if Instant::now() < until => std::thread::sleep(Duration::from_millis(200)),
            r => break r?,
        }
    };
    // После портов: вторая копия, которой порт не достался, не должна менять файл работающей, та
    // приняла бы образец за правку и осталась без прокси.
    if let Some(n) = conf.refill(SAMPLE) {
        log!("{n}");
    }
    let set = settings::engine(&v, port);
    ts_names::configure(&set.dns);
    let started = ts_engine::start(&set).or_else(|e| match e {
        // Негодные папка кэша или порт пиров не должны оставлять без сервера и без страницы, где их правят.
        ts_contract::Error::Io(e) => {
            // Кэш с диска в память не переносим: размер мог быть задан под диск.
            let cache_dir = set.cache_dir.as_ref().map(|_| dir.join("cache"));
            ts_sys::log!("ОШИБКА: качалка не запустилась ({e}); берём обычную папку кэша и любой порт для пиров");
            ts_engine::start(&ts_contract::Settings { cache_dir, port: 0, listen: None, ..set.clone() })
        }
        e => Err(e),
    });
    let engine = match started {
        Ok(e) => Some(e),
        Err(ts_contract::Error::Unsupported(why)) => {
            ts_sys::log!("{why}: раздачи открываться не будут");
            None
        }
        Err(e) => return Err(format!("качалка не запустилась: {e}")),
    };
    let app = app::App::new(engine.clone(), conf, guard, dir, port, tx.clone());
    app.watch_idle().map_err(|e| e.to_string())?;
    app.sync_modules(None);
    let mut servers = vec![];
    let lost = |why| Err(format!("ОШИБКА: HTTPS не запустился: {why}. Без шифрования сервер не запускаем: вы просили HTTPS"));
    let mut end = app.https_lost().map_or(Ok(Exit::Stop), lost);
    if end.is_ok() {
        end = start(&app, ports, &mut servers).map(|()| Exit::Stop);
    }
    if end.is_ok() {
        ts_conf::forget_good(dir);
        app.conf.keep_last();
        if first && a.ui {
            let ip = ips.iter().find(|ip| !ip.is_unspecified()).map_or("127.0.0.1".into(), |ip| match ip {
                IpAddr::V6(ip) => format!("[{ip}]"),
                ip => ip.to_string(),
            });
            let url = match v.module_set("https").get("port").filter(|p| !p.is_empty()) {
                Some(p) if closed => format!("https://{ip}:{p}/"),
                None if closed => format!("https://{ip}:8091/"),
                _ => format!("http://{ip}:{port}/"),
            };
            if let Err(e) = ts_sys::open_page(&url) {
                log!("Браузер не открылся ({e}), адрес страницы: {url}");
            }
        }
        let mut told = None;
        end = loop {
            match exit.recv_timeout(CONF_EVERY) {
                Ok(Exit::Ports) => plain_port(&app, &ips, port, &mut servers, &mut told),
                Ok(e) => break Ok(e),
                Err(RecvTimeoutError::Timeout) => {
                    app.poll_conf();
                    // И по часам: порт мог не открыться, а HTTPS — закончиться позже, чем сменились настройки.
                    plain_port(&app, &ips, port, &mut servers, &mut told);
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        ts_sys::log!("останавливаюсь");
    }
    let done = watchdog();
    // Сначала порты и клиенты, потом то, чем они пользуются.
    for s in servers {
        s.stop(Duration::from_secs(5));
    }
    // Описание могло прийти в последнюю секунду: иначе только что добавленная раздача пропала бы.
    app.lib.save_ready();
    app.mods.stop_all();
    app.finish_asked(Duration::from_secs(2));
    if let Some(e) = engine {
        e.stop();
    }
    done.store(true, Relaxed);
    // Вторая такая же просьба, пока останавливались, — та же самая.
    if exit.try_iter().any(|e| e == Exit::Stop) { Ok(Exit::Stop) } else { end }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_in_bytes() {
        for (v, want) in [("0", "no"), ("1024", "1 KB"), ("1000001", "976.5634765625 KB")] {
            assert_eq!(max_size(v).unwrap(), want);
        }
        assert!(max_size("x").is_err() && max_size("-1").is_err() && max_size("").is_err());
        let dir = std::env::temp_dir().join(format!("ts-main-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for n in [1000001u64, 1, 5_368_709_121, 1 << 60] {
            let c = ts_conf::Config::open(&dir, &[("server.max_file", max_size(&n.to_string()).unwrap())]).unwrap().0;
            assert_eq!(c.now().num("server.max_file") as u64, n);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
