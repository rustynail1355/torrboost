//! Команды, которые только показывают.

use crate::api::{Error, Keys, key, link as url_key};
use crate::bot::{Done, Talk};
use crate::text::{cut, escape, fill, length, size};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;
use std::ops::Range;
use ts_contract::{Hash, Phase, Torrent};
use ts_module::Card;

const LIST: usize = 5;
/// Telegram ограничивает размер всех кнопок сообщения вместе.
const FILES: usize = 5;
const ROWS: usize = 10;
/// Сообщение не длиннее 4096 знаков, а названия пишут чужие люди.
const TITLE: usize = 200;
const BUTTON: usize = 64;
const LONG: usize = 3800;

pub fn title(t: &Torrent, c: &Card) -> String {
    cut(if c.title.is_empty() { &t.name } else { &c.title }, TITLE)
}

pub fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Страница, которая есть на самом деле, сколько их всего и что на ней.
pub fn part(len: usize, per: usize, page: usize) -> (usize, usize, Range<usize>) {
    let all = len.div_ceil(per).max(1);
    let page = page.min(all - 1);
    (page, all, page * per..len.min((page + 1) * per))
}

/// Стрелки и «обновить»; `more` дописывается к номеру страницы.
pub fn arrows(page: usize, all: usize, go: &str, again: &str, more: &str) -> Vec<Value> {
    let to = |p: usize| format!("{p}{more}");
    let mut row = vec![];
    if all > 1 {
        if page > 0 {
            row.push(key("◀️", go, &to(page - 1)));
        }
        row.push(key(format!("{}/{all}", page + 1), "fnop", ""));
        if page + 1 < all {
            row.push(key("▶️", go, &to(page + 1)));
        }
    }
    row.push(key("🔄", again, &to(page)));
    row
}

pub fn help(t: &Talk) -> Done {
    let mut s = format!("🤖 <b>{}</b>\n\n", t.tr("help"));
    let mut part = |icon: &str, name, note: &'static str, lines: &[&'static str]| {
        let _ = write!(s, "{icon} <b>{}</b>", t.tr(name));
        if !note.is_empty() {
            let _ = write!(s, " {}", t.tr(note));
        }
        lines.iter().for_each(|l| {
            let _ = write!(s, "\n  • {}{}", if *l == "help_help" { "/help — " } else { "" }, t.tr(l));
        });
        s += "\n\n";
    };
    part("📋", "help_main", "", &["help_help", "help_list", "help_clear", "help_add", "help_hash", "help_stats", "help_stat"]);
    part("🎛", "help_manage", "help_manage_desc", &["help_remove", "help_links"]);
    part("🔍", "help_search", "help_search_desc", &["help_search_cmd"]);
    part("📦", "help_export_import", "", &["help_export", "help_import"]);
    part("📁", "help_categories_section", "", &["help_categories"]);
    part("🖥", "help_server", "", &["help_server_cmd", "help_echo", "help_db"]);
    part("⚙️", "help_other", "", &["help_other_cmd", "help_lang", "help_admin"]);
    let _ = write!(s, "👤 {}: <code>{}</code>", t.tr("help_id"), t.user.id);
    let names = [&t.user.username, &t.user.first_name, &t.user.last_name];
    let names: Vec<_> = names.iter().filter(|n| !n.is_empty()).map(|n| escape(n)).collect();
    if !names.is_empty() {
        let _ = write!(s, " • {}", names.join(", "));
    }
    t.send(&s)
}

pub fn list(t: &Talk, page: usize, compact: bool) -> Done {
    let all = t.shelf();
    if all.is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    let (page, pages, here) = part(all.len(), LIST, page);
    for (x, c) in &all[here] {
        let hash = x.hash.to_string();
        let k = |name, kind| key(t.tr(name), kind, &hash);
        let (files, status, delete) = (k("btn_files", "files"), k("btn_status", "fstatus"), k("btn_delete", "delete"));
        let keys = match compact {
            true => vec![vec![files, status, delete]],
            false => vec![vec![files, delete, status, k("btn_m3u", "fm3u")], vec![k("btn_link", "flink"), k("btn_drop", "fdrop")]],
        };
        let mut s = format!("<b>{}</b>", escape(&title(x, c)));
        if x.size > 0 {
            let _ = write!(s, " <i>{}</i>", size(x.size));
        }
        t.send_keys(&format!("{s}\n<code>{hash}</code>"), keys)?;
    }
    let more = if compact { "|1" } else { "|0" };
    let text = format!("{} {}/{pages}", t.tr("page"), page + 1);
    t.send_keys(&text, vec![arrows(page, pages, "flist", "frefresh", more)]).map(drop)
}

