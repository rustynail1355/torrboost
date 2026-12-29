//! Что действует сейчас: ключи запуска, файл, правки приложений и обычные значения вместе.

use crate::conf::{Conf, usual};
use crate::keys::{Field, KEYS, MODULES, ModuleKeys, Val, find};
use crate::old::{self, Old};
use crate::secrets::Secrets;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use ts_contract as api;

/// Больше этой доли памяти кэш не займёт, что бы ни стояло в настройках.
const RAM_SHARE: f64 = 0.8;

/// Без своей настройки предзагрузка не больше этого: половина кэша в 500 МБ качалась бы на 100 Мбит/с 22 секунды.
const PRELOAD: f64 = (32 << 20) as f64;

/// Поля TorrServer, которыми включаются модули.
pub const SWITCHES: &[(&str, &str)] = &[
    ("dlna", "EnableDLNA"),
    ("discovery", "EnableBonjour"),
    ("search_rutor", "EnableRutorSearch"),
    ("search_torznab", "EnableTorznabSearch"),
];

/// Снимок действующих настроек. Имена строк — как в файле: `num("cache.size")`.
#[derive(Clone, Debug)]
pub struct Values {
    dir: PathBuf,
    vals: Vec<Val>,
    rules: Vec<api::PaceRule>,
    modules: BTreeMap<&'static str, bool>,
    sets: BTreeMap<String, BTreeMap<String, String>>,
    /// Доля предзагрузки — та, что стоит сама, её никто не выбирал.
    usual_preload: bool,
    /// Прокси вписан с ошибкой: выходить в сеть напрямую нельзя.
    lost_proxy: bool,
    /// Адрес для пиров вписан с ошибкой: какой имели в виду, неизвестно, а качать мимо него нельзя.
    lost_listen: bool,
    /// Тот же набор для `/settings`.
    pub old: Old,
}

/// Поля TorrServer с наложенным файлом.
pub fn merge(base: &Old, conf: &Conf, temp: &Old, ram: Option<u64>) -> Old {
    let mut m = base.clone();
    for (k, line) in KEYS.iter().zip(&conf.set) {
        if let Some(l) = line {
            k.write_old(&l.val, &mut m);
        }
    }
    for (id, field) in SWITCHES {
        if let Some(on) = conf.modules.get(*id) {
            m.insert(field.to_string(), (*on).into());
        }
    }
    let no_path = old::yes(&m, "UseDisk") && old::text(&m, "TorrentsSavePath").is_empty();
    if conf.cache_lost || no_path {
        m.insert("UseDisk".into(), false.into());
        m.insert("CacheSize".into(), old::CACHE.into());
    }
    m.extend(temp.clone());
    if old::text(&m, "TorrentsSavePath").is_empty() {
        m.insert("UseDisk".into(), false.into());
    }
    let top = ram.map_or(i64::MAX, |r| (r as f64 * RAM_SHARE) as i64);
    if !old::yes(&m, "UseDisk") && old::num(&m, "CacheSize") > top {
        m.insert("CacheSize".into(), top.into());
    }
    m
}

/// Поля TorrServer, которыми распоряжается файл.
pub fn governed(conf: &Conf) -> Vec<&'static str> {
    let mut out: Vec<_> = KEYS.iter().zip(&conf.set).filter(|(_, l)| l.is_some()).filter_map(|(k, _)| k.field_name()).collect();
    out.extend(SWITCHES.iter().filter(|(id, _)| conf.modules.contains_key(*id)).map(|(_, f)| f));
    if conf.cache_lost {
        out.extend(["UseDisk", "CacheSize"]);
    }
    out
}

/// Требовать ли пароль. Записан — значит, требовать, даже если строки `password = yes` нет; снимает его
/// только явный отказ (решение владельца).
pub(crate) fn password_on(conf: &Conf, secrets: &Secrets) -> bool {
    let line = conf.module_sets.get("password").and_then(|l| l.get("password")).map(String::as_str);
    let recorded = || [line, secrets.get("password.password")].iter().flatten().any(|p| !p.is_empty());
    conf.modules.get("password").copied().unwrap_or_else(recorded)
}

