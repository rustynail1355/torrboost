//! Список раздач: открытые в качалке вместе с теми, что лежат в базе.
//!
//! Открытую раздачу знает качалка, её карточку — `cards`; карточка живёт, пока раздача открыта.
//! Записанные в базу остаются в списке и закрытыми, а открываются по первой просьбе.

use crate::status::{Extra, Status};
use crate::{links, torrs};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use ts_contract::{Chunk, Engine, Error, Hash, Phase, ReadOptions, Reader, Result, Source, Stats, Torrent};
use ts_store::{Item, Recent, Store};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Card {
    pub title: String,
    pub poster: String,
    pub category: String,
    pub data: String,
    pub timestamp: u64,
}

impl Card {
    /// Пустые поля берёт из `other`.
    pub fn or(self, other: Card) -> Card {
        let pick = |a: String, b| if a.is_empty() { b } else { a };
        Card {
            title: pick(self.title, other.title),
            poster: pick(self.poster, other.poster),
            category: pick(self.category, other.category),
            data: pick(self.data, other.data),
            timestamp: self.timestamp,
        }
    }
}

impl From<&Item> for Card {
    fn from(i: &Item) -> Card {
        let i = i.clone();
        Card { title: i.title, poster: i.poster, category: i.category, data: i.data, timestamp: i.timestamp }
    }
}

/// Раздача для `glance`. `open` — если она открыта.
pub struct Glance<'a> {
    pub hash: Hash,
    pub title: &'a str,
    pub category: &'a str,
    pub poster: &'a str,
    pub name: &'a str,
    /// Список файлов известен.
    pub info: bool,
    pub open: Option<&'a Torrent>,
    /// Почему не записана, хотя просили: см. `why`.
    pub unsaved: Option<&'a str>,
}

/// То, что известно об открытой раздаче сверх качалки.
#[derive(Default)]
struct Known {
    card: Card,
    /// Свои трекеры раздачи, без добавленных настройками.
    trackers: Vec<String>,
    /// Записать в базу, как только придёт описание.
    save: bool,
    /// Описание уже отложено на следующий раз, см. `remember`.
    noted: bool,
    /// Сколько раз качалка закрыла её сама, из-за сбоя.
    falls: u32,
    /// Запись не удалась: раньше этого времени не повторять.
    again: Option<Instant>,
    /// Почему запись не удалась, для страницы.
    unsaved: Option<String>,
    /// Готовая `torrs_hash` и отпечаток того, из чего она собрана: список спрашивают раз в секунду, а сжатие не даром.
    torrs: Option<(u64, String)>,
}

/// Через сколько повторять то, что не вышло из-за диска.
const RETRY: Duration = Duration::from_secs(10);
/// Сколько раз открывать заново незаписанную раздачу, которая падает.
const FALLS: u32 = 3;
/// Столько незаписанных раздач держим открытыми, хотя их никто не смотрит: закрытая пропала бы из списка.
const UNSAVED: usize = 20;
/// Больше трекеров у раздачи не храним: столько же берёт из ссылки `links::clean`.
const TRACKERS: usize = 40;
/// Сколько ждать описание раздачи сверх обычного простоя.
const INFO_WAIT: Duration = Duration::from_secs(60);
/// Предзагрузка, которая столько не продвигается, отменяется: иначе раздача без живых пиров не
/// закрылась бы никогда, а приложение ждало бы ответа вечно. В TorrServer этого предела нет.
const PRELOAD_STUCK: Duration = Duration::from_secs(120);
/// Запрос состояния продлевает жизнь раздачи не больше чем на столько.
const ASK_WAIT: Duration = Duration::from_secs(60);

/// На столько продлевает жизнь раздачи скачивание; напоминает оно о себе раз в секунду.
const HOLD: Duration = Duration::from_secs(5);

/// Открытая раздача: нужна ли она ещё кому-нибудь.
struct Live {
    /// С какого времени ждут описание.
    asked: Instant,
    /// Раньше не закрывать.
    until: Instant,
    /// Описание уже видели.
    known: bool,
    /// Последняя предзагрузка, байт: качалка своё число по окончании обнуляет.
    preload: u64,
    /// Сколько было согрето и когда это число менялось.
    warmed: (u64, Instant),
    /// Копия есть у каждого читателя, в том числе у плеера на паузе.
    readers: Arc<()>,
}

impl Live {
    fn keep(&mut self, till: Instant) {
        self.until = self.until.max(till);
    }
}

/// Столько читатель может не брать данных, и это ещё просмотр: у плеера бывает большой запас. Дольше — пауза или
/// раздача, из которой ничего не приходит.
const PLAYING: Duration = Duration::from_secs(600);

/// Кто сейчас читает файлы раздач и когда каждый получил последние данные.
#[derive(Default)]
struct Viewers {
    last: Mutex<HashMap<u64, Instant>>,
    next: AtomicU64,
}

/// Читатель, по которому видно, что раздачу смотрят.
struct Watched {
    r: Box<dyn Reader>,
    _live: Arc<()>,
    all: Arc<Viewers>,
    id: u64,
    /// Что записано в `all`: чаще раза в секунду туда не ходим.
    told: Instant,
}

impl Drop for Watched {
    fn drop(&mut self) {
        lock(&self.all.last).remove(&self.id);
    }
}

impl Reader for Watched {
    fn size(&self) -> u64 {
        self.r.size()
    }

    fn next(&mut self, at: u64, max: usize, wait: Duration) -> Result<Option<Chunk>> {
        let c = self.r.next(at, max, wait)?;
        if c.is_some() && self.told.elapsed() >= Duration::from_secs(1) {
            self.told = Instant::now();
            lock(&self.all.last).insert(self.id, self.told);
        }
        Ok(c)
    }
}

type Info = dyn Fn(Hash) -> Option<Vec<u8>> + Send + Sync;

pub struct Library {
    engine: Option<Arc<dyn Engine>>,
    conf: Arc<ts_conf::Config>,
    /// Под этим замком раздачи открываются и закрываются: иначе простаивающую закрыли бы в тот
    /// миг, когда к ней пришёл плеер. База меняется под ним же: иначе удалённая раздача вернулась
    /// бы туда. Берётся раньше `cards`.
    live: Mutex<HashMap<Hash, Live>>,
    cards: Mutex<HashMap<Hash, Known>>,
    store: Store,
    /// Описания раздач, которых в списке нет.
    recent: Recent,
    /// Держит тот, кто пишет в `recent` или стирает из неё. Под замком `live` не берут: запись на диск задержала бы плеер.
    noting: Mutex<()>,
    /// Порт сервера: трекеров на нём у раздач не бывает.
    own_port: u16,
    /// Когда в журнал писали, что раздача из базы не открылась.
    failed: Mutex<Option<Instant>>,
    viewers: Arc<Viewers>,
    /// Кому сказать, что раздача открылась. Зовётся под замком `live`.
    pub opened: OnceLock<Box<dyn Fn(Hash) + Send + Sync>>,
    /// Описание скачанной раздачи: она играет с диска и без пиров.
    pub kept: OnceLock<Box<Info>>,
}

