//! Настройки по сети: `/settings` для приложений, `/conf` и `/restart` для веб-страницы. Странице
//! чужого сайта менять настройки нельзя, а читать `/settings` можно, но без ключей.

use crate::app::{App, Exit, Fields, error, json};
use crate::guard::danger;
use crate::modules::changes;
use serde_json::{Value, json as js};
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering::Relaxed;
use ts_conf::{Apply, Change, Refused, SaveError, Scope, Values};
use ts_contract::Settings;
use ts_http::{Request, Response};

type Answer = Result<Response, Response>;

pub fn engine(v: &Values, own_port: u16) -> Settings {
    let e = v.engine();
    // Сервер открыт только этому компьютеру — и о раздачах соседям по сети не рассказываем.
    let lpd = e.lpd && !ts_sys::lan::only_here(&crate::home::listen(v));
    Settings { own_port, lpd, ..e }
}

/// Подсеть списка `allow` и домашние сети по умолчанию — те же, что решают, кого пускать.
fn cuts_off(allow: &[String], r: &Request) -> bool {
    !crate::guard::Guard::new(allow).is_ok_and(|g| g.allowed(r.from.ip()))
}

pub(crate) fn refused(r: Refused) -> Response {
    match r {
        Refused::Bad(b) => Response::json(400, js!({"error": "значения не приняты", "errors": b}).to_string()),
        Refused::Other(e) => error(409, &e),
    }
}

pub(crate) fn unsaved(e: SaveError) -> Response {
    match e {
        SaveError::Locked(lines) => {
            Response::json(409, js!({"error": "torrserver.conf открыт только для чтения", "lines": lines}).to_string())
        }
        SaveError::Other(e) => error(500, &e),
    }
}

impl App {
    pub(crate) fn settings(&self, r: &mut Request) -> Answer {
        let q = Fields::read(r)?;
        // Модуль мог перестать ждать, пока настройки менял другой: поздняя запись стёрла бы чужую.
        let late = || if r.cancelled() { Err(error(503, "the request is cancelled")) } else { Ok(()) };
        match q.text("action")?.as_str() {
            "get" => return Ok(json(&self.conf.old(danger(r).is_ok()))),
            "set" => {
                danger(r)?;
                let sets = q.0.get("sets").filter(|s| !s.is_null()).ok_or_else(|| error(400, "sets is empty"))?;
                let taken = |(k, v): (&String, &Value)| k.eq_ignore_ascii_case("SslPort") && v.as_i64() == Some(self.own_port.into());
                if self.conf.now().module("https") && sets.as_object().is_some_and(|m| m.iter().any(taken)) {
                    return Err(error(400, "SslPort: этот порт занят обычным HTTP"));
                }
                self.changed(|| late().and_then(|()| self.conf.set_old(self.own_cert(sets.clone())).map_err(|e| error(400, &e))))?;
            }
            "def" => {
                danger(r)?;
                self.changed(|| late().and_then(|()| self.conf.default_old().map_err(|e| error(500, &e))))?;
            }
            _ => return Err(Response::new(400)),
        }
        Ok(Response::new(200))
    }

    /// Пути сертификата приложения присылают вместе с остальным. Менять их запросом нельзя, оставляем прежние.
    /// Папку кэша (`TorrentsSavePath`) — можно, как у TorrServer: чужих файлов качалка в ней не трогает. Загруженный сертификат записывает сам модуль `https`.
    fn own_cert(&self, mut sets: Value) -> Value {
        if let Some(m) = sets.as_object_mut() {
            let own = ["SslCert", "SslKey"];
            // Большие буквы в именах не важны, как в Go: `sslcert` затёр бы прежнее значение.
            m.retain(|k, _| !own.iter().any(|o| o.eq_ignore_ascii_case(k)));
            for k in own {
                m.insert(k.into(), self.conf.now().old.get(k).cloned().unwrap_or_default());
            }
        }
        sets
    }

    /// Меняет настройки и сообщает о новых качалке и модулям.
    pub(crate) fn changed<T>(&self, change: impl FnOnce() -> Result<T, Response>) -> Result<T, Response> {
        let _turn = self.changing.lock().unwrap_or_else(|e| e.into_inner());
        let was = self.conf.now();
        let r = change()?;
        self.apply(&was);
        Ok(r)
    }

