//! `tg.cfg` — тот же файл, что у TorrServer: кому отвечать, через что ходить в Telegram, какой адрес
//! сервера писать в ссылках.

use serde::{Deserialize, Serialize};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub const TELEGRAM: &str = "https://api.telegram.org";

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "HostTG", alias = "hosttg")]
    pub telegram: String,
    /// Пусто — адрес этой машины в домашней сети.
    #[serde(rename = "HostWeb", alias = "hostweb")]
    pub web: String,
    #[serde(rename = "Socks5", alias = "socks5")]
    pub socks: String,
    #[serde(rename = "WhiteIds", alias = "whiteids", deserialize_with = "or_empty")]
    pub white: Vec<i64>,
    #[serde(rename = "BlackIds", alias = "blackids", deserialize_with = "or_empty")]
    pub black: Vec<i64>,
}

/// Без `Socks5`: в нём бывает пароль.
impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Config({:?} {:?} {:?} {:?})", self.telegram, self.web, self.white, self.black)
    }
}

/// `null` — пустой список, как в Go.
fn or_empty<'d, D: serde::Deserializer<'d>>(d: D) -> Result<Vec<i64>, D::Error> {
    Option::<Vec<i64>>::deserialize(d).map(Option::unwrap_or_default)
}

/// Что этому человеку можно.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Right {
    All,
    /// Узнать свой номер, чтобы вписать его в список.
    OnlyId,
    Nothing,
}

impl Config {
    /// Go не различает большие и маленькие буквы в именах, люди этим пользуются.
    fn parse(text: &str) -> Result<Config, String> {
        let text = text.trim_start_matches('\u{feff}'); // Блокнот в Windows ставит эту метку
        let all: serde_json::Map<String, serde_json::Value> = serde_json::from_str(text).map_err(|e| format!("tg.cfg: {e}"))?;
        let all = all.into_iter().map(|(k, v)| (k.to_ascii_lowercase(), v)).collect();
        let mut c: Config = serde_json::from_value(serde_json::Value::Object(all)).map_err(|e| format!("tg.cfg: {e}"))?;
        if !["http://", "https://"].iter().any(|s| c.telegram.starts_with(s)) {
            c.telegram = TELEGRAM.into();
        }
        Ok(c)
    }

    /// Решение владельца: пока список пуст, бот отвечает только на `/id`. В TorrServer он слушался бы всех.
    pub fn right(&self, id: i64) -> Right {
        match () {
            () if self.black.contains(&id) => Right::Nothing,
            () if self.white.is_empty() => Right::OnlyId,
            () if self.white.contains(&id) => Right::All,
            () => Right::Nothing,
        }
    }
}

type Mark = Option<(SystemTime, u64)>;

/// Файл и то, каким его видели в последний раз.
pub struct Source {
    path: PathBuf,
    mark: Mark,
}

fn mark(path: &Path) -> Mark {
    std::fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())))
}

impl Source {
    /// Испорченный файл — ошибка, а не пустой список. Нет файла — создаём образец, чтобы было что править.
    pub fn open(dir: &Path, read_only: bool) -> Result<(Source, Config), String> {
        let path = dir.join("tg.cfg");
        let mut s = Source { mark: mark(&path), path };
        let c = match std::fs::read_to_string(&s.path) {
            Ok(text) => Config::parse(&text)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let c = Config { telegram: TELEGRAM.into(), ..Config::default() };
                if !read_only {
                    let text = serde_json::to_vec_pretty(&c).unwrap_or_default();
                    ts_sys::save(&s.path, &text).map_err(|e| format!("tg.cfg не записан: {e}"))?;
                    s.mark = mark(&s.path);
                }
                c
            }
            Err(e) => return Err(format!("tg.cfg: {e}")),
        };
        Ok((s, c))
    }

    /// Файл поправили: человек вписал свой номер, и бот начинает отвечать без перезапуска.
    pub fn fresh(&mut self) -> Option<Result<Config, String>> {
        let now = mark(&self.path);
        if now == self.mark {
            return None;
        }
        self.mark = now;
        now?; // удалили или как раз заменяют: остаёмся с прежним
        Some(std::fs::read_to_string(&self.path).map_err(|e| format!("tg.cfg: {e}")).and_then(|t| Config::parse(&t)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn who_may() {
        let c = |t: &str| Config::parse(t).unwrap();
        assert_eq!(c("{}").right(1), Right::OnlyId);
        assert_eq!(c(r#"{"WhiteIds":null,"BlackIds":[2]}"#).right(1), Right::OnlyId);
        assert_eq!(c(r#"{"WhiteIds":null,"BlackIds":[2]}"#).right(2), Right::Nothing);
        let own = c("\u{feff}{\"whiteids\":[1,-5,2],\"BLACKIDS\":[2],\"HostTG\":\"ftp://x\",\"Лишнее\":1}");
        assert_eq!([1, 2, 3, -5].map(|i| own.right(i)), [Right::All, Right::Nothing, Right::Nothing, Right::All]);
        assert_eq!(own.telegram, TELEGRAM);
        for bad in ["", "null", "[]", "{мусор", r#"{"WhiteIds":["1"]}"#, r#"{"WhiteIds":1}"#] {
            assert!(Config::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn file() {
        let dir = std::env::temp_dir().join(format!("ts-tgcfg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(Source::open(&dir, true).is_ok() && !dir.join("tg.cfg").exists(), "только чтение — файла нет");
        let (mut s, c) = Source::open(&dir, false).unwrap();
        assert_eq!(c, Source::open(&dir, false).unwrap().1);
        assert!(s.fresh().is_none());
        std::fs::write(dir.join("tg.cfg"), r#"{"WhiteIds":[77]}"#).unwrap();
        assert_eq!(s.fresh().unwrap().unwrap().right(77), Right::All);
        std::fs::write(dir.join("tg.cfg"), "{").unwrap();
        assert!(s.fresh().unwrap().is_err() && s.fresh().is_none() && Source::open(&dir, false).is_err());
        std::fs::remove_file(dir.join("tg.cfg")).unwrap();
        assert!(s.fresh().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