impl Library {
    pub fn new(engine: Option<Arc<dyn Engine>>, conf: Arc<ts_conf::Config>, dir: &Path, own_port: u16) -> Library {
        let read_only = conf.now().yes("server.read_only");
        let (store, notes) = Store::open(&dir.join("torrents"), read_only);
        let recent = Recent::new(&dir.join("recent"), read_only);
        notes.iter().for_each(|n| crate::log!("{n}"));
        Library {
            engine,
            conf,
            live: Mutex::default(),
            cards: Mutex::default(),
            store,
            recent,
            noting: Mutex::default(),
            own_port,
            failed: Mutex::default(),
            viewers: Arc::default(),
            opened: OnceLock::new(),
            kept: OnceLock::new(),
        }
    }

    /// Через сколько закрывать раздачу, которую никто не смотрит.
    fn idle(&self) -> Duration {
        Duration::from_secs(self.conf.now().num("server.idle_timeout") as u64)
    }

    pub fn engine(&self) -> Result<&Arc<dyn Engine>> {
        self.engine.as_ref().ok_or(Error::Unsupported("качалка не запущена"))
    }

    /// Открывает раздачу, `save` — и записывает в базу. У открытой заполняются только пустые поля
    /// карточки, у лежащей в базе названное приложением главнее записанного.
    pub fn add(&self, src: Source, card: Card, save: bool) -> Result<Status> {
        let hash = src.hash;
        self.put(&mut lock(&self.live), src, card, save)?;
        self.get(hash).map(|t| self.show(&t)).ok_or(Error::NoTorrent)
    }

    /// Записывает раздачу из файла .torrent и не оставляет её открытой; уже открытую не закрывает.
    /// `Ok` — этот файл точно в базе: по нему модуль удаляет файл человека.
    pub fn store(&self, file: &[u8]) -> Result<Hash> {
        if self.store.read_only() {
            return Err(Error::Unsupported("сервер запущен только для чтения"));
        }
        let src = links::clean(ts_engine::torrent_file(file)?, self.own_port); // ждёт DNS, поэтому до замка
        let hash = src.hash;
        let mut live = lock(&self.live);
        let open = self.get(hash).is_some();
        let saved = self.put(&mut live, src, Card::default(), true)?;
        if !open {
            // Под тем же замком: плеер между записью и закрытием не вклинится.
            self.shut(hash, false)?;
            live.remove(&hash);
        }
        // Причину отказа `persist` уже написал в журнал. Прежняя запись в базе — не повод ответить `Ok`:
        // её описание могло быть испорчено.
        if saved { Ok(hash) } else { Err(Error::Io(std::io::Error::other("раздача в базу не записана"))) }
    }

    /// Вызывается под замком `live`. Отвечает, как `persist`.
    fn put(&self, live: &mut HashMap<Hash, Live>, mut src: Source, card: Card, save: bool) -> Result<bool> {
        let hash = src.hash;
        let stored = self.store.get(hash);
        if let Some(i) = stored.as_ref().filter(|_| self.get(hash).is_none()) {
            let old = self.source(hash, i);
            // Прежние первыми: новые не должны вытеснить их за предел.
            let more = std::mem::replace(&mut src.trackers, old.trackers);
            src.trackers.extend(more.into_iter().filter(|t| !i.trackers.contains(t)));
            if src.info.is_empty() {
                src.info = old.info;
            }
        }
        let old = stored.as_deref().map(Card::from).unwrap_or_default();
        let timestamp = if save || stored.is_none() { unix() } else { old.timestamp };
        self.launch(live, src, Card { timestamp, ..card.or(old) }, save)?;
        if let Some(i) = &stored {
            self.rename(hash, i);
        }
        Ok(self.persist(hash))
    }

    /// Описание раздачи, которую уже открывали.
    fn recall(&self, hash: Hash) -> Option<Vec<u8>> {
        let file = self.recent.get(hash)?;
        let info = ts_engine::torrent_file(&file).ok().filter(|s| s.hash == hash).map(|s| s.info);
        if info.is_none() {
            let _ = self.recent.remove(hash); // испорчено: пиры дадут новое
        }
        info
    }

    /// Откладывает описания открытых раздач, которых в списке нет: Lampa сама ничего не записывает, и второй раз фильм
    /// ждал бы описания от пиров, как в первый.
    fn remember(&self) {
        let new: Vec<Hash> = lock(&self.cards).iter().filter(|(_, k)| !k.noted && !k.save).map(|(h, _)| *h).collect();
        for hash in new {
            let _noting = lock(&self.noting); // удалят раздачу, пока пишем, — сотрут и описание
            let Some(info) = self.engine.as_ref().and_then(|e| e.info(hash)) else { continue };
            let Some(true) = lock(&self.cards).get_mut(&hash).map(|k| !std::mem::replace(&mut k.noted, true)) else { continue };
            if !self.stored(hash)
                && let Err(e) = self.recent.put(hash, &info)
            {
                crate::log!("описание раздачи {hash} на следующий раз не отложено: {e}");
            }
        }
    }

    /// Отдаёт раздачу качалке и запоминает карточку.
    fn launch(&self, live: &mut HashMap<Hash, Live>, mut src: Source, card: Card, save: bool) -> Result<()> {
        if src.info.is_empty() && self.engine()?.info(src.hash).is_none() {
            let kept = || self.kept.get().and_then(|f| f(src.hash));
            src.info = kept().or_else(|| self.recall(src.hash)).unwrap_or_default();
        }
        let (hash, trackers) = (src.hash, src.trackers.clone());
        self.engine()?.add(src)?;
        if let Some(tell) = self.opened.get() {
            tell(hash);
        }
        let now = Instant::now();
        let until = now + self.idle().min(ASK_WAIT);
        let l = live.entry(hash).or_insert_with(|| Live {
            asked: now,
            until,
            known: false,
            preload: 0,
            warmed: (0, now),
            readers: Arc::default(),
        });
        l.keep(until);
        let mut cards = lock(&self.cards);
        let timestamp = card.timestamp;
        let k = cards.entry(hash).or_insert_with(|| Known { card: Card { timestamp, ..Card::default() }, ..Known::default() });
        k.card = std::mem::take(&mut k.card).or(card);
        for t in trackers {
            if k.trackers.len() < TRACKERS && !k.trackers.contains(&t) {
                k.trackers.push(t);
            }
        }
        k.save |= save;
        Ok(())
    }

    /// Раздача из базы, как если бы её прислало приложение. Без описания (файл испорчен) она всё
    /// равно откроется: описание дадут пиры.
    fn source(&self, hash: Hash, i: &Item) -> Source {
        let file = self.store.torrent(hash).map_err(Error::Io).and_then(|b| ts_engine::torrent_file(&b));
        let info = match file {
            Ok(s) if s.hash == hash => s.info,
            wrong => {
                let why = wrong.map_or_else(|e| e.to_string(), |_| "оно от другой раздачи".into());
                crate::log!("ОШИБКА: описание раздачи {hash} из базы не взять ({why}), спрашиваю у пиров");
                vec![]
            }
        };
        // Трекеры проверены `links::clean` до записи. Второй раз нельзя: она ждёт DNS, а мы под замком.
        Source { hash, name: i.name.clone(), trackers: i.trackers.clone(), peers: vec![], info }
    }

    /// Открывает раздачу из базы, если она ещё не открыта. Чужой хеш — не ошибка.
    fn raise(&self, hash: Hash) {
        if self.get(hash).is_some() || !self.stored(hash) {
            return;
        }
        let mut live = lock(&self.live);
        let Some(i) = self.store.get(hash).filter(|_| self.get(hash).is_none()) else { return };
        let src = self.source(hash, &i);
        let save = src.info.is_empty(); // описание придёт от пиров — запишем заново
        if let Err(e) = self.launch(&mut live, src, Card::from(&*i), save) {
            // Приложения спрашивают раз в секунду, журналу столько строк не нужно.
            let mut last = lock(&self.failed);
            if last.is_none_or(|t| t.elapsed() > RETRY) {
                crate::log!("ОШИБКА: раздача {hash} из базы не открылась: {e}");
                *last = Some(Instant::now());
            }
            return;
        }
        self.rename(hash, &i);
    }

