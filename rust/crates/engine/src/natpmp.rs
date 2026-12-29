//! NAT-PMP (RFC 6886) и сменивший его PCP (RFC 6887): вторая просьба открыть порт, если роутер не понял UPnP. Так же
//! открывают порт некоторые VPN. Один короткий пакет шлюзу и один ответ. Шлюз вправе дать другой порт, чем просили.

use crate::upnp::Miss;
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const PORT: u16 = 5351;
/// Столько ждём ответа на первый, второй и третий вопрос. RFC велит спрашивать минуту, но роутер стоит рядом.
const WAITS: [Duration; 3] = [Duration::from_millis(250), Duration::from_millis(500), Duration::from_millis(1000)];

/// На каком из двух языков говорит шлюз.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tongue {
    Pmp,
    /// Номер просьбы: продлить и закрыть порт может только тот, кто его знает.
    Pcp([u8; 12]),
}

impl Tongue {
    pub fn name(self) -> &'static str {
        if self == Tongue::Pmp { "NAT-PMP" } else { "PCP" }
    }
}

/// Что дал шлюз: порт снаружи, на сколько секунд и внешний адрес, если назвал.
#[derive(Debug, PartialEq)]
pub struct Given {
    pub port: u16,
    pub lease: u32,
    pub wan: Option<Ipv4Addr>,
}

/// Чего просим: открыть `inner` на `lease` секунд, снаружи лучше `outer`. Срок 0 — закрыть.
#[derive(Clone, Copy)]
pub struct Want {
    pub udp: bool,
    pub inner: u16,
    pub outer: u16,
    pub lease: u32,
}

/// Вопрос и ответ на него; `fits` отличает ответ от чужого и запоздалого.
fn ask(us: Ipv4Addr, gate: SocketAddr, letter: impl Fn(Ipv4Addr) -> Vec<u8>, fits: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, Miss> {
    let s = UdpSocket::bind((us, 0)).map_err(Miss::lost)?;
    s.connect(gate).map_err(Miss::lost)?; // дальше слышим только шлюз
    let IpAddr::V4(own) = s.local_addr().map_err(Miss::lost)?.ip() else { return Err(Miss::lost("нет адреса IPv4")) };
    let (m, mut b) = (letter(own), [0; 1100]);
    for wait in WAITS {
        s.send(&m).map_err(Miss::lost)?;
        let till = Instant::now() + wait;
        while let Some(left) = till.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            let _ = s.set_read_timeout(Some(left));
            match s.recv(&mut b) {
                Ok(n) if fits(&b[..n]) => return Ok(b[..n].to_vec()),
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(e) => return Err(Miss::lost(e)), // порт у шлюза закрыт: ждать нечего
            }
        }
    }
    Err(Miss::lost("шлюз не ответил"))
}

