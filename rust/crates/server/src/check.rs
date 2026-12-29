//! `POST /check` — кнопка «Проверить»: что мешает качать. Каждая строка — «хорошо», «плохо» или «не видно», код текста
//! и числа к нему; сами слова и советы лежат в странице. Наружу никого не спрашиваем: порт считаем открытым, только
//! когда к нам кто-то пришёл из интернета. Чего изнутри не видно, так и говорим: неверный совет хуже молчания.

use crate::app::{App, error, json};
use crate::guard::danger;
use crate::settings::json_only;
use serde_json::{Value, json as js};
use std::sync::Mutex;
use ts_contract::{Health, Router};
use ts_http::{Request, Response};

/// Меньше этого на диске — плохо, даже если кэш уже набран: не запишутся ни куски, ни список раздач.
const LITTLE: u64 = 200 << 20;
/// Подключение старше этого уже не доказывает, что порт открыт сейчас.
const RECENT: u64 = 30 * 60;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mark {
    Good,
    Bad,
    Unknown,
}
use Mark::*;

struct Line {
    id: &'static str,
    mark: Mark,
    /// Какой текст показать.
    code: &'static str,
    facts: Value,
}

fn line(id: &'static str, mark: Mark, code: &'static str, facts: Value) -> Line {
    Line { id, mark, code, facts }
}

/// Диск с кэшем: сколько свободно, сколько кэш ещё займёт. `None` — кэш в памяти или система не ответила.
struct Disk {
    memory: bool,
    free: Option<u64>,
    /// Предел кэша.
    size: u64,
}

pub fn check(app: &App, r: &mut Request) -> Result<Response, Response> {
    danger(r)?;
    json_only(r)?;
    /// Роутер спрашиваем по одному разу: вторая вкладка подождёт первую.
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let e = app.lib.engine().map_err(|e| error(500, &e.to_string()))?;
    let h = e.health().ok_or_else(|| error(500, "качалка не отвечает"))?;
    let disk = Disk { memory: h.cache_dir.is_none(), free: h.cache_dir.as_deref().and_then(ts_sys::free), size: h.cache_size };
    let proxy = app.engine_set().proxy.as_ref().is_some_and(|p| p.mode != ts_contract::ProxyMode::Trackers);
    let show = |l: Line| js!({ "id": l.id, "state": match l.mark { Good => "ok", Bad => "bad", Unknown => "unknown" }, "code": l.code, "facts": l.facts });
    let lines: Vec<Value> = judge(&h, proxy, &disk).into_iter().map(show).collect();
    Ok(json(&js!({ "checks": lines })).with("Cache-Control", "no-store"))
}

fn judge(h: &Health, proxy: bool, disk: &Disk) -> Vec<Line> {
    vec![port(h, proxy), router(h, proxy), dht(h, proxy), trackers(h), space(h, disk)]
}

/// Из интернета к нам приходили, и недавно.
fn comes(h: &Health) -> bool {
    h.incoming > 0 && h.quiet < RECENT
}

/// Могут ли пиры звонить нам сами.
fn port(h: &Health, proxy: bool) -> Line {
    let facts = js!({ "port": h.port, "outer": h.outer, "count": h.incoming, "minutes": h.quiet / 60 });
    match &h.router {
        _ if proxy => line("port", Unknown, "port_proxy", facts),
        _ if comes(h) => line("port", Good, "port_in", facts),
        // Адрес роутера сам домашний или из общих адресов провайдера: порт открыт не в интернет, а в чужую сеть.
        Router::Open { wan: Some(ip), .. } if ts_engine::home(*ip) => line("port", Bad, "port_grey", js!({ "wan": ip.to_string() })),
        _ if h.incoming > 0 => line("port", Unknown, "port_old", facts),
        Router::Open { .. } => line("port", Unknown, "port_wait", facts),
        _ => line("port", Unknown, "port_unknown", facts),
    }
}

fn router(h: &Health, proxy: bool) -> Line {
    let facts = js!({ "port": h.port });
    match &h.router {
        _ if proxy => line("router", Unknown, "router_proxy", facts),
        Router::Off => line("router", Unknown, "router_off", facts),
        Router::Asking => line("router", Unknown, "router_wait", facts),
        Router::Open { by, .. } => line("router", Good, "router_open", js!({ "port": h.port, "outer": h.outer, "by": by })),
        // Порт могли открыть на роутере руками: тогда просьбы и не нужны.
        Router::Silent | Router::Refused(_) if comes(h) => line("router", Good, "router_hand", facts),
        Router::Direct => line("router", Good, "router_direct", facts),
        Router::Silent => line("router", Bad, "router_silent", facts),
        Router::Refused(why) => line("router", Bad, "router_refused", js!({ "port": h.port, "why": why })),
    }
}

fn dht(h: &Health, proxy: bool) -> Line {
    let facts = js!({ "count": h.nodes.unwrap_or(0) });
    match h.nodes {
        _ if proxy => line("dht", Unknown, "dht_proxy", facts),
        _ if !h.dht => line("dht", Unknown, "dht_off", facts),
        Some(n) if n > 0 => line("dht", Good, "dht_ok", facts),
        None if h.searching => line("dht", Unknown, "dht_wait", facts),
        None => line("dht", Unknown, "dht_idle", facts),
        Some(_) => line("dht", Bad, "dht_silent", facts),
    }
}

