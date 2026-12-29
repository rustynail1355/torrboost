//! uTP (BEP 29), обе стороны. Одно соединение — одна запись в таблице, без своих потоков и таймеров:
//! всё идёт из общего цикла. Приём и отправка — пачками (recvmmsg, sendmmsg).
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use ts_sys::net::Udp;

const MAX_PAYLOAD: usize = 1380;
const WINDOW: usize = 1 << 20;
const REORDER: usize = 256;
const BURST: usize = 4; // сколько дырок повторять на одно подтверждение
const STALE: usize = 3; // на столько номеров может отстать подтверждение в первом пакете
const BULK: usize = 32 << 10; // в пути столько — это отдача, а не просьбы о блоках

struct Sent {
    ty: u8,
    seq: u16,
    at: u64,
    first: u64,
    tries: u32, // сколько раз повторили, всего
    waits: u32, // из них по таймеру: растит срок
    acked: bool,
    data: Vec<u8>,
}

pub struct Conn {
    addr: SocketAddr,
    key: Key,
    send_id: u16,
    seq: u16,
    ack: u16,
    diff: u32,
    held: usize,
    need_ack: bool,
    pub last: u64,
    rtt: u64,
    inbound: VecDeque<Option<Vec<u8>>>,
    sent: VecDeque<Sent>,
    calling: bool, // наш SYN ещё не подтвердили
    heard: bool,   // подтвердил наш номер, значит, и правда сидит на своём адресе
    wrong: u8,     // сколько раз подтвердил то, чего мы не отправляли
    // отдача: сколько можно держать в пути, чтобы не забить канал (LEDBAT)
    wait: VecDeque<u8>,
    flying: usize,
    room: usize, // окно пира
    cwnd: f64,
    slow: bool, // разгон до первой задержки или потери
    base: u32,  // наименьшая задержка пути
    base_at: u64,
    cut_at: u64,
    /// Из-за какого пакета последний раз урезали окно, окно и разгон до этого: повтор окажется напрасным — вернём.
    undo: Option<(u16, f64, bool)>,
    /// Наименьший круг: раньше него ответ на повтор прийти не может.
    low: u64,
    /// С какого времени его считаем.
    low_at: u64,
    /// На столько пакеты этой линии опаздывают и всё же приходят; ждём их сверх круга.
    late: u64,
}

/// Запас на опоздание, пока о линии ничего не известно.
const LATE: u64 = 20_000;
const LATE_MAX: u64 = 200_000;

const DELAY: f64 = 100_000.0; // LEDBAT: столько лишней задержки допускаем

pub enum Act {
    None,
    New(usize),
    /// Пир ответил на наш звонок.
    Open(usize),
    /// Данные по порядку: сам пакет с указанного места, затем `Utp::ready`.
    Data(usize, usize),
    Close(usize),
}

type Out = (usize, usize, SocketAddr);

#[derive(Default)]
pub struct Utp {
    conns: Vec<Option<Conn>>,
    map: HashMap<Key, usize>,
    acks: Vec<usize>,
    pub ready: Vec<Vec<u8>>,
    // на отправку: байты подряд и где в них чей пакет
    obuf: Vec<u8>,
    opkt: Vec<Out>,
    /// Повторено байт: их тоже надо списать с предела отдачи.
    pub resent: usize,
    /// Предел отдачи выбран: отданное повторять только по таймеру.
    pub frugal: bool,
}

fn less(a: u16, b: u16) -> bool {
    a != b && b.wrapping_sub(a) < 0x8000
}

/// Чьё соединение и его номер.
type Key = (SocketAddr, u16);

fn key(a: &SocketAddr, id: u16) -> Key {
    (*a, id)
}

impl Conn {
    fn new(addr: SocketAddr, key: Key, send_id: u16, seq: u16, now: u64) -> Self {
        Conn {
            addr,
            key,
            send_id,
            seq,
            ack: 0,
            diff: 0,
            held: 0,
            need_ack: false,
            last: now,
            rtt: 0,
            inbound: VecDeque::new(),
            sent: VecDeque::new(),
            calling: false,
            heard: false,
            wrong: 0,
            wait: VecDeque::new(),
            flying: 0,
            room: WINDOW,
            cwnd: 10.0 * MAX_PAYLOAD as f64,
            slow: true,
            base: 0,
            base_at: 0,
            cut_at: 0,
            undo: None,
            low: u64::MAX,
            low_at: now,
            late: LATE,
        }
    }

