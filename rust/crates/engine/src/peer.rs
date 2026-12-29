//! Один пир: рукопожатие, шифрование, разбор его сообщений и ответы на них.

use crate::cipher::{Cipher, Flow};
use crate::disk::{Ask, Block, Buf, Shared, lock};
use crate::find;
use crate::mse::{Mse, MseOut, Step, Want};
use crate::pick::{BLOCK, Pick, Piece, Req, bit};
use crate::proxy::Knock;
use crate::rules::{MAX_QUEUE, Queue, Recent, SEC, Speed};
use crate::torrent::{self, get, int, text};
use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use ts_sys::net::Socket;

const PROTO: &[u8; 20] = b"\x13BitTorrent protocol";
pub const META: usize = 16384;
const PEX_ID: u8 = 1;
const META_ID: u8 = 2;
/// Столько номеров кусков пир может назвать до того, как мы узнаем описание раздачи.
const EARLY: usize = 1 << 16;

pub enum Via {
    Tcp(Socket),
    Utp(usize),
}

#[expect(clippy::large_enum_variant, reason = "пиров десятки, а не тысячи")]
pub enum Stage {
    Connecting,
    /// Прокси соединяет нас с пиром.
    Proxy(Knock, Vec<u8>),
    /// Шифрованное начало; звоним мы.
    Crypt(MseOut, Vec<u8>),
    Hello(Vec<u8>),
    Talk,
}

/// Блок, который сейчас принимается: буфер, кусок, начало, заполнено.
struct Incoming {
    buf: Buf,
    piece: usize,
    begin: usize,
    at: usize,
}

/// Столько ждём хоть одного блока, потом снимаем все просьбы и просим заново: иначе пир, забывший четыре
/// просьбы, не получил бы новых никогда.
const IGNORES: u64 = if cfg!(test) { 2 * SEC } else { 20 * SEC };
/// Признак Fast Extension (BEP 6) в рукопожатии: «есть всё» и «нет ничего» одним сообщением и отказ вместо молчания.
const FAST: u8 = 4;
/// Столько блоков без спроса прощаем, потом отключаем.
const JUNK: usize = 64;
/// Столько снятых просьб помним: больше четырёх очередей за `IGNORES` снимают только у того, кто запрещает по кругу.
const DROPPED: usize = 4 * MAX_QUEUE;
/// Разрешал качать столько, а мы не просили — запрет считаем новым; меньше — это всё тот же запрет.
const OPEN: u64 = 5 * SEC;
/// Столько раз подряд запретил, ничего не дав, — вперёд ему больше не просим.
const EMPTY: u32 = 3;

pub struct Peer {
    pub via: Via,
    pub addr: SocketAddr,
    pub serial: u64,
    pub born: u64,
    /// Звонили мы.
    pub call: bool,
    /// Начинаем без шифра.
    pub plain: bool,
    knock: Option<Knock>,
    /// Второе соединение с тем же адресом: его смерть не неудача.
    pub quiet: bool,
    /// Рукопожатие было.
    pub reached: bool,
    pub id: [u8; 20],
    /// Когда мы ему последний раз что-то говорили.
    pub said: u64,
    /// Когда от него последний раз что-то пришло.
    pub heard: u64,
    /// С какого времени проверяем, жива ли дорога к нему; 0 — не проверяем.
    pub probed: u64,
    /// Дорога к нему пропала: наше до него не доходит.
    pub lost: bool,
    pub stage: Stage,
    /// Поздоровался, но место ещё не дали.
    pub fresh: bool,
    pub seated: bool,
    pub joined: u64,
    pub trial: bool,
    pub out: Vec<u8>,
    /// Сколько из отданного на отправку ещё не ушло или не подтверждено.
    pub behind: usize,
    pub dirty: bool,
    pub dead: bool,
    /// Когда последний раз слушали его о других пирах.
    pex_at: u64,
    rx: Option<Flow>,
    tx: Option<Flow>,
    // расширения: как он назвал сообщения с описанием
    pub meta_id: u8,
    pub meta_size: usize,
    /// Сколько частей описания просили и не получили; до какого времени не просим; сколько раз он подвёл.
    pub meta_asks: u32,
    pub meta_rest: u64,
    pub meta_fails: u32,
    pub reqq: usize,
    pub client: String,
    port: u16,
    /// Понимает отказы (BEP 6): каждой его просьбе нужен блок или отказ.
    fast: bool,
    /// Снятые просьбы, на которые он ещё не ответил, и когда их сняли: отказ на отмену не должен снять повторную.
    dropped: VecDeque<(Req, u64)>,
    /// Куски, в которых он отказал, и когда: пока не просим.
    away: Vec<(u32, u64)>,
    /// Когда мы последний раз отказали в куске, который обещали, а потом вытеснили.
    denied: u64,
    // какие куски есть, пока сами не знаем, сколько их
    raw: Vec<u8>,
    all: bool,
    haves: Vec<u32>,
    // отдача
    pub likes: bool,
    pub open: bool,
    pub asks: VecDeque<Ask>,
    pub reading: usize,
    pub gave: u64,
    pub sent: Recent,
    // разбор сообщений
    head: [u8; 13],
    nhead: usize,
    left: usize, // осталось тела
    body: Vec<u8>,
    cur: Option<Incoming>,
    // что знаем о пире
    pub have: Vec<u64>,
    pub some: bool,
    pub choked: bool,
    pub choked_at: u64,
    /// Когда разрешил качать и сколько прошеных блоков дал к тому времени.
    opened: (u64, u64),
    came: u64,
    /// Сколько раз подряд разрешил и запретил, ничего не дав.
    empty: u32,
    pub queue: VecDeque<Req>,
    /// Столько просьб в начале очереди он обошёл: прислал то, что просили позже. Может, их он и забыл.
    pub skipped: usize,
    /// Сколько снятых запросов ещё может прийти блоками и сколько блоков пришло совсем без спроса.
    late: usize,
    junk: usize,
    /// Что из снятого отняли у медленного (`trim`): ещё может прийти, и если нужно — берём. Нет, если с тех пор
    /// кусок забыли или он не сошёлся.
    taken: Vec<(Req, bool)>,
    pub useful: u64,
    pub wasted: u64,
    pub recent: Recent,
    /// Когда последний раз просили блоки.
    asked: u64,
    pub plan: Queue,
    /// Просим снова, когда в очереди осталось столько.
    pub low: usize,
    pub speed: Speed,
    /// Скорость за `urgent.window`, если оно не обычное.
    pub quick: Option<Recent>,
}

