//! Поиск раздач командой и из строки ввода (`@бот запрос` в любом чате).

use crate::api::{Query, key};
use crate::bot::{Bot, Done, Talk, mark};
use crate::change;
use crate::show;
use crate::text::{Lang, cut, escape, fill, length, tr};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts_contract::Hash;

const PAGE: usize = 10;
/// Сколько работают кнопки под найденным.
const KEEP: Duration = Duration::from_secs(600);
/// Поисков в памяти, со всех людей вместе.
const SEARCHES: usize = 16;
/// Раздач из одного источника: дальше этого кнопкой «ещё» не листают, а память они занимают.
const FOUND: usize = 500;
const TITLE: usize = 500;
/// Ссылка длиннее — уже не ссылка на раздачу.
const LINK: usize = 16 << 10;
/// Столько байт занимают все поиски вместе; тесно — уходят прежние.
const VOLUME: usize = 16 << 20;
const INLINE: usize = 20;
const INLINE_TITLE: usize = 60;
/// Telegram ждёт ответа на строку ввода недолго, а Jackett бывает занят минуты.
const INLINE_TIME: Duration = Duration::from_secs(8);
/// Человек ещё печатает: Jackett не спрашиваем о каждой букве.
const TYPING: Duration = Duration::from_millis(700);
/// Длиннее Telegram сообщений не принимает.
const MESSAGE: usize = 4096;

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Found {
    title: String,
    size: String,
    /// Бывает адресом Jackett вместе с его ключом: в чат не показывать.
    link: String,
    magnet: String,
    hash: String,
    seed: i64,
    peer: i64,
}

impl Found {
    fn source(&self) -> &str {
        if self.magnet.is_empty() { &self.link } else { &self.magnet }
    }

    fn about(&self) -> String {
        let size = if self.size.is_empty() { "?" } else { &self.size };
        format!("{} S:{} P:{}", cut(size, 50), self.seed, self.peer)
    }

    /// Сколько занимает в памяти.
    fn weight(&self) -> usize {
        size_of::<Found>() + [&self.title, &self.size, &self.link, &self.magnet, &self.hash].iter().map(|s| s.capacity()).sum::<usize>()
    }

    /// Что можно отправить в чужой чат.
    fn public(&self) -> Option<String> {
        if self.magnet.starts_with("magnet:") && length(&self.magnet) <= MESSAGE {
            return Some(self.magnet.clone());
        }
        let hash = self.hash.parse::<Hash>().ok().or_else(|| change::hashes(&self.magnet).first().copied())?;
        Some(format!("magnet:?xt=urn:btih:{hash}"))
    }
}

struct Shown {
    id: String,
    until: Instant,
    weight: usize,
    found: Arc<[Found]>,
}

/// Найденное, пока под ним работают кнопки. Кнопка знает метку своего поиска, поэтому после нового
/// поиска старая добавит то, под чем стоит.
#[derive(Default)]
pub struct Shelf(Mutex<VecDeque<Shown>>);

impl Shelf {
    fn put(&self, mut found: Vec<Found>) -> String {
        let mut left = VOLUME;
        // Один поиск тоже не больше предела: что не поместилось, отбрасываем с конца.
        let fits = found.iter().take_while(|f| left.checked_sub(f.weight()).inspect(|n| left = *n).is_some()).count();
        found.truncate(fits);
        let (id, weight) = (mark(), found.iter().map(Found::weight).sum::<usize>());
        self.sweep();
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while all.len() >= SEARCHES || !all.is_empty() && all.iter().map(|s| s.weight).sum::<usize>() + weight > VOLUME {
            all.pop_front();
        }
        all.push_back(Shown { id: id.clone(), until: Instant::now() + KEEP, weight, found: found.into() });
        id
    }