    /// Пакет дошёл с первого раза.
    fn measured(&mut self, d: u64) {
        self.low = self.low.min(d);
        self.rtt = if self.rtt == 0 { d } else { (self.rtt * 7 + d) / 8 };
    }

    /// Дошёл пакет, который повторяли один раз: `d` — с повтора, `all` — с первой отправки. Ответ пришёл раньше, чем
    /// повтор успел бы обернуться, — дошёл первый, он лишь опоздал. Окно возвращаем, а в следующий раз ждём дольше.
    /// Иначе это потеря: ждать лишнее при потерях значит стоять, поэтому запас понемногу убавляем.
    fn repeated(&mut self, seq: u16, d: u64, all: u64, timer: bool) {
        if d >= self.low {
            self.late = (self.late / 4 * 3).max(LATE);
            return;
        }
        // Повторили по таймеру — опоздать мог и ответ: он пропал, а следующий пришёл не сразу. О линии это не говорит.
        if !timer {
            self.late = self.late.max(all.saturating_sub(self.rtt) + 10_000).min(LATE_MAX);
        }
        if let Some((_, cwnd, slow)) = self.undo.take_if(|u| u.0 == seq) {
            (self.cwnd, self.slow) = (self.cwnd.max(cwnd), slow);
        }
    }

    /// Подтвердили `n` байт, `delay` — задержка нашего пакета по часам пира: важна только разница с наименьшей.
    fn grow(&mut self, n: usize, delay: u32, now: u64) {
        if now - self.low_at > 120_000_000 && self.rtt > 0 {
            (self.low, self.late, self.low_at) = (self.rtt, LATE, now); // путь мог измениться
        }
        if self.base_at == 0 || now - self.base_at > 120_000_000 || (delay.wrapping_sub(self.base) as i32) < 0 {
            (self.base, self.base_at) = (delay, now);
        }
        let off = 1.0 - delay.wrapping_sub(self.base) as f64 / DELAY;
        self.slow &= off > 0.5;
        self.cwnd += if self.slow { n as f64 } else { off.max(-1.0) * n as f64 / self.cwnd * MAX_PAYLOAD as f64 };
        self.cwnd = self.cwnd.clamp(2.0 * MAX_PAYLOAD as f64, WINDOW as f64);
    }
}

/// Столько негодных подтверждений терпим.
const GUESSES: u8 = 32;

impl Utp {
    /// Пакет просит нового соединения, а не повторяет просьбу.
    pub fn knocks(&self, addr: &SocketAddr, p: &[u8]) -> bool {
        p.len() >= 20 && p[0] == 0x41 && !self.map.contains_key(&key(addr, u16::from_be_bytes([p[2], p[3]]).wrapping_add(1)))
    }

