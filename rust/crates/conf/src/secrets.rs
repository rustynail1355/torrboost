//! Пароли и ключи, заданные со страницы: `secrets.json` рядом с файлом настроек, виден только
//! владельцу. Записанные в самом файле настроек действуют тоже и важнее этих.

use crate::url::Url;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Secrets {
    path: PathBuf,
    all: BTreeMap<String, String>,
    /// Файл есть, но не прочитан: писать нельзя, пропало бы всё, что в нём.
    closed: bool,
    /// Каким файл был при запуске.
    pub boot: Vec<u8>,
}

/// Под каким именем лежит пароль прокси. У каждого места свой: отмена правки вернёт и адрес, и пароль.
pub fn proxy_name(u: &Url) -> String {
    format!("network.proxy {}", u.place())
}

impl Secrets {
    pub fn load(dir: &Path) -> (Secrets, Option<String>) {
        let mut s = Secrets { path: dir.join("secrets.json"), all: BTreeMap::new(), closed: false, boot: b"{}".into() };
        let note = match std::fs::read(&s.path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(all) => {
                    let _ = ts_sys::only_owner(&s.path); // прежние сборки в Windows оставляли его открытым
                    (s.all, s.boot) = (all, b);
                    None
                }
                // Текст ошибки не показываем: в нём может быть кусок пароля.
                Err(_) => {
                    s.closed = std::fs::rename(&s.path, dir.join("secrets.json.bad")).is_err();
                    Some("ОШИБКА: secrets.json испорчен, пароли и ключи нужно задать заново; прежний — в secrets.json.bad".into())
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                s.closed = true;
                Some(format!("ОШИБКА: secrets.json не прочитан: {e}"))
            }
        };
        (s, note)
    }

    /// Меняли ли пароли с запуска.
    pub fn changed(&self) -> bool {
        serde_json::from_slice::<BTreeMap<String, String>>(&self.boot).ok().as_ref() != Some(&self.all)
    }

    /// Содержимое файла, каким он должен быть сейчас.
    pub fn bytes(&self) -> io::Result<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(&self.all)?)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.all.get(name).map(String::as_str)
    }

    /// То же с правкой, ещё не записанной. Пустое значение удаляет.
    pub fn with(&self, new: &BTreeMap<String, String>) -> Secrets {
        let mut s = self.clone();
        for (k, v) in new {
            if v.is_empty() { drop(s.all.remove(k)) } else { drop(s.all.insert(k.clone(), v.clone())) }
        }
        s
    }

    pub fn set(&mut self, new: &BTreeMap<String, String>) -> io::Result<()> {
        let all = self.with(new).all;
        if all != self.all {
            if self.closed {
                return Err(io::Error::other("secrets.json не читается, посмотрите права на него"));
            }
            ts_sys::save_secret(&self.path, &serde_json::to_vec_pretty(&all)?)?;
            self.all = all;
        }
        Ok(())
    }

    /// Адрес прокси вместе с паролем.
    pub fn join_proxy(&self, addr: &str) -> String {
        match Url::new(addr) {
            Some(u) if u.pass.is_none() && u.user.is_some() => u.with_password(self.get(&proxy_name(&u))),
            _ => addr.into(),
        }
    }
}
