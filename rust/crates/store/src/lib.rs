//! База раздач: папка, где у каждой раздачи два своих файла.
//!
//! - `<хеш>.json` — карточка: название, постер, файлы. Есть карточка — есть и раздача в списке.
//! - `<хеш>.torrent` — описание, обычный файл .torrent. Пишется раньше карточки.
//!
//! Файл заменяется целиком или не меняется вовсе, поэтому выключение питания не портит базу, а
//! испорченный файл отнимает одну раздачу, а не все. Карточки лежат и в памяти, описания — нет.

mod recent;
mod viewed;

pub use recent::Recent;
pub use viewed::{Marks, Viewed};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use ts_contract::{FileInfo, Hash};

/// Предел любого файла базы: испорченный не должен занять всю память.
const FILE_MAX: usize = 32 << 20;
/// Пределы базы. Сохранить раздачу может и чужая страница, а карточки лежат в памяти и читаются
/// при каждом запуске. Обычная карточка — меньше килобайта.
const ITEMS_MAX: usize = 10_000;
const CARD_MAX: usize = 8 << 20;
const CARDS_MAX: usize = 64 << 20;
const TORRENTS_MAX: u64 = 2 << 30;

/// Карточка раздачи.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    pub title: String,
    pub poster: String,
    pub category: String,
    /// Что приложения хранят о раздаче для себя.
    pub data: String,
    /// Когда добавлена, секунды.
    pub timestamp: u64,
    /// Имя из описания.
    pub name: String,
    pub size: u64,
    pub trackers: Vec<String>,
    /// В порядке номеров, которыми их называют приложения.
    #[serde(with = "files")]
    pub files: Arc<[FileInfo]>,
}

mod files {
    use super::*;

    pub fn serialize<S: serde::Serializer>(f: &[FileInfo], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(f.iter().map(|f| (&f.path, f.len)))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Arc<[FileInfo]>, D::Error> {
        Ok(Vec::<(String, u64)>::deserialize(d)?.into_iter().map(|(path, len)| FileInfo { path, len }).collect())
    }
}

struct Stored {
    item: Arc<Item>,
    /// Сколько байт в карточке и в описании.
    size: [usize; 2],
}

pub struct Store {
    dir: PathBuf,
    read_only: bool,
    items: RwLock<BTreeMap<Hash, Stored>>,
    /// Пишет один: иначе в файле и в памяти могли бы остаться разные карточки.
    turn: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Читает файл не длиннее предела.
fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut b = vec![];
    std::fs::File::open(path)?.take(FILE_MAX as u64 + 1).read_to_end(&mut b)?;
    if b.len() > FILE_MAX { Err(too_large()) } else { Ok(b) }
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "больше, чем помещается в файл базы")
}

/// Длина файла; 0 — его нет.
fn len(path: &Path) -> usize {
    std::fs::metadata(path).map_or(0, |m| m.len() as usize)
}

/// Записывает файл; папку заводит, только когда в неё есть что положить.
fn save(path: &Path, data: &[u8]) -> io::Result<()> {
    if data.len() > FILE_MAX {
        return Err(too_large());
    }
    path.parent().map_or(Ok(()), ts_sys::create_dir)?;
    ts_sys::save(path, data)
}

/// Имя файла базы: `<хеш маленькими буквами>.<вид>`. Остальное в папке не наше.
fn ours(name: &str) -> Option<(Hash, &str)> {
    let (hash, kind) = name.split_once('.')?;
    let h: Hash = hash.parse().ok()?;
    (h.to_string() == hash).then_some((h, kind))
}

impl Store {
    /// Открывает базу и говорит, что прочитать не удалось. Непрочитанные файлы остаются на месте.
    pub fn open(dir: &Path, read_only: bool) -> (Store, Vec<String>) {
        let (mut items, mut notes) = (BTreeMap::new(), vec![]);
        match std::fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => notes.push(format!("ОШИБКА: база раздач {} не читается: {e}", dir.display())),
            Ok(list) => {
                for f in list {
                    let path = match f {
                        Ok(f) => f.path(),
                        Err(e) => {
                            notes.push(format!("ОШИБКА: база раздач {} прочитана не вся: {e}", dir.display()));
                            break;
                        }
                    };
                    match path.file_name().and_then(|n| ours(n.to_str()?)) {
                        Some((hash, "json")) => match read(&path).and_then(|b| Ok((serde_json::from_slice(&b)?, b.len()))) {
                            Ok((item, n)) => {
                                let size = [n, len(&path.with_extension("torrent"))];
                                items.insert(hash, Stored { item: Arc::new(item), size });
                            }
                            Err(e) => notes.push(format!("ОШИБКА: раздача из {} пропущена: {e}", path.display())),
                        },
                        // Недописанное при выключении питания.
                        Some((_, "json.tmp" | "torrent.tmp")) if !read_only => drop(std::fs::remove_file(&path)),
                        _ => {}
                    }
                }
            }
        }
        (Store { dir: dir.into(), read_only, items: RwLock::new(items), turn: Mutex::default() }, notes)
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    fn path(&self, hash: Hash, kind: &str) -> PathBuf {
        self.dir.join(format!("{hash}.{kind}"))
    }