    pub fn input(&mut self, addr: SocketAddr, p: &[u8], now: u64, room: bool) -> Act {
        if p.len() < 20 || p[0] & 15 != 1 || p[0] >> 4 > 4 {
            return Act::None;
        }
        let be16 = |i: usize| u16::from_be_bytes([p[i], p[i + 1]]);
        let ty = p[0] >> 4;
        let (id, seq, ack) = (be16(2), be16(16), be16(18));
        let ts = u32::from_be_bytes([p[4], p[5], p[6], p[7]]);
        if ty == 4 {
            let k = key(&addr, id.wrapping_add(1));
            if let Some(&c) = self.map.get(&k) {
                self.want_ack(c); // наш ответ на SYN потерялся
                return Act::None;
            }
            if !room {
                return Act::None;
            }
            // Номер нельзя угадать: по нему видно, что звонящий получил наш ответ.
            let mut r = [0; 2];
            ts_sys::random(&mut r);
            let mut c = Conn::new(addr, k, id, u16::from_ne_bytes(r), now);
            (c.ack, c.diff) = (seq, (now as u32).wrapping_sub(ts));
            let n = self.store(c);
            self.want_ack(n);
            return Act::New(n);
        }
        let k = key(&addr, id);
        let Some(&n) = self.map.get(&k) else { return Act::None };
        let c = self.conns[n].as_mut().unwrap();
        if !c.calling && ty != 3 {
            // Подтвердили то, чего мы не отправляли, — пакет подделан. С подставленного адреса сервер гнал бы чужому
            // мегабайты, поэтому до первого верного номера звонящего не слушаем вовсе.
            let behind = c.seq.wrapping_sub(1).wrapping_sub(ack) as usize;
            if behind >= 0x8000 || !c.heard && behind > c.sent.len() + STALE {
                c.wrong += 1;
                return if c.wrong > GUESSES { Act::Close(n) } else { Act::None }; // номер подбирают
            }
            c.heard = true;
        }
        c.last = now;
        c.diff = (now as u32).wrapping_sub(ts);
        // расширения
        let (mut ext, mut at, mut sack) = (p[1], 20, 0..0);
        while ext != 0 {
            if at + 2 > p.len() || at + 2 + p[at + 1] as usize > p.len() {
                return Act::None;
            }
            let l = p[at + 1] as usize;
            if ext == 1 {
                sack = at + 2..at + 2 + l;
            }
            ext = p[at];
            at += 2 + l;
        }
        if c.calling {
            match ty {
                2 if ack == c.seq.wrapping_sub(1) => {
                    (c.calling, c.heard) = (false, true);
                    // после повтора SYN замер неизвестен
                    c.rtt = c.sent.front().filter(|s| s.tries == 0).map_or(0, |s| now - s.first);
                    if c.rtt > 0 {
                        c.low = c.rtt;
                    }
                    c.sent.clear();
                    c.ack = seq.wrapping_sub(1);
                    c.room = u32::from_be_bytes([p[12], p[13], p[14], p[15]]) as usize;
                    return Act::Open(n);
                }
                3 => return Act::Close(n),
                _ => return Act::None,
            }
        }
        c.room = u32::from_be_bytes([p[12], p[13], p[14], p[15]]) as usize;
        let mut acked = 0;
        // подтверждения наших пакетов
        while let Some(s) = c.sent.front() {
            if s.acked || !less(ack, s.seq) {
                if !s.acked {
                    acked += s.data.len();
                    let (seq, tries, at, first, timer) = (s.seq, s.tries, s.at, s.first, s.waits > 0);
                    if tries == 0 {
                        c.measured(now - at);
                    } else if tries == 1 && c.rtt > 0 {
                        c.repeated(seq, now - at, now - first, timer);
                    }
                }
                c.sent.pop_front();
            } else {
                break;
            }
        }
        if !sack.is_empty() {
            for i in 0..c.sent.len() {
                let s = &mut c.sent[i];
                let d = s.seq.wrapping_sub(ack.wrapping_add(2)) as usize;
                if d < sack.len() * 8 && p[sack.start + d / 8] >> (d % 8) & 1 == 1 && !std::mem::replace(&mut s.acked, true) {
                    acked += s.data.len();
                    let (seq, tries, at, first, timer) = (s.seq, s.tries, s.at, s.first, s.waits > 0);
                    if tries == 0 {
                        c.measured(now - at);
                    } else if tries == 1 && c.rtt > 0 {
                        c.repeated(seq, now - at, now - first, timer);
                    }
                }
            }
            // Каждую дырку, за которой дошло хотя бы три пакета, повторяем сразу, не дожидаясь таймера.
            // Сверх круга — запас на пакеты, которые не пропали, а опоздали.
            let mut beyond = c.sent.iter().filter(|s| s.acked).count();
            let mut left = if self.frugal && c.flying > BULK { 0 } else { BURST };
            for i in 0..c.sent.len() {
                if beyond < 3 || left == 0 {
                    break;
                }
                if c.sent[i].acked {
                    beyond -= 1;
                } else if now - c.sent[i].at > c.rtt + c.late {
                    self.resent += Self::again(&mut self.obuf, &mut self.opkt, c, i, now);
                    left -= 1;
                }
            }
        }
        if acked > 0 {
            c.flying -= acked;
            c.grow(acked, u32::from_be_bytes([p[8], p[9], p[10], p[11]]), now);
        }
        if !c.wait.is_empty() {
            Self::pump(&mut self.obuf, &mut self.opkt, c, now);
        }
        match ty {
            3 => return Act::Close(n),
            2 => return Act::None,
            _ => {}
        }
        if !c.need_ack {
            c.need_ack = true;
            self.acks.push(n);
        }
        let d = seq.wrapping_sub(c.ack.wrapping_add(1)) as usize;
        if d >= REORDER {
            return Act::None; // повтор или слишком далеко
        }
        if d > 0 {
            if c.inbound.len() <= d {
                c.inbound.resize_with(d + 1, || None);
            }
            if c.inbound[d].is_none() && ty == 0 {
                c.held += p.len() - at;
                c.inbound[d] = Some(p[at..].to_vec());
            }
            return Act::None;
        }
        if ty == 1 {
            return Act::Close(n);
        }
        c.ack = seq;
        if !c.inbound.is_empty() {
            c.inbound.pop_front();
            while let Some(Some(_)) = c.inbound.front() {
                let v = c.inbound.pop_front().unwrap().unwrap();
                c.held -= v.len();
                c.ack = c.ack.wrapping_add(1);
                self.ready.push(v);
            }
        }
        Act::Data(n, at)
    }

