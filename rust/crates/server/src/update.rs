//! `/update` — кнопка «Обновить»: узнать о новом выпуске, скачать его, проверить подпись и сумму. Замену файла и возврат
//! прежнего делает `swap.rs`. В интернет за новой версией сервер ходит, только когда нажали кнопку (решение владельца).
//!
//! Чему верим: списку `SHA256SUMS`, подписанному нашим ключом. Номер версии берём из имён в этом же списке, поэтому
//! подменить нельзя ни файл, ни номер, а прошлый выпуск, выданный за новый, не подойдёт по номеру.

use crate::app::{App, Fields, error, json};
use crate::guard::danger;
use crate::settings::json_only;
use crate::version::VERSION;
use crate::{Exit, log, swap};
use aws_lc_rs::{digest, signature};
use serde_json::{Value, json as js};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use ts_client::{Ask, Socks};
use ts_http::{Request, Response};
use ts_sys::Seat;

/// Страница выпусков и открытые ключи: готовит `build.rs`.
const SITE: &str = env!("UPDATE_SITE");
const KEYS: &str = env!("UPDATE_KEYS");
/// Список сумм и подпись к нему.
const LIST_MAX: usize = 64 << 10;
/// Архив выпуска и то, что в нём: сейчас 8 и 20 МБ.
const FILE_MAX: usize = 64 << 20;
const OPEN_MAX: usize = 256 << 20;
/// Столько секунд подряд никто не должен смотреть: на перемотке плеер закрывает соединение и открывает новое.
const QUIET: u32 = 10;
const FILE_TIME: Duration = Duration::from_secs(30 * 60);

/// Что происходит с обновлением. Живёт дольше `App`: после неудачной замены сервер запускается заново в том же процессе.
#[derive(Clone, Debug, PartialEq)]
enum Now {
    Idle,
    /// Качаем: сколько есть и сколько всего (0 — неизвестно).
    Loading(u64, u64),
    /// Всё готово, ждём, пока досмотрят.
    Waiting,
    /// Останавливаемся, пробуем новую, меняем.
    Trying,
    Failed(String),
}

static NOW: Mutex<Now> = Mutex::new(Now::Idle);
/// Не ждать конца просмотра.
static HURRY: AtomicBool = AtomicBool::new(false);
/// Проверенная программа, которая лежит рядом и ждёт замены.
static READY: Mutex<Option<swap::New>> = Mutex::new(None);

fn now() -> MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(|e| e.into_inner())
}

/// На какую версию меняемся.
static TARGET: Mutex<String> = Mutex::new(String::new());

fn aim(version: &str) {
    *TARGET.lock().unwrap_or_else(|e| e.into_inner()) = version.into();
}

/// Сервер остановили раньше, чем началась замена: о готовой версии забываем.
pub fn cancel() {
    if let Some(new) = take_ready() {
        new.drop_file();
        *now() = Now::Idle;
    }
}

/// Эта программа — пробный запуск: странице она отвечает «ещё обновляюсь».
pub fn trying() {
    aim(VERSION);
    *now() = Now::Trying;
}

/// Замена не удалась, работает прежняя версия.
pub fn failed(why: String) {
    log!("Обновление не удалось: {why}");
    *now() = Now::Failed(why);
}

pub fn take_ready() -> Option<swap::New> {
    READY.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Новая программа готова, и сервер уже останавливается ради неё.
pub fn is_ready() -> bool {
    READY.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

/// Выпуск, который можно поставить.
#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    file: String,
    sum: [u8; 32],
}

/// Как называется эта программа в выпуске.
fn target() -> Option<&'static str> {
    // Отдельной программы Mini в выпуске нет: только образ и приложение для Android.
    if !cfg!(feature = "full") {
        return None;
    }
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("linux-amd64.tar.gz"),
        ("linux", "aarch64") => Some("linux-arm64.tar.gz"),
        ("linux", "arm") => Some("linux-armv7.tar.gz"),
        ("windows", "x86_64") => Some("windows-amd64.zip"),
        ("android", "aarch64") => Some("android-arm64.tar.gz"),
        _ => None,
    }
}

