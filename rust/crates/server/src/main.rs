//! TorrBoost: запуск, остановка и ключи командной строки.

pub(crate) use ts_sys::log;

mod absent;
mod app;
mod ask;
mod cache;
mod check;
mod downloads;
mod gate;
mod guard;
mod help;
mod home;
mod library;
mod links;
mod m3u;
mod modules;
mod own;
mod pages;
mod requests;
mod say;
mod settings;
mod sites;
mod state;
mod status;
mod stranger;
mod stream;
mod swap;
mod torrs;
mod tray;
mod unpack;
mod update;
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
    /// Значок рядом с часами вместо чёрного окна; `None` — решаем по тому, как запустили.
    tray: Option<bool>,
    /// Проба новой версии перед заменой: поработать пять секунд и выйти.
    trial: bool,
    /// Строки файла настроек, заданные ключами: они главнее файла.
    flags: Vec<(&'static str, String)>,
}

fn args() -> Result<Args, String> {
    let mut a = Args { path: ".".into(), reset: false, stay: false, ui: false, tray: None, trial: false, flags: vec![] };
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
            "--tray" if ts_sys::tray::HAS => a.tray = Some(plain? == "yes"),
            swap::TRIAL => a.trial = true,
            "--help" | "-h" => {
                help::show(v.as_deref());
                std::process::exit(0);
            }
            // Когда сервер не запускается, инструкцию больше взять негде.
            "--manual" => {
                // Не print!: с `| head` он упал бы, когда читать перестали.
                let text = ts_modules::manual_text(v.is_some_and(|v| v.to_lowercase().starts_with("ru")));
                let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
                std::process::exit(0);
            }
            "--as-torrserver" => flag("server.as_torrserver", plain?),
            "--reset-settings" => a.reset = true,
            "--version" => {
                println!("{} {}", version::OLD_NAME, version::VERSION);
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
    if let Err(e) = &r {
        tray::complain(e);
    }
    if r.is_ok() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Чем закончилась работа сервера.
#[derive(Clone, Copy, PartialEq)]
pub enum Exit {
    Stop,
    Restart,
    /// Остановиться и поставить новую версию.
    Update,
    /// Проба (`--trial`) удалась.
    Tried,
    /// Ещё не конец: проверить, открыт ли обычный порт как надо.
    Ports,
}

/// Образцы настроек этой программы: полные или для Mini, готовит `build.rs`. Остальным языкам — английский, он первый.
const SAMPLES: [(&str, &str); 2] =
    [("en", include_str!(concat!(env!("OUT_DIR"), "/sample.conf"))), ("ru", include_str!(concat!(env!("OUT_DIR"), "/sample.ru.conf")))];
/// Как часто смотреть, не поправили ли файл настроек.
const CONF_EVERY: Duration = Duration::from_secs(5);
/// Меньше этого предела открытых файлов хватает на сотню-другую раздач: предупреждаем.
const FILES_FEW: u64 = 4096;
/// Как часто повторять в журнале, что обычный порт не открылся.
const PORT_TELL: Duration = Duration::from_secs(600);
const PORT_WAIT: Duration = Duration::from_secs(5);
const STOP_MAX: Duration = Duration::from_secs(20);

/// Образец на том языке, на котором у человека уже был файл настроек, а если это не узнать — на языке `lang`.
fn sample(dir: &Path, lang: &str) -> &'static str {
    // Первые слова: дальше стоит имя программы, а оно менялось.
    const PAGE: [&str; 2] = ["# Настройки TorrBoost. Все", "# Настройки TorrServer Boost."]; // файл, созданный страницей: 3.3.0 и раньше
    let head = |t: &str| t.split(' ').take(4).collect::<Vec<_>>().join(" ");
    for end in ["", ".last", ".bak"] {
        let was = std::fs::read(dir.join(format!("{}{end}", ts_conf::NAME))).unwrap_or_default();
        let was = head(&String::from_utf8_lossy(&was[..was.len().min(200)]));
        if let Some((_, s)) = SAMPLES.iter().find(|(l, s)| head(s) == was || *l == "ru" && PAGE.contains(&&was[..])) {
            return s;
        }
    }
    SAMPLES.iter().find(|(l, _)| *l == lang).unwrap_or(&SAMPLES[0]).1
}

fn run() -> Result<(), String> {
    let mut a = args().map_err(|e| help::say(&e))?;
    // Двойной щелчок ключей не передаёт. Значок Windows сперва прячет, поэтому показываем и страницу.
    if a.tray.is_none() && std::env::args_os().len() == 1 && ts_sys::tray::clicked() {
        (a.tray, a.ui) = (Some(true), true);
    }
    if a.trial {
        (a.tray, a.ui) = (Some(false), false);
        update::trying();
    }
    let dir = Path::new(&a.path);
    if a.reset {
        ts_conf::reset_files(dir, sample(dir, help::language())).map_err(|e| help::say(&format!("настройки не сброшены: {e}")))?;
        let done = format!(
            "Настройки в {} сброшены до обычных, пароли тоже. Прежние файлы лежат рядом с окончанием .bak. Работающий сервер перезапустите; логины в accs.db не тронуты.",
            dir.display()
        );
        println!("{}", help::say(&done));
        return Ok(());
    }
    if !a.trial {
        swap::unfinished(dir);
    }
    let (tx, exit) = channel();
    if let Some(n) = ts_sys::raise_file_limit().filter(|n| *n < FILES_FEW) {
        ts_sys::log!(
            "Система разрешает серверу только {n} открытых файлов и соединений: если открыть много раздач сразу, их не хватит (ulimit -n)"
        );
    }
    let signal = ts_sys::stop_signal().map_err(|e| format!("сигналы: {e}"))?;
    let mut icon = match a.tray {
        Some(true) => match tray::show(dir, a.flags.is_empty() && !a.stay, &tx) {
            Ok(None) => return Ok(()), // уже запущен, страницу откроет он
            Ok(i) => i,
            Err(e) => {
                log!("Значок не появился: {e}");
                None
            }
        },
        _ => None,
    };
    let shared = icon.as_ref().map(|i| i.shared.clone());
    let from_system = tx.clone();
    let stay = a.stay;
    std::thread::spawn(move || {
        for last in signal.iter() {
            if stay && !last {
                log!("Система просит остановиться, но задан ключ --dontkill: сервер останавливает только адрес /shutdown");
            } else {
                if let Some(s) = &shared {
                    s.leave();
                }
                if from_system.send(Exit::Stop).is_err() {
                    return;
                }
            }
        }
    });
    let (mut restarted, mut first) = (false, true);
    loop {
        let mut end = serve(&a, &tx, &exit, first, icon.as_ref());
        // Перезапуск попросили в тот же миг, что и обновление: оно включает и его.
        if end == Ok(Exit::Restart) && update::is_ready() {
            end = Ok(Exit::Update);
        }
        if end == Ok(Exit::Stop) {
            update::cancel();
        }
        match end {
            Ok(Exit::Tried) => {
                ts_sys::log::flush(Duration::from_secs(2));
                std::process::exit(swap::PASSED.into());
            }
            Ok(Exit::Update) => {
                let tray = icon.is_some();
                if swap::run(dir, &a.flags, &exit, tray, || drop(icon.take())) {
                    return Ok(());
                }
                restarted = false;
            }
            Ok(Exit::Stop) if icon.as_ref().is_some_and(|i| i.wait(&exit)) => restarted = false,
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

/// Раздел `[log]`. Файл не открылся — журнал остаётся на экране, сервер работает. `spare` — куда писать, если файл
/// не задан, а экрана нет.
fn open_log(v: &ts_conf::Values, spare: Option<&Path>) {
    let path = |k: &str| Some(Path::new(v.text(k))).filter(|p| !p.as_os_str().is_empty());
    let (file, requests) = (path("log.file"), path("log.requests"));
    let file = file.or(spare);
    if let Some(p) = file.filter(|_| !ts_sys::log::in_file()) {
        log!("Журнал — в файле {}", p.display());
    }
    ts_sys::log::set_debug(v.yes("log.debug"));
    let open = |file| ts_sys::log::open(file, requests, v.num("log.max_size") as u64);
    let bad = open(file);
    if spare.is_some() && !ts_sys::log::in_file() {
        open(spare); // свой файл не открылся, а без экрана пропала бы и причина
    }
    bad.iter().for_each(|e| log!("{e}"));
}

/// Адрес страницы для браузера этого компьютера. `closed` — обычный порт закрыт, остался HTTPS.
fn page_url(v: &ts_conf::Values, ips: &[IpAddr], port: u16, closed: bool) -> String {
    let ip = ips.iter().find(|ip| !ip.is_unspecified()).map_or("127.0.0.1".into(), |ip| match ip {
        IpAddr::V6(ip) => format!("[{ip}]"),
        ip => ip.to_string(),
    });
    match v.module_set("https").get("port").filter(|p| !p.is_empty()) {
        Some(p) if closed => format!("https://{ip}:{p}/"),
        None if closed => format!("https://{ip}:8091/"),
        _ => format!("http://{ip}:{port}/"),
    }
}

/// Адреса, к которому человек привязал качалку, у машины нет.
const NO_ADDRESS: &str = "ОШИБКА: адреса из [network] listen сейчас нет у этого компьютера (не поднят VPN?). \
     Чтобы не качать мимо него, качалка выключена; когда адрес появится, сервер перезапустится сам";

/// Адрес, без которого качать нельзя.
fn bound(set: &ts_contract::Settings) -> Option<IpAddr> {
    set.listen.map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

fn there_is(ip: IpAddr) -> bool {
    ts_sys::listen((ip, 0).into()).is_ok()
}

/// Запускает качалку. Негодные папка кэша или порт пиров не должны оставлять без сервера и без страницы, где
/// их правят: меняем то, что не годится, и только это. Адрес не меняем никогда: его
/// задают ради VPN.
fn launch(set: &ts_contract::Settings, dir: &Path) -> ts_contract::Result<Arc<dyn ts_contract::Engine>> {
    use ts_contract::Error::{Io, Unsupported};
    let mut set = set.clone();
    let mut why = match ts_engine::start(&set) {
        Err(Io(e)) => e,
        r => return r,
    };
    if bound(&set).is_some_and(|ip| !there_is(ip)) {
        return Err(Unsupported(NO_ADDRESS));
    }
    if let Some(Err(e)) = set.cache_dir.as_ref().map(std::fs::create_dir_all) {
        // Кэш с диска в память не переносим: размер мог быть задан под диск.
        ts_sys::log!("ОШИБКА: папка кэша не годится ({e}); берём обычную");
        set.cache_dir = Some(dir.join("cache"));
        why = match ts_engine::start(&set) {
            Err(Io(e)) => e,
            r => return r,
        };
    }
    ts_sys::log!("ОШИБКА: порт для пиров не открылся ({why}); берём любой свободный, адрес и папка кэша прежние");
    set.port = 0;
    set.listen.iter_mut().for_each(|a| a.set_port(0));
    ts_engine::start(&set).map_err(|e| match e {
        Io(_) if bound(&set).is_some_and(|ip| !there_is(ip)) => Unsupported(NO_ADDRESS), // пропал только что
        e => e,
    })
}

/// Одна жизнь сервера: от чтения настроек до остановки.
fn serve(a: &Args, tx: &Sender<Exit>, exit: &Receiver<Exit>, first: bool, icon: Option<&tray::Icon>) -> Result<Exit, String> {
    let dir = Path::new(&a.path);
    let (conf, notes) = ts_conf::Config::open(dir, &a.flags).map_err(|e| help::say(&e))?;
    if a.trial
        && let Some(why) = swap::refusal(&conf)
    {
        // Мимо журнала: прежняя версия ждёт причину последней строкой и покажет её целиком.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("{why}\n").as_bytes());
        std::process::exit(swap::REFUSED.into());
    }
    let v = conf.now();
    let spare = icon.map(|_| dir.join("torrserver.log"));
    open_log(&v, spare.as_deref());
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
        return Err(help::say(&format!("{key}: нужен ещё ключ --ssl, без него HTTPS выключен")));
    }
    // С `only` обычный порт не открываем ни на миг: в очередь на нём уже мог бы встать чей-то пароль.
    let closed = v.module("https")
        && v.module_set("https").get("only").is_some_and(|o| !o.trim().is_empty() && ts_conf::yes_no(o.trim()) != Ok(false));
    // Порты раньше качалки: занятый порт — самая частая причина не запуститься.
    // После перезапуска система отпускает прежний порт не сразу.
    let until = Instant::now() + if first && std::env::var_os(swap::AFTER).is_none() { Duration::ZERO } else { PORT_WAIT };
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
    if let Some(n) = conf.refill(sample(dir, help::language())) {
        log!("{n}");
    }
    let set = settings::engine(&v, port);
    ts_names::configure(&set.dns);
    // Адрес, которого ждём, чтобы включить качалку.
    let mut waits = None;
    let engine = match launch(&set, dir) {
        Ok(e) => Some(e),
        Err(ts_contract::Error::Unsupported(NO_ADDRESS)) => {
            log!("{NO_ADDRESS}");
            waits = bound(&set);
            None
        }
        Err(ts_contract::Error::Unsupported(why)) => {
            ts_sys::log!("{why}: раздачи открываться не будут");
            None
        }
        Err(e) => return Err(format!("качалка не запустилась: {e}")),
    };
    if let Some(n) = settings::over_disk(&set) {
        log!("{n}");
    }
    let app = app::App::new(engine.clone(), conf, guard, dir, port, tx.clone());
    if waits.is_some() {
        let _ = app.no_engine.set(NO_ADDRESS);
    }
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
        let url = page_url(&v, &ips, port, closed);
        if first {
            log!("Инструкция ко всем настройкам: {url}manual.ru.md или вкладка «Инструкции» на странице; для ИИ-помощника: {url}llms.txt");
        }
        if let Some(i) = icon {
            i.works(url.clone());
        }
        if first
            && a.ui
            && let Err(e) = ts_sys::open_page(&url)
        {
            log!("Браузер не открылся ({e}), адрес страницы: {url}");
        }
        let mut told = None;
        let trial = Instant::now() + swap::TRIAL_TIME;
        end = loop {
            // Проба кончается по часам: просьбы открыть или закрыть порт её не продлевают и не обрывают.
            let left = trial.saturating_duration_since(Instant::now());
            if a.trial && left.is_zero() {
                break Ok(Exit::Tried);
            }
            match exit.recv_timeout(if a.trial { left } else { CONF_EVERY }) {
                Ok(Exit::Ports) => {
                    plain_port(&app, &ips, port, &mut servers, &mut told);
                    if let Some(i) = icon {
                        i.works(page_url(&app.conf.now(), &ips, port, !app.plain_open()));
                    }
                }
                Ok(e) => break Ok(e),
                Err(RecvTimeoutError::Timeout) if a.trial => {}
                Err(RecvTimeoutError::Timeout) => {
                    app.poll_conf();
                    // И по часам: порт мог не открыться, а HTTPS — закончиться позже, чем сменились настройки.
                    plain_port(&app, &ips, port, &mut servers, &mut told);
                    if waits.is_some_and(there_is) {
                        log!("Адрес из [network] listen появился, перезапускаюсь, чтобы включить качалку");
                        // Папка закрыта от записи — не повод остаться без качалки до ручного перезапуска.
                        if let Err(e) = app.conf.keep_good() {
                            log!("ОШИБКА: прежние настройки не сохранить: {e}");
                            ts_conf::forget_good(dir);
                        }
                        break Ok(Exit::Restart);
                    }
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        ts_sys::log!("останавливаюсь");
    }
    if let Some(i) = icon {
        i.busy();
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
    if update::is_ready() {
        swap::remember(app.conf.working());
    }
    // Вторая такая же просьба, пока останавливались, — та же самая.
    if exit.try_iter().any(|e| e == Exit::Stop) { Ok(Exit::Stop) } else { end }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Качалка не запустилась с тем, что задано: меняем только негодное, остальное как просили.
    #[test]
    fn spare_start_changes_only_the_bad() {
        use ts_contract::Error::Unsupported;
        let dir = &std::env::temp_dir().join(format!("ts-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("файл"), "").unwrap();
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy = taken.local_addr().unwrap();
        let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (own, usual) = (dir.join("свой"), dir.join("cache"));
        let quiet = ts_contract::Settings { dht: false, lpd: false, upnp: false, ..Default::default() };
        let set = |listen, cache: &Path| ts_contract::Settings { listen: Some(listen), cache_dir: Some(cache.into()), ..quiet.clone() };

        // порт занят: порт другой, а адрес и папка прежние
        let e = launch(&set(busy, &own), dir).unwrap();
        assert!(e.port() != busy.port() && own.is_dir() && !usual.exists());
        let other = |ip| TcpListener::bind((IpAddr::from(ip), e.port()));
        assert!(other([127, 0, 0, 1]).is_err() && other([127, 0, 0, 2]).is_ok(), "качалка слушает не только свой адрес");
        e.stop();
        // папка негодная: порт прежний
        let e = launch(&set(free, &dir.join("файл/кэш")), dir).unwrap();
        assert!(e.port() == free.port() && usual.is_dir());
        e.stop();
        // адреса нет: мимо него не качаем
        let away = "192.0.2.1:0".parse().unwrap();
        for cache in [&own, &dir.join("файл/кэш")] {
            assert!(matches!(launch(&set(away, cache), dir), Err(Unsupported(_))));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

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

#[cfg(test)]
mod key_tests {
    use super::*;

    /// Кто начинал с русского образца, получит русский и дальше, хотя бы система и говорила по-английски.
    #[test]
    fn sample_keeps_the_language() {
        let dir = std::env::temp_dir().join(format!("ts-sample-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [(_, en), (_, ru)] = SAMPLES;
        assert!(en != ru && [("en", en), ("de", en), ("ru", ru)].iter().all(|(l, s)| sample(&dir, l) == *s));
        let put = |end: &str, text: &str| std::fs::write(dir.join(format!("{}{end}", ts_conf::NAME)), text).unwrap();
        put("", "[server]\nport = 1\n");
        assert_eq!((sample(&dir, "en"), sample(&dir, "ru")), (en, ru), "свой файл о языке не говорит");
        put("", "# torrserver.conf — настройки TorrServer Boost. Лежит в папке настроек\n[server]\nport = 1\n");
        assert_eq!(sample(&dir, "en"), ru);
        put("", "# Настройки TorrBoost. Все строки с пояснениями — в torrserver.conf.example.\n");
        assert_eq!(sample(&dir, "en"), ru, "создан страницей");
        put("", "# Настройки TorrServer Boost. Все строки с пояснениями — в torrserver.conf.example.\n");
        assert_eq!(sample(&dir, "en"), ru, "создан страницей в 3.2.0");
        put("", en);
        assert_eq!(sample(&dir, "ru"), en);
        put("", "");
        put(".bak", ru);
        assert_eq!(sample(&dir, "en"), ru, "пустой, но прежний был русским");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn answers_to_options_are_translated() {
        for (ru, en) in [
            ("незнакомый ключ --prot", "unknown option --prot"),
            ("--port: нужно значение", "--port: a value is needed"),
            ("--maxsize: нужно число байт", "--maxsize: a number of bytes is needed"),
            ("--ssl: нужно yes или no", "--ssl: use yes or no"),
            ("ключ запуска для server.port: нужно число от 1 до 65535", "launch option for server.port: use a number from 1 to 65535"),
            (
                "--https-only: нужен ещё ключ --ssl, без него HTTPS выключен",
                "--https-only: the --ssl option is needed too, without it HTTPS is off",
            ),
            (
                "настройки не сброшены: здесь нет файлов настроек, укажите папку ключом --path",
                "the settings were not reset: there are no settings files here, name the folder with the --path option",
            ),
        ] {
            assert_eq!(ts_lang::error("en", ru), en);
        }
        let done = "Настройки в /дом сброшены до обычных, пароли тоже. Прежние файлы лежат рядом с окончанием .bak. Работающий сервер перезапустите; логины в accs.db не тронуты.";
        assert!(ts_lang::error("en", done).starts_with("The settings in /дом are back to defaults, passwords too."));
    }
}
