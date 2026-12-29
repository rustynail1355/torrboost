//! Проверки перенесены из `server/settings/*_test.go`: одни и те же файлы должны значить то же самое.

use super::*;
use std::collections::BTreeMap;
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use ts_contract::Until;

struct Page {
    dir: PathBuf,
    c: Config,
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Page {
    fn text(&self) -> String {
        fs::read_to_string(self.dir.join(NAME)).unwrap()
    }
    fn save(&self, set: &[(&str, &str)]) -> Apply {
        let ch = self.c.prepare(&map(set)).unwrap();
        let apply = ch.apply;
        self.c.commit(ch).unwrap();
        apply
    }
    fn bad(&self, set: &[(&str, &str)]) -> BTreeMap<String, String> {
        match self.c.prepare(&map(set)) {
            Err(Refused::Bad(b)) => b,
            other => panic!("принято: {set:?} {other:?}"),
        }
    }
    fn item(&self, key: &str) -> Item {
        self.c.items().into_iter().find(|i| i.key == key).unwrap()
    }
    fn again(&mut self) {
        self.c = Config::open_with(&self.dir, &[], None).unwrap().0;
    }
    fn saved(&self) -> Value {
        serde_json::from_slice::<Value>(&fs::read(self.dir.join("settings.json")).unwrap()).unwrap()["BitTorr"].clone()
    }
}

fn map(set: &[(&str, &str)]) -> BTreeMap<String, String> {
    set.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn folder() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("ts-conf-{}-{}", std::process::id(), N.fetch_add(1, Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Сервер, запущенный с таким файлом; пусто — файла нет.
fn page(file: &str) -> Page {
    page_with(file, &[], None)
}

fn page_with(file: &str, flags: &[(&str, String)], ram: Option<u64>) -> Page {
    let dir = folder();
    if !file.is_empty() {
        fs::write(dir.join(NAME), file).unwrap();
    }
    let c = Config::open_with(&dir, flags, ram).unwrap().0;
    Page { dir, c }
}

/// Полный путь в той системе, где идёт проверка.
fn full(p: &str) -> String {
    std::env::temp_dir().join(p).display().to_string()
}

fn problems(text: &str) -> String {
    Conf::parse(text).problems.iter().map(|p| p.to_string() + "\n").collect()
}

const EXAMPLE: &str = include_str!("../../../torrserver.conf.example");

/// Образец с включёнными строками: каждая обычная.
fn switched_on() -> String {
    let on = |l: &str| match l.strip_prefix('#') {
        Some(r) if r.starts_with(|c: char| c.is_ascii_lowercase()) => r.to_string(),
        _ => l.to_string(),
    };
    EXAMPLE.lines().map(|l| on(l) + "\n").collect()
}

#[test]
fn example_has_every_key() {
    let c = Conf::parse(&switched_on());
    assert_eq!(c.problems, []);
    for (i, k) in KEYS.iter().enumerate() {
        let l = c.set[i].as_ref().unwrap_or_else(|| panic!("в образце нет {}", k.name));
        assert_eq!(l.text, k.def, "{}", k.name);
    }
    for m in keys::MODULES {
        assert_eq!(c.modules.get(m.id), Some(&m.default), "{}", m.id);
        for (key, _) in m.keys {
            assert!(c.module_sets[m.id].contains_key(*key), "{}.{key}", m.id);
        }
    }
    assert_eq!(c.rules.len(), 3);
    assert_eq!(problems(EXAMPLE), "");
}

#[test]
fn defaults_everywhere_the_same() {
    // В договоре с качалкой, в таблице, в образце и у TorrServer.
    let p = page("");
    let e = p.c.now().engine();
    let want = ts_contract::Settings {
        peers_file: Some(p.dir.join("peers.txt")),
        blocklist: Some(p.dir.join("blocklist")),
        default_trackers: e.default_trackers.clone(),
        ..Default::default()
    };
    assert_eq!(e, want);
    let text: String =
        switched_on().lines().filter(|l| !l.starts_with("until") && !l.starts_with("then")).map(|l| format!("{l}\n")).collect();
    let on = page(&text);
    assert_eq!(on.c.old(true), p.c.old(true));
    for it in p.c.items() {
        assert_eq!((&it.value, it.source, it.waiting), (&it.default, "default", false), "{}", it.key);
    }
}

#[test]
fn owner_file() {
    let dir = full("cache");
    let p = page(&format!(
        "[vars]\ninternet = 500 Mbit\n[speed]\nuntil 5 min  = 0.7 * internet   # быстро\nuntil 10 min = 0.5 * internet\nthen = 1.5 * bitrate\n\
         max = 0.7 * internet\nsmooth = 2 min\nupload = 50 Mbit\n[cache]\nplace = disk\npath = {dir}\nsize = 45 GB\nahead = 70%\n[cpu]\ncores = 2\n[peers]\nconnections = 50\nutp = yes\n"
    ));
    assert_eq!(p.c.problems(), [""; 0]);
    let (v, film) = (p.c.now(), 103e6 / 8.);
    let e = v.engine();
    let pace = e.pace.unwrap();
    for (r, want) in pace.rules.iter().zip([350e6 / 8., 250e6 / 8., 1.5 * film]) {
        assert!((r.speed.at(Some(film)).unwrap() - want).abs() < 1., "{r:?}");
    }
    assert_eq!(pace.rules[2].speed.at(None), None);
    assert_eq!(
        pace.rules.iter().map(|r| r.until).collect::<Vec<_>>(),
        [Until::Time(Duration::from_secs(300)), Until::Time(Duration::from_secs(600)), Until::Always]
    );
    assert_eq!((e.cache_dir, e.cache_size, e.read_ahead, e.connections), (Some(dir.into()), 48318382080, 70, 50));
    assert_eq!((e.down_limit, e.up_limit, v.num("cpu.cores")), (43750000, 6250000, 2.));
    let old = p.c.old(true);
    assert_eq!((&old["DownloadRateLimit"], &old["UploadRateLimit"]), (&42724.into(), &6103.into()));
}

#[test]
fn errors_named() {
    for (text, want) in [
        ("[cache]\nsise = 45 GB", "строка 2, [cache] sise: такой настройки нет"),
        ("[cach]", "неизвестный раздел"),
        ("size = 1 GB", "до первого раздела"),
        ("[cache]\nsize = 45", "нужно значение вида"),
        ("[cache]\nsize = 1 MB", "вне допустимых"),
        ("[cache]\nsize = 1 GB\nsize = 2 GB", "второй раз"),
        ("[cache]\nplace = usb", "ram, disk"),
        ("[cache]\nsize", "имя = значение"),
        ("[cpu]\ncores = 1.5", "целое"),
        ("[speed]\nuntil 5 min = 1 Mbit", "then"),
        ("[speed]\nuntil 5 min = 5 GB\nthen = 1 Mbit", "скорость"),
        ("[speed]\nuntil 5 min = 9 Mbit\nuntil 4 min = 8 Mbit", "по возрастанию"),
        ("[speed]\nthen = 9 Mbit\nuntil 4 min = 8 Mbit", "последней"),
        ("[speed]\nthen = 9 Mbit * (9 Mbit / bitrate)", "умножать на число"),
        ("[speed]\nmax = 2 * bitrate", "bitrate"),
        ("[vars]\nbitrate = 1 Mbit", "занято"),
        ("[peers]\nutp = maybe", "yes или no"),
        ("[modules]\nweb = 1", "[modules] web"),
        ("[modules]\nwbe = yes", "такого модуля нет"),
        ("[password]\nпароль = 1", "такой настройки нет"),
        ("[server]\nnames = http://tv.example.com", "имена через запятую"),
        ("[server]\nallow = ::ffff:10.0.0.0/104", "обычную подсеть"),
        ("[server]\nAllow = 192.168.500.0/24", "строка 2, [server] allow: адреса 192.168.500.0 не бывает: 500 больше 255"),
        ("[server]\nlisten = 10.0.0.1/24", "без маски"),
        ("[dlna]\nallow = 10.0.0.0/33", "строка 2, [dlna] allow: маска /33 невозможна"),
    ] {
        let got = problems(text);
        assert!(got.contains(want), "{text:?}: {got}");
    }
}

/// Любая ошибка в разделе [dlna] не даёт модулю запуститься: он узнаёт о ней из строки `error`.
#[test]
fn mistake_shuts_dlna() {
    for bad in ["allow = 192.168.1.20, тв", "alow = 192.168.1.20", "allow 192.168.1.20", "allow = all\nallow = 192.168.1.20"] {
        for text in [format!("[dlna]\n{bad}\n[modules]\ndlna = yes\n"), format!("[modules]\ndlna = yes\n[dlna]\n{bad}")] {
            let set = page(&text).c.now().module_set("dlna");
            assert!(set.get("error").is_some_and(|e| e.contains("строка")), "{text}: {set:?}");
        }
    }
    assert_eq!(page("[dlna]\nAllow = 192.168.1.20").c.now().module_set("dlna"), map(&[("allow", "192.168.1.20")]));
    let mut p = page("[typo]\n[dlna]\n[server]\nport = x\n[dlna]\nname = a\nallow = \"192.168.1.20, fd00::/8\" # тв\n[telegram]\nx = 1\n");
    assert_eq!(p.c.now().module_set("dlna"), map(&[("name", "a"), ("allow", "192.168.1.20, fd00::/8")]));
    // отмена показывает, кого пускали и кого пустит, а остальное в разделах модулей — нет
    let set = BTreeMap::from([("dlna".to_string(), map(&[("name", "b"), ("allow", "home")]))]);
    p.c.commit(p.c.prepare_modules(&set).unwrap()).unwrap();
    let lines: Vec<_> = p.c.undo_lines().into_iter().map(|l| (l.key, l.now, l.then)).collect();
    let line = |k: &str, a: &str, b: &str| (k.to_string(), a.to_string(), b.to_string());
    assert_eq!(lines, [line("dlna.name", "", ""), line("dlna.allow", "home", "\"192.168.1.20, fd00::/8\"")]);
    p.again();
    assert_eq!(p.c.now().module_set("dlna")["allow"], "home");
}

/// Решает первая буква, а непонятное в строке пароля включает пароль.
#[test]
fn yes_by_first_letter() {
    for (val, on, pass) in [
        ("y", true, true),
        ("Y", true, true),
        ("yess", true, true),
        ("yep", true, true),
        ("on", true, true),
        ("N", false, false),
        ("n", false, false),
        ("No", false, false),
        ("off", false, false),
        ("FALSE", false, false),
        ("Нет", false, false),
        // пароль выключают только точные слова
        ("nope", false, true),
        ("nikita85", false, true),
        ("none", false, true),
    ] {
        let p = page(&format!("[peers]\nupnp = {val}\n[modules]\ndlna = {val}\npassword = {val}\n"));
        let v = p.c.now();
        assert_eq!((v.yes("peers.upnp"), v.module("dlna"), v.module("password")), (on, on, pass), "{val}");
        assert_eq!(p.c.problems().len(), (on != pass) as usize, "{val}");
        assert!(page(&format!("[modul]\npassword = {val}\n")).c.now().module("password") == pass, "не в своём разделе: {val}");
    }
    for val in ["", "1", "0", "вкл", "\"yes\"", "ok"] {
        let p = page(&format!("[peers]\nupnp = {val}\n[modules]\nweb = {val}\ndlna = {val}\npassword = {val}\n"));
        let v = p.c.now();
        assert_eq!((v.yes("peers.upnp"), v.module("web"), v.module("dlna"), v.module("password")), (true, true, false, true), "{val}");
        let all = p.c.problems().join("\n");
        assert!(all.contains("[modules] password: нужно yes или no. Считаем, что пароль включён"), "{val}: {all}");
    }
    assert!(!page("").c.now().module("password"));
    // со страницы — обычные yes и no, а непонятное не принимается вовсе
    let mut p = page("[modules]\npassword = yess\n");
    p.c.commit(p.c.prepare(&map(&[("peers.upnp", "N"), ("server.responsive", "yep")])).unwrap()).unwrap();
    let set = |v: &str| BTreeMap::from([("modules".to_string(), map(&[("password", v)]))]);
    p.c.commit(p.c.prepare_modules(&set("Y")).unwrap()).unwrap();
    let text = p.text();
    assert!(["password = yes\n", "upnp = no\n", "responsive = yes\n"].iter().all(|l| text.contains(l)), "{text}");
    assert!(p.c.prepare_modules(&set("вкл")).is_err() && p.c.prepare(&map(&[("peers.upnp", "вкл")])).is_err());
    p.again();
    assert!(p.c.problems().is_empty());
}

/// Ошибка в адресе для пиров не должна открывать все адреса: его задают ради VPN.
#[test]
fn bad_listen_is_not_all() {
    let lost = |line: &str| {
        let p = page(&format!("[network]\n{line}\n"));
        let told = p.c.problems().iter().any(|l| l.contains("[network] listen") && l.contains("качать не будет"));
        assert_eq!(told, p.c.now().lost_listen(), "{line}: {:?}", p.c.problems());
        told
    };
    for line in [
        "listen = 10.8.0.2",
        "listen = 10.8.0.2:",
        "listen = 10.8.0.2:0",
        "listen = 10.8.0.:50000",
        "listen = tun0",
        "listen = 50000",
        "listen = 10.8.0.2:50000:",
        "listen 10.8.0.2:50000",
        "Listen: 10.8.0.2:50000",
        "listen [fd00::2]",
        "listen: [fd00::2]",
        "listen 10.8.0.2:50000 [vpn]",
        "listen: = 10.8.0.2:50000",
        "listen 10.8.0.2:50000 dev=tun0",
        "listen 10.8.0.2:50000\nlisten =",
        "listen =\nlisten 10.8.0.2:50000",
        "listen =\nlisten = 10.8.0.2:50000",
    ] {
        assert!(lost(line), "{line}");
    }
    for line in ["", "listen = all", "#listen = tun0", "listen = 10.8.0.2:50000", "listen = [fd00::2]:50000", "listener 5"] {
        assert!(!lost(line), "{line}");
    }
    // Адреса не назвали никакого — качаем, как без строки, но об ошибке говорим.
    for line in ["listen =", "listen = :50000", "listen", "listen :50000", "Listen:50000"] {
        assert!(!lost(line), "{line}");
        let p = page(&format!("[network]\n{line}\n"));
        assert!(p.c.problems().iter().any(|l| l.contains("[network] listen") && l.contains("качает на всех")), "{line}");
        assert!(p.c.now().engine().listen.is_none(), "{line}");
    }
    // Ключ запуска главнее строки файла, ошибка в ней уже ни на что не влияет.
    let p = page_with("[network]\nlisten = tun0\n", &[("network.listen", "10.8.0.2:50000".into())], None);
    assert!(!p.c.now().lost_listen() && p.c.now().engine().listen.is_some());
    // Исправили: качалка включится только после перезапуска, и страница об этом говорит, даже если теперь там all.
    let mut p = page("[network]\nlisten = tun0\n");
    assert!(!p.item("network.listen").waiting);
    p.save(&[("network.listen", "all")]);
    assert!(p.item("network.listen").waiting && p.c.problems().is_empty());
    p.again();
    assert!(!p.item("network.listen").waiting && !p.c.now().lost_listen());
    // Строку без «=» тоже можно исправить и сбросить со страницы.
    for line in ["listen [fd00::2]", "listen: = 10.8.0.2:50000"] {
        let p = page(&format!("[network]\n{line}\ndns = 9.9.9.9\n"));
        p.save(&[("network.listen", "10.8.0.2:50000")]);
        assert!(p.c.problems().is_empty() && p.text().contains(&format!("#{line}\n")), "{line}: {}", p.text());
    }
    for val in ["10.8.0.2:50000", "all", ""] {
        let mut p = page("[network]\nlisten 10.8.0.2:50000  # VPN\ndns = 9.9.9.9\n");
        p.save(&[("network.listen", val)]);
        assert!(p.c.problems().is_empty() && p.text().contains("#listen 10.8.0.2:50000  # VPN\n"), "{val}: {}", p.text());
        p.again();
        assert_eq!((p.c.now().lost_listen(), p.c.now().engine().listen.is_some()), (false, val.contains(':')), "{val}");
    }
    // Верная строка рядом с испорченной действует, в каком бы порядке они ни стояли.
    for text in ["listen 1.2.3.4\nlisten = 10.8.0.2:50000", "listen = 10.8.0.2:50000\nlisten 1.2.3.4"] {
        let v = page(&format!("[network]\n{text}\n")).c.now();
        assert!(!v.lost_listen() && v.engine().listen.is_some(), "{text}");
    }
    // Общий сброс не трогает адрес, как и прокси: иначе качалка пошла бы мимо VPN.
    let p = page("[peers]\nupnp = no\n[network]\nlisten = 10.8.0.2:50000\n");
    p.c.commit(p.c.prepare_reset(Scope::All).unwrap()).unwrap();
    assert!(p.text().contains("listen = 10.8.0.2:50000") && !p.text().contains("upnp = no"), "{}", p.text());
}

#[test]
fn bad_line_takes_default() {
    let p = page(
        "[server]\nport = 80900\nallow = 192.168.1.0/24, 10.0.0.x\n[cache]\nsize = 45\nahead = 85%\n[typo]\nsize = 1 GB\n[peers]\nconnections = 40\n\
         conections = 50\nport = x\n[network]\nproxy = ftp://user:secret@host\n[log]\ndebug = yes\n",
    );
    let (v, all) = (p.c.now(), p.c.problems().join("\n"));
    assert_eq!((v.num("server.port"), v.list("server.allow").len(), v.num("cache.size")), (8090., 0, 67108864.));
    assert_eq!((v.num("cache.ahead"), v.num("peers.connections"), v.num("peers.port")), (0.85, 40., 0.));
    assert!(v.text("network.proxy").is_empty() && v.yes("log.debug"));
    assert_eq!(p.c.problems().len(), 7, "{all}");
    for want in ["строка 2, [server] port", "8090", "строка 5, [cache] size", "64 MB", "[typo]", "строка 11, [peers] conections"]
    {
        assert!(all.contains(want), "{want}: {all}");
    }
    assert!(!all.contains("secret"));
}

#[test]
fn two_exceptions() {
    let c = Conf::parse("[speed]\nmax = 100 Mbit\nuntil 5 min = 50 Mbi\nthen = 10 Mbit\n");
    assert!(c.rules.is_empty() && !c.line("speed.max").unwrap().bad);
    for text in ["path = cache".to_string(), "path = ".into(), format!("place = dsk\npath = {}", full("cache"))] {
        let place = if text.contains("place") { "" } else { "place = disk\n" };
        let p = page(&format!("[cache]\n{place}{text}\nsize = 45 GB\n"));
        let e = p.c.now().engine();
        assert_eq!((e.cache_dir, e.cache_size), (None, 64 << 20), "{text}");
    }
}

#[test]
fn quotes_and_hashes() {
    for (text, want) in [
        ("a#b", "a#b"),
        ("a #b", "a"),
        ("\"a #b\"  # пояснение \"в кавычках\"", "a #b"),
        ("\"", "\""),
        ("a\"b # c", "a\"b"),
        ("5\" # дюймы", "5\""),
        ("\"\"", ""),
    ] {
        let c = Conf::parse(&format!("[password]\npassword = {text}\n"));
        assert_eq!((c.module_sets["password"]["password"].as_str(), c.problems.len()), (want, 0), "{text}");
    }
}

#[test]
fn startup_lines() {
    let p = page(
        "[server]\nport = 8091\nlisten = 127.0.0.1, ::1\nallow = 192.168.1.0/24, 10.0.0.5\nnames = TV.example.com, nas.my-home.ru\nmax_file = 60 GB\nas_torrserver = да\n\
         [network]\nproxy = socks5://u:p%231@127.0.0.1:1080  # комментарий\ndns = 9.9.9.9, 1.1.1.1:5353\npublic_ipv4 = no\nlisten = 192.168.1.10:50000\n[trackers]\nlist = no\n",
    );
    assert_eq!(p.c.problems(), [""; 0]);
    let (v, e) = (p.c.now(), p.c.now().engine());
    assert_eq!((v.num("server.port"), v.num("server.max_file"), v.yes("server.as_torrserver")), (8091., 64424509440., true));
    assert_eq!((v.list("server.listen").len(), v.list("server.names")), (2, &["tv.example.com".to_string(), "nas.my-home.ru".into()][..]));
    assert_eq!(e.dns, ts_contract::Dns::Own(vec!["9.9.9.9:53".parse().unwrap(), "1.1.1.1:5353".parse().unwrap()]));
    assert_eq!((e.public_ipv4, e.listen), (ts_contract::PublicIp::No, "192.168.1.10:50000".parse().ok()));
    assert_eq!((e.trackers_list, e.proxy.unwrap().url.as_str()), (ts_contract::TrackersList::No, "socks5://u:p%231@127.0.0.1:1080"));
    let flag = page_with("[server]\nport = 8091\n", &[("server.port", "9999".into())], None);
    assert_eq!(flag.c.now().num("server.port"), 9999.);
    assert_eq!((flag.item("server.port").source, flag.item("server.port").edit), ("flag", false));
    assert!(flag.bad(&[("server.port", "1")]).contains_key("server.port"));
    assert!(Config::open_with(&flag.dir, &[("server.allow", "всех".into())], None).is_err());
}

const SAMPLE: &str = "# моя шапка\n[server]\n#port         = 8090            # порт\n\n# ── Кэш ──\n[cache]\nsize  = 1 GB   # хватает\n\
    #ahead         = 95%            # вперёд\n# текст с size = 5\n#path          =                # папка\n";

#[test]
fn write_keeps_the_rest() {
    let (p, dir) = (page(SAMPLE), full("c"));
    let set = [
        ("cache.size", "2 GB"),
        ("cache.ahead", "80%"),
        ("server.port", "9000"),
        ("cache.path", &dir),
        ("cpu.cores", "2"),
        ("server.max_file", "60 GB"),
    ];
    let ch = p.c.prepare(&map(&set)).unwrap();
    assert_eq!((ch.apply, &ch.danger[..], ch.port), (Apply::Restart, &["server.port".to_string()][..], Some(9000)));
    p.c.commit(ch).unwrap();
    let pad = " ".repeat(16usize.saturating_sub(dir.chars().count()).max(1));
    assert_eq!(
        p.text(),
        format!(
            "# моя шапка\n[server]\nport         = 9000             # порт\nmax_file = 60 GB\n\n# ── Кэш ──\n[cache]\nsize  = 2 GB   # хватает\n\
             ahead         = 80%             # вперёд\n# текст с size = 5\npath          = {dir}{pad}# папка\n\n[cpu]\ncores = 2\n"
        )
    );
    let v = p.c.now();
    assert_eq!((v.num("cache.size"), v.num("cache.ahead"), v.num("server.max_file")), (2147483648., 0.8, 64424509440.));
    assert_eq!((v.num("server.port"), v.num("cpu.cores")), (8090., 0.)); // ждут перезапуска
    let waiting: Vec<_> = p.c.items().into_iter().filter(|i| i.waiting).map(|i| i.key).collect();
    assert_eq!(waiting, ["server.port", "cpu.cores"]);
    assert_eq!((p.item("server.port").value.as_str(), p.item("cache.size").source), ("9000", "file"));
    assert_eq!(fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap(), SAMPLE);
}

/// `TrackTimecode` у TorrServer: Kodi (TSC) спрашивает его в `/settings`, а ставят его в файле или на странице.
#[test]
fn keep_position() {
    let p = page("[server]\n#keep_position = no\n");
    assert!(!p.c.now().old_yes("TrackTimecode"));
    p.save(&[("server.keep_position", "yes")]);
    assert!(p.c.now().old_yes("TrackTimecode") && p.c.old(true)["TrackTimecode"] == true);
    assert!(page("[server]\nkeep_position = yes\n").c.now().old_yes("TrackTimecode"));
}

/// `MergeAllM3U` у TorrServer: приложения ставят его через `/settings`, человек — в файле или на странице.
#[test]
fn merge_playlist() {
    let p = page("[server]\n#merge_playlist = no\n");
    assert!(!p.c.now().old_yes("MergeAllM3U"));
    p.save(&[("server.merge_playlist", "yes")]);
    assert!(p.c.now().old_yes("MergeAllM3U") && p.c.old(true)["MergeAllM3U"] == true);
    assert!(page("[server]\nmerge_playlist = yes\n").c.now().old_yes("MergeAllM3U"));
}

#[test]
fn undo() {
    let p = page(SAMPLE);
    p.save(&[("cache.size", "2 GB")]);
    p.save(&[("cache.size", "3 GB"), ("peers.dht", "no")]);
    let line = |k: &str, now: &str, then: &str| UndoLine { key: k.into(), now: now.into(), then: then.into() };
    assert_eq!(p.c.undo_lines(), [line("cache.size", "3 GB", "2 GB"), line("peers.dht", "no", "")]);
    p.c.commit(p.c.prepare_undo().unwrap()).unwrap();
    assert!(p.c.now().num("cache.size") == 2147483648. && p.c.now().yes("peers.dht"));
    assert_eq!(p.c.undo_lines().len(), 2); // отмену тоже можно отменить
}

#[test]
fn reset() {
    let p = page(
        "[vars]\np = 9000\n[server]\nport = p\n[cache]\nsize = 2 GB  # много\nahead = 80%\n[peers]\ndht = no\n[network]\nproxy = socks5://a:b@h:1\n[urgent]\ndelay = 9 h\n[speed]\nthen = 9 Mbit\n",
    );
    let go = |s| p.c.commit(p.c.prepare_reset(s).unwrap()).unwrap();
    go(Scope::One("cache.ahead"));
    assert_eq!((p.c.now().num("cache.ahead"), p.c.now().num("cache.size")), (0.95, 2147483648.));
    go(Scope::Section("cache"));
    assert_eq!((p.c.now().num("cache.size"), p.c.now().yes("peers.dht")), (67108864., false));
    go(Scope::All);
    let v = p.c.now();
    assert!(v.yes("peers.dht") && v.engine().pace.is_none() && p.c.problems().is_empty());
    assert_eq!((v.num("server.port"), v.text("network.proxy")), (9000., "socks5://a:b@h:1"));
    assert!(p.text().contains("size = 64 MB # много"), "{}", p.text());
    assert!(p.c.prepare_reset(Scope::All).is_err());
}

#[test]
fn blocks() {
    let p = page(
        "[vars]\n#internet = 100 Mbit   # тариф\n[speed]\nupload = 5 Mbit\n#until 5 min  = 0.7 * internet  # первый\n#then = 1.5 * bitrate\n",
    );
    let a = p.save(&[("speed.vars", "internet = 500 Mbit"), ("speed.rules", "5 min = 0.7 * internet\nthen = 100 Mbit")]);
    assert_eq!(
        (a, p.text().as_str()),
        (
            Apply::Engine,
            "[vars]\ninternet = 500 Mbit\n#internet = 100 Mbit   # тариф\n[speed]\nupload = 5 Mbit\nuntil 5 min = 0.7 * internet\nthen = 100 Mbit\n\
             #until 5 min  = 0.7 * internet  # первый\n#then = 1.5 * bitrate\n"
        )
    );
    assert_eq!(p.save(&[("speed.rules", "until 5 min = 300 Mbit\nthen = 90 Mbit")]), Apply::Now);
    assert_eq!(p.c.now().engine().pace.unwrap().rules[1].speed.fixed, 90e6 / 8.);
    let three = "until 9 min = 300 Mbit\nuntil 12 min = 200 Mbit\nthen = 90 Mbit";
    p.save(&[("speed.rules", three)]);
    assert_eq!(p.item("speed.rules").value, three);
    for bad in [
        "until 9 min = 300 Mbit\nuntil 5 min = 200 Mbit\nthen = 90 Mbit",
        "until 9 min = 300 Mbit",
        "until 9 min = 2 * other\nthen = 90 Mbit",
        "300 Mbit",
        "[server] = 1",
    ] {
        assert!(p.bad(&[("speed.rules", bad)]).contains_key("speed.rules"), "{bad}");
    }
    p.save(&[("speed.rules", "until 5 min = 0.5 * internet\nthen = 90 Mbit")]);
    assert!(p.bad(&[("speed.vars", "")]).contains_key("speed.vars")); // переменная ещё нужна
    p.save(&[("speed.rules", ""), ("speed.vars", "")]);
    assert_eq!(Conf::parse(&p.text()).lines, [("speed.upload".to_string(), "5 Mbit".to_string())]);
}

#[test]
fn refused_and_secrets() {
    let mut p = page("[network]\nproxy = socks5://me:ppp@10.0.0.1:1080\n[urgent]\ndelay = 9 h\n");
    let was = p.text();
    let (outside, inside) = (full("x.log"), p.dir.join("settings.json").display().to_string());
    for (k, v) in [
        ("cache.size", "5 min"),
        ("no.such", "1"),
        ("peers.connections", "0"),
        ("cache.path", "/a\n[server]\nport = 1"),
        ("trackers.extra", "udp://a.example:1 # x"),
        ("log.file", &outside),
        ("log.requests", &inside),
        ("network.proxy", &format!("socks5://me:{}@evil.example:1080", url::HIDDEN)),
    ] {
        assert!(p.bad(&[(k, v)]).contains_key(k), "{k}");
    }
    assert!(p.bad(&[("cache.place", "disk")]).contains_key("cache.path"));
    assert_eq!(p.text(), was);
    // Пароль, который странице не показали, остаётся прежним и переезжает из файла настроек.
    let log = p.dir.join("a.log").display().to_string();
    p.save(&[("network.proxy", &format!("socks5h://me:{}@10.0.0.1:1080", url::HIDDEN)), ("log.file", &log)]);
    assert!(p.text().contains("proxy = socks5h://me@10.0.0.1:1080") && !p.text().contains("ppp"), "{}", p.text());
    p.again();
    assert_eq!(p.c.now().text("network.proxy"), "socks5h://me:ppp@10.0.0.1:1080");
    let shown = format!("{:?}{:?}{:?}{:?}", p.c.items(), p.c.undo_lines(), p.c.problems(), p.c.now().engine());
    assert!(!shown.contains("ppp"), "{shown}");
    // Другому серверу старый пароль не уходит.
    p.save(&[("network.proxy", "socks5://me@evil.example:1080")]);
    p.again();
    assert_eq!(p.c.now().text("network.proxy"), "socks5://me@evil.example:1080");
    // Отмена возвращает и адрес, и пароль к нему.
    p.c.commit(p.c.prepare_undo().unwrap()).unwrap();
    p.again();
    assert_eq!(p.c.now().text("network.proxy"), "socks5h://me:ppp@10.0.0.1:1080");
    assert!(p.bad(&[("network.proxy", "socks5://me:12/ss@10.0.0.1")]).contains_key("network.proxy"));
}

#[test]
fn modules_to_file() {
    let mut p = page("[modules]\n#dlna = no   # телевизоры\n[telegram]\ntoken = старый\n");
    let set = |s: &[(&str, &str, &str)]| {
        let mut m: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        s.iter().for_each(|(a, b, c)| drop(m.entry(a.to_string()).or_default().insert(b.to_string(), c.to_string())));
        m
    };
    let ch =
        p.c.prepare_modules(&set(&[
            ("modules", "dlna", "yes"),
            ("dlna", "name", "Зал #1"),
            ("telegram", "token", "новый"),
            ("password", "password", "а #б"),
        ]))
        .unwrap();
    assert!(ch.modules);
    p.c.commit(ch).unwrap();
    assert_eq!(p.text(), "[modules]\ndlna = yes   # телевизоры\npassword = yes\n[telegram]\ntoken =\n\n[dlna]\nname = \"Зал #1\"\n");
    p.again();
    let v = p.c.now();
    assert!(v.module("dlna") && v.old["EnableDLNA"] == true && !v.module("webdav"));
    assert_eq!((v.module_set("dlna")["name"].as_str(), v.module_set("telegram")["token"].as_str()), ("Зал #1", "новый"));
    assert_eq!(v.module_set("password")["password"], "а #б");
    for bad in [("dlna", "name", "a\n[server]"), ("dlna", "allow", "192.168.1.20, тв"), ("dlna", "nme", "a"), ("modules", "dlna", "может")]
    {
        assert!(p.c.prepare_modules(&set(&[bad])).is_err(), "{bad:?}");
    }
}

#[test]
fn round_trip() {
    let mut p = page("");
    let mut sent = p.c.old(true);
    sent["DownloadRateLimit"] = 42724.into();
    sent["UploadRateLimit"] = 1777.into();
    sent["CacheSize"] = (32 << 20).into();
    sent["TorrentDisconnectTimeout"] = 5400.into();
    sent["DefaultTrackers"] = format!("{}\nudp://my.example:1/announce", sent["DefaultTrackers"].as_str().unwrap()).into();
    sent["Незнакомое"] = "поле".into();
    p.c.set_old(sent.clone()).unwrap();
    assert_eq!(p.saved(), sent);
    let all: BTreeMap<_, _> = p.c.items().into_iter().map(|i| (i.key, i.value)).collect();
    p.c.commit(p.c.prepare(&all).unwrap()).unwrap();
    assert_eq!(p.c.old(true), sent);
    assert!(p.c.items().iter().all(|i| !i.waiting));
    p.again();
    assert_eq!(p.c.old(true), sent);
    // Убранный трекер не возвращается из settings.json.
    p.save(&[("trackers.extra", ""), ("cache.size", "")]);
    assert!(p.c.now().list("trackers.extra").is_empty() && p.c.now().num("cache.size") == 67108864.);
    p.c.commit(p.c.prepare_undo().unwrap()).unwrap();
    assert_eq!(p.c.now().list("trackers.extra"), ["udp://my.example:1/announce"]);
}

/// Пульт снижает отдачу и возвращает: действует сразу, settings.json остаётся прежним.
#[test]
fn app_changes_file_value_for_a_while() {
    let dir = folder();
    fs::write(
        dir.join("settings.json"),
        r#"{"BitTorr":{"CacheSize":67108864,"UploadRateLimit":5000,"StoreSettingsInJson":true},"waf":[1]}"#,
    )
    .unwrap();
    fs::write(dir.join(NAME), "[speed]\nupload = 50 Mbit\nmax = 300 Mbit\n[trackers]\nextra = udp://a.example:1\n").unwrap();
    let mut p = Page { c: Config::open_with(&dir, &[], None).unwrap().0, dir };
    let send = |p: &Page, k: &str, v: i64| {
        let mut s = p.c.old(true);
        s[k] = v.into();
        p.c.set_old(s).unwrap();
    };
    let up = |p: &Page| p.c.old(true)["UploadRateLimit"].as_i64().unwrap();
    let orig = up(&p);
    for _ in 0..2 {
        send(&p, "UploadRateLimit", 1250);
        send(&p, "PreloadCache", 7);
        assert_eq!((up(&p), p.saved()["UploadRateLimit"].as_i64(), p.saved()["PreloadCache"].as_i64()), (1250, Some(5000), Some(7)));
        assert_eq!((p.item("speed.upload").source, p.c.now().engine().up_limit), ("app", 1250 * 1024));
        send(&p, "TorrentDisconnectTimeout", 77); // чужая правка временную не сбивает
        p.save(&[("cpu.cores", "2")]); // и со страницы тоже
        assert_eq!(up(&p), 1250);
        send(&p, "UploadRateLimit", orig);
        assert_eq!((up(&p), p.saved()["UploadRateLimit"].as_i64(), p.item("speed.upload").source), (orig, Some(5000), "file"));
    }
    assert_eq!(p.saved()["DefaultTrackers"], old::TRACKERS);
    assert_eq!(p.c.old(true)["DefaultTrackers"].as_str().unwrap().matches("a.example").count(), 1);
    send(&p, "UploadRateLimit", 1250);
    p.again();
    assert_eq!(up(&p), orig);
    assert!(fs::read_to_string(p.dir.join("settings.json")).unwrap().contains("waf"));
}

#[test]
fn memory_cap() {
    let p = page_with("[vars]\nn = 50\n[cache]\nplace = ram\nsize = 45 GB\n[peers]\nconnections = n\n", &[], Some(2 << 30));
    let cap = (2147483648f64 * 0.8) as i64;
    assert_eq!((p.c.now().num("cache.size") as i64, p.c.now().num("peers.connections")), (cap, 50.));
    let mut back = p.c.old(true);
    back["ReaderReadAHead"] = 80.into();
    p.c.set_old(back).unwrap();
    assert_eq!(
        (p.saved()["CacheSize"].as_i64(), p.saved()["ConnectionsLimit"].as_i64(), p.saved()["ReaderReadAHead"].as_i64()),
        (Some(64 << 20), Some(25), Some(80))
    );
}

#[test]
fn old_shapes() {
    let p = page("");
    for bad in ["1", r#"{"CacheSize":"много"}"#, r#"{"CacheSize":1.5}"#, r#"{"DisableUTP":0}"#, r#"{"TorznabUrls":{}}"#] {
        assert!(p.c.set_old(serde_json::from_str(bad).unwrap()).is_err(), "{bad}");
    }
    p.c.set_old(serde_json::from_str(r#"{"cachesize":0,"DisableUTP":true,"ReaderReadAHead":500,"UseDisk":true}"#).unwrap()).unwrap();
    let o = p.c.old(true);
    assert_eq!(
        (&o["CacheSize"], &o["ReaderReadAHead"], &o["UseDisk"], &o["EnableLPD"]),
        (&67108864.into(), &100.into(), &false.into(), &false.into())
    );
    assert!(!p.c.now().yes("peers.utp"));
    let mut s = p.c.old(true);
    s["TMDBSettings"]["APIKey"] = "ключ1".into();
    s["TorznabUrls"] = serde_json::json!([{"Host": "h/?apikey=ключ3", "key": "ключ2"}]);
    p.c.set_old(s).unwrap();
    assert!(!p.c.old(false).to_string().contains("ключ") && p.c.old(true).to_string().contains("ключ2"));
    p.c.default_old().unwrap();
    assert_eq!(p.c.old(true), Value::Object(old::defaults()));
    // с таким сроком сложение времени роняло поток, который закрывает раздачи
    p.c.set_old(serde_json::json!({"TorrentDisconnectTimeout": i64::MAX})).unwrap();
    assert_eq!((p.c.now().num("server.idle_timeout"), p.saved()["TorrentDisconnectTimeout"].as_i64()), (2592000., Some(2592000)));
}

/// На месте файла папка: в Linux она открывается, но не читается, и писать поверх нельзя.
#[test]
fn unread_settings_json_stays() {
    let dir = folder();
    fs::create_dir_all(dir.join("settings.json")).unwrap();
    let (c, notes) = Config::open_with(&dir, &[], None).unwrap();
    assert!(notes[0].contains("settings.json не прочитан"), "{notes:?}");
    let e = c.set_old(serde_json::json!({"CacheSize": 1 << 27})).unwrap_err();
    assert!(e.contains("не читается"), "{e}");
    // права поправили, а перезапуск не удался: возврат не подменяет файл пустым
    fs::write(dir.join("settings.json.good"), "{}").unwrap();
    c.keep_good().unwrap();
    fs::remove_dir_all(dir.join("settings.json")).unwrap();
    fs::write(dir.join("settings.json"), "{\"waf\":1}").unwrap();
    restore_good(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join("settings.json")).unwrap(), "{\"waf\":1}");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn spoiled_settings_json() {
    let dir = folder();
    fs::write(dir.join("settings.json"), "{\"BitTorr\":{\"CacheS").unwrap();
    let (c, notes) = Config::open_with(&dir, &[], None).unwrap();
    assert!(notes[0].contains("settings.json.bad") && dir.join("settings.json.bad").exists());
    assert_eq!(c.now().num("cache.size"), 67108864.);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn formats() {
    let p = page("\u{feff}[cache]\r\nsize = 1 GB\r\n[peers]\r\ndht = no");
    p.save(&[("cache.size", "2 GB"), ("peers.pex", "no")]);
    assert_eq!(p.text(), "\u{feff}[cache]\r\nsize = 2 GB\r\n[peers]\r\ndht = no\r\npex = no\r\n");
    // Правка руками, пока сервер работал, не теряется.
    let ch = p.c.prepare(&map(&[("cache.size", "4 GB")])).unwrap();
    fs::write(p.dir.join(NAME), "[cache]\nsize = 2 GB\npreload = 7%\n").unwrap();
    assert!(p.c.commit(ch).is_err());
    p.save(&[("cache.size", "3 GB")]);
    assert!(p.text().contains("preload = 7%") && p.c.now().num("cache.preload") == 0.07);
    fs::write(p.dir.join(NAME), b"[cache]\n# \xef\xf0\xe8\xe2\xe5\xf2\nsize = 1 GB\n").unwrap();
    assert!(matches!(p.c.prepare(&map(&[("cache.size", "4 GB")])), Err(Refused::Other(_))));
}

/// Обычная предзагрузка не растёт вместе с кэшем, а своё число действует как написано.
#[test]
fn usual_preload_is_short() {
    const MB: u64 = 1 << 20;
    let is = |text: &str, want: u64| assert_eq!(page(text).c.now().preload(), want * MB, "{text}");
    is("", 32);
    is("[cache]\nsize = 32 MB\n", 16);
    is("[cache]\nsize = 500 MB\n", 32);
    is("[cache]\nsize = 500 MB\npreload = 50%\n", 250);
    is("[cache]\nsize = 500 MB\npreload = 0%\n", 0);
    // приложение прислало все поля, предзагрузку не трогали; потом выбрали свою
    let p = page("[cache]\nsize = 500 MB\n");
    let mut s = p.c.old(true);
    s["FriendlyName"] = "дом".into();
    p.c.set_old(s.clone()).unwrap();
    assert_eq!(p.c.now().preload(), 32 * MB);
    s["PreloadCache"] = 20.into();
    p.c.set_old(s).unwrap();
    assert_eq!(p.c.now().preload(), 100 * MB);
}

/// Сброс возвращает обычную предзагрузку, а не половину кэша, даже если число когда-то прислало приложение.
#[test]
fn reset_preload_is_usual() {
    let reset = |p: &Page| p.c.commit(p.c.prepare_reset(Scope::One("cache.preload")).unwrap()).unwrap();
    for line in ["7%", "50%", "7%\npreload = 9%"] {
        let mut p = page("[cache]\nsize = 500 MB\n");
        let mut s = p.c.old(true);
        s["PreloadCache"] = 20.into();
        p.c.set_old(s).unwrap();
        fs::write(p.dir.join(NAME), format!("[cache]\nsize = 500 MB\npreload = {line}\n")).unwrap();
        p.again();
        reset(&p);
        assert_eq!(p.c.now().preload(), 32 << 20, "{line}: {}", p.text());
        assert!(p.c.prepare_reset(Scope::One("cache.preload")).is_err());
        p.again();
        assert_eq!((p.c.now().preload(), p.saved()["PreloadCache"].as_i64()), (32 << 20, Some(50)), "{line}");
        p.save(&[("cache.preload", "10%")]);
        assert!(p.c.now().preload() == 50 << 20 && p.text().contains("\npreload = 10%"), "{}", p.text());
    }
    // строки в файле нет, число только от приложения
    let p = page("[cache]\nsize = 500 MB\n");
    let mut s = p.c.old(true);
    s["PreloadCache"] = 20.into();
    p.c.set_old(s).unwrap();
    reset(&p);
    assert_eq!(p.c.now().preload(), 32 << 20);
}

/// Редактор сначала обнуляет файл: прокси за этот миг пропасть не должен.
#[test]
fn empty_file_is_not_taken() {
    let p = page("[network]\nproxy = socks5://h:1\n");
    let write = |t: &str| fs::write(p.dir.join(NAME), t).unwrap();
    for empty in ["", "\u{feff}\r\n", "\0\0\0"] {
        write(empty);
        assert!(p.c.poll().unwrap()[0].contains("файл пуст"));
        assert!(p.c.now().engine().proxy.is_some());
        // и сохранение со страницы не строит новый файл из одной своей строки
        let on = BTreeMap::from([("modules".to_string(), map(&[("dlna", "yes")]))]);
        for r in [p.c.prepare(&map(&[("peers.dht", "no")])), p.c.prepare_modules(&on), p.c.prepare_reset(Scope::One("network.proxy"))] {
            assert!(matches!(&r, Err(Refused::Other(e)) if e.contains("сейчас пуст")), "{r:?}");
        }
        assert_eq!(p.text(), empty);
    }
    // настроек и не было, а теперь одни нули: в новый файл они не попадают
    let bare = page("# моё\n");
    fs::write(bare.dir.join(NAME), "\0\0").unwrap();
    bare.save(&[("peers.dht", "no")]);
    assert_eq!(bare.text().matches('\0').count(), 0);
    write("[network]\nproxy = socks5://other:12\n");
    p.c.poll().unwrap();
    assert_eq!(p.c.now().text("network.proxy"), "socks5://other:12");
    p.save(&[("peers.dht", "no")]);
    assert!(p.c.now().engine().proxy.is_some() && page("").c.prepare(&map(&[("peers.dht", "no")])).is_ok());
}

/// Пустой при запуске файл становится образцом, а всё, что могло уцелеть рядом, остаётся.
#[test]
fn empty_file_becomes_sample() {
    let near = |p: &Page, end: &str| fs::read_to_string(p.dir.join(format!("{NAME}{end}"))).unwrap();
    for empty in ["", " \r\n", "\u{feff}\n", "\0\0\0"] {
        let dir = folder();
        fs::write(dir.join(NAME), empty).unwrap();
        fs::write(dir.join("torrserver.conf.bak"), "[password]\npassword = тайна\n").unwrap();
        let mut p = Page { c: Config::open_with(&dir, &[], None).unwrap().0, dir };
        let note = p.c.refill(EXAMPLE).unwrap();
        assert!(note.contains(".bad") && note.contains(".bak") && note.contains("Пароль сейчас") && !note.contains("тайна"), "{note}");
        assert_eq!((p.text().as_str(), near(&p, ".bad").as_str()), (EXAMPLE, empty));
        assert!(near(&p, ".bak").contains("тайна") && p.c.poll().is_none() && p.c.refill(EXAMPLE).is_none());
        // настройки обычные, страница пишет дальше уже в образец
        assert!(p.c.problems().is_empty() && p.c.now().num("server.port") == 8090.);
        p.save(&[("peers.dht", "no")]);
        assert!(p.text().contains("# ") && p.text().lines().count() >= EXAMPLE.lines().count());
        p.c.keep_good().unwrap();
        assert_eq!(near(&p, ".good"), EXAMPLE);
        p.again();
        assert!(!p.c.now().yes("peers.dht") && p.c.refill(EXAMPLE).is_none());
    }
}

/// Образец не пишется туда, где файла нет, где в нём что-то есть и где менять настройки запрещено.
#[test]
fn sample_only_for_empty() {
    for text in ["# моё\n", "[peers]\ndht = no\n", "\0# моё\0"] {
        let p = page(text);
        assert_eq!((p.c.refill(EXAMPLE), p.text().as_str()), (None, text));
    }
    let p = page("");
    assert!(p.c.refill(EXAMPLE).is_none() && !p.dir.join(NAME).exists());
    fs::write(p.dir.join(NAME), "").unwrap();
    let ro = Config::open_with(&p.dir, &[("server.read_only", "yes".into())], None).unwrap().0;
    assert!(ro.refill(EXAMPLE).is_none() && p.text().is_empty());
    // файл обнулили уже после чтения: действуют прочитанные настройки
    let p = page("[network]\nproxy = socks5://h:1\n");
    fs::write(p.dir.join(NAME), "").unwrap();
    assert!(p.c.refill(EXAMPLE).is_none() && p.text().is_empty() && p.c.now().engine().proxy.is_some());
}

/// Закрытый от записи файл не подменяется и мимо него, через папку.
#[test]
fn closed_empty_file_stays() {
    let dir = folder();
    let path = dir.join(NAME);
    fs::write(&path, "").unwrap();
    let mut rights = fs::metadata(&path).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&path, rights.clone()).unwrap();
    let c = Config::open_with(&dir, &[], None).unwrap().0;
    if fs::OpenOptions::new().write(true).open(&path).is_err() {
        // от root запись открыта всегда
        assert!(c.refill(EXAMPLE).unwrap().contains("не записана"));
        assert!(fs::read(&path).unwrap().is_empty() && !dir.join("torrserver.conf.bad").exists());
    }
    #[allow(clippy::permissions_set_readonly_false)]
    rights.set_readonly(false);
    fs::set_permissions(&path, rights).unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

/// Пустой файл возвращается таким, каким сервер его последний раз принял, и пароль с прокси действуют сразу.
#[test]
fn empty_file_gets_last_settings() {
    let mut p = page("[password]\npassword = п\n[network]\nproxy = socks5://h:1\n");
    let last = |p: &Page| fs::read_to_string(p.dir.join("torrserver.conf.last"));
    assert!(last(&p).is_err(), "до удачного запуска копии нет");
    p.c.keep_last();
    let empty = |p: &mut Page| {
        fs::write(p.dir.join(NAME), "").unwrap();
        p.again();
        assert!(p.c.now().module("password") && p.c.now().engine().proxy.is_some(), "ещё до записи файла");
        let note = p.c.refill(EXAMPLE).unwrap();
        assert!(note.contains("последние рабочие") && !note.contains("socks5"), "{note}");
        assert!(p.c.poll().is_none() && p.c.refill(EXAMPLE).is_none());
        p.c.keep_last();
    };
    let was = p.text();
    empty(&mut p);
    assert_eq!((p.text(), last(&p).unwrap()), (was.clone(), was));
    // правка со страницы и руками попадает в копию сразу, с ошибкой — нет
    p.save(&[("peers.dht", "no")]);
    assert_eq!(last(&p).unwrap(), p.text());
    let hand = p.text() + "[server]\nport = 9000\n";
    fs::write(p.dir.join(NAME), &hand).unwrap();
    p.c.poll().unwrap();
    assert_eq!(last(&p).unwrap(), hand);
    fs::write(p.dir.join(NAME), hand.clone() + "names = ???\nport = x\n").unwrap();
    p.c.poll().unwrap();
    assert_eq!(last(&p).unwrap(), hand);
    empty(&mut p);
    assert_eq!((p.text(), p.c.now().num("server.port")), (hand, 9000.));
    // файл опустел на ходу, перезапуск
    fs::write(p.dir.join(NAME), "").unwrap();
    p.c.poll().unwrap();
    p.c.keep_good().unwrap();
    empty(&mut p);
    // испорченная копия — всё равно что никакой
    fs::write(p.dir.join("torrserver.conf.last"), "\0\0").unwrap();
    fs::write(p.dir.join(NAME), "").unwrap();
    p.again();
    assert!(p.c.refill(EXAMPLE).unwrap().contains("образец") && p.text() == EXAMPLE);
}

/// Внезапное выключение оставляет и файл из одних нулей: это тот же пустой файл.
#[test]
fn zeros_get_last_settings() {
    let mut p = page("[password]\npassword = п\n[network]\nproxy = socks5://h:1\n");
    p.c.keep_last();
    let was = p.text();
    fs::write(p.dir.join(NAME), vec![0; was.len()]).unwrap();
    p.again();
    assert!(p.c.now().module("password") && p.c.now().engine().proxy.is_some() && p.c.problems().is_empty());
    assert!(p.c.refill(EXAMPLE).unwrap().contains("последние рабочие") && p.text() == was);
}

/// Файл, оборванный внезапным выключением, действует как есть (его мог укоротить и человек), но целый
/// остаётся рядом, и об этом сказано.
#[test]
fn cut_file_keeps_the_whole_one() {
    let whole = "[peers]\ndht = no\n[cache]\nsize = 45 GB\n# пояснение\n[password]\npassword = тайна\n";
    let before = |p: &Page| fs::read_to_string(p.dir.join("torrserver.conf.before"));
    let last = |p: &Page| fs::read_to_string(p.dir.join("torrserver.conf.last")).unwrap();
    let mid = whole.find("ояснение").unwrap() + 1; // посреди русской буквы
    for cut in [whole.find("45").unwrap() + 1, mid, whole.find("[password]").unwrap()] {
        let mut p = page(whole);
        p.c.keep_last();
        fs::write(p.dir.join(NAME), &whole.as_bytes()[..cut]).unwrap();
        for _ in 0..2 {
            p.again();
            p.c.keep_last();
            assert_eq!(before(&p).unwrap(), whole, "{cut}");
            let told = p.c.problems().join("\n");
            assert!(
                told.contains("torrserver.conf.before") && told.contains("Пароль") && !told.contains("тайна"),
                "и после перезапуска: {told}"
            );
        }
        // второй обрыв не затирает целую копию оборванной
        fs::write(p.dir.join(NAME), &whole.as_bytes()[..17]).unwrap();
        p.again();
        p.c.keep_last();
        assert_eq!((before(&p).unwrap().as_str(), last(&p).as_str()), (whole, &whole[..17]));
        let told = p.c.problems().join("\n");
        assert!(told.contains("torrserver.conf.before") && told.contains("Пароль") && !told.contains("тайна"), "{told}");
        p.save(&[("peers.pex", "no")]);
        assert!(p.c.problems().is_empty(), "правку приняли — напоминать не о чем");
    }
    // пароль был в пропавшей части: об этом сказано прямо; то же и при обрыве на ходу
    let p = page(whole);
    p.c.keep_last();
    fs::write(p.dir.join(NAME), &whole[..whole.find("[password]").unwrap()]).unwrap();
    let notes = p.c.poll().unwrap().join("\n");
    assert!(notes.contains("Пароль") && notes.contains("torrserver.conf.before") && !notes.contains("тайна"), "{notes}");
    assert_eq!(before(&p).unwrap(), whole);
    // пропавшие строки, без которых сервер вышел бы в сеть иначе, названы, но без значений
    let p = page("[peers]\ndht = no\n[network]\nproxy = socks5://u:тайна@h:1\nlisten = 10.0.0.5:0\n");
    p.c.keep_last();
    fs::write(p.dir.join(NAME), "[peers]\ndht = no\n").unwrap();
    let notes = p.c.poll().unwrap().join("\n");
    assert!(notes.contains("network.listen, network.proxy") && !notes.contains("тайна"), "{notes}");
    // сохранить целую не вышло: последнюю рабочую не затираем
    let mut p = page(whole);
    p.c.keep_last();
    fs::create_dir_all(p.dir.join("torrserver.conf.before.tmp/x")).unwrap();
    fs::write(p.dir.join(NAME), &whole[..17]).unwrap();
    p.again();
    p.c.keep_last();
    assert_eq!(last(&p), whole);
    // обычная правка и пропавшее в конце пояснение — не обрыв
    for new in ["[peers]\ndht = yes\n", "[peers]\ndht = no\n[cache]\nsize = 45 GB\n# поя"] {
        let mut p = page(&whole[..whole.find("[password]").unwrap()]);
        p.c.keep_last();
        fs::write(p.dir.join(NAME), new).unwrap();
        p.again();
        p.c.keep_last();
        assert!(before(&p).is_err() && last(&p) == new && p.c.problems().is_empty(), "{new}");
    }
}

/// Приложение прислало не все поля: строки файла, о которых оно промолчало, действуют дальше.
#[test]
fn partial_settings_leave_the_file_alone() {
    let folder = full("кэш-проба");
    let p = page(&format!(
        "[peers]\nupnp = no\ndht = no\n[cache]\nplace = disk\npath = {folder}\nsize = 2 GB\n[speed]\nupload = 50 Mbit\nmax = 300 Mbit\n"
    ));
    let send = |v: Value| p.c.set_old(v).unwrap();
    let was = p.c.old(true);
    send(serde_json::json!({"DownloadRateLimit": 1000, "disabledht": null}));
    let mut want = was.clone();
    want["DownloadRateLimit"] = 1000.into();
    let same = |a: &Value, b: &Value| {
        for k in ["DisableUPNP", "DisableDHT", "UseDisk", "TorrentsSavePath", "CacheSize", "UploadRateLimit", "DownloadRateLimit"] {
            assert_eq!(a[k], b[k], "{k}");
        }
    };
    same(&p.c.old(true), &want);
    // прежняя временная правка остаётся, кэш на диске не уходит в память без пути
    send(serde_json::json!({"uploadratelimit": 7, "UseDisk": true}));
    want["UploadRateLimit"] = 7.into();
    same(&p.c.old(true), &want);
    // названное приложением действует, как и раньше
    send(serde_json::json!({"DisableUPNP": false}));
    want["DisableUPNP"] = false.into();
    same(&p.c.old(true), &want);
    // чего нет в файле, по-прежнему считается нулём, как у TorrServer
    assert_eq!(p.c.old(true)["DisablePEX"], false);
    assert_eq!(p.c.old(true)["EnableLPD"], false);
    // полный ответ всё возвращает
    send(was.clone());
    same(&p.c.old(true), &was);
}

/// Копия не бывает старее того, что действует, и не портится негодным файлом.
#[test]
fn last_copy_is_never_stale() {
    let p = page("[server]\nallow = all\n");
    let path = p.dir.join("torrserver.conf.last");
    p.save(&[("peers.dht", "no")]);
    p.c.keep_last(); // запуск закончился позже правки
    assert_eq!(fs::read_to_string(&path).unwrap(), p.text());
    for (bad, why) in [("# всё одной строкой\r[server]\r", "не прочитана"), ("[server]\0\0", "не прочитана"), ("\0\0", "файл пуст")]
    {
        fs::write(p.dir.join(NAME), bad).unwrap();
        assert!(p.c.poll().unwrap()[0].contains(why));
        assert!(fs::read_to_string(&path).unwrap().contains("dht = no"));
    }
    // запись не удалась: на месте временного файла папка
    fs::create_dir_all(p.dir.join("torrserver.conf.last.tmp/x")).unwrap();
    fs::write(p.dir.join(NAME), "[server]\nallow = home\n").unwrap();
    p.c.poll().unwrap();
    assert!(!path.exists());
}

/// «Только чтение»: копия действует, но на диске ничего не меняется.
#[test]
fn last_copy_read_only() {
    let p = page("[password]\npassword = п\n");
    p.c.keep_last();
    fs::write(p.dir.join(NAME), "").unwrap();
    let (c, notes) = Config::open_with(&p.dir, &[("server.read_only", "yes".into())], None).unwrap();
    assert!(c.now().module("password") && notes.iter().any(|n| n.contains("из копии")), "{notes:?}");
    assert!(c.refill(EXAMPLE).is_none() && p.text().is_empty());
    c.keep_last();
    assert!(p.dir.join("torrserver.conf.last").exists());
}

/// Сброс к заводским копия не отменяет: ни кнопка на странице, ни `--reset-settings`, ни удаление файла.
#[test]
fn reset_outlives_empty_file() {
    let start = "[server]\nport = 9000\n[password]\npassword = п\n[cache]\nsize = 2 GB\n[peers]\ndht = no\n";
    let empty = |p: &mut Page| {
        fs::write(p.dir.join(NAME), "").unwrap();
        p.again();
        p.c.refill(EXAMPLE).unwrap()
    };
    // кнопка: обычное всё, кроме порта, доступа, модулей и паролей (№32)
    let mut p = page(start);
    p.c.keep_last();
    p.c.commit(p.c.prepare_reset(Scope::All).unwrap()).unwrap();
    empty(&mut p);
    let v = p.c.now();
    assert_eq!((v.num("cache.size"), v.yes("peers.dht"), v.num("server.port"), v.module("password")), (67108864., true, 9000., true));
    let usual = page(EXAMPLE);
    for i in p.c.items().iter().filter(|i| i.key != "server.port") {
        assert_eq!(i.value, usual.item(&i.key).value, "{}", i.key);
    }
    // ключ: образец целиком, пароль тоже снят; прежнее — в .bak
    let mut p = page(start);
    p.c.keep_last();
    reset_files(&p.dir, EXAMPLE).unwrap();
    assert!(p.text() == EXAMPLE && !p.dir.join("torrserver.conf.last").exists());
    assert_eq!(fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap(), start);
    p.again();
    p.c.keep_last();
    assert!(empty(&mut p).contains("последние рабочие") && p.text() == EXAMPLE && !p.c.now().module("password"));
    // ключ при пустом файле: прежние настройки не пропадают
    let p = page(start);
    p.c.keep_last();
    fs::write(p.dir.join(NAME), "").unwrap();
    reset_files(&p.dir, EXAMPLE).unwrap();
    assert_eq!((p.text().as_str(), fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap().as_str()), (EXAMPLE, start));
    // то же с нулями; без копии прежние настройки только в .bak, и он цел
    for (left, copy) in [("\0\0\0", true), ("", false), ("\0", false)] {
        let p = page(start);
        fs::write(p.dir.join("torrserver.conf.bak"), if copy { "" } else { start }).unwrap();
        if copy {
            p.c.keep_last();
        }
        fs::write(p.dir.join(NAME), left).unwrap();
        reset_files(&p.dir, EXAMPLE).unwrap();
        assert_eq!((p.text().as_str(), fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap().as_str()), (EXAMPLE, start));
        assert!(!p.dir.join("torrserver.conf.last").exists());
    }
    // файл удалили
    let mut p = page(start);
    p.c.keep_last();
    fs::remove_file(p.dir.join(NAME)).unwrap();
    p.again();
    p.c.keep_last();
    assert!(empty(&mut p).contains("образец"));
}

/// Что остаётся от пароля после пустого файла, если копии нет: заданный на странице лежит отдельно и действует, а
/// вписанный в сам файл пропадает вместе с ним.
#[test]
fn password_after_empty_file() {
    let after = |mut p: Page| {
        assert!(p.c.now().module("password"));
        fs::write(p.dir.join(NAME), "").unwrap();
        let _ = fs::remove_file(p.dir.join("torrserver.conf.last"));
        p.again();
        let note = p.c.refill(EXAMPLE).unwrap();
        p.again();
        assert_eq!(p.c.now().module("password"), !note.contains("Пароль сейчас"), "{note}");
        p.c.now().module("password")
    };
    let p = page("[server]\nport = 8090\n");
    p.c.commit(p.c.prepare_modules(&BTreeMap::from([("password".to_string(), map(&[("password", "п")]))])).unwrap()).unwrap();
    assert!(after(p));
    assert!(!after(page("[password]\npassword = п\n")));
    assert!(!after(page("[modules]\npassword = yes\n")), "логины в accs.db сами пароль не включают, №76");
}

#[test]
fn hand_edits() {
    let p = page("[speed]\nthen = 100 Mbit\n");
    let write = |t: &str| fs::write(p.dir.join(NAME), t).unwrap();
    let rate = || p.c.now().engine().pace.unwrap().rules[0].speed.fixed * 8. / 1e6;
    assert_eq!(p.c.poll(), None);
    write("[speed]\nthen = 200 Mbit\n[server]\nas_torrserver = yes\nport = 9000\n[peers]\ndht = no\n");
    p.c.poll().unwrap();
    let v = p.c.now();
    assert!(rate() == 200. && v.yes("server.as_torrserver"));
    assert!(v.num("server.port") == 8090. && v.yes("peers.dht")); // не прерываем просмотр
    assert!(p.item("peers.dht").waiting && p.item("server.port").waiting);
    write("[speed]\nthen = 300 Mbi\n");
    assert!(p.c.poll().unwrap()[0].contains("Mbi"));
    assert_eq!((rate(), p.c.poll()), (200., None));
}

#[test]
fn good_copy_and_reset_files() {
    let mut p = page(SAMPLE);
    p.c.keep_good().unwrap();
    p.save(&[("server.port", "1")]);
    p.c.set_old(serde_json::json!({"PeersListenPort": 1})).unwrap();
    let new = p.text();
    assert!(restore_good(&p.dir).unwrap() && !restore_good(&p.dir).unwrap());
    assert_eq!((p.text().as_str(), fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap()), (SAMPLE, new));
    p.again();
    assert_eq!(p.c.now().num("peers.port"), 0.);
    p.c.default_old().unwrap();
    fs::write(p.dir.join("secrets.json"), "{}").unwrap();
    let was = p.text();
    reset_files(&p.dir, EXAMPLE).unwrap();
    assert_eq!((p.text().as_str(), fs::read_to_string(p.dir.join("torrserver.conf.bak")).unwrap()), (EXAMPLE, was));
    assert!(p.dir.join("settings.json.bak").exists() && p.dir.join("secrets.json.bak").exists());
    p.again();
}

/// Пароль, включённый после запуска, неудачный перезапуск не снимает.
#[test]
fn password_survives_bad_restart() {
    let mut p = page("[server]\nport = 8090\n[modules]\ndlna = yes\n");
    let set = |s: &str, k: &str, v: &str| BTreeMap::from([(s.to_string(), map(&[(k, v)]))]);
    p.c.commit(p.c.prepare_modules(&set("password", "password", "п")).unwrap()).unwrap();
    p.c.commit(p.c.prepare_modules(&set("modules", "password", "yes")).unwrap()).unwrap();
    p.c.commit(p.c.prepare_modules(&set("modules", "dlna", "no")).unwrap()).unwrap();
    p.c.set_section("waf", serde_json::json!({"a": 1})).unwrap();
    p.save(&[("server.port", "1")]);
    p.c.keep_good().unwrap();
    assert!(restore_good(&p.dir).unwrap());
    p.again();
    let v = p.c.now();
    assert_eq!((v.num("server.port"), v.module("password"), v.module("dlna")), (8090., true, false));
    assert_eq!((v.module_set("password")["password"].as_str(), p.c.section("waf")), ("п", Some(serde_json::json!({"a": 1}))));
}

#[test]
fn password_is_on_when_unsure() {
    let p = page("[Modules]\nPassword = Yes\n[Password]\nUser = я\n");
    assert!(p.c.now().module("password") && p.c.now().module_set("password")["user"] == "я");
    // файл есть, но не читается: на его месте папка
    let dir = folder();
    fs::create_dir_all(dir.join(NAME)).unwrap();
    let (c, notes) = Config::open_with(&dir, &[], None).unwrap();
    assert!(c.now().module("password") && notes.iter().any(|n| n.contains("пароль включён")), "{notes:?}");
    fs::remove_dir_all(&dir).unwrap();
    assert!(!page("").c.now().module("password"), "нет файла — нет и пароля");
}

/// Записанный пароль требуется и без строки `password = yes`; снимает его только явный отказ.
#[test]
fn recorded_password_is_on() {
    let on = |t: &str| page(t).c.now().module("password");
    assert!(
        on("[password]\nuser = я\npassword = п\n")
            && on("[password]\npassword = п\n")
            && on("[modules]\nweb = yes\n[password]\npassword = п\n")
    );
    assert!(!on("[password]\nuser = я\n") && !on("[password]\nuser = я\npassword =\n") && !on("[password]\n#password = п\n"));
    for no in ["n", "no", "off", "False", "нет"] {
        assert!(!on(&format!("[modules]\npassword = {no}\n[password]\nuser = я\npassword = п\n")), "{no}");
    }
    let set = |s: &str, k: &str, v: &str| BTreeMap::from([(s.to_string(), map(&[(k, v)]))]);
    // смена на странице уносит пароль из файла в secrets.json, стереть его, не выключив, нельзя
    let mut p = page("[password]\nuser = я\npassword = п\n");
    assert!(
        p.c.prepare_modules(&set("password", "password", "")).is_err() && p.c.prepare_modules(&set("password", "user", "a:b")).is_err()
    );
    p.c.commit(p.c.prepare_modules(&set("password", "password", "новый")).unwrap()).unwrap();
    assert!(p.text().contains("password = yes"), "потеря secrets.json не должна открыть сервер: {}", p.text());
    assert!(!p.text().contains("п\n[") && p.c.now().module("password") && p.c.now().module_set("password")["password"] == "новый");
    p.again();
    assert!(p.c.now().module("password"));
    // неудачный перезапуск не снимает его
    p.save(&[("server.port", "1")]);
    p.c.keep_good().unwrap();
    fs::write(p.dir.join(NAME), "").unwrap();
    fs::write(p.dir.join("secrets.json"), "{}").unwrap();
    assert!(restore_good(&p.dir).unwrap());
    p.again();
    assert!(p.c.now().module("password") && p.c.now().module_set("password")["password"] == "новый");
    p.c.commit(p.c.prepare_modules(&set("modules", "password", "no")).unwrap()).unwrap();
    p.again();
    assert!(!p.c.now().module("password") && p.c.now().module_set("password")["password"] == "новый");
    p.c.commit(p.c.prepare_modules(&set("password", "password", "")).unwrap()).unwrap();
    // отмена включения выключает, хотя сам пароль остаётся записан
    let p = page("[server]\nport = 8090\n");
    let both = [set("modules", "password", "yes"), set("password", "password", "п")].into_iter().flatten().collect();
    p.c.commit(p.c.prepare_modules(&both).unwrap()).unwrap();
    assert!(p.c.now().module("password"));
    let told = |p: &Page| p.c.undo_lines().into_iter().find(|l| l.key == "modules.password").map(|l| (l.now, l.then));
    let yes_no = Some(("yes".to_string(), "no".to_string()));
    assert_eq!(told(&p), yes_no);
    p.c.commit(p.c.prepare_undo().unwrap()).unwrap();
    assert!(!p.c.now().module("password"), "{}", p.text());
    // пароль вписан руками без строки в [modules]: отмена, которая его уберёт, говорит об этом
    let p = page("[server]\nport = 8090\n");
    p.save(&[("peers.dht", "no")]);
    fs::write(p.dir.join(NAME), "[server]\nport = 8090\n[password]\npassword = п\n").unwrap();
    assert!(p.c.password_in_file());
    assert_eq!(told(&p), yes_no);
    assert!(p.c.prepare_modules(&set("modules", "password", "nope")).is_err());
}

/// Строка пароля или списка, которая из-за опечатки не действует, доступ не открывает.
#[test]
fn typo_does_not_open() {
    for text in [
        "[modules]\npassword yes",
        "[modules]\nPasswrd = yes",
        "[module]\npassword = yes",
        "[modules\npassword = yes",
        "[server]\nport = 8090\n[modules\npassword = yes",
        "[modules]\npassword = no\ndlna = no\n[modules]\npassword = yes",
        "[modul]\npassword = yes\n[modules]\npassword = no",
        "password = yes",
        "[vars]\np = 1\n[modules\npassword = yes",
        "[vars]\npassword = yes",
        "[password]\nuser = a\n[modules\npassword = yes",
        "[modules]\npasword = 1",
        "[modules]\npasswd: yes",
        "[modul]\npassword = \"yes\"",
        "[modules] password = yes",
        "[password]\npassword = тайна\nmodules]\npassword = yes",
        "[password]\npassword = тайна\nmodules\npassword = yes",
        "[modules]\npassword",
        "[modules]\n\"password\" = yes",
        "[modules]\n- password: yes",
        "[modules]\nрassword = yes",
        "[modules]\n\u{200b}password = yes",
        "[modules]\nmodules.password = yes",
        "[modules]\nhttpauth = yes",
        "[modules]\nпароль = yes",
        "[modules\npassword = 1",
        "[modul]\npassword = yess",
        "password = 1",
        "[password]\nuser = я\npasword = п",
        "[password]\npass = п",
        "[password]\nпароль = п",
        "[password]\n\"password\" = п",
        "[password]\npassword: п",
        "[password]\npassword: п]",
        "[password]\npassword: сек=рет",
        "[password]\npassword п",
        "[password]\npassword п=",
        "[password]\npassword =\npassword = п",
        "[password]\npasword = п\n[modules]\nweb = yes",
    ] {
        let p = page(text);
        let all = p.c.problems().join("\n");
        assert!(p.c.now().module("password") && all.contains("Считаем, что пароль включён"), "{text}: {all}");
    }
    for text in [
        "[modules]\npassword = no\n[password]\npassword = yes1\npasword = yes2",
        "[module]\npassword = no",
        "[module]\n#password = yes\nweb = yes",
        "[modules]\nпароль = нет",
        "[modules]\npasword = no",
        "[modules] password = no",
        "[network]\nproxy_password = yT7",
        "[network]\npassive = 2",
        "[password]\npassword: п\n[modules]\npassword = no",
        "[password]\npassword =",
        "[password]\npassword = \"\"",
        "[password]\npassword =\npassword =",
        "[password]\npasword =",
        "[password]\nuser: passat",
        "[password]\npassword: no",
        "[password]\npassword no",
        "[password]\npasword = no",
        "[password]\nпароль: Нет",
        "[password]\npassword: \"off\"",
    ] {
        assert!(!page(text).c.now().module("password"), "{text}");
    }
    for text in [
        "[dnla]\nallow = 10.0.0.1",
        "[dlna\nallow = 10.0.0.1",
        "[discovery]\nname = a\nallow = 10.0.0.1",
        "[server]\nallow = home\n[dlna\nallow = 10.0.0.1",
        "[vars]\nallow = 10.0.0.1",
        "[dlna\nallow: 10.0.0.1",
        "[dlna] allow = 10.0.0.1",
        "[dlna]\nname = a\npassword\nallow = 10.0.0.1",
        "[dlna password]\nallow = 10.0.0.1",
        "[pasword] allow = 10.0.0.1",
    ] {
        assert!(page(text).c.now().module_set("dlna").contains_key("error"), "{text}");
    }
    assert!(!page("[server]\nallow = 10.0.0.1").c.now().module_set("dlna").contains_key("error"));
}

/// Опечатка в заголовке `[password]`: раздел действует, и записанный пароль подходит. Раньше сервер оставался открытым.
#[test]
fn typo_in_the_password_header() {
    for head in ["[pasword]", "[passwords]", "[Пароль]", "[рassword]", "[password", "password]", "password", "[passwrod", "[pasword] #"]
    {
        for before in ["", "[server]\nport = 8090\n"] {
            let p = page(&format!("{before}{head}\nuser = a\npassword = тайна\n[peers]\ndht = no"));
            let (now, all) = (p.c.now(), p.c.problems().join("\n"));
            assert!(now.module("password") && !now.yes("peers.dht"), "{head}: {all}");
            assert_eq!(now.module_set("password").get("password").map(String::as_str), Some("тайна"), "{head}");
            assert!(all.contains("Считаем разделом [password]") && !all.contains("тайна"), "{head}: {all}");
        }
        assert!(!page(&format!("{head}\nuser = a\npassword =")).c.now().module("password"), "{head}: пароля нет");
        assert!(!page(&format!("{head}\npassword = тайна\n[modules]\npassword = no")).c.now().module("password"), "{head}: отказ главнее");
    }
    for text in ["[pasword]\nauth = yes", "[password] auth = yes"] {
        assert!(page(text).c.now().module("password"), "{text}");
    }
    // Пароль попал в сам заголовок: какой он, не поймём, поэтому не пускаем никого.
    for text in ["[password: тайна]", "[password = тайна]", "[password] password = тайна", "[pasword] password: тайна"]
    {
        let p = page(text);
        let all = p.c.problems().join("\n");
        assert!(p.c.now().module("password") && !all.contains("тайна"), "{text}: {all}");
    }
    assert!(!page("[passwd]\nport = 1\n[server]\nport = 9000").c.now().module("password"));
}

/// Пароль вписан не в `[password]`: какой он, не гадаем, но сервер не открыт (решение владельца от 28.12.2026).
#[test]
fn password_in_a_wrong_section() {
    for text in [
        "[server]\npassword = тайна",
        "[server] password = тайна",
        "[server]\npasswrd = тайна",
        "[access] password: тайна",
        "[password]\nuser = я\n[server] password = тайна",
        "[server]\npassword: тайна]",
        "[server]\nport = 8090\npassword: тайна",
        "[https]\npassword = тайна",
        "[https]\nPassword = \"тайна\"",
        "[dlna]\nname = a\nпароль = тайна",
        "[telegram]\npasword = тайна",
        "[vars]\npassword = тайна",
        "[access]\nuser = я\npassword = тайна",
        "[server]\npassword = тайна\n[password]\nuser = я",
        "[server]\npassword = тайна\n[password]\npassword =",
    ] {
        let p = page(text);
        let (now, all) = (p.c.now(), p.c.problems().join("\n"));
        let line = text.lines().position(|l| l.contains("тайна")).unwrap() + 1;
        assert!(now.module("password") && now.module_set("password").get("password").is_none_or(String::is_empty), "{text}: {all}");
        assert!(all.contains(&format!("строка {line}: похоже на пароль сервера")) && !all.contains("тайна"), "{text}: {all}");
        // Копия `.last` берётся вместе с ошибкой: файл опустел, а сервер по-прежнему закрыт.
        p.c.keep_last();
        fs::write(p.dir.join(NAME), "").unwrap();
        let (again, notes) = Config::open(&p.dir, &[]).unwrap();
        assert!(again.now().module("password") && notes.join("").contains("похоже на пароль сервера"), "{text}: {notes:?}");
        // Строку перенесли — раздел [password] действует, и в списке отмены пароля не видно.
        fs::write(p.dir.join(NAME), "[password]\npassword = п\n").unwrap();
        assert!(!format!("{:?}", p.c.undo_lines()).contains("тайна"), "{text}");
    }
    for text in [
        "[server]\npassword = тайна\n[modules]\npassword = no",
        "[server]\npassword = no",
        "[server]\npassword =",
        "[server]\n#password = тайна",
    ] {
        assert!(!page(text).c.now().module("password"), "{text}");
    }
    let good = page("[server]\npassword = тайна\n[password]\npassword = п");
    assert_eq!(good.c.now().module_set("password")["password"], "п");
    assert!(!good.c.problems().join("").contains("похоже на пароль сервера"));
}

/// Пароль, написанный с ошибкой, не попадает ни в журнал, ни на страницу.
#[test]
fn mistyped_password_is_not_shown() {
    for line in ["password: сек=рет", "password сек=рет", "сек=рет\nсек=рет", "password: сек=рет\npassword: сек=рет", "password: рет]"]
    {
        let got = problems(&format!("[password]\n{line}\n"));
        assert!(!got.is_empty() && !got.contains("сек") && !got.contains("рет"), "{line}: {got}");
    }
    let p = page("[password]\npassword: сек=рет\n");
    p.save(&[("peers.dht", "no")]);
    fs::write(p.dir.join(NAME), "[peers]\ndht = no\n").unwrap();
    let shown = format!("{:?}{:?}", p.c.undo_lines(), p.c.problems());
    assert!(shown.contains("modules.password") && !shown.contains("сек"), "{shown}");
}

/// Имя с двоеточием — уже кусок значения: его не показываем ни в каком разделе.
#[test]
fn colon_name_is_not_shown() {
    for text in [
        "[modules]\npassword: сек=рет",
        "[server]\npassword: сек=рет\npassword: сек=рет",
        "[network]\nproxy: socks5://u:сек=рет@h",
        "[search_torznab]\nkey: сек=",
        "[dlna]\nallow: сек=рет",
        "[vars]\nключ: сек=рет",
        "[password: сек]\nuser = я",
        "[password = сек]",
    ] {
        let p = page(text);
        fs::write(p.dir.join("torrserver.conf.bak"), "").unwrap();
        let shown = format!("{:?}{:?}{:?}", p.c.problems(), p.c.undo_lines(), p.c.now().module_set("dlna"));
        assert!(shown.contains("строка") && !shown.contains("сек") && !shown.contains("рет"), "{text}: {shown}");
    }
    assert!(problems("[network]\nproxi = x").contains("[network] proxi") && problems("[сеть]").contains("[сеть]"));
}

/// `password = #тайна`: решётка после пробела начинает пояснение. Пароль не включается, но журнал об этом говорит.
#[test]
fn hash_password_is_told() {
    let told = |text: &str| {
        let p = page(text);
        let notes = Config::open_with(&p.dir, &[], None).unwrap().1.join("\n");
        assert!(!notes.contains("тайна"), "{notes}");
        (p.c.now().module("password"), notes.contains("в кавычках"))
    };
    assert_eq!(told("[password]\npassword = #тайна\n"), (false, true));
    assert_eq!(told("[password]\npassword = \"#тайна\"\n"), (true, false));
    assert_eq!(told("[modules]\npassword = no\n[password]\npassword =\n"), (false, false));
    assert_eq!(told("[password]\nuser = я\n"), (false, false));
}

/// Файл в UTF-16 — это непрочитанный файл, а неудачный перезапуск не подменяет его пустым.
#[test]
fn unread_file_stays() {
    let dir = folder();
    let bytes: Vec<u8> = "\u{feff}[modules]\r\npassword = yes\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    fs::write(dir.join(NAME), &bytes).unwrap();
    let (c, notes) = Config::open_with(&dir, &[], None).unwrap();
    assert!(c.now().module("password") && c.now().module_set("dlna").contains_key("error") && notes[0].contains("UTF-16"), "{notes:?}");
    fs::write(dir.join(NAME), "[modules]\npassword = yes\n").unwrap();
    c.keep_good().unwrap();
    restore_good(&dir).unwrap();
    assert!(Config::open_with(&dir, &[], None).unwrap().0.now().module("password"));
    fs::remove_dir_all(&dir).unwrap();
}

/// Сброс открывает сервер, который заперла строка с ошибкой или файл в UTF-16.
#[test]
fn reset_unlocks() {
    let wide: Vec<u8> = "[modules]\npassword = yes\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
    for text in [&wide[..], b"[modules]\npassword yes\n", b"[modules\npassword = yes\n"] {
        let dir = folder();
        fs::write(dir.join(NAME), text).unwrap();
        assert!(Config::open_with(&dir, &[], None).unwrap().0.now().module("password"));
        reset_files(&dir, EXAMPLE).unwrap();
        assert!(!Config::open_with(&dir, &[], None).unwrap().0.now().module("password"), "{:?}", fs::read_to_string(dir.join(NAME)));
        fs::remove_dir_all(&dir).unwrap();
    }
}

/// Вписанное руками перед неудачным перезапуском тоже остаётся.
#[test]
fn good_copy_keeps_new_protection() {
    let p = page("[server]\nport = 8090\n");
    fs::write(p.dir.join(NAME), "[server]\nport = 1\nallow = 192.168.1.5\n[modules]\npassword = yes\n[password]\nuser = я\npassword = п\n")
        .unwrap();
    p.c.keep_good().unwrap();
    assert!(restore_good(&p.dir).unwrap());
    let v = Config::open_with(&p.dir, &[], None).unwrap().0.now();
    assert!(v.module("password") && v.module_set("password")["password"] == "п");
    assert_eq!((v.num("server.port"), v.list("server.allow").to_vec()), (8090., vec!["192.168.1.5".to_string()]));
}

/// Пароль, который включила строка с ошибкой, неудачный перезапуск не снимает.
#[test]
fn good_copy_keeps_password() {
    let p = page("[module]\npassword = yes\n");
    p.c.keep_good().unwrap();
    fs::write(p.dir.join(NAME), "").unwrap();
    assert!(restore_good(&p.dir).unwrap());
    assert!(Config::open_with(&p.dir, &[], None).unwrap().0.now().module("password"));
}

/// Сломанный заголовок рядом: строка со страницы либо действует, либо не принята.
#[test]
fn saved_line_works() {
    for text in ["[server]\nport = 8090\n[dlna\nname = tv\n", "[server]\nport = 8090\nmodules]\ndlna = no\n"] {
        let mut p = page(text);
        p.save(&[("server.allow", "192.168.1.5"), ("server.read_only", "no")]);
        p.again(); // действует после перезапуска
        assert_eq!(p.c.now().list("server.allow"), ["192.168.1.5"], "{}", p.text());
    }
    let p = page("[server]\nAllow = 192.168.1.5\n");
    assert_eq!(p.c.now().list("server.allow"), ["192.168.1.5"]);
    p.save(&[("server.allow", "192.168.1.6")]);
    assert_eq!(p.text(), "[server]\nAllow = 192.168.1.6\n");
    // невозможный адрес не сохраняется, и сказано, что в нём не так
    for (name, val, want) in [
        ("server.allow", "192.168.500.0/24", "Ошибка: адреса 192.168.500.0 не бывает: 500 больше 255"),
        ("server.allow", "192.168.1.0/40", "Ошибка: маска /40 невозможна, бывает от 0 до 32"),
        ("server.allow", "fd00::/129", "Ошибка: маска /129 невозможна, бывает от 0 до 128"),
        ("server.listen", "192.168.1.300", "Ошибка: адреса 192.168.1.300 не бывает: 300 больше 255"),
    ] {
        let Err(Refused::Bad(b)) = p.c.prepare(&map(&[(name, val)])) else { panic!("{val} принято") };
        assert_eq!(b[name], want);
    }
    let set = BTreeMap::from([("dlna".to_string(), map(&[("allow", "192.168.500.0/24")]))]);
    let Err(Refused::Bad(b)) = p.c.prepare_modules(&set) else { panic!("принято") };
    assert!(b["dlna.allow"].starts_with("Ошибка: адреса 192.168.500.0 не бывает"), "{b:?}");
}

/// Непонятное значение у обычно выключенного модуля не оставляет его включённым из приложения.
#[test]
fn unclear_switch_is_the_usual_one() {
    let dir = folder();
    fs::write(dir.join("settings.json"), r#"{"BitTorr":{"EnableDLNA":true}}"#).unwrap();
    assert!(Config::open_with(&dir, &[], None).unwrap().0.now().module("dlna"));
    fs::write(dir.join(NAME), "[modules]\ndlna = 0\n").unwrap();
    assert!(!Config::open_with(&dir, &[], None).unwrap().0.now().module("dlna"));
    // ошибка в настройках приложения не стирает список из соседнего раздела, и после перезапуска тоже
    fs::write(dir.join("settings.json"), r#"{"BitTorr":{"CacheSize":"64"},"waf":{"whitelist":["192.168.1.5"]}}"#).unwrap();
    for _ in 0..2 {
        let c = Config::open_with(&dir, &[], None).unwrap().0;
        assert_eq!(c.section("waf"), Some(serde_json::json!({"whitelist": ["192.168.1.5"]})));
    }
    // старый Mac: весь файл — одна строка
    fs::write(dir.join(NAME), "# моё\r[modules]\rpassword = yes\r").unwrap();
    assert!(Config::open_with(&dir, &[], None).unwrap().0.now().module("password"));
    fs::remove_dir_all(&dir).unwrap();
}

/// Регистр имён модулей не важен и при правке со страницы.
#[test]
fn page_edits_any_case() {
    let p = page("[modules]\nPassword = no\n[dlna]\nAllow = home\n");
    let set = BTreeMap::from([("modules".to_string(), map(&[("password", "yes")])), ("dlna".to_string(), map(&[("allow", "all")]))]);
    p.c.commit(p.c.prepare_modules(&set).unwrap()).unwrap();
    assert_eq!(p.text(), "[modules]\nPassword = yes\n[dlna]\nAllow = all\n");
}

#[test]
fn closed_file() {
    let p = page("[server]\nport = 8090\n");
    let path = p.dir.join(NAME);
    let mut perm = fs::metadata(&path).unwrap().permissions();
    perm.set_readonly(true);
    fs::set_permissions(&path, perm.clone()).unwrap();
    if fs::OpenOptions::new().write(true).open(&path).is_ok() {
        return; // root пишет куда угодно
    }
    let r = p.c.commit(p.c.prepare(&map(&[("server.port", "9000")])).unwrap());
    assert!(matches!(&r, Err(SaveError::Locked(l)) if l == "[server]\nport = 9000"), "{r:?}");
    p.save(&[("cache.size", "1 GB")]); // такая настройка есть и в settings.json
    assert_eq!((p.saved()["CacheSize"].as_i64(), p.c.now().num("cache.size")), (Some(1 << 30), 1073741824.));
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    fs::set_permissions(&path, perm).unwrap();
}

#[test]
fn read_only() {
    let p = page("[server]\nread_only = yes\n");
    p.c.set_old(serde_json::json!({"DisableUTP": true})).unwrap();
    assert!(p.c.now().yes("peers.utp") && !p.dir.join("settings.json").exists());
    assert!(p.c.commit(p.c.prepare(&map(&[("cache.size", "1 GB")])).unwrap()).is_err());
    assert!(p.c.items().iter().all(|i| !i.edit));
}

/// Нечитаемое не затираем.
#[test]
fn spoiled_secrets() {
    let dir = folder();
    fs::write(dir.join("secrets.json"), "{\"a").unwrap();
    let (_, notes) = Config::open_with(&dir, &[], None).unwrap();
    assert!(notes[0].contains("secrets.json") && dir.join("secrets.json.bad").exists());
    fs::remove_dir_all(dir).unwrap();
}

/// Прокси вписан с ошибкой: качалка получает адрес, с которым в сеть не выйдет, а не «без прокси».
#[test]
fn broken_proxy_is_not_no_proxy() {
    let proxy = |text: &str| page(&format!("[network]\n{text}\n")).c.now().engine().proxy.map(|p| (p.url, p.mode));
    let lost = Some((String::new(), ts_contract::ProxyMode::All));
    assert_eq!(proxy("proxy = sock5://h:1"), lost);
    assert_eq!(proxy("proxy = socks5://h:1\nproxy_mode = ful"), lost);
    assert_eq!((proxy("proxy_mode = ful"), proxy("")), (None, None));
    assert_eq!(proxy("proxy = socks5://h:1").unwrap().1, ts_contract::ProxyMode::Trackers);
}

/// Без файла настроек качалка получает те же числа, что зашиты в ней самой: иначе настройка с обычным значением
/// меняла бы поведение.
#[test]
fn usual_numbers_are_those_of_the_engine() {
    let dir = folder();
    let c = Config::open_with(&dir, &[], None).unwrap().0;
    assert_eq!(c.now().engine().tuning, ts_contract::Tuning::default());
    let _ = fs::remove_dir_all(&dir);
}

/// Настройки, которых больше нет, в старом файле не мешают: ни замечаний, ни отказа принять правку.
#[test]
fn old_files_keep_working_without_dropped_settings() {
    let old = Conf::parse("[known_peers]\ngood_timeout = 5 s\ngood_queue = 100\n[expert]\nstream_buffer = чушь\nreserve = 300\n");
    assert!(old.problems.is_empty(), "{:?}", old.problems);
    let dir = folder();
    fs::write(dir.join(NAME), "[expert]\nstream_buffer = 2 MB\nreserve = 300\n").unwrap();
    let c = Config::open_with(&dir, &[], None).unwrap().0;
    assert_eq!(c.now().num("expert.reserve"), 300.0);
    assert!(c.items().iter().all(|i| !crate::keys::GONE.contains(&i.key.as_str())), "на странице их нет");
    let ch = c.prepare(&map(&[("expert.trials", "7")])).unwrap();
    c.commit(ch).unwrap();
    let text = fs::read_to_string(dir.join(NAME)).unwrap();
    assert!(text.contains("stream_buffer = 2 MB") && text.contains("trials"), "{text}");
    assert_eq!(Conf::parse("[expert]\nstream_bufer = 1 MB\n").problems.len(), 1, "об опечатке по-прежнему говорим");
    let _ = fs::remove_dir_all(&dir);
}
