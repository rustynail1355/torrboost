//! Просим домашний роутер открыть порт для пиров и закрываем его при остановке: сначала по UPnP, а что не открылось —
//! по NAT-PMP, см. [`crate::natpmp`]. На поиск UPnP отвечает любой, кто есть в домашней сети, поэтому ходим только на
//! тот адрес, с которого пришёл ответ, и только домой.

use crate::disk::lock;
use crate::find::{self, Net};
use crate::natpmp::{self, Tongue, Want};
use crate::proxy::{Timed, Wait};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use ts_contract::Router;

const ALL: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);
/// Столько ждём ответов; роутерам велено ответить за две секунды.
const SEARCH: Duration = Duration::from_millis(2500);
const NAME: &str = "TorrServer Boost";
/// На столько секунд просим открыть порт: если сервер упадёт, роутер закроет его сам.
const LEASE: u32 = 3600;

/// Как часто беспокоить роутер.
#[derive(Clone, Copy)]
struct Times {
    /// Столько ждём ответов на поиск.
    search: Duration,
    /// Порт открыт: просим снова через столько. Перезагруженный роутер прежние просьбы забывает.
    renew: Duration,
    /// Не открылся: первый повтор через столько, каждый следующий вдвое позже, но не реже `renew`.
    retry: Duration,
    /// NAT-PMP: шлюз сам назначает срок, продлеваем на его половине, но не чаще этого.
    least: Duration,
}

const TIMES: Times =
    Times { search: SEARCH, renew: Duration::from_secs(15 * 60), retry: Duration::from_secs(30), least: Duration::from_secs(20) };

/// Куда идти за портом и кому сказать, какой дали.
struct Around {
    /// Куда шлём вопрос «кто здесь роутер».
    to: SocketAddr,
    times: Times,
    /// Шлюз для NAT-PMP; сеть могла смениться, поэтому спрашиваем каждый раз.
    gate: Box<dyn Fn(Ipv4Addr) -> Option<SocketAddr> + Send>,
    /// Порт снаружи стал другим.
    tell: Box<dyn Fn(u16) + Send>,
    /// Открытый порт пропал: прежние подключения о нём больше ничего не говорят.
    lost: Box<dyn Fn() + Send>,
}

/// Служба роутера, которая открывает порты.
#[derive(Clone, Debug, PartialEq)]
struct Gate {
    at: SocketAddr,
    path: String,
    kind: String,
}

/// Чем открыли порт.
#[derive(Clone)]
enum Way {
    Upnp(Gate),
    Pmp(SocketAddr, Tongue),
}

impl Way {
    fn ip(&self) -> IpAddr {
        match self {
            Way::Upnp(g) => g.at.ip(),
            Way::Pmp(at, _) => at.ip(),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Way::Upnp(_) => "UPnP",
            Way::Pmp(_, t) => t.name(),
        }
    }
}

/// Открытый порт: где, протокол и срок, на который роутер согласился.
#[derive(Clone)]
struct Opened {
    way: Way,
    protocol: &'static str,
    lease: u32,
    /// Порт снаружи. По UPnP он тот же, шлюз NAT-PMP вправе дать другой.
    outer: u16,
    /// Сколько поисков подряд роутер не находился.
    missed: u32,
}

/// Роутер не нашёлся столько раз подряд, это около 15 минут, — забываем: его убрали или у него новый адрес.
const GONE: u32 = 5;

/// Кто сейчас держит порт: порт и номер. После смены настроек новый просит тот же порт, а запоздалая просьба прежнего
/// закрыла бы его.
static HOLDERS: Mutex<Vec<(u16, u64)>> = Mutex::new(vec![]);

/// Номер наших просьб PCP, один на весь запуск: просьбу с чужим номером о том же порте шлюз отклоняет.
fn nonce() -> [u8; 12] {
    static OWN: OnceLock<[u8; 12]> = OnceLock::new();
    *OWN.get_or_init(|| {
        let mut n = [0; 12];
        ts_sys::random(&mut n);
        n
    })
}

fn hold(port: u16) -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let (id, mut all) = (NEXT.fetch_add(1, Relaxed), lock(&HOLDERS));
    all.retain(|h| h.0 != port);
    all.push((port, id));
    id
}

/// Закрывает порт, если его не держит уже другой.
fn close(w: &Way, us: Ipv4Addr, protocol: &str, port: u16, id: u64) {
    if lock(&HOLDERS).contains(&(port, id)) {
        match w {
            Way::Upnp(g) => drop(change(g, us, protocol, port, None)),
            Way::Pmp(at, t) => drop(natpmp::map(us, *at, *t, Want { udp: protocol == "UDP", inner: port, outer: 0, lease: 0 })),
        }
    }
}

/// Почему порт не открылся. `refused` — роутер ответил отказом, а не промолчал.
#[derive(Debug, Default)]
pub struct Miss {
    pub refused: bool,
    pub why: String,
}

impl Miss {
    pub fn lost(e: impl ToString) -> Miss {
        Miss { refused: false, why: e.to_string() }
    }
}

/// Открытые порты; уронили — порты закрываются.
pub struct Upnp {
    /// `None` — уже остановлены, открывать поздно.
    opened: Arc<Mutex<Option<Vec<Opened>>>>,
    us: Ipv4Addr,
    port: u16,
    id: u64,
    /// Просьба спросить роутер сейчас; ответить на неё, когда закончим. Закрылся — поток больше не ждёт следующего раза.
    ask: Sender<Sender<()>>,
    state: Arc<Mutex<Router>>,
}

