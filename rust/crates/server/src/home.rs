//! Сервер глазами домашней сети: адрес, версия и правила входа для модулей со своим портом.

use crate::gate::Gate;
use crate::guard::Guard;
use crate::version;
use std::net::IpAddr;
use std::sync::{Arc, PoisonError, RwLock};
use ts_conf::{Config, Values};
use ts_http::{Request, Response};
use ts_module::Https;

pub struct Home {
    guard: Guard,
    pub gate: Gate,
    conf: Arc<Config>,
    port: u16,
    /// Адреса, на которых порт открыт сейчас: новые из настроек действуют после перезапуска.
    listen: Vec<IpAddr>,
    https: RwLock<Option<Arc<Https>>>,
}

impl Home {
    pub fn new(guard: Guard, gate: Gate, conf: Arc<Config>, port: u16) -> Home {
        let listen = listen(&conf.now());
        Home { guard, gate, conf, port, listen, https: RwLock::default() }
    }

    /// Всё, кроме пароля: чужой адрес, чужое имя, запрещённый сайт. На порту dlna пароля нет, как и у
    /// TorrServer: телевизор ввести его не может (решение владельца).
    pub fn outer(&self, r: &Request) -> Option<Response> {
        let now = self.conf.now();
        let names = now.list("server.names");
        let no = match ts_module::Home::https(self) {
            None => self.guard.check(r, names),
            // Имена из сертификата владельца — его собственные: на чужое ему сертификат не выдали бы.
            Some(h) => self.guard.check(r, &[names, &h.names()].concat()),
        };
        no.or_else(|| self.gate.blocked(r))
    }
}

/// Адреса из настроек; пусто — все.
pub fn listen(v: &Values) -> Vec<IpAddr> {
    v.list("server.listen").iter().filter_map(|s| s.parse().ok()).collect()
}

impl ts_module::Home for Home {
    fn port(&self) -> u16 {
        self.port
    }

    fn listen(&self) -> &[IpAddr] {
        &self.listen
    }

    fn version(&self) -> &'static str {
        version::echo(self.conf.now().yes("server.as_torrserver"))
    }

    fn admit(&self, ip: IpAddr) -> bool {
        self.guard.allowed(ip)
    }

    fn check(&self, r: &Request) -> Option<Response> {
        self.outer(r)
    }

    fn https(&self) -> Option<Arc<Https>> {
        self.https.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn set_https(&self, h: Option<Arc<Https>>) {
        *self.https.write().unwrap_or_else(PoisonError::into_inner) = h;
    }
}