impl Values {
    pub fn new(dir: &Path, base: &Old, conf: &Conf, temp: &Old, flags: &[Option<Val>], secrets: &Secrets, ram: Option<u64>) -> Values {
        let all = merge(base, conf, temp, ram);
        let val = |i: usize| {
            let k = &KEYS[i];
            if let Some(Some(v)) = flags.get(i) {
                return v.clone();
            }
            // Эти поля складываются из нескольких мест, файл один всего не знает.
            let mixed = matches!(k.field, Field::Disk | Field::Extra) || k.name == "cache.size";
            let changed = k.field_name().is_some_and(|f| temp.contains_key(f));
            match &conf.set[i] {
                Some(l) if !mixed && !changed => l.val.clone(),
                _ => k.read_old(&all).unwrap_or_else(|| usual(i)),
            }
        };
        let mut vals: Vec<Val> = (0..KEYS.len()).map(val).collect();
        if let Some(Val::Text(p)) = find("network.proxy").map(|i| &mut vals[i]) {
            *p = secrets.join_proxy(p);
        }
        let bad = |name: &str| {
            find(name).is_some_and(|i| flags.get(i).is_none_or(|f| f.is_none()) && conf.set[i].as_ref().is_some_and(|l| l.bad))
        };
        let given = find("network.proxy").is_some_and(|i| !matches!(&vals[i], Val::Text(p) if p.is_empty()));
        let lost_proxy = bad("network.proxy") || given && bad("network.proxy_mode");
        let switched = |id: &str| SWITCHES.iter().find(|(m, _)| *m == id).map(|(_, f)| old::yes(&all, f));
        let usual_on = |m: &ModuleKeys| if m.id == "password" { password_on(conf, secrets) } else { m.default };
        let modules =
            MODULES.iter().map(|m| (m.id, switched(m.id).or(conf.modules.get(m.id).copied()).unwrap_or_else(|| usual_on(m)))).collect();
        let mut sets = conf.module_sets.clone();
        for m in MODULES {
            for (key, _) in m.keys.iter().filter(|(_, secret)| *secret) {
                let set = sets.entry(m.id.into()).or_default();
                if set.get(*key).is_none_or(|v| v.is_empty())
                    && let Some(v) = secrets.get(&format!("{}.{key}", m.id))
                {
                    set.insert(key.to_string(), v.into());
                }
            }
        }
        // Серверы, которые прислало приложение: модулю нужны и они.
        if let Some(l) = all.get("TorznabUrls").filter(|l| l.as_array().is_some_and(|l| !l.is_empty())) {
            sets.entry("search_torznab".into()).or_default().insert("TorznabUrls".into(), l.to_string());
        }
        // Какие раздачи показывать папками. Своей строки в файле у этого нет: только `/settings`.
        if old::yes(&all, "ShowFSActiveTorr") {
            for id in ["webdav", "fuse"] {
                sets.entry(id.into()).or_default().insert("ShowFSActiveTorr".into(), "true".into());
            }
        }
        // Приложения присылают все поля сразу, и обычное число в них — ещё не выбор.
        let usual_preload = find("cache.preload").is_some_and(|i| {
            conf.set[i].is_none()
                && flags.get(i).is_none_or(|f| f.is_none())
                && matches!((&vals[i], usual(i)), (Val::Num(a), Val::Num(b)) if *a == b)
        });
        Values {
            usual_preload,
            dir: dir.into(),
            vals,
            rules: conf.rules.clone(),
            modules,
            sets,
            lost_proxy,
            lost_listen: bad("network.listen") && find("network.listen").and_then(|i| conf.set[i].as_ref()).is_some_and(|l| l.lost),
            old: all,
        }
    }

    /// Ключи запуска для модулей: они главнее файла.
    pub(crate) fn with_flags(mut self, flags: &BTreeMap<String, BTreeMap<String, String>>) -> Values {
        for (section, lines) in flags {
            if section == "modules" {
                self.modules.iter_mut().for_each(|(id, on)| *on = lines.get(*id).map_or(*on, |v| v == "yes"));
            } else {
                self.sets.entry(section.clone()).or_default().extend(lines.clone());
            }
        }
        self
    }

    pub(crate) fn at(&self, i: usize) -> &Val {
        &self.vals[i]
    }

    fn get(&self, name: &str) -> &Val {
        &self.vals[find(name).unwrap_or_else(|| panic!("нет настройки {name}"))]
    }

    /// Байты, секунды, байты в секунду, доля или штуки; ноль — no, all или auto.
    pub fn num(&self, name: &str) -> f64 {
        if let Val::Num(v) = self.get(name) { *v } else { panic!("{name} не число") }
    }

    /// Сколько байт скачать до начала показа.
    pub fn preload(&self) -> u64 {
        let size = self.num("cache.size") * self.num("cache.preload");
        (if self.usual_preload { size.min(PRELOAD) } else { size }) as u64
    }

    pub fn yes(&self, name: &str) -> bool {
        if let Val::Yes(v) = self.get(name) { *v } else { panic!("{name} не да и не нет") }
    }

    /// Переключатель, который есть только в `/settings` TorrServer, без своей строки в файле.
    pub fn old_yes(&self, field: &str) -> bool {
        crate::old::yes(&self.old, field)
    }

    /// Пусто — auto, all или не задано.
    pub fn text(&self, name: &str) -> &str {
        if let Val::Text(v) = self.get(name) { v } else { panic!("{name} не текст") }
    }

    pub fn list(&self, name: &str) -> &[String] {
        if let Val::List(v) = self.get(name) { v } else { panic!("{name} не список") }
    }

    pub fn time(&self, name: &str) -> Duration {
        Duration::from_secs_f64(self.num(name))
    }

    /// Включён ли модуль в настройках.
    pub fn module(&self, id: &str) -> bool {
        self.modules.get(id).copied().unwrap_or(false)
    }

    /// Строки раздела модуля вместе с паролями и ключами.
    pub fn module_set(&self, id: &str) -> BTreeMap<String, String> {
        self.sets.get(id).cloned().unwrap_or_default()
    }

