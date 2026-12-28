//! Шифрование соединения: rustls поверх сокета, который ведёт `ts-http`.

use rustls::server::ServerConfig;
use rustls::{AlertDescription, Error, ServerConnection};
use std::collections::HashMap;
use std::io::{self, ErrorKind::*, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ts_http::{Cipher, Secret};

/// Сколько зашифрованного копим до отправки: меньше походов в систему.
const BUFFER: usize = 256 << 10;
/// Браузер, которому не нравится сертификат, пробует каждую секунду: в журнал об этом — не чаще.
const QUIET: Duration = Duration::from_secs(600);
/// Адресов в памяти: перебор чужих адресов её не займёт.
const SEEN: usize = 1024;

pub struct Tls {
    pub config: Arc<ServerConfig>,
    pub told: Arc<Told>,
}

#[derive(Default)]
pub struct Told(Mutex<HashMap<IpAddr, Instant>>);

impl Told {
    fn first(&self, ip: IpAddr) -> bool {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.get(&ip).is_some_and(|t| t.elapsed() < QUIET) {
            return false;
        }
        if seen.len() >= SEEN {
            seen.clear();
        }
        seen.insert(ip, Instant::now());
        true
    }
}

impl Cipher for Tls {
    fn begin(&self, from: SocketAddr) -> io::Result<Box<dyn Secret>> {
        let mut c = ServerConnection::new(self.config.clone()).map_err(io::Error::other)?;
        c.set_buffer_limit(Some(BUFFER));
        Ok(Box::new(Line { c, from: from.ip().to_canonical(), told: self.told.clone() }))
    }
}

struct Line {
    c: ServerConnection,
    from: IpAddr,
    told: Arc<Told>,
}

impl Line {
    fn failed(&self, e: &Error) {
        if !self.c.is_handshaking() || !self.told.first(self.from) {
            return;
        }
        use AlertDescription::*;
        let trust = matches!(e, Error::AlertReceived(BadCertificate | UnknownCA | CertificateUnknown | CertificateExpired));
        let why = if trust { "устройство не доверяет сертификату".into() } else { e.to_string() };
        ts_sys::log!("https: {} не подключился: {why} (об этом устройстве — не чаще раза в 10 минут)", self.from);
    }

    fn flush(&mut self, mut s: &TcpStream) -> io::Result<()> {
        while self.c.wants_write() {
            match self.c.write_tls(&mut s) {
                Ok(0) => return Err(WriteZero.into()),
                Err(e) if e.kind() != Interrupted => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }
}

impl Secret for Line {
    fn read(&mut self, s: &TcpStream, b: &mut [u8]) -> io::Result<usize> {
        // Одно сообщение TLS бывает длиннее `b`: сначала остаток прошлого.
        match self.c.reader().read(b) {
            Err(e) if e.kind() == WouldBlock => {}
            // Закрыли, не попрощавшись: для запроса это обычный конец.
            Err(e) if e.kind() == UnexpectedEof => return Ok(0),
            r => return r,
        }
        let mut from = s;
        if self.c.read_tls(&mut from)? == 0 {
            return Ok(0);
        }
        let r = self.c.process_new_packets().map(|_| ());
        // И при ошибке: в очереди — её причина для клиента. Сокет может быть занят, тогда дошлём позже.
        match self.flush(s) {
            Err(e) if e.kind() != WouldBlock && r.is_ok() => return Err(e),
            _ => {}
        }
        if let Err(e) = r {
            self.failed(&e);
            return Err(io::Error::new(InvalidData, e));
        }
        match self.c.reader().read(b) {
            Err(e) if e.kind() == WouldBlock => Err(Interrupted.into()),
            r => r,
        }
    }

    fn write(&mut self, s: &TcpStream, mut b: &[u8]) -> io::Result<()> {
        while !b.is_empty() {
            let n = self.c.writer().write(b)?;
            b = &b[n..];
            self.flush(s)?;
        }
        Ok(())
    }

    fn end(&mut self, s: &TcpStream) {
        self.c.send_close_notify();
        let _ = self.flush(s);
    }
}
