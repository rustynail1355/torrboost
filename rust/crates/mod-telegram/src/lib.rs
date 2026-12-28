//! Модуль telegram: управление сервером через своего бота. Команды, кнопки и тексты — как у TorrServer.
//!
//! Один поток спрашивает у Telegram новое, каждое сообщение разбирается в своём. Кому отвечать, решает
//! `tg.cfg`, и проверяется это до разбора сообщения: дальше бот просит сервер от его же имени.

mod api;
mod bot;
mod change;
mod config;
mod en;
mod ffp;
mod ru;
mod search;
mod settings;
mod show;
mod text;
mod upload;
mod watch;

use api::{Api, Error, Update};
use bot::Bot;
use config::{Right, Source};
use serde_json::json;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use ts_client::Socks;
use ts_module::{Context, Def, Module};

pub const DEF: Def = Def { id: "telegram", default: false, paths: &[], events: false, start };

/// Сообщений в работе сразу. Остальные ждут у Telegram.
const TOGETHER: usize = 8;
const FIRST_PAUSE: Duration = Duration::from_secs(5);
const LAST_PAUSE: Duration = Duration::from_secs(60);
const TICK: Duration = Duration::from_millis(20);

struct Telegram {
    bot: Arc<Bot>,
    thread: Option<JoinHandle<()>>,
}

impl Module for Telegram {
    fn trouble(&self) -> String {
        self.bot.trouble()
    }
}

impl Drop for Telegram {
    fn drop(&mut self) {
        self.bot.api.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let token = c.set.get("token").map(|t| t.trim()).unwrap_or_default();
    if token.is_empty() {
        return Err("сначала впишите ключ бота от @BotFather".into());
    }
    let read_only = c.set.get("read_only").is_some_and(|v| v == "yes");
    let (source, config) = Source::open(&c.dir, read_only)?;
    let socks = match config.socks.trim() {
        "" => None,
        // Сам адрес не показываем: в нём бывает пароль.
        s => Some(Socks::new(s).ok_or("tg.cfg: Socks5 записан неверно, нужно socks5://имя:пароль@адрес:порт")?),
    };
    let api = Api::new(&config.telegram, token, socks, !c.direct, Arc::new(AtomicBool::new(false)))?;
    if config.white.is_empty() {
        api.log("в tg.cfg пуст список WhiteIds, бот отвечает только на /id");
    }
    let bot = Arc::new(Bot::new(api, c.core, c.home, c.on, &c.dir, read_only, config));
    let mine = bot.clone();
    let thread = std::thread::Builder::new()
        .name("telegram".into())
        .spawn(move || {
            if catch_unwind(AssertUnwindSafe(|| run(&mine, source))).is_err() {
                mine.suffer("бот остановился из-за ошибки, включите модуль заново".into());
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Box::new(Telegram { bot, thread: Some(thread) }))
}

fn run(bot: &Arc<Bot>, mut source: Source) {
    let Some(me) = insist(bot, || bot.api.call("getMe", &json!({}))) else { return };
    bot.named(me["id"].as_i64().unwrap_or_default(), me["username"].as_str().unwrap_or_default());
    if let Err(e) = bot.api.call("setMyCommands", &json!({ "commands": bot::menu() })) {
        bot.api.log(&format!("список команд не записан: {}", e.text));
    }
    let (busy, mut offset) = (Arc::new(AtomicUsize::new(0)), 0);
    loop {
        let from = Instant::now();
        bot.asked.store(offset, Release);
        let Some(all) = insist(bot, || bot.api.updates(offset)) else { break };
        if let Some(c) = source.fresh() {
            bot.renew(c);
        }
        bot.found.sweep();
        let was = offset;
        for u in all {
            let Some(id) = u["update_id"].as_i64() else { continue };
            offset = id.saturating_add(1); // а не наибольший: после недели тишины Telegram начинает считать заново
            // Незнакомый вид сообщения — не повод замолчать.
            if let Ok(u) = serde_json::from_value::<Update>(u) {
                hand(bot, &busy, u);
            }
        }
        // Ничего нового и сразу, без ожидания: такие ответы сыпались бы без конца.
        if offset == was && from.elapsed() < Duration::from_secs(1) {
            bot.api.sleep(Duration::from_secs(1));
        }
    }
    while busy.load(Acquire) > 0 || bot.watch.running() || bot.uploads.running() {
        std::thread::sleep(TICK);
    }
}

/// Спрашивает, пока не получится. `None` — бота выключают или ключ не годится.
fn insist<T>(bot: &Bot, mut ask: impl FnMut() -> Result<T, Error>) -> Option<T> {
    let mut pause = FIRST_PAUSE;
    loop {
        let e = match ask() {
            Ok(v) => {
                bot.suffer(String::new());
                return Some(v);
            }
            Err(e) => e,
        };
        if bot.api.stopped() {
            return None;
        }
        // На неверный ключ Telegram отвечает 401, на мусор, похожий на ключ, — 404.
        let refused = matches!(e.code, 401 | 404);
        bot.suffer(match e.code {
            401 | 404 => "Telegram не принял ключ бота".into(),
            409 => "этого бота уже слушает другая программа, пробую ещё".into(),
            _ => format!("нет связи с Telegram, пробую ещё: {}", e.text),
        });
        if refused || !bot.api.sleep(pause) {
            return None;
        }
        pause = (pause * 2).min(LAST_PAUSE);
    }
}

/// Место среди `TOGETHER`; освобождается, и когда разбор упал.
struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, AcqRel);
    }
}

