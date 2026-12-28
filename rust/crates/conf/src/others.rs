//! Разделы `settings.json`, кроме `BitTorr`: их ведут модули, а этот крейт хранит и не теряет.

use crate::Config;
use serde_json::Value;

impl Config {
    pub fn section(&self, name: &str) -> Option<Value> {
        self.state().others.get(name).cloned()
    }

    /// Записывает раздел сразу. При ошибке остаётся прежний.
    pub fn set_section(&self, name: &str, v: Value) -> Result<(), String> {
        let mut s = self.state();
        let mut others = s.others.clone();
        others.insert(name.into(), v);
        if others != s.others {
            self.write_old(&s, &s.base, &others)?;
            s.others = others;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sections_live_together() {
        let dir = std::env::temp_dir().join(format!("ts-conf-others-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), r#"{"BitTorr":{"CacheSize":100000000},"чужой":[1]}"#).unwrap();
        let c = Config::open(&dir, &[]).unwrap().0;
        assert_eq!(c.section("waf"), None);
        c.set_section("waf", json!({"a": 1})).unwrap();
        c.set_old(json!({"ConnectionsLimit": 33})).unwrap(); // настройки приложения раздел не стирают
        let c = Config::open(&dir, &[]).unwrap().0;
        assert_eq!((c.section("waf"), c.section("чужой")), (Some(json!({"a": 1})), Some(json!([1]))));
        assert_eq!(c.now().num("peers.connections"), 33.);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(c.set_section("waf", json!(2)).is_err());
        assert_eq!(c.section("waf"), Some(json!({"a": 1})), "не записалось — не действует");
    }
}