/// Описание раздачи по частям от пиров (BEP 9). На каждый названный размер — своя сборка: лжец не мешает честным.
pub struct Draft {
    pub size: usize,
    pub parts: Vec<Option<Vec<u8>>>,
    /// Когда и кого просили: часть, которую не просили, не берём.
    pub asked: Vec<(u64, u64)>,
    /// Когда пришла последняя часть.
    pub moved: u64,
    /// Когда начали собирать.
    pub began: u64,
    /// Сложилось не то — кто-то из них врёт: берём всё у одного пира, по очереди у каждого.
    pub only: Option<u64>,
}

impl Draft {
    pub fn new(size: usize, only: Option<u64>, now: u64) -> Draft {
        let n = size.div_ceil(META);
        Draft { size, parts: vec![None; n], asked: vec![(0, 0); n], moved: now, began: now, only }
    }
}

/// Общее для всех пиров раздачи, кроме самих соединений.
pub struct Core {
    pub sh: Arc<Shared>,
    pub ih: [u8; 20],
    pub me: [u8; 20],
    pub port: u16,
    /// Внешние адреса из настроек: называем их пирам.
    pub public: Vec<IpAddr>,
    pub pex: bool,
    /// Наш узел DHT работает: говорим об этом пирам.
    pub dht: bool,
    /// Узлы DHT, которые назвали пиры.
    pub nodes: Vec<SocketAddr>,
    /// Только шифрованные подключения.
    pub encrypt: bool,
    pub cipher: Cipher,
    pub found: Vec<SocketAddr>,
    /// Собираем описание раздачи; `None` — оно уже есть.
    pub meta: Option<Vec<Draft>>,
    pub pick: Pick,
    pub pool: Vec<Buf>,
    pub done: Vec<Block>,
    pub urgent: bool,
    pub cancel: Vec<Req>,
    /// Отдают многие, но все медленно: `seats::crawling`.
    pub crawl: bool,
    /// Столько запросов снято: лимит скорости они не истратили.
    pub refund: i64,
    pub now: u64,
    pub useful: u64,
    pub wasted: u64,
    pub blocks: u64,
}

impl Core {
    fn greeting(&self) -> Vec<u8> {
        [&PROTO[..], &[0, 0, 0, 0, 0, 0x10, 0, FAST | self.dht as u8], &self.ih, &self.me].concat()
    }

    /// Рукопожатие расширений (BEP 10).
    fn extended(&self) -> Vec<u8> {
        let pex = if self.pex && !self.sh.private { format!("6:ut_pexi{PEX_ID}e") } else { String::new() };
        let size = if self.sh.info.is_empty() { String::new() } else { format!("13:metadata_sizei{}e", self.sh.info.len()) };
        let v = find::CLIENT;
        let mut d = b"d".to_vec();
        for ip in &self.public {
            match ip {
                IpAddr::V4(ip) => d.extend([&b"4:ipv44:"[..], &ip.octets()].concat()),
                IpAddr::V6(ip) => d.extend([&b"4:ipv616:"[..], &ip.octets()].concat()),
            }
        }
        d.extend(format!("1:md11:ut_metadatai{META_ID}e{pex}e{size}1:pi{}e4:reqqi{MAX_QUEUE}e1:v{}:{v}e", self.port, v.len()).bytes());
        ext(0, &d)
    }

    fn buf(&mut self) -> Buf {
        if self.pool.is_empty() {
            std::mem::swap(&mut self.pool, &mut lock(&self.sh.pool));
        }
        self.pool.pop().unwrap_or_else(|| Box::new([0; BLOCK]))
    }
}

pub fn ext(id: u8, d: &[u8]) -> Vec<u8> {
    [&(d.len() as u32 + 2).to_be_bytes()[..], &[20, id], d].concat()
}

/// Просьба части `k` описания.
pub fn ask_meta(k: usize) -> Vec<u8> {
    format!("d8:msg_typei0e5:piecei{k}ee").into_bytes()
}

pub fn set_bit(v: &mut [u64], p: usize) {
    v[p / 64] |= 1 << (p % 64);
}

fn be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

impl Peer {
    fn new(via: Via, addr: SocketAddr, words: usize, now: u64, stage: Stage) -> Peer {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        Peer {
            via,
            addr,
            serial: SERIAL.fetch_add(1, Relaxed),
            born: now,
            call: false,
            plain: false,
            quiet: false,
            reached: false,
            id: [0; 20],
            said: now,
            heard: now,
            probed: 0,
            lost: false,
            stage,
            fresh: false,
            seated: false,
            joined: 0,
            trial: false,
            out: vec![],
            behind: 0,
            dirty: false,
            dead: false,
            pex_at: 0,
            rx: None,
            tx: None,
            meta_id: 0,
            meta_size: 0,
            meta_asks: 0,
            meta_rest: 0,
            meta_fails: 0,
            reqq: MAX_QUEUE,
            client: String::new(),
            port: 0,
            fast: false,
            dropped: VecDeque::new(),
            away: vec![],
            denied: 0,
            raw: vec![],
            all: false,
            haves: vec![],
            likes: false,
            open: false,
            asks: VecDeque::new(),
            reading: 0,
            gave: 0,
            sent: Recent::default(),
            head: [0; 13],
            nhead: 0,
            left: 0,
            body: vec![],
            cur: None,
            have: vec![0; words],
            some: false,
            choked: true,
            choked_at: 0,
            opened: (0, 0),
            came: 0,
            empty: 0,
            queue: VecDeque::new(),
            skipped: 0,
            useful: 0,
            knock: None,
            late: 0,
            junk: 0,
            taken: vec![],
            wasted: 0,
            recent: Recent::default(),
            asked: 0,
            plan: Queue::default(),
            low: 0,
            speed: Speed::default(),
            quick: None,
        }
    }

    /// `knock` — соединение ведёт к прокси, и сначала надо попросить его.
    pub fn calling(via: Via, addr: SocketAddr, words: usize, now: u64, plain: bool, knock: Option<Knock>) -> Peer {
        Peer { call: true, plain, knock, ..Peer::new(via, addr, words, now, Stage::Connecting) }
    }

    /// Гость назвал раздачу — дальше он её пир.
    pub fn guest(g: Guest, words: usize) -> Peer {
        Peer { rx: g.rx, tx: g.tx, out: g.out, dirty: true, ..Peer::new(g.via, g.addr, words, g.born, Stage::Hello(vec![])) }
    }

    /// Прокси не ответил или не пустил нас: пир тут ни при чём.
    pub fn no_proxy(&self) -> bool {
        self.knock.is_some() || matches!(&self.stage, Stage::Proxy(k, _) if k.alone())
    }

    pub fn ip(&self) -> IpAddr {
        self.addr.ip()
    }

