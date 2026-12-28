//! Раздача в том виде, в котором её ждут приложения.

use crate::library::Card;
use serde::Serialize;
use ts_contract::{Phase, Torrent};

fn none<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// Имена и порядок полей — как у TorrServer. Нулевые он пропускает, кроме первых и `stat`.
#[derive(Serialize)]
pub struct Status {
    title: String,
    category: String,
    poster: String,
    #[serde(skip_serializing_if = "none")]
    data: String,
    timestamp: u64,
    #[serde(skip_serializing_if = "none")]
    name: String,
    hash: String,
    #[serde(skip_serializing_if = "none")]
    torrs_hash: String,
    stat: u8,
    stat_string: &'static str,
    #[serde(skip_serializing_if = "none")]
    loaded_size: u64,
    #[serde(skip_serializing_if = "none")]
    torrent_size: u64,
    #[serde(skip_serializing_if = "none")]
    preloaded_bytes: u64,
    #[serde(skip_serializing_if = "none")]
    preload_size: u64,
    #[serde(skip_serializing_if = "none")]
    download_speed: f64,
    #[serde(skip_serializing_if = "none")]
    upload_speed: f64,
    #[serde(skip_serializing_if = "none")]
    total_peers: u32,
    #[serde(skip_serializing_if = "none")]
    pending_peers: u32,
    #[serde(skip_serializing_if = "none")]
    active_peers: u32,
    #[serde(skip_serializing_if = "none")]
    connected_seeders: u32,
    #[serde(skip_serializing_if = "none")]
    half_open_peers: u32,
    #[serde(skip_serializing_if = "none")]
    bytes_written: u64,
    #[serde(skip_serializing_if = "none")]
    bytes_written_data: u64,
    #[serde(skip_serializing_if = "none")]
    bytes_read: u64,
    #[serde(skip_serializing_if = "none")]
    bytes_read_data: u64,
    #[serde(skip_serializing_if = "none")]
    bytes_read_useful_data: u64,
    #[serde(skip_serializing_if = "none")]
    chunks_written: u64,
    #[serde(skip_serializing_if = "none")]
    chunks_read: u64,
    #[serde(skip_serializing_if = "none")]
    chunks_read_useful: u64,
    #[serde(skip_serializing_if = "none")]
    chunks_read_wasted: u64,
    #[serde(skip_serializing_if = "none")]
    pieces_dirtied_good: u64,
    #[serde(skip_serializing_if = "none")]
    pieces_dirtied_bad: u64,
    /// Пока описания нет, поля нет совсем: пустой список приложения приняли бы за ответ.
    #[serde(skip_serializing_if = "none")]
    file_stats: Vec<File>,
}

#[derive(Serialize, PartialEq)]
struct File {
    id: usize,
    path: String,
    #[serde(skip_serializing_if = "none")]
    length: u64,
}

/// Что знает о раздаче сервер, а не качалка.
pub struct Extra {
    /// Сколько просили согреть в последний раз, 0 — не просили.
    pub asked: u64,
    /// Записана в базу.
    pub stored: bool,
    /// Ссылка `torrs://` без приставки: в ней и название с постером.
    pub torrs: String,
}

impl Status {
    /// Для ответа на `r`. В `torrs_hash` лежат трекеры, а в адресе закрытого трекера — личный ключ: чужому сайту
    /// его не отдаём.
    pub fn seen_by(mut self, r: &ts_http::Request) -> Status {
        if crate::guard::danger(r).is_err() {
            self.torrs_hash.clear();
        }
        self
    }

    pub fn new(t: &Torrent, c: &Card, Extra { asked, stored, torrs }: Extra) -> Status {
        let s = &t.stats;
        let (stat, stat_string) = match t.phase {
            Phase::GettingInfo => (1, "Torrent getting info"),
            Phase::Working if s.preload_size > 0 => (2, "Torrent preload"),
            Phase::Working => (3, "Torrent working"),
            Phase::Closed if stored => (5, "Torrent in db"),
            Phase::Closed => (4, "Torrent closed"),
        };
        // У раздачи из базы списка файлов здесь нет: по нему приложения узнают, что она открылась.
        let shown = stat != 5;
        Status {
            title: if c.title.is_empty() { t.name.clone() } else { c.title.clone() },
            category: c.category.clone(),
            poster: c.poster.clone(),
            data: if c.data.is_empty() && stored && !t.files.is_empty() { data(t) } else { c.data.clone() },
            timestamp: c.timestamp,
            name: if shown { t.name.clone() } else { String::new() },
            hash: t.hash.to_string(),
            torrs_hash: torrs,
            stat,
            stat_string,
            loaded_size: s.loaded,
            torrent_size: t.size,
            // Вне предзагрузки TorrServer показывает здесь весь кэш, и пульт это читает.
            preloaded_bytes: if s.preload_size > 0 { s.preloaded } else { s.loaded },
            preload_size: if s.preload_size > 0 { s.preload_size } else { asked },
            download_speed: s.down_speed,
            upload_speed: s.up_speed,
            // Пир, который пришёл сам, в списке известных не числится.
            total_peers: s.peers_known.max(s.peers_active),
            pending_peers: s.peers_pending,
            active_peers: s.peers_active,
            connected_seeders: s.seeders,
            half_open_peers: s.peers_dialing,
            bytes_written: s.written,
            bytes_written_data: s.written_data,
            bytes_read: s.read,
            bytes_read_data: s.read_data,
            bytes_read_useful_data: s.read_useful,
            chunks_written: s.blocks_written,
            chunks_read: s.blocks_read,
            chunks_read_useful: s.blocks_useful,
            chunks_read_wasted: s.blocks_wasted,
            pieces_dirtied_good: s.pieces_good,
            pieces_dirtied_bad: s.pieces_bad,
            file_stats: if shown { files(t) } else { vec![] },
        }
    }
}

fn files(t: &Torrent) -> Vec<File> {
    t.files.iter().enumerate().map(|(i, f)| File { id: i + 1, path: f.path.clone(), length: f.len }).collect()
}

/// Если приложение ничего своего не сохранило, TorrServer кладёт в `data` список файлов: по нему
/// Lampa показывает раздачу из базы, не открывая её.
fn data(t: &Torrent) -> String {
    // Порядок полей — как у TorrServer, `json!` расставил бы их по алфавиту.
    format!("{{\"TorrServer\":{{\"Files\":{}}}}}", serde_json::to_string(&files(t)).unwrap_or_default())
}
