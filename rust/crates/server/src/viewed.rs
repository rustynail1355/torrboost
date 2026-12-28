//! `/viewed`: отметки «просмотрено» для приложений. Поля и ответы — как у TorrServer.

use crate::app::{App, Fields, TMDB, error, json, module_set};
use crate::guard::danger;
use serde_json::{Value, json as js};
use ts_http::{Request, Response};
use ts_store::Marks;

/// Вместо номера файла — вся раздача.
const ALL_FILES: i64 = -1;

/// Go пишет целое время без точки, и приложения видели только такое.
fn rows(hash: &str, m: &Marks) -> impl Iterator<Item = Value> {
    let time = |t: f64| if t.fract() == 0. && t.abs() < 1e15 { js!(t as i64) } else { js!(t) };
    m.iter().map(move |(file, t)| js!({"hash": hash, "file_index": file, "timecode": time(*t)}))
}

pub fn viewed(app: &App, r: &mut Request) -> Result<Response, Response> {
    let q = Fields::read(r)?;
    let (action, hash) = (q.text("action")?, q.text("hash")?);
    let number = |k: &str| q.0.get(k).filter(|v| !v.is_null());
    let file = number("file_index").map_or(Some(0), Value::as_i64).ok_or_else(|| error(400, "file_index must be a whole number"))?;
    let time = number("timecode").map_or(Some(0.), Value::as_f64).ok_or_else(|| error(400, "timecode must be a number"))?;
    let named = || if hash.is_empty() { Err(error(400, "hash is required")) } else { Ok(()) };
    let saved = |r: std::io::Result<()>| r.map_err(|e| error(500, &e.to_string()));
    match action.as_str() {
        // Чужим сайтам открыты `list` и `set`: ими пользуется Lampa.
        "list" if hash.is_empty() => {
            let all: Vec<Value> = app.viewed.all().iter().flat_map(|(h, m)| rows(h, m).collect::<Vec<_>>()).collect();
            // Пустой список всех раздач у TorrServer — null, раздачи без отметок — [].
            return Ok(if all.is_empty() { json(&Value::Null) } else { json(&all) });
        }
        // Сняли последнюю отметку по номеру файла: здесь у TorrServer тоже null.
        "list" if app.viewed.emptied(&hash) => return Ok(json(&Value::Null)),
        "list" => return Ok(json(&rows(&hash, &app.viewed.get(&hash)).collect::<Vec<_>>())),
        "set" => {
            named()?;
            let keep = app.conf.now().old_yes("TrackTimecode");
            saved(app.viewed.set(&hash, file, if keep { time } else { 0. }))?;
        }
        "rem" => {
            danger(r)?;
            named()?;
            saved(app.viewed.remove(&hash, (file != ALL_FILES).then_some(file)))?;
        }
        _ => {} // TorrServer на незнакомую команду отвечает 200
    }
    Ok(Response::new(200))
}

/// `GET /tmdb/settings`: откуда приложению брать постеры. Ключ чужому сайту не отдаём. Строки `[tmdb]`
/// видны, пока модуль включён.
pub fn tmdb(app: &App, r: &Request) -> Response {
    let (own, now) = (danger(r).is_ok(), app.conf.now());
    let mut sets = app.conf.old(own)["TMDBSettings"].take();
    if now.module("tmdb") && sets.is_object() {
        let mut lines = module_set(&now, "tmdb");
        for (k, field) in TMDB.iter().filter(|(k, _)| own || *k != "key") {
            if let Some(v) = lines.remove(*k).filter(|v| !v.trim().is_empty()) {
                sets[*field] = v.trim().into();
            }
        }
    }
    json(&sets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_seconds() {
        let m: Marks = [(1, 0.), (2, 2.5), (3, 90.)].into();
        assert_eq!(
            serde_json::to_string(&rows("ab", &m).collect::<Vec<_>>()).unwrap(),
            r#"[{"file_index":1,"hash":"ab","timecode":0},{"file_index":2,"hash":"ab","timecode":2.5},{"file_index":3,"hash":"ab","timecode":90}]"#
        );
    }
}