    fn want_ack(&mut self, n: usize) {
        let c = self.conns[n].as_mut().unwrap();
        if !c.need_ack {
            c.need_ack = true;
            self.acks.push(n);
        }
    }

    fn emit(obuf: &mut Vec<u8>, opkt: &mut Vec<Out>, c: &mut Conn, ty: u8, seq: u16, data: &[u8], now: u64) {
        let from = obuf.len();
        let sack = if c.inbound.len() > 1 { (c.inbound.len() - 1).div_ceil(32) * 4 } else { 0 };
        obuf.push(ty << 4 | 1);
        obuf.push((sack > 0) as u8);
        let id = if ty == 4 { c.key.1 } else { c.send_id };
        obuf.extend_from_slice(&id.to_be_bytes());
        obuf.extend_from_slice(&(now as u32).to_be_bytes());
        obuf.extend_from_slice(&c.diff.to_be_bytes());
        obuf.extend_from_slice(&((WINDOW.saturating_sub(c.held)) as u32).to_be_bytes());
        obuf.extend_from_slice(&seq.to_be_bytes());
        obuf.extend_from_slice(&c.ack.to_be_bytes());
        if sack > 0 {
            obuf.extend_from_slice(&[0, sack as u8]);
            let b = obuf.len();
            obuf.resize(b + sack, 0);
            for (i, x) in c.inbound.iter().skip(1).enumerate() {
                if x.is_some() {
                    obuf[b + i / 8] |= 1 << (i % 8);
                }
            }
        }
        obuf.extend_from_slice(data);
        opkt.push((from, obuf.len(), c.addr));
        c.need_ack = false;
    }

    pub fn write(&mut self, n: usize, data: &[u8], now: u64) {
        let c = self.conns[n].as_mut().unwrap();
        c.wait.extend(data);
        Self::pump(&mut self.obuf, &mut self.opkt, c, now);
    }

    fn pump(obuf: &mut Vec<u8>, opkt: &mut Vec<Out>, c: &mut Conn, now: u64) {
        while !c.wait.is_empty() && !c.calling {
            let n = c.wait.len().min(MAX_PAYLOAD);
            if c.flying > 0 && c.flying + n > c.room.min(c.cwnd as usize) {
                break;
            }
            let d: Vec<u8> = c.wait.drain(..n).collect();
            let seq = c.seq;
            c.seq = c.seq.wrapping_add(1);
            Self::emit(obuf, opkt, c, 0, seq, &d, now);
            c.flying += n;
            c.sent.push_back(Sent { ty: 0, seq, at: now, first: now, tries: 0, waits: 0, acked: false, data: d });
        }
    }

    /// Сколько другая сторона не подтверждает отправленное. Подтверждать нечего — 0, как и у TCP.
    pub fn unheard(&self, n: usize, now: u64) -> u64 {
        self.conns[n].as_ref().filter(|c| !c.sent.is_empty()).map_or(0, |c| now - c.last)
    }

    /// Сколько ждём подтверждения самого давнего из отправленного. Пир долго молчал, а послали ему только что — это ещё
    /// не молчание в ответ.
    pub fn unanswered(&self, n: usize, now: u64) -> u64 {
        self.conns[n].as_ref().and_then(|c| c.sent.front().map(|s| now - s.first.max(c.last))).unwrap_or(0)
    }

    /// Сколько байт ещё не дошло до пира.
    pub fn backlog(&self, n: usize) -> usize {
        self.conns[n].as_ref().map_or(0, |c| c.wait.len() + c.flying)
    }