impl Upnp {
    /// Ищет роутер в стороне: качалка этого не ждёт. Потом время от времени просит снова: роутер могли перезагрузить,
    /// а после отключения света сервер бывает готов раньше него.
    /// `us` — адрес, на котором слушаем; «любой» — тот, с которого виден роутер.
    pub fn start(
        us: Ipv4Addr,
        port: u16,
        net: Net,
        protocols: Vec<&'static str>,
        tell: Box<dyn Fn(u16) + Send>,
        lost: Box<dyn Fn() + Send>,
    ) -> Upnp {
        // Шлюз провайдера просить не о чем: он не наш.
        let gate = |us| ts_sys::lan::gateway(us).map(|g| SocketAddr::from((g, natpmp::PORT))).filter(|g| find::home(g.ip()));
        Upnp::begin(Around { to: ALL, times: TIMES, gate: Box::new(gate), tell, lost }, us, port, net, protocols)
    }

    fn begin(around: Around, us: Ipv4Addr, port: u16, net: Net, protocols: Vec<&'static str>) -> Upnp {
        let opened = Arc::new(Mutex::new(Some(vec![])));
        let state = Arc::new(Mutex::new(Router::Asking));
        let (ask, asked): (_, Receiver<Sender<()>>) = channel();
        let (id, times) = (hold(port), around.times);
        let mut k = Keeper {
            around,
            us,
            port,
            id,
            net,
            protocols,
            opened: opened.clone(),
            whole: false,
            said: vec![],
            told: port,
            wan: None,
            state: state.clone(),
        };
        find::spawn("upnp", move || {
            // `who` — кто попросил спросить сейчас. Его просьба срока повторов не удлиняет.
            let (mut pause, mut who, mut next) = (times.retry, None::<Sender<()>>, Instant::now());
            loop {
                // Короткий срок шлюза — повод продлить порт, но не искать роутер заново.
                if who.is_some() || Instant::now() >= next || !k.extend() {
                    next = Instant::now()
                        + if k.round(who.is_some()) {
                            pause = times.retry;
                            times.renew
                        } else {
                            let now = pause;
                            if who.is_none() {
                                pause = (pause * 2).min(times.renew);
                            }
                            now
                        };
                }
                drop(who.take());
                let wait = next.saturating_duration_since(Instant::now());
                who = match asked.recv_timeout(k.term().map_or(wait, |t| wait.min(t))) {
                    Ok(w) => Some(w),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
            }
        });
        Upnp { opened, us, port, id, ask, state }
    }

    /// Спросить роутер сейчас. Конец приёмника — ответ: ждать его можно, не держа `Upnp`.
    pub fn check(&self) -> (Receiver<()>, Arc<Mutex<Router>>) {
        let (tx, rx) = channel();
        let _ = self.ask.send(tx);
        (rx, self.state.clone())
    }
}

/// По TCP к нам приходит большинство, поэтому его порт главный: назвать можно только один.
fn main(v: &[Opened]) -> Option<&Opened> {
    v.iter().min_by_key(|o| (o.missed > 0, o.protocol != "TCP"))
}

/// Держит порт открытым.
struct Keeper {
    around: Around,
    us: Ipv4Addr,
    port: u16,
    id: u64,
    net: Net,
    protocols: Vec<&'static str>,
    opened: Arc<Mutex<Option<Vec<Opened>>>>,
    /// Прошлый раз открылось всё, что просили.
    whole: bool,
    /// Что уже сказали в журнале о каждом роутере и протоколе: повторяем, только когда что-то изменилось.
    said: Vec<(Option<IpAddr>, &'static str, bool)>,
    /// Какой порт снаружи назвали качалке.
    told: u16,
    /// Под каким адресом виден роутер.
    wan: Option<Ipv4Addr>,
    state: Arc<Mutex<Router>>,
}

impl Keeper {
    /// Просит открыть порт, один раз. `true` — открыто всё, что просили. `look` — внешний адрес роутера узнать заново.
    fn round(&mut self, look: bool) -> bool {
        let mut trouble = None;
        let whole = self.knock(look, &mut trouble);
        self.announce();
        if let Some(v) = &*lock(&self.opened) {
            let main = main(v);
            let have = |p: &&'static str| v.iter().any(|o| o.protocol == *p && o.missed == 0);
            let some = self.protocols.iter().find(|p| !have(p)).filter(|_| self.protocols.iter().any(have));
            let trouble = trouble.or(some.map(|p| format!("{p}: роутер не ответил")));
            let mut state = lock(&self.state);
            let was = matches!(*state, Router::Open { .. });
            *state = match main {
                Some(o) if self.protocols.iter().all(have) => Router::Open { by: o.way.name(), wan: self.wan.map(IpAddr::V4) },
                _ => trouble.map_or(Router::Silent, Router::Refused),
            };
            if was && !matches!(*state, Router::Open { .. }) {
                (self.around.lost)();
            }
        }
        whole
    }

    /// Говорит качалке порт снаружи, если он стал другим.
    fn announce(&mut self) {
        // Под замком: после остановки порт называет уже следующий.
        if let Some(v) = &*lock(&self.opened) {
            let outer = main(v).map_or(self.port, |o| o.outer);
            if outer != self.told {
                self.told = outer;
                (self.around.tell)(outer);
            }
        }
    }

    /// Продлевает то, что шлюз открыл на короткий срок. `false` — не вышло.
    fn extend(&mut self) -> bool {
        let Some(v) = lock(&self.opened).clone() else { return true };
        let done = v.iter().filter(|o| matches!(o.way, Way::Pmp(..)) && o.missed == 0).all(|o| self.again(o).is_ok());
        self.announce();
        done
    }