/// Списки, которые листают одним сообщением.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Hash,
    Export,
    Db,
}

pub fn page(t: &Talk, kind: Kind, page: usize) -> Done {
    let mut all = t.shelf();
    if kind == Kind::Db {
        all.retain(|(x, _)| t.bot.core.stored(x.hash));
    }
    if all.is_empty() {
        return t.send(t.tr(if kind == Kind::Db { "db_empty" } else { "no_torrents" }));
    }
    let (page, pages, here) = part(all.len(), ROWS, page);
    let (icon, name, go, again) = match kind {
        Kind::Hash => ("🔑", "hash_title", "fhash", "fhashrefresh"),
        Kind::Export => ("📁", "export_title", "fexport", "fexportrefresh"),
        Kind::Db => ("📁", "db_title", "fdb", "fdbrefresh"),
    };
    let mut s = format!("{icon} <b>{}</b> ({})", t.tr(name), all.len());
    let from = here.start;
    for (i, (x, c)) in all[here].iter().enumerate() {
        let (n, name) = (from + i + 1, escape(&title(x, c)));
        let _ = match kind {
            Kind::Hash => write!(s, "\n\n{n}. <code>{}</code>\n   {name}", x.hash),
            Kind::Export => write!(s, "\n\n{n}. {name}\n<code>{}</code>", x.hash),
            Kind::Db if x.size > 0 => write!(s, "\n\n{n}. <b>{name}</b> <i>{}</i>\n<code>{}</code>", size(x.size), x.hash),
            Kind::Db => write!(s, "\n\n{n}. <b>{name}</b>\n<code>{}</code>", x.hash),
        };
    }
    t.send_keys(&s, vec![arrows(page, pages, go, again, "")]).map(drop)
}

pub fn hash(t: &Talk, args: &[&str]) -> Done {
    let Some(n) = args.first() else { return page(t, Kind::Hash, 0) };
    let all = t.shelf();
    if all.is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    match n.parse::<usize>().ok().and_then(|n| all.get(n.checked_sub(1)?)) {
        Some((x, _)) => t.send(&format!("🔑 <code>{}</code>", x.hash)),
        None => t.send(t.tr("invalid_index")),
    }
}

pub fn export(t: &Talk) -> Done {
    let magnet = |(x, c): &(Torrent, Card)| {
        let name = if c.title.is_empty() { &x.name } else { &c.title };
        let dn = if name.is_empty() { String::new() } else { format!("&dn={}", ts_client::escape(name)) };
        format!("magnet:?xt=urn:btih:{}{dn}", x.hash)
    };
    let all: Vec<_> = t.shelf().iter().map(magnet).collect();
    if !all.is_empty() {
        t.document("torrents.txt", all.join("\n").as_bytes(), &format!("📁 {}", t.tr("export_file_caption")))?;
    }
    page(t, Kind::Export, 0)
}

/// Файлы раздачи с кнопками. `edit` — на месте прежнего сообщения.
pub fn files(t: &Talk, hash: Hash, page: usize, edit: bool) -> Done {
    let Some((x, c)) = t.with_files(hash)? else { return Ok(()) };
    let (text, keys) = files_view(t, &x, &c, page);
    match t.pressed_message().filter(|_| edit) {
        Some(id) => t.edit(id, &text, keys),
        None => t.send_keys(&text, keys).map(drop),
    }
}