    /// Имена в базе записаны прежней сборкой, а нынешняя прочла их лучше (`name.utf-8`): обновляем карточку.
    fn rename(&self, hash: Hash, was: &Item) {
        let Some(t) = self.get(hash).filter(|t| !t.files.is_empty() && (t.name != was.name || t.files != was.files)) else { return };
        // Название, которое человек или приложение дали сами, не трогаем.
        if let Some(k) = lock(&self.cards).get_mut(&hash).filter(|k| k.card.title == was.name) {
            k.card.title = t.name.clone();
        }
        let change = |i: &mut Item| {
            if i.title == i.name {
                i.title = t.name.clone();
            }
            (i.name, i.files) = (t.name.clone(), t.files.clone());
        };
        if let Err(e) = self.store.edit(hash, change) {
            crate::log!("ОШИБКА: имена раздачи {hash} в базе не обновлены: {e}");
        }
    }

    /// Записывает открытую раздачу в базу: сразу или когда придёт описание.
    pub fn save(&self, hash: Hash) {
        let _live = lock(&self.live);
        if let Some(k) = lock(&self.cards).get_mut(&hash) {
            k.save = true;
        }
        self.persist(hash);
    }

    /// Записывает то, что просили записать и у чего появилось описание. Закрытую до этого раздачу
    /// в базу не пишем, как и TorrServer.
    pub fn save_ready(&self) {
        let wait: Vec<Hash> =
            lock(&self.cards).iter().filter(|(_, k)| k.save && k.again.is_none_or(|t| t <= Instant::now())).map(|(h, _)| *h).collect();
        for h in wait {
            let _live = lock(&self.live);
            self.persist(h);
        }
        self.remember();
    }

    /// Вызывается под замком `live`. `true` — раздача сейчас записана на диск.
    fn persist(&self, hash: Hash) -> bool {
        let Some((t, info)) = self.get(hash).and_then(|t| Some((t, self.engine.as_ref()?.info(hash)?))) else { return false };
        let mut cards = lock(&self.cards);
        let Some(k) = cards.get_mut(&hash).filter(|k| k.save) else { return false };
        k.save = false;
        // Описание прислали пиры, а название — «кракозябры» прежней сборки: как в `rename`.
        if self.store.get(hash).is_some_and(|i| i.name != t.name && i.title == i.name && k.card.title == i.name) {
            k.card.title = t.name.clone();
        }
        let (c, trackers) = (k.card.clone(), k.trackers.clone());
        drop(cards);
        let item = Item {
            title: if c.title.is_empty() { t.name.clone() } else { c.title },
            poster: c.poster,
            category: c.category,
            data: c.data,
            timestamp: c.timestamp,
            name: t.name,
            size: t.size,
            trackers,
            files: t.files,
        };
        if let Err(e) = self.store.put(hash, item, &info) {
            let (why, mut new) = (why(&e), true);
            if let Some(k) = lock(&self.cards).get_mut(&hash) {
                // Диск может освободиться, а слишком большая раздача меньше не станет.
                if e.kind() != std::io::ErrorKind::InvalidData {
                    (k.save, k.again) = (true, Some(Instant::now() + RETRY));
                }
                new = k.unsaved.as_ref() != Some(&why);
                k.unsaved = Some(why);
            }
            // Повторяем раз в 10 секунд, журналу хватит одной строки на причину.
            if new {
                crate::log!("ОШИБКА: раздача {hash} не записана в базу: {e}");
            }
            return false;
        }
        if lock(&self.cards).get_mut(&hash).and_then(|k| k.unsaved.take()).is_some() {
            crate::log!("раздача {hash} записана в базу");
        }
        true
    }

    pub fn stored(&self, hash: Hash) -> bool {
        self.store.get(hash).is_some()
    }

    /// Открытая раздача, без продления. Лежащую в базе не открывает.
    pub fn get(&self, hash: Hash) -> Option<Torrent> {
        self.engine.as_ref()?.get(hash)
    }

    /// То же по просьбе приложения: пока о раздаче спрашивают, она не простаивает. Лежащую в базе
    /// открывает.
    pub fn find(&self, hash: Hash) -> Option<Torrent> {
        self.raise(hash);
        self.keep(hash, self.idle().min(ASK_WAIT));
        self.get(hash)
    }

    /// Ждёт описание, раздачу из базы открывает. Пока его ждут, раздачу без описания не закрывают.
    pub fn wait_info(&self, hash: Hash, wait: Duration) -> Option<Torrent> {
        self.raise(hash);
        if let Some(l) = lock(&self.live).get_mut(&hash) {
            l.asked = Instant::now();
        }
        self.keep(hash, self.idle().min(ASK_WAIT));
        self.engine.as_ref()?.wait_info(hash, wait)
    }

    /// Держит раздачу открытой ещё немного, хотя её никто не смотрит: её скачивают или раздают. Закрытую открывает —
    /// из базы, а если её там нет, то из `src`.
    pub fn hold(&self, hash: Hash, title: &str, src: impl FnOnce() -> Option<Source>) -> Result<()> {
        self.raise(hash);
        if self.get(hash).is_none() {
            let src = src().ok_or(Error::NoTorrent)?;
            let card = Card { title: title.into(), timestamp: unix(), ..Card::default() };
            self.launch(&mut lock(&self.live), src, card, false)?;
        }
        if let Some(l) = lock(&self.live).get_mut(&hash) {
            l.keep(Instant::now() + HOLD);
            l.asked = Instant::now(); // описания ищем, пока раздача в очереди
        }
        Ok(())
    }

    /// Закрывает раздачу, которую открыли только ради списка файлов. Сохранённую, ту, что кто-то смотрит или греет, не трогает.
    pub fn close_unused(&self, hash: Hash) -> Result<bool> {
        let mut live = lock(&self.live);
        let Some(l) = live.get(&hash) else { return Ok(false) };
        let saved = self.stored(hash) || lock(&self.cards).get(&hash).is_some_and(|k| k.save);
        if saved || Arc::strong_count(&l.readers) > 1 || self.get(hash).is_some_and(|t| t.stats.preload_size > 0) {
            return Ok(false);
        }
        self.shut(hash, false)?;
        live.remove(&hash);
        Ok(true)
    }

    /// Трекеры открытой раздачи.
    pub fn trackers(&self, hash: Hash) -> Vec<String> {
        lock(&self.cards).get(&hash).map(|k| k.trackers.clone()).unwrap_or_default()
    }

    pub fn title(&self, hash: Hash) -> String {
        self.card(hash).title
    }

    fn keep(&self, hash: Hash, time: Duration) {
        if let Some(l) = lock(&self.live).get_mut(&hash) {
            l.keep(Instant::now() + time);
        }
    }

    fn card(&self, hash: Hash) -> Card {
        let open = lock(&self.cards).get(&hash).map(|k| k.card.clone());
        open.or_else(|| self.store.get(hash).map(|i| Card::from(&*i))).unwrap_or_default()
    }

    fn show(&self, t: &Torrent) -> Status {
        self.show_with(t, &self.card(t.hash))
    }