    /// Порт, на котором пир ждёт звонков; 0 — неизвестен.
    pub fn listens(&self) -> u16 {
        if self.call { self.addr.port() } else { self.port }
    }

    pub fn encrypted(&self) -> bool {
        self.rx.is_some()
    }

    /// Соединение установлено, начинаем мы.
    pub fn connected(&mut self, cx: &Core) {
        self.born = cx.now; // срок рукопожатия — от соединения
        if let Some(mut k) = self.knock.take() {
            self.dead |= k.step(&mut vec![], &mut self.out).is_err();
            (self.stage, self.dirty) = (Stage::Proxy(k, vec![]), true);
            return;
        }
        if self.plain && !cx.encrypt {
            self.say(&cx.greeting());
            self.stage = Stage::Hello(vec![]);
        } else {
            self.stage = Stage::Crypt(MseOut::new(cx.encrypt, &mut self.out), vec![]);
            self.dirty = true;
        }
    }

    pub fn say(&mut self, m: &[u8]) {
        let i = self.out.len();
        self.out.extend_from_slice(m);
        if let Some(t) = &mut self.tx {
            t.apply(&mut self.out[i..]);
        }
        self.dirty = true;
    }

    pub fn ask(&mut self, id: u8, r: Req, cx: &Core) {
        let begin = r.block as usize * BLOCK;
        let len = BLOCK.min(cx.sh.size(r.piece as usize) as usize - begin);
        let mut m = [0u8; 17];
        m[3] = 13;
        m[4] = id;
        m[5..9].copy_from_slice(&r.piece.to_be_bytes());
        m[9..13].copy_from_slice(&(begin as u32).to_be_bytes());
        m[13..].copy_from_slice(&(len as u32).to_be_bytes());
        self.say(&m);
    }

    /// Снять запрос номер `i`: он больше не нужен.
    pub fn cancel(&mut self, i: usize, cx: &mut Core) {
        if let Some(r) = self.queue.remove(i) {
            self.skipped -= (i < self.skipped) as usize;
            cx.refund += 1;
            self.late += 1;
            self.forgo(r, cx.now);
            self.ask(8, r, cx);
            cx.pick.give_back(r);
        }
        if self.queue.is_empty() {
            self.speed.waiting(false, cx.now);
        }
    }

    pub fn feed(&mut self, d: &mut [u8], cx: &mut Core) {
        if self.dead {
            return;
        }
        (self.heard, self.probed) = (cx.now, 0);
        match &mut self.stage {
            Stage::Connecting => {}
            Stage::Proxy(k, inp) => {
                inp.extend_from_slice(d);
                match k.step(inp, &mut self.out) {
                    Ok(false) => self.dirty |= !self.out.is_empty(),
                    Ok(true) => {
                        let mut rest = std::mem::take(inp);
                        self.connected(cx);
                        self.feed(&mut rest, cx);
                    }
                    Err(_) => self.dead = true,
                }
            }
            Stage::Crypt(m, inp) => {
                inp.extend_from_slice(d);
                let n = self.out.len();
                match m.step(inp, &cx.ih, &cx.greeting(), &mut self.out) {
                    Step::More => {}
                    Step::Bad => self.dead = true,
                    Step::Done { rx, tx, used, .. } => {
                        let mut rest = inp.split_off(used);
                        (self.rx, self.tx) = (rx.map(Flow::new), tx.map(Flow::new));
                        if let Some(r) = &mut self.rx {
                            r.apply(&mut rest);
                        }
                        self.stage = Stage::Hello(vec![]);
                        self.hello(&rest, cx);
                    }
                }
                self.dirty |= self.out.len() > n;
            }
            Stage::Hello(_) => {
                if let Some(r) = &mut self.rx {
                    r.apply(d);
                }
                self.hello(d, cx);
            }
            Stage::Talk => {
                if let Some(r) = &mut self.rx {
                    r.apply(d);
                }
                self.talk(d, cx);
            }
        }
    }

    /// Рукопожатие BitTorrent; `d` уже расшифровано.
    pub fn hello(&mut self, d: &[u8], cx: &mut Core) {
        let Stage::Hello(b) = &mut self.stage else { return };
        b.extend_from_slice(d);
        if b.len() < 68 {
            return;
        }
        if b[..20] != PROTO[..] || b[28..48] != cx.ih {
            self.dead = true;
            return;
        }
        let rest = b.split_off(68);
        let (extended, node) = (b[25] & 0x10 != 0, b[27] & 1 != 0);
        self.fast = b[27] & FAST != 0;
        self.id.copy_from_slice(&b[48..68]);
        if self.id == cx.me {
            self.dead = true; // дозвонились сами себе
            return;
        }
        self.client = client(&self.id);
        self.stage = Stage::Talk;
        [&mut self.rx, &mut self.tx].into_iter().flatten().for_each(|f| f.join(&cx.cipher));
        (self.fresh, self.reached) = (true, true);
        if !self.call {
            self.say(&cx.greeting());
        }
        if extended {
            self.say(&cx.extended());
        }
        let done = cx.pick.pieces.iter().filter(|p| matches!(p, Piece::Done)).count();
        if self.fast && (done == 0 || done == cx.pick.pieces.len()) {
            self.say(&[0, 0, 0, 1, if done == 0 { 15 } else { 14 }]);
        } else if done > 0 {
            let n = cx.pick.pieces.len().div_ceil(8);
            let mut m = (n as u32 + 1).to_be_bytes().to_vec();
            m.push(5);
            m.resize(5 + n, 0);
            for (i, _) in cx.pick.pieces.iter().enumerate().filter(|(_, p)| matches!(p, Piece::Done)) {
                m[5 + i / 8] |= 128 >> (i % 8);
            }
            self.say(&m);
        }
        // Только после списка кусков: он обязан идти первым.
        if node && cx.dht {
            self.say(&[&[0, 0, 0, 3, 9][..], &cx.port.to_be_bytes()].concat());
        }
        self.talk(&rest, cx);
    }

