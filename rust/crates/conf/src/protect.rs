//! Строки, которые защищают: пароль, адрес закачки, прокси, кого пускать. Опечатка в них запуску не мешает (решение
//! владельца), но обновление — не опечатка: если прежняя версия строку понимала, а новая нет, защита пропала бы сама
//! собой. Поэтому прежняя перечисляет пробе такие строки, а проба отказывается, когда не поняла хоть одну.

use crate::conf::{Conf, FIRST, usual};
use crate::keys::find;
use crate::{Config, NAME, save};

/// Строка и что было бы без неё.
const LINES: &[(&str, &str)] = &[
    (
        "modules.password",
        "сервер спрашивал бы пароль, только если он задан в [password] или на странице, а иначе открылся бы всем, кого пускает allow",
    ),
    ("password.password", "сервер остался бы без этого пароля"),
    ("server.allow", "вместо вашего списка сервер пускал бы всю домашнюю сеть"),
    ("server.listen", "сервер отвечал бы на всех адресах компьютера, а не только на вписанном"),
    ("network.listen", "сервер качал бы на всех адресах: если здесь адрес VPN, закачка пошла бы мимо него"),
    ("network.proxy", "сервер качал бы без прокси, напрямую"),
    ("network.proxy_mode", "через прокси шли бы только трекеры, а пиры — напрямую"),
    ("https.only", "обычный порт, без шифрования, остался бы открыт"),
    ("dlna.allow", "раздачи в DLNA увидели бы все, кого пускает сервер"),
];

/// С чем сервер работал. Правку файла с ошибкой он на ходу не принимает, и на диске может лежать уже другое.
pub struct Working {
    protected: Vec<&'static str>,
    /// Сам файл, если его удалось найти.
    pub text: Option<String>,
}

/// Строки файла вместе с заголовком, под которым стоят: без заголовка та же строка значит другое.
fn placed(text: &str) -> Vec<(String, String)> {
    let mut under = String::new();
    let place = |l: &str| {
        let l = l.trim().to_string();
        if l.starts_with('[') {
            under = l.clone();
        }
        (under.clone(), l)
    };
    text.lines().map(place).collect()
}

impl Conf {
    /// Строка есть, и она понята.
    fn takes(&self, name: &str) -> bool {
        let Some((section, key)) = name.split_once('.') else { return false };
        if let Some(i) = find(name) {
            return self.set[i].as_ref().is_some_and(|l| !l.bad);
        }
        // О второй такой же строке тоже есть запись, но первая действует.
        let bad = self.problems.iter().any(|p| p.name == name && p.instead != FIRST);
        let has = if section == "modules" {
            self.modules.contains_key(key)
        } else {
            self.module_sets.get(section).is_some_and(|s| s.contains_key(key))
        };
        has && !bad
    }
}

impl Config {
    /// Понятые строки файла, без которых защиты стало бы меньше. Заданное ключом запуска сюда не входит: файл там
    /// не действует.
    pub fn protected(&self) -> Vec<&'static str> {
        let s = self.state();
        if s.lost {
            return vec![]; // пароль там включили мы сами, а не строка файла
        }
        let (disk, now) = (&s.disk, &s.now);
        let module = |id: &str, key: &str| disk.module_sets.get(id).and_then(|m| m.get(key)).map_or("", |v| v.trim());
        let matters = |name: &str| match name {
            "modules.password" => disk.modules.get("password") == Some(&true),
            "password.password" => now.module("password") && !module("password", "password").is_empty(),
            "dlna.allow" => now.module("dlna") && !["", "all"].contains(&module("dlna", "allow").to_lowercase().as_str()),
            "https.only" => now.module("https") && module("https", "only") == "yes",
            "network.proxy_mode" if now.engine().proxy.is_none() => false,
            _ => find(name).is_some_and(|i| disk.set[i].as_ref().is_some_and(|l| l.val != usual(i))),
        };
        let flag = |name: &str| match (find(name), name.split_once('.')) {
            (Some(i), _) => self.flags[i].is_some(),
            (None, Some((section, key))) => self.mod_flags.get(section).is_some_and(|m| m.contains_key(key)),
            _ => false,
        };
        LINES.iter().map(|l| l.0).filter(|n| disk.takes(n) && matters(n) && !flag(n)).collect()
    }

    /// Каких строк из `names` (через запятую) эта версия не понимает и что из этого вышло бы. Самих значений здесь нет:
    /// там бывает пароль.
    pub fn not_taken(&self, names: &str) -> Option<String> {
        let s = self.state();
        let lost = names.split(',').map(str::trim).filter(|n| !n.is_empty() && !s.disk.takes(n));
        let told: Vec<String> = lost
            .map(|n| {
                let (section, key) = n.split_once('.').unwrap_or(("", n));
                let p = s.disk.problems.iter().find(|p| p.name == n && p.instead != FIRST);
                let at = p.filter(|p| p.line > 0).map_or(String::new(), |p| format!(" (строка {} в {NAME})", p.line));
                let what = p.map_or("такой строки она не знает", |p| p.what.as_str());
                let then = LINES.iter().find(|l| l.0 == n).map_or("защита, которую она даёт, пропала бы", |l| l.1);
                format!("[{section}] {key}{at}: {what}. Без неё {then}")
            })
            .collect();
        (!told.is_empty()).then(|| told.join(". "))
    }

    /// Для сервера, который останавливается.
    pub fn working(&self) -> Working {
        let protected = self.protected();
        let s = self.state();
        let same = |t: &String| Conf::parse(t).lines == s.disk.lines;
        Working { protected, text: s.boot.clone().filter(same).or_else(|| save::last(&self.dir).filter(same)) }
    }

    /// Есть ли в файле правка, которой сервер не принял и с которой защиты стало бы меньше. `self` — файл, прочитанный
    /// заново. Ответ — номера исправленных строк через запятую.
    pub fn edited(&self, was: &Working) -> Option<String> {
        let s = self.state();
        if !was.protected.iter().any(|n| !s.disk.takes(n)) {
            return None;
        }
        let old = placed(was.text.as_deref().unwrap_or(""));
        let new = placed(s.boot.as_deref().unwrap_or(""));
        let lines = new.iter().enumerate().filter(|(_, l)| !old.contains(l)).map(|(i, _)| (i + 1).to_string());
        Some(lines.collect::<Vec<_>>().join(","))
    }

    /// Ошибки в исправленных строках (`Config::edited`). Остальные были и раньше или защиты не касаются.
    pub fn bad_edit(&self, lines: &str) -> Option<String> {
        let s = self.state();
        if s.lost {
            return Some("Файл не прочитан, сохраните его в UTF-8".into());
        }
        let lines: Vec<usize> = lines.split(',').filter_map(|n| n.parse().ok()).collect();
        let told: Vec<String> = s.disk.problems.iter().filter(|p| lines.contains(&p.line)).map(|p| p.to_string()).collect();
        (!told.is_empty()).then(|| told.join(". "))
    }
}
