//! Запросы и ответы FUSE: числа в порядке байт процессора, места полей — из `linux/fuse.h`.

/// Заголовок запроса и ответа.
pub const IN: usize = 40;
pub const OUT: usize = 16;

pub mod op {
    pub const LOOKUP: u32 = 1;
    pub const FORGET: u32 = 2;
    pub const GETATTR: u32 = 3;
    pub const OPEN: u32 = 14;
    pub const READ: u32 = 15;
    pub const STATFS: u32 = 17;
    pub const RELEASE: u32 = 18;
    pub const INIT: u32 = 26;
    pub const OPENDIR: u32 = 27;
    pub const READDIR: u32 = 28;
    pub const RELEASEDIR: u32 = 29;
    pub const INTERRUPT: u32 = 36;
    pub const DESTROY: u32 = 38;
    pub const BATCH_FORGET: u32 = 42;
}

/// Коды ошибок Linux: на всех наших процессорах одинаковы.
pub const ENOENT: i32 = 2;
pub const EINTR: i32 = 4;
pub const EIO: i32 = 5;
pub const EBADF: i32 = 9;
pub const EAGAIN: i32 = 11;
pub const EISDIR: i32 = 21;
pub const EMFILE: i32 = 24;
pub const EROFS: i32 = 30;
pub const ENOSYS: i32 = 38;
pub const EPROTO: i32 = 71;

/// Один запрос.
pub struct Ask<'a> {
    pub op: u32,
    pub unique: u64,
    pub node: u64,
    /// То, что идёт после заголовка.
    pub body: &'a [u8],
}

impl<'a> Ask<'a> {
    /// `None` — обрывок, а не запрос.
    pub fn read(b: &'a [u8]) -> Option<Ask<'a>> {
        let len = u32_at(b, 0)? as usize;
        let body = b.get(IN..len)?;
        Some(Ask { op: u32_at(b, 4)?, unique: u64_at(b, 8)?, node: u64_at(b, 16)?, body })
    }

    pub fn u32(&self, at: usize) -> Option<u32> {
        u32_at(self.body, at)
    }

    pub fn u64(&self, at: usize) -> Option<u64> {
        u64_at(self.body, at)
    }

    /// Имя, которое заканчивается нулём.
    pub fn name(&self) -> Option<&'a str> {
        let end = self.body.iter().position(|b| *b == 0)?;
        std::str::from_utf8(&self.body[..end]).ok()
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Собирает ответ по полям.
#[derive(Default)]
pub struct Answer(pub Vec<u8>);

impl Answer {
    pub fn u16(mut self, v: u16) -> Answer {
        self.0.extend(v.to_ne_bytes());
        self
    }

    pub fn u32(mut self, v: u32) -> Answer {
        self.0.extend(v.to_ne_bytes());
        self
    }

    pub fn u64(mut self, v: u64) -> Answer {
        self.0.extend(v.to_ne_bytes());
        self
    }

    pub fn zeros(mut self, n: usize) -> Answer {
        self.0.resize(self.0.len() + n, 0);
        self
    }

    /// Свойства файла или папки, `fuse_attr`.
    pub fn attr(self, ino: u64, len: Option<u64>, time: u64, (uid, gid): (u32, u32)) -> Answer {
        let mode = if len.is_some() { 0o100444 } else { 0o40555 };
        let size = len.unwrap_or(4096);
        let a = self.u64(ino).u64(size).u64(size.div_ceil(512)).u64(time).u64(time).u64(time).zeros(12);
        a.u32(mode).u32(1).u32(uid).u32(gid).u32(0).u32(4096).u32(0)
    }

    /// Строка списка папки. `next` — с какого места продолжить после неё.
    pub fn entry(self, ino: u64, next: u64, name: &str, dir: bool) -> Answer {
        let mut a = self.u64(ino).u64(next).u32(name.len() as u32).u32(if dir { 4 } else { 8 });
        a.0.extend(name.as_bytes());
        let pad = a.0.len().next_multiple_of(8) - a.0.len();
        a.zeros(pad)
    }
}

pub fn head(len: usize, error: i32, unique: u64) -> [u8; OUT] {
    let mut h = [0; OUT];
    h[..4].copy_from_slice(&((OUT + len) as u32).to_ne_bytes());
    h[4..8].copy_from_slice(&(-error).to_ne_bytes());
    h[8..].copy_from_slice(&unique.to_ne_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_match_the_kernel() {
        assert_eq!(Answer::default().attr(1, None, 0, (0, 0)).0.len(), 88);
        assert_eq!(Answer::default().entry(1, 1, "abc", true).0.len(), 32);
        assert_eq!(Answer::default().entry(1, 1, "12345678", true).0.len(), 32);
        assert_eq!(head(4, ENOENT, 7)[4..8], (-2i32).to_ne_bytes());
        assert!(Ask::read(&[0; 39]).is_none() && Ask::read(&[0xff; 64]).is_none() && Ask::read(&[0; 64]).is_none());
    }
}