    fn talk(&mut self, mut d: &[u8], cx: &mut Core) {
        while !d.is_empty() && !self.dead {
            if self.left > 0 {
                let n = self.left.min(d.len());
                match &mut self.cur {
                    Some(c) => {
                        c.buf[c.at..c.at + n].copy_from_slice(&d[..n]);
                        c.at += n;
                    }
                    None => self.body.extend_from_slice(&d[..n]),
                }
                d = &d[n..];
                self.left -= n;
                if self.left == 0 {
                    self.message(cx);
                }
                continue;
            }
            // заголовок: длина, тип, а у блока ещё кусок и начало
            let need = if self.nhead < 4 {
                4
            } else if self.head[..4] == [0; 4] {
                self.nhead = 0;
                continue;
            } else if self.nhead >= 5 && self.head[4] == 7 {
                13
            } else {
                5
            };
            if self.nhead < need {
                let n = (need - self.nhead).min(d.len());
                self.head[self.nhead..self.nhead + n].copy_from_slice(&d[..n]);
                self.nhead += n;
                d = &d[n..];
                if self.nhead < 5 || (self.head[4] == 7 && self.nhead < 13) {
                    continue;
                }
            }
            let len = be32(&self.head, 0) as usize;
            if len > 1 << 20 || (self.head[4] == 7 && (!(10..=BLOCK + 9).contains(&len))) {
                self.dead = true;
                return;
            }
            self.body.clear();
            if self.head[4] == 7 {
                let (p, begin) = (be32(&self.head, 5) as usize, be32(&self.head, 9) as usize);
                let size = if p < cx.pick.pieces.len() { cx.sh.size(p) as usize } else { 0 };
                if begin % BLOCK != 0 || begin >= size || len - 9 != (size - begin).min(BLOCK) {
                    self.dead = true;
                    return;
                }
                self.cur = Some(Incoming { buf: cx.buf(), piece: p, begin, at: 0 });
                self.left = len - 9;
            } else {
                self.left = len - 1;
            }
            if self.left == 0 {
                self.message(cx);
            }
        }
    }

    fn message(&mut self, cx: &mut Core) {
        self.nhead = 0;
        if let Some(c) = self.cur.take() {
            return self.block(c, cx);
        }
        match self.head[4] {
            0 => {
                if !self.choked {
                    let (at, came) = self.opened;
                    let gave = self.came > came;
                    // Мигнул и ничего не дал — срок идёт с прежнего запрета. Кого не просили, тот не виноват (№33).
                    if gave || self.asked < at && cx.now - at >= OPEN {
                        self.choked_at = cx.now;
                    }
                    self.empty = if gave || self.asked < at { 0 } else { self.empty + 1 };
                    if self.empty >= EMPTY {
                        self.plan.start = 0;
                    }
                }
                (self.choked, self.skipped) = (true, 0);
                for r in std::mem::take(&mut self.queue) {
                    cx.refund += 1;
                    self.late += 1;
                    self.forgo(r, cx.now);
                    cx.pick.give_back(r);
                }
                self.speed.waiting(false, cx.now);
            }
            1 => {
                if self.choked {
                    self.opened = (cx.now, self.came);
                }
                self.choked = false;
            }
            2 => self.likes = true,
            3 => self.likes = false,
            6 | 8 if self.body.len() == 12 => {
                let (piece, begin, len) = (be32(&self.body, 0), be32(&self.body, 4), be32(&self.body, 8));
                let a = Ask { peer: 0, serial: self.serial, piece, begin, len };
                if self.head[4] == 8 {
                    // Блок, который уже читается с диска, придёт сам.
                    if let Some(i) = self.asks.iter().position(|x| *x == a) {
                        self.asks.remove(i);
                        self.refuse(&a);
                    }
                } else if self.open
                    && self.asks.len() < MAX_QUEUE
                    && len > 0
                    && len <= 2 * BLOCK as u32
                    && matches!(cx.pick.pieces.get(piece as usize), Some(Piece::Done))
                    && begin as u64 + len as u64 <= cx.sh.size(piece as usize)
                {
                    self.asks.push_back(a);
                } else if !self.open
                    || !matches!(cx.pick.pieces.get(piece as usize), Some(Piece::Missing | Piece::Open(_) | Piece::Written(_)))
                {
                    self.refuse(&a);
                } else if cx.now - self.denied >= SEC {
                    // Кусок вытеснен, а пир о нём помнит и может просить снова на каждый отказ: отвечаем не чаще раза в секунду.
                    self.denied = cx.now;
                    self.refuse(&a);
                }
            }
            // Говорят это один раз: каждый повтор стоил бы обхода всех кусков, а потоку сети хватает и пяти байт.
            14 if self.body.is_empty() && !self.all => {
                self.all = true;
                if cx.meta.is_none() {
                    self.has_all(cx.pick.pieces.len());
                }
            }
            16 if self.body.len() == 12 => self.refused(cx),
            20 if !self.body.is_empty() => self.extension(cx),
            9 if self.body.len() == 2 && cx.dht && cx.nodes.len() < 100 => {
                cx.nodes.push((self.addr.ip(), u16::from_be_bytes([self.body[0], self.body[1]])).into());
            }
            4 if self.body.len() == 4 => {
                let p = be32(&self.body, 0) as usize;
                if cx.meta.is_some() {
                    if self.haves.len() < EARLY {
                        self.haves.push(p as u32);
                    }
                } else if p < cx.pick.pieces.len() {
                    set_bit(&mut self.have, p);
                    self.some = true;
                }
            }
            5 if cx.meta.is_some() => self.raw = std::mem::take(&mut self.body),
            5 => {
                let bits = std::mem::take(&mut self.body);
                self.has(&bits, cx.pick.pieces.len());
            }
            _ => {}
        }
    }

    /// Блока не будет. Кто отказов не понимает, тому молчим, как и раньше.
    pub fn refuse(&mut self, a: &Ask) {
        if self.fast {
            let n = [a.piece, a.begin, a.len].map(u32::to_be_bytes).concat();
            self.say(&[&[0, 0, 0, 13, 16], &n[..]].concat());
        }
    }

    /// Пир отказал: блок сразу просим у других. Качать он разрешает, а куска не даёт — значит, куска у него уже нет.
    fn refused(&mut self, cx: &mut Core) {
        let r = Req { piece: be32(&self.body, 0), block: be32(&self.body, 4) / BLOCK as u32 };
        if self.answered(r, cx.now) {
            // Ответ на отмену: снятый блок уже не придёт. Если его просят снова, та просьба в силе.
            self.late = self.late.saturating_sub(1);
            if !self.queue.contains(&r) {
                self.taken.retain(|t| t.0 != r);
            }
            return;
        }
        let Some(i) = self.queue.iter().position(|q| *q == r) else { return };
        self.queue.remove(i);
        self.skipped -= (i < self.skipped) as usize;
        cx.refund += 1;
        cx.pick.give_back(r);
        if !self.choked && bit(&self.have, r.piece as usize) {
            self.have[r.piece as usize / 64] &= !(1 << (r.piece % 64));
            self.away.push((r.piece, cx.now));
        }
        if self.queue.is_empty() {
            self.speed.waiting(false, cx.now);
        }
    }

    /// Просьбу сняли: ждём на неё блок или отказ.
    fn forgo(&mut self, r: Req, now: u64) {
        if self.fast {
            while self.dropped.len() >= DROPPED || self.dropped.front().is_some_and(|d| now - d.1 >= IGNORES) {
                self.dropped.pop_front();
            }
            self.dropped.push_back((r, now));
        }
    }

