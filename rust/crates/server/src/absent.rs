//! Модули, которых в этой сборке нет: у Boost Mini это почти все. Файл настроек у обеих сборок общий, поэтому
//! о включённом, но отсутствующем модуле говорим в журнале, а не молчим.

use std::path::Path;
use ts_conf::{Config, ModuleItem};

fn has(id: &str) -> bool {
    ts_modules::ALL.iter().any(|d| d.id == id)
}

/// Чьи это ключи запуска: в подсказке показываем только действующие.
const KEYS: &[(&str, &str)] = &[
    ("--searchwa", "search_rutor"),
    ("--torrentsdir", "watch_folder"),
    ("--tgtoken", "telegram"),
    ("--fusepath", "fuse"),
    ("--webdav", "webdav"),
    ("--ssl", "https"),
    ("--force-https", "https"),
    ("--http-media", "https"),
    ("--https-only", "https"),
];

pub fn help(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter(|l| KEYS.iter().all(|(k, id)| has(id) || !l.contains(k)))
}

/// Пишет о модулях, которые просили включить, а их нет. Ошибка — без модуля сервер был бы открыт шире, чем просили:
/// отвечал бы без шифрования или тем, кого не пускал белый список.
pub fn check(conf: &Config, dir: &Path) -> Result<(), String> {
    for m in conf.modules().iter().filter(|m| !has(m.id) && asked(m)) {
        let yes = |k: &str| {
            m.settings
                .iter()
                .any(|s| s.key == k && s.value.as_deref().is_some_and(|v| !matches!(ts_conf::yes_no(v.trim()), Ok(false)) && !v.is_empty()))
        };
        if m.id == "https" && (m.source == "flag" || yes("redirect") || yes("only")) {
            return Err(format!(
                "HTTPS в {} нет, а он включён ключом, переменной TS_SSL_ENABLE или строкой redirect либо only в [https]: сервер не запускаем, чтобы не отвечать без шифрования. Уберите это или возьмите полный TorrServer Boost",
                crate::version::NAME
            ));
        }
        crate::log!("Модуль {} включён в настройках, но в {} его нет: он не действует", m.id, crate::version::NAME);
    }
    if !ts_modules::HAS_SITEFILTER && conf.modules().iter().any(|m| m.id == "sitefilter" && m.enabled) {
        if listed(conf, dir, "whitelist", "wip.txt") {
            return Err(format!(
                "Белый список адресов (whitelist в settings.json или wip.txt) в {} не действует: сервер не запускаем, чтобы не впустить лишних. Впишите эти адреса в allow раздела [server], а в [modules] — sitefilter = no",
                crate::version::NAME
            ));
        }
        if listed(conf, dir, "blacklist", "bip.txt") || listed(conf, dir, "referers", "") {
            crate::log!(
                "Запрет сайтов и адресов из /waf не действует: в {} его нет. Кого пускать, задаёт allow в разделе [server]",
                crate::version::NAME
            );
        }
    }
    Ok(())
}

/// Есть ли строки в списке запрета сайтов. Файл прежних версий полная сборка переносит в settings.json, поэтому
/// смотрим его, только пока раздела нет.
fn listed(conf: &Config, dir: &Path, list: &str, file: &str) -> bool {
    let some = |l: &str| !l.trim().is_empty() && !l.trim().starts_with('#');
    match conf.section("waf") {
        Some(w) => w[list].as_array().is_some_and(|l| l.iter().any(|s| s.as_str().is_some_and(some))),
        None if file.is_empty() => false,
        // Нечитаемый файл — тоже список: что в нём, не знаем.
        None => match std::fs::read(dir.join(file)) {
            Ok(b) => String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').lines().any(some),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        },
    }
}

/// Включён не сам собой: модули, включённые обычно, есть в настройках у каждого.
fn asked(m: &ModuleItem) -> bool {
    m.enabled && (m.source != "default" || m.settings.iter().any(|s| s.changed))
}
