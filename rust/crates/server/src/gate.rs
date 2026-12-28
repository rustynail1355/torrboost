//! Общая проверка до выбора адреса: модули `sitefilter` и `password`. Они живут здесь, а не в своих
//! крейтах: включённый пароль должен закрывать сервер и тогда, когда модуль не запустился.
//!
//! Новая ручка закрыта паролем сама. Что открыто и без него, перечислено в `stranger.rs`.

use crate::sites::Sites;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, RwLock};
use ts_conf::{Config, Values};
use ts_http::{Request, Response};

/// Обычное значение строки `user`.
const USER: &str = "admin";

/// `None` — модуль выключен.
#[derive(Default)]
pub struct Gate {
    sites: RwLock<Option<Arc<Sites>>>,
    logins: RwLock<Option<Arc<Logins>>>,
    /// Когда в журнал писали об отказе, чтобы чужой перебор его не забил.
    told_site: AtomicU64,
    told_login: AtomicU64,
}

fn get<T>(l: &RwLock<Option<Arc<T>>>) -> Option<Arc<T>> {
    l.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn put<T>(l: &RwLock<Option<Arc<T>>>, v: Option<T>) {
    *l.write().unwrap_or_else(|e| e.into_inner()) = v.map(Arc::new);
}

/// Не чаще раза в минуту.
fn tell(last: &AtomicU64, text: impl FnOnce() -> String) {
    let (now, was) = (crate::zeros::now(), last.load(Relaxed));
    if now.abs_diff(was) >= 60 && last.compare_exchange(was, now, Relaxed, Relaxed).is_ok() {
        crate::log!("{}", text());
    }
}

impl Gate {
    pub fn new(conf: &Config, dir: &Path) -> Gate {
        let g = Gate::default();
        g.sync(None, conf, dir);
        g
    }

    /// Приводит проверку к настройкам. `was` — прежние: что не изменилось, не трогаем.
    pub fn sync(&self, was: Option<&Values>, conf: &Config, dir: &Path) {
        let now = conf.now();
        let same = |id: &str| was.is_some_and(|w| w.module(id) == now.module(id) && w.module_set(id) == now.module_set(id));
        if !same("password") {
            let logins = now.module("password").then(|| {
                let (l, note) = Logins::read(&now.module_set("password"), dir);
                note.into_iter().for_each(|n| crate::log!("{n}"));
                if l.0.is_empty() {
                    crate::log!(
                        "ОШИБКА: пароль включён, а логины не заданы: сервер не пустит никого. Впишите password в раздел [password]"
                    );
                }
                l
            });
            if logins.is_none() && !Logins::read(&BTreeMap::new(), dir).0.0.is_empty() {
                crate::log!("В accs.db есть логины, но пароль выключен и не спрашивается: включает его password = yes в разделе [modules]");
            }
            put(&self.logins, logins);
        }
        if !same("sitefilter") {
            self.reload_sites(conf, dir);
        }
    }

    pub fn reload_sites(&self, conf: &Config, dir: &Path) {
        let now = conf.now();
        let more = now.module_set("sitefilter").remove("sites").unwrap_or_default();
        put(&self.sites, (ts_modules::HAS_SITEFILTER && now.module("sitefilter")).then(|| Sites::load(conf, dir, &more)));
    }

    pub fn sites(&self) -> Option<Arc<Sites>> {
        // Постоянная впереди: в сборке без модуля его код не нужен и в программу не попадёт.
        if ts_modules::HAS_SITEFILTER { get(&self.sites) } else { None }
    }

    /// Запрещённому адресу достаётся одно из немногих мест для чужих; сам отказ пишет `blocked`.
    pub fn banned(&self, ip: IpAddr) -> bool {
        self.sites().is_some_and(|s| s.banned(ip))
    }

    /// Запрещённые сайт или адрес. Ответ — как у TorrServer, без разрешений для чужих страниц.
    pub fn blocked(&self, r: &Request) -> Option<Response> {
        let why = self.sites()?.blocked(r)?;
        tell(&self.told_site, || format!("Отказ по запрету сайтов (не чаще раза в минуту): {why}"));
        Some(Response::text(403, "Banned"))
    }

    /// Можно ли этому запросу всё: пароль выключен или верен.
    pub fn trusted(&self, r: &Request) -> bool {
        let Some(l) = get(&self.logins) else { return true };
        let given = r.header("Authorization");
        let ok = l.fit(given);
        if !ok && given.is_some() {
            tell(&self.told_login, || format!("Неверный пароль (не чаще раза в минуту): {}", r.from.ip().to_canonical()));
        }
        ok
    }

    /// Просьба ввести пароль. Заголовок — слово в слово как у TorrServer: приложения к нему привыкли.
    pub fn ask(&self) -> Response {
        let resp = Response::new(401).with("WWW-Authenticate", "Basic realm=Authorization Required");
        match get(&self.logins) {
            Some(l) if l.0.is_empty() => {
                let why = "Пароль включён, а логины не заданы. Впишите password в раздел [password] файла torrserver.conf и перезапустите сервер. Если пароль вы не включали, причина — в журнале сервера.\n";
                resp.with("Content-Type", "text/plain; charset=utf-8").bytes(why.into())
            }
            _ => resp,
        }
    }
}

/// Пароль включён, а войти не с чем. Со страницы такое не записываем: исправить можно было бы только в файле.
pub fn locks_out(v: &Values, dir: &Path) -> bool {
    v.module("password") && !has_logins(v, dir)
}

/// Задан ли хоть один логин, пусть пароль и выключен.
pub fn has_logins(v: &Values, dir: &Path) -> bool {
    !Logins::read(&v.module_set("password"), dir).0.0.is_empty()
}

/// Кого пускать: base64 от «имя:пароль», то есть то, что пришлёт браузер.
struct Logins(Vec<String>);

impl Logins {
    /// Из раздела `[password]` и файла `accs.db`. Негодный файл не добавляет никого.
    fn read(set: &BTreeMap<String, String>, dir: &Path) -> (Logins, Option<String>) {
        let (mut all, mut note) = (BTreeMap::new(), None);
        match std::fs::read(dir.join("accs.db")) {
            // Текст ошибки не показываем: в нём может быть кусок пароля.
            Ok(b) => match serde_json::from_slice::<Option<BTreeMap<String, String>>>(&b) {
                Ok(m) => all = m.unwrap_or_default(),
                Err(e) => note = Some(format!("ОШИБКА: accs.db не разобран, строка {}: логины из него не действуют", e.line())),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => note = Some(format!("ОШИБКА: accs.db не прочитан, логины из него не действуют: {e}")),
        }
        let line = |k: &str| set.get(k).map(String::as_str).filter(|v| !v.is_empty());
        if let Some(pass) = line("password") {
            all.insert(line("user").unwrap_or(USER).into(), pass.into());
        }
        let full = all.iter().filter(|(user, pass)| !user.is_empty() && !pass.is_empty());
        (Logins(full.map(|(user, pass)| base64(format!("{user}:{pass}").as_bytes())).collect()), note)
    }

    fn fit(&self, header: Option<&str>) -> bool {
        let given = header.and_then(|h| h.trim().split_once(' ')).filter(|(kind, _)| kind.eq_ignore_ascii_case("basic"));
        let given = given.map_or("", |(_, v)| v.trim());
        // Без выхода на первом совпадении: по времени ответа не видно ни сколько логинов, ни какой подошёл.
        self.0.iter().fold(false, |ok, want| ok | same(given, want))
    }
}

/// Сравнение, время которого зависит только от длины присланного.
fn same(given: &str, want: &str) -> bool {
    let want = want.as_bytes();
    let mut diff = given.len() ^ want.len();
    for (i, b) in given.bytes().enumerate() {
        diff |= black_box(usize::from(b ^ want[i % want.len()]));
    }
    black_box(diff) == 0
}

fn base64(b: &[u8]) -> String {
    const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = c.iter().fold(0, |n, b| n << 8 | usize::from(*b)) << (8 * (3 - c.len()));
        (0..4).for_each(|i| out.push(if i <= c.len() { SIGNS[n >> (18 - 6 * i) & 63] as char } else { '=' }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logins() {
        let dir = std::env::temp_dir().join(format!("ts-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let set = |l: &[(&str, &str)]| l.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<BTreeMap<_, _>>();
        let fits = |l: &Logins, who: &str| l.fit(Some(&format!("Basic {}", base64(who.as_bytes()))));
        assert_eq!(["", "a", "ab", "abc"].map(|s| base64(s.as_bytes())), ["", "YQ==", "YWI=", "YWJj"]);

        let l = Logins::read(&set(&[("password", "слово: два")]), &dir).0;
        assert!(fits(&l, "admin:слово: два") && !fits(&l, "admin:слово") && !fits(&l, "admin:") && !fits(&l, ""));
        let good = base64("admin:слово: два".as_bytes());
        for h in [format!("basic {good}"), format!("BASIC  {good} ")] {
            assert!(l.fit(Some(&h)), "{h}");
        }
        for h in [good.clone(), format!("Bearer {good}"), format!("Basic {good}{good}"), format!("Basic {}", &good[..8]), "Basic".into()] {
            assert!(!l.fit(Some(&h)), "{h}");
        }
        assert!(!l.fit(None));

        std::fs::write(dir.join("accs.db"), r#"{"дом":"секрет 1","пусто":"","":"x"}"#).unwrap();
        let (l, note) = Logins::read(&set(&[("user", "я"), ("password", "п")]), &dir);
        assert!(note.is_none() && l.0.len() == 2 && fits(&l, "дом:секрет 1") && fits(&l, "я:п"));
        assert!(!fits(&l, "пусто:") && !fits(&l, ":x") && !fits(&l, "я:секрет 1"));
        // испорченный файл не открывает сервер и не попадает в журнал
        std::fs::write(dir.join("accs.db"), r#"{"дом": секрет}"#).unwrap();
        let (l, note) = Logins::read(&set(&[]), &dir);
        assert!(l.0.is_empty() && !note.unwrap().contains("секрет"));
        std::fs::write(dir.join("accs.db"), "null").unwrap();
        assert!(Logins::read(&set(&[]), &dir).0.0.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
