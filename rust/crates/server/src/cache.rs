//! `/cache`: что из раздачи лежит в кэше и где стоят плееры. Имена полей — как у TorrServer.

use crate::app::{App, Fields, error, json};
use crate::status::Status;
use serde::{Serialize, Serializer};
use ts_contract::Cache;
use ts_http::{Request, Response};

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct State<'a> {
    hash: String,
    capacity: u64,
    filled: u64,
    pieces_length: u64,
    pieces_count: u32,
    torrent: Status,
    #[serde(serialize_with = "pieces")]
    pieces: &'a Cache,
    readers: Vec<Reader>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Piece {
    id: u32,
    length: u64,
    size: u64,
    completed: bool,
    priority: u8,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Reader {
    start: u32,
    end: u32,
    reader: u32,
}

/// Куски — объект с номерами вместо имён. Длина у всех общая, даже у последнего: так у TorrServer.
fn pieces<S: Serializer>(c: &Cache, s: S) -> Result<S::Ok, S::Error> {
    s.collect_map(
        c.list.iter().map(|p| (p.id, Piece { id: p.id, length: c.piece_len, size: p.have, completed: p.verified, priority: p.priority })),
    )
}

pub fn cache(app: &App, r: &mut Request) -> Result<Response, Response> {
    let q = Fields::read(r)?;
    if q.text("action")? != "get" {
        return Err(Response::new(400));
    }
    let Some(hash) = q.hash()? else { return Err(Response::new(404)) };
    let engine = app.lib.engine().map_err(|e| error(500, &e.to_string()))?;
    let torrent = app.lib.status(hash).ok_or(Response::new(404))?.seen_by(r);
    // Описания раздачи ещё нет, значит и кэша тоже.
    let Some(c) = engine.cache(hash) else { return Ok(json(&serde_json::json!({}))) };
    Ok(json(&State {
        hash: hash.to_string(),
        capacity: c.capacity,
        filled: c.list.iter().map(|p| p.have).sum(),
        pieces_length: c.piece_len,
        pieces_count: c.pieces,
        torrent,
        pieces: &c,
        readers: c.readers.iter().map(|w| Reader { start: w.first, end: w.last, reader: w.at }).collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piece_map() {
        #[derive(Serialize)]
        struct Only<'a>(#[serde(serialize_with = "pieces")] &'a Cache);
        let p = |id, have, verified| ts_contract::Piece { id, len: 7, have, verified, priority: 1 };
        let c = Cache { piece_len: 9, list: vec![p(2, 7, true), p(10, 3, false)], ..Cache::default() };
        assert_eq!(
            serde_json::to_string(&Only(&c)).unwrap(),
            r#"{"2":{"Id":2,"Length":9,"Size":7,"Completed":true,"Priority":1},"10":{"Id":10,"Length":9,"Size":3,"Completed":false,"Priority":1}}"#
        );
        assert_eq!(serde_json::to_string(&Only(&Cache::default())).unwrap(), "{}");
    }
}