    fn show_with(&self, t: &Torrent, c: &Card) -> Status {
        Status::new(t, c, Extra { asked: self.preloaded(t.hash), stored: self.stored(t.hash), torrs: self.torrs(t) })
    }

    /// Ссылка на раздачу одной строкой. Как у TorrServer, только у открытой, у которой есть описание.
    fn torrs(&self, t: &Torrent) -> String {
        if t.phase != Phase::Working || t.files.is_empty() {
            return String::new();
        }
        let mut cards = lock(&self.cards);
        let Some(k) = cards.get_mut(&t.hash) else { return String::new() };
        let title = if k.card.title.is_empty() { &t.name } else { &k.card.title };
        let mut from = DefaultHasher::new();
        (title, &k.card.poster, &k.card.category, t.size, &k.trackers).hash(&mut from);
        let from = from.finish();
        if let Some((_, s)) = k.torrs.as_ref().filter(|x| x.0 == from) {
            return s.clone();
        }
        let s = torrs::pack(t.hash, title, &k.card.poster, &k.card.category, t.size, &k.trackers);
        k.torrs = Some((from, s.clone()));
        s
    }

    /// Раздачу из базы заодно открывает и отвечает «в базе»: приложения спрашивают, пока не увидят
    /// список файлов.
    pub fn status(&self, hash: Hash) -> Option<Status> {
        let closed = if self.get(hash).is_none() { self.store.get(hash).map(|i| self.show(&closed(hash, &i))) } else { None };
        let open = self.find(hash);
        closed.or_else(|| open.map(|t| self.show(&t)))
    }

    fn preloaded(&self, hash: Hash) -> u64 {
        lock(&self.live).get(&hash).map_or(0, |l| l.preload)
    }

    /// Начинает предзагрузку. `false` — ждать нечего: она выключена или уже идёт другая, а её
    /// TorrServer не прерывает.
    pub fn preload(&self, hash: Hash, file: usize, size: u64) -> Result<bool> {
        let mut live = lock(&self.live);
        let t = self.get(hash).ok_or(Error::NoTorrent)?;
        if size == 0 || t.stats.preload_size > 0 {
            return Ok(false);
        }
        self.engine()?.preload(hash, file, size)?;
        if let Some(l) = live.get_mut(&hash) {
            l.warmed = (0, Instant::now());
            l.preload = size.min(t.files.get(file.wrapping_sub(1)).map_or(0, |f| f.len));
        }
        Ok(true)
    }

    pub fn added(&self, hash: Hash) -> u64 {
        self.card(hash).timestamp
    }

    /// Открытые и лежащие в базе (у них `Phase::Closed`); новые сверху, как у TorrServer.
    pub fn all(&self) -> Vec<(Torrent, Card)> {
        let mut l: Vec<_> = self.engine.iter().flat_map(|e| e.list()).collect();
        let open: HashSet<Hash> = l.iter().map(|t| t.hash).collect();
        l.extend(self.store.all().iter().filter(|(h, _)| !open.contains(h)).map(|(h, i)| closed(*h, i)));
        let mut l: Vec<_> = l.into_iter().map(|t| (self.card(t.hash), t)).map(|(c, t)| (t, c)).collect();
        l.sort_by(|(_, a), (_, b)| (b.timestamp, &b.title).cmp(&(a.timestamp, &a.title)));
        l
    }

    /// Обходит то же, что `all`, но ничего не копирует и порядка не держит: страница спрашивает
    /// это раз в секунду.
    pub fn glance(&self, mut see: impl FnMut(Glance)) {
        let open: Vec<_> = self.engine.iter().flat_map(|e| e.list()).collect();
        for t in &open {
            // Открытых единицы, их карточки можно и скопировать; `data` не нужна.
            let brief = |c: &Card| [c.title.clone(), c.category.clone(), c.poster.clone()];
            let (own, unsaved) = lock(&self.cards).get(&t.hash).map(|k| (brief(&k.card), k.unsaved.clone())).unzip();
            // Лежащая в базе из списка не пропадёт, даже если новая запись не удалась.
            let unsaved = unsaved.flatten().filter(|_| !self.stored(t.hash));
            let stored = || self.store.get(t.hash).map(|i| [i.title.clone(), i.category.clone(), i.poster.clone()]);
            let [title, category, poster] = &own.or_else(stored).unwrap_or_default();
            let (info, unsaved) = (!t.files.is_empty(), unsaved.as_deref());
            see(Glance { hash: t.hash, title, category, poster, name: &t.name, info, open: Some(t), unsaved });
        }
        let open: HashSet<Hash> = open.iter().map(|t| t.hash).collect();
        for (hash, i) in self.store.all().iter().filter(|(h, _)| !open.contains(h)) {
            let (title, category, poster, name, info) = (&*i.title, &*i.category, &*i.poster, &*i.name, !i.files.is_empty());
            see(Glance { hash: *hash, title, category, poster, name, info, open: None, unsaved: None });
        }
    }

    pub fn list(&self) -> Vec<Status> {
        self.all().iter().map(|(t, c)| self.show_with(t, c)).collect()
    }

    /// Меняет карточку целиком, и в базе тоже; пустые `data` оставляют прежние. Чужой хеш — не ошибка.
    pub fn set(&self, hash: Hash, card: Card) -> Result<()> {
        let _live = lock(&self.live);
        // Сначала диск: при ошибке карточка остаётся прежней и там, и в памяти.
        self.store.edit(hash, |i| {
            i.title = if card.title.is_empty() { i.name.clone() } else { card.title.clone() };
            (i.poster, i.category) = (card.poster.clone(), card.category.clone());
            if !card.data.is_empty() {
                i.data = card.data.clone();
            }
        })?;
        if let Some(Known { card: c, .. }) = lock(&self.cards).get_mut(&hash) {
            let data = if card.data.is_empty() { std::mem::take(&mut c.data) } else { card.data };
            *c = Card { data, timestamp: c.timestamp, ..card };
        }
        Ok(())
    }

    /// Стирает всё, что в списке, вместе с кэшем. Кэш раздач, которых в списке уже нет, остаётся, как
    /// у TorrServer: его место займут новые. Карточки, которые не прочитались, тоже. Ошибка с одной раздачей остальным не мешает. Возвращает закрытые.
    pub fn wipe(&self) -> (Vec<Hash>, Result<()>) {
        if self.store.read_only() {
            return (vec![], Ok(()));
        }
        let (mut closed, mut result) = (vec![], Ok(()));
        for (t, _) in self.all() {
            match self.close(t.hash, true) {
                Ok(()) => closed.push(t.hash),
                Err(e) => result = Err(e),
            }
        }
        if let Err(e) = self.clear_recent() {
            result = Err(e);
        }
        (closed, result)
    }

    /// Забывает описания раздач, которых нет в списке.
    pub fn clear_recent(&self) -> Result<()> {
        let _noting = lock(&self.noting);
        self.recent.clear().map_err(Into::into)
    }

    /// Читатель файла для плеера и модулей; закрытую раздачу из базы открывает.
    pub fn reader(&self, hash: Hash, file: usize) -> Result<Box<dyn Reader>> {
        self.raise(hash);
        let how = ReadOptions { unverified: self.conf.now().yes("server.responsive") };
        let mut live = lock(&self.live);
        let r = self.engine()?.open(hash, file, how)?;
        let l = live.get_mut(&hash).ok_or(Error::NoTorrent)?;
        let now = Instant::now();
        l.keep(now + self.idle());
        let (all, id) = (self.viewers.clone(), self.viewers.next.fetch_add(1, Relaxed));
        lock(&all.last).insert(id, now);
        Ok(Box::new(Watched { r, _live: l.readers.clone(), all, id, told: now }))
    }

