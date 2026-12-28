//! `/modules`: список модулей для веб-страницы, включение и настройка. Меняются те же строки
//! `torrserver.conf`, поэтому отмена и сброс у модулей и настроек общие.

use crate::app::{App, Fields, error, json};
use crate::gate::{has_logins, locks_out};
use crate::guard::danger;
use crate::settings::{json_only, refused, unsaved};
use serde_json::{Value, json as js};
use std::collections::BTreeMap;
use ts_conf::{ModuleItem, Refused, SaveError};
use ts_http::{Request, Response};

type Answer = Result<Response, Response>;

/// Раздел `settings.json`: от пароля при первом входе отказались, больше не предлагать.
const DECLINED: &str = "PasswordDeclined";
/// Имя и пароль длиннее не принимаем: браузер шлёт их с каждым запросом.
const LOGIN_MAX: usize = 128;

impl App {
    /// `POST {"action": "set", "id": "dlna", "enabled": true, "settings": {"name": "Гостиная"}}`; поля
    /// `enabled` и `settings` необязательные, `null` у настройки возвращает обычное значение.
    pub(crate) fn modules(&self, r: &mut Request) -> Answer {
        danger(r)?;
        if r.method != "POST" {
            let list: Vec<Value> = self.conf.modules().iter().filter(|m| self.has(m.id)).map(|m| self.module(m)).collect();
            return Ok(json(&js!({ "modules": list, "offer_password": self.offers_password() })));
        }
        json_only(r)?;
        let q = Fields::read(r)?;
        let id = q.text("id")?;
        if q.text("action")? != "set" {
            return Err(error(400, "нужно action: set"));
        }
        if !self.has(&id) {
            return Err(error(400, "такого модуля нет"));
        }
        let set = changes(&id, q.0.get("enabled"), q.0.get("settings"))?;
        if self.conf.read_only() {
            return Err(error(403, "сервер запущен только для чтения"));
        }
        self.changed(|| {
            let ch = self.conf.prepare_modules(&set).map_err(|e| match e {
                // У страницы для модуля нет места под ошибку каждой строки.
                Refused::Bad(b) => error(400, &b.iter().map(|(k, e)| format!("{k}: {e}")).collect::<Vec<_>>().join("; ")),
                e => refused(e),
            })?;
            if locks_out(&self.conf.after(&ch), &self.dir) {
                return Err(error(400, "сначала задайте пароль: иначе на сервер не войдёт никто"));
            }
            if let Some(why) = crate::app::https_wrong(&self.conf.now(), &self.conf.after(&ch), self.own_port) {
                return Err(error(400, &format!("HTTPS: {why}")));
            }
            self.conf.commit(ch).map_err(if id == "password" { unsaved_password } else { unsaved })
        })?;
        let list = self.conf.modules();
        Ok(list.iter().find(|m| m.id == id).map_or(Response::new(404), |m| json(&self.module(m))))
    }

    /// Предлагать ли пароль: его ещё не включали, не выключали и не задавали, и от него не отказались.
    fn offers_password(&self) -> bool {
        self.has("password")
            && !self.conf.read_only()
            && self.conf.section(DECLINED).is_none()
            && self.conf.modules().iter().any(|m| m.id == "password" && m.source == "default")
            && !has_logins(&self.conf.now(), &self.dir)
            && !self.conf.password_in_file()
    }

    /// `POST {"user": "admin", "password": "…"}` задаёт первый пароль и включает его одной записью,
    /// `{"decline": true}` — больше не предлагать. Заданный раньше пароль так не сменить: страница с
    /// предложением могла остаться открытой у кого-то ещё.
    pub(crate) fn first_password(&self, r: &mut Request) -> Answer {
        danger(r)?;
        json_only(r)?;
        let q = Fields::read(r)?;
        if !self.has("password") {
            return Err(error(400, "такого модуля нет"));
        }
        if self.conf.read_only() {
            return Err(error(403, "сервер запущен только для чтения"));
        }
        if q.flag("decline")? {
            self.changed(|| self.conf.set_section(DECLINED, true.into()).map_err(|e| error(500, &e)))?;
            return Ok(json(&js!({})));
        }
        let (user, pass) = (q.text("user")?, q.text("password")?);
        login_fits(&user, &pass).map_err(|e| error(400, e))?;
        self.changed(|| {
            let now = self.conf.now();
            if now.module("password") || has_logins(&now, &self.dir) || self.conf.password_in_file() {
                return Err(error(409, "пароль уже задан, он меняется в настройках"));
            }
            let set = [
                ("modules".to_string(), [("password".to_string(), "yes".to_string())].into()),
                ("password".to_string(), [("user".to_string(), user), ("password".to_string(), pass)].into()),
            ];
            let ch = self.conf.prepare_modules(&set.into()).map_err(|e| match e {
                Refused::Bad(b) => error(400, &b.into_values().collect::<Vec<_>>().join("; ")),
                e => refused(e),
            })?;
            let after = self.conf.after(&ch);
            if !after.module("password") || locks_out(&after, &self.dir) {
                return Err(error(409, "пароль не включился, посмотрите ошибки в torrserver.conf"));
            }
            self.conf.commit(ch).map_err(unsaved_password)
        })?;
        crate::log!("Пароль включён со страницы");
        Ok(json(&js!({})))
    }

