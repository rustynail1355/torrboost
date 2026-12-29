//! Модули для веб-страницы: включён ли, откуда это взялось и строки его раздела. Работает ли модуль
//! на самом деле, знает не этот крейт.

use crate::keys::{MODULES, ModuleKeys};
use crate::url::hide_inside;
use crate::values::SWITCHES;
use crate::{Config, State};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModuleItem {
    pub id: &'static str,
    pub enabled: bool,
    pub default: bool,
    /// default, settings, file, flag, app — приложение изменило на время
    pub source: &'static str,
    /// Файл поправили руками, правка ждёт перезапуска.
    #[serde(rename = "restart_required")]
    pub waiting: bool,
    pub settings: Vec<ModuleSet>,
}

/// Строка раздела модуля. Пароль и ключ наружу не выходят: видно только, заданы ли они.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModuleSet {
    pub key: &'static str,
    /// string, secret
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub set: Option<bool>,
    /// Задано, то есть есть что возвращать к обычному.
    pub changed: bool,
    /// Можно ли менять со страницы.
    pub edit: bool,
}

/// Папка, в которой сервер что-то создаёт или прячет, и поиск без пароля: только из файла или ключа
/// запуска. Иначе их менял бы любой, кто открыл страницу.
pub(crate) const FILE_ONLY: &[(&str, &str)] =
    &[("password", "open_search"), ("fuse", "path"), ("https", "cert"), ("https", "key"), ("watch_folder", "path")];

/// Адрес, в котором бывают пароль и ключ: показываем его без них.
pub(crate) const HIDES: (&str, &str) = ("search_torznab", "url");

pub(crate) fn shown(id: &str, key: &str, value: String) -> String {
    if (id, key) == HIDES { hide_inside(&value) } else { value }
}

impl State {
    fn module(&self, m: &'static ModuleKeys, flags: &BTreeMap<String, BTreeMap<String, String>>) -> ModuleItem {
        let enabled = self.now.module(m.id);
        let flag = |section: &str, key: &str| flags.get(section).is_some_and(|l| l.contains_key(key));
        let field = SWITCHES.iter().find(|(id, _)| *id == m.id).map(|(_, f)| *f);
        let source = if flag("modules", m.id) {
            "flag"
        } else if field.is_some_and(|f| self.temp.contains_key(f)) {
            "app"
        } else if self.disk.modules.contains_key(m.id) {
            "file"
        } else if enabled != m.default {
            "settings"
        } else {
            "default"
        };
        let now = self.now.module_set(m.id);
        let one = |&(key, secret): &(&'static str, bool)| {
            let value = now.get(key).cloned().unwrap_or_default();
            let changed = !value.is_empty();
            let kind = if secret { "secret" } else { "string" };
            let edit = !flag(m.id, key) && !FILE_ONLY.contains(&(m.id, key));
            ModuleSet { key, kind, set: secret.then_some(changed), value: (!secret).then(|| shown(m.id, key, value)), changed, edit }
        };
        let waiting = self.disk.modules.get(m.id) != self.live.modules.get(m.id)
            || self.disk.module_sets.get(m.id) != self.live.module_sets.get(m.id);
        ModuleItem { id: m.id, enabled, default: m.default, source, waiting, settings: m.keys.iter().map(one).collect() }
    }
}