    /// Раздачи, у которых есть читатель, хотя бы и на паузе.
    pub fn watched(&self) -> Vec<Hash> {
        lock(&self.live).iter().filter(|(_, l)| Arc::strong_count(&l.readers) > 1).map(|(h, _)| *h).collect()
    }

    /// Сколько читателей открыто, с плеерами на паузе. 0 — никто не смотрит, помешать некому. Считаются все, кто
    /// взял файл через [`Library::reader`], и модули тоже. Фоновая работа сама не зритель: файл ей брать у качалки.
    pub fn viewers(&self) -> usize {
        lock(&self.viewers.last).len()
    }

    /// Идёт ли просмотр: кто-то получал данные недавно. Забытая пауза — уже не просмотр.
    pub fn playing(&self, now: Instant) -> bool {
        lock(&self.viewers.last).values().any(|t| now.saturating_duration_since(*t) < PLAYING)
    }

    /// Чужой хеш — не ошибка: приложения удаляют не глядя. `erase` стирает раздачу из базы и кэш, в
    /// том числе оставшийся от уже закрытой. База «только для чтения» стирать не даёт ничего, как у
    /// TorrServer.
    pub fn close(&self, hash: Hash, erase: bool) -> Result<()> {
        if erase && self.store.read_only() {
            return Ok(());
        }
        let mut live = lock(&self.live);
        let done = self.shut(hash, erase);
        if erase {
            self.store.remove(hash)?;
        }
        if done.is_ok() {
            live.remove(&hash);
        }
        drop(live);
        if erase {
            let _noting = lock(&self.noting);
            // Раздача уже удалена: из-за описания это не сбой.
            if let Err(e) = self.recent.remove(hash) {
                crate::log!("описание раздачи {hash} не стёрлось: {e}");
            }
        }
        done
    }

    /// Вызывается под замком `live`.
    fn shut(&self, hash: Hash, erase: bool) -> Result<()> {
        if let Some(e) = &self.engine {
            match e.close(hash, erase) {
                Err(Error::NoTorrent) => {}
                r => r?,
            }
        }
        lock(&self.cards).remove(&hash);
        Ok(())
    }

    /// Закрывает раздачи, которые никому не нужны, по правилам TorrServer: никто не читает (плеер на
    /// паузе соединение держит, значит читает), не греется, и о ней давно не спрашивали. Без
    /// описания ждём дольше. Ту, что просили записать, а диск не дал, держим: иначе она молча пропала бы из
    /// списка. Кэш на диске остаётся. Возвращает закрытые.
    pub fn close_idle(&self, now: Instant) -> Vec<Hash> {
        let (mut closed, mut lost, mut held) = (vec![], vec![], 0);
        let mut live = lock(&self.live);
        live.retain(|&hash, l| {
            let Some(t) = self.get(hash) else {
                lost.push(hash);
                return false;
            };
            let over = if t.phase == Phase::GettingInfo {
                now >= l.asked + INFO_WAIT + self.idle()
            } else {
                let mut warming = t.stats.preload_size > 0;
                if l.warmed.0 != t.stats.preloaded {
                    l.warmed = (t.stats.preloaded, now);
                }
                if warming && now >= l.warmed.1 + PRELOAD_STUCK {
                    crate::log!("раздача {hash}: предзагрузка не идёт, отменена");
                    warming = self.engine.as_ref().is_some_and(|e| e.preload(hash, 1, 0).is_err());
                }
                let busy = Arc::strong_count(&l.readers) > 1 || warming;
                if busy || !l.known {
                    l.known = true;
                    l.keep(now + self.idle());
                }
                now >= l.until
            };
            if !over {
                return true;
            }
            let unsaved = lock(&self.cards).get(&hash).is_some_and(|k| k.save && k.unsaved.is_some()) && !self.stored(hash);
            held += unsaved as usize;
            if unsaved && held <= UNSAVED {
                return true;
            }
            match self.shut(hash, false) {
                Ok(()) => {
                    let end = if unsaved { ", а записать её в список так и не удалось" } else { "" };
                    crate::log!("раздача {hash} закрыта: никто не смотрит{end}");
                    closed.push(hash);
                }
                Err(e) => crate::log!("раздача {hash} не закрыта: {e}"),
            }
            self.get(hash).is_some()
        });
        for hash in lost {
            self.fallen(&mut live, hash);
            closed.push(hash);
        }
        closed
    }

    /// Качалка закрыла раздачу сама, из-за сбоя. Ту, что просили записать в базу, но описание ещё не пришло,
    /// открываем снова: иначе она молча пропала бы из списка. Падает раз за разом — больше не трогаем.
    fn fallen(&self, live: &mut HashMap<Hash, Live>, hash: Hash) {
        let known = lock(&self.cards).remove(&hash);
        let Some(k) = known.filter(|k| k.save && !self.stored(hash)) else { return };
        if k.falls >= FALLS {
            return crate::log!("ОШИБКА: раздача {hash} падает раз за разом и в список не записана");
        }
        let src = Source { hash, name: k.card.title.clone(), trackers: k.trackers, peers: vec![], info: vec![] };
        if let Err(e) = self.launch(live, src, k.card, true) {
            // `Closed` — качалку остановили, это не сбой.
            if !matches!(e, Error::Closed) {
                crate::log!("ОШИБКА: раздача {hash} после сбоя не открылась: {e}");
            }
        } else if let Some(new) = lock(&self.cards).get_mut(&hash) {
            new.falls = k.falls + 1;
        }
    }
}

/// Раздача из базы в том виде, в каком качалка показывает открытые.
fn closed(hash: Hash, i: &Item) -> Torrent {
    Torrent {
        hash,
        name: i.name.clone(),
        phase: Phase::Closed,
        size: i.size,
        piece_len: 0,
        files: i.files.clone(),
        trackers: i.trackers.clone().into(),
        stats: Stats::default(),
    }
}

/// Причина, по которой раздача не записана: слово, которое страница переведёт, а если такого нет — ответ системы.
fn why(e: &std::io::Error) -> String {
    use std::io::ErrorKind::*;
    let word = match e.kind() {
        // Без номера ошибки это наш собственный предел, а не диск.
        StorageFull if e.raw_os_error().is_none() => "full",
        StorageFull | QuotaExceeded => "space",
        PermissionDenied | ReadOnlyFilesystem => "rights",
        InvalidData => "big",
        _ => return e.to_string(),
    };
    word.into()
}