    /// Есть ли модуль в этой сборке.
    pub(crate) fn has(&self, id: &str) -> bool {
        self.mods.defs().any(|d| d.id == id)
    }

    /// Настройки модуля и то, что с ним на самом деле.
    fn module(&self, m: &ModuleItem) -> Value {
        let error = self.mods.error(m.id);
        let state = match (self.mods.is_on(m.id), m.enabled) {
            (true, _) => "running", // и тогда, когда ему что-то мешает: причина — в `error`
            (_, false) => "off",
            _ if error.is_empty() => "starting",
            _ => "failed",
        };
        let mut v = js!(m);
        (v["state"], v["error"]) = (state.into(), error.into());
        v
    }
}

/// Файл закрыт от записи. Готовых строк не даём: пароля в них нет, а без него `password = yes` запрёт сервер.
fn unsaved_password(e: SaveError) -> Response {
    match e {
        SaveError::Locked(_) => error(409, "torrserver.conf открыт только для чтения: впишите имя и пароль в его раздел [password]"),
        e => unsaved(e),
    }
}

/// Можно ли войти с такими именем и паролем: то, что нельзя ввести в окне браузера, заперло бы сервер.
fn login_fits(user: &str, pass: &str) -> Result<(), &'static str> {
    let both = |bad: fn(&str) -> bool| bad(user) || bad(pass);
    if both(|s| s.trim().is_empty()) {
        Err("нужны и имя, и пароль")
    } else if both(|s| s.trim() != s) {
        Err("имя и пароль не должны начинаться или кончаться пробелом")
    } else if both(|s| s.chars().any(char::is_control)) {
        Err("в имени и пароле есть недопустимые знаки")
    } else if user.contains(':') {
        Err("в имени не должно быть двоеточия") // браузер отделяет им пароль
    } else if both(|s| s.chars().count() > LOGIN_MAX) {
        Err("имя и пароль — не длиннее 128 знаков")
    } else {
        Ok(())
    }
}

/// Строки файла: раздел, имя, значение.
pub(crate) fn changes(id: &str, on: Option<&Value>, sets: Option<&Value>) -> Result<BTreeMap<String, BTreeMap<String, String>>, Response> {
    let yes = |b: bool| if b { "yes" } else { "no" }.to_string();
    let mut out = BTreeMap::new();
    match on {
        None | Some(Value::Null) => {}
        Some(Value::Bool(b)) => drop(out.insert("modules".to_string(), [(id.to_string(), yes(*b))].into())),
        Some(_) => return Err(error(400, "enabled: нужно true или false")),
    }
    let text = |v: &Value| match v {
        Value::Null => Some(String::new()),
        Value::Bool(b) => Some(yes(*b)),
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        Value::Array(l) => l.iter().map(Value::as_str).collect::<Option<Vec<_>>>().map(|l| l.join(", ")),
        Value::Object(_) => None,
    };
    match sets {
        None | Some(Value::Null) => {}
        Some(Value::Object(m)) => {
            let lines = m.iter().map(|(k, v)| Ok((k.clone(), text(v).ok_or_else(|| error(400, &format!("{k}: негодное значение")))?)));
            let lines = lines.collect::<Result<BTreeMap<_, _>, Response>>()?;
            if !lines.is_empty() {
                out.insert(id.to_string(), lines);
            }
        }
        Some(_) => return Err(error(400, "settings: нужен объект")),
    }
    if out.is_empty() { Err(error(400, "нужно поле enabled или settings")) } else { Ok(out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// У каждой строки файла настроек и у каждого модуля на странице есть название и подсказка.
    #[test]
    fn page_explains_everything() {
        let c = ts_conf::Config::open(std::path::Path::new("нет такой папки"), &[]).unwrap().0;
        let page: Value = serde_json::from_str(include_str!("../../modules/page/ru.json")).unwrap();
        let told = |part: &str, k: &str| (0..2).all(|i| page[part][k][i].as_str().is_some_and(|s| !s.is_empty()));
        for it in c.items() {
            assert!(told("s", &it.key), "нет подсказки у {}", it.key);
            assert!(page["g"][it.key.split('.').next().unwrap()].is_string(), "нет названия блока у {}", it.key);
        }
        for m in c.modules() {
            assert!(told("m", m.id), "нет подсказки у модуля {}", m.id);
            for s in m.settings {
                assert!(told("s", &format!("{}.{}", m.id, s.key)), "нет подсказки у {}.{}", m.id, s.key);
            }
        }
    }

    #[test]
    fn values_become_lines() {
        let set = js!({"a": null, "b": true, "c": 8091, "d": "x y", "e": ["1", "2"]});
        let got = changes("https", Some(&js!(false)), Some(&set)).ok().unwrap();
        assert_eq!(got["modules"]["https"], "no");
        let lines: Vec<_> = got["https"].values().map(String::as_str).collect();
        assert_eq!(lines, ["", "yes", "8091", "x y", "1, 2"]);
        for (on, set) in [
            (js!(null), js!({})),
            (js!("yes"), js!(null)),
            (js!(null), js!({"a": {}})),
            (js!(null), js!([1])),
            (js!(null), js!({"a": [1]})),
        ] {
            assert!(changes("https", Some(&on), Some(&set)).is_err(), "{on} {set}");
        }
    }
}