    fn apply(&self, was: &Values) {
        let now = self.conf.now();
        ts_sys::log::set_debug(now.yes("log.debug"));
        let set = |v| engine(v, self.own_port);
        if set(was) != set(&now) {
            // Качалка не запустилась со старыми настройками — с новыми её запустит перезапуск.
            match self.lib.engine().map_or(Ok(false), |e| e.configure(&set(&now))) {
                Ok(true) => {}
                Ok(false) => self.engine_waits.store(true, Relaxed),
                Err(e) => {
                    ts_sys::log!("ОШИБКА: качалка не приняла настройки: {e}");
                    self.engine_waits.store(true, Relaxed);
                }
            }
        }
        self.sync_modules(Some(was));
    }

    /// Раз в несколько секунд: не поправили ли файл руками и не пора ли включить модуль, который был занят.
    pub fn poll_conf(&self) {
        // Занято — посмотрим в следующий раз: главный поток ждать не должен.
        let Ok(_turn) = self.changing.try_lock() else { return };
        let was = self.conf.now();
        let notes = self.conf.poll();
        if notes.is_some() || self.mods.defs().any(|d| was.module(d.id) && self.mods.freed(d.id)) {
            notes.iter().flatten().for_each(|l| ts_sys::log!("{l}"));
            self.apply(&was);
        }
    }

    /// Отпечаток файла и его прежнего вида: по нему видно, что отменяют именно то, что показали.
    fn conf_stamp(&self) -> String {
        let mut h = DefaultHasher::new();
        for end in ["", ".bak"] {
            std::fs::read(self.dir.join(format!("{}{end}", ts_conf::NAME))).unwrap_or_default().hash(&mut h);
        }
        format!("{:x}", h.finish())
    }

    /// Что показать человеку: ошибки файла и причина, по которой качалка не запущена.
    pub(crate) fn all_problems(&self) -> Vec<String> {
        let why = self.no_engine.get().map(|w| w.trim_start_matches("ОШИБКА: ").to_string());
        why.into_iter().chain(self.conf.problems()).chain(over_disk(&self.conf.now().engine())).collect()
    }

    fn conf_state(&self) -> Response {
        let stamp = self.conf_stamp(); // раньше списка: чужая запись между ними даст лишний отказ, а не чужую отмену
        let mut items = self.conf.items();
        items.retain(|i| ts_modules::HAS_VIEWED || !["server.viewed_days", "server.keep_position"].contains(&i.key.as_str()));
        json(&js!({
            "items": items, "problems": self.all_problems(), "read_only": self.conf.read_only(),
            "undo": self.conf.undo_lines(), "can_restart": true, "port": self.own_port.to_string(),
            "engine_waiting": self.engine_waits.load(Relaxed), "stamp": stamp,
        }))
    }