/// Паника в одном запросе не должна закрыть список для остальных.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ts_contract::{Cache, FileInfo, Peer, Settings, Stats};

    /// Качалка без сети: помнит, что открыто.
    #[derive(Default)]
    struct Fake(Mutex<HashMap<Hash, Torrent>>, Mutex<HashMap<Hash, Vec<u8>>>);

    struct Silent;
    impl Reader for Silent {
        fn size(&self) -> u64 {
            100
        }
        fn next(&mut self, _: u64, _: usize, _: Duration) -> Result<Option<Chunk>> {
            Ok(None)
        }
    }

    impl Engine for Fake {
        fn port(&self) -> u16 {
            1
        }
        fn add(&self, s: Source) -> Result<()> {
            let phase = if s.info.is_empty() { Phase::GettingInfo } else { Phase::Working };
            let files = vec![FileInfo { path: "a".into(), len: 100 }].into();
            let t = Torrent {
                hash: s.hash,
                name: s.name,
                phase,
                size: 100,
                piece_len: 10,
                files,
                trackers: [].into(),
                stats: Stats::default(),
            };
            // Как и настоящая: описание, пришедшее позже, берёт и открытая раздача.
            let known = phase == Phase::Working;
            if known {
                self.1.lock().unwrap().insert(s.hash, s.info);
            }
            self.0
                .lock()
                .unwrap()
                .entry(s.hash)
                .and_modify(|t| {
                    if known {
                        t.phase = phase
                    }
                })
                .or_insert(t);
            Ok(())
        }
        fn get(&self, h: Hash) -> Option<Torrent> {
            self.0.lock().unwrap().get(&h).cloned()
        }
        fn list(&self) -> Vec<Torrent> {
            self.0.lock().unwrap().values().cloned().collect()
        }
        fn wait_info(&self, h: Hash, _: Duration) -> Option<Torrent> {
            self.get(h)
        }
        fn info(&self, h: Hash) -> Option<Arc<[u8]>> {
            self.get(h).filter(|t| t.phase == Phase::Working).map(|_| {
                // Описания в один байт — выдуманные, см. `add`.
                self.1.lock().unwrap().get(&h).filter(|i| i.len() > 1).map_or(Arc::from(&b"de"[..]), |i| i[..].into())
            })
        }
        fn close(&self, h: Hash, _: bool) -> Result<()> {
            self.0.lock().unwrap().remove(&h).map(|_| ()).ok_or(Error::NoTorrent)
        }
        fn open(&self, h: Hash, _: usize, _: ReadOptions) -> Result<Box<dyn Reader>> {
            self.get(h).map(|_| Box::new(Silent) as Box<dyn Reader>).ok_or(Error::NoTorrent)
        }
        fn preload(&self, h: Hash, _: usize, size: u64) -> Result<()> {
            self.0.lock().unwrap().get_mut(&h).unwrap().stats.preload_size = size;
            Ok(())
        }
        fn speed_test(&self, _: Hash, _: Duration, _: u64) -> Result<()> {
            Ok(())
        }
        fn peers(&self, _: Hash) -> Option<Vec<Peer>> {
            None
        }
        fn cache(&self, _: Hash) -> Option<Cache> {
            None
        }
        fn configure(&self, _: &Settings) -> Result<bool> {
            Ok(true)
        }
        fn stop(&self) {}
    }

    const IDLE: Duration = Duration::from_secs(30);

    fn library(n: u8) -> (Library, Arc<Fake>) {
        let e = Arc::new(Fake::default());
        let l = Library::new(
            Some(e.clone()),
            Arc::new(ts_conf::Config::open(Path::new("нет такой папки"), &[]).unwrap().0),
            Path::new("нет такой папки"),
            8090,
        );
        (0..n).for_each(|i| add(&l, i, true));
        (l, e)
    }

    fn add(l: &Library, i: u8, known: bool) {
        let src = Source { hash: h(i), name: i.to_string(), trackers: vec![], peers: vec![], info: vec![1; known.into()] };
        l.add(src, Card { title: format!("t{i}"), ..Card::default() }, false).unwrap();
    }

    /// Прежняя сборка записала «кракозябры», нынешняя прочла имена: карточка обновляется, своё название остаётся.
    #[test]
    fn better_names_reach_the_base() {
        let dir = std::env::temp_dir().join(format!("ts-names-{}", std::process::id()));
        let conf = Arc::new(ts_conf::Config::open(&dir, &[]).unwrap().0);
        let l = Library::new(Some(Arc::new(Fake::default())), conf, &dir, 8090);
        for (i, title) in [(1, "Старое"), (2, "Моё")] {
            let files = vec![FileInfo { path: "Старое/1".into(), len: 100 }].into();
            let item = Item { title: title.into(), name: "Старое".into(), files, ..Item::default() };
            l.store.put(h(i), item.clone(), b"de").unwrap();
            let src = Source { hash: h(i), name: i.to_string(), trackers: vec![], peers: vec![], info: vec![1] };
            l.add(src, Card::default(), false).unwrap();
            let now = l.store.get(h(i)).unwrap();
            assert_eq!(l.card(h(i)).title, now.title, "открытая и записанная");
            assert_eq!((&*now.name, &*now.files[0].path), (&*i.to_string(), "a"));
            assert_eq!(now.title, if i == 1 { "1" } else { "Моё" });
        }
        // то же, когда файла описания нет и его прислали пиры
        let item = Item { title: "Старое".into(), name: "Старое".into(), ..Item::default() };
        l.store.put(h(3), item.clone(), b"").unwrap();
        let src = Source { hash: h(3), name: "Новое".into(), trackers: vec![], peers: vec![], info: vec![1] };
        l.engine.as_ref().unwrap().add(src).unwrap();
        lock(&l.cards).insert(h(3), Known { card: Card::from(&item), save: true, ..Known::default() });
        assert!(l.persist(h(3)));
        assert_eq!((l.store.get(h(3)).unwrap().title.as_str(), l.card(h(3)).title.as_str()), ("Новое", "Новое"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn h(i: u8) -> Hash {
        Hash([i; 20])
    }

    #[test]
    fn idle_torrents_are_closed() {
        let (l, _) = library(4);
        add(&l, 9, false);
        let (t, s) = (Instant::now(), Duration::from_secs);
        assert_eq!(l.close_idle(t), []);
        let film = l.reader(h(1), 1).unwrap(); // смотрят или стоит на паузе
        assert!(l.preload(h(2), 1, 50).unwrap() && !l.preload(h(2), 1, 50).unwrap());
        assert_eq!(l.close_idle(t + s(20)), []);
        l.live.lock().unwrap().get_mut(&h(3)).unwrap().keep(t + s(50)); // о ней спрашивали
        assert_eq!(l.close_idle(t + s(31)), [h(0)]);
        assert_eq!(l.close_idle(t + s(51)), [h(3)]);
        assert_eq!(l.close_idle(t + s(89)), []);
        assert_eq!(l.close_idle(t + s(92)), [h(9)], "описания так и нет");
        assert_eq!(l.close_idle(t + s(10_000)), [h(2)], "пауза в несколько часов держит, вставшая предзагрузка — нет");
        drop(film);
        assert_eq!(l.close_idle(t + s(10_029)), []);
        assert_eq!(l.close_idle(t + s(10_031)), [h(1)]);
        assert!(l.live.lock().unwrap().is_empty() && l.cards.lock().unwrap().is_empty());
    }

    #[test]
    fn viewers_are_counted() {
        let (l, _) = library(2);
        let (t, s) = (Instant::now(), Duration::from_secs);
        assert!(l.viewers() == 0 && !l.playing(t));
        let (a, mut b) = (l.reader(h(0), 1).unwrap(), l.reader(h(1), 1).unwrap());
        assert!(l.viewers() == 2 && l.playing(t + s(590)));
        // Долгая пауза: спать можно, но зритель на месте. Ожидание без данных — не просмотр.
        let _ = b.next(0, 1, s(0));
        assert!(l.viewers() == 2 && !l.playing(t + s(620)));
        l.viewers.last.lock().unwrap().insert(0, t + s(615)); // продолжил
        assert!(l.playing(t + s(620)));
        drop(a);
        assert!(l.viewers() == 1 && !l.playing(t + s(620)));
        drop(b);
        assert!(l.viewers() == 0 && !l.playing(t));
    }

    /// Просмотром считаются данные, которые читатель получил.
    #[test]
    fn data_is_playing() {
        struct Full;
        impl Reader for Full {
            fn size(&self) -> u64 {
                1
            }
            fn next(&mut self, at: u64, _: usize, _: Duration) -> Result<Option<Chunk>> {
                Ok(Some(Chunk::Memory { data: Arc::from(vec![0]), at: at as usize, len: 1 }))
            }
        }
        let all = Arc::new(Viewers::default());
        let old = Instant::now() - Duration::from_secs(5);
        lock(&all.last).insert(7, old);
        let mut r = Watched { r: Box::new(Full), _live: Arc::default(), all: all.clone(), id: 7, told: old };
        r.next(0, 1, Duration::ZERO).unwrap();
        assert!(lock(&all.last)[&7] > old);
    }

    /// Качалка закрыла раздачи сама. Ту, что ждёт описания и записи в базу, открываем снова, но не без конца.
    #[test]
    fn a_fallen_magnet_comes_back() {
        let (l, e) = library(1);
        let src = |n| Source { hash: h(n), name: String::new(), trackers: vec!["udp://a:1".into()], peers: vec![], info: vec![] };
        let card = Card { title: "фильм".into(), ..Card::default() };
        l.add(src(7), card.clone(), true).unwrap();
        l.add(src(8), card, false).unwrap();
        let fall = |hashes: &[Hash]| {
            hashes.iter().for_each(|h| drop(e.close(*h, false)));
            let mut v = l.close_idle(Instant::now());
            v.sort();
            v
        };
        assert_eq!(fall(&[h(7), h(8), h(0)]), [h(0), h(7), h(8)], "модули узнают обо всех");
        assert!(l.get(h(8)).is_none() && l.get(h(0)).is_none());
        for _ in 1..FALLS {
            assert_eq!((l.card(h(7)).title.as_str(), l.get(h(7)).is_some()), ("фильм", true));
            fall(&[h(7)]);
        }
        assert!(l.get(h(7)).is_some() && l.cards.lock().unwrap()[&h(7)].trackers == ["udp://a:1"]);
        assert!(l.cards.lock().unwrap()[&h(7)].save, "просьба записать остаётся");
        l.add(src(6), Card::default(), true).unwrap();
        (0..=FALLS).for_each(|_| drop(fall(&[h(6)])));
        assert!(l.get(h(6)).is_none() && !l.cards.lock().unwrap().contains_key(&h(6)));
    }

    /// Фильм из Lampa в список не попадает, но второй раз его описание у пиров не спрашиваем — и после перезапуска тоже.
    #[test]
    fn remembers_what_was_opened() {
        let dir = std::env::temp_dir().join(format!("ts-library-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |ro: &str| {
            let conf = ts_conf::Config::open(&dir, &[("server.read_only", ro.into())]).unwrap().0;
            Library::new(Some(Arc::new(Fake::default())), Arc::new(conf), &dir, 8090)
        };
        let file = |name: &str| {
            let info = format!("d6:lengthi5e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}e", name.len(), "x".repeat(20));
            ts_engine::torrent_file(format!("d4:info{info}e").as_bytes()).unwrap()
        };
        let magnet = |hash| Source { hash, name: String::new(), trackers: vec![], peers: vec![], info: vec![] };
        let open = |l: &Library, hash| l.add(magnet(hash), Card::default(), false).map(|_| l.get(hash).unwrap().phase).unwrap();
        let (a, b) = (file("film"), file("other"));
        let l = start("no");
        for s in [&a, &b] {
            assert_eq!(open(&l, s.hash), Phase::GettingInfo, "первый раз — от пиров");
            l.add(Source { info: s.info.clone(), ..magnet(s.hash) }, Card::default(), false).unwrap();
        }
        l.save_ready();
        assert!(!l.stored(a.hash), "в список она от этого не попала");
        l.close(a.hash, false).unwrap();
        assert_eq!(open(&l, a.hash), Phase::Working);
        let l = start("no");
        assert!(l.list().is_empty());
        assert_eq!((open(&l, a.hash), open(&l, b.hash)), (Phase::Working, Phase::Working), "после перезапуска");
        // Удалил человек — забываем и описание.
        l.close(a.hash, true).unwrap();
        assert_eq!(open(&l, a.hash), Phase::GettingInfo);
        assert_eq!(open(&start("yes"), b.hash), Phase::Working, "только для чтения — читать можно");
        // Испорченный файл открыть не мешает.
        std::fs::write(dir.join(format!("recent/{}.torrent", b.hash)), "d4:infodee").unwrap();
        assert_eq!(open(&start("no"), b.hash), Phase::GettingInfo);
        // Описание не стирается — из списка раздача всё равно уходит.
        l.add(Source { info: a.info.clone(), ..magnet(a.hash) }, Card::default(), true).unwrap();
        assert!(l.stored(a.hash));
        let stuck = dir.join(format!("recent/{}.torrent", a.hash));
        let _ = std::fs::remove_file(&stuck);
        std::fs::create_dir(&stuck).unwrap();
        l.close(a.hash, true).unwrap();
        assert!(!l.stored(a.hash) && l.list().len() == 1, "осталась только вторая");
        std::fs::remove_dir(&stuck).unwrap();
        l.wipe().1.unwrap();
        assert_eq!(std::fs::read_dir(dir.join("recent")).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn stuck_preload_is_cancelled() {
        let (l, e) = library(1);
        let (t, s) = (Instant::now(), Duration::from_secs);
        l.preload(h(0), 1, 50).unwrap();
        assert_eq!(l.close_idle(t + s(100)), []);
        e.0.lock().unwrap().get_mut(&h(0)).unwrap().stats.preloaded = 5;
        assert_eq!(l.close_idle(t + s(110)), []); // сдвинулась
        assert_eq!(l.close_idle(t + s(229)), []);
        assert!(l.get(h(0)).unwrap().stats.preload_size > 0);
        assert_eq!(l.close_idle(t + s(231)), []);
        assert_eq!(l.get(h(0)).unwrap().stats.preload_size, 0);
        assert_eq!(l.close_idle(t + s(262)), [h(0)]);
    }

    #[test]
    fn closing_one_leaves_others() {
        let (l, _) = library(3);
        let film = l.reader(h(0), 1).unwrap();
        l.close(h(0), false).unwrap();
        l.close(h(0), true).unwrap(); // второй раз — не ошибка
        l.close(h(7), true).unwrap();
        assert_eq!(l.all().iter().map(|(_, c)| c.title.as_str()).collect::<Vec<_>>(), ["t2", "t1"]);
        // читатель прежней раздачи не держит новую с тем же хешем
        add(&l, 0, true);
        l.close_idle(Instant::now());
        assert_eq!(l.close_idle(Instant::now() + IDLE * 2).len(), 3);
        drop(film);
        add(&l, 5, true);
        let (closed, r) = l.wipe();
        assert!(closed == [h(5)] && r.is_ok() && l.list().is_empty());
    }

    /// Записанная раздача остаётся в списке закрытой, а удалённая до прихода описания не возвращается.
    #[test]
    fn stored_torrents() {
        let dir = std::env::temp_dir().join(format!("ts-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = || {
            let e = Arc::new(Fake::default());
            let conf = Arc::new(ts_conf::Config::open(&dir, &[]).unwrap().0);
            (Library::new(Some(e.clone()), conf, &dir, 8090), e)
        };
        let known = |e: &Fake, i| e.0.lock().unwrap().get_mut(&h(i)).unwrap().phase = Phase::Working;
        let (l, e) = start();
        for i in 0..4 {
            add(&l, i, i == 0);
            l.save(h(i));
        }
        assert!(l.stored(h(0)) && !l.stored(h(1)));
        l.close(h(1), true).unwrap(); // удалена, пока ждали описание
        l.close(h(2), false).unwrap(); // закрыта, пока ждали
        known(&e, 3);
        l.save_ready();
        assert_eq!([0, 1, 2, 3].map(|i| l.stored(h(i))), [true, false, false, true]);
        l.close_idle(Instant::now());
        assert_eq!(l.close_idle(Instant::now() + IDLE * 2).len(), 2);
        assert!(l.cards.lock().unwrap().is_empty() && l.list().len() == 2);

        let (l, e) = start();
        l.set(h(0), Card { title: "новое".into(), ..Card::default() }).unwrap();
        assert!(l.get(h(0)).is_none() && l.find(h(0)).is_some() && l.card(h(0)).title == "новое");
        // Описание в базе от другой раздачи: прежнее ждём от пиров и записываем заново.
        assert_eq!(l.get(h(0)).unwrap().phase, Phase::GettingInfo);
        std::fs::remove_file(dir.join(format!("torrents/{}.torrent", h(0)))).unwrap();
        known(&e, 0);
        l.save_ready();
        assert_eq!(l.store.torrent(h(0)).unwrap(), b"d4:infodee");
        // Прежние трекеры первыми, названное приложением — главнее.
        l.close(h(0), false).unwrap();
        l.store.edit(h(0), |i| i.trackers = vec!["udp://a:1".into()]).unwrap();
        let more = (0..100).map(|i| format!("udp://b:{i}")).chain(["udp://a:1".into()]).collect();
        let src = Source { hash: h(0), name: String::new(), trackers: more, peers: vec![], info: vec![1] };
        l.add(src, Card { title: "ещё".into(), ..Card::default() }, true).unwrap();
        let i = l.store.get(h(0)).unwrap();
        assert_eq!((i.trackers.len(), i.trackers[0].as_str(), i.title.as_str()), (TRACKERS, "udp://a:1", "ещё"));
        // Диск отказал: просьба записать остаётся и выполняется позже, а правка не принята.
        let (base, away) = (dir.join("torrents"), dir.join("away"));
        std::fs::rename(&base, &away).unwrap();
        std::fs::write(&base, "").unwrap();
        add(&l, 5, true);
        l.save(h(5));
        assert!(l.set(h(0), Card::default()).is_err() && l.card(h(0)).title == "ещё" && !l.stored(h(5)));
        l.save(h(0)); // эта уже в базе: повторная запись не удалась, но из списка она не пропадёт
        assert!(l.cards.lock().unwrap()[&h(0)].unsaved.is_some());
        // Незаписанную не закрываем, сколько бы она ни простояла, и страница знает причину.
        let unsaved = || {
            let mut v = vec![];
            l.glance(|g| v.extend(g.unsaved.map(|w| (g.hash, w.to_string()))));
            v
        };
        assert!(matches!(&unsaved()[..], [(hash, why)] if *hash == h(5) && !why.is_empty()), "{:?}", unsaved());
        l.close_idle(Instant::now());
        assert!(!l.close_idle(Instant::now() + IDLE * 100).contains(&h(5)) && l.get(h(5)).is_some());
        // Но не больше предела: остальные закрываются, как раньше.
        for i in 100..100 + UNSAVED as u8 {
            add(&l, i, true);
            l.save(h(i));
        }
        assert_eq!(unsaved().len(), UNSAVED + 1);
        l.close_idle(Instant::now());
        l.close_idle(Instant::now() + IDLE * 100);
        assert_eq!(unsaved().len(), UNSAVED);
        (100..100 + UNSAVED as u8).for_each(|i| l.close(h(i), false).unwrap());
        if l.get(h(5)).is_none() {
            add(&l, 5, true); // лишней могла оказаться и она
            l.save(h(5));
        }
        l.find(h(0)).unwrap(); // простоявшую закрыли, дальше она нужна открытой
        std::fs::remove_file(&base).unwrap();
        std::fs::rename(&away, &base).unwrap();
        l.save_ready();
        assert!(!l.stored(h(5)), "рано");
        l.cards.lock().unwrap().get_mut(&h(5)).unwrap().again = None;
        l.save_ready();
        assert!(l.stored(h(5)) && unsaved().is_empty());
        // Только для чтения: ничего не стирается и не закрывается.
        let conf = ts_conf::Config::open(&dir, &[("server.read_only", "yes".into())]).unwrap().0;
        let ro = Library::new(Some(e.clone()), Arc::new(conf), &dir, 8090);
        ro.close(h(0), true).unwrap();
        assert!(ro.wipe().0.is_empty() && ro.stored(h(0)) && ro.get(h(0)).is_some());
        assert_eq!(l.wipe().0.len(), 3);
        assert!(start().0.list().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Модуль приносит файл .torrent: раздача в базе и закрыта, а ту, что смотрят, не трогаем.
    #[test]
    fn stores_file() {
        let dir = std::env::temp_dir().join(format!("ts-library-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let start = |ro: &str| {
            let e = Arc::new(Fake::default());
            let conf = ts_conf::Config::open(&dir, &[("server.read_only", ro.into())]).unwrap().0;
            Library::new(Some(e), Arc::new(conf), &dir, 8090)
        };
        let l = start("no");
        let own = "http://127.0.0.1:8090/shutdown";
        let file = |name: &str| {
            let info = format!("d6:lengthi5e4:name{}:{name}12:piece lengthi16384e6:pieces20:{}e", name.len(), "x".repeat(20));
            format!("d8:announce{}:{own}4:info{info}e", own.len()).into_bytes()
        };
        assert!(matches!(l.store(b"d4:info"), Err(Error::BadLink)) && l.list().is_empty());
        let h = l.store(&file("film")).unwrap();
        assert!(l.stored(h) && l.get(h).is_none() && l.live.lock().unwrap().is_empty() && l.cards.lock().unwrap().is_empty());
        assert_eq!(l.store.get(h).unwrap().trackers, Vec::<String>::new(), "трекер на самом сервере");
        // название, которое дали раздаче, повторный файл не стирает
        l.set(h, Card { title: "моё".into(), ..Card::default() }).unwrap();
        l.find(h).unwrap();
        let film = l.reader(h, 1).unwrap();
        assert_eq!(l.store(&file("film")).unwrap(), h);
        assert!(l.get(h).is_some() && l.card(h).title == "моё", "открытую не закрывает");
        drop(film);
        // диск отказал: об этом сказано, иначе файл человека пропал бы
        let (base, away) = (dir.join("torrents"), dir.join("away"));
        std::fs::rename(&base, &away).unwrap();
        std::fs::write(&base, "").unwrap();
        assert!(matches!(l.store(&file("other")), Err(Error::Io(_))) && l.list().len() == 1);
        assert!(matches!(l.store(&file("film")), Err(Error::Io(_))) && l.stored(h), "прежняя запись есть, новой нет");
        std::fs::remove_file(&base).unwrap();
        std::fs::rename(&away, &base).unwrap();
        assert!(matches!(start("yes").store(&file("other")), Err(Error::Unsupported(_))));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
