//! Шифрование пиров (MSE/PE), принимающая сторона, и RC4.
use aws_lc_rs::digest;
use num_bigint::BigUint;

pub fn sha1(parts: &[&[u8]]) -> [u8; 20] {
    let mut c = digest::Context::new(&digest::SHA1_FOR_LEGACY_USE_ONLY);
    for p in parts {
        c.update(p);
    }
    c.finish().as_ref().try_into().unwrap()
}

#[derive(Clone)]
pub struct Rc4 {
    s: [u32; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    pub fn new(key: &[u8]) -> Self {
        let mut s = [0u32; 256];
        for (i, x) in s.iter_mut().enumerate() {
            *x = i as u32;
        }
        let mut j = 0u8;
        for i in 0..256 {
            j = j.wrapping_add(s[i] as u8).wrapping_add(key[i % key.len()]);
            s.swap(i, j as usize);
        }
        let mut r = Rc4 { s, i: 0, j: 0 };
        r.apply(&mut [0u8; 1024]); // так велит протокол
        r
    }

    pub fn apply(&mut self, d: &mut [u8]) {
        self.run(d, |b, k| b ^ k);
    }

    /// Сама гамма: с чем складывать следующие данные.
    pub fn fill(&mut self, d: &mut [u8]) {
        self.run(d, |_, k| k);
    }

    #[inline(always)]
    fn run(&mut self, d: &mut [u8], f: impl Fn(u8, u8) -> u8) {
        let (mut i, mut j) = (self.i, self.j);
        let s = &mut self.s;
        for b in d {
            i = i.wrapping_add(1);
            let x = s[i as usize];
            j = j.wrapping_add(x as u8);
            let y = s[j as usize];
            s[i as usize] = y;
            s[j as usize] = x;
            *b = f(*b, s[(x.wrapping_add(y) as u8) as usize] as u8);
        }
        self.i = i;
        self.j = j;
    }
}

const P: &[u8] = b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563";

fn pad96(x: &BigUint) -> [u8; 96] {
    let b = x.to_bytes_be();
    let mut o = [0u8; 96];
    o[96 - b.len()..].copy_from_slice(&b);
    o
}

#[expect(clippy::large_enum_variant, reason = "живёт одно мгновение")]
pub enum Step {
    More,
    Bad,
    /// Готово: ключи приёма и отправки (None — открытый текст) и сколько байт входа уже разобрано.
    /// Остаток входа расшифрован не был.
    Done {
        rx: Option<Rc4>,
        tx: Option<Rc4>,
        used: usize,
        ia: Vec<u8>,
        ih: [u8; 20],
    },
}

pub struct Mse {
    s: Option<[u8; 96]>,
}

impl Mse {
    pub fn new() -> Self {
        Mse { s: None }
    }