fn two(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

fn four(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Шлюз не знает этого языка.
const OTHER_VERSION: u16 = 1;

/// Просит шлюз на языке `t`. Закрытому порту ответ нужен только как подтверждение.
pub fn map(us: Ipv4Addr, gate: SocketAddr, t: Tongue, w: Want) -> Result<Given, Miss> {
    match t {
        Tongue::Pmp => pmp(us, gate, w),
        Tongue::Pcp(nonce) => pcp(us, gate, nonce, w),
    }
}

/// Отказ шлюза словами. У PCP номер 3 — «просьба испорчена», его даём числом.
fn refusal(code: u16) -> Miss {
    let why = match code {
        2 => "шлюз запрещает программам открывать порты",
        3 => "у шлюза нет связи с интернетом",
        _ => return Miss { refused: true, why: format!("отказ, код {code}") },
    };
    Miss { refused: true, why: why.into() }
}

fn pmp(us: Ipv4Addr, gate: SocketAddr, w: Want) -> Result<Given, Miss> {
    let op = if w.udp { 1 } else { 2 };
    let outer = if w.lease == 0 { 0 } else { w.outer };
    let m = [&[0, op, 0, 0][..], &w.inner.to_be_bytes(), &outer.to_be_bytes(), &w.lease.to_be_bytes()].concat();
    // О незнакомой версии шлюз сообщает коротким ответом, и версия в нём может быть его.
    let fits = |b: &[u8]| {
        b.len() >= 4 && b[1] == 128 + op && two(b, 2) != 0
            || b.len() >= 16 && b[..2] == [0, 128 + op] && two(b, 8) == w.inner
            || b.len() >= 24 && b[0] == 2
    };
    let b = ask(us, gate, |_| m.clone(), fits)?;
    if b[0] != 0 || two(&b, 2) == OTHER_VERSION {
        return Err(Miss::lost("шлюз не знает NAT-PMP"));
    }
    match two(&b, 2) {
        0 => given(w, two(&b, 10), four(&b, 12), None),
        code => Err(refusal(code)),
    }
}

/// Внешний адрес шлюза.
pub fn wan(us: Ipv4Addr, gate: SocketAddr) -> Option<Ipv4Addr> {
    let b = ask(us, gate, |_| vec![0, 0], |b| b.len() >= 12 && b[..4] == [0, 128, 0, 0]).ok()?;
    Some(Ipv4Addr::from(four(&b, 8))).filter(|ip| !ip.is_unspecified())
}

fn pcp(us: Ipv4Addr, gate: SocketAddr, nonce: [u8; 12], w: Want) -> Result<Given, Miss> {
    let kind = if w.udp { 17 } else { 6 };
    let letter = |own: Ipv4Addr| {
        let mut m = vec![2, 1, 0, 0];
        m.extend(w.lease.to_be_bytes());
        m.extend(own.to_ipv6_mapped().octets());
        m.extend(nonce);
        m.extend([kind, 0, 0, 0]);
        m.extend(w.inner.to_be_bytes());
        m.extend(if w.lease == 0 { 0 } else { w.outer }.to_be_bytes());
        m.extend(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
        m
    };
    let b = ask(us, gate, letter, |b| {
        b.len() >= 60 && b[..2] == [2, 129] && b[24..36] == nonce && b[36] == kind && two(b, 40) == w.inner || b.len() >= 4 && b[0] == 0
    })?;
    if b[0] != 2 {
        return Err(Miss::lost("шлюз не знает PCP"));
    }
    let wan: [u8; 16] = std::array::from_fn(|i| b[44 + i]);
    match b[3] {
        0 => given(w, two(&b, 42), four(&b, 4), std::net::Ipv6Addr::from(wan).to_ipv4_mapped().filter(|ip| !ip.is_unspecified())),
        2 => Err(refusal(2)),
        code => Err(Miss { refused: true, why: format!("отказ, код {code}") }),
    }
}

/// Порт 0 или нулевой срок в ответ на просьбу открыть — тоже отказ.
fn given(w: Want, port: u16, lease: u32, wan: Option<Ipv4Addr>) -> Result<Given, Miss> {
    if w.lease > 0 && (port == 0 || lease == 0) {
        return Err(Miss { refused: true, why: "шлюз порта не дал".into() });
    }
    Ok(Given { port, lease, wan })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Шлюз для проверок: что понимает, какие порты раздаёт и что сейчас открыто.
    #[derive(Default)]
    pub struct Fake {
        pub pcp: bool,
        /// Порт снаружи; 0 — какой просили.
        pub port: u16,
        pub lease: u32,
        pub refuse: bool,
        pub off: bool,
        pub no_udp: bool,
        pub udp_asked: usize,
        /// Открыто: UDP ли, порт внутри и порт снаружи.
        pub rules: Vec<(bool, u16, u16)>,
        /// Какие порты снаружи у него просили.
        pub asked: Vec<u16>,
    }

    pub fn gateway(f: Fake) -> (Arc<Mutex<Fake>>, SocketAddr) {
        let (f, s) = (Arc::new(Mutex::new(f)), UdpSocket::bind("127.0.0.1:0").unwrap());
        let (at, own) = (s.local_addr().unwrap(), f.clone());
        std::thread::spawn(move || {
            let mut b = [0; 1100];
            while let Ok((n, from)) = s.recv_from(&mut b) {
                let mut f = own.lock().unwrap();
                if f.off {
                    continue;
                }
                let b = &b[..n];
                let r = match (b[0], b[1]) {
                    (0, _) if f.pcp => [&[2, 128 + b[1], 0, 1][..], &[0; 20]].concat(),
                    (2, _) if !f.pcp => vec![0, 128 + b[1], 0, 1, 0, 0, 0, 0],
                    (0, 0) => vec![0, 128, 0, 0, 0, 0, 0, 9, 100, 64, 0, 7],
                    (0, op) => {
                        let (code, port, lease) = f.grant(op == 1, two(b, 4), two(b, 6), four(b, 8));
                        [&[0, 128 + op, 0, code][..], &[0, 0, 0, 9], &b[4..6], &port.to_be_bytes(), &lease.to_be_bytes()].concat()
                    }
                    _ => {
                        assert_eq!((n, &b[8..24]), (60, &Ipv4Addr::LOCALHOST.to_ipv6_mapped().octets()[..]));
                        let (code, port, lease) = f.grant(b[36] == 17, two(b, 40), two(b, 42), four(b, 4));
                        let wan = Ipv4Addr::new(9, 8, 7, 6).to_ipv6_mapped().octets();
                        [&[2, 129, 0, code][..], &lease.to_be_bytes(), &[0; 16], &b[24..42], &port.to_be_bytes(), &wan].concat()
                    }
                };
                s.send_to(&r, from).unwrap();
            }
        });
        (f, at)
    }

    impl Fake {
        fn grant(&mut self, udp: bool, inner: u16, outer: u16, lease: u32) -> (u8, u16, u32) {
            self.rules.retain(|r| (r.0, r.1) != (udp, inner));
            if lease == 0 {
                return (0, 0, 0);
            }
            self.asked.push(outer);
            self.udp_asked += udp as usize;
            if self.refuse || udp && self.no_udp {
                return (2, 0, 0);
            }
            let port = if self.port == 0 { outer } else { self.port };
            self.rules.push((udp, inner, port));
            (0, port, if self.lease == 0 { lease } else { self.lease })
        }
    }

    const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;
    const WANT: Want = Want { udp: false, inner: 5000, outer: 5000, lease: 3600 };

    #[test]
    fn both_tongues_open_and_close() {
        for (pcp, t, name) in [(false, Tongue::Pmp, None), (true, Tongue::Pcp([7; 12]), Some(Ipv4Addr::new(9, 8, 7, 6)))] {
            let (f, at) = gateway(Fake { pcp, port: 6000, lease: 60, ..Fake::default() });
            assert_eq!(map(ANY, at, t, WANT).unwrap(), Given { port: 6000, lease: 60, wan: name });
            assert_eq!(f.lock().unwrap().rules, [(false, 5000, 6000)]);
            map(ANY, at, t, Want { lease: 0, ..WANT }).unwrap();
            assert!(f.lock().unwrap().rules.is_empty());
            let other = if pcp { Tongue::Pmp } else { Tongue::Pcp([7; 12]) };
            assert!(!map(ANY, at, other, WANT).unwrap_err().refused, "другого языка шлюз не знает, и это не отказ");
            f.lock().unwrap().refuse = true;
            assert!(map(ANY, at, t, WANT).unwrap_err().refused);
        }
        let (_f, at) = gateway(Fake::default());
        assert_eq!(wan(ANY, at), Some(Ipv4Addr::new(100, 64, 0, 7)));
    }

    #[test]
    fn silence_and_garbage_do_not_hold_us() {
        let s = UdpSocket::bind("127.0.0.1:0").unwrap();
        let at = s.local_addr().unwrap();
        let t = std::thread::spawn(move || {
            // Обрывки, ответ не на тот протокол и не о том порте, наконец порт 0.
            let (_, from) = s.recv_from(&mut [0; 100]).unwrap();
            let late = [0, 129, 0, 0, 0, 0, 0, 0, 19, 136, 19, 136, 0, 0, 0, 9];
            let other = [0, 130, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 9];
            for r in [&[][..], &[0], &[0, 130, 0], &late, &other, &[0, 130, 0, 0, 0, 0, 0, 0, 19, 136, 0, 0, 0, 0, 0, 9]] {
                s.send_to(r, from).unwrap();
            }
            s // порт пока держим: закрытый ответил бы отказом
        });
        let start = Instant::now();
        assert!(map(ANY, at, Tongue::Pmp, WANT).unwrap_err().refused, "порт 0 — это отказ");
        let _s = t.join().unwrap();
        assert!(!map(ANY, at, Tongue::Pmp, WANT).unwrap_err().refused);
        assert!(start.elapsed() < Duration::from_secs(6));
    }
}
