//! Общий список трекеров из интернета (`trackers.list`). Скачивает его временный поток, раздачи этого не ждут:
//! пришёл — трекеры добавятся и к уже открытым. Содержимое списка чужое, поэтому домой по нему не ходим: [`Trust::List`].
use crate::find::{Net, Road, Trust, fetch_by};
use crate::proxy::Proxy;
use crate::rules::SEC;
use crate::search::Helpers;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use ts_contract::{Settings, Trackers, TrackersList};

/// Тот же список на четырёх серверах, как у TorrServer: не ответил первый — спрашиваем следующий.
const MIRRORS: [&str; 4] = [
    "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best_ip.txt",
    "https://ngosang.github.io/trackerslist/trackers_best_ip.txt",
    "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best_ip.txt",
    "https://raw.githack.com/ngosang/trackerslist/master/trackers_best_ip.txt",
];
/// Настоящий список занимает 700 байт, самый полный у них — 6 КБ.
const SIZE: usize = 256 << 10;
/// Меньше предела раздачи: место нужно и трекерам, которые приложение пришлёт позже.
const COUNT: usize = 40;
/// Временный поток не ответил за это время: считаем, что его не будет.
const LOST: u64 = 300 * SEC;
const LINE: usize = 500;

/// Откуда скачали и что.
type Got = Option<(String, Vec<String>)>;

#[derive(Default)]
pub struct List {
    found: Arc<[String]>,
    /// Когда скачивать.
    at: u64,
    fails: u32,
    /// Ответ, дорога и до какого времени ждём.
    work: Option<(Receiver<Got>, Arc<Road>, u64)>,
}

impl Drop for List {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn wanted(set: &Settings) -> bool {
    set.trackers_list != TrackersList::No && matches!(set.trackers, Trackers::Add | Trackers::Replace)
}

impl List {
    /// Что сейчас добавлять к раздачам.
    pub fn get(&self, set: &Settings) -> Arc<[String]> {
        if wanted(set) { self.found.clone() } else { Arc::default() }
    }

    /// Начатое скачивание бросить. `true` — было что бросать.
    fn cancel(&mut self) -> bool {
        self.work.take().map(|w| w.1.gone.store(true, Relaxed)).is_some()
    }

    pub fn configure(&mut self, was: &Settings, set: &Settings, now: u64) {
        let other = was.trackers_list != set.trackers_list;
        if other {
            self.found = Arc::default();
        }
        // Старой дорогой больше не ходим, даже за начатым. Не выходило по ней — по новой пробуем сразу.
        let road = was.proxy != set.proxy;
        if (other || road || !wanted(set)) && self.cancel() || other || road && self.fails > 0 {
            (self.at, self.fails) = (now, 0);
        }
        self.at = self.at.min(now + set.trackers_refresh.as_micros() as u64);
    }