    /// Освобождает память, занятую просроченным.
    pub fn sweep(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).retain(|s| s.until > Instant::now());
    }

    fn get(&self, id: &str) -> Option<Arc<[Found]>> {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.iter().find(|s| s.id == id && s.until > Instant::now()).map(|s| s.found.clone())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Site {
    Rutor,
    Torznab,
}

/// Где включён поиск. Остальное в настройках — в том числе ключи — не нужно и дальше не идёт.
fn sites(bot: &Bot) -> Result<Vec<Site>, String> {
    let sets = bot.post("/settings", json!({ "action": "get" }))?;
    let all = [("EnableRutorSearch", Site::Rutor), ("EnableTorznabSearch", Site::Torznab)];
    Ok(all.into_iter().filter(|(k, _)| sets[k] == true).map(|(_, s)| s).collect())
}

/// Сервер раскодирует запрос дважды, как TorrServer.
fn target(site: Site, query: &str, index: Option<u32>) -> String {
    let query = ts_client::escape(&ts_client::escape(query));
    match (site, index) {
        (Site::Rutor, _) => format!("/search/?query={query}&limit={FOUND}"),
        (_, None) => format!("/torznab/search/?query={query}"),
        (_, Some(i)) => format!("/torznab/search/?query={query}&index={i}"),
    }
}

fn find(bot: &Bot, site: Site, query: &str, index: Option<u32>, stop: &mut dyn FnMut() -> bool) -> Result<Vec<Found>, String> {
    first(bot.ask("GET", &target(site, query, index), &[], stop)?)
}

/// Режем каждый источник отдельно: Torznab идёт вторым, и общий предел выбросил бы его целиком.
fn first(answer: Value) -> Result<Vec<Found>, String> {
    let mut all: Vec<Found> = serde_json::from_value(answer).map_err(|_| "wrong answer")?;
    all.truncate(FOUND);
    for f in &mut all {
        f.title = cut(&f.title, TITLE).to_string();
        f.size = cut(&f.size, 50).to_string();
        [&mut f.link, &mut f.magnet, &mut f.hash].into_iter().filter(|s| s.len() > LINK).for_each(|s| *s = String::new());
    }
    Ok(all)
}

/// `/search`, `/rutor` и `/torznab`.
pub fn command(t: &Talk, name: &str, args: &[&str]) -> Done {
    let (wanted, off, usage, source): (&[Site], _, _, _) = match name {
        "rutor" => (&[Site::Rutor], "search_disabled_rutor", "rutor_usage", "RuTor"),
        "torznab" => (&[Site::Torznab], "search_disabled_torznab", "torznab_usage", "Torznab"),
        _ => (&[Site::Rutor, Site::Torznab], "search_disabled", "search_usage", "RuTor+Torznab"),
    };
    let mut on = match sites(t.bot) {
        Ok(on) => on,
        Err(e) => return t.fail(&e),
    };
    on.retain(|s| wanted.contains(s));
    if on.is_empty() {
        return t.send(t.tr(off));
    }
    // Число в конце `/torznab` — номер сервера из настроек.
    let (words, index) = match args {
        [] => return t.send(t.tr(usage)),
        [words @ .., last] if name == "torznab" && !words.is_empty() => match last.parse().ok().filter(|n| *n < 100) {
            Some(n) => (words, Some(n)),
            None => (args, None),
        },
        _ => (args, None),
    };
    let query = words.join(" ");
    let id = t.send_keys(t.tr("searching"), vec![])?;
    let (mut found, mut trouble) = (vec![], None);
    for site in on {
        match find(t.bot, site, &query, index, &mut || t.bot.api.stopped()) {
            Ok(f) => found.extend(f),
            Err(e) => trouble = Some(e),
        }
    }
    if found.is_empty() {
        let text = match trouble {
            Some(e) => fill(t.tr("settings_error"), &[&escape(&t.bot.api.plain(&e))]),
            None => fill(t.tr("search_not_found"), &[&escape(&cut(&query, TITLE)), source]),
        };
        return t.edit(id, &text, vec![]);
    }
    t.delete(id);
    let id = t.bot.found.put(found);
    page(t, &id, 0)
}

fn page(t: &Talk, id: &str, from: usize) -> Done {
    let Some(all) = t.bot.found.get(id).filter(|all| from < all.len()) else {
        t.pop(t.tr("search_expired"));
        return Ok(());
    };
    t.pop("");
    let to = all.len().min(from + PAGE);
    for (i, f) in all.iter().enumerate().take(to).skip(from).filter(|(_, f)| !f.source().is_empty()) {
        let size = if f.size.is_empty() { "?" } else { &f.size };
        let text = format!("{}. <b>{}</b> ({}) S:{} P:{}", i + 1, escape(&cut(&f.title, TITLE)), escape(&cut(size, 50)), f.seed, f.peer);
        t.send_keys(&text, vec![vec![key(t.tr("btn_add"), "fadd", &format!("{i}|{id}"))]])?;
    }
    t.delete_pressed(); // после раздач: если не дошли, можно нажать ещё раз
    if to == all.len() {
        return Ok(());
    }
    let more = key(format!("🔍 {}", t.tr("search_more")), "fmore", &format!("{to}|{id}"));
    t.send_keys(&fill(t.tr("search_more_hint"), &[&to.to_string(), &all.len().to_string()]), vec![vec![more]]).map(drop)
}

pub fn more_button(t: &Talk, from: Option<usize>, id: &str) -> Done {
    page(t, id, from.unwrap_or(usize::MAX))
}

pub fn add_button(t: &Talk, i: Option<usize>, id: &str) -> Done {
    let all = t.bot.found.get(id);
    match all.as_ref().zip(i).and_then(|(all, i)| all.get(i)) {
        None => t.pop(t.tr("search_expired")),
        Some(f) if f.source().is_empty() => t.pop(t.tr("search_no_link")),
        Some(f) => {
            t.pop(t.tr("search_adding"));
            return change::add(t, f.source());
        }
    }
    Ok(())
}

/// Строка ввода. То, что человек выберет, уйдёт от его имени в тот чат, где он пишет.
pub fn inline(bot: &Bot, lang: Lang, q: &Query, update: i64) -> Done {
    let query = q.query.trim();
    let until = Instant::now() + INLINE_TIME;
    let old = || bot.api.stopped() || !bot.last_typed(q.from.id, update);
    let (mut out, mut whole, mut hidden): (Vec<Value>, _, _) = (vec![], true, false);
    if matches!(&*query.to_lowercase(), "" | "list" | "play") {
        let host = bot.host();
        for (x, c) in bot.core.shelf().iter().take(INLINE) {
            let hash = x.hash.to_string();
            out.push(article(out.len(), &format!("▶ {}", show::title(x, c)), &hash[..8], &format!("{host}/play/{hash}/1")));
        }
    } else if query.chars().count() >= 2 {
        // Причину отказа в строке ввода показать негде.
        for site in sites(bot).unwrap_or_default() {
            if site == Site::Torznab && (!bot.api.sleep(TYPING) || old()) {
                return Ok(());
            }
            let found = find(bot, site, query, None, &mut || old() || Instant::now() > until);
            whole &= found.is_ok();
            for f in found.unwrap_or_default() {
                match f.public() {
                    Some(link) if out.len() < INLINE => out.push(article(out.len(), &format!("➕ {}", f.title), &f.about(), &link)),
                    Some(_) => break,
                    None => hidden = true,
                }
            }
        }
    }
    if old() {
        return Ok(());
    }
    if out.is_empty() && hidden {
        // Эту команду человек отправит боту сам и получит кнопки «Добавить».
        out.push(article(0, tr(lang, "inline_no_magnet"), tr(lang, "inline_use_search"), &format!("/search {}", cut(query, TITLE))));
    } else if out.is_empty() {
        out.push(article(0, tr(lang, "no_torrents"), tr(lang, "add_magnet"), tr(lang, "no_torrents")));
    }
    // Неполный ответ не запоминать: через минуту Jackett ответит.
    let cache = if whole { 60 } else { 0 };
    let p = json!({ "inline_query_id": q.id, "results": out, "cache_time": cache, "is_personal": true });
    bot.api.call("answerInlineQuery", &p).map(drop)
}

fn article(id: usize, title: &str, about: &str, text: &str) -> Value {
    let title = cut(title, INLINE_TITLE);
    json!({ "type": "article", "id": id.to_string(), "title": title, "description": about, "input_message_content": { "message_text": text } })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_stay_in_the_query() {
        assert_eq!(target(Site::Rutor, "a&index=0#%41", None), "/search/?query=a%2526index%253D0%2523%252541&limit=500");
        assert_eq!(target(Site::Torznab, "я", Some(3)), "/torznab/search/?query=%25D1%258F&index=3");
        assert_eq!(target(Site::Torznab, "a b", None), "/torznab/search/?query=a%2520b");
    }

    #[test]
    fn key_of_jackett_stays_home() {
        let h = "0123456789abcdef0123456789abcdef01234567";
        let f = |magnet: &str, hash: &str| {
            Found { magnet: magnet.into(), hash: hash.into(), link: "http://jackett/dl?jackett_apikey=K".into(), ..Found::default() }
                .public()
        };
        let short = Some(format!("magnet:?xt=urn:btih:{h}"));
        assert_eq!(f("", ""), None);
        assert_eq!(f("http://jackett/dl?jackett_apikey=K", ""), None);
        assert_eq!(f("", h), short);
        assert_eq!(f("magnet:?xt=urn:btih:x&dn=a", ""), Some("magnet:?xt=urn:btih:x&dn=a".into()));
        assert_eq!(f(&format!("magnet:?xt=urn:btih:{h}&dn={}", "a".repeat(MESSAGE)), ""), short);
    }

    #[test]
    fn long_answer_is_cut() {
        let all: Vec<Value> = (0..FOUND + 9).map(|i| json!({ "Title": i.to_string() })).collect();
        let got = first(all.into()).unwrap();
        assert_eq!((got.len(), &*got[FOUND - 1].title), (FOUND, "499"));
        assert!(first(json!({})).is_err());
        let long = first(json!([{ "Title": "я".repeat(9000), "Link": "a".repeat(LINK + 1), "Magnet": "b" }])).unwrap();
        assert_eq!((length(&long[0].title) <= TITLE, long[0].source()), (true, "b"));
    }

    #[test]
    fn searches_do_not_eat_the_memory() {
        let s = Shelf::default();
        let big = || vec![Found { link: "a".repeat(VOLUME / 3), ..Found::default() }];
        let ids: Vec<_> = (0..4).map(|_| s.put(big())).collect();
        assert_eq!(ids.iter().map(|id| s.get(id).is_some()).collect::<Vec<_>>(), [false, false, true, true]);
        let many = s.put((0..9).flat_map(|_| big()).collect());
        assert_eq!(s.0.lock().unwrap().iter().find(|x| x.id == many).unwrap().found.len(), 2, "один поиск больше предела");
        s.0.lock().unwrap().iter_mut().for_each(|x| x.until = Instant::now());
        s.sweep();
        assert!(s.0.lock().unwrap().is_empty());
    }

    #[test]
    fn old_searches_leave() {
        let s = Shelf::default();
        let ids: Vec<_> = (0..=SEARCHES).map(|i| s.put((0..i).map(|_| Found::default()).collect())).collect();
        assert!(s.get(&ids[0]).is_none() && s.get("").is_none());
        assert_eq!(s.get(&ids[SEARCHES]).unwrap().len(), SEARCHES);
        s.0.lock().unwrap()[0].until = Instant::now();
        assert!(s.get(&ids[1]).is_none() && s.get(&ids[2]).is_some());
    }
}
