//! `/state` — маленький ответ, который страница спрашивает раз в секунду, и `/speed` — проверка
//! скорости раздачи вместе с пирами.

use crate::app::{App, error, json};
use crate::guard::danger;
use crate::links;
use crate::settings::json_only;
use serde_json::{Value, json as js};
use std::hash::{DefaultHasher, Hash as _, Hasher};
use std::sync::atomic::{AtomicBool, Ordering::*};
use std::time::{Duration, Instant};
use ts_contract::{Cache, Phase, Torrent};
use ts_http::{Request, Response};

const TEST_TIME: Duration = Duration::from_secs(10);
/// Больше за одну проверку не качаем: интернет бывает с оплатой за объём.
const TEST_MAX: u64 = 2 << 30;
const TEST_STEP: Duration = Duration::from_millis(250);
/// Сколько ждать список файлов, если раздачу только что открыли.
const INFO_WAIT: Duration = Duration::from_secs(15);

/// `GET /state?hash=…`: скорости открытых раздач и кэш одной из них. `rev` меняется, когда пора
/// перечитать весь список. Жизнь раздач запрос не продлевает.
pub fn state(app: &App, r: &Request) -> Response {
    let hash = r.param("hash").and_then(|h| links::hash(&h));
    let (mut live, mut cache, mut rev) = (vec![], Value::Null, 0u64);
    app.lib.glance(|g| {
        let mut h = DefaultHasher::new();
        (g.hash, g.title, g.category, g.poster, g.name, g.open.is_some(), g.info).hash(&mut h);
        rev = rev.wrapping_add(h.finish()); // порядок раздач значения не имеет
        let Some(t) = g.open else { return };
        if hash == Some(t.hash) {
            cache = app.lib.engine().ok().and_then(|e| e.cache(t.hash)).map_or(Value::Null, |c| cache_state(t, &c));
        }
        let s = &t.stats;
        live.push(js!({
            "hash": t.hash.to_string(), "stat": if g.info { 3 } else { 1 },
            "unsaved": g.unsaved, "down": s.down_speed as u64, "up": s.up_speed as u64, "peers": s.peers_active, "known": s.peers_known.max(s.peers_active), "seeds": s.seeders,
        }));
    });
    json(&js!({ "torrents": live, "rev": format!("{rev:x}"), "cache": cache, "mem": own_memory() })).with("Cache-Control", "no-store")
}

/// `ahead` — сколько подряд уже скачано впереди плеера; если их несколько, то у того, у кого меньше.
fn cache_state(t: &Torrent, c: &Cache) -> Value {
    let ahead = c.readers.iter().map(|w| ahead(t, c, w.at, w.last)).min();
    js!({ "filled": c.filled, "capacity": c.capacity, "ahead": ahead.map_or(0, |a| a.0), "to_end": ahead.is_some_and(|a| a.1) })
}

/// Байт подряд от куска `at` и дошли ли они до конца файла, в котором лежит окно плеера.
fn ahead(t: &Torrent, c: &Cache, at: u32, last: u32) -> (u64, bool) {
    let from = c.list.partition_point(|p| p.id < at);
    let (mut next, mut bytes) = (at, 0);
    for p in c.list[from..].iter().take_while(|p| p.verified) {
        if p.id != next {
            break;
        }
        (next, bytes) = (next + 1, bytes + p.len);
    }
    let (mut end, start) = (0, last as u64 * c.piece_len);
    for f in t.files.iter() {
        end += f.len;
        if end > start {
            break;
        }
    }
    (bytes, bytes > 0 && next as u64 * c.piece_len >= end)
}

/// Своя память процесса. Где система её так не показывает — 0, и страница о ней молчит.
fn own_memory() -> u64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = s.lines().find_map(|l| l.strip_prefix("RssAnon:")).and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok());
    kb.unwrap_or(0) << 10
}

/// Две проверки сразу мешали бы друг другу.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Turn;
impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Release);
    }
}

/// `POST /speed {"hash": …}`: десять секунд качает раздачу без ограничений и отвечает, что вышло.
/// Скорость в байтах в секунду: `average` — за всё время, `best` — лучшая.
pub fn speed(app: &App, r: &mut Request) -> Result<Response, Response> {
    danger(r)?;
    json_only(r)?;
    let hash = links::hash(&crate::app::Fields::read(r)?.text("hash")?).ok_or_else(|| error(400, "wrong hash"))?;
    if BUSY.swap(true, AcqRel) {
        return Err(error(409, "проверка скорости уже идёт"));
    }
    let _turn = Turn;
    let failed = |e: ts_contract::Error| error(500, &e.to_string());
    let e = app.lib.engine().map_err(failed)?;
    let was = app.lib.wait_info(hash, INFO_WAIT).ok_or_else(|| error(404, "раздача не открыта"))?;
    let whole = |t: &Torrent| t.stats.loaded >= t.size;
    if whole(&was) {
        return Err(error(422, "раздача уже скачана целиком"));
    }
    e.speed_test(hash, TEST_TIME, TEST_MAX).map_err(failed)?;
    let (start, mut bytes, mut best, mut peers) = (Instant::now(), 0, 0f64, 0);
    let mut time = Duration::ZERO;
    while time < TEST_TIME && bytes < TEST_MAX {
        std::thread::sleep(TEST_STEP);
        let open = e.get(hash).filter(|t| t.phase != Phase::Closed);
        let t = open.ok_or_else(|| error(410, "раздачу закрыли, проверка прервана"))?;
        time = start.elapsed();
        bytes = t.stats.read_useful.saturating_sub(was.stats.read_useful);
        (best, peers) = (best.max(t.stats.down_speed), peers.max(t.stats.peers_active));
        if whole(&t) {
            break;
        }
    }
    let average = bytes as f64 / time.as_secs_f64().max(0.001);
    // Скорость качалка сглаживает, поэтому на коротком отрезке она бывает и ниже средней.
    Ok(json(&js!({ "average": average as u64, "best": best.max(average) as u64, "peers": peers, "bytes": bytes })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_contract::{FileInfo, Hash, Piece, Stats};

    #[test]
    fn ahead_of_player() {
        let file = |len| FileInfo { path: "a".into(), len };
        let t = Torrent {
            hash: Hash([1; 20]),
            name: "a".into(),
            phase: Phase::Working,
            size: 95,
            piece_len: 10,
            files: vec![file(42), file(53)].into(), // конец первого — в куске 4, второго — в куске 9
            trackers: [].into(),
            stats: Stats::default(),
        };
        let cache = |ids: &[u32]| {
            let one = |&id: &u32| Piece { id, len: if id == 9 { 5 } else { 10 }, have: 10, verified: id != 7, priority: 0 };
            Cache { piece_len: 10, pieces: 10, list: ids.iter().map(one).collect(), ..Cache::default() }
        };
        for (ids, at, last, want) in [
            (&[0, 1, 2, 4][..], 1, 4, (20, false)), // дырка
            (&[1, 2, 3, 4], 1, 4, (40, true)),
            (&[0, 1], 3, 4, (0, false)),
            (&[5, 6, 7, 8, 9], 5, 9, (20, false)), // седьмой не проверен
            (&[8, 9], 8, 9, (15, true)),
            (&[], 0, 4, (0, false)),
        ] {
            assert_eq!(ahead(&t, &cache(ids), at, last), want, "{ids:?} с {at}");
        }
    }
}