    fn store(&mut self, c: Conn) -> usize {
        let k = c.key;
        let n = match self.conns.iter().position(|c| c.is_none()) {
            Some(n) => {
                self.conns[n] = Some(c);
                n
            }
            None => {
                self.conns.push(Some(c));
                self.conns.len() - 1
            }
        };
        self.map.insert(k, n);
        n
    }

    /// Звонок: SYN уходит сразу, повторы — по таймеру, ответ придёт как Act::Open.
    pub fn call(&mut self, addr: SocketAddr, now: u64) -> usize {
        let mut id = (now as u16).wrapping_mul(40503);
        while self.map.contains_key(&key(&addr, id)) {
            id = id.wrapping_add(2);
        }
        let mut c = Conn::new(addr, key(&addr, id), id.wrapping_add(1), 2, now);
        c.calling = true;
        Self::emit(&mut self.obuf, &mut self.opkt, &mut c, 4, 1, &[], now);
        c.sent.push_back(Sent { ty: 4, seq: 1, at: now, first: now, tries: 0, waits: 0, acked: false, data: vec![] });
        self.store(c)
    }

    /// Отправить пакет ещё раз. Окно отправителя режем не чаще раза за круг. Возвращает размер.
    fn again(obuf: &mut Vec<u8>, opkt: &mut Vec<Out>, c: &mut Conn, i: usize, now: u64) -> usize {
        let s = &mut c.sent[i];
        (s.at, s.tries) = (now, s.tries + 1);
        let (ty, seq, d) = (s.ty, s.seq, std::mem::take(&mut s.data));
        if now - c.cut_at > c.rtt {
            c.undo = Some((seq, c.cwnd, c.slow));
            (c.cwnd, c.cut_at, c.slow) = ((c.cwnd / 2.0).max(2.0 * MAX_PAYLOAD as f64), now, false);
        }
        Self::emit(obuf, opkt, c, ty, seq, &d, now);
        let n = d.len();
        c.sent[i].data = d;
        n
    }

    /// Повторы неподтверждённого. Возвращает соединения, которые молчат слишком долго.
    pub fn timers(&mut self, now: u64) -> Vec<usize> {
        let mut dead = vec![];
        for n in 0..self.conns.len() {
            let Some(c) = self.conns[n].as_mut() else { continue };
            let rto = (c.rtt * 3).clamp(500_000, 3_000_000);
            if now - c.last > 120_000_000 || c.sent.front().is_some_and(|s| now - s.first > 15_000_000) {
                dead.push(n);
                continue;
            }
            for i in 0..c.sent.len() {
                let s = &mut c.sent[i];
                if s.acked || now - s.at < (rto << s.waits.min(4)).min(3_000_000) {
                    continue;
                }
                s.waits += 1;
                self.resent += Self::again(&mut self.obuf, &mut self.opkt, c, i, now);
            }
        }
        dead
    }

    pub fn close(&mut self, n: usize, now: u64) {
        if let Some(mut c) = self.conns[n].take() {
            let seq = c.seq;
            Self::emit(&mut self.obuf, &mut self.opkt, &mut c, 3, seq, &[], now);
            self.map.remove(&c.key);
        }
    }

    /// Подтверждения тем, кому их ещё не отправили вместе с данными.
    fn ack_all(&mut self, now: u64) {
        for n in std::mem::take(&mut self.acks) {
            if let Some(c) = self.conns[n].as_mut().filter(|c| c.need_ack) {
                let seq = c.seq;
                Self::emit(&mut self.obuf, &mut self.opkt, c, 2, seq, &[], now);
            }
        }
    }