/// Долгое дело и что записать, если оно упадёт.
type Long = (fn(&Bot), &'static str);

/// Долгое дело, за которое пора взяться.
fn claim(bot: &Bot) -> Option<Long> {
    if bot.watch.claim() {
        Some((watch::keep, "ошибка при обновлении сообщений"))
    } else if bot.uploads.claim() {
        Some((upload::keep, "ошибка при отправке файла"))
    } else {
        None
    }
}

fn hand(bot: &Arc<Bot>, busy: &Arc<AtomicUsize>, u: Update) {
    let from = match (&u.callback_query, &u.inline_query) {
        (Some(p), _) => Some(&p.from),
        (_, Some(q)) => Some(&q.from),
        _ => u.message.as_ref().and_then(|m| m.from.as_ref()),
    };
    let Some(user) = from.cloned() else { return };
    // Номер такого отправителя в списке пустил бы всех, кто пишет от имени любой группы или канала.
    let masked = u.message.as_ref().is_some_and(|m| m.sender_chat.is_some());
    let right = match bot.right(user.id) {
        Right::All if masked => Right::Nothing,
        r => r,
    };
    if right == Right::Nothing || right == Right::OnlyId && !u.message.as_ref().is_some_and(|m| bot.is_id(&m.text)) {
        return;
    }
    if u.inline_query.is_some() {
        bot.typed(user.id, u.update_id);
    }
    while busy.load(Acquire) >= TOGETHER {
        if !bot.api.sleep(TICK) {
            return;
        }
    }
    busy.fetch_add(1, AcqRel);
    let (place, bot) = (Place(busy.clone()), bot.clone());
    let work = move || {
        match catch_unwind(AssertUnwindSafe(|| bot.answer(&user, right, &u))) {
            Ok(Ok(())) => {}
            Ok(Err(_)) if bot.api.stopped() => {}
            Ok(Err(e)) => bot.api.log(&format!("ответ не отправлен: {}", e.text)),
            Err(_) => bot.api.log("ошибка при разборе сообщения"),
        }
        // Место освобождаем для других, а сами берёмся за долгое, если им никто не занят. Закончив или упав,
        // смотрим ещё раз: второе дело могло остаться без присмотра.
        let mut long = claim(&bot);
        drop(place);
        while let Some((keep, why)) = long {
            if catch_unwind(AssertUnwindSafe(|| keep(&bot))).is_err() {
                bot.api.log(why);
            }
            long = if bot.api.stopped() { None } else { claim(&bot) };
        }
    };
    let _ = std::thread::Builder::new().name("telegram".into()).spawn(work);
}

#[cfg(test)]
mod tests;