fn numbers(v: &str) -> Option<[u32; 3]> {
    let mut it = v.split('.').map(|n| if n.len() < 7 && n.bytes().all(|b| b.is_ascii_digit()) { n.parse().ok() } else { None });
    let three = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(three)
}

/// Новее ли `v`. Рабочая сборка `3.2.0-dev` старше выпуска 3.2.0.
fn newer(v: &str, whole: &str) -> bool {
    let number = whole.split('-').next().unwrap_or("");
    match (numbers(v), numbers(number)) {
        (Some(v), Some(own)) => v > own || v == own && whole != number,
        _ => false,
    }
}

fn hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.trim();
    if s.len() != N * 2 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Подписан ли `text` хоть одним из наших ключей. В файле подписи по строке на ключ: так ключ можно сменить, подписав
/// выпуск и старым, и новым.
fn signed(text: &[u8], sig: &str, keys: &str) -> bool {
    let keys: Vec<[u8; 32]> = keys.split_whitespace().filter_map(hex).collect();
    sig.lines()
        .take(8)
        .filter_map(hex::<64>)
        .any(|s| keys.iter().any(|k| signature::UnparsedPublicKey::new(&signature::ED25519, k).verify(text, &s).is_ok()))
}

/// С чего начинаются имена файлов выпуска: новое имя и прежнее. Выпуски пока выходят с прежним, 3.2.0 знает только его.
const FILES: [&str; 2] = ["torrboost", "torrserver-boost"];

/// Начало имён и номер выпуска — по архиву исходников: он есть всегда.
fn version_of(sums: &str) -> Option<(&'static str, String)> {
    let names = || sums.lines().filter_map(|l| l.split_whitespace().nth(1)).map(|n| n.trim_start_matches('*'));
    FILES.into_iter().find_map(|ours| {
        names().find_map(|n| {
            let v = n.strip_prefix(ours)?.strip_prefix('-')?.strip_suffix("-source.tar.gz")?;
            numbers(v).map(|_| (ours, v.to_string()))
        })
    })
}

/// Готовый образ Docker: сюда его выкладывает `docker/publish.sh`.
const IMAGE: &str = if cfg!(feature = "full") { "ghcr.io/rustynail1355/torrboost" } else { "ghcr.io/rustynail1355/torrboost-mini" };

fn pick(sums: &str, ours: &str, version: &str, target: &str) -> Option<Release> {
    let file = format!("{ours}-{version}-{target}");
    let mut found = sums.lines().filter_map(|l| {
        let (sum, name) = l.split_once(char::is_whitespace)?;
        (name.trim_start_matches([' ', '*']) == file).then(|| hex(sum))?
    });
    let sum = found.next()?;
    found.next().is_none().then_some(Release { version: version.into(), file, sum })
}

/// Как выходить в интернет: напрямую или через прокси, если через него велено пускать всё.
fn way(app: &App) -> Result<Option<Socks>, String> {
    match app.engine_set().proxy.filter(|p| p.mode == ts_contract::ProxyMode::All) {
        None => Ok(None),
        Some(p) => Socks::new(&p.url)
            .map(Some)
            .ok_or("в настройках «всё через прокси», а через такой прокси обновление скачать нельзя: нужен socks5".into()),
    }
}