    /// Качалку запускать нельзя: в `[network] listen` ошибка, и она слушала бы все адреса.
    pub fn lost_listen(&self) -> bool {
        self.lost_listen
    }

    /// Настройки качалки. `own_port` ставит тот, кто открывает порт.
    pub fn engine(&self) -> api::Settings {
        let (n, y, t) = (|k: &str| self.num(k), |k: &str| self.yes(k), |k: &str| self.time(k));
        let public = |k: &str| match self.text(k) {
            "" => api::PublicIp::Ask,
            s => s.parse().map_or(api::PublicIp::No, api::PublicIp::Is),
        };
        api::Settings {
            cache_dir: (self.text("cache.place") == "disk").then(|| self.text("cache.path").into()),
            cache_size: n("cache.size") as u64,
            read_ahead: (n("cache.ahead") * 100.).round() as u8,
            clear_on_stop: y("cache.clear_on_stop"),
            peers_file: y("known_peers.save").then(|| self.dir.join("peers.txt")),
            blocklist: Some(self.dir.join("blocklist")),
            port: n("peers.port") as u16,
            listen: self.text("network.listen").parse().ok(),
            own_port: 0,
            connections: n("peers.connections") as usize,
            down_limit: n("speed.max") as u64,
            up_limit: n("speed.upload") as u64,
            pace: (!self.rules.is_empty()).then(|| api::Pace {
                rules: self.rules.clone(),
                smooth: t("speed.smooth"),
                slow_down: t("expert.slow_down"),
                speed_up: t("expert.speed_up"),
                player_gap: t("expert.player_gap"),
            }),
            upload: y("peers.upload"),
            tcp: y("peers.tcp"),
            utp: y("peers.utp"),
            utp_buffer: n("peers.utp_buffer") as usize,
            dht: y("peers.dht"),
            pex: y("peers.pex"),
            lpd: y("peers.lpd"),
            lpd_ipv6: y("peers.lpd_ipv6"),
            ipv6: y("peers.ipv6"),
            upnp: y("peers.upnp"),
            encrypt: y("peers.encrypt"),
            encrypt_incoming: y("peers.encrypt_incoming"),
            plain_first: y("peers.plain_first"),
            trackers: match self.text("trackers.mode") {
                "add" => api::Trackers::Add,
                "remove" => api::Trackers::Remove,
                "replace" => api::Trackers::Replace,
                _ => api::Trackers::Own,
            },
            default_trackers: old::text(&self.old, "DefaultTrackers").split_whitespace().map(Into::into).collect(),
            trackers_list: match self.text("trackers.list") {
                "" => api::TrackersList::Auto,
                "no" => api::TrackersList::No,
                url => api::TrackersList::Url(url.into()),
            },
            trackers_refresh: t("trackers.refresh"),
            // Пустой адрес качалка не примет и в сеть не выйдет.
            proxy: Some(if self.lost_proxy { "" } else { self.text("network.proxy") }).filter(|p| self.lost_proxy || !p.is_empty()).map(
                |p| api::Proxy {
                    url: p.into(),
                    mode: match self.text("network.proxy_mode") {
                        _ if self.lost_proxy => api::ProxyMode::All,
                        "peers" => api::ProxyMode::Peers,
                        "full" => api::ProxyMode::All,
                        _ => api::ProxyMode::Trackers,
                    },
                },
            ),
            public_ipv4: public("network.public_ipv4"),
            public_ipv6: public("network.public_ipv6"),
            dns: match self.list("network.dns") {
                [] => api::Dns::Auto,
                l if l.iter().any(|s| s == "system") => api::Dns::System,
                l => api::Dns::Own(l.iter().filter_map(|s| s.parse().ok()).collect()),
            },
            tuning: api::Tuning {
                urgent_delay: t("urgent.delay"),
                urgent_window: t("urgent.window"),
                urgent_copies: n("urgent.copies") as u32,
                good_speed: n("known_peers.good_speed") as u64,
                good_queue: n("known_peers.good_queue") as u32,
                dead_after: n("known_peers.dead_after") as u32,
                keep: t("known_peers.keep"),
                keep_max: t("known_peers.keep_max"),
                dropped: t("known_peers.dropped"),
                known_size: n("known_peers.size") as usize,
                connect_timeout: t("expert.connect_timeout"),
                handshake_timeout: t("expert.handshake_timeout"),
                half_open: n("expert.half_open") as usize,
                reserve: n("expert.reserve") as usize,
                repeat_after: t("expert.repeat_after"),
                start_queue: n("expert.start_queue") as u32,
                trials: n("expert.trials") as usize,
                top_share: n("expert.top_share"),
                top_min: n("expert.top_min") as usize,
                silent_after: t("expert.silent_after"),
                choked_after: t("expert.choked_after"),
                prove_time: t("expert.prove_time"),
                replace_every: t("expert.replace_every"),
                ban_after: n("expert.ban_after") as u32,
                keep_ends: n("expert.keep_ends") as u64,
                stall_after: t("log.stall_after"),
            },
        }
    }
}