    /// Это ответ на просьбу, которую сняли.
    fn answered(&mut self, r: Req, now: u64) -> bool {
        let i = self.dropped.iter().position(|d| d.0 == r && now - d.1 < IGNORES);
        i.map(|i| self.dropped.remove(i)).is_some()
    }

    fn has_all(&mut self, count: usize) {
        self.has(&vec![255; count.div_ceil(8)], count);
    }

    fn has(&mut self, bits: &[u8], count: usize) {
        for p in (0..count.min(bits.len() * 8)).filter(|p| bits[p / 8] >> (7 - p % 8) & 1 == 1) {
            set_bit(&mut self.have, p);
            self.some = true;
        }
    }

    fn extension(&mut self, cx: &mut Core) {
        let b = std::mem::take(&mut self.body);
        let (id, d) = (b[0], &b[1..]);
        let num = |k: &str| get(d, k).and_then(int);
        match id {
            0 => {
                if let Some(m) = get(d, "m") {
                    self.meta_id = get(m, "ut_metadata").and_then(int).and_then(|v| v.try_into().ok()).unwrap_or(0);
                }
                let size = num("metadata_size").unwrap_or(0).min(16 << 20) as usize;
                if self.meta_size == 0 {
                    self.meta_size = size;
                } else if size != 0 && size != self.meta_size && cx.meta.is_some() {
                    // Описание одно, и размер у него один: называя новые, пир занимал бы место других.
                    (self.meta_fails, self.meta_rest) = (self.meta_fails + 1, cx.now + 30 * SEC);
                }
                self.reqq = num("reqq").unwrap_or(MAX_QUEUE as u64).clamp(1, MAX_QUEUE as u64) as usize;
                self.port = num("p").and_then(|v| v.try_into().ok()).unwrap_or(0);
                if let Some(v) = get(d, "v").and_then(text).filter(|v| !v.is_empty()) {
                    self.client = String::from_utf8_lossy(&v[..v.len().min(60)]).to_string();
                }
            }
            PEX_ID if cx.pex && !cx.sh.private && (self.pex_at == 0 || cx.now - self.pex_at > 30 * SEC) => {
                self.pex_at = cx.now;
                if cx.found.len() < 1000 {
                    let added = |k: &str| get(d, k).and_then(text).unwrap_or_default();
                    let honest = find::told_by(self.addr.ip(), &cx.public);
                    cx.found.extend(find::compact(added("added")).take(100).filter(&honest));
                    cx.found.extend(find::compact6(added("added6")).take(100).filter(&honest));
                }
            }
            META_ID => {
                let (Some(kind), Some(n)) = (num("msg_type"), num("piece")) else { return };
                let n = n as usize;
                if kind == 0 && self.meta_id != 0 {
                    if self.out.len() + self.behind >= 256 << 10 {
                        return;
                    }
                    let i = &cx.sh.info;
                    let part = i.get(n.saturating_mul(META)..).map(|x| &x[..x.len().min(META)]).filter(|x| !x.is_empty());
                    let m = match part {
                        Some(x) => [format!("d8:msg_typei1e5:piecei{n}e10:total_sizei{}ee", i.len()).as_bytes(), x].concat(),
                        None => format!("d8:msg_typei2e5:piecei{n}ee").into_bytes(),
                    };
                    self.say(&ext(self.meta_id, &m));
                } else if kind == 2 && cx.meta.is_some() && self.meta_asks > 0 {
                    // Отказал: просим у других, не дожидаясь срока.
                    (self.meta_asks, self.meta_fails, self.meta_rest) = (self.meta_asks - 1, self.meta_fails + 1, cx.now + 30 * SEC);
                } else if let (1, Some(all), Some(at)) = (kind, &mut cx.meta, torrent::first_len(d)) {
                    let data = &d[at..];
                    let Some(m) = all.iter_mut().find(|m| m.size == self.meta_size) else { return };
                    // Опоздавший ответ тоже годится: просили и его, а потом ещё кого-то.
                    let asked = self.meta_asks > 0 && m.only.is_none_or(|s| s == self.serial);
                    if asked && n < m.parts.len() && m.parts[n].is_none() && data.len() == META.min(m.size - n * META) {
                        (m.parts[n], m.moved) = (Some(data.to_vec()), cx.now);
                        self.meta_asks = self.meta_asks.saturating_sub(1);
                    }
                }
            }
            _ => {}
        }
    }

    /// Описание раздачи пришло: теперь понятно, что значили сведения о кусках.
    pub fn learn(&mut self, count: usize) {
        self.have = vec![0; count.div_ceil(64)];
        let (raw, haves) = (std::mem::take(&mut self.raw), std::mem::take(&mut self.haves));
        self.has(&raw, count);
        if self.all {
            self.has_all(count);
        }
        for p in haves.into_iter().map(|p| p as usize).filter(|p| *p < count) {
            set_bit(&mut self.have, p);
            self.some = true;
        }
    }

    fn block(&mut self, c: Incoming, cx: &mut Core) {
        let r = Req { piece: c.piece as u32, block: (c.begin / BLOCK) as u32 };
        self.answered(r, cx.now);
        let asked = self.queue.iter().position(|q| *q == r);
        if let Some(i) = asked {
            self.queue.remove(i);
            self.skipped = if i >= self.skipped { i } else { self.skipped - 1 };
            self.plan.on_chunk((r.piece, r.block), cx.now); // непрошеным очередь себе не увеличить
            self.came += 1;
        }
        self.recent.add(cx.now);
        if let Some(q) = &mut self.quick {
            q.add(cx.now);
        }
        self.speed.add(cx.now);
        if self.queue.is_empty() {
            self.speed.waiting(false, cx.now);
        }
        cx.blocks += 1;
        // Отнятое у медленного просили мы сами: оно не лишнее, даже если другой успел раньше.
        let taken = if asked.is_none() { self.taken.iter().position(|q| q.0 == r).map(|i| self.taken.swap_remove(i).1) } else { None };
        let welcome = taken == Some(true) && cx.pick.allows(r.piece, self.ip());
        if welcome {
            cx.pick.came_late(r);
        }
        let late = asked.is_none() && self.late > 0;
        if late {
            (self.late, cx.refund) = (self.late - 1, cx.refund - 1); // запрос сняли и вернули в предел, а блок уже был в пути
        }
        // Непрошеный блок мог бы попасть к плееру раньше проверки: не берём.
        let (new, more, full) =
            if asked.is_some() || welcome { cx.pick.got(c.piece, r.block as usize, self.ip()) } else { (false, false, false) };
        if !new {
            self.wasted += taken.is_none() as u64;
            cx.wasted += 1;
            if asked.is_none() && !late {
                // О таком не просили никогда: в предел не считаем, иначе чужой поток остановил бы закачку у всех.
                self.junk += 1;
                self.dead |= self.junk > JUNK;
            }
            cx.pool.push(c.buf);
            return;
        }
        self.useful += 1;
        if more {
            cx.cancel.push(r);
        }
        cx.useful += c.at as u64;
        cx.urgent |= full || cx.sh.wants(r.piece);
        cx.done.push(Block { piece: r.piece, block: r.block, len: c.at as u32, buf: c.buf });
    }