/// Номера просмотренных файлов. Отметки выключены — их просто нет.
pub fn marks(t: &Talk, hash: Hash) -> Result<Vec<i64>, String> {
    if !t.bot.on.is_on("viewed") {
        return Ok(vec![]);
    }
    let v = t.bot.post("/viewed", json!({ "action": "list", "hash": hash.to_string() }))?;
    Ok(v.as_array().into_iter().flatten().filter_map(|m| m["file_index"].as_i64()).collect())
}

fn files_view(t: &Talk, x: &Torrent, c: &Card, page: usize) -> (String, Keys) {
    let (hash, n) = (x.hash.to_string(), x.files.len());
    let (page, pages, here) = part(n, FILES, page);
    let seen: HashSet<i64> = marks(t, x.hash).unwrap_or_default().into_iter().collect();
    let mut s = format!("📁 <b>{}</b> <i>{}</i>\n\n<code>{hash}</code>", escape(&title(x, c)), size(x.size));
    if pages > 1 {
        let _ = write!(s, "\n\n{} {}/{pages}", t.tr("page"), page + 1);
    }
    if n > 1 {
        let _ = write!(s, "\n\n{}", fill(t.tr("files_range_hint"), &[&n.to_string()]));
    }
    let host = t.bot.host();
    let mut keys: Keys = here
        .map(|i| {
            let (f, id) = (&x.files[i], i + 1);
            let data = format!("{hash}|{id}");
            let mark = if seen.contains(&(id as i64)) { "✓ " } else { "" };
            let name = format!("{mark}#{id}: {} — {}", size(f.len), base(&f.path));
            let url = format!("{host}/stream/{}?link={hash}&index={id}&play", ts_client::escape(base(&f.path)));
            vec![key(cut(&name, BUTTON), "upload", &data), url_key(t.tr("files_link"), &url), key("⏳", "fpreload", &data)]
        })
        .collect();
    keys.push(arrows(page, pages, "fitems", "fifresh", &format!("|{hash}")));
    if n > 1 {
        keys.push(vec![key(t.tr("files_download_all"), "fall", &format!("all|{hash}"))]);
    }
    (s, keys)
}

fn play(t: &Talk, hash: Hash, file: usize) -> Done {
    t.send(&fill(t.tr("link_play"), &[&escape(&format!("{}/play/{hash}/{file}", t.bot.host()))]))
}

/// Кнопка «Ссылка»: если файлов несколько, сначала спросит, какой.
pub fn link_button(t: &Talk, hash: Hash, file: Option<usize>) -> Done {
    if let Some(n) = file {
        return play(t, hash, n);
    }
    let Some((x, _)) = t.with_files(hash)? else { return Ok(()) };
    if x.files.len() == 1 {
        return play(t, hash, 1);
    }
    let one = |i: usize| key(cut(&format!("#{}: {}", i + 1, base(&x.files[i].path)), BUTTON), "flink", &format!("{hash}|{}", i + 1));
    let keys = (0..x.files.len().min(FILES)).map(|i| vec![one(i)]).collect();
    t.send_keys(&format!("🔗 {}:", t.tr("btn_link")), keys).map(drop)
}

pub fn link(t: &Talk, args: &[&str]) -> Done {
    let Some(hash) = t.resolve(args.first().copied().unwrap_or_default()) else { return t.send(t.tr("link_usage")) };
    let Some((x, _)) = t.known(hash) else { return t.lost(hash) };
    let file = args.get(1).map_or(Some(1), |n| n.parse().ok()).filter(|n| *n > 0 && (x.files.is_empty() || *n <= x.files.len()));
    match file {
        Some(n) => play(t, hash, n),
        None => t.send(t.tr("ffp_file_index")),
    }
}

/// `last` — с последнего просмотренного файла.
pub fn playlist(t: &Talk, hash: Hash, last: bool) -> Done {
    if t.known(hash).is_none() {
        return t.lost(hash);
    }
    let url = format!("{}/playlist?hash={hash}{}", t.bot.host(), if last { "&fromlast=1" } else { "" });
    t.send(&fill(t.tr("m3u_playlist"), &[&escape(&url)]))
}