    /// `true` — пришёл новый список.
    pub fn step(&mut self, set: &Settings, proxy: &Option<Arc<Proxy>>, helpers: &Helpers, now: u64) -> bool {
        if !wanted(set) {
            return false;
        }
        if let Some((rx, _, till)) = &self.work {
            let got = match rx.try_recv() {
                Err(TryRecvError::Empty) if now < *till => return false,
                r => r.ok().flatten(),
            };
            self.cancel();
            let every = set.trackers_refresh.as_micros() as u64;
            let Some((host, list)) = got else {
                if self.fails == 0 {
                    crate::log!("список трекеров не скачался, пробую дальше; пока работают остальные трекеры");
                }
                // Сервер мог включиться раньше роутера: первые попытки частые, прежний список остаётся.
                self.at = now + ((60 * SEC) << self.fails.min(10)).min(every);
                self.fails += 1;
                return false;
            };
            (self.at, self.fails) = (now + every, 0);
            if self.found[..] == list[..] {
                return false;
            }
            crate::log!("список трекеров взят с {host}, адресов: {}", list.len());
            self.found = list.into();
            return true;
        }
        if now >= self.at {
            let mut from: Vec<(String, Trust)> = MIRRORS.iter().map(|u| (u.to_string(), Trust::Settings)).collect();
            if let TrackersList::Url(u) = &set.trackers_list {
                from.insert(0, (u.clone(), Trust::Settings));
            }
            // Прокси настроен — только через него, для чего бы его ни поставили.
            let road = Arc::new(Road { proxy: proxy.clone(), public: crate::find::public(set), ..Road::default() });
            let net = Net { own_port: set.own_port, v6: set.ipv6 };
            let (tx, rx) = channel();
            self.work = Some((rx, road.clone(), now + LOST));
            let job = move || {
                let _ = tx.send(from.into_iter().find_map(|(url, trust)| {
                    if road.gone.load(Relaxed) {
                        return None;
                    }
                    let list = parse(&fetch_by(&url, net, &road, trust, SIZE, None)?);
                    (!list.is_empty()).then(|| (url.split('/').nth(2).unwrap_or("").to_string(), list))
                }));
            };
            helpers.run(true, Box::new(job));
        }
        false
    }
}

/// По адресу на строку. Вместо списка может прийти что угодно, например страница с ошибкой.
fn parse(b: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for l in String::from_utf8_lossy(b).lines().map(|l| l.trim_matches(|c: char| c == '\u{feff}' || c.is_whitespace())) {
        let known = ["udp://", "http://", "https://"].iter().any(|s| l.starts_with(s));
        if known && l.len() <= LINE && l.bytes().all(|b| b.is_ascii_graphic()) && !out.iter().any(|o| o == l) {
            out.push(l.into());
            if out.len() == COUNT {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_trackers_from_the_list() {
        let text = "\u{feff}udp://1.2.3.4:80/announce\r\n\r\n# заметка\nudp://1.2.3.4:80/announce\nwss://a.example\n http://b.example/ann \n\
                    http://b.example/x y\nhttp://b.example/\tz\nfile:///etc/passwd\n<html>";
        assert_eq!(parse(text.as_bytes()), ["udp://1.2.3.4:80/announce", "http://b.example/ann"]);
        assert!(parse(&[0xff; 100]).is_empty() && parse(format!("udp://{}", "a".repeat(LINE)).as_bytes()).is_empty());
        let many: String = (0..1000).map(|i| format!("udp://a.example:{i}\n")).collect();
        assert_eq!(parse(many.as_bytes()).len(), COUNT);
    }

    #[test]
    fn when_to_download() {
        let every = 12 * 3600 * SEC;
        let set = |list, trackers| Settings { trackers_list: list, trackers, ..Settings::default() };
        let on = set(TrackersList::Auto, Trackers::Add);
        let h = Helpers::default();
        // Не нужен — в сеть не выходим.
        for s in [set(TrackersList::No, Trackers::Add), set(TrackersList::Auto, Trackers::Own), set(TrackersList::Auto, Trackers::Remove)] {
            let mut l = List::default();
            assert!(!l.step(&s, &None, &h, 5) && l.work.is_none());
        }
        // Ответ подкладываем сами.
        let mut l = List::default();
        let answer = |l: &mut List, got: Got, now| {
            let (tx, rx) = channel();
            tx.send(got).unwrap();
            l.work = Some((rx, Arc::default(), u64::MAX));
            l.step(&on, &None, &h, now)
        };
        let some = |u: &str| Some(("host".to_string(), vec![u.to_string()]));
        assert!(!answer(&mut l, None, 0) && l.at == 60 * SEC);
        assert!(!answer(&mut l, None, 0) && l.at == 120 * SEC);
        assert!(answer(&mut l, some("udp://a:1"), 0) && l.at == every && l.fails == 0);
        assert!(!answer(&mut l, some("udp://a:1"), SEC), "тот же список новым не считается");
        assert!(!answer(&mut l, None, SEC) && l.get(&on).len() == 1, "прежний остаётся");
        l.fails = 40;
        assert!(!answer(&mut l, None, 0) && l.at <= every);
        assert!(l.get(&set(TrackersList::Auto, Trackers::Own)).is_empty());
        // Обновлять чаще — действует сразу, другой список — скачать заново.
        let often = Settings { trackers_refresh: Duration::from_secs(60), ..on.clone() };
        l.configure(&on, &often, SEC);
        assert!(l.at == 61 * SEC && l.found.len() == 1);
        l.configure(&on, &set(TrackersList::Url("http://a.example/l".into()), Trackers::Add), 2 * SEC);
        assert!(l.at == 2 * SEC && l.found.is_empty());
        // Прокси сменили посреди скачивания: начатое бросаем.
        let road = Arc::<Road>::default();
        let (_tx, rx) = channel();
        l.work = Some((rx, road.clone(), u64::MAX));
        let hidden = Settings { proxy: Some(ts_contract::Proxy { url: String::new(), mode: ts_contract::ProxyMode::All }), ..on.clone() };
        l.at = every;
        l.configure(&on, &hidden, 3 * SEC);
        assert!(road.gone.load(Relaxed) && l.work.is_none() && l.at == 3 * SEC);
        // Старый прокси не работал: с новым не ждём конца паузы.
        (l.at, l.fails) = (every, 9);
        l.configure(&hidden, &on, 4 * SEC);
        assert!(l.at == 4 * SEC && l.fails == 0);
        // Поток не запустился или завис, а потом упал: это неудача, а не вечное ожидание.
        let (tx, rx) = channel();
        let road = Arc::<Road>::default();
        l.work = Some((rx, road.clone(), 9 * SEC));
        assert!(!l.step(&on, &None, &h, 8 * SEC) && l.work.is_some());
        assert!(!l.step(&on, &None, &h, 9 * SEC) && l.work.is_none() && l.at == 69 * SEC && road.gone.load(Relaxed));
        drop(tx);
        l.work = Some((channel().1, road, u64::MAX));
        assert!(!l.step(&on, &None, &h, 10 * SEC) && l.work.is_none() && l.fails == 2);
    }
}
