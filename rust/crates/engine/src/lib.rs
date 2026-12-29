//! Качалка: один поток на всю сеть, один на шифр пиров, если такие есть, и по одному потоку диска на раздачу; имена и HTTP-трекеры ждут временные потоки. Снаружи видны три
//! функции: `start` запускает её, `link` разбирает ссылку, `torrent_file` — присланный файл. Остальное — [`ts_contract::Engine`].

pub(crate) use ts_sys::log;

/// Сетевой поток: без него качать некому. Сбой в одной раздаче закрывает её одну, остальное качалка чинит сама
/// (`net::Net::run`). Паника здесь значит, что не вышло и это. Тогда программа завершается: перезапуск лучше
/// сервера, который отвечает, но больше ничего не качает.
fn vital(stack: usize, f: impl FnOnce() + Send + 'static) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new().name("net".into()).stack_size(stack).spawn(move || {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err() {
            log!("поток сети упал и не поднялся, качать больше некому: выхожу");
            ts_sys::log::flush(std::time::Duration::from_secs(1));
            std::process::abort();
        }
    })
}

mod answers;
mod api;
mod blocked;
mod cipher;
mod dial;
mod disk;
mod find;
mod keep;
mod limit;
mod link;
mod list;
mod lpd;
mod memory;
mod mse;
mod natpmp;
mod net;
mod nodes;
mod pace;
mod peer;
mod pick;
mod proxy;
mod rules;
mod search;
mod seats;
mod strain;
mod swarm;
mod tls;
mod torrent;
mod upnp;
mod utp;

#[cfg(test)]
mod tests;

pub use api::{files, on_disk, refusal, start, torrent_file};
pub use find::home;
pub use link::link;