    /// `POST {"set": {"cache.size": "2 GB"}}` записывает строки в файл, `{"undo": true}` возвращает
    /// прежний файл (со `stamp` — только если с тех пор ничего не изменилось), `{"reset": "all"}`, `{"reset": "cache"}` и `{"reset": "cache.size"}` — обычные
    /// значения. Настройкам, которыми можно отрезать себе доступ, нужно `"confirm": true`.
    pub(crate) fn conf(&self, r: &mut Request) -> Answer {
        danger(r)?;
        if r.method != "POST" {
            return Ok(self.conf_state());
        }
        json_only(r)?;
        let q = Fields::read(r)?;
        let yes = |k: &str| q.0.get(k) == Some(&Value::Bool(true));
        let set = match q.0.get("set") {
            None | Some(Value::Null) => BTreeMap::new(),
            Some(v) => serde_json::from_value::<BTreeMap<String, String>>(v.clone()).map_err(|_| error(400, "set: нужны строки"))?,
        };
        // Модули той же записью: `"modules": [{"id": "dlna", "enabled": false, "settings": {…}}]`.
        let mut mods = BTreeMap::new();
        let list = match q.0.get("modules") {
            None | Some(Value::Null) => &[][..],
            Some(Value::Array(l)) => l,
            Some(_) => return Err(error(400, "modules — это список")),
        };
        for m in list {
            let id = m["id"].as_str().filter(|id| self.has(id)).ok_or_else(|| error(400, "такого модуля нет"))?;
            for (section, lines) in changes(id, m.get("enabled"), m.get("settings"))? {
                mods.entry(section).or_insert_with(BTreeMap::new).extend(lines);
            }
        }
        if self.conf.read_only() {
            return Err(error(403, "сервер запущен только для чтения"));
        }
        self.changed(|| {
            let ch = match q.text("reset")?.as_str() {
                "all" => self.conf.prepare_reset(Scope::All),
                "" if yes("undo") => {
                    if !["", &self.conf_stamp()].contains(&q.text("stamp")?.as_str()) {
                        return Err(error(409, "настройки только что изменились, посмотрите список ещё раз"));
                    }
                    self.conf.prepare_undo()
                }
                "" if set.is_empty() && mods.is_empty() => return Err(error(400, "нужно поле set, undo или reset")),
                "" => self.conf.prepare_all(&set, &mods),
                s if s.contains('.') => self.conf.prepare_reset(Scope::One(s)),
                s => self.conf.prepare_reset(Scope::Section(s)),
            };
            let ch = ch.map_err(refused)?;
            self.can_listen(&ch)?;
            if !ch.danger.is_empty() && !yes("confirm") {
                let cut = ch.allow.as_ref().is_some_and(|a| cuts_off(a, r));
                return Err(Response::json(409, js!({"error": "нужно подтверждение", "confirm": ch.danger, "cut": cut}).to_string()));
            }
            if crate::gate::locks_out(&self.conf.after(&ch), &self.dir) {
                return Err(error(400, "сначала задайте пароль: иначе на сервер не войдёт никто"));
            }
            if let Some(why) = crate::app::https_wrong(&self.conf.now(), &self.conf.after(&ch), self.own_port) {
                return Err(error(400, &format!("HTTPS: {why}")));
            }
            self.conf.commit(ch).map_err(unsaved)
        })?;
        ts_sys::log!("Настройки записаны в {} со страницы", ts_conf::NAME);
        // Вместе с правкой начинают действовать и строки, вписанные в файл руками, — и ошибки в них.
        for p in self.conf.problems() {
            ts_sys::log!("ОШИБКА в {}: {p}", ts_conf::NAME);
        }
        Ok(self.conf_state())
    }

    /// Новый порт и адреса — до записи: с занятым сервер не запустится.
    fn can_listen(&self, ch: &Change) -> Result<(), Response> {
        if ch.apply != Apply::Restart {
            return Ok(());
        }
        let bad = |k: &str, e: &str| refused(Refused::Bad([(k.to_string(), e.to_string())].into()));
        let ips = |l: &[String]| -> Vec<IpAddr> { l.iter().filter_map(|s| s.parse().ok()).collect() };
        let v = self.conf.now();
        let hosts = ch.listen.as_deref().unwrap_or(v.list("server.listen"));
        if ch.listen.is_some() && ips(hosts).iter().any(|ip| ts_sys::listen(SocketAddr::new(*ip, 0)).is_err()) {
            return Err(bad("server.listen", "у этой машины нет такого адреса"));
        }
        if let Some(port) = ch.port.filter(|p| *p != self.own_port)
            && ts_sys::listen_all(&ips(hosts), port).is_err()
        {
            return Err(bad("server.port", "порт занят или недоступен"));
        }
        Ok(())
    }

    /// Останавливает сервер и запускает заново в том же процессе. Не запустится с новым файлом —
    /// вернётся прежний.
    pub(crate) fn restart(&self, r: &mut Request) -> Answer {
        danger(r)?;
        json_only(r)?;
        self.conf.keep_good().map_err(|e| error(500, &format!("прежние настройки не сохранить, перезапуска не будет: {e}")))?;
        ts_sys::log!("Перезапуск со страницы");
        self.exit(Exit::Restart);
        Ok(json(&js!({})))
    }
}

/// Кэш на диске может быть любым, но если он больше самого диска, об этом говорим: место кончится раньше.
pub(crate) fn over_disk(set: &ts_contract::Settings) -> Option<String> {
    let all = ts_sys::disk_size(set.cache_dir.as_deref()?)?;
    let gb = |v: u64| format!("{:.1}", v as f64 / (1u64 << 30) as f64);
    let text = |size| {
        format!("Кэш на диске — {} ГБ, а весь диск — {} ГБ. Когда место кончится, сервер будет стирать старые куски", gb(size), gb(all))
    };
    (set.cache_size > all).then(|| text(set.cache_size))
}

/// Запрос с text/plain чужая страница отправит без спроса, с application/json — нет.
pub(crate) fn json_only(r: &Request) -> Result<(), Response> {
    let kind = r.header("Content-Type").unwrap_or_default().split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    if kind == "application/json" { Ok(()) } else { Err(error(415, "нужен Content-Type: application/json")) }
}