    /// Когда шлюз закроет порт сам, если не продлить: половина самого короткого срока.
    fn term(&self) -> Option<Duration> {
        let v = lock(&self.opened);
        let own = v.iter().flatten().filter(|o| matches!(o.way, Way::Pmp(..)));
        own.map(|o| (Duration::from_secs(o.lease.into()) / 2).max(self.around.times.least)).min()
    }

    fn knock(&mut self, look: bool, trouble: &mut Option<String>) -> bool {
        // Знакомый роутер искать не нужно. Не ответил или отказал — ищем: после перезагрузки у него бывает другой адрес.
        let Some(known) = lock(&self.opened).clone() else { return true };
        if self.whole && !known.is_empty() && known.iter().all(|o| self.again(o).is_ok()) {
            self.say(None, "", true, "");
            known.iter().for_each(|o| self.say(Some(&o.way), o.protocol, true, ""));
            if look {
                self.wan = self.wan_of(&known[0].way);
            }
            return true;
        }
        self.wan = None;
        let (gates, mut open) = (search(self.around.to, self.us, self.around.times.search, self.net), vec![]);
        self.whole = !gates.is_empty();
        for router in &gates {
            for p in self.protocols.clone() {
                let r = self.any(router, p);
                if lock(&self.opened).is_none() {
                    return true; // уже остановлены
                }
                self.say(Some(&Way::Upnp(router[0].clone())), p, r.is_ok(), r.as_ref().err().map_or("", |e| &e.why));
                self.whole &= r.is_ok();
                match r {
                    Ok(way) => {
                        open.push(p);
                        self.wan = self.wan.or_else(|| self.wan_of(&way));
                    }
                    Err(e) => *trouble = Some(format!("{p}: {}", e.why)),
                }
            }
        }
        // Чего не открыл UPnP, просим по NAT-PMP.
        let left: Vec<_> = self.protocols.iter().copied().filter(|p| !open.contains(p)).collect();
        let (mut second, mut heard) = (vec![], !gates.is_empty());
        if let Some(at) = (!left.is_empty()).then(|| (self.around.gate)(self.us)).flatten() {
            for &p in &left {
                let r = self.pmp(at, p);
                if lock(&self.opened).is_none() {
                    return true;
                }
                match r {
                    Ok(way) => {
                        heard = true;
                        self.say(Some(&way), p, true, "");
                        self.wan = self.wan.or_else(|| self.wan_of(&way));
                        second.push(p);
                    }
                    Err(e) if e.refused => {
                        heard = true;
                        self.say(Some(&Way::Pmp(at, Tongue::Pmp)), p, false, &e.why);
                        *trouble = Some(format!("{p}: {}", e.why));
                    }
                    Err(_) => break, // шлюз молчит: о втором протоколе не спрашиваем
                }
            }
        }
        self.say(None, "", heard, "");
        self.whole |= !left.is_empty() && second.len() == left.len();
        // Второй роутер мог перезагружаться, поэтому забываем не сразу, а до тех пор ищем.
        if let Some(v) = &mut *lock(&self.opened) {
            let seen = |o: &Opened| match &o.way {
                Way::Upnp(g) => gates.iter().any(|x| x[0].at.ip() == g.at.ip()),
                Way::Pmp(..) => second.contains(&o.protocol),
            };
            // Порт, открытый теперь по UPnP, шлюзу больше не продлеваем: его срок выйдет сам.
            v.retain(|o| matches!(o.way, Way::Upnp(_)) || !open.contains(&o.protocol));
            v.iter_mut().filter(|o| !seen(o)).for_each(|o| o.missed += 1);
            v.retain(|o| o.missed < GONE);
            self.whole &= v.iter().all(|o| o.missed == 0);
        }
        self.whole
    }