fn get(url: &str, max: usize, time: Duration, socks: Option<&Socks>, seen: impl Fn(u64, u64)) -> Result<Vec<u8>, String> {
    let ask = Ask { time, socks, ..Ask::get(url) };
    let mut r = ts_client::send(&ask, Box::new(|| false)).map_err(|e| format!("GitHub не ответил: {e}"))?;
    if r.code != 200 {
        return Err(if r.code == 404 {
            "на странице выпусков нет нужного файла".into()
        } else {
            format!("GitHub ответил {} {}", r.code, r.reason)
        });
    }
    let all = r.header("Content-Length").and_then(|l| l.parse().ok()).unwrap_or(0);
    let (mut out, mut part) = (vec![], vec![0; 64 << 10]);
    loop {
        match r.body.read(&mut part).map_err(|e| format!("закачка оборвалась: {e}"))? {
            0 => return Ok(out),
            n => out.extend_from_slice(&part[..n]),
        }
        if out.len() > max {
            return Err("файл больше, чем бывает".into());
        }
        seen(out.len() as u64, all);
    }
}

/// Спрашивает о последнем выпуске. Возвращает начало имён файлов, номер и проверенный список сумм.
fn ask(socks: Option<&Socks>) -> Result<(&'static str, String, String), String> {
    // Отказ от подписи — только явным словом в update-keys.txt, а не пустым списком.
    let unsigned = KEYS == "unsigned";
    if !unsigned && !KEYS.split_whitespace().any(|k| hex::<32>(k).is_some()) {
        return Err("в этой сборке нет ключа, которым проверяют подпись, поэтому обновить себя она не может".into());
    }
    let list = |name: &str| {
        let b = get(&format!("{SITE}/latest/download/{name}"), LIST_MAX, Duration::from_secs(60), socks, |_, _| {})?;
        String::from_utf8(b).map_err(|_| format!("{name} испорчен"))
    };
    let sums = list("SHA256SUMS")?;
    if !unsigned && !signed(sums.as_bytes(), &list("SHA256SUMS.sig")?, KEYS) {
        return Err("подпись выпуска не сходится: файлы на GitHub не от автора программы или испорчены. Ничего не менял".into());
    }
    let (ours, v) = version_of(&sums).ok_or("в выпуске не указан номер версии")?;
    Ok((ours, v, sums))
}

/// Скачивает выпуск, проверяет и кладёт программу рядом с нынешней.
fn load(r: &Release, exe: PathBuf, socks: Option<&Socks>) -> Result<swap::New, String> {
    let show = |got, all| *now() = Now::Loading(got, all);
    // По номеру, а не «последний»: пока качали список, мог выйти следующий.
    let data = get(&format!("{SITE}/download/v{}/{}", r.version, r.file), FILE_MAX, FILE_TIME, socks, show)?;
    if digest::digest(&digest::SHA256, &data).as_ref() != r.sum {
        return Err("скачанный файл не совпал с подписанной суммой. Ничего не менял".into());
    }
    let dir = r.file.trim_end_matches(".tar.gz").trim_end_matches(".zip");
    let program = if r.file.ends_with(".zip") {
        crate::unpack::zip(&data, &format!("{dir}/torrserver.exe"), OPEN_MAX)
    } else {
        crate::unpack::tar_gz(&data, &format!("{dir}/torrserver"), OPEN_MAX)
    };
    swap::New::put(exe, &r.version, &program.ok_or("в архиве выпуска нет программы")?)
}