    pub fn get(&self, hash: Hash) -> Option<Arc<Item>> {
        self.items.read().unwrap_or_else(PoisonError::into_inner).get(&hash).map(|s| s.item.clone())
    }

    pub fn all(&self) -> Vec<(Hash, Arc<Item>)> {
        self.items.read().unwrap_or_else(PoisonError::into_inner).iter().map(|(h, s)| (*h, s.item.clone())).collect()
    }

    /// Файл .torrent целиком. Тот ли он, проверяет тот, кто его разбирает.
    pub fn torrent(&self, hash: Hash) -> io::Result<Vec<u8>> {
        read(&self.path(hash, "torrent"))
    }

    /// Записывает раздачу; `info` — словарь `info` как есть. В базу «только для чтения» не пишет
    /// никто, и это не ошибка.
    pub fn put(&self, hash: Hash, item: Item, info: &[u8]) -> io::Result<()> {
        if self.read_only {
            return Ok(());
        }
        let _turn = lock(&self.turn);
        let (path, torrent, card) = (self.path(hash, "torrent"), torrent(&item.trackers, info), serde_json::to_vec(&item)?);
        // Сначала пределы: описание без карточки осталось бы на диске ничьим.
        self.room(hash, card.len(), torrent.len())?;
        // Описание не меняется; переписываем, только если на диске не то.
        if read(&path).ok().as_ref() != Some(&torrent) {
            save(&path, &torrent)?;
        }
        self.card(hash, item, &card, torrent.len())
    }

    /// Хватит ли места раздаче с карточкой и описанием такой длины.
    fn room(&self, hash: Hash, card: usize, torrent: usize) -> io::Result<()> {
        let items = self.items.read().unwrap_or_else(PoisonError::into_inner);
        let others = || items.iter().filter(|(h, _)| **h != hash).map(|(_, s)| s.size);
        // Место появится, если удалить ненужное; слишком большая раздача меньше не станет.
        let full = |what| Err(io::Error::new(io::ErrorKind::StorageFull, what));
        if card > CARD_MAX || torrent > FILE_MAX {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "описание или карточка раздачи слишком велики"));
        }
        // Старую раздачу не отвергаем за то, что база уже полна: места она прибавит немного.
        let new = !items.contains_key(&hash);
        if new && (items.len() >= ITEMS_MAX || others().map(|s| s[0]).sum::<usize>() + card > CARDS_MAX) {
            return full("база раздач полна: удалите ненужные");
        }
        if new && others().map(|s| s[1] as u64).sum::<u64>() + torrent as u64 > TORRENTS_MAX {
            return full("описания раздач заняли 2 ГБ: удалите ненужные");
        }
        Ok(())
    }

    /// Меняет карточку. `false` — такой раздачи в базе нет.
    pub fn edit(&self, hash: Hash, change: impl FnOnce(&mut Item)) -> io::Result<bool> {
        if self.read_only {
            return Ok(self.get(hash).is_some());
        }
        let _turn = lock(&self.turn);
        let Some(old) = self.get(hash) else { return Ok(false) };
        let mut item = (*old).clone();
        change(&mut item);
        if item != *old {
            let card = serde_json::to_vec(&item)?;
            let torrent = len(&self.path(hash, "torrent"));
            self.room(hash, card.len(), torrent)?;
            self.card(hash, item, &card, torrent)?;
        }
        Ok(true)
    }

    fn card(&self, hash: Hash, item: Item, card: &[u8], torrent: usize) -> io::Result<()> {
        save(&self.path(hash, "json"), card)?;
        let new = Stored { item: Arc::new(item), size: [card.len(), torrent] };
        self.items.write().unwrap_or_else(PoisonError::into_inner).insert(hash, new);
        Ok(())
    }

    /// Удаляет раздачу, в том числе ту, чья карточка не прочиталась. Нет такой — не ошибка.
    pub fn remove(&self, hash: Hash) -> io::Result<()> {
        if self.read_only {
            return Ok(());
        }
        let _turn = lock(&self.turn);
        // Карточка первой: без описания раздача ещё откроется, а описание без карточки — просто лишний файл.
        for kind in ["json", "torrent"] {
            let path = self.path(hash, kind);
            if path.try_exists()? {
                ts_sys::remove(&path)?;
            }
            if kind == "json" {
                self.items.write().unwrap_or_else(PoisonError::into_inner).remove(&hash);
            }
        }
        Ok(())
    }
}

/// Обычный файл .torrent: его поймёт любая программа.
fn torrent(trackers: &[String], info: &[u8]) -> Vec<u8> {
    let text = |s: &str| format!("{}:{s}", s.len());
    let mut b = String::from("d");
    if let Some(first) = trackers.first() {
        b += &format!("{}{}{}l", text("announce"), text(first), text("announce-list"));
        trackers.iter().for_each(|t| b += &format!("l{}e", text(t)));
        b += "e";
    }
    b += &text("info");
    let mut b = b.into_bytes();
    b.extend_from_slice(info);
    b.push(b'e');
    b
}

#[cfg(test)]
mod tests;
