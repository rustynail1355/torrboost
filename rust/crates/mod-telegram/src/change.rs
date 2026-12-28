//! Команды, которые что-то меняют. Права уже проверены: сюда попадают только люди из `WhiteIds`.

use crate::api::{Document, key};
use crate::bot::{Done, Talk, WAIT};
use crate::show;
use crate::text::{cut, escape, fill};
use serde_json::json;
use std::collections::HashSet;
use std::sync::atomic::Ordering::*;
use std::time::{Duration, Instant};
use ts_contract::Hash;

/// Раздач из одного `/import` открываем сразу.
const TOGETHER: usize = 10;
/// Столько ждём отказ на просьбу о предзагрузке; дальше она идёт сама.
const REFUSAL: Duration = Duration::from_secs(2);
const LABEL: usize = 80;
/// Сервер записывает раздачу в базу раз в секунду.
const SAVE: Duration = Duration::from_secs(4);
/// Больше Telegram ботам не отдаёт.
const FILE: usize = 20 << 20;

/// Отдельно стоящие хеши.
pub fn hashes(text: &str) -> Vec<Hash> {
    let mut out: Vec<Hash> = vec![];
    for h in text.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter_map(|w| w.parse().ok()) {
        if !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

/// Всё, что похоже на раздачу, без повторов: magnet, `torrs://`, адреса и хеши, которых в них нет. Из
/// чужого текста адреса берём только у файлов .torrent, `any` — все.
fn links(text: &str, any: bool) -> Vec<String> {
    let (mut out, mut inside): (Vec<String>, Vec<Hash>) = (vec![], vec![]);
    let mut rest = String::new();
    for word in text.split_whitespace() {
        let known = ["magnet:?", "torrs://"].iter().filter_map(|p| word.find(p)).min();
        let site = || ["http://", "https://"].iter().filter_map(|p| word.find(p)).min().filter(|_| any || word.contains(".torrent"));
        match known.or_else(site) {
            Some(i) => {
                inside.extend(hashes(&word[i..]));
                rest += &word[..i];
                if !out.iter().any(|l| l == &word[i..]) {
                    out.push(word[i..].into());
                }
            }
            None => rest += word,
        }
        rest.push(' ');
    }
    out.extend(hashes(&rest).into_iter().filter(|h| !inside.contains(h)).map(|h| h.to_string()));
    out
}

pub fn text(t: &Talk, text: &str) -> Done {
    let low = text.to_ascii_lowercase();
    if ["magnet:", "torrs://", "http://", "https://"].iter().any(|p| low.starts_with(p)) || text.parse::<Hash>().is_ok() {
        // Вставили сразу несколько.
        let all = links(text, true);
        return if all.len() > 1 { import(t, &all) } else { add(t, text.lines().next().unwrap_or_default().trim()) };
    }
    // В группе люди разговаривают между собой. Снимок без подписи — тоже не вопрос.
    if t.in_group() || text.is_empty() { Ok(()) } else { t.send(t.tr("add_magnet")) }
}

pub fn add_command(t: &Talk, link: &str) -> Done {
    match link.lines().next().unwrap_or_default().trim() {
        "" => t.send(t.tr("add_usage")),
        l => add(t, l),
    }
}

fn put(t: &Talk, link: &str) -> Result<Hash, String> {
    let v = t.bot.post("/torrents", json!({ "action": "add", "link": link, "save_to_db": true }))?;
    v["hash"].as_str().and_then(|h| h.parse().ok()).ok_or("no hash in the answer".into())
}

fn all(t: &Talk) -> HashSet<Hash> {
    t.shelf().iter().map(|(x, _)| x.hash).collect()
}

/// Раздача без описания в базу не попадёт. Если до нас её не было, закрываем: иначе она искала бы пиров
/// зря, а человеку сказано, что не вышло.
fn forget(t: &Talk, hash: Hash, before: &HashSet<Hash>) {
    if !before.contains(&hash) && !t.bot.core.stored(hash) {
        let _ = t.bot.post("/torrents", json!({ "action": "drop", "hash": hash.to_string() }));
    }
}

pub fn add(t: &Talk, link: &str) -> Done {
    let id = t.send_keys(t.tr("add_getting_meta"), vec![])?;
    let before = all(t);
    let hash = match put(t, link) {
        Ok(h) => h,
        Err(e) => return t.edit(id, &fill(t.tr("add_error"), &[&escape(&t.bot.api.plain(&e))]), vec![]),
    };
    if t.open(hash, Instant::now() + WAIT).is_none() {
        forget(t, hash, &before);
        return t.edit(id, t.tr("add_timeout"), vec![]);
    }
    added(t, id, hash)
}

fn added(t: &Talk, id: i64, hash: Hash) -> Done {
    let name = t.known(hash).map(|(x, c)| show::title(&x, &c)).filter(|n| !n.is_empty()).unwrap_or(hash.to_string());
    t.edit(id, &fill(t.tr("add_success"), &[&escape(&cut(&name, LABEL))]), vec![])?;
    if !saved(t, hash) {
        t.send(t.tr("not_saved"))?;
    }
    show::list(t, 0, false)
}

pub fn import_command(t: &Talk, text: &str) -> Done {
    match &links(text, false)[..] {
        _ if text.is_empty() => t.send(t.tr("import_usage")),
        [] => t.send(t.tr("import_no_links")),
        all => import(t, all),
    }
}

/// Записалась ли раздача. Описание появилось только что, поэтому немного ждём. Не вышло, если диск
/// отказал или сервер только для чтения.
fn saved(t: &Talk, hash: Hash) -> bool {
    let until = Instant::now() + SAVE;
    while !t.bot.core.stored(hash) {
        if t.bot.read_only || Instant::now() > until || !t.bot.api.sleep(Duration::from_millis(100)) {
            return false;
        }
    }
    true
}

/// Ссылки добавляются сразу по `TOGETHER`: одна мёртвая не держит остальные.
fn import(t: &Talk, links: &[String]) -> Done {
    let id = t.send_keys(t.tr("add_getting_meta"), vec![])?;
    let before = all(t);
    let (mut good, mut lost) = (0, false);
    for some in links.chunks(TOGETHER) {
        let asked: Vec<_> = some.iter().map(|l| (l, put(t, l))).collect();
        let until = Instant::now() + WAIT;
        for (link, r) in asked {
            let r = r.and_then(|h| match t.open(h, until) {
                Some(_) => {
                    lost |= !saved(t, h);
                    Ok(())
                }
                None => {
                    forget(t, h, &before);
                    Err("timeout".into())
                }
            });
            match r {
                Ok(()) => good += 1,
                Err(e) => {
                    let why = fill(t.tr("add_error"), &[&escape(&t.bot.api.plain(&e))]);
                    t.send(&format!("{why}\n<code>{}</code>", escape(&cut(link, LABEL))))?;
                }
            }
            if t.bot.api.stopped() {
                return Ok(());
            }
        }
    }
    t.edit(id, &fill(t.tr("import_done"), &[&good.to_string(), &links.len().to_string()]), vec![])?;
    if lost { t.send(t.tr("not_saved")) } else { Ok(()) }
}

/// Файл .torrent. Остальные файлы молча пропускаем, как TorrServer.
pub fn file(t: &Talk, d: &Document) -> Done {
    if !d.file_name.to_lowercase().ends_with(".torrent") && !d.mime_type.to_lowercase().contains("bittorrent") {
        return Ok(());
    }
    if t.locked() {
        return Ok(());
    }
    let id = t.send_keys(t.tr("connecting"), vec![])?;
    let stored = t.bot.api.file(&d.file_id, FILE).map_err(|e| e.text).and_then(|b| t.bot.store(b));
    match stored {
        Ok(hash) => added(t, id, hash),
        Err(e) => t.edit(id, &fill(t.tr("add_error"), &[&escape(&t.bot.api.plain(&e))]), vec![]),
    }
}

fn close(t: &Talk, action: &str, hash: Hash) -> Result<(), String> {
    t.bot.post("/torrents", json!({ "action": action, "hash": hash.to_string() })).map(drop)
}

pub fn remove(t: &Talk, args: &[&str]) -> Done {
    let Some(hash) = t.resolve(args.first().copied().unwrap_or_default()) else { return t.send(t.tr("remove_usage")) };
    if t.locked() {
        return Ok(());
    }
    let Some((x, c)) = t.known(hash) else { return t.lost(hash) };
    if t.late && args.first().is_some_and(|a| a.parse::<usize>().is_ok()) {
        let ask = fill(t.tr("remove_late"), &[&escape(&cut(&show::title(&x, &c), LABEL)), &hash.to_string()]);
        return t.send_keys(&ask, vec![vec![key(t.tr("btn_delete"), "delete", &hash.to_string())]]).map(drop);
    }
    match close(t, "rem", hash) {
        Ok(()) => t.send(&fill(t.tr("remove_done"), &[&hash.to_string()])),
        Err(e) => t.fail(&e),
    }
}

pub fn delete_button(t: &Talk, hash: Hash) -> Done {
    if t.bot.read_only {
        t.pop(t.tr("settings_readonly"));
        return Ok(());
    }
    close_button(t, "rem", hash, "deleted")
}

pub fn drop_button(t: &Talk, hash: Hash) -> Done {
    close_button(t, "drop", hash, "drop_done")
}

fn close_button(t: &Talk, action: &str, hash: Hash, done: &'static str) -> Done {
    match close(t, action, hash) {
        Ok(()) => {
            t.pop(t.tr(done));
            t.delete_pressed();
            Ok(())
        }
        Err(e) => t.fail(&e),
    }
}

pub fn drop_command(t: &Talk, args: &[&str]) -> Done {
    let Some(hash) = t.resolve(args.first().copied().unwrap_or_default()) else { return t.send(t.tr("drop_usage")) };
    if t.known(hash).is_none() {
        return t.lost(hash);
    }
    match close(t, "drop", hash) {
        Ok(()) => t.send(&fill(t.tr("drop_done_hash"), &[&hash.to_string()])),
        Err(e) => t.fail(&e),
    }
}

fn yes_no(t: &Talk, text: &str, kind: &str) -> Done {
    t.send_keys(text, vec![vec![key(t.tr("btn_yes"), kind, &format!("1|{}", t.bot.question())), key(t.tr("btn_no"), kind, "0")]]).map(drop)
}

/// «Нет»: вопрос убираем.
fn refused(t: &Talk) -> Done {
    t.pop(t.tr("canceled"));
    t.delete_pressed();
    Ok(())
}

/// «Да» на вопрос, на который уже ответили или который задали до перезапуска.
fn too_late(t: &Talk) -> Done {
    t.pop(t.tr("old_question"));
    t.delete_pressed();
    Ok(())
}

pub fn clear(t: &Talk) -> Done {
    if t.locked() {
        return Ok(());
    }
    match t.shelf().len() {
        0 => t.send(t.tr("no_torrents")),
        n => yes_no(t, &fill(t.tr("clear_confirm"), &[&n.to_string()]), "fclear"),
    }
}

pub fn clear_button(t: &Talk, yes: bool, question: &str) -> Done {
    if !yes || t.locked() {
        return refused(t);
    }
    if !t.bot.asked_now(question) {
        return too_late(t);
    }
    let was = t.shelf().len();
    t.delete_pressed();
    match t.bot.post("/torrents", json!({ "action": "wipe" })) {
        Ok(_) => {
            t.pop(t.tr("deleted"));
            t.send(&fill(t.tr("clear_done"), &[&was.to_string()]))
        }
        Err(e) => t.fail(&e),
    }
}

/// Новое название; постер и категория остаются. В ответ на сообщение раздачи — без её номера.
pub fn set(t: &Talk, args: &[&str]) -> Done {
    let named = |a: &&str| a.parse().ok();
    let (hash, words) = match (args.first().and_then(named), t.replied()) {
        (Some(h), _) if args.len() > 1 => (h, &args[1..]),
        // Здесь номер — уже часть названия: «12 обезьян».
        (_, Some(h)) if !args.is_empty() => (h, args),
        _ if args.len() > 1 => match t.resolve(args[0]) {
            Some(h) => (h, &args[1..]),
            None => return t.send(t.tr("invalid_hash")),
        },
        _ => return t.send(t.tr("set_usage")),
    };
    if t.locked() {
        return Ok(());
    }
    let Some((_, card)) = t.known(hash) else { return t.lost(hash) };
    let title = words.join(" ");
    let body = json!({ "action": "set", "hash": hash.to_string(), "title": title, "poster": card.poster, "category": card.category });
    match t.bot.post("/torrents", body) {
        Ok(_) => t.send(&fill(t.tr("set_done"), &[&escape(&cut(&title, 1000))])),
        Err(e) => t.fail(&e),
    }
}

pub fn viewed(t: &Talk, args: &[&str]) -> Done {
    if !t.bot.on.is_on("viewed") {
        return t.send(t.tr("viewed_off"));
    }
    let action = args.first().map(|a| a.to_ascii_lowercase()).unwrap_or_default();
    if action != "set" && action != "rem" {
        return match t.resolve(args.first().copied().unwrap_or_default()) {
            Some(h) => show::viewed(t, h),
            None => t.send(t.tr("viewed_usage")),
        };
    }
    let Some(arg) = args.get(1) else { return t.send(&fill(t.tr("viewed_usage_action"), &[&action])) };
    let Some(hash) = t.resolve(arg) else { return t.send(t.tr("invalid_hash")) };
    // Больше миллиона файлов в раздаче не бывает, а отметки лежат в памяти и на диске.
    let file = args.get(2).map(|n| n.parse::<u32>().ok().filter(|n| (1..1_000_000).contains(n)));
    let (file, done) = match (file, action.as_str()) {
        (None, "set") => return t.send(t.tr("viewed_usage_set")),
        (Some(None), _) => return t.send(t.tr("viewed_file_index")),
        (None, _) => (-1, fill(t.tr("viewed_cleared"), &[&hash.to_string()])),
        (Some(Some(n)), a) => {
            (i64::from(n), fill(t.tr(if a == "set" { "viewed_marked" } else { "viewed_unmarked" }), &[&hash.to_string(), &n.to_string()]))
        }
    };
    if t.locked() {
        return Ok(());
    }
    if action == "set" && t.known(hash).is_none() {
        return t.lost(hash);
    }
    match t.bot.post("/viewed", json!({ "action": action, "hash": hash.to_string(), "file_index": file })) {
        Ok(_) => t.send(&done),
        Err(e) => t.fail(&e),
    }
}

pub fn preload_command(t: &Talk, args: &[&str]) -> Done {
    // `/preload 2` в ответ на сообщение раздачи — её второй файл.
    let (hash, file) = match args {
        [n] if t.replied().is_some() => (t.replied(), n),
        [a, n, ..] => (t.resolve(a), n),
        _ => return t.send(t.tr("preload_usage")),
    };
    match (hash, file.parse().ok().filter(|n| *n > 0)) {
        (None, _) => t.send(t.tr("invalid_hash")),
        (_, None) => t.send(t.tr("preload_invalid")),
        (Some(h), n) => preload(t, h, n),
    }
}

/// Номер файла сервер не проверяет: на неверный грел бы первый.
pub fn preload(t: &Talk, hash: Hash, file: Option<usize>) -> Done {
    let Some((x, _)) = t.with_files(hash)? else { return Ok(()) };
    let Some(n) = file.filter(|n| (1..=x.files.len()).contains(n)) else { return t.send(t.tr("preload_invalid")) };
    match t.open(hash, Instant::now() + WAIT) {
        None => return t.send(t.tr("no_files")),
        // Вторую предзагрузку сервер пропустил бы молча.
        Some(x) if x.stats.preload_size > 0 => return t.send(t.tr("preload_busy")),
        _ => {}
    }
    if preload_is_off(t) {
        return t.send(t.tr("preload_off"));
    }
    let until = Instant::now() + REFUSAL;
    let mut left = false;
    let r = t.bot.ask("GET", &format!("/stream?link={hash}&index={n}&preload"), b"", &mut || {
        left = Instant::now() > until;
        left || t.bot.api.stopped()
    });
    match r {
        Err(e) if !left => t.fail(&e),
        _ => {
            t.pop(&fill(t.tr("preload_btn"), &[&n.to_string()]));
            t.send(&fill(t.tr("preload_started"), &[&n.to_string()]))
        }
    }
}

/// На выключенную предзагрузку сервер отвечает так же, как на начатую.
fn preload_is_off(t: &Talk) -> bool {
    t.bot.post("/settings", json!({ "action": "get" })).is_ok_and(|v| v["PreloadCache"].as_f64() == Some(0.))
}

pub fn shutdown(t: &Talk) -> Done {
    yes_no(t, t.tr("shutdown_confirm"), "fshutdown")
}

pub fn shutdown_button(t: &Talk, yes: bool, question: &str) -> Done {
    if !yes {
        return refused(t);
    }
    if !t.bot.asked_now(question) {
        return too_late(t);
    }
    t.pop(t.tr("server_stopped"));
    t.delete_pressed();
    let told = t.send(t.tr("server_stopped"));
    // Telegram считает кнопку принятой, только когда у него спросят следующее. Не дождались — не беда:
    // после запуска он пришлёт её снова, но вопрос уже закрыт.
    for _ in 0..100 {
        if t.bot.asked.load(Acquire) > t.update {
            break;
        }
        if !t.bot.api.sleep(Duration::from_millis(100)) {
            return Ok(());
        }
    }
    t.bot.api.sleep(Duration::from_secs(1));
    match t.bot.ask("GET", "/shutdown/telegram", b"", &mut || t.bot.api.stopped()) {
        Err(e) if !t.bot.api.stopped() => t.fail(&e),
        _ => told,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_links() {
        let (a, b) = ("a".repeat(40), "B".repeat(40));
        let magnet = format!("magnet:?xt=urn:btih:{a}&dn=x");
        let all = links(&format!("вот: {magnet}\n{magnet} {b}, ({b}) {a} torrs://zz x{b} http://a/b"), false);
        assert_eq!(all, [magnet, "torrs://zz".into(), b.to_lowercase()]);
        assert!(links("просто текст http://a/b", false).is_empty());
        assert_eq!(links("http://a/b http://a/c", true).len(), 2);
        assert_eq!(links("вот http://a/b.torrent?x=1", false), ["http://a/b.torrent?x=1"]);
        assert_eq!(hashes(&format!("{a}_ {a}Я {a}")).len(), 1);
    }
}
