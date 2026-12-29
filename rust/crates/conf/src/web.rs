//! Настройки для веб-страницы: что действует, откуда взялось и что можно поменять.

use crate::conf::usual;
use crate::keys::{Apply, KEYS, Kind, Val};
use crate::old::Old;
use crate::save::{RULES, VARS, apply_of, block_text};
use crate::url::hide_password;
use crate::{Config, State, values};
use serde::Serialize;

/// Одна настройка. `value` и `default` записаны так же, как в файле.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Item {
    /// «раздел.имя».
    pub key: String,
    pub value: String,
    pub default: String,
    /// bool, choice, text, lines
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub options: &'static [&'static str],
    /// default, settings, file, flag, app — приложение изменило на время
    pub source: &'static str,
    /// Можно менять на странице.
    pub edit: bool,
    /// now, engine — качалка перенастроится, restart — после перезапуска
    pub apply: &'static str,
    /// Записано, но ждёт перезапуска сервера.
    pub waiting: bool,
}

fn apply_word(a: Apply) -> &'static str {
    match a {
        Apply::Now => "now",
        Apply::Engine => "engine",
        Apply::Restart => "restart",
    }
}

impl State {
    fn waits(&self, i: usize) -> bool {
        let val = |c: &crate::Conf| c.set[i].as_ref().map_or_else(|| usual(i), |l| l.val.clone());
        // С ошибкой в этой строке качалка выключена, и включит её только перезапуск, даже если теперь там `all`.
        let lost = |c: &crate::Conf| c.set[i].as_ref().is_some_and(|l| l.lost);
        lost(&self.disk) != lost(&self.live)
            || KEYS[i].field_name().is_none() && val(&self.disk) != val(&self.live)
            || KEYS[i].field_name().is_some() && self.disk.set[i].as_ref().map(|l| &l.val) != self.live.set[i].as_ref().map(|l| &l.val)
    }
}

impl Config {
    /// Все настройки в порядке страницы.
    pub fn items(&self) -> Vec<Item> {
        let s = self.state();
        let edit = !s.now.yes("server.read_only");
        let pace = !s.live.rules.is_empty();
        let file = values::merge(&s.base, &s.disk, &Old::new(), self.ram);
        let lines = |name: &str| {
            let value = block_text(&s.disk, name);
            Item {
                key: name.into(),
                source: if value.is_empty() { "default" } else { "file" },
                value,
                default: String::new(),
                kind: "lines",
                options: &[],
                edit,
                apply: apply_word(apply_of(name, pace)),
                waiting: name == RULES && s.disk.rules != s.live.rules,
            }
        };
        let mut out = vec![];
        for (i, k) in KEYS.iter().enumerate() {
            if k.name == "speed.smooth" {
                out.extend([lines(VARS), lines(RULES)]);
            }
            let (kind, options): (_, &[&str]) = match k.kind {
                Kind::Yes => ("bool", &[]),
                Kind::Choice(words) => ("choice", words),
                _ => ("text", &[]),
            };
            let line = s.disk.set[i].as_ref().filter(|l| !l.bad);
            let changed = k.field_name().and_then(|f| s.temp.get(f)).is_some();
            let read_old = k.read_old(&file);
            let (source, value) = if let Some(v) = &self.flags[i] {
                ("flag", k.show(v))
            } else if changed {
                ("app", k.show(s.now.at(i)))
            } else if line.is_some() && k.name == "trackers.extra" {
                ("file", read_old.map_or(String::new(), |v| k.show(&v))) // вместе с добавленными приложением
            } else if let Some(l) = line {
                // Как написано в файле, если действует именно это: кэш в памяти бывает урезан.
                let same = !matches!(l.val, Val::Num(_)) || read_old.as_ref().is_none_or(|v| k.show(v) == k.show(&l.val));
                let plain = matches!(kind, "bool" | "choice");
                (
                    "file",
                    if same && !plain { l.text.clone() } else { k.show(if same { &l.val } else { read_old.as_ref().unwrap_or(&l.val) }) },
                )
            } else {
                let v = read_old.map_or(k.def.to_string(), |v| k.show(&v));
                (if v == k.def { "default" } else { "settings" }, v)
            };
            out.push(Item {
                key: k.name.into(),
                value: if k.name == "network.proxy" { hide_password(&s.secrets.join_proxy(&value)) } else { value },
                default: k.def.into(),
                kind,
                options,
                source,
                edit: edit && source != "flag",
                apply: apply_word(apply_of(k.name, pace)),
                waiting: source != "flag" && s.waits(i),
            });
        }
        out
    }
}