pub fn m3u(t: &Talk, args: &[&str]) -> Done {
    match t.resolve(args.first().copied().unwrap_or_default()) {
        Some(h) => playlist(t, h, args.get(1).is_some_and(|a| a.eq_ignore_ascii_case("fromlast"))),
        None => t.send(t.tr("m3u_usage")),
    }
}

pub fn m3u_all(t: &Talk) -> Done {
    t.send(&fill(t.tr("m3u_all"), &[&escape(&format!("{}/playlistall/all.m3u", t.bot.host()))]))
}

pub fn categories(t: &Talk) -> Done {
    let mut all: BTreeMap<String, usize> = BTreeMap::new();
    for (_, c) in t.shelf() {
        let name = if c.category.is_empty() { t.tr("categories_uncategorized").into() } else { cut(&c.category, 60) };
        *all.entry(name).or_default() += 1;
    }
    if all.is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    let mut s = format!("📁 <b>{}</b>\n", t.tr("categories_title"));
    for (name, n) in all {
        if length(&s) > LONG {
            s += "\n…";
            break;
        }
        let _ = write!(s, "\n• {}: {n}", escape(&name));
    }
    t.send(&s)
}

/// Сколько плееров сейчас читает: столько мест чтения в кэше открытых раздач.
fn streams(t: &Talk, all: &[(Torrent, Card)]) -> usize {
    let open = all.iter().filter(|(x, _)| x.phase == Phase::Working);
    let readers = |x: &Torrent| {
        t.bot.post("/cache", json!({ "action": "get", "hash": x.hash.to_string() })).ok()?["Readers"].as_array().map(Vec::len)
    };
    open.filter_map(|(x, _)| readers(x)).sum()
}

pub fn stats(t: &Talk) -> Done {
    let all = t.shelf();
    if all.is_empty() {
        return t.send(t.tr("no_torrents"));
    }
    let sum = |f: fn(&Torrent) -> u64| all.iter().map(|(x, _)| f(x)).sum::<u64>();
    let (total, loaded) = (sum(|x| x.size), sum(|x| x.stats.loaded));
    let share = if total > 0 { loaded as f64 / total as f64 * 100. } else { 0. };
    let mut s = format!("📊 <b>{}</b>\n\n{}: {}\n", t.tr("stats_title"), t.tr("stats_torrents"), all.len());
    let _ = writeln!(s, "{}: {}", t.tr("stats_total_size"), size(total));
    let _ = writeln!(s, "{}: {} ({share:.1}%)", t.tr("stats_loaded"), size(loaded));
    let (peers, seeds) = (sum(|x| x.stats.peers_active.into()), sum(|x| x.stats.seeders.into()));
    let _ = writeln!(s, "{}: {peers} {}, {seeds} {}", t.tr("stats_peers"), t.tr("stats_active"), t.tr("stats_seeds"));
    let _ = write!(s, "{}: {}", t.tr("stats_streams"), streams(t, &all));
    t.send(&s)
}

/// У TorrServer здесь отладочный вывод его библиотеки; у нас — то же самое словами, по открытым раздачам.
pub fn stat(t: &Talk) -> Done {
    let mut s = String::new();
    for (x, c) in t.shelf().iter().filter(|(x, _)| x.phase != Phase::Closed) {
        let (n, title) = (&x.stats, title(x, c));
        let _ = writeln!(s, "{title}\n{}", x.hash);
        let _ = writeln!(s, "{}: {}, {}: {}", t.tr("status_size"), size(x.size), t.tr("status_cache"), size(n.loaded));
        let speed = |v: f64| size(v.max(0.) as u64);
        let _ = writeln!(s, "↓ {}/s ({}), ↑ {}/s ({})", speed(n.down_speed), size(n.read), speed(n.up_speed), size(n.written));
        let _ = write!(s, "{}: {} {}, {} {}", t.tr("status_peers"), n.peers_active, t.tr("stats_active"), n.seeders, t.tr("stats_seeds"));
        let _ = writeln!(s, ", uTP {}, + {} / {}", n.peers_utp, n.peers_dialing + n.peers_pending, n.peers_known);
        let _ =
            writeln!(s, "pieces: {} ok, {} bad; blocks: {} ok, {} wasted\n", n.pieces_good, n.pieces_bad, n.blocks_useful, n.blocks_wasted);
    }
    if s.is_empty() {
        return t.send(t.tr("status_no_active"));
    }
    t.send(&format!("📋 <b>{}</b>\n\n<pre>{}</pre>", t.tr("help_stat"), escape(cut(&s, LONG).trim_end())))
}