impl Config {
    /// Все модули, о которых знает файл настроек; каких-то из них в программе может не быть.
    pub fn modules(&self) -> Vec<ModuleItem> {
        let s = self.state();
        MODULES.iter().map(|m| s.module(m, &self.mod_flags)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Полный путь в Windows начинается с диска.
    fn root() -> String {
        std::path::absolute("/").unwrap().display().to_string()
    }

    #[test]
    fn secrets_stay_inside() {
        let dir = std::env::temp_dir().join(format!("ts-conf-modules-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::NAME), "[modules]\ndlna = yes\n[telegram]\ntoken = тайна1\n").unwrap();
        let c = Config::open(&dir, &[]).unwrap().0;
        let line = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
        let set = BTreeMap::from([(
            "search_torznab".to_string(),
            [line("key", "тайна2"), line("url", "http://я:тайна3@a/?apikey=тайна4")].into_iter().flatten().collect(),
        )]);
        c.commit(c.prepare_modules(&set).unwrap()).unwrap();
        let all = c.modules();
        let get = |id: &str| all.iter().find(|m| m.id == id).unwrap();
        let text = serde_json::to_string(&all).unwrap() + &serde_json::to_string(&c.items()).unwrap();
        assert!(!text.contains("тайна"), "{text}");
        assert_eq!((get("dlna").enabled, get("dlna").default, get("dlna").source), (true, false, "file"));
        assert_eq!((get("web").enabled, get("web").source), (true, "default"));
        assert_eq!(get("telegram").settings[0].set, Some(true));
        let t = &get("search_torznab").settings;
        assert_eq!((t[0].value.as_deref(), t[0].changed, t[1].set, t[2].changed), (Some("http://xxxxx@a/?xxxxx"), true, Some(true), false));
        // Страница вернула адрес, как видела: прежний остаётся. Поправила — спрятанное надо вписать заново.
        let url = |v: &str| c.prepare_modules(&BTreeMap::from([("search_torznab".to_string(), line("url", v))]));
        c.commit(url("http://xxxxx@a/?xxxxx").unwrap()).unwrap();
        assert_eq!(c.now().module_set("search_torznab")["url"], "http://я:тайна3@a/?apikey=тайна4");
        assert!(url("http://xxxxx@b/").is_err() && url("http://b/").is_ok());
        assert!(all.iter().all(|m| !m.waiting));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Папку для `/files` называет только файл: со страницы её можно убрать, но не выбрать.
    #[test]
    fn folder_only_from_file() {
        let root = root();
        let dir = std::env::temp_dir().join(format!("ts-conf-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::NAME), format!("[msx]\nfolder = {root}video\n")).unwrap();
        let c = Config::open(&dir, &[]).unwrap().0;
        let set =
            |v: &str| c.prepare_modules(&BTreeMap::from([("msx".to_string(), BTreeMap::from([("folder".to_string(), v.to_string())]))]));
        assert!(set("/").is_err() && set(&format!("{root}video/..")).is_err() && set(&format!("{root}video")).is_ok());
        c.commit(set("").unwrap()).unwrap();
        assert!(c.now().module_set("msx").get("folder").is_none_or(|v| v.is_empty()));
        assert!(set(&format!("{root}video")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn launch_keys_and_folders() {
        let root = root();
        let dir = std::env::temp_dir().join(format!("ts-conf-modflags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(crate::NAME), format!("[modules]\nwebdav = no\n[fuse]\npath = {root}a\n")).unwrap();
        let set = |s: &str, k: &str, v: &str| BTreeMap::from([(s.to_string(), BTreeMap::from([(k.to_string(), v.to_string())]))]);
        let c = Config::open(&dir, &[]).unwrap().0;
        // папку выбирает файл, а не страница; прежнее значение страница вернуть может
        assert!(c.prepare_modules(&set("fuse", "path", "/b")).is_err() && c.prepare_modules(&set("fuse", "path", "")).is_err());
        assert!(c.prepare_modules(&set("watch_folder", "path", "/b")).is_err());
        assert!(
            c.prepare_modules(&set("fuse", "path", &format!("{root}a"))).is_ok()
                && c.prepare_modules(&set("modules", "fuse", "yes")).is_ok()
        );

        let flags = [("modules.webdav", "yes".to_string()), ("fuse.path", " /c ".into()), ("modules.fuse", "yes".into())];
        let c = Config::open(&dir, &flags).unwrap().0;
        assert!(c.now().module("webdav") && c.now().module("fuse") && c.now().module_set("fuse")["path"] == "/c");
        let all = c.modules();
        let get = |id: &str| all.iter().find(|m| m.id == id).unwrap();
        assert_eq!((get("webdav").source, get("fuse").settings[0].edit, get("dlna").settings[0].edit), ("flag", false, true));
        assert!(c.prepare_modules(&set("modules", "webdav", "no")).is_err());
        for on in [true, false] {
            c.set_old(serde_json::json!({"ShowFSActiveTorr": on})).unwrap();
            assert!(c.now().module_set("webdav").contains_key("ShowFSActiveTorr") == on && c.now().module("webdav"));
        }
        for bad in ["modules.нет", "fuse.нет", "webdav"] {
            assert!(Config::open(&dir, &[(bad, "yes".into())]).is_err(), "{bad}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saved_and_undone_together() {
        let dir = std::env::temp_dir().join(format!("ts-conf-together-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(crate::NAME);
        let first = "# моё\n[modules]\ndlna = yes\n[cache]\nsize = 1 GB\n";
        std::fs::write(&path, first).unwrap();
        let c = Config::open(&dir, &[]).unwrap().0;
        let line = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
        let mods = BTreeMap::from([("modules".to_string(), line("dlna", "no")), ("telegram".to_string(), line("token", "т1"))]);
        c.commit(c.prepare_all(&line("cache.size", ""), &mods).unwrap()).unwrap();
        let file = std::fs::read_to_string(&path).unwrap();
        assert_eq!((c.now().module("dlna"), c.now().num("cache.size")), (false, 67108864.), "{file} {:?}", ts_sys::memory());
        assert_eq!(c.now().module_set("telegram")["token"], "т1");
        c.commit(c.prepare_undo().unwrap()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first);
        // файл закрыт: не меняется ничего, и ключ тоже
        let lock = |on: bool| {
            let mut p = std::fs::metadata(&path).unwrap().permissions();
            p.set_readonly(on);
            std::fs::set_permissions(&path, p).unwrap();
        };
        lock(true);
        let mods = BTreeMap::from([("telegram".to_string(), line("token", "т2")), ("dlna".to_string(), line("name", "ТВ"))]);
        assert!(c.commit(c.prepare_all(&BTreeMap::new(), &mods).unwrap()).is_err());
        lock(false);
        assert_eq!(c.now().module_set("telegram")["token"], "т1");
        assert!(!std::fs::read_to_string(dir.join("secrets.json")).unwrap().contains("т2"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
