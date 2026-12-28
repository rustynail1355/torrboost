//! Модуль `fuse`: раздачи как папка на диске этого компьютера, только чтение и только Linux.
//!
//! Один поток читает запросы системы и сразу отвечает на то, что известно. Ждать данных он не
//! может, поэтому у каждого файла, который начали читать, свой поток; так же ждут и список файлов
//! раздачи. Папку подключает `ts_sys::fuse`, здесь только разговор с системой.

mod session;
mod wire;

use session::{Link, Session, Shared};
use std::io::{self, IoSlice};
use std::path::Path;
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use ts_module::{Context, Def, Module};
use ts_sys::fuse::Mount;

pub const DEF: Def = Def { id: "fuse", default: false, paths: &[], events: false, start };

/// Меньше система не разрешает: 8 КБ и место под запись, хотя записи у нас не бывает.
const ASK_MAX: usize = 64 << 10;

struct Fuse {
    /// Владеет ею поток, который отвечает системе: закончил он — закрыто и устройство, и никто не
    /// ждёт ответа, которого не будет.
    shared: Weak<Shared<Mount>>,
    main: Option<JoinHandle<()>>,
}

impl Module for Fuse {
    /// Папку отключили снаружи: модуль включён, а раздач в ней нет.
    fn trouble(&self) -> String {
        let ended = self.main.as_ref().is_none_or(|t| t.is_finished());
        if ended {
            "папку отключили; чтобы вернуть её, выключите и включите модуль".into()
        } else {
            String::new()
        }
    }
}

impl Link for Mount {
    fn send(&self, parts: &[IoSlice]) -> io::Result<()> {
        Mount::send(self, parts)
    }
}

fn start(c: Context) -> Result<Box<dyn Module>, String> {
    let path = c
        .set
        .get("path")
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .ok_or("впишите папку в torrserver.conf: раздел [fuse], строка path")?;
    let (mount, all) = Mount::new(Path::new(path))?;
    let known = c.set.contains_key(ts_tree::ONLY_KNOWN);
    let owner = mount.owner();
    let shared = Arc::new(Shared::new(mount, c.core, known, owner));
    let s = shared.clone();
    let main = std::thread::Builder::new().name("fuse".into()).stack_size(256 << 10).spawn(move || run(Owner(s)));
    let main = main.inspect_err(|_| shared.link.stop()).map_err(|e| e.to_string())?;
    let shared = Arc::downgrade(&shared);
    ts_sys::log!("Раздачи подключены папкой {path}");
    if !all {
        ts_sys::log!("Видит её только пользователь, от которого запущен сервер: для остальных впишите user_allow_other в /etc/fuse.conf");
    }
    Ok(Box::new(Fuse { shared, main: Some(main) }))
}

/// Чем бы ни закончился поток, хоть ошибкой в нашем коде, папка отключается.
struct Owner(Arc<Shared<Mount>>);

impl Drop for Owner {
    fn drop(&mut self) {
        if !self.0.told() {
            ts_sys::log!("папку с раздачами отключили; чтобы вернуть её, выключите и включите модуль fuse");
            self.0.link.stop();
        }
    }
}

fn run(owner: Owner) {
    let shared = &owner.0;
    let mut session = Session::new(shared.clone());
    let mut buf = vec![0; ASK_MAX];
    loop {
        match shared.link.next(&mut buf) {
            Ok(Some(n)) => session.handle(&buf[..n]),
            Ok(None) => break,
            Err(e) => {
                ts_sys::log!("папка с раздачами: {e}");
                break;
            }
        }
    }
}

impl Drop for Fuse {
    fn drop(&mut self) {
        if let Some(s) = self.shared.upgrade() {
            s.tell();
            s.link.stop();
        }
        if let Some(t) = self.main.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    /// Поток, который отвечает системе, закончился — модуль говорит об этом, а не молчит.
    #[test]
    fn unmounted_is_trouble() {
        let (stop, rx) = channel::<()>();
        let main = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let f = Fuse { shared: Weak::new(), main: Some(main) };
        assert_eq!(f.trouble(), "");
        drop(stop);
        while f.main.as_ref().is_some_and(|t| !t.is_finished()) {
            std::thread::yield_now();
        }
        assert!(f.trouble().contains("папку отключили"));
    }
}