    /// `inp` — всё, что пришло с начала соединения; ответ дописывается в `out`.
    /// Какую из раздач `all` он хочет, пир говорит здесь же.
    pub fn step(&mut self, inp: &[u8], all: &[[u8; 20]], how: Want, out: &mut Vec<u8>) -> Step {
        if inp.len() < 96 {
            return Step::More;
        }
        let s = *self.s.get_or_insert_with(|| {
            let p = BigUint::parse_bytes(P, 16).unwrap();
            let mut x = [0u8; 20];
            ts_sys::random(&mut x);
            let x = BigUint::from_bytes_be(&x);
            out.extend_from_slice(&pad96(&BigUint::from(2u8).modpow(&x, &p)));
            pad96(&BigUint::from_bytes_be(&inp[..96]).modpow(&x, &p))
        });
        let req1 = sha1(&[b"req1", &s]);
        let tail = &inp[96..];
        let Some(at) = tail.windows(20).take(513).position(|w| w == req1) else {
            return if tail.len() > 532 { Step::Bad } else { Step::More };
        };
        let mut r = &tail[at + 20..];
        if r.len() < 20 + 14 {
            return Step::More;
        }
        let b = sha1(&[b"req3", &s]);
        let want: [u8; 20] = std::array::from_fn(|i| r[i] ^ b[i]);
        let Some(&ih) = all.iter().find(|ih| sha1(&[b"req2", &ih[..]]) == want) else { return Step::Bad };
        r = &r[20..];
        let mut rx = Rc4::new(&sha1(&[b"keyA", &s, &ih]));
        let mut tx = Rc4::new(&sha1(&[b"keyB", &s, &ih]));
        let mut d = r.to_vec();
        rx.apply(&mut d[..14]);
        if d[..8] != [0u8; 8] {
            return Step::Bad;
        }
        let pad = u16::from_be_bytes([d[12], d[13]]) as usize;
        if pad > 512 {
            return Step::Bad;
        }
        if d.len() < 14 + pad + 2 {
            return Step::More;
        }
        rx.apply(&mut d[14..16 + pad]);
        let ia = u16::from_be_bytes([d[14 + pad], d[15 + pad]]) as usize;
        if ia > 1024 {
            return Step::Bad; // там рукопожатие, 68 байт
        }
        if d.len() < 16 + pad + ia {
            return Step::More;
        }
        rx.apply(&mut d[16 + pad..16 + pad + ia]);
        let (can_rc4, can_plain) = (d[11] & 2 != 0, d[11] & 1 != 0 && how != Want::Only);
        if !can_rc4 && !can_plain {
            return Step::Bad;
        }
        let rc4 = can_rc4 && (how == Want::Cipher || !can_plain);
        let mut ans = [0u8; 14];
        ans[11] = if rc4 { 2 } else { 1 };
        tx.apply(&mut ans);
        out.extend_from_slice(&ans);
        let used = inp.len() - (r.len() - (16 + pad + ia));
        let ia = d[16 + pad..16 + pad + ia].to_vec();
        if rc4 { Step::Done { rx: Some(rx), tx: Some(tx), used, ia, ih } } else { Step::Done { rx: None, tx: None, used, ia, ih } }
    }
}

/// Как говорить с пиром, который позвонил нам и умеет и с шифром, и без.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Want {
    /// Без шифра, как TorrServer: так меньше занят процессор.
    Plain,
    Cipher,
    /// С шифром, а кто его не умеет, тому отказать.
    Only,
}

/// Звонящая сторона. Предлагаем оба способа, как форк: RC4 или открытый текст после рукопожатия — выбирает пир.
pub struct MseOut {
    x: BigUint,
    only: bool,                        // открытого текста не предлагаем и не принимаем
    keys: Option<(Rc4, Rc4, [u8; 8])>, // приём, отправка, как выглядит начало ответа
}

impl MseOut {
    pub fn new(only: bool, out: &mut Vec<u8>) -> Self {
        let p = BigUint::parse_bytes(P, 16).unwrap();
        let mut x = [0u8; 20];
        ts_sys::random(&mut x);
        let x = BigUint::from_bytes_be(&x);
        out.extend_from_slice(&pad96(&BigUint::from(2u8).modpow(&x, &p)));
        MseOut { x, only, keys: None }
    }