fn trackers(h: &Health) -> Line {
    let [good, silent, wait] = h.trackers;
    let facts = js!({ "good": good, "all": good + silent + wait });
    match (good, silent, wait) {
        (0, 0, 0) => line("trackers", Unknown, "trackers_idle", facts),
        (0, _, 0) => line("trackers", Bad, "trackers_silent", facts),
        (0, ..) => line("trackers", Unknown, "trackers_wait", facts),
        _ => line("trackers", Good, "trackers_ok", facts),
    }
}

fn space(h: &Health, d: &Disk) -> Line {
    let free = match d.free {
        _ if d.memory => return line("disk", Good, "disk_memory", js!({ "size": d.size })),
        None => return line("disk", Unknown, "disk_unknown", js!({})),
        Some(free) => free,
    };
    let need = d.size.saturating_sub(h.cached);
    let facts = js!({ "free": free, "need": need, "size": d.size });
    if free < LITTLE {
        line("disk", Bad, "disk_full", facts)
    } else if free < need {
        line("disk", Bad, "disk_tight", facts)
    } else {
        line("disk", Good, "disk_ok", facts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn codes(h: &Health, proxy: bool, free: Option<u64>) -> Vec<(&'static str, Mark)> {
        let d = Disk { memory: false, free, size: 10 * GB };
        judge(h, proxy, &d).into_iter().map(|l| (l.code, l.mark)).collect()
    }

    #[test]
    fn verdicts() {
        let open = |wan: [u8; 4]| Router::Open { by: "UPnP", wan: Some(wan.into()) };
        let well = Health {
            port: 5000,
            outer: 5000,
            router: open([9, 8, 7, 6]),
            incoming: 3,
            dht: true,
            nodes: Some(20),
            quiet: 60,
            trackers: [1, 5, 0],
            cached: 4 * GB,
            ..Health::default()
        };
        let good = [("port_in", Good), ("router_open", Good), ("dht_ok", Good), ("trackers_ok", Good), ("disk_ok", Good)];
        assert_eq!(codes(&well, false, Some(6 * GB)), good, "на исправном сервере всё зелёное");
        let first = |h: Health, n: usize| codes(&h, false, Some(100 * GB))[n];
        // UPnP на роутере выключили; порт при этом может быть открыт руками.
        assert_eq!(first(Health { router: Router::Silent, incoming: 0, ..well.clone() }, 1), ("router_silent", Bad));
        assert_eq!(first(Health { router: Router::Silent, ..well.clone() }, 1), ("router_hand", Good));
        assert_eq!(first(Health { router: Router::Refused("занят".into()), incoming: 0, ..well.clone() }, 1), ("router_refused", Bad));
        // Никто не приходил — ещё не значит, что порт закрыт. Кроме случая, когда у роутера самого нет внешнего адреса.
        assert_eq!(first(Health { incoming: 0, ..well.clone() }, 0), ("port_wait", Unknown));
        for ip in [[100, 64, 0, 7], [192, 168, 0, 2], [10, 1, 1, 1]] {
            assert_eq!(first(Health { incoming: 0, router: open(ip), ..well.clone() }, 0), ("port_grey", Bad));
        }
        assert_eq!(first(Health { router: Router::Silent, incoming: 0, ..well.clone() }, 0), ("port_unknown", Unknown));
        // Подключались давно: сейчас порт может быть и закрыт.
        let old = Health { quiet: RECENT, router: Router::Silent, ..well.clone() };
        assert_eq!((first(old.clone(), 0), first(old, 1)), (("port_old", Unknown), ("router_silent", Bad)));
        assert_eq!(first(Health { router: Router::Direct, incoming: 0, ..well.clone() }, 1), ("router_direct", Good));
        for (nodes, searching, want) in
            [(None, false, ("dht_idle", Unknown)), (None, true, ("dht_wait", Unknown)), (Some(0), true, ("dht_silent", Bad))]
        {
            assert_eq!(first(Health { nodes, searching, ..well.clone() }, 2), want);
        }
        for (trackers, want) in
            [([0, 0, 0], ("trackers_idle", Unknown)), ([0, 4, 0], ("trackers_silent", Bad)), ([0, 4, 1], ("trackers_wait", Unknown))]
        {
            assert_eq!(first(Health { trackers, ..well.clone() }, 3), want);
        }
        let disk = |free| codes(&well, false, free)[4];
        assert_eq!(
            (disk(Some(5 * GB)), disk(Some(LITTLE - 1)), disk(None)),
            (("disk_tight", Bad), ("disk_full", Bad), ("disk_unknown", Unknown))
        );
        // За прокси порт и DHT не нужны: это не поломка.
        let hidden = codes(&Health { router: Router::Off, incoming: 0, dht: false, nodes: None, ..well.clone() }, true, Some(100 * GB));
        assert_eq!(hidden[..3], [("port_proxy", Unknown), ("router_proxy", Unknown), ("dht_proxy", Unknown)]);
    }

    /// У каждого кода есть слова на обоих языках.
    #[test]
    fn every_code_has_words() {
        let codes = include_str!("check.rs").split("mod tests").next().unwrap();
        let codes: Vec<&str> =
            codes.split('"').filter(|w| ["port_", "router_", "dht_", "trackers_", "disk_"].iter().any(|p| w.starts_with(p))).collect();
        assert!(codes.len() >= 24, "{codes:?}");
        for text in [include_str!("../../modules/page/ru.json"), include_str!("../../modules/page/en.json")] {
            let v: Value = serde_json::from_str(text).unwrap();
            for c in &codes {
                assert!(v["chk"][c].as_str().is_some_and(|s| !s.is_empty()), "{c}");
            }
        }
    }
}