pub fn server(t: &Talk) -> Done {
    let all = t.shelf();
    let mut s = format!("🖥 <b>{}</b>\n\n", t.tr("server_title"));
    let _ = writeln!(s, "{}: <code>{}</code>", t.tr("server_url"), escape(&t.bot.host()));
    let _ = writeln!(s, "{}: {}", t.tr("server_port"), t.bot.home.port());
    let _ = writeln!(s, "{}: {}", t.tr("stats_torrents"), all.len());
    let _ = write!(s, "{}: {}", t.tr("server_streams"), streams(t, &all));
    t.send(&s)
}

pub fn echo(t: &Talk) -> Done {
    t.send(&format!("🔄 TorrServer {}", escape(t.bot.home.version())))
}

pub fn speedtest(t: &Talk, args: &[&str]) -> Done {
    let n = args.first().and_then(|a| a.parse().ok()).filter(|n| (1..=100).contains(n)).unwrap_or(10);
    t.send(&fill(t.tr("speedtest_msg"), &[&n.to_string(), &escape(&format!("{}/download/{n}", t.bot.host()))]))
}

pub fn cache(t: &Talk, args: &[&str]) -> Done {
    let Some(hash) = t.resolve(args.first().copied().unwrap_or_default()) else { return t.send(t.tr("cache_usage")) };
    let Some((x, c)) = t.known(hash) else { return t.lost(hash) };
    let v = match t.bot.post("/cache", json!({ "action": "get", "hash": hash.to_string() })) {
        Ok(v) if v["Hash"].is_string() => v,
        // Раздача закрыта или ещё не знает своих файлов: кэша у неё нет.
        _ => return t.send(&fill(t.tr("cache_unavailable"), &[&hash.to_string()])),
    };
    let n = |k: &str| v[k].as_u64().unwrap_or_default();
    let mut s = format!("💾 <b>{}</b>\n\n", escape(&title(&x, &c)));
    let _ = writeln!(s, "{}: {}", t.tr("cache_capacity"), size(n("Capacity")));
    let _ = writeln!(s, "{}: {}", t.tr("cache_filled"), size(n("Filled")));
    let _ = writeln!(s, "{}: {}", t.tr("cache_pieces"), n("PiecesCount"));
    let _ = writeln!(s, "{}: {}", t.tr("cache_readers"), v["Readers"].as_array().map_or(0, Vec::len));
    t.send(&format!("{s}<code>{hash}</code>"))
}

/// Отметки одной раздачи.
pub fn viewed(t: &Talk, hash: Hash) -> Result<(), Error> {
    let all = match marks(t, hash) {
        Ok(all) => all,
        Err(e) => return t.fail(&e),
    };
    if all.is_empty() {
        return t.send(t.tr("viewed_empty"));
    }
    let numbers: Vec<_> = all.iter().map(|n| format!("  #{n}")).collect();
    t.send(&format!("<b>{}</b>\n\n<code>{hash}</code>\n\n{}", t.tr("viewed_list"), cut(&numbers.join("\n"), LONG)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages() {
        assert_eq!(part(0, 5, 0), (0, 1, 0..0));
        assert_eq!(part(5, 5, 9), (0, 1, 0..5));
        assert_eq!(part(11, 5, 1), (1, 3, 5..10));
        assert_eq!(part(11, 5, usize::MAX), (2, 3, 10..11));
        let data = |r: Vec<Value>| r.iter().map(|k| k["callback_data"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(data(arrows(0, 1, "a", "b", "")), ["\x0cb|0"]);
        assert_eq!(data(arrows(1, 3, "a", "b", "|1")), ["\x0ca|0|1", "\x0cfnop", "\x0ca|2|1", "\x0cb|1|1"]);
    }
}