    /// `ia` — наше рукопожатие BitTorrent, уходит вместе с выбором способа.
    pub fn step(&mut self, inp: &[u8], ih: &[u8; 20], ia: &[u8], out: &mut Vec<u8>) -> Step {
        if inp.len() < 96 {
            return Step::More;
        }
        if self.keys.is_none() {
            let p = BigUint::parse_bytes(P, 16).unwrap();
            let s = pad96(&BigUint::from_bytes_be(&inp[..96]).modpow(&self.x, &p));
            let (a, b) = (sha1(&[b"req2", ih]), sha1(&[b"req3", &s]));
            out.extend_from_slice(&sha1(&[b"req1", &s]));
            out.extend((0..20).map(|i| a[i] ^ b[i]));
            let mut tx = Rc4::new(&sha1(&[b"keyA", &s, ih]));
            let mut rx = Rc4::new(&sha1(&[b"keyB", &s, ih]));
            let mut m = [0u8; 16].to_vec();
            m[11] = if self.only { 2 } else { 3 };
            m[14..].copy_from_slice(&(ia.len() as u16).to_be_bytes());
            m.extend_from_slice(ia);
            tx.apply(&mut m);
            out.extend_from_slice(&m);
            let mut vc = [0u8; 8];
            rx.apply(&mut vc);
            self.keys = Some((rx, tx, vc));
        }
        let tail = &inp[96..];
        let vc = self.keys.as_ref().unwrap().2;
        let Some(at) = tail.windows(8).take(513).position(|w| w == vc) else {
            return if tail.len() > 520 { Step::Bad } else { Step::More };
        };
        let r = &tail[at + 8..];
        if r.len() < 6 {
            return Step::More;
        }
        let mut rx = self.keys.as_ref().unwrap().0.clone();
        let mut d = r[..6].to_vec();
        rx.apply(&mut d);
        let pad = u16::from_be_bytes([d[4], d[5]]) as usize;
        if pad > 512 || d[3] != 2 && (self.only || d[3] != 1) {
            return Step::Bad;
        }
        if r.len() < 6 + pad {
            return Step::More;
        }
        rx.apply(&mut vec![0; pad]);
        let used = 96 + at + 8 + 6 + pad;
        let tx = self.keys.take().unwrap().1;
        if d[3] == 2 {
            Step::Done { rx: Some(rx), tx: Some(tx), used, ia: vec![], ih: *ih }
        } else {
            Step::Done { rx: None, tx: None, used, ia: vec![], ih: *ih }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Звонящий, который заявил огромное дополнение: копить и расшифровывать его нельзя.
    #[test]
    fn huge_padding_is_refused() {
        let ih = [5; 20];
        for (pad, ia, bad) in [(0u16, 68u16, false), (512, 0, false), (513, 0, true), (0, 1025, true), (0xffff, 0xffff, true)] {
            let (mut srv, mut out) = (Mse::new(), vec![]);
            let p = BigUint::parse_bytes(P, 16).unwrap();
            let x = BigUint::from(12345u32);
            let mut inp = pad96(&BigUint::from(2u8).modpow(&x, &p)).to_vec();
            assert!(matches!(srv.step(&inp, &[ih], Want::Plain, &mut out), Step::More));
            let s = pad96(&BigUint::from_bytes_be(&out[..96]).modpow(&x, &p));
            inp.extend(sha1(&[b"req1", &s]));
            let (a, b) = (sha1(&[b"req2", &ih]), sha1(&[b"req3", &s]));
            inp.extend((0..20).map(|i| a[i] ^ b[i]));
            let mut m = vec![0u8; 12];
            m[11] = 2;
            m.extend(pad.to_be_bytes());
            m.resize(14 + pad.min(600) as usize, 0);
            m.extend(ia.to_be_bytes());
            Rc4::new(&sha1(&[b"keyA", &s, &ih])).apply(&mut m);
            inp.extend(m);
            assert_eq!(matches!(srv.step(&inp, &[ih], Want::Plain, &mut out), Step::Bad), bad, "{pad} {ia}");
        }
    }

    /// Какой шифр выберут две стороны; `None` — не договорились.
    fn agree(caller: bool, host: Want, offer: Option<u8>) -> Option<bool> {
        let (ih, mut a, mut b) = ([5; 20], vec![], vec![]);
        let (mut us, mut them) = (MseOut::new(caller, &mut a), Mse::new());
        assert!(matches!(them.step(&a, &[ih], host, &mut b), Step::More));
        assert!(matches!(us.step(&b, &ih, b"hi", &mut a), Step::More));
        if let Some(o) = offer {
            // Поток шифра: поправить байт под ним можно, не зная ключа.
            a[96 + 40 + 11] ^= if caller { 2 } else { 3 } ^ o;
        }
        match them.step(&a, &[ih], host, &mut b) {
            Step::Done { rx, ia, .. } => {
                assert_eq!(ia, b"hi");
                match us.step(&b, &ih, b"hi", &mut a) {
                    Step::Done { rx: ours, .. } => {
                        assert_eq!(rx.is_some(), ours.is_some());
                        Some(rx.is_some())
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    #[test]
    fn both_sides_agree_on_the_cipher() {
        for (host, both) in [(Want::Plain, false), (Want::Cipher, true), (Want::Only, true)] {
            assert_eq!(agree(false, host, None), Some(both), "умеет и так, и так: {host:?}");
            assert_eq!(agree(true, host, None), Some(true), "умеет только с шифром: {host:?}");
        }
        assert_eq!(agree(false, Want::Plain, Some(1)), Some(false), "умеет только открытый текст");
        assert_eq!(agree(false, Want::Cipher, Some(1)), Some(false));
        assert_eq!(agree(false, Want::Only, Some(1)), None);
        assert_eq!(agree(true, Want::Plain, Some(1)), None, "просили RC4, а ответили открытым текстом");
    }
}