    /// Служб у роутера бывает две, работает одна. Есть роутеры, которые открывают порт только бессрочно.
    fn any(&self, router: &[Gate], protocol: &'static str) -> Result<Way, Miss> {
        let mut last = Miss::default();
        for g in router {
            let r = self.open(g, protocol, LEASE).or_else(|e| if e.refused { self.open(g, protocol, 0) } else { Err(e) });
            match r {
                Ok(()) => return Ok(Way::Upnp(g.clone())),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn open(&self, g: &Gate, protocol: &'static str, lease: u32) -> Result<(), Miss> {
        if lock(&self.opened).is_none() {
            return Err(Miss::lost("уже остановлены"));
        }
        change(g, self.us, protocol, self.port, Some(lease))?;
        self.put(Opened { way: Way::Upnp(g.clone()), protocol, lease, outer: self.port, missed: 0 });
        Ok(())
    }

    fn put(&self, new: Opened) {
        if let Some(v) = &mut *lock(&self.opened) {
            let same = |o: &Opened| matches!(o.way, Way::Upnp(_)) == matches!(new.way, Way::Upnp(_));
            v.retain(|o| (o.way.ip(), o.protocol) != (new.way.ip(), new.protocol) || !same(o));
            return v.push(new);
        }
        close(&new.way, self.us, new.protocol, self.port, self.id); // пока открывали, нас остановили
    }

    /// Продлить то, что уже открыто.
    fn again(&mut self, o: &Opened) -> Result<(), Miss> {
        match &o.way {
            Way::Upnp(g) => self.open(g, o.protocol, o.lease),
            Way::Pmp(at, _) => self.pmp(*at, o.protocol).map(drop),
        }
    }

    /// То же по NAT-PMP или PCP: каким из них шлюз владеет, узнаём по ответу.
    fn pmp(&mut self, at: SocketAddr, protocol: &'static str) -> Result<Way, Miss> {
        let Some(have) = lock(&self.opened).clone() else { return Err(Miss::lost("уже остановлены")) };
        let mut have: Vec<_> = have.into_iter().filter(|o| matches!(o.way, Way::Pmp(a, _) if a == at)).collect();
        // Просим порт, который шлюз уже дал: на прежний он каждый раз отвечал бы новым. Второму протоколу — такой же, как первому.
        have.sort_by_key(|o| o.protocol != protocol);
        let outer = have.first().map_or(self.port, |o| o.outer);
        let mut tongues = [Tongue::Pmp, Tongue::Pcp(nonce())];
        if matches!(have.first(), Some(Opened { way: Way::Pmp(_, Tongue::Pcp(_)), .. })) {
            tongues.reverse();
        }
        let (want, mut last) = (Want { udp: protocol == "UDP", inner: self.port, outer, lease: LEASE }, Miss::default());
        for t in tongues {
            match natpmp::map(self.us, at, t, want) {
                Ok(g) => {
                    let way = Way::Pmp(at, t);
                    self.wan = g.wan.or(self.wan);
                    self.put(Opened { way: way.clone(), protocol, lease: g.lease, outer: g.port, missed: 0 });
                    return Ok(way);
                }
                Err(e) if e.refused => return Err(e),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// Под каким адресом роутер виден снаружи. PCP говорит это вместе с портом, спрашивать отдельно не о чем.
    fn wan_of(&self, w: &Way) -> Option<Ipv4Addr> {
        match w {
            Way::Upnp(g) => {
                let b = soap(g, "GetExternalIPAddress", "").ok()?;
                tag(&String::from_utf8_lossy(&b), "NewExternalIPAddress")?.parse().ok().filter(|ip: &Ipv4Addr| !ip.is_unspecified())
            }
            Way::Pmp(at, Tongue::Pmp) => natpmp::wan(self.us, *at),
            Way::Pmp(..) => self.wan,
        }
    }

    /// Роутер открыл порт или отказал; без него — ответил ли хоть кто-нибудь.
    fn say(&mut self, way: Option<&Way>, protocol: &'static str, ok: bool, why: &str) {
        let (port, ip, name) = (self.port, way.map(Way::ip), way.map_or("", Way::name));
        let was = self.said.iter().position(|s| (s.0, s.1) == (ip, protocol)).map(|i| self.said.swap_remove(i).2);
        self.said.push((ip, protocol, ok));
        match ip {
            _ if was == Some(ok) => {}
            None if ok => {}
            None => {
                self.said.retain(|s| s.0.is_none()); // вернётся — скажем и об этом
                crate::log!("роутер не ответил ни по UPnP, ни по NAT-PMP, порт {port} сам не откроется; буду пробовать ещё")
            }
            Some(ip) if ok => {
                let v = lock(&self.opened);
                let outer = v.iter().flatten().find(|o| (o.way.ip(), o.protocol) == (ip, protocol)).map_or(port, |o| o.outer);
                let other = if outer == port { String::new() } else { format!(", снаружи он {outer}") };
                crate::log!("{name}: роутер {ip} открыл порт {port} {protocol}{other}")
            }
            Some(ip) => crate::log!("{name}: роутер {ip} не открыл порт {port} {protocol}: {why}"),
        }
    }
}

impl Drop for Upnp {
    fn drop(&mut self) {
        let Some(v) = lock(&self.opened).take().filter(|v| !v.is_empty()) else { return };
        let (us, port, id, (tx, rx)) = (self.us, self.port, self.id, channel::<()>());
        // Каждый в своём потоке: пропавший роутер не должен задерживать просьбу к живому.
        for o in v {
            let tx = tx.clone();
            find::spawn("upnp", move || {
                close(&o.way, us, o.protocol, port, id);
                drop(tx);
            });
        }
        drop(tx);
        let _ = rx.recv_timeout(Duration::from_secs(3)); // роутер завис — остановка его не ждёт
    }
}

/// Роутеры домашней сети и их службы. Ищем с адреса `us`: если для пиров назначен адрес VPN, домашний роутер ни при чём, и порт
/// просим у шлюза VPN по NAT-PMP.
fn search(to: SocketAddr, us: Ipv4Addr, wait: Duration, net: Net) -> Vec<Vec<Gate>> {
    let Ok(s) = UdpSocket::bind((us, 0)) else { return vec![] };
    for v in 1..=2 {
        let ask = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\n\
             ST: urn:schemas-upnp-org:device:InternetGatewayDevice:{v}\r\n\r\n"
        );
        let _ = s.send_to(ask.as_bytes(), to);
    }
    let (till, mut b) = (Instant::now() + wait, [0; 2048]);
    let mut seen: Vec<(IpAddr, String)> = vec![];
    while let Some(left) = till.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
        let _ = s.set_read_timeout(Some(left));
        let Ok((n, from)) = s.recv_from(&mut b) else { continue };
        let text = String::from_utf8_lossy(&b[..n]);
        if let Some(l) = find::field(&text, "location").filter(|_| seen.len() < 8 && find::home(from.ip()))
            && !seen.iter().any(|x| x.0 == from.ip())
        {
            seen.push((from.ip(), l.to_string()));
        }
    }
    seen.iter().map(|(ip, l)| services(*ip, l, net)).filter(|v| !v.is_empty()).collect()
}

/// Службы из описания роутера `ip`, которое лежит по адресу `url`.
fn services(ip: IpAddr, url: &str, net: Net) -> Vec<Gate> {
    let Some((at, path)) = place(ip, url).filter(|p| net.allowed(&p.0)) else { return vec![] };
    let ask = format!("GET {path} HTTP/1.1\r\nHost: {at}\r\nConnection: close\r\n\r\n");
    let Ok(b) = talk(at, &ask) else { return vec![] };
    let text = String::from_utf8_lossy(&b);
    let mut out = vec![];
    for s in text.split("<service>").skip(1).take(100) {
        let s = s.split("</service>").next().unwrap_or("");
        let (Some(kind), Some(to)) = (tag(s, "serviceType"), tag(s, "controlURL")) else { continue };
        let known = ["WANIPConnection:", "WANPPPConnection:"].iter().any(|k| kind.contains(k));
        let clean = kind.bytes().all(|b| b.is_ascii_alphanumeric() || b":-._".contains(&b));
        let to = match place(ip, to) {
            Some(p) => p,
            None if to.contains("://") => continue,
            None => (at, format!("/{}", to.trim_start_matches('/'))),
        };
        if known && clean && proper(&to.1) && net.allowed(&to.0) {
            out.push(Gate { at: to.0, path: to.1, kind: kind.into() });
        }
    }
    out
}

/// Адрес и путь из `http://адрес:порт/путь`, если это тот самый роутер.
fn place(ip: IpAddr, url: &str) -> Option<(SocketAddr, String)> {
    let rest = url.strip_prefix("http://")?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let at = host.parse().or_else(|_| host.parse().map(|ip| SocketAddr::new(ip, 80))).ok()?;
    (at.ip() == ip && proper(path)).then(|| (at, format!("/{path}")))
}

/// Пробел или перевод строки в пути дописал бы в запрос чужое.
fn proper(path: &str) -> bool {
    path.bytes().all(|b| b > b' ' && b != 0x7f)
}

fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let from = s.find(&format!("<{name}>"))? + name.len() + 2;
    s[from..].split('<').next().map(str::trim)
}

fn talk(at: SocketAddr, ask: &str) -> Result<Vec<u8>, Miss> {
    let c = TcpStream::connect_timeout(&at, Duration::from_secs(2)).map_err(Miss::lost)?;
    let wait = Wait { till: Instant::now() + Duration::from_secs(5), silence: Duration::from_secs(3) };
    let c = Timed::over(c, wait).map_err(Miss::lost)?;
    match find::answer(c, ask, 1 << 20, false) {
        Ok(find::Answer::Body(b)) => Ok(b),
        Err(find::Fail::Status(_)) => Err(Miss {
            refused: true, why: "отказ; порт может быть занят другим устройством".into()
        }),
        _ => Err(Miss::lost("роутер не ответил")),
    }
}

/// Открыть порт на `lease` секунд (0 — бессрочно) или закрыть.
fn change(g: &Gate, us: Ipv4Addr, protocol: &str, port: u16, lease: Option<u32>) -> Result<(), Miss> {
    let us = UdpSocket::bind((us, 0)).and_then(|s| s.connect(g.at).and_then(|_| s.local_addr()));
    let us = us.map_err(Miss::lost)?.ip();
    let (verb, more) = if let Some(lease) = lease {
        let more = format!(
            "<NewInternalPort>{port}</NewInternalPort><NewInternalClient>{us}</NewInternalClient><NewEnabled>1</NewEnabled>\
             <NewPortMappingDescription>{NAME}</NewPortMappingDescription><NewLeaseDuration>{lease}</NewLeaseDuration>"
        );
        ("AddPortMapping", more)
    } else {
        ("DeletePortMapping", String::new())
    };
    let more =
        format!("<NewRemoteHost></NewRemoteHost><NewExternalPort>{port}</NewExternalPort><NewProtocol>{protocol}</NewProtocol>{more}");
    soap(g, verb, &more).map(drop)
}

/// Просьба `verb` к службе роутера; `more` — её поля.
fn soap(g: &Gate, verb: &str, more: &str) -> Result<Vec<u8>, Miss> {
    let Gate { at, path, kind } = g;
    let body = format!(
        "<?xml version=\"1.0\"?>\r\n<s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\"><s:Body><u:{verb} xmlns:u=\"{kind}\">{more}\
         </u:{verb}></s:Body></s:Envelope>\r\n"
    );
    let ask = format!(
        "POST {path} HTTP/1.1\r\nHost: {at}\r\nContent-Type: text/xml; charset=\"utf-8\"\r\nSOAPAction: \"{kind}#{verb}\"\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    talk(*at, &ask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const ANY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;
    const NET: Net = Net { own_port: 1, v6: false };

    /// Роутер: описание и ответы на просьбы. Возвращает свой адрес и всё, что у него спросили.
    fn router(services: &str, answers: usize) -> (SocketAddr, std::thread::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind((HERE, 0)).unwrap();
        let at = l.local_addr().unwrap();
        let xml = format!("<root><serviceList>{services}</serviceList></root>");
        let t = std::thread::spawn(move || {
            let one = |_| {
                let (mut c, mut b, mut all) = (l.accept().unwrap().0, [0; 4000], vec![]);
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                loop {
                    let n = c.read(&mut b).unwrap();
                    all.extend_from_slice(&b[..n]);
                    if all.starts_with(b"GET") && all.ends_with(b"\r\n\r\n") || all.ends_with(b"Envelope>\r\n") {
                        break;
                    }
                }
                let ok = !all.windows(6).any(|w| w == b"/wrong");
                let head = if ok { "200 OK" } else { "500 Internal Server Error" };
                write!(c, "HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{xml}", xml.len()).unwrap();
                String::from_utf8(all).unwrap()
            };
            (0..answers).map(one).collect()
        });
        (at, t)
    }

    fn service(kind: &str, url: &str) -> String {
        format!("<service><serviceType>urn:schemas-upnp-org:service:{kind}</serviceType><controlURL>{url}</controlURL></service>")
    }

    #[test]
    fn port_opens_and_closes() {
        let (at, t) = router(&[service("Layer3Forwarding:1", "/l3"), service("WANIPConnection:1", "ctl/ip")].concat(), 3);
        let udp = UdpSocket::bind((HERE, 0)).unwrap();
        let to = udp.local_addr().unwrap();
        let answer = std::thread::spawn(move || {
            let mut b = [0; 1000];
            let (n, from) = udp.recv_from(&mut b).unwrap();
            assert!(b[..n].starts_with(b"M-SEARCH * HTTP/1.1\r\n"));
            udp.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: http://{at}/desc.xml\r\n\r\n").as_bytes(), from).unwrap();
        });
        let found = search(to, Ipv4Addr::UNSPECIFIED, Duration::from_millis(500), NET);
        answer.join().unwrap();
        let g = Gate { at, path: "/ctl/ip".into(), kind: "urn:schemas-upnp-org:service:WANIPConnection:1".into() };
        assert_eq!(found, [[g.clone()]]);
        change(&g, ANY, "UDP", 5000, Some(60)).unwrap();
        change(&g, ANY, "UDP", 5000, None).unwrap();
        let asked = t.join().unwrap();
        assert!(asked[0].starts_with("GET /desc.xml HTTP/1.1\r\n"));
        for part in [
            "POST /ctl/ip ",
            "WANIPConnection:1#AddPortMapping\"",
            "<NewExternalPort>5000<",
            "<NewProtocol>UDP<",
            "<NewInternalClient>127.0.0.1<",
            "<NewLeaseDuration>60<",
        ] {
            assert!(asked[1].contains(part), "{part}: {}", asked[1]);
        }
        assert!(asked[2].contains("#DeletePortMapping\"") && !asked[2].contains("NewInternalClient"));
    }

    #[test]
    fn refusal_is_an_error() {
        let (at, t) = router("", 1);
        let g = Gate { at, path: "/wrong".into(), kind: "x".into() };
        assert!(change(&g, ANY, "TCP", 1, Some(0)).is_err());
        t.join().unwrap();
    }

    /// Ответить может кто угодно в сети: посылать нас к другим устройствам и дописывать запрос ему нельзя.
    #[test]
    fn liar_cannot_send_us_elsewhere() {
        for url in [
            "http://192.168.1.1/a",
            "https://127.0.0.1/a",
            "http://127.0.0.1:80/a b",
            "http://127.0.0.1:80/a\r\nX: y",
            "http://router/a",
            "file:///a",
            "",
        ] {
            assert_eq!(place(HERE, url), None, "{url}");
        }
        assert_eq!(place(HERE, "http://127.0.0.1/a?b"), Some(("127.0.0.1:80".parse().unwrap(), "/a?b".into())));
        let bad = [
            service("WANIPConnection:1", "http://192.168.1.1/reboot"),
            service("WANIPConnection:1", "/a b"),
            service("WANIPConnection:1\"\r\nX: y", "/a"),
            service("Other:1", "/a"),
            "<service><serviceType>WANIPConnection:1".into(),
        ];
        let (at, t) = router(&bad.concat(), 1);
        assert_eq!(services(HERE, &format!("http://{at}/"), NET), []);
        t.join().unwrap();
        assert_eq!(services(HERE, "http://127.0.0.1:5/", Net { own_port: 5, v6: false }), [], "это мы сами");
    }

    /// Домашний роутер, который можно перезагрузить: правила он при этом забывает, адрес описания меняется.
    #[derive(Default)]
    struct Fake {
        at: Option<SocketAddr>,
        /// Протокол и срок, на который порт открыт.
        rules: Vec<(String, String)>,
        asked: usize,
        only_forever: bool,
        /// Для этих протоколов порт занят.
        busy: &'static [&'static str],
    }

    type Home = Arc<Mutex<Fake>>;

    /// Возвращает роутер и адрес, на котором он ждёт вопроса «кто здесь роутер».
    fn home(f: Fake) -> (Home, SocketAddr) {
        let (h, udp) = (Arc::new(Mutex::new(f)), UdpSocket::bind((HERE, 0)).unwrap());
        let (to, own) = (udp.local_addr().unwrap(), h.clone());
        std::thread::spawn(move || {
            let mut b = [0; 1000];
            while let Ok((_, from)) = udp.recv_from(&mut b) {
                if let Some(at) = lock(&own).at {
                    let _ = udp.send_to(format!("HTTP/1.1 200 OK\r\nLOCATION: http://{at}/d\r\n\r\n").as_bytes(), from);
                }
            }
        });
        (h, to)
    }

    fn turn_on(h: &Home) {
        let l = TcpListener::bind((HERE, 0)).unwrap();
        let at = l.local_addr().unwrap();
        l.set_nonblocking(true).unwrap();
        lock(h).at = Some(at);
        let h = h.clone();
        std::thread::spawn(move || {
            while lock(&h).at == Some(at) {
                let Ok((mut c, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                c.set_nonblocking(false).unwrap();
                let _ = c.set_read_timeout(Some(Duration::from_secs(5)));
                let (mut b, mut all) = ([0; 4000], vec![]);
                while !(all.starts_with(b"GET") && all.ends_with(b"\r\n\r\n") || all.ends_with(b"Envelope>\r\n")) {
                    match c.read(&mut b) {
                        Ok(n) if n > 0 => all.extend_from_slice(&b[..n]),
                        _ => break,
                    }
                }
                let ask = String::from_utf8(all).unwrap();
                let (mut f, get) = (lock(&h), |name| tag(&ask, name).unwrap_or("").to_string());
                let (kind, term) = (get("NewProtocol"), get("NewLeaseDuration"));
                let mut head = "200 OK";
                if ask.contains("#AddPortMapping") {
                    f.asked += 1;
                    if f.busy.contains(&&kind[..]) || f.only_forever && term != "0" {
                        head = "500 Internal Server Error";
                    } else {
                        f.rules.retain(|r| r.0 != kind);
                        f.rules.push((kind, term));
                    }
                } else if ask.contains("#DeletePortMapping") {
                    f.rules.retain(|r| r.0 != kind);
                }
                drop(f);
                let xml = service("WANIPConnection:1", "/ctl") + "<NewExternalIPAddress>100.64.1.2</NewExternalIPAddress>";
                let _ = write!(c, "HTTP/1.1 {head}\r\nContent-Length: {}\r\n\r\n{xml}", xml.len());
            }
        });
    }

    fn turn_off(h: &Home) {
        let mut f = lock(h);
        (f.at, f.rules) = (None, vec![]);
    }

    fn until(what: &str, h: &Home, f: impl Fn(&Fake) -> bool) {
        let t = Instant::now();
        while !f(&lock(h)) {
            assert!(t.elapsed() < Duration::from_secs(10), "не дождались: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const FAST: Times = Times {
        search: Duration::from_millis(150),
        renew: Duration::from_millis(400),
        retry: Duration::from_millis(50),
        least: Duration::from_millis(50),
    };

    fn around(to: SocketAddr, times: Times) -> Around {
        Around { to, times, gate: Box::new(|_| None), tell: Box::new(|_| ()), lost: Box::new(|| ()) }
    }

    fn both(f: &Fake) -> bool {
        f.rules.len() == 2
    }

    #[test]
    fn port_opens_again_after_the_router_restarts() {
        let (h, to) = home(Fake::default());
        // Сервер включился раньше роутера, как после отключения света.
        let u = Upnp::begin(around(to, FAST), ANY, 5000, NET, vec!["TCP", "UDP"]);
        std::thread::sleep(Duration::from_millis(300));
        turn_on(&h);
        until("роутер поднялся позже сервера", &h, both);
        assert!(lock(&h).rules.iter().all(|r| r.1 == "3600"), "на срок: после сбоя сервера порт закроется сам");
        turn_off(&h);
        std::thread::sleep(Duration::from_millis(600));
        turn_on(&h);
        until("роутер перезагрузился", &h, both);
        // Перезагрузка быстрее нашей проверки: связь не пропадала, а правил уже нет.
        lock(&h).rules.clear();
        until("правила пропали", &h, both);
        drop(u);
        assert!(lock(&h).rules.is_empty(), "остановились — порт закрыт");
        std::thread::sleep(2 * FAST.renew);
        assert!(lock(&h).rules.is_empty(), "после остановки больше не просим");
    }

    /// Просим редко, даже если роутер отказывает; срок ему не нравится — открываем бессрочно.
    #[test]
    fn router_is_not_flooded() {
        let (h, to) = home(Fake { only_forever: true, ..Fake::default() });
        turn_on(&h);
        let _u = Upnp::begin(around(to, FAST), ANY, 5001, NET, vec!["TCP", "UDP"]);
        until("бессрочно", &h, both);
        let t = Instant::now();
        until("продлили дважды", &h, |f| f.asked >= 8);
        std::thread::sleep(FAST.renew);
        let (asked, most) = (lock(&h).asked, 6 + 2 * t.elapsed().div_duration_f32(FAST.renew) as usize);
        assert!(asked <= most, "первый раз на срок и бессрочно, дальше сразу бессрочно: {asked} из {most}");
        let (h, to) = home(Fake { busy: &["TCP"], ..Fake::default() });
        turn_on(&h);
        let _v = Upnp::begin(around(to, FAST), ANY, 5002, NET, vec!["TCP"]);
        std::thread::sleep(Duration::from_millis(2500));
        assert!((4..=16).contains(&lock(&h).asked), "после отказа — всё реже: {}", lock(&h).asked);
        lock(&h).busy = &[];
        until("порт освободился", &h, |f| f.rules.len() == 1);
    }

    /// Один протокол открылся, второй нет: о втором не забываем.
    #[test]
    fn half_open_is_not_enough() {
        let (h, to) = home(Fake { busy: &["UDP"], ..Fake::default() });
        turn_on(&h);
        let _u = Upnp::begin(around(to, FAST), ANY, 5003, NET, vec!["TCP", "UDP"]);
        until("TCP открыт", &h, |f| f.rules.len() == 1 && f.asked > 6);
        lock(&h).busy = &[];
        until("UDP открыт", &h, both);
    }

    /// Настройки сменили: прежний закрывается, когда порт уже держит новый.
    #[test]
    fn late_goodbye_does_not_close_the_new_one() {
        let (h, to) = home(Fake::default());
        turn_on(&h);
        let slow = Times { renew: Duration::from_secs(60), ..FAST };
        let old = Upnp::begin(around(to, slow), ANY, 5004, NET, vec!["TCP", "UDP"]);
        until("открыт", &h, both);
        let new = Upnp::begin(around(to, slow), ANY, 5004, NET, vec!["TCP", "UDP"]);
        until("открыт ещё раз", &h, |f| f.asked == 4);
        drop(old);
        assert!(both(&lock(&h)));
        until("новый о порте знает", &h, |_| lock(&new.opened).as_ref().is_some_and(|v| v.len() == 2));
        drop(new);
        assert!(lock(&h).rules.is_empty());
    }

    /// Роутер без UPnP: порт открывает шлюз по NAT-PMP или PCP, сам выбирает номер и срок.
    #[test]
    fn gateway_opens_what_upnp_did_not() {
        use crate::natpmp::tests::{Fake as Gateway, gateway};
        for (pcp, port) in [(false, 5010), (true, 5011)] {
            let (g, at) = gateway(Gateway { pcp, port: 6000, lease: 1, ..Gateway::default() });
            let (h, to) = home(Fake::default()); // роутер выключен
            let (tx, told) = channel();
            let how = Around { gate: Box::new(move |_| Some(at)), tell: Box::new(move |p| tx.send(p).unwrap_or(())), ..around(to, FAST) };
            let u = Upnp::begin(how, ANY, port, NET, vec!["TCP", "UDP"]);
            assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(6000), "пирам называем порт шлюза");
            let (done, state) = u.check();
            let _ = done.recv_timeout(Duration::from_secs(10));
            let by = if pcp { "PCP" } else { "NAT-PMP" };
            assert!(matches!(&*lock(&state), Router::Open { by: b, wan: Some(_) } if *b == by), "{:?}", lock(&state));
            let mut rules = lock(&g).rules.clone();
            rules.sort();
            assert_eq!(rules, [(false, port, 6000), (true, port, 6000)]);
            // Срок у шлюза секунда: продлеваем раньше и просим тот же порт, а не свой.
            std::thread::sleep(Duration::from_millis(1200));
            let asked = lock(&g).asked.clone();
            assert!(asked.len() >= 6 && asked[1..].iter().all(|p| *p == 6000), "{asked:?}");
            assert!(told.try_recv().is_err(), "порт не менялся, повторять нечего");
            // Шлюз пропал, роутер с UPnP появился: снаружи снова наш порт.
            lock(&g).off = true;
            turn_on(&h);
            until("UPnP вместо NAT-PMP", &h, both);
            assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(port));
            drop(u);
            assert!(lock(&h).rules.is_empty());
        }
    }

    #[test]
    fn stopped_gateway_forgets_the_port() {
        use crate::natpmp::tests::{Fake as Gateway, gateway};
        let (g, at) = gateway(Gateway::default());
        let (_h, to) = home(Fake::default());
        let how = Around { gate: Box::new(move |_| Some(at)), tell: Box::new(|_| panic!("порт тот же")), ..around(to, FAST) };
        let u = Upnp::begin(how, ANY, 5012, NET, vec!["TCP", "UDP"]);
        let (done, _) = u.check();
        let _ = done.recv_timeout(Duration::from_secs(10));
        assert_eq!(lock(&g).rules.len(), 2);
        drop(u);
        assert!(lock(&g).rules.is_empty());
    }

    /// UDP шлюз не даёт, срок TCP короткий: TCP продлеваем, а роутер ради этого заново не ищем.
    #[test]
    fn short_lease_does_not_repeat_the_search() {
        use crate::natpmp::tests::{Fake as Gateway, gateway};
        let (g, at) = gateway(Gateway { lease: 1, no_udp: true, ..Gateway::default() });
        let (_h, to) = home(Fake::default());
        let slow = Times { retry: Duration::from_secs(60), ..FAST };
        let how = Around { gate: Box::new(move |_| Some(at)), ..around(to, slow) };
        let u = Upnp::begin(how, ANY, 5014, NET, vec!["TCP", "UDP"]);
        std::thread::sleep(Duration::from_millis(2500));
        let f = lock(&g);
        assert!(f.asked.len() >= 4 && f.udp_asked == 1 && f.rules.len() == 1, "{:?}, UDP {}", f.asked, f.udp_asked);
        assert!(matches!(&*lock(&u.state), Router::Refused(why) if why.starts_with("UDP: ")));
        drop(f);
    }

    /// Кнопка «Проверить» спрашивает роутер заново, а не повторяет старое.
    #[test]
    fn check_sees_the_router_now() {
        let (h, to) = home(Fake { busy: &["UDP"], ..Fake::default() });
        let rare = Times { renew: Duration::from_secs(60), retry: Duration::from_secs(60), ..FAST };
        let (tx, gone) = channel();
        let how = Around { lost: Box::new(move || tx.send(()).unwrap_or(())), ..around(to, rare) };
        let u = Upnp::begin(how, ANY, 5013, NET, vec!["TCP", "UDP"]);
        let look = || {
            let (done, state) = u.check();
            assert_eq!(done.recv_timeout(Duration::from_secs(10)), Err(RecvTimeoutError::Disconnected));
            lock(&state).clone()
        };
        assert_eq!(look(), Router::Silent);
        turn_on(&h);
        assert!(matches!(look(), Router::Refused(why) if why.starts_with("UDP: ")));
        lock(&h).busy = &[];
        assert_eq!(look(), Router::Open { by: "UPnP", wan: Some([100, 64, 1, 2].into()) });
        turn_off(&h);
        assert_eq!(gone.try_iter().count(), 0);
        assert_eq!(look(), Router::Silent, "UPnP на роутере выключили");
        assert_eq!(gone.try_iter().count(), 1, "прежние подключения о порте больше не говорят");
    }
}