/// Ждёт, пока досмотрят, и просит сервер уступить место новой версии.
fn replace(app: Weak<App>, new: swap::New) -> Result<(), String> {
    *now() = Now::Waiting;
    let mut quiet = 0;
    loop {
        let Some(app) = app.upgrade() else {
            new.drop_file();
            return Err("сервер перезапустили, пока он ждал конца просмотра; нажмите «Обновить» ещё раз".into());
        };
        quiet = if app.lib.playing(Instant::now()) { 0 } else { quiet + 1 };
        if HURRY.load(Relaxed) || quiet > QUIET {
            log!("Ставлю версию {}", new.version);
            *READY.lock().unwrap_or_else(|e| e.into_inner()) = Some(new);
            *now() = Now::Trying;
            app.exit(Exit::Update);
            return Ok(());
        }
        drop(app);
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Может ли программа заменить сама себя, а если нет — что делать человеку. Слова лежат в странице.
fn how(exe: &std::path::Path) -> &'static str {
    match ts_sys::seat(exe) {
        Seat::Container => "docker",
        Seat::App => "android",
        Seat::Script => "script",
        Seat::Closed => "closed",
        Seat::Free if target().is_none() => "own",
        Seat::Free => "self",
    }
}

fn answer(more: Value) -> Response {
    let exe = std::env::current_exe().unwrap_or_default();
    let arch = if std::env::consts::ARCH == "aarch64" { "arm64" } else { "amd64" };
    let mut state = match &*now() {
        Now::Idle => js!({ "state": "idle" }),
        Now::Loading(got, all) => js!({ "state": "loading", "got": got, "all": all }),
        Now::Waiting => js!({ "state": "waiting" }),
        Now::Trying => js!({ "state": "trying" }),
        Now::Failed(why) => js!({ "state": "failed", "why": why }),
    };
    // Страницу могли открыть заново посреди обновления.
    if state["state"] != "idle" {
        state["latest"] = TARGET.lock().unwrap_or_else(|e| e.into_inner()).clone().into();
        state["newer"] = true.into();
    }
    let mut v = js!({
        "version": VERSION, "how": how(&exe), "arch": arch, "site": SITE, "file": exe.to_string_lossy(),
        "image": IMAGE,
    });
    let all = v.as_object_mut().unwrap();
    for part in [state, more] {
        all.extend(part.as_object().cloned().unwrap_or_default());
    }
    json(&v).with("Cache-Control", "no-store")
}

/// `GET` — что происходит, без выхода в интернет. `POST {"action": "check"}` — спросить о новой версии,
/// `{"action": "install", "version": "3.2.0"}` — поставить её, `{"action": "now"}` — не ждать конца просмотра.
pub fn update(app: &App, r: &mut Request) -> Result<Response, Response> {
    danger(r)?;
    if r.method != "POST" {
        return Ok(answer(js!({})));
    }
    json_only(r)?;
    let q = Fields::read(r)?;
    let action = q.text("action")?;
    /// Спрашиваем по одному: вторая вкладка подождёт первую.
    static TURN: Mutex<()> = Mutex::new(());
    match action.as_str() {
        "now" => {
            HURRY.store(true, Relaxed);
            return Ok(answer(js!({})));
        }
        "check" | "install" => {}
        _ => return Err(error(400, "нужно action: check, install или now")),
    }
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(*now(), Now::Loading(..) | Now::Waiting | Now::Trying) {
        return Err(error(409, "обновление уже идёт"));
    }
    let socks = way(app).map_err(|e| error(409, &e))?;
    let exe = std::env::current_exe().map_err(|e| error(500, &e.to_string()))?;
    if action == "install" {
        if app.conf.read_only() {
            return Err(error(403, "сервер запущен только для чтения"));
        }
        if how(&exe) != "self" {
            return Err(error(409, "здесь сервер не может заменить себя сам"));
        }
    }
    let (ours, version, sums) = ask(socks.as_ref()).map_err(|e| error(502, &e))?;
    let fresh = newer(&version, VERSION);
    if action == "check" {
        *now() = Now::Idle;
        return Ok(answer(js!({ "latest": version, "newer": fresh })));
    }
    if !fresh || q.text("version")? != version {
        return Err(error(409, "на GitHub уже другая версия, проверьте ещё раз"));
    }
    let release =
        target().and_then(|t| pick(&sums, ours, &version, t)).ok_or_else(|| error(502, "в выпуске нет программы для этой системы"))?;
    HURRY.store(false, Relaxed);
    aim(&version);
    *now() = Now::Loading(0, 0);
    log!("Обновление с {VERSION} до {version}: скачиваю {}", release.file);
    let app = app.weak();
    let work = move || {
        if let Err(e) = load(&release, exe, socks.as_ref()).and_then(|new| replace(app, new)) {
            failed(e);
        }
    };
    std::thread::Builder::new().name("update".into()).spawn(work).map_err(|e| {
        *now() = Now::Idle;
        error(500, &e.to_string())
    })?;
    Ok(answer(js!({})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};

    fn text(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn only_newer() {
        for (v, want) in [
            ("3.2.0", true),
            ("3.1.1", true),
            ("10.0.0", true),
            ("3.1.0", false),
            ("3.0.9", false),
            ("3.2", false),
            ("3.2.0-dev", false),
            ("+3.2.0", false),
            ("", false),
        ] {
            assert_eq!(newer(v, "3.1.0"), want, "{v}");
        }
        assert!(newer("3.1.0", "3.1.0-dev+749b98a8"), "рабочая сборка старше выпуска с тем же номером");
    }

    #[test]
    fn signature_of_ours() {
        let pair = |n: u8| Ed25519KeyPair::from_seed_unchecked(&[n; 32]).unwrap();
        let (old, new, alien) = (pair(1), pair(2), pair(3));
        let keys = format!("{} {}", text(old.public_key().as_ref()), text(new.public_key().as_ref()));
        let sums = b"abc  file\n";
        let by = |p: &Ed25519KeyPair| text(p.sign(sums).as_ref()) + "\n";
        assert!(signed(sums, &by(&old), &keys) && signed(sums, &by(&new), &keys));
        assert!(signed(sums, &(by(&alien) + &by(&new)), &keys), "подписи разных ключей лежат рядом");
        assert!(!signed(sums, &by(&alien), &keys), "чужой ключ");
        assert!(!signed(b"abd  file\n", &by(&old), &keys), "список изменён");
        assert!(!signed(sums, "", &keys) && !signed(sums, "щщ\n00", &keys) && !signed(sums, &by(&old), ""));
    }

    #[test]
    fn finds_the_file() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let sums = format!(
            "{b}  install.sh\n{b}  torrserver-boost-3.2.0-docker-amd64.tar.gz\n{a}  torrserver-boost-3.2.0-linux-amd64.tar.gz\n{b} *torrserver-boost-3.2.0-windows-amd64.zip\n{b}  torrserver-boost-3.2.0-source.tar.gz\n"
        );
        let old = "torrserver-boost";
        assert_eq!(version_of(&sums), Some((old, "3.2.0".into())));
        let r = pick(&sums, old, "3.2.0", "linux-amd64.tar.gz").unwrap();
        assert_eq!((r.file.as_str(), r.sum), ("torrserver-boost-3.2.0-linux-amd64.tar.gz", [0xaa; 32]));
        assert_eq!(pick(&sums, old, "3.2.0", "windows-amd64.zip").unwrap().sum, [0xbb; 32]);
        assert!(pick(&sums, old, "3.2.0", "linux-arm64.tar.gz").is_none() && pick(&sums, old, "3.1.0", "linux-amd64.tar.gz").is_none());
        assert!(pick(&(sums.clone() + &sums), old, "3.2.0", "linux-amd64.tar.gz").is_none(), "две строки об одном файле");
        assert!(version_of("x  torrserver-boost-3.2.0-dev-source.tar.gz\n").is_none() && version_of("").is_none());
        // Выпуск с новыми именами, один или рядом с прежними.
        let new = sums.replace(old, "torrboost");
        for all in [new.clone(), sums + &new] {
            assert_eq!(version_of(&all), Some(("torrboost", "3.2.0".into())));
            let r = pick(&all, "torrboost", "3.2.0", "linux-amd64.tar.gz").unwrap();
            assert_eq!((r.file.as_str(), r.sum), ("torrboost-3.2.0-linux-amd64.tar.gz", [0xaa; 32]));
        }
    }
}
