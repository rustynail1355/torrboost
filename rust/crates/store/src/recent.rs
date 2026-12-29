//! Описания раздач, которые открывали, но в список не записывали: второй раз их не надо ждать от пиров.
//!
//! Папка с файлами `<хеш>.torrent`, внутри только словарь `info`: трекеров с их ключами там нет. Самые давние уступают место новым. Пропал или испорчен файл — описание, как раньше, дадут пиры.

use crate::{len, ours, read, save, torrent};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use ts_contract::Hash;

/// Сколько раздач помним и сколько места им даём. Обычное описание — от десятков килобайт до мегабайта.
const FILES: usize = 500;
const BYTES: u64 = 64 << 20;

/// Время недописанных файлов в списке: они уходят первыми.
const TMP: SystemTime = SystemTime::UNIX_EPOCH;

pub struct Recent {
    dir: PathBuf,
    read_only: bool,
    files: usize,
    bytes: u64,
}

impl Recent {
    pub fn new(dir: &Path, read_only: bool) -> Recent {
        Recent { dir: dir.into(), read_only, files: FILES, bytes: BYTES }
    }

    fn path(&self, hash: Hash) -> PathBuf {
        self.dir.join(format!("{hash}.torrent"))
    }

    /// Файл .torrent. Тот ли он, проверяет тот, кто его разбирает.
    pub fn get(&self, hash: Hash) -> Option<Vec<u8>> {
        let b = read(&self.path(hash)).ok()?;
        self.touch(hash);
        Some(b)
    }

    /// Раздачу открыли снова: её очередь уходить — последняя.
    fn touch(&self, hash: Hash) {
        if !self.read_only {
            // Не вышло — уйдёт раньше, только и всего.
            let _ = std::fs::File::options().append(true).open(self.path(hash)).and_then(|f| f.set_modified(SystemTime::now()));
        }
    }

    pub fn put(&self, hash: Hash, info: &[u8]) -> io::Result<()> {
        if self.read_only || info.len() as u64 > self.bytes / 4 {
            return Ok(());
        }
        let b = torrent(&[], info);
        if len(&self.path(hash)) == b.len() {
            self.touch(hash);
            return Ok(());
        }
        save(&self.path(hash), &b)?;
        self.trim()
    }

    /// Наши файлы в папке, давние первыми, и длина каждого.
    fn list(&self) -> io::Result<Vec<(SystemTime, PathBuf, u64)>> {
        let mut all = vec![];
        for f in std::fs::read_dir(&self.dir)? {
            let f = f?;
            match f.file_name().to_str().and_then(ours) {
                Some((_, "torrent")) => {
                    let m = f.metadata()?;
                    all.push((m.modified()?, f.path(), m.len()));
                }
                // Недописанное при выключении питания.
                Some((_, "torrent.tmp")) => all.push((TMP, f.path(), 0)),
                _ => {}
            }
        }
        all.sort();
        Ok(all)
    }

    fn trim(&self) -> io::Result<()> {
        let all = self.list()?;
        let (mut files, mut bytes) = (all.len(), all.iter().map(|f| f.2).sum::<u64>());
        for (time, path, n) in all {
            let extra = files > self.files || bytes > self.bytes;
            // Один не стёрся — место освободит следующий.
            if (extra || time == TMP) && ts_sys::remove(&path).is_ok() {
                (files, bytes) = (files - 1, bytes - n);
            }
        }
        Ok(())
    }

    pub fn remove(&self, hash: Hash) -> io::Result<()> {
        let path = self.path(hash);
        if self.read_only || !path.try_exists()? { Ok(()) } else { ts_sys::remove(&path) }
    }

    pub fn clear(&self) -> io::Result<()> {
        if self.read_only || !self.dir.try_exists()? {
            return Ok(());
        }
        // Одна ошибка остальным не мешает.
        let mut done = Ok(());
        for (_, path, _) in self.list()? {
            done = done.and(ts_sys::remove(&path));
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn oldest_leave_first() {
        let dir = std::env::temp_dir().join(format!("ts-recent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = Recent { files: 3, ..Recent::new(&dir, false) };
        let h = |i: u8| Hash([i; 20]);
        let age = |i: u8, mins: u64| {
            let f = std::fs::File::options().append(true).open(r.path(h(i))).unwrap();
            f.set_modified(SystemTime::now() - Duration::from_secs(mins * 60)).unwrap();
        };
        let has = || (1..=9).filter(|i| r.path(h(*i)).exists()).collect::<Vec<u8>>();
        r.clear().unwrap();
        assert!(r.get(h(1)).is_none() && r.remove(h(1)).is_ok());
        for i in 1..=3 {
            r.put(h(i), b"de").unwrap();
            age(i, 10 - i as u64);
        }
        assert_eq!(r.get(h(1)).unwrap(), b"d4:infodee");
        std::fs::write(dir.join("чужой.txt"), "x").unwrap();
        r.put(h(4), b"de").unwrap();
        assert_eq!(has(), [1, 3, 4], "первую открывали снова");
        let small = Recent { bytes: 35, ..Recent::new(&dir, false) };
        age(3, 9);
        age(1, 8);
        small.put(h(5), b"d1:ai1ee").unwrap();
        assert_eq!(has(), [4, 5], "места на всех не хватило");
        small.put(h(6), &[b'x'; 11]).unwrap();
        assert_eq!(has(), [4, 5], "слишком большое не берём");
        let ro = Recent::new(&dir, true);
        ro.put(h(7), b"de").unwrap();
        ro.remove(h(4)).unwrap();
        ro.clear().unwrap();
        assert_eq!(has(), [4, 5]);
        r.remove(h(4)).unwrap();
        r.clear().unwrap();
        assert!(has().is_empty() && dir.join("чужой.txt").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Один файл не стирается — остальным это не мешает.
    #[test]
    fn one_stuck_file() {
        let dir = std::env::temp_dir().join(format!("ts-recent-stuck-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let r = Recent { files: 3, ..Recent::new(&dir, false) };
        let h = |i: u8| Hash([i; 20]);
        let has = || (1..=9).filter(|i| r.path(h(*i)).exists()).collect::<Vec<u8>>();
        std::fs::create_dir_all(r.path(h(1))).unwrap();
        let tmp = dir.join(format!("{}.torrent.tmp", h(2)));
        std::fs::write(&tmp, "x").unwrap();
        for i in 5..=8 {
            std::thread::sleep(Duration::from_millis(50));
            r.put(h(i), b"de").unwrap();
        }
        assert_eq!(has(), [1, 7, 8]);
        assert!(!tmp.exists(), "недописанное");
        assert!(r.clear().is_err());
        assert_eq!(has(), [1]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