    pub fn flush(&mut self, udp: &mut Udp, now: u64) {
        self.ack_all(now);
        if self.opkt.is_empty() {
            return;
        }
        udp.send(&self.obuf, &self.opkt);
        self.obuf.clear();
        self.opkt.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: u64 = 60_000_000; // как now() качалки: отсчёт с минуты
    const A: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::new(1, 1, 1, 1)), 1000);
    const B: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::new(2, 2, 2, 2)), 2000);

    /// Две стороны без сети: пакеты носит и время задаёт тест.
    struct Net {
        a: Utp,
        b: Utp,
        n: usize, // соединение у звонящего
    }

    /// Всё, что сторона хочет отправить.
    fn sent(u: &mut Utp, now: u64) -> Vec<Vec<u8>> {
        u.ack_all(now);
        let all = u.opkt.drain(..).map(|(a, b, _)| u.obuf[a..b].to_vec()).collect();
        u.obuf.clear();
        all
    }

    impl Net {
        /// Соединение с кругом 50 мс, время после рукопожатия — 50 мс от начала.
        fn new() -> Net {
            let mut net = Net { a: Utp::default(), b: Utp::default(), n: 0 };
            net.n = net.a.call(B, T);
            let syn = sent(&mut net.a, T);
            let ok = net.at_b(&syn, T + 25_000);
            net.at_a(&ok, T + 50_000);
            net
        }

        fn at_a(&mut self, v: &[Vec<u8>], now: u64) -> Vec<Vec<u8>> {
            v.iter().for_each(|p| {
                self.a.input(B, p, now, true);
            });
            sent(&mut self.a, now)
        }

        fn at_b(&mut self, v: &[Vec<u8>], now: u64) -> Vec<Vec<u8>> {
            v.iter().for_each(|p| {
                self.b.input(A, p, now, true);
            });
            self.b.ready.clear();
            sent(&mut self.b, now)
        }

        fn write(&mut self, packets: usize, now: u64) -> Vec<Vec<u8>> {
            let d: Vec<u8> = (0..packets * MAX_PAYLOAD).map(|i| (i / MAX_PAYLOAD) as u8).collect();
            self.a.write(self.n, &d, now);
            sent(&mut self.a, now)
        }

        fn conn(&self) -> &Conn {
            self.a.conns[self.n].as_ref().unwrap()
        }
    }

    /// Пакет не пропал, а опоздал: ответ на него пришёл, когда мы уже решили повторять.
    /// Раньше задержка считалась от нуля, выходила в секунды, и повторы замирали.
    #[test]
    fn late_packet_does_not_spoil_rtt() {
        let (mut net, t) = (Net::new(), T + 100_000);
        assert_eq!(net.conn().rtt, 50_000);
        let p = net.write(5, t);
        let gap = net.at_b(&p[1..], t + 25_000);
        let full = net.at_b(&p[..1], t + 80_000);
        net.at_a(&gap, t + 90_000);
        net.at_a(&full, t + 105_000);
        assert!(net.conn().rtt < 150_000, "задержка {} мс", net.conn().rtt / 1000);
        assert_eq!(net.a.backlog(net.n), 0);
    }

    /// Пир молчит, потому что мы ничего не слали: дорога тут ни при чём.
    #[test]
    fn silence_counts_only_what_waits_for_an_answer() {
        let (mut net, t) = (Net::new(), T + 60_000_000);
        assert_eq!(net.a.unheard(net.n, t), 0);
        let p = net.write(1, t);
        assert!(net.a.unheard(net.n, t + 6_000_000) >= 6_000_000);
        assert_eq!(net.a.unanswered(net.n, t + 1_000_000), 1_000_000, "считаем от отправки, а не от прежней тишины");
        let ok = net.at_b(&p, t + 6_000_000);
        net.at_a(&ok, t + 6_050_000);
        assert_eq!(net.a.unheard(net.n, t + 20_000_000), 0);
    }

    /// Пропало сразу несколько пакетов: повторить надо все и сразу, а не по одному за круг.
    #[test]
    fn all_holes_are_resent_at_once() {
        let (mut net, t) = (Net::new(), T + 100_000);
        let p = net.write(8, t);
        let gap = net.at_b(&[1, 3, 5, 6, 7].map(|i: usize| p[i].clone()), t + 50_000);
        let again = net.at_a(&gap, t + 100_000);
        assert_eq!(again.iter().map(|p| (p[17], p[20])).collect::<Vec<_>>(), [0, 2, 4].map(|i| (p[i][17], i as u8)));
        assert_eq!(net.a.resent, 3 * MAX_PAYLOAD, "повтор мимо предела отдачи");
        let full = net.at_b(&again, t + 125_000);
        net.at_a(&full, t + 150_000);
        assert_eq!(net.a.backlog(net.n), 0);
    }

    /// Предел отдачи выбран: отданное ждёт таймера, а просьбы о блоках повторяются сразу.
    #[test]
    fn upload_limit_holds_back_resends() {
        for (packets, resent) in [(8, 1), (40, 0)] {
            let (mut net, t) = (Net::new(), T + 100_000);
            net.a.frugal = true;
            net.a.conns[net.n].as_mut().unwrap().cwnd = WINDOW as f64;
            let p = net.write(packets, t);
            assert_eq!(p.len(), packets);
            let gap = net.at_b(&p[1..5], t + 50_000);
            assert_eq!(net.at_a(&gap, t + 100_000).len(), resent);
        }
    }

    /// Опоздание в пределах запаса повторов не вызывает и окно не режет.
    #[test]
    fn slightly_late_packet_is_not_resent() {
        let (mut net, t) = (Net::new(), T + 100_000);
        let p = net.write(5, t);
        let before = net.conn().cwnd;
        let gap = net.at_b(&p[1..], t + 25_000);
        assert!(net.at_a(&gap, t + 50_000).is_empty());
        let full = net.at_b(&p[..1], t + 40_000);
        net.at_a(&full, t + 65_000);
        assert_eq!(net.a.backlog(net.n), 0);
        assert!(net.conn().cwnd >= before);
    }

    /// Пакеты приходят не по порядку: первый же напрасный повтор это показывает. Окно возвращается,
    /// и такое же опоздание повторов больше не вызывает.
    #[test]
    fn late_packets_do_not_shrink_the_window() {
        let (mut net, mut t) = (Net::new(), T + 100_000);
        let before = net.conn().cwnd;
        for resent in [1, 0, 0] {
            let p = net.write(8, t);
            let mut again = 0;
            // остальные семь пришли вовремя, первый опоздал на 60 мс; подтверждения идут каждые 10 мс
            for ms in (25..=85).step_by(10) {
                let i = (ms - 25) / 10 + 1;
                let ack = net.at_b(&p[i..i + 1], t + ms as u64 * 1000);
                again += net.at_a(&ack, t + (ms as u64 + 25) * 1000).len();
            }
            let full = net.at_b(&p[..1], t + 86_000);
            net.at_a(&full, t + 111_000);
            assert_eq!((again, net.a.backlog(net.n)), (resent, 0));
            assert!(net.conn().cwnd >= before, "окно {} из {before}", net.conn().cwnd);
            t += 300_000;
        }
    }

    /// Настоящая потеря окно по-прежнему режет, и запас на опоздание от неё не растёт.
    #[test]
    fn lost_packet_still_shrinks_the_window() {
        let (mut net, t) = (Net::new(), T + 100_000);
        let before = net.conn().cwnd;
        let p = net.write(5, t);
        let gap = net.at_b(&p[1..], t + 50_000);
        let again = net.at_a(&gap, t + 100_000);
        assert_eq!(again.len(), 1);
        let full = net.at_b(&again, t + 125_000);
        net.at_a(&full, t + 150_000);
        assert_eq!((net.a.backlog(net.n), net.conn().late), (0, LATE));
        assert!(net.conn().cwnd < before);
        // запас, накопленный раньше, с каждой потерей убывает
        net.a.conns[net.n].as_mut().unwrap().late = 100_000;
        let t = t + 300_000;
        let p = net.write(5, t);
        let gap = net.at_b(&p[1..], t + 50_000);
        assert!(net.at_a(&gap, t + 100_000).is_empty());
        let more = net.write(1, t + 160_000);
        let gap = net.at_b(&more, t + 185_000);
        let again = net.at_a(&gap, t + 210_000);
        let full = net.at_b(&again, t + 235_000);
        net.at_a(&full, t + 260_000);
        assert_eq!((net.a.backlog(net.n), net.conn().late), (0, 75_000));
        assert!(net.conn().cwnd < before);
    }

    /// Один пакет пропал, другой в том же круге опоздал: окно урезали из-за пропавшего, и оно не возвращается.
    #[test]
    fn late_packet_does_not_excuse_a_lost_one() {
        let (mut net, t) = (Net::new(), T + 100_000);
        let before = net.conn().cwnd;
        let p = net.write(8, t);
        let gap = net.at_b(&[1, 3, 4, 5, 6, 7].map(|i: usize| p[i].clone()), t + 50_000);
        assert_eq!(net.at_a(&gap, t + 100_000).len(), 2);
        let late = net.at_b(&p[2..3], t + 80_000);
        net.at_a(&late, t + 105_000);
        assert!(net.conn().late > LATE && net.conn().cwnd < before, "{} {}", net.conn().late, net.conn().cwnd);
    }

    /// Круг ещё не измерен, а первый же пакет пропал: это потеря, а не опоздание.
    #[test]
    fn first_lost_packet_is_not_late() {
        for start in [T, 200_000_000] {
            let (mut net, t) = (Net::new(), start + 100_000);
            let c = net.a.conns[net.n].as_mut().unwrap();
            (c.rtt, c.low, c.low_at, c.last) = (0, u64::MAX, t, t); // как у входящего соединения
            net.write(1, t);
            net.a.timers(t + 600_000);
            let again = sent(&mut net.a, t + 600_000);
            assert_eq!(again.len(), 1);
            let full = net.at_b(&again, t + 625_000);
            net.at_a(&full, t + 650_000);
            assert_eq!((net.a.backlog(net.n), net.conn().late, net.conn().low), (0, LATE, u64::MAX));
            assert!(net.conn().undo.is_some(), "окно вернули");
        }
    }

    /// Срок повтора по таймеру удваивается, но не больше 3 с.
    #[test]
    fn timer_backs_off() {
        let (mut net, t) = (Net::new(), T + 100_000);
        net.a.write(net.n, &[7; 100], t);
        sent(&mut net.a, t);
        let mut at = vec![];
        for ms in (0..12_000).step_by(100) {
            assert!(net.a.timers(t + ms * 1000).is_empty());
            if !sent(&mut net.a, t + ms * 1000).is_empty() {
                at.push(ms);
            }
        }
        assert_eq!(at, [500, 1500, 3500, 6500, 9500]);
    }

    fn packet(ty: u8, id: u16, seq: u16, ack: u16, data: &[u8]) -> Vec<u8> {
        let mut p = vec![ty << 4 | 1, 0];
        p.extend(id.to_be_bytes());
        p.extend([0; 8]);
        p.extend((1u32 << 20).to_be_bytes());
        p.extend([seq, ack].map(u16::to_be_bytes).concat());
        p.extend(data);
        p
    }

    /// Подтвердить можно только отправленное, иначе чужой гнал бы наши данные на подставленный адрес.
    #[test]
    fn acks_of_what_was_never_sent_mean_nothing() {
        let (mut net, t) = (Net::new(), T + 100_000);
        net.write(80, t);
        let (id, last, left) = (net.conn().key.1, net.conn().seq, net.a.backlog(net.n));
        for ack in [last, last.wrapping_add(100), last.wrapping_add(0x7000)] {
            assert!(net.at_a(&[packet(2, id, 1, ack, &[])], t + 1000).is_empty());
        }
        assert_eq!(net.a.backlog(net.n), left);
    }

    /// Подбирать номер перебором не дадим: после нескольких десятков ошибок соединения нет.
    #[test]
    fn guessing_the_number_ends_the_call() {
        let mut u = Utp::default();
        let Act::New(n) = u.input(A, &packet(4, 7, 1, 0, &[]), T, true) else { panic!() };
        assert!(!u.knocks(&A, &packet(4, 7, 1, 0, &[])), "повтор места не просит");
        let first = sent(&mut u, T).remove(0);
        let ours = u16::from_be_bytes([first[16], first[17]]);
        let end =
            (0..100).position(|i| matches!(u.input(A, &packet(0, 8, 2, ours.wrapping_add(i), b"x"), T, true), Act::Close(c) if c == n));
        assert_eq!(end, Some(GUESSES as usize));
    }

    /// Звонящий обязан показать, что получил наш ответ: с подставленного адреса номера не узнать.
    #[test]
    fn a_caller_that_did_not_hear_us_is_not_heard() {
        let mut u = Utp::default();
        assert!(matches!(u.input(A, &packet(4, 7, 1, 0, &[]), T, true), Act::New(_)));
        let first = sent(&mut u, T).remove(0);
        let ours = u16::from_be_bytes([first[16], first[17]]);
        for off in [0u16, 100, 0x4000, 0x8000, 0xc000] {
            let p = packet(0, 8, 2, ours.wrapping_add(off), b"hello");
            assert!(matches!(u.input(A, &p, T, true), Act::None), "номер мимо на {off}");
        }
        assert!(matches!(u.input(A, &packet(0, 8, 2, ours.wrapping_sub(1), b"hello"), T, true), Act::Data(..)));
        assert!(matches!(u.input(A, &packet(0, 8, 3, ours.wrapping_sub(1), b"more"), T, true), Act::Data(..)));
    }
}