    /// Просит блоки очереди начиная с `from`.
    pub fn send_from(&mut self, from: usize, cx: &Core) {
        self.asked = cx.now;
        for i in from..self.queue.len() {
            let r = self.queue[i];
            self.plan.on_request((r.piece, r.block), i == 0, self.recent.last, cx.now);
            self.ask(6, r, cx);
        }
        self.speed.waiting(!self.queue.is_empty(), cx.now);
    }

    /// Просьбу номер `i` он обошёл, а больше просить не у кого: повторяем её. Вдруг не забыл — второй блок простим.
    pub fn repeat(&mut self, i: usize, cx: &Core) {
        if let Some(r) = self.queue.remove(i) {
            self.skipped -= (i < self.skipped) as usize;
            self.late += 1;
            self.queue.push_back(r);
            self.send_from(self.queue.len() - 1, cx);
        }
    }

    /// Через сколько секунд пир отдаст ещё один блок.
    pub fn eta(&mut self, now: u64) -> f64 {
        if self.stale(now) {
            return f64::INFINITY;
        }
        match self.quick.as_mut().unwrap_or(&mut self.recent).per_sec(now) {
            0.0 => f64::INFINITY,
            r => (self.queue.len() + 1) as f64 / r,
        }
    }

    /// Запросы у него есть, а блоков давно нет.
    pub fn stale(&self, now: u64) -> bool {
        !self.queue.is_empty() && now - self.recent.last > 700_000
    }

    /// Просьбы остались без ответа: так молчит тот, у кого обещанного куска уже нет, отказа в протоколе нет.
    /// Снимаем их; дальше он снова новичок, но просим у него понемногу, пока не ответит.
    pub fn ask_again(&mut self, cx: &mut Core) {
        // Отказ мог быть временным, а другого пира может и не быть.
        while let Some(&(p, _)) = self.away.first().filter(|a| cx.now - a.1 > IGNORES) {
            self.away.remove(0);
            set_bit(&mut self.have, p as usize);
        }
        let since = self.recent.last.max(self.asked);
        if !self.queue.is_empty() && cx.now - since > IGNORES {
            (0..self.queue.len()).rev().for_each(|i| self.cancel(i, cx));
            self.speed.mute.get_or_insert(since); // молчит с первой просьбы без ответа, а не с последней
            self.plan.start = 0;
        }
    }

    /// Плеер ждёт начала, а этот взял больше, чем скоро отдаст: лишнее попросим у других.
    pub fn trim(&mut self, cx: &mut Core) {
        let Some(keep) = self.plan.surplus(self.queue.len(), &self.speed, cx.now) else { return };
        while self.queue.len() > keep {
            // Сначала обойдённые: их он, может, и забыл.
            let i = if self.skipped > 0 { 0 } else { self.queue.len() - 1 };
            self.taken.push((self.queue[i], true));
            self.cancel(i, cx);
        }
    }

    /// Кусок забыли или он не сошёлся: отнятое из него больше не берём.
    pub fn unwelcome(&mut self, piece: usize) {
        self.taken.iter_mut().filter(|t| t.0.piece == piece as u32).for_each(|t| t.1 = false);
    }

    pub fn giving(&self) -> bool {
        self.seated && !self.dead && !self.choked
    }
}

/// Имя программы по номеру пира, если сам он его не назвал: `-qB5000-…` → `qB5000`.
fn client(id: &[u8; 20]) -> String {
    match id[0] == b'-' && id[7] == b'-' {
        true => String::from_utf8_lossy(&id[1..7]).to_string(),
        false => String::new(),
    }
}

/// Входящее соединение, которое ещё не сказало, какая раздача ему нужна.
pub struct Guest {
    pub via: Via,
    pub addr: SocketAddr,
    pub born: u64,
    pub out: Vec<u8>,
    inp: Vec<u8>,
    mse: Mse,
    rx: Option<Flow>,
    tx: Option<Flow>,
}

pub enum Greet {
    More,
    Bad,
    /// Раздача и всё, что пир сказал с начала рукопожатия, без шифра.
    Ready([u8; 20], Vec<u8>),
}

impl Guest {
    pub fn new(via: Via, addr: SocketAddr, now: u64) -> Guest {
        Guest { via, addr, born: now, out: vec![], inp: vec![], mse: Mse::new(), rx: None, tx: None }
    }

