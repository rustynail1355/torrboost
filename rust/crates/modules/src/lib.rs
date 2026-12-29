//! Все модули, которые есть в программе. Новый модуль — свой крейт `crates/mod-<имя>`, признак
//! в `Cargo.toml` и строка здесь.

use ts_module::{Def, Module};

#[cfg(feature = "web")]
mod manual;
#[cfg(feature = "web")]
mod web;
#[cfg(feature = "web")]
pub use manual::{is_manual, manual, manual_text};

/// Есть ли в программе то, что ведёт сам сервер. Постоянные, чтобы лишний код убрал компилятор.
pub const HAS_VIEWED: bool = cfg!(feature = "viewed");
pub const HAS_SITEFILTER: bool = cfg!(feature = "sitefilter");

/// Отметки «просмотрено» ведёт сам сервер: их ставит просмотр, а не запрос к модулю. Здесь только
/// выключатель, чтобы модуль был виден на странице.
struct Own;
impl Module for Own {}
const OWN: Def = Def { id: "", default: true, paths: &[], events: false, start: |_| Ok(Box::new(Own)) };
#[cfg(feature = "viewed")]
const VIEWED: Def = Def { id: "viewed", ..OWN };

/// Пароль и запрет сайтов сервер проверяет сам, до любого модуля: `gate.rs` в крейте `server`.
const PASSWORD: Def = Def { id: "password", default: false, ..OWN };
#[cfg(feature = "sitefilter")]
const SITEFILTER: Def = Def { id: "sitefilter", ..OWN };

pub static ALL: &[Def] = &[
    #[cfg(feature = "api_docs")]
    ts_mod_api_docs::DEF,
    // Раньше `discovery`: тот объявляет и порт HTTPS.
    #[cfg(feature = "https")]
    ts_mod_https::DEF,
    #[cfg(feature = "discovery")]
    ts_mod_discovery::DEF,
    #[cfg(feature = "dlna")]
    ts_mod_dlna::DEF,
    #[cfg(feature = "fuse")]
    ts_mod_fuse::DEF,
    #[cfg(feature = "mcp")]
    ts_mod_mcp::DEF,
    #[cfg(feature = "mediainfo")]
    ts_mod_mediainfo::DEF,
    #[cfg(feature = "msx")]
    ts_mod_msx::DEF,
    PASSWORD,
    #[cfg(feature = "search_rutor")]
    ts_mod_rutor::DEF,
    #[cfg(feature = "search_torznab")]
    ts_mod_torznab::DEF,
    #[cfg(feature = "sitefilter")]
    SITEFILTER,
    #[cfg(feature = "subtitles")]
    ts_mod_subtitles::DEF,
    #[cfg(feature = "telegram")]
    ts_mod_telegram::DEF,
    #[cfg(feature = "tmdb")]
    ts_mod_tmdb::DEF,
    #[cfg(feature = "transcode")]
    ts_mod_transcode::DEF,
    #[cfg(feature = "viewed")]
    VIEWED,
    #[cfg(feature = "watch_folder")]
    ts_mod_watch_folder::DEF,
    #[cfg(feature = "web")]
    web::DEF,
    #[cfg(feature = "webdav")]
    ts_mod_webdav::DEF,
];