    pub fn feed(&mut self, d: &[u8], all: &[[u8; 20]], want: Want) -> Greet {
        self.inp.extend_from_slice(d);
        let n = self.inp.len().min(20);
        if self.inp[..n] == PROTO[..n] {
            if want == Want::Only && n == PROTO.len() {
                return Greet::Bad;
            }
            let Some(ih) = self.inp.get(28..48).and_then(|b| b.try_into().ok()) else { return Greet::More };
            return if all.contains(&ih) { Greet::Ready(ih, std::mem::take(&mut self.inp)) } else { Greet::Bad };
        }
        match self.mse.step(&self.inp, all, want, &mut self.out) {
            Step::More => Greet::More,
            Step::Bad => Greet::Bad,
            Step::Done { rx, tx, used, mut ia, ih } => {
                let mut rest = self.inp.split_off(used);
                (self.rx, self.tx) = (rx.map(Flow::new), tx.map(Flow::new));
                if let Some(r) = &mut self.rx {
                    r.apply(&mut rest);
                }
                ia.extend_from_slice(&rest);
                Greet::Ready(ih, ia)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Просьбы снимают и дают заново, а срок молчания идёт с первой: иначе минута из настроек не прошла бы никогда.
    #[test]
    fn silence_is_counted_from_the_first_request() {
        let (mut v, mut cx) = crate::seats::tests::stuck(4);
        let p = v[0].as_mut().unwrap();
        let (sec, r) = (1_000_000, p.queue[0]);
        p.recent = Recent::default();
        p.send_from(0, &cx);
        let began = cx.now;
        for i in 1..=3 {
            cx.now = began + i * (IGNORES + sec);
            p.ask_again(&mut cx);
            assert!(p.queue.is_empty());
            p.queue.push_back(r);
            p.send_from(0, &cx);
        }
        let silent = |after| p.speed.silent(after, cx.now);
        assert!(silent(3 * IGNORES) && !silent(3 * (IGNORES + sec)));
    }

    /// Просьбу сняли и повторили, а отказ пришёл на первую: вторая в силе, и её блок не лишний.
    #[test]
    fn a_refusal_answers_the_cancelled_request_first() {
        let (mut v, mut cx) = crate::seats::tests::stuck(4);
        let p = v[0].as_mut().unwrap();
        p.fast = true;
        let r = p.queue[0];
        let refuse = |p: &mut Peer, cx: &mut Core| {
            p.body = [r.piece, r.block * BLOCK as u32, BLOCK as u32].map(u32::to_be_bytes).concat();
            p.refused(cx);
        };
        p.cancel(0, &mut cx);
        assert!(cx.pick.hedged(r, cx.now));
        p.queue.push_front(r);
        refuse(p, &mut cx);
        assert_eq!((p.queue.front(), p.late), (Some(&r), 0));
        send(p, r, &mut cx);
        assert_eq!((p.useful, p.junk, p.wasted), (1, 0, 0));
        // Отказ на действующую просьбу: кусок у него не просим, но не навсегда.
        let r = p.queue[0];
        p.body = [r.piece, r.block * BLOCK as u32, BLOCK as u32].map(u32::to_be_bytes).concat();
        p.refused(&mut cx);
        assert!(!p.queue.contains(&r) && !bit(&p.have, r.piece as usize));
        cx.now += IGNORES + 1;
        p.ask_again(&mut cx);
        assert!(bit(&p.have, r.piece as usize));
    }

    /// Предел скорости платит за блок, просьбу о котором сняли в пути, но не за тот, о котором не просили.
    #[test]
    fn only_late_blocks_cost_the_limit() {
        let (mut v, mut cx) = crate::seats::tests::stuck(4);
        let p = v[1].as_mut().unwrap();
        let mut junk = |p: &mut Peer| {
            p.block(Incoming { buf: Box::new([0; BLOCK]), piece: 7, begin: 0, at: BLOCK }, &mut cx);
            (cx.refund, p.dead)
        };
        p.late = 1;
        assert_eq!(junk(p), (-1, false), "опоздавший");
        assert!((0..JUNK).all(|_| junk(p) == (-1, false)), "непрошеные");
        assert_eq!(junk(p), (-1, true), "слишком много непрошеных — уходит");
    }

    fn send(p: &mut Peer, r: Req, cx: &mut Core) {
        p.block(Incoming { buf: Box::new([0; BLOCK]), piece: r.piece as usize, begin: r.block as usize * BLOCK, at: BLOCK }, cx);
    }

    /// Медленный пир, у которого через 2 с отняли почти всё; пришло три блока из 32.
    fn trimmed(skipped: usize) -> (crate::seats::Peers, Core, Vec<Req>) {
        let (mut v, mut cx) = crate::seats::tests::stuck(80);
        let p = v[0].as_mut().unwrap();
        p.queue.truncate(32);
        (p.plan.start, p.speed, p.recent, p.skipped) = (32, Speed::default(), Recent::default(), skipped);
        p.speed.waiting(true, cx.now - 2 * SEC);
        for b in 0..3 {
            p.plan.on_chunk((9, b), cx.now);
            p.speed.add(cx.now);
        }
        let was: Vec<Req> = p.queue.iter().copied().collect();
        p.trim(&mut cx);
        (v, cx, was)
    }

    /// Пир не учёл отмену и прислал всё: нужное берём, а плохим он от этого не становится.
    #[test]
    fn blocks_taken_from_a_slow_peer_are_welcome() {
        let (mut v, mut cx, was) = trimmed(0);
        let p = v[0].as_mut().unwrap();
        assert_eq!((p.queue.len(), cx.refund), (3, 29));
        was[3..].iter().for_each(|r| send(p, *r, &mut cx));
        assert_eq!((p.useful, p.wasted, cx.done.len(), cx.refund, p.junk), (29, 0, 29, 0, 0));
        // Второй раз то же самое — уже непрошеное.
        send(p, was[5], &mut cx);
        assert_eq!((p.wasted, p.junk, cx.done.len()), (1, 1, 29));
    }

    /// То же, но другие успели раньше: блоки лишние, а менять пира всё равно не за что.
    #[test]
    fn late_blocks_do_not_make_a_slow_peer_the_worst() {
        let (mut v, mut cx, was) = trimmed(0);
        for r in &was[3..] {
            cx.pick.hedged(*r, cx.now);
            assert!(cx.pick.got(r.piece as usize, r.block as usize, v[1].as_ref().unwrap().ip()).0);
        }
        let p = v[0].as_mut().unwrap();
        was[3..].iter().for_each(|r| send(p, *r, &mut cx));
        assert_eq!((p.useful, p.wasted, cx.wasted, p.dead), (0, 0, 29, false));
        let seats = crate::seats::Seats::new(2, 32);
        assert_ne!(seats.worst(&mut v, &cx.pick, 0.0, cx.now), Some((0, false)));
    }

    /// Отнятый блок уже просят у другого, а пришёл он от первого: у другого просьбу снимаем.
    #[test]
    fn a_block_held_by_two_is_cancelled_at_the_other() {
        let (mut v, mut cx, was) = trimmed(0);
        let r = was[10];
        assert!(cx.pick.hedged(r, cx.now));
        send(v[0].as_mut().unwrap(), r, &mut cx);
        assert_eq!(cx.cancel, [r]);
        let (mut v, mut cx, was) = trimmed(0);
        send(v[0].as_mut().unwrap(), was[10], &mut cx);
        assert_eq!(cx.cancel, [], "больше его ни у кого не просили");
    }

    /// Кусок не сошёлся или спорный: опоздавшее из него не берём, но и пира за него не виним.
    #[test]
    fn taken_blocks_of_a_lost_piece_are_not_welcome() {
        for lost in [true, false] {
            let (mut v, mut cx, was) = trimmed(0);
            let p = v[0].as_mut().unwrap();
            if lost {
                p.unwelcome(0);
            } else {
                cx.pick.avoid.insert((0, p.ip()));
            }
            was[3..].iter().for_each(|r| send(p, *r, &mut cx));
            assert_eq!((p.useful, p.wasted, p.junk, cx.done.len()), (0, 0, 0, 0));
        }
    }

    /// Обойдённые просьбы снимаем первыми.
    #[test]
    fn skipped_requests_are_taken_first() {
        let (mut v, _, was) = trimmed(5);
        let p = v[0].as_mut().unwrap();
        assert_eq!((p.skipped, p.queue.iter().copied().collect::<Vec<_>>()), (0, was[5..8].to_vec()));
    }

    /// Поток шифра завис, а пир говорит: слышно его сразу, и молчащим он не считается.
    #[test]
    fn a_peer_is_heard_when_the_cipher_thread_is_stuck() {
        let (mut v, mut cx) = crate::seats::tests::stuck(4);
        let p = v[0].as_mut().unwrap();
        let (c, _held) = crate::cipher::tests::stuck();
        let key = || crate::mse::Rc4::new(&[7; 20]);
        let (mut f, mut theirs) = (Flow::new(key()), key());
        f.join(&c);
        (p.rx, p.choked) = (Some(f), true);
        for i in 0..200 {
            cx.now += SEC;
            p.probed = cx.now - 1;
            // Пустые сообщения, а за ними — «разрешаю» или «запрещаю».
            let mut m = [vec![0; 4000], if i % 2 == 0 { UNCHOKE } else { CHOKE }.to_vec()].concat();
            theirs.apply(&mut m);
            tell(p, &m, &mut cx);
            assert_eq!((p.heard, p.probed, p.choked, p.dead), (cx.now, 0, i % 2 == 1, false));
        }
    }

    fn tell(p: &mut Peer, m: &[u8], cx: &mut Core) {
        p.feed(&mut m.to_vec(), cx);
    }

    const CHOKE: [u8; 5] = [0, 0, 0, 1, 0];
    const UNCHOKE: [u8; 5] = [0, 0, 0, 1, 1];

    /// «Есть всё» говорят один раз: повтор стоил бы обхода всех кусков за пять байт.
    #[test]
    fn a_second_have_all_is_not_read() {
        let (mut v, mut cx) = crate::seats::tests::stuck(4);
        let p = v[0].as_mut().unwrap();
        p.have = vec![0];
        tell(p, &[0, 0, 0, 1, 14], &mut cx);
        assert!(bit(&p.have, 7));
        p.have = vec![0];
        tell(p, &[0, 0, 0, 1, 14], &mut cx);
        assert!(!bit(&p.have, 7));
    }

    /// Пир запрещает и разрешает по кругу: снятые просьбы не копятся, и очереди вперёд он больше не получает.
    #[test]
    fn a_flapping_peer_costs_little() {
        let (mut v, mut cx) = crate::seats::tests::stuck(80);
        let p = v[0].as_mut().unwrap();
        (p.fast, p.plan.start) = (true, 32);
        let was: Vec<Req> = p.queue.iter().copied().take(32).collect();
        for _ in 0..500 {
            p.queue = was.iter().copied().collect();
            p.send_from(0, &cx);
            p.out.clear();
            cx.now += 5000;
            tell(p, &CHOKE, &mut cx);
            tell(p, &UNCHOKE, &mut cx);
        }
        assert!(p.dropped.len() <= 4 * MAX_QUEUE, "снятых просьб {}", p.dropped.len());
        assert_eq!(p.plan.size(&mut p.recent, cx.now + 10 * SEC), 1);
    }

    /// Разрешил на миг и ничего не дал — срок запрета идёт с первого раза. Дал блок или его не просили — заново.
    #[test]
    fn a_blink_does_not_restart_the_term_of_a_choke() {
        let after = |ask: bool, give: bool, open: u64| {
            let (mut v, mut cx) = crate::seats::tests::stuck(4);
            let p = v[0].as_mut().unwrap();
            let r = p.queue[0];
            p.queue.clear();
            (p.choked, p.choked_at) = (true, cx.now);
            cx.now += 25 * SEC;
            tell(p, &UNCHOKE, &mut cx);
            cx.now += 1;
            if ask {
                p.queue.push_back(r);
                p.send_from(0, &cx);
            }
            if give {
                send(p, r, &mut cx);
            }
            cx.now += open;
            let from = cx.now;
            tell(p, &CHOKE, &mut cx);
            p.choked_at == from
        };
        assert!(!after(false, false, 0) && !after(true, false, SEC) && !after(true, false, 9 * SEC), "ничего не дал");
        assert!(after(true, true, SEC), "дал блок");
        assert!(after(false, false, 9 * SEC), "его не просили");
    }

    /// Чужой из интернета назвал наши домашние адреса: звонить туда нельзя. Сосед по дому знает их и правда.
    #[test]
    fn a_stranger_cannot_send_us_to_the_home_network() {
        let six = |a: &str| [&a.parse::<std::net::Ipv6Addr>().unwrap().octets()[..], &[0, 80]].concat();
        let (v4, v6) = (
            [[192, 168, 1, 1, 0, 80], [10, 0, 0, 2, 0, 80], [100, 64, 0, 1, 0, 80], [9, 9, 9, 9, 0, 80]].concat(),
            [six("fd00::1"), six("::ffff:192.168.1.1"), six("2001:db8::1")].concat(),
        );
        let dict = [&b"d5:added24:"[..], &v4, b"6:added654:", &v6, b"e"].concat();
        let found = |from: &str| {
            let (mut v, mut cx) = crate::seats::tests::stuck(4);
            let p = v[0].as_mut().unwrap();
            (cx.pex, p.addr) = (true, from.parse().unwrap());
            tell(p, &ext(PEX_ID, &dict), &mut cx);
            cx.found.iter().map(|a| a.to_string()).collect::<Vec<_>>()
        };
        for stranger in ["8.8.4.4:5", "[2001:db8:1::5]:5"] {
            assert_eq!(found(stranger), ["9.9.9.9:80", "[2001:db8::1]:80"], "{stranger}");
        }
        for ours in ["192.168.1.7:5", "10.1.1.1:5", "[fd00::7]:5"] {
            assert_eq!(found(ours).len(), 7, "{ours}");
        }
        assert_eq!(found("100.70.0.1:5"), ["100.64.0.1:80", "9.9.9.9:80", "[2001:db8::1]:80"], "сосед по сети провайдера");
    }

    /// В закрытой раздаче пиров даёт только трекер (BEP 27).
    #[test]
    fn a_private_torrent_does_not_take_peers_from_peers() {
        let found = |private| {
            let (mut v, mut cx) = crate::seats::tests::stuck(4);
            cx.pex = true;
            std::sync::Arc::get_mut(&mut cx.sh).unwrap().private = private;
            let m = ext(PEX_ID, b"d5:added6:\x09\x09\x09\x09\x00\x05e");
            tell(v[0].as_mut().unwrap(), &m, &mut cx);
            (cx.found.len(), String::from_utf8_lossy(&cx.extended()).contains("ut_pex"))
        };
        assert_eq!((found(false), found(true)), ((1, true), (0, false)));
    }
}
